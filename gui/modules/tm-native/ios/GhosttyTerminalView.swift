import GhosttyKit
import QuartzCore
import UIKit

enum Ghostty {}

public struct TermTheme: Codable, Equatable {
  var bg: String = ""
  var fg: String = ""
  var cursor: String = ""
  var ansi: [String] = []
  var keyboard: String = "dark"

  public init(bg: String, fg: String, cursor: String, ansi: [String], keyboard: String) {
    self.bg = bg
    self.fg = fg
    self.cursor = cursor
    self.ansi = ansi
    self.keyboard = keyboard
  }
}

private final class GhosttyRuntimeContext {
  var app: ghostty_app_t?
}

/// One process-wide Ghostty app. Surfaces are cheap and remain mounted while the
/// terminal moves between compact PiP and the focused surface.
private final class GhosttyRuntime {
  static let shared = GhosttyRuntime()

  let context = GhosttyRuntimeContext()
  let config: ghostty_config_t?
  let app: ghostty_app_t?

  private static let initializationLock = NSLock()
  private static var initialized = false

  private init() {
    Self.initializationLock.lock()
    if !Self.initialized {
      var argv: UnsafeMutablePointer<CChar>? = nil
      Self.initialized = ghostty_init(0, &argv) == GHOSTTY_SUCCESS
    }
    let initialized = Self.initialized
    Self.initializationLock.unlock()

    guard initialized, let config = Self.makeConfig(fontSize: 13, theme: nil) else {
      self.config = nil
      self.app = nil
      return
    }
    self.config = config

    var runtime = ghostty_runtime_config_s(
      userdata: Unmanaged.passUnretained(context).toOpaque(),
      supports_selection_clipboard: false,
      wakeup_cb: { userdata in
        guard let userdata else { return }
        let context = Unmanaged<GhosttyRuntimeContext>.fromOpaque(userdata).takeUnretainedValue()
        DispatchQueue.main.async {
          if let app = context.app { ghostty_app_tick(app) }
        }
      },
      action_cb: { _, target, action in
        GhosttyRuntime.handleAction(target: target, action: action)
      },
      read_clipboard_cb: { userdata, _, state in
        guard let userdata,
              let state
        else { return false }
        let view = Unmanaged<GhosttySurface>.fromOpaque(userdata).takeUnretainedValue()
        guard view.consumeClipboardReadAuthorization() else { return false }
        DispatchQueue.main.async { [weak view] in
          guard let view, let surface = view.surface else { return }
          let string = UIPasteboard.general.string ?? ""
          string.withCString {
            // the native Paste action is the user confirmation. Complete this
            // one request directly so Ghostty never asks the PTY to approve it.
            ghostty_surface_complete_clipboard_request(surface, $0, state, true)
          }
        }
        return true
      },
      confirm_read_clipboard_cb: nil,
      write_clipboard_cb: nil,
      close_surface_cb: { _, _ in }
    )
    let app = ghostty_app_new(&runtime, config)
    self.app = app
    context.app = app

    NotificationCenter.default.addObserver(
      forName: UIApplication.didBecomeActiveNotification,
      object: nil,
      queue: .main
    ) { [weak self] _ in
      if let app = self?.app { ghostty_app_set_focus(app, true) }
    }
    NotificationCenter.default.addObserver(
      forName: UIApplication.willResignActiveNotification,
      object: nil,
      queue: .main
    ) { [weak self] _ in
      if let app = self?.app { ghostty_app_set_focus(app, false) }
    }
  }

  deinit {
    NotificationCenter.default.removeObserver(self)
    if let app { ghostty_app_free(app) }
    if let config { ghostty_config_free(config) }
  }

  static func makeConfig(fontSize: CGFloat, theme: TermTheme?) -> ghostty_config_t? {
    guard let config = ghostty_config_new() else { return nil }
    var lines = [
      "font-family = \"Menlo\"",
      "font-size = \(fontSize)",
      "font-thicken = true",
      "grapheme-width-method = unicode",
      "cursor-style = block",
      "cursor-style-blink = true",
      "clipboard-read = deny",
      "clipboard-write = deny",
      // touch pans always control the local viewport. terminal mouse reports
      // would send them into Claude instead and leave scrollback pinned.
      "mouse-reporting = false",
      // enable Alt/Option ESC-prefix encoding on Darwin/iOS so the on-screen
      // Opt modifier and hardware Option chords reach shells and editors.
      "macos-option-as-alt = true",
      "window-padding-x = 0",
      "window-padding-y = 0",
      // Ghostty's native byte-backed scrollback. This replaces the old hidden
      // parser + BufferLine splice path entirely.
      "scrollback-limit = 50000000",
    ]
    if let theme {
      if !theme.bg.isEmpty { lines.append("background = \(hexValue(theme.bg))") }
      if !theme.fg.isEmpty { lines.append("foreground = \(hexValue(theme.fg))") }
      if !theme.cursor.isEmpty { lines.append("cursor-color = \(hexValue(theme.cursor))") }
      if theme.ansi.count == 16 {
        for (index, color) in theme.ansi.enumerated() {
          lines.append("palette = \(index)=\(hexValue(color))")
        }
      }
    }
    let string = lines.joined(separator: "\n")
    let url = FileManager.default.temporaryDirectory
      .appendingPathComponent("team-machine-ghostty-\(UUID().uuidString).conf")
    do {
      try string.write(to: url, atomically: true, encoding: .utf8)
      url.path.withCString { ghostty_config_load_file(config, $0) }
      try? FileManager.default.removeItem(at: url)
    } catch {
      ghostty_config_free(config)
      return nil
    }
    ghostty_config_finalize(config)
    return config
  }

  private static func hexValue(_ value: String) -> String {
    value.hasPrefix("#") ? String(value.dropFirst()) : value
  }

  private static func surface(from target: ghostty_target_s) -> GhosttySurface? {
    guard target.tag == GHOSTTY_TARGET_SURFACE,
          let handle = target.target.surface,
          let userdata = ghostty_surface_userdata(handle)
    else { return nil }
    return Unmanaged<GhosttySurface>.fromOpaque(userdata).takeUnretainedValue()
  }

  private static func handleAction(target: ghostty_target_s, action: ghostty_action_s) -> Bool {
    switch action.tag {
    case GHOSTTY_ACTION_SCROLLBAR:
      guard let view = surface(from: target) else { return false }
      let value = action.action.scrollbar
      let state = TerminalScrollbarState(
        total: value.total,
        offset: value.offset,
        len: value.len
      )
      DispatchQueue.main.async { [weak view] in
        view?.handleScrollbarUpdate(state)
      }
      return true
    case GHOSTTY_ACTION_RING_BELL:
      DispatchQueue.main.async {
        UINotificationFeedbackGenerator().notificationOccurred(.warning)
      }
      return true
    case GHOSTTY_ACTION_QUIT_TIMER:
      return true
    default:
      return false
    }
  }

}

private struct TerminalScrollbarState: Equatable {
  let total: UInt64
  let offset: UInt64
  let len: UInt64

  static let zero = TerminalScrollbarState(total: 0, offset: 0, len: 0)

  var maxRow: Int {
    total > len ? Int(min(total - len, UInt64(Int.max))) : 0
  }

  var hasLocalScrollback: Bool {
    total > len
  }

  var isScrolledUp: Bool {
    offset + len < total
  }
}

private enum TerminalMouseEvent: Equatable {
  case none
  case x10
  case normal
  case button
  case any

  var reportsWheel: Bool {
    switch self {
    case .normal, .button, .any: return true
    case .none, .x10: return false
    }
  }
}

private enum TerminalMouseFormat: Equatable {
  case x10
  case utf8
  case sgr
  case urxvt
  case sgrPixels
}

private struct TerminalModeSnapshot: Equatable {
  var alternateScreen: Bool = false
  var alternateScroll: Bool = true
  var mouseEvent: TerminalMouseEvent = .none
  var mouseFormat: TerminalMouseFormat = .x10

  var mouseReporting: Bool { mouseEvent.reportsWheel }
  var mouseX10Only: Bool { mouseEvent == .x10 }
}

/// Tracks terminal modes toggled in the byte stream fed into Ghostty using the
/// exact scalar mouse_event / mouse_format transition rules from Ghostty's
/// stream_terminal.zig (9/1000/1002/1003 and 1005/1006/1015/1016).
private final class TerminalModeScanner {
  private var tail: [UInt8] = []
  private var state = TerminalModeSnapshot()

  func scan(_ data: Data) -> (snapshot: TerminalModeSnapshot, didReset: Bool) {
    // Only scan when the chunk contains ESC (0x1b) or we have a partial ESC tail.
    guard !tail.isEmpty || data.contains(0x1b) else { return (state, false) }
    var didReset = false
    var bytes: [UInt8]
    if tail.isEmpty {
      bytes = Array(data)
    } else {
      bytes = tail
      bytes.append(contentsOf: data)
      tail.removeAll(keepingCapacity: true)
    }

    let count = bytes.count
    var i = 0
    while i < count {
      if bytes[i] != 0x1b {
        i += 1
        continue
      }
      if i + 1 >= count {
        tail = Array(bytes[i..<count])
        break
      }
      let next = bytes[i + 1]
      if next == 0x63 { // ESC c (RIS) resets terminal modes to defaults
        state = TerminalModeSnapshot()
        didReset = true
        i += 2
        continue
      }
      if next == 0x5b { // CSI: ESC [
        if i + 2 >= count {
          tail = Array(bytes[i..<count])
          break
        }
        if bytes[i + 2] == 0x3f { // DEC private mode: ESC [ ? ... h/l
          var j = i + 3
          var incomplete = false
          while j < count {
            let b = bytes[j]
            if (b >= 0x30 && b <= 0x39) || b == 0x3b { // '0'..'9' or ';'
              j += 1
              continue
            }
            break
          }
          if j >= count {
            if count - i <= 24 {
              tail = Array(bytes[i..<count])
              incomplete = true
            }
          } else {
            let finalByte = bytes[j]
            if finalByte == 0x68 || finalByte == 0x6c { // 'h' or 'l'
              let enable = finalByte == 0x68
              var num = 0
              var hasDigits = false
              var k = i + 3
              while k <= j {
                let b = k < j ? bytes[k] : 0x3b
                if b >= 0x30 && b <= 0x39 {
                  num = min(num * 10 + Int(b - 0x30), 100_000)
                  hasDigits = true
                } else {
                  if hasDigits {
                    switch num {
                    case 1049, 1047, 47:
                      state.alternateScreen = enable
                    case 1007:
                      state.alternateScroll = enable
                    case 9:
                      state.mouseEvent = enable ? .x10 : .none
                    case 1000:
                      state.mouseEvent = enable ? .normal : .none
                    case 1002:
                      state.mouseEvent = enable ? .button : .none
                    case 1003:
                      state.mouseEvent = enable ? .any : .none
                    case 1005:
                      state.mouseFormat = enable ? .utf8 : .x10
                    case 1006:
                      state.mouseFormat = enable ? .sgr : .x10
                    case 1015:
                      state.mouseFormat = enable ? .urxvt : .x10
                    case 1016:
                      state.mouseFormat = enable ? .sgrPixels : .x10
                    default:
                      break
                    }
                  }
                  num = 0
                  hasDigits = false
                }
                k += 1
              }
            }
            i = j + 1
            continue
          }
          if incomplete { break }
        }
      }
      i += 1
    }
    return (state, didReset)
  }
}

private final class WeakDisplayLinkTarget {
  weak var view: GhosttySurface?

  init(_ view: GhosttySurface) { self.view = view }

  @objc func draw(_ link: CADisplayLink) {
    guard let view, let surface = view.surface else {
      link.invalidate()
      return
    }
    guard view.canDraw else {
      link.isPaused = true
      return
    }
    // Rendering remains owned by Ghostty's renderer thread. The display link
    // only asks for an immediate frame; drawing Metal on UIKit's main thread
    // races resize and teardown.
    ghostty_surface_draw_now(surface)
    view.updateFrameRatePacingIfNeeded()
    if view.shouldPauseDrawLink() {
      link.isPaused = true
    }
  }
}

/// Transparent native UIScrollView that drives 120Hz ProMotion momentum,
/// rubber-band bounce, scroll indicators, and gesture arbitration for the
/// terminal without moving Ghostty's CAMetalLayer frame.
private final class TerminalScrollView: UIScrollView {
  override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
    if gestureRecognizer === panGestureRecognizer {
      let velocity = panGestureRecognizer.velocity(in: self)
      let location = panGestureRecognizer.location(in: self)
      // Yield left-edge rightward pans to UINavigationController's interactive pop gesture.
      if location.x < 28 && velocity.x > abs(velocity.y) {
        return false
      }
      // Yield clearly horizontal pans to parent swipes (e.g. FocusedChat right-edge next chat).
      if abs(velocity.x) > abs(velocity.y) * 1.35 && abs(velocity.x) > 40 {
        return false
      }
    }
    return super.gestureRecognizerShouldBegin(gestureRecognizer)
  }
}

/// UIKit host for Ghostty's iOS Metal renderer and external backend.
private final class GhosttySurface: UIView, UIKeyInput, UITextInputTraits, UIEditMenuInteractionDelegate {
  fileprivate var surface: ghostty_surface_t?
  var onWrite: ((Data) -> Void)?
  var onResize: ((Int, Int) -> Void)?
  var onFocus: ((Bool) -> Void)?
  var onScrollbarChange: ((TerminalScrollbarState) -> Void)?
  var onTerminalModesChange: ((TerminalModeSnapshot, Bool) -> Void)?
  var onUserKeystroke: (() -> Void)?
  var isScrolledUp = false
  private(set) var scrollbarState: TerminalScrollbarState = .zero

  private var fontSize: CGFloat
  private var theme: TermTheme?
  private var lastSize = CGSize.zero
  private var lastScale: CGFloat = 0
  private var drawLink: CADisplayLink?
  private var drawTarget: WeakDisplayLinkTarget?
  private var highRefreshUntil: CFTimeInterval = 0
  private var drawActiveUntil: CFTimeInterval = 0
  private var isHighRefreshActive = false
  private var isScrollBoosted = false
  private var isSurfaceActive = true
  private var isAppActive = true
  private var blinkTimer: Timer?
  private let drawWakeLock = NSLock()
  private var drawWakePending = false
  private var ctrlState: TerminalModifierState = .off
  private var altState: TerminalModifierState = .off
  private var inputMode: TerminalInputMode = .typing
  private let clipboardReadLock = NSLock()
  private var clipboardReadAuthorized = false
  private let modeScanner = TerminalModeScanner()
  private let modeLock = NSLock()
  private var _terminalModes = TerminalModeSnapshot()
  private let surfaceLock = NSLock()
  private var _isTornDown = false

  var isTornDown: Bool {
    surfaceLock.lock()
    defer { surfaceLock.unlock() }
    return _isTornDown
  }

  var terminalModes: TerminalModeSnapshot {
    modeLock.lock()
    defer { modeLock.unlock() }
    return _terminalModes
  }

  private lazy var editMenuInteraction = UIEditMenuInteraction(delegate: self)

  private var loadedAccessory: TerminalAccessoryView?
  private var loadedControlPad: TerminalControlPadView?
  private var keyboardStyle: UIUserInterfaceStyle {
    keyboardAppearance == .light ? .light : .dark
  }

  private var accessory: TerminalAccessoryView {
    if let loadedAccessory { return loadedAccessory }
    let view = TerminalAccessoryView()
    view.overrideUserInterfaceStyle = keyboardStyle
    view.onSendText = { [weak self] in self?.insertText($0) }
    view.onSendVirtualKey = { [weak self] in self?.sendVirtualKey($0) }
    view.onSendControlChord = { [weak self] in self?.sendControlChord($0) }
    view.onPaste = { [weak self] in self?.pasteFromPasteboard() }
    view.onModifierChange = { [weak self] ctrl, alt in
      self?.ctrlState = ctrl
      self?.altState = alt
    }
    view.onToggleInputMode = { [weak self] in self?.toggleInputMode() }
    view.onDismiss = { [weak self] in _ = self?.resignFirstResponder() }
    loadedAccessory = view
    return view
  }

  private var controlPad: TerminalControlPadView {
    if let loadedControlPad { return loadedControlPad }
    let view = TerminalControlPadView()
    view.overrideUserInterfaceStyle = keyboardStyle
    view.onSendText = { [weak self] in self?.insertText($0) }
    view.onSendVirtualKey = { [weak self] in self?.sendVirtualKey($0) }
    view.onSendControlChord = { [weak self] in self?.sendControlChord($0) }
    view.onPaste = { [weak self] in self?.pasteFromPasteboard() }
    loadedControlPad = view
    return view
  }

  init(runtime: GhosttyRuntime, fontSize: CGFloat) {
    self.fontSize = fontSize
    // Official Ghostty's UIKit host intentionally starts non-zero: the Metal
    // renderer creates its first IOSurface while `ghostty_surface_new` runs.
    // A zero host layer produces a zero-sized initial render target that later
    // resizes do not reliably recover on iOS.
    super.init(frame: CGRect(x: 0, y: 0, width: 800, height: 600))
    backgroundColor = .black
    isOpaque = true
    layer.isOpaque = true
    clipsToBounds = true
    isAccessibilityElement = true
    accessibilityLabel = "Terminal"
    accessibilityIdentifier = "team-machine-ghostty-terminal"

    guard let app = runtime.app else { return }
    var config = ghostty_surface_config_new()
    config.platform_tag = GHOSTTY_PLATFORM_IOS
    config.platform.ios.uiview = Unmanaged.passUnretained(self).toOpaque()
    config.userdata = Unmanaged.passUnretained(self).toOpaque()
    // A detached UIView starts at 1x even on a Retina phone. Ghostty snapshots
    // this while creating its Metal layer, so use the actual screen scale for
    // the first IOSurface instead of magnifying a low-resolution target.
    config.scale_factor = Double(UIScreen.main.scale)
    config.font_size = Float(fontSize)
    config.backend_type = GHOSTTY_BACKEND_EXTERNAL
    config.write_callback = Self.writeCallback
    config.resize_callback = Self.resizeCallback
    surface = ghostty_surface_new(app, &config)

    addInteraction(editMenuInteraction)
    isAppActive = UIApplication.shared.applicationState != .background
    NotificationCenter.default.addObserver(
      self,
      selector: #selector(handleAppWillResignActive),
      name: UIApplication.willResignActiveNotification,
      object: nil
    )
    NotificationCenter.default.addObserver(
      self,
      selector: #selector(handleAppWillResignActive),
      name: UIApplication.didEnterBackgroundNotification,
      object: nil
    )
    NotificationCenter.default.addObserver(
      self,
      selector: #selector(handleAppDidBecomeActive),
      name: UIApplication.didBecomeActiveNotification,
      object: nil
    )
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  deinit {
    NotificationCenter.default.removeObserver(self)
    blinkTimer?.invalidate()
    drawLink?.invalidate()
    if let surface { ghostty_surface_free(surface) }
  }

  func beginTeardown() {
    surfaceLock.lock()
    _isTornDown = true
    surfaceLock.unlock()
    NotificationCenter.default.removeObserver(self)
    blinkTimer?.invalidate()
    blinkTimer = nil
    drawLink?.invalidate()
    drawLink = nil
    drawTarget = nil
    isHighRefreshActive = false
    onWrite = nil
    onResize = nil
    onFocus = nil
    onScrollbarChange = nil
    onTerminalModesChange = nil
    onUserKeystroke = nil
  }

  func finishTeardown() {
    guard let s = surface else { return }
    surface = nil
    ghostty_surface_free(s)
  }

  fileprivate var canDraw: Bool {
    surface != nil && window != nil && !isHidden && isSurfaceActive && isAppActive
  }

  fileprivate func shouldPauseDrawLink() -> Bool {
    !isScrollBoosted && CACurrentMediaTime() >= drawActiveUntil
  }

  override var isHidden: Bool {
    didSet {
      guard oldValue != isHidden else { return }
      if isHidden {
        pauseDrawing()
      } else {
        requestDraw(for: 0.6)
      }
      syncBlinkTimer()
    }
  }

  func setActive(_ active: Bool) {
    guard isSurfaceActive != active else { return }
    isSurfaceActive = active
    if active {
      requestDraw(for: 0.6)
    } else {
      pauseDrawing()
    }
    syncBlinkTimer()
  }

  @objc private func handleAppWillResignActive() {
    isAppActive = false
    pauseDrawing()
    syncBlinkTimer()
  }

  @objc private func handleAppDidBecomeActive() {
    isAppActive = true
    if canDraw { requestDraw(for: 0.6) }
    syncBlinkTimer()
  }

  func requestDraw(for seconds: CFTimeInterval = 0.6) {
    drawActiveUntil = max(drawActiveUntil, CACurrentMediaTime() + seconds)
    guard canDraw else {
      drawLink?.isPaused = true
      return
    }
    startDrawing()
    drawLink?.isPaused = false
  }

  private func pauseDrawing() {
    drawLink?.isPaused = true
  }

  private func scheduleDrawFromBackground() {
    drawWakeLock.lock()
    if drawWakePending {
      drawWakeLock.unlock()
      return
    }
    drawWakePending = true
    drawWakeLock.unlock()
    DispatchQueue.main.async { [weak self] in
      guard let self else { return }
      self.drawWakeLock.lock()
      self.drawWakePending = false
      self.drawWakeLock.unlock()
      self.requestDraw(for: 0.6)
    }
  }

  private func syncBlinkTimer() {
    let wantBlink = canDraw && isFirstResponder
    if !wantBlink {
      blinkTimer?.invalidate()
      blinkTimer = nil
      return
    }
    guard blinkTimer == nil else { return }
    let timer = Timer.scheduledTimer(withTimeInterval: 0.55, repeats: true) { [weak self] _ in
      guard let self, self.canDraw, let surface = self.surface else { return }
      if self.drawLink?.isPaused ?? true {
        ghostty_surface_draw_now(surface)
      }
    }
    timer.tolerance = 0.1
    blinkTimer = timer
  }

  override func didMoveToWindow() {
    super.didMoveToWindow()
    resizeSurfaceIfNeeded()
    if window != nil {
      if canDraw {
        requestDraw(for: 0.6)
      }
      syncBlinkTimer()
      // Fabric can lay out the native view before its JS event listener is
      // attached. Re-publish the already-settled grid on the next main-loop
      // turn so the raw stream never waits forever for a viewport event that
      // fired during mount. This reports only; it does not resize Ghostty.
      DispatchQueue.main.async { [weak self] in
        guard let self, self.window != nil, self.lastSize != .zero else { return }
        self.reportGridSize()
      }
    } else {
      blinkTimer?.invalidate()
      blinkTimer = nil
      drawLink?.invalidate()
      drawLink = nil
      drawTarget = nil
      isHighRefreshActive = false
    }
  }

  private func startDrawing() {
    guard drawLink == nil, surface != nil else { return }
    let target = WeakDisplayLinkTarget(self)
    drawTarget = target
    let link = CADisplayLink(target: target, selector: #selector(WeakDisplayLinkTarget.draw(_:)))
    applyFrameRateRange(to: link, highRefresh: isScrollBoosted)
    link.isPaused = !canDraw
    link.add(to: .main, forMode: .common)
    drawLink = link
    isHighRefreshActive = isScrollBoosted
  }

  func setScrollHighRefresh(_ active: Bool) {
    isScrollBoosted = active
    if active {
      highRefreshUntil = CACurrentMediaTime() + 0.45
      requestDraw(for: 0.6)
    } else {
      drawActiveUntil = max(drawActiveUntil, CACurrentMediaTime() + 0.35)
    }
    if let drawLink {
      let wantHigh = isScrollBoosted || CACurrentMediaTime() < highRefreshUntil
      if wantHigh != isHighRefreshActive {
        applyFrameRateRange(to: drawLink, highRefresh: wantHigh)
        isHighRefreshActive = wantHigh
      }
    }
  }

  func boostFrameRateBriefly(seconds: CFTimeInterval = 0.45) {
    highRefreshUntil = max(highRefreshUntil, CACurrentMediaTime() + seconds)
    requestDraw(for: max(seconds, 0.5))
    if let drawLink, !isHighRefreshActive {
      applyFrameRateRange(to: drawLink, highRefresh: true)
      isHighRefreshActive = true
    }
  }

  fileprivate func updateFrameRatePacingIfNeeded() {
    guard let drawLink, isHighRefreshActive, !isScrollBoosted else { return }
    if CACurrentMediaTime() >= highRefreshUntil {
      applyFrameRateRange(to: drawLink, highRefresh: false)
      isHighRefreshActive = false
    }
  }

  private func applyFrameRateRange(to link: CADisplayLink, highRefresh: Bool) {
    if #available(iOS 15.0, *) {
      link.preferredFrameRateRange = highRefresh
        ? CAFrameRateRange(minimum: 80, maximum: 120, preferred: 120)
        : CAFrameRateRange(minimum: 30, maximum: 120, preferred: 60)
    }
  }

  fileprivate func handleScrollbarUpdate(_ state: TerminalScrollbarState) {
    scrollbarState = state
    isScrolledUp = state.isScrolledUp
    onScrollbarChange?(state)
  }

  var cellHeightPoints: CGFloat {
    guard let surface else { return max(12, fontSize * 1.35) }
    let size = ghostty_surface_size(surface)
    let scale = max(1, displayScale)
    if size.cell_height_px > 0 {
      return CGFloat(size.cell_height_px) / scale
    }
    if size.rows > 0 && bounds.height > 0 {
      return bounds.height / CGFloat(size.rows)
    }
    return max(12, fontSize * 1.35)
  }

  var isMouseCaptured: Bool {
    guard let surface else { return false }
    return ghostty_surface_mouse_captured(surface)
  }

  @discardableResult
  func performBindingAction(_ action: String) -> Bool {
    guard let surface else { return false }
    return action.withCString { ghostty_surface_binding_action(surface, $0, UInt(action.utf8.count)) }
  }

  func drawNow() {
    guard let surface else { return }
    ghostty_surface_draw_now(surface)
  }

  /// Scroll Ghostty's local viewport directly to an absolute row index (0 = oldest
  /// scrollback row). Calling scroll_to_row bypasses mouse-scroll accumulation
  /// remainders and DECSET 1007 alternate-scroll interception.
  func scrollToRow(_ row: Int, atBottom: Bool) {
    guard let surface else { return }
    _ = performBindingAction("scroll_to_row:\(max(0, row))")
    if atBottom {
      // Re-arm Ghostty's active tail-follow state so incoming output sticks to bottom.
      _ = performBindingAction("scroll_to_bottom")
    }
    ghostty_surface_draw_now(surface)
    requestDraw(for: 0.35)
  }

  /// Emit mouse wheel events (button 64 = wheel up, 65 = wheel down) in the
  /// terminal's active reporting format (X10/normal, UTF-8, SGR, URXVT, or
  /// SGR-pixels) matching Ghostty's mouse_encode.zig.
  func sendMouseWheel(rows: Int) {
    guard rows != 0, let surface else { return }
    let size = ghostty_surface_size(surface)
    let cx = max(1, Int(size.columns) / 2)
    let cy = max(1, Int(size.rows) / 2)
    let button = rows < 0 ? 64 : 65
    let count = min(abs(rows), 32)
    let format = terminalModes.mouseFormat

    let singleEvent: Data
    switch format {
    case .x10:
      // X10/normal format encodes 1-based cells + 32 (capped at 223 per protocol).
      guard cx <= 223, cy <= 223 else { return }
      singleEvent = Data([0x1b, 0x5b, 0x4d, UInt8(32 + button), UInt8(32 + cx), UInt8(32 + cy)])
    case .utf8:
      var bytes: [UInt8] = [0x1b, 0x5b, 0x4d, UInt8(32 + button)]
      if let xScalar = UnicodeScalar(32 + min(cx, 2015)),
         let yScalar = UnicodeScalar(32 + min(cy, 2015))
      {
        bytes.append(contentsOf: String(xScalar).utf8)
        bytes.append(contentsOf: String(yScalar).utf8)
      } else {
        return
      }
      singleEvent = Data(bytes)
    case .sgr:
      singleEvent = Data("\u{1b}[<\(button);\(cx);\(cy)M".utf8)
    case .urxvt:
      singleEvent = Data("\u{1b}[\(32 + button);\(cx);\(cy)M".utf8)
    case .sgrPixels:
      let px = max(0, Int(size.width_px) / 2)
      let py = max(0, Int(size.height_px) / 2)
      singleEvent = Data("\u{1b}[<\(button);\(px);\(py)M".utf8)
    }

    var payload = Data(capacity: singleEvent.count * count)
    for _ in 0..<count {
      payload.append(singleEvent)
    }
    if !payload.isEmpty {
      onWrite?(payload)
      requestDraw(for: 0.45)
    }
  }

  /// Emit Up/Down arrow steps for alt-screen pagers without mouse reporting (less, man, vim).
  func sendAltScrollArrows(rows: Int) {
    guard rows != 0 else { return }
    let key: Ghostty.Input.Key = rows < 0 ? .arrowUp : .arrowDown
    let count = min(abs(rows), 16)
    for _ in 0..<count {
      sendKey(key)
    }
    requestDraw(for: 0.45)
  }

  private static let writeCallback: ghostty_write_callback_fn = { surface, bytes, count in
    guard let surface,
          let userdata = ghostty_surface_userdata(surface),
          let bytes,
          count > 0
    else { return }
    let view = Unmanaged<GhosttySurface>.fromOpaque(userdata).takeUnretainedValue()
    let data = Data(bytes: bytes, count: count)
    DispatchQueue.main.async { [weak view] in
      guard let view, view.surface != nil else { return }
      view.onWrite?(data)
    }
  }

  private static let resizeCallback: ghostty_resize_callback_fn = { surface, cols, rows, _, _ in
    guard let surface, let userdata = ghostty_surface_userdata(surface) else { return }
    let view = Unmanaged<GhosttySurface>.fromOpaque(userdata).takeUnretainedValue()
    DispatchQueue.main.async { [weak view] in
      guard let view, view.surface != nil else { return }
      view.onResize?(Int(cols), Int(rows))
    }
  }

  override var canBecomeFirstResponder: Bool { true }
  override var inputView: UIView? { inputMode == .controlPad ? controlPad : nil }
  override var inputAccessoryView: UIView? { accessory }
  var hasText: Bool { true }

  var autocorrectionType: UITextAutocorrectionType = .no
  var autocapitalizationType: UITextAutocapitalizationType = .none
  var spellCheckingType: UITextSpellCheckingType = .no
  var keyboardType: UIKeyboardType = .asciiCapable
  var returnKeyType: UIReturnKeyType = .default
  var smartQuotesType: UITextSmartQuotesType = .no
  var smartDashesType: UITextSmartDashesType = .no
  var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
  var keyboardAppearance: UIKeyboardAppearance = .dark

  override func becomeFirstResponder() -> Bool {
    let result = super.becomeFirstResponder()
    if result, let surface {
      ghostty_surface_set_focus(surface, true)
      requestDraw(for: 0.4)
      syncBlinkTimer()
      onFocus?(true)
    }
    return result
  }

  override func resignFirstResponder() -> Bool {
    let result = super.resignFirstResponder()
    if result, let surface {
      ghostty_surface_set_focus(surface, false)
      requestDraw(for: 0.3)
      syncBlinkTimer()
      resetModifiers()
      if inputMode != .typing {
        inputMode = .typing
        accessory.setInputMode(.typing)
      }
      onFocus?(false)
    }
    return result
  }

  func focus(mode: TerminalInputMode) {
    let modeChanged = inputMode != mode
    inputMode = mode
    accessory.setInputMode(mode)
    if isFirstResponder {
      if modeChanged { reloadInputViews() }
    } else {
      _ = becomeFirstResponder()
    }
  }

  private func toggleInputMode() {
    let next: TerminalInputMode = inputMode == .typing ? .controlPad : .typing
    inputMode = next
    accessory.setInputMode(next)
    if isFirstResponder { reloadInputViews() }
  }

  private func activeModifiers() -> Ghostty.Input.Mods {
    var mods: Ghostty.Input.Mods = []
    if ctrlState.isActive { mods.insert(.ctrl) }
    if altState.isActive { mods.insert(.alt) }
    return mods
  }

  private func consumeArmedModifiers() {
    var changed = false
    if ctrlState == .armed {
      ctrlState = .off
      changed = true
    }
    if altState == .armed {
      altState = .off
      changed = true
    }
    if changed {
      accessory.setModifierStates(ctrl: ctrlState, alt: altState)
    }
  }

  private func resetModifiers() {
    guard ctrlState != .off || altState != .off else { return }
    ctrlState = .off
    altState = .off
    accessory.setModifierStates(ctrl: .off, alt: .off)
  }

  func insertText(_ text: String) {
    guard let surface else { return }
    onUserKeystroke?()
    let mods = activeModifiers()
    consumeArmedModifiers()

    if text == "\n" || text == "\r" {
      sendKey(.enter, mods: mods)
      return
    }
    if text == "\t" {
      sendKey(.tab, mods: mods)
      return
    }
    if text == "\u{1b}" {
      sendKey(.escape, mods: mods)
      return
    }
    // Per-character synthetic key events, not ghostty_surface_text: that
    // routes through Ghostty's clipboard-paste encoding (bracketed
    // \x1b[200~/\x1b[201~ framing, queued as separate writes when the pty
    // has bracketed paste on), which is for real clipboard/drop content, not
    // the soft keyboard's own typed characters. Wrapping every keystroke in
    // its own paste left an open bracket standing whenever one of those
    // writes was lost, stranding everything typed after it, Enter included,
    // inside the still-open paste.
    for character in text {
      let event = Ghostty.Input.TextInputEvent(text: String(character), mods: mods).toKeyEvent()
      event.withCValue { _ = ghostty_surface_key(surface, $0) }
    }
    requestDraw(for: 0.45)
  }

  func deleteBackward() {
    onUserKeystroke?()
    let mods = activeModifiers()
    consumeArmedModifiers()
    sendKey(.backspace, mods: mods)
    requestDraw(for: 0.45)
  }

  override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
    guard let surface else { return super.pressesBegan(presses, with: event) }
    onUserKeystroke?()
    var handled = false
    for press in presses {
      guard let key = Ghostty.Input.KeyEvent(press: press, action: .press) else { continue }
      key.withCValue { handled = ghostty_surface_key(surface, $0) || handled }
    }
    if handled { requestDraw(for: 0.45) }
    if !handled { super.pressesBegan(presses, with: event) }
  }

  override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
    if let surface {
      var handled = false
      for press in presses {
        guard let key = Ghostty.Input.KeyEvent(press: press, action: .release) else { continue }
        key.withCValue { handled = ghostty_surface_key(surface, $0) || handled }
      }
      if handled { requestDraw(for: 0.35) }
    }
    super.pressesEnded(presses, with: event)
  }

  private func sendKey(_ key: Ghostty.Input.Key, mods: Ghostty.Input.Mods = []) {
    guard let surface else { return }
    for action in [Ghostty.Input.Action.press, .release] {
      Ghostty.Input.KeyEvent(key: key, action: action, mods: mods).withCValue {
        _ = ghostty_surface_key(surface, $0)
      }
    }
  }

  func sendVirtualKey(_ virtualKey: TerminalVirtualKey) {
    onUserKeystroke?()
    var mods = activeModifiers()
    consumeArmedModifiers()
    switch virtualKey {
    case .escape: sendKey(.escape, mods: mods)
    case .tab: sendKey(.tab, mods: mods)
    case .shiftTab:
      mods.insert(.shift)
      sendKey(.tab, mods: mods)
    case .arrowUp: sendKey(.arrowUp, mods: mods)
    case .arrowDown: sendKey(.arrowDown, mods: mods)
    case .arrowLeft: sendKey(.arrowLeft, mods: mods)
    case .arrowRight: sendKey(.arrowRight, mods: mods)
    case .home: sendKey(.home, mods: mods)
    case .end: sendKey(.end, mods: mods)
    case .pageUp: sendKey(.pageUp, mods: mods)
    case .pageDown: sendKey(.pageDown, mods: mods)
    case .enter: sendKey(.enter, mods: mods)
    case .backspace: sendKey(.backspace, mods: mods)
    case .space:
      guard let surface else { return }
      for action in [Ghostty.Input.Action.press, .release] {
        let event = Ghostty.Input.TextInputEvent(text: " ", mods: mods).toKeyEvent(action: action)
        event.withCValue { _ = ghostty_surface_key(surface, $0) }
      }
    case .deleteForward: sendKey(.delete, mods: mods)
    }
    requestDraw(for: 0.45)
  }

  func sendControlChord(_ character: Character) {
    guard let surface else { return }
    onUserKeystroke?()
    let text = String(character).lowercased()
    for action in [Ghostty.Input.Action.press, .release] {
      let event = Ghostty.Input.TextInputEvent(text: text, mods: [.ctrl]).toKeyEvent(action: action)
      event.withCValue { _ = ghostty_surface_key(surface, $0) }
    }
    requestDraw(for: 0.45)
  }

  func feed(_ data: Data) {
    guard !isTornDown, let surface, !data.isEmpty else { return }
    let (nextModes, didReset) = modeScanner.scan(data)
    var modesChanged = false
    modeLock.lock()
    if _terminalModes != nextModes {
      _terminalModes = nextModes
      modesChanged = true
    }
    modeLock.unlock()
    data.withUnsafeBytes { raw in
      guard let base = raw.baseAddress?.assumingMemoryBound(to: CChar.self) else { return }
      ghostty_surface_write_output(surface, base, UInt(data.count))
    }
    scheduleDrawFromBackground()
    if modesChanged || didReset {
      DispatchQueue.main.async { [weak self] in
        self?.onTerminalModesChange?(nextModes, didReset)
      }
    }
  }

  func update(fontSize: CGFloat, theme: TermTheme?) {
    self.fontSize = fontSize
    self.theme = theme
    if let bg = theme?.bg, let color = UIColor(hex: bg) {
      backgroundColor = color
      layer.backgroundColor = color.cgColor
    }
    let isLight = theme?.keyboard == "light"
    keyboardAppearance = isLight ? .light : .dark
    loadedAccessory?.overrideUserInterfaceStyle = keyboardStyle
    loadedControlPad?.overrideUserInterfaceStyle = keyboardStyle
    if isFirstResponder { reloadInputViews() }
    guard let surface,
          let config = GhosttyRuntime.makeConfig(fontSize: fontSize, theme: theme)
    else { return }
    ghostty_surface_update_config(surface, config)
    ghostty_config_free(config)
    requestDraw(for: 0.5)
  }

  func pasteFromPasteboard() {
    guard let surface else { return }
    clipboardReadLock.lock()
    clipboardReadAuthorized = true
    clipboardReadLock.unlock()
    defer {
      clipboardReadLock.lock()
      clipboardReadAuthorized = false
      clipboardReadLock.unlock()
    }
    let action = "paste_from_clipboard"
    action.withCString { _ = ghostty_surface_binding_action(surface, $0, UInt(action.utf8.count)) }
    requestDraw(for: 0.45)
  }

  fileprivate func consumeClipboardReadAuthorization() -> Bool {
    clipboardReadLock.lock()
    defer { clipboardReadLock.unlock() }
    guard clipboardReadAuthorized else { return false }
    clipboardReadAuthorized = false
    return true
  }

  override func paste(_ sender: Any?) { pasteFromPasteboard() }

  override func copy(_ sender: Any?) {
    guard let surface else { return }
    var text = ghostty_text_s()
    guard ghostty_surface_read_selection(surface, &text), let bytes = text.text else { return }
    UIPasteboard.general.string = String(
      decoding: UnsafeRawBufferPointer(start: bytes, count: Int(text.text_len)),
      as: UTF8.self
    )
    ghostty_surface_free_text(surface, &text)
  }

  override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
    if action == #selector(copy(_:)) { return surface.map(ghostty_surface_has_selection) ?? false }
    if action == #selector(paste(_:)) { return UIPasteboard.general.hasStrings }
    return super.canPerformAction(action, withSender: sender)
  }

  func handleTap(at point: CGPoint) {
    let wasFocused = isFirstResponder
    _ = becomeFirstResponder()
    requestDraw(for: 0.35)
    if wasFocused {
      editMenuInteraction.presentEditMenu(
        with: UIEditMenuConfiguration(identifier: nil, sourcePoint: point)
      )
    }
  }

  func handleSelection(state: UIGestureRecognizer.State, point: CGPoint) {
    guard let surface else { return }
    let scale = contentScaleFactor
    switch state {
    case .began:
      _ = becomeFirstResponder()
      ghostty_surface_mouse_pos(surface, point.x * scale, point.y * scale, GHOSTTY_MODS_NONE)
      _ = ghostty_surface_mouse_button(surface, GHOSTTY_MOUSE_PRESS, GHOSTTY_MOUSE_LEFT, GHOSTTY_MODS_NONE)
      requestDraw(for: 0.45)
    case .changed:
      ghostty_surface_mouse_pos(surface, point.x * scale, point.y * scale, GHOSTTY_MODS_NONE)
      requestDraw(for: 0.45)
    case .ended, .cancelled:
      _ = ghostty_surface_mouse_button(surface, GHOSTTY_MOUSE_RELEASE, GHOSTTY_MOUSE_LEFT, GHOSTTY_MODS_NONE)
      requestDraw(for: 0.45)
      editMenuInteraction.presentEditMenu(
        with: UIEditMenuConfiguration(identifier: nil, sourcePoint: point)
      )
    default: break
    }
  }

  func editMenuInteraction(
    _ interaction: UIEditMenuInteraction,
    menuFor configuration: UIEditMenuConfiguration,
    suggestedActions: [UIMenuElement]
  ) -> UIMenu? {
    UIMenu(children: suggestedActions)
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    resizeSurfaceIfNeeded()
  }

  private func resizeSurfaceIfNeeded() {
    guard let surface, bounds.width > 0, bounds.height > 0 else { return }
    let scale = displayScale
    guard bounds.size != lastSize || abs(scale - lastScale) > 0.001 else { return }
    lastSize = bounds.size
    lastScale = scale
    contentScaleFactor = scale
    // Ghostty sizes its IOSurface from layer bounds × contentsScale. Repair the
    // layer first so the first resized frame is native-resolution, too.
    layoutRendererLayers(scale: scale)
    ghostty_surface_set_content_scale(surface, scale, scale)
    ghostty_surface_set_size(surface, UInt32(bounds.width * scale), UInt32(bounds.height * scale))
    requestDraw(for: 0.5)
    reportGridSize()
  }

  private var displayScale: CGFloat {
    window?.screen.scale ?? UIScreen.main.scale
  }

  private func reportGridSize() {
    guard let surface else { return }
    let size = ghostty_surface_size(surface)
    guard size.columns > 0, size.rows > 0 else { return }
    onResize?(Int(size.columns), Int(size.rows))
  }

  private func layoutRendererLayers(scale: CGFloat) {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    layer.sublayers?.forEach {
      $0.frame = bounds
      $0.contentsScale = scale
    }
    CATransaction.commit()
  }

  override var accessibilityValue: String? {
    get { visibleText() }
    set {}
  }

  private func visibleText() -> String {
    guard let surface else { return "Ghostty surface unavailable" }
    let size = ghostty_surface_size(surface)
    guard size.columns > 0, size.rows > 0 else { return "Ghostty surface has zero grid" }
    let selection = ghostty_selection_s(
      top_left: ghostty_point_s(
        tag: GHOSTTY_POINT_VIEWPORT,
        coord: GHOSTTY_POINT_COORD_TOP_LEFT,
        x: 0,
        y: 0
      ),
      bottom_right: ghostty_point_s(
        tag: GHOSTTY_POINT_VIEWPORT,
        coord: GHOSTTY_POINT_COORD_BOTTOM_RIGHT,
        x: UInt32(size.columns - 1),
        y: UInt32(size.rows - 1)
      ),
      rectangle: false
    )
    var text = ghostty_text_s()
    guard ghostty_surface_read_text(surface, selection, &text), let bytes = text.text else {
      return "Empty terminal"
    }
    let value = String(
      decoding: UnsafeRawBufferPointer(start: bytes, count: Int(text.text_len)),
      as: UTF8.self
    ).trimmingCharacters(in: .whitespacesAndNewlines)
    ghostty_surface_free_text(surface, &text)
    return value.isEmpty ? "Empty terminal" : value
  }
}

public final class GhosttyTerminalView: UIView, UIScrollViewDelegate, UIGestureRecognizerDelegate {
  public var onData: ((String) -> Void)?
  public var onSizeChange: ((Int, Int) -> Void)?
  public var onFocusChange: ((Bool) -> Void)?

  private enum ScrollMode: Equatable {
    case local
    case virtualMouseWheel
    case virtualAltArrows
  }

  private static let virtualScrollHeight: CGFloat = 200_000
  private static let virtualScrollCenterY: CGFloat = 100_000
  private static let scrollToBottomSize: CGFloat = 40

  private let terminalView: GhosttySurface
  private let scrollView = TerminalScrollView()
  private let viewportGuide = UILayoutGuide()
  private let hapticLight = UIImpactFeedbackGenerator(style: .light)
  // ghostty applies backpressure when replay outruns parsing, so feed it off main.
  private let feedQueue = DispatchQueue(
    label: "dev.tamagui.team-machine.ghostty-feed",
    qos: .userInitiated
  )
  private var bottomConstraint: NSLayoutConstraint!
  private var avoidKeyboard = true
  private var showFloatingBar = false
  private var isSurfaceFocused = false
  private var keyboardOverlap: CGFloat = 0
  private var fontSize: CGFloat = 13
  private var theme: TermTheme?

  private var scrollMode: ScrollMode = .local
  private var scrollbarState: TerminalScrollbarState = .zero
  private var pendingScrollbarState: TerminalScrollbarState?
  private var syncedMaxRow: Int = 0
  private var lastCommittedRow: Int = 0
  private var lastCommittedAtBottom = true
  private var lastVirtualOffsetY: CGFloat = virtualScrollCenterY
  private var virtualRowRemainderPt: CGFloat = 0
  private var altScreenScrolledUpTicks: Int = 0
  private var altScrollToBottomGeneration: UInt64 = 0
  private var isSyncingScrollView = false
  private var isProgrammaticScrollAnimation = false
  private var virtualEmissionSuppressed = false
  private var isScrollToBottomVisible = false
  private var lastSyncedScrollBoundsSize = CGSize.zero

  private lazy var tapGesture: UITapGestureRecognizer = {
    let gesture = UITapGestureRecognizer(target: self, action: #selector(handleTap(_:)))
    gesture.delegate = self
    gesture.cancelsTouchesInView = false
    return gesture
  }()

  private lazy var longPressGesture: UILongPressGestureRecognizer = {
    let gesture = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress(_:)))
    gesture.minimumPressDuration = 0.45
    gesture.delegate = self
    return gesture
  }()

  private lazy var scrollToBottomContainer: UIVisualEffectView = {
    let pill = TerminalKeyboardStyle.makeGlassPillView(
      interactive: true,
      tint: nil,
      cornerRadius: Self.scrollToBottomSize / 2
    )
    pill.overrideUserInterfaceStyle = .dark
    let button = UIButton(type: .system)
    button.translatesAutoresizingMaskIntoConstraints = false
    button.setImage(
      UIImage(systemName: "arrow.down")?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 15, weight: .semibold)
      ),
      for: .normal
    )
    button.tintColor = .label
    button.accessibilityIdentifier = "Terminal-ScrollToBottom"
    button.accessibilityLabel = "Scroll to bottom"
    button.addAction(UIAction { [weak self] _ in
      self?.scrollToBottomTapped()
    }, for: .touchUpInside)
    pill.contentView.addSubview(button)
    NSLayoutConstraint.activate([
      button.topAnchor.constraint(equalTo: pill.contentView.topAnchor),
      button.bottomAnchor.constraint(equalTo: pill.contentView.bottomAnchor),
      button.leadingAnchor.constraint(equalTo: pill.contentView.leadingAnchor),
      button.trailingAnchor.constraint(equalTo: pill.contentView.trailingAnchor),
    ])
    pill.isHidden = true
    pill.alpha = 0
    pill.isUserInteractionEnabled = false
    pill.transform = CGAffineTransform(translationX: 0, y: 8).scaledBy(x: 0.84, y: 0.84)
    return pill
  }()

  private lazy var floatingBar: TerminalFloatingBarView = {
    let bar = TerminalFloatingBarView()
    bar.onSendVirtualKey = { [weak self] key in self?.terminalView.sendVirtualKey(key) }
    bar.onSendControlChord = { [weak self] ch in self?.terminalView.sendControlChord(ch) }
    bar.onOpenControlPad = { [weak self] in self?.terminalView.focus(mode: .controlPad) }
    bar.onOpenKeyboard = { [weak self] in self?.terminalView.focus(mode: .typing) }
    bar.isHidden = true
    bar.alpha = 0
    return bar
  }()

  public override init(frame: CGRect) {
    terminalView = GhosttySurface(runtime: .shared, fontSize: 13)
    super.init(frame: frame)
    backgroundColor = .black
    clipsToBounds = true
    terminalView.translatesAutoresizingMaskIntoConstraints = false
    terminalView.onWrite = { [weak self] data in
      self?.onData?(data.base64EncodedString())
    }
    terminalView.onResize = { [weak self] cols, rows in
      self?.onSizeChange?(cols, rows)
    }
    terminalView.onFocus = { [weak self] focused in
      self?.isSurfaceFocused = focused
      self?.updateFloatingBarVisibility(animated: true)
      self?.onFocusChange?(focused)
    }
    terminalView.onScrollbarChange = { [weak self] state in
      self?.applyScrollbarState(state, forceSnapToBottom: false)
    }
    terminalView.onTerminalModesChange = { [weak self] modes, didReset in
      self?.handleTerminalModesChange(modes, didReset: didReset)
    }
    terminalView.onUserKeystroke = { [weak self] in
      self?.handleUserKeystroke()
    }

    scrollView.translatesAutoresizingMaskIntoConstraints = false
    scrollView.backgroundColor = .clear
    scrollView.isOpaque = false
    scrollView.delegate = self
    scrollView.alwaysBounceVertical = true
    scrollView.alwaysBounceHorizontal = false
    scrollView.showsHorizontalScrollIndicator = false
    scrollView.showsVerticalScrollIndicator = true
    scrollView.indicatorStyle = .white
    scrollView.decelerationRate = .normal
    scrollView.contentInsetAdjustmentBehavior = .never
    scrollView.delaysContentTouches = false
    scrollView.canCancelContentTouches = true
    scrollView.isAccessibilityElement = false
    scrollView.addGestureRecognizer(tapGesture)
    scrollView.addGestureRecognizer(longPressGesture)

    addLayoutGuide(viewportGuide)
    addSubview(terminalView)
    addSubview(scrollView)
    addSubview(scrollToBottomContainer)
    addSubview(floatingBar)

    bottomConstraint = viewportGuide.bottomAnchor.constraint(equalTo: bottomAnchor)
    NSLayoutConstraint.activate([
      viewportGuide.leadingAnchor.constraint(equalTo: leadingAnchor),
      viewportGuide.trailingAnchor.constraint(equalTo: trailingAnchor),
      viewportGuide.topAnchor.constraint(equalTo: topAnchor),
      bottomConstraint,

      terminalView.leadingAnchor.constraint(equalTo: viewportGuide.leadingAnchor),
      terminalView.trailingAnchor.constraint(equalTo: viewportGuide.trailingAnchor),
      terminalView.topAnchor.constraint(equalTo: viewportGuide.topAnchor),
      terminalView.bottomAnchor.constraint(equalTo: viewportGuide.bottomAnchor),

      scrollView.leadingAnchor.constraint(equalTo: viewportGuide.leadingAnchor),
      scrollView.trailingAnchor.constraint(equalTo: viewportGuide.trailingAnchor),
      scrollView.topAnchor.constraint(equalTo: viewportGuide.topAnchor),
      scrollView.bottomAnchor.constraint(equalTo: viewportGuide.bottomAnchor),

      scrollToBottomContainer.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -2),
      scrollToBottomContainer.bottomAnchor.constraint(equalTo: viewportGuide.bottomAnchor, constant: -10),
      scrollToBottomContainer.widthAnchor.constraint(equalToConstant: Self.scrollToBottomSize),
      scrollToBottomContainer.heightAnchor.constraint(equalToConstant: Self.scrollToBottomSize),

      floatingBar.leadingAnchor.constraint(equalTo: leadingAnchor),
      floatingBar.trailingAnchor.constraint(equalTo: trailingAnchor),
      floatingBar.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -8),
    ])
    NotificationCenter.default.addObserver(
      self,
      selector: #selector(keyboardWillChangeFrame(_:)),
      name: UIResponder.keyboardWillChangeFrameNotification,
      object: nil
    )
    isAccessibilityElement = false
  }

  public required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  deinit { NotificationCenter.default.removeObserver(self) }

  public override func layoutSubviews() {
    super.layoutSubviews()
    let scrollSize = scrollView.bounds.size
    if scrollSize != lastSyncedScrollBoundsSize && scrollSize.width > 0 && scrollSize.height > 0 {
      lastSyncedScrollBoundsSize = scrollSize
      if !isScrollInteracting {
        switch scrollMode {
        case .local:
          syncLocalScrollMetrics(snapToBottom: !scrollbarState.isScrolledUp)
        case .virtualMouseWheel, .virtualAltArrows:
          configureVirtualScrollGeometry()
        }
      }
    }
  }

  private var isScrollInteracting: Bool {
    scrollView.isDragging || scrollView.isDecelerating || isProgrammaticScrollAnimation
  }

  private func desiredScrollMode() -> ScrollMode {
    let modes = terminalView.terminalModes
    if modes.alternateScreen {
      if modes.mouseReporting || (terminalView.isMouseCaptured && !modes.mouseX10Only) {
        return .virtualMouseWheel
      }
      if modes.alternateScroll {
        return .virtualAltArrows
      }
      return .local
    }
    if scrollbarState.hasLocalScrollback {
      return .local
    }
    if modes.mouseReporting || (terminalView.isMouseCaptured && !modes.mouseX10Only) {
      return .virtualMouseWheel
    }
    return .local
  }

  /// Immediately halt any active virtual coasting or arrow/wheel burst so
  /// exiting less/Codex mid-fling never leaks trailing sequences into the shell.
  private func stopVirtualScrollingImmediately() {
    virtualRowRemainderPt = 0
    altScrollToBottomGeneration &+= 1
    guard scrollMode != .local else { return }
    if scrollView.isDragging {
      virtualEmissionSuppressed = true
    } else if scrollView.isDecelerating {
      isSyncingScrollView = true
      scrollView.setContentOffset(scrollView.contentOffset, animated: false)
      lastVirtualOffsetY = scrollView.contentOffset.y
      isSyncingScrollView = false
      terminalView.setScrollHighRefresh(false)
    }
  }

  private func handleTerminalModesChange(_ modes: TerminalModeSnapshot, didReset: Bool) {
    if didReset || (!modes.alternateScreen && !modes.mouseReporting) {
      altScreenScrolledUpTicks = 0
      virtualRowRemainderPt = 0
      altScrollToBottomGeneration &+= 1
    }
    let nextMode = desiredScrollMode()
    if scrollMode != .local && nextMode != scrollMode {
      stopVirtualScrollingImmediately()
      if !scrollView.isDragging {
        configureScrollMode(nextMode)
      }
      updateScrollToBottomVisibility(animated: !didReset)
      return
    }
    refreshScrollModeIfNeeded()
    updateScrollToBottomVisibility(animated: !didReset)
  }

  private func handleUserKeystroke() {
    altScrollToBottomGeneration &+= 1
    if scrollMode != .local {
      stopVirtualScrollingImmediately()
    }
    if altScreenScrolledUpTicks > 0 {
      altScreenScrolledUpTicks = 0
      updateScrollToBottomVisibility(animated: true)
    }
  }

  private func refreshScrollModeIfNeeded() {
    guard !isScrollInteracting else { return }
    let next = desiredScrollMode()
    guard next != scrollMode else { return }
    configureScrollMode(next)
  }

  private func configureScrollMode(_ next: ScrollMode) {
    scrollMode = next
    virtualRowRemainderPt = 0
    virtualEmissionSuppressed = false
    altScrollToBottomGeneration &+= 1
    applyOverscroll(0)
    switch next {
    case .local:
      altScreenScrolledUpTicks = 0
      scrollView.showsVerticalScrollIndicator = true
      syncLocalScrollMetrics(snapToBottom: !scrollbarState.isScrolledUp)
    case .virtualMouseWheel, .virtualAltArrows:
      if next == .virtualAltArrows {
        altScreenScrolledUpTicks = 0
      }
      scrollView.showsVerticalScrollIndicator = false
      configureVirtualScrollGeometry()
    }
    updateScrollToBottomVisibility(animated: true)
  }

  private func configureVirtualScrollGeometry() {
    let width = scrollView.bounds.width > 0 ? scrollView.bounds.width : max(bounds.width, 1)
    isSyncingScrollView = true
    scrollView.contentSize = CGSize(width: width, height: Self.virtualScrollHeight)
    scrollView.contentOffset = CGPoint(x: 0, y: Self.virtualScrollCenterY)
    lastVirtualOffsetY = Self.virtualScrollCenterY
    isSyncingScrollView = false
  }

  private func applyScrollbarState(_ state: TerminalScrollbarState, forceSnapToBottom: Bool) {
    let previous = scrollbarState
    scrollbarState = state
    let nextMode = desiredScrollMode()
    if scrollMode != .local && nextMode != scrollMode {
      stopVirtualScrollingImmediately()
      if !scrollView.isDragging {
        pendingScrollbarState = nil
        configureScrollMode(nextMode)
        return
      }
      pendingScrollbarState = state
      return
    }
    if isScrollInteracting {
      pendingScrollbarState = state
      return
    }
    if nextMode != scrollMode {
      configureScrollMode(nextMode)
      return
    }
    if scrollMode == .local {
      let snapToBottom = forceSnapToBottom
        || !state.isScrolledUp
        || (!previous.hasLocalScrollback && state.hasLocalScrollback)
      syncLocalScrollMetrics(snapToBottom: snapToBottom)
      updateScrollToBottomVisibility(animated: true)
    }
  }

  private func syncLocalScrollMetrics(snapToBottom: Bool) {
    let viewportWidth = scrollView.bounds.width > 0 ? scrollView.bounds.width : max(bounds.width, 1)
    let viewportHeight = scrollView.bounds.height > 0 ? scrollView.bounds.height : max(bounds.height, 1)
    let cellH = max(1, terminalView.cellHeightPoints)
    let maxRow = terminalView.terminalModes.alternateScreen ? 0 : scrollbarState.maxRow
    let contentHeight = viewportHeight + CGFloat(maxRow) * cellH
    let targetRow: Int
    if snapToBottom || maxRow == 0 {
      targetRow = maxRow
    } else {
      targetRow = max(0, min(maxRow, Int(min(scrollbarState.offset, UInt64(Int.max)))))
    }
    let targetOffsetY = CGFloat(targetRow) * cellH

    isSyncingScrollView = true
    syncedMaxRow = maxRow
    lastCommittedRow = targetRow
    lastCommittedAtBottom = targetRow >= maxRow
    if abs(scrollView.contentSize.width - viewportWidth) > 0.5
      || abs(scrollView.contentSize.height - contentHeight) > 0.5
    {
      scrollView.contentSize = CGSize(width: viewportWidth, height: contentHeight)
    }
    if abs(scrollView.contentOffset.y - targetOffsetY) > 0.5 || scrollView.contentOffset.x != 0 {
      scrollView.contentOffset = CGPoint(x: 0, y: targetOffsetY)
    }
    isSyncingScrollView = false
  }

  private func applyOverscroll(_ overscrollY: CGFloat) {
    let clamped = max(-120, min(120, overscrollY))
    if abs(clamped) > 0.25 {
      terminalView.transform = CGAffineTransform(translationX: 0, y: clamped)
    } else if terminalView.transform != .identity {
      terminalView.transform = .identity
    }
  }

  private func shouldShowScrollToBottom() -> Bool {
    switch scrollMode {
    case .local:
      return scrollbarState.hasLocalScrollback && (syncedMaxRow - lastCommittedRow) >= 2
    case .virtualMouseWheel:
      return altScreenScrolledUpTicks >= 1
    case .virtualAltArrows:
      return false
    }
  }

  private func updateScrollToBottomVisibility(animated: Bool) {
    setScrollToBottomVisible(shouldShowScrollToBottom(), animated: animated)
  }

  private func setScrollToBottomVisible(_ visible: Bool, animated: Bool) {
    guard visible != isScrollToBottomVisible else { return }
    isScrollToBottomVisible = visible
    if visible {
      scrollToBottomContainer.isHidden = false
      scrollToBottomContainer.isUserInteractionEnabled = true
      if animated {
        UIView.animate(
          withDuration: 0.22,
          delay: 0,
          usingSpringWithDamping: 0.86,
          initialSpringVelocity: 0.6,
          options: [.beginFromCurrentState, .allowUserInteraction]
        ) {
          self.scrollToBottomContainer.alpha = 1
          self.scrollToBottomContainer.transform = .identity
        }
      } else {
        scrollToBottomContainer.alpha = 1
        scrollToBottomContainer.transform = .identity
      }
    } else {
      scrollToBottomContainer.isUserInteractionEnabled = false
      let hiddenTransform = CGAffineTransform(translationX: 0, y: 8).scaledBy(x: 0.84, y: 0.84)
      if animated {
        UIView.animate(
          withDuration: 0.16,
          delay: 0,
          options: [.beginFromCurrentState, .curveEaseIn]
        ) {
          self.scrollToBottomContainer.alpha = 0
          self.scrollToBottomContainer.transform = hiddenTransform
        } completion: { _ in
          if !self.isScrollToBottomVisible {
            self.scrollToBottomContainer.isHidden = true
          }
        }
      } else {
        scrollToBottomContainer.alpha = 0
        scrollToBottomContainer.transform = hiddenTransform
        scrollToBottomContainer.isHidden = true
      }
    }
  }

  private func scrollToBottomTapped() {
    hapticLight.impactOccurred(intensity: 0.7)
    switch scrollMode {
    case .local:
      guard scrollbarState.hasLocalScrollback else { return }
      setScrollToBottomVisible(false, animated: true)
      let cellH = max(1, terminalView.cellHeightPoints)
      let targetY = min(
        CGFloat(syncedMaxRow) * cellH,
        max(0, scrollView.contentSize.height - scrollView.bounds.height)
      )
      if abs(scrollView.contentOffset.y - targetY) < 0.5 {
        lastCommittedRow = syncedMaxRow
        lastCommittedAtBottom = true
        terminalView.scrollToRow(scrollbarState.maxRow, atBottom: true)
        finishScrollInteraction()
        return
      }
      terminalView.setScrollHighRefresh(true)
      isProgrammaticScrollAnimation = true
      scrollView.setContentOffset(CGPoint(x: 0, y: targetY), animated: true)
    case .virtualMouseWheel:
      isSyncingScrollView = true
      scrollView.setContentOffset(scrollView.contentOffset, animated: false)
      lastVirtualOffsetY = scrollView.contentOffset.y
      isSyncingScrollView = false
      let totalTicks = min(max(altScreenScrolledUpTicks + 48, 64), 240)
      altScreenScrolledUpTicks = 0
      virtualRowRemainderPt = 0
      setScrollToBottomVisible(false, animated: true)
      altScrollToBottomGeneration &+= 1
      sendWheelDownBurst(remaining: totalTicks, generation: altScrollToBottomGeneration)
    case .virtualAltArrows:
      setScrollToBottomVisible(false, animated: true)
    }
  }

  private func sendWheelDownBurst(remaining: Int, generation: UInt64) {
    guard remaining > 0,
          generation == altScrollToBottomGeneration,
          scrollMode == .virtualMouseWheel,
          desiredScrollMode() == .virtualMouseWheel
    else { return }
    let batch = min(remaining, 24)
    terminalView.sendMouseWheel(rows: batch)
    let next = remaining - batch
    if next > 0 {
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.012) { [weak self] in
        self?.sendWheelDownBurst(remaining: next, generation: generation)
      }
    }
  }

  // MARK: - UIScrollViewDelegate

  public func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
    altScrollToBottomGeneration &+= 1
    isProgrammaticScrollAnimation = false
    virtualEmissionSuppressed = false
    terminalView.setScrollHighRefresh(true)
  }

  public func scrollViewDidScroll(_ scrollView: UIScrollView) {
    guard !isSyncingScrollView else { return }
    switch scrollMode {
    case .local:
      let cellH = max(1, terminalView.cellHeightPoints)
      let maxRow = syncedMaxRow
      let maxOffsetY = CGFloat(maxRow) * cellH
      let offsetY = scrollView.contentOffset.y

      let overscrollY: CGFloat
      if offsetY < 0 {
        overscrollY = -offsetY
      } else if offsetY > maxOffsetY {
        overscrollY = maxOffsetY - offsetY
      } else {
        overscrollY = 0
      }
      applyOverscroll(overscrollY)

      if maxRow > 0 {
        let clampedY = max(0, min(maxOffsetY, offsetY))
        let targetRow = max(0, min(maxRow, Int((clampedY / cellH).rounded())))
        let atBottom = targetRow >= maxRow
        if targetRow != lastCommittedRow || atBottom != lastCommittedAtBottom {
          lastCommittedRow = targetRow
          lastCommittedAtBottom = atBottom
          terminalView.isScrolledUp = !atBottom
          terminalView.scrollToRow(targetRow, atBottom: atBottom)
        }
      }
      updateScrollToBottomVisibility(animated: true)

    case .virtualMouseWheel, .virtualAltArrows:
      let offsetY = scrollView.contentOffset.y
      let deltaY = offsetY - lastVirtualOffsetY
      lastVirtualOffsetY = offsetY
      if virtualEmissionSuppressed {
        return
      }
      let activeMode = desiredScrollMode()
      if activeMode != scrollMode {
        stopVirtualScrollingImmediately()
        if !scrollView.isDragging {
          configureScrollMode(activeMode)
        }
        return
      }
      guard abs(deltaY) > 0.001 else { return }
      virtualRowRemainderPt += deltaY
      let stepPt = scrollMode == .virtualMouseWheel
        ? max(18, terminalView.cellHeightPoints * 2.5)
        : max(10, terminalView.cellHeightPoints)
      let steps = Int(trunc(virtualRowRemainderPt / stepPt))
      if steps != 0 {
        virtualRowRemainderPt -= CGFloat(steps) * stepPt
        if scrollMode == .virtualMouseWheel {
          terminalView.sendMouseWheel(rows: steps)
          if steps < 0 {
            altScreenScrolledUpTicks += abs(steps)
          } else {
            altScreenScrolledUpTicks = max(0, altScreenScrolledUpTicks - steps)
          }
          updateScrollToBottomVisibility(animated: true)
        } else {
          terminalView.sendAltScrollArrows(rows: steps)
        }
      }
    }
  }

  public func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool) {
    if !decelerate {
      finishScrollInteraction()
    }
  }

  public func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) {
    finishScrollInteraction()
  }

  public func scrollViewDidEndScrollingAnimation(_ scrollView: UIScrollView) {
    isProgrammaticScrollAnimation = false
    finishScrollInteraction()
  }

  public func scrollViewShouldScrollToTop(_ scrollView: UIScrollView) -> Bool {
    guard scrollMode == .local && scrollbarState.hasLocalScrollback else { return false }
    terminalView.setScrollHighRefresh(true)
    isProgrammaticScrollAnimation = true
    return true
  }

  public func scrollViewDidScrollToTop(_ scrollView: UIScrollView) {
    isProgrammaticScrollAnimation = false
    finishScrollInteraction()
  }

  private func finishScrollInteraction() {
    terminalView.setScrollHighRefresh(false)
    applyOverscroll(0)
    switch scrollMode {
    case .local:
      if let pending = pendingScrollbarState {
        pendingScrollbarState = nil
        let snapToBottom = lastCommittedAtBottom
        applyScrollbarState(pending, forceSnapToBottom: snapToBottom)
      } else if lastCommittedAtBottom && scrollbarState.hasLocalScrollback {
        terminalView.scrollToRow(scrollbarState.maxRow, atBottom: true)
      }
      refreshScrollModeIfNeeded()
      updateScrollToBottomVisibility(animated: true)
    case .virtualMouseWheel, .virtualAltArrows:
      virtualRowRemainderPt = 0
      virtualEmissionSuppressed = false
      if let pending = pendingScrollbarState {
        pendingScrollbarState = nil
        scrollbarState = pending
      }
      let nextMode = desiredScrollMode()
      if nextMode != scrollMode {
        configureScrollMode(nextMode)
      } else {
        configureVirtualScrollGeometry()
        updateScrollToBottomVisibility(animated: true)
      }
    }
  }

  // MARK: - Gestures

  @objc private func handleTap(_ gesture: UITapGestureRecognizer) {
    guard gesture.state == .ended else { return }
    let point = gesture.location(in: terminalView)
    terminalView.handleTap(at: point)
  }

  @objc private func handleLongPress(_ gesture: UILongPressGestureRecognizer) {
    let point = gesture.location(in: terminalView)
    switch gesture.state {
    case .began:
      scrollView.isScrollEnabled = false
      terminalView.handleSelection(state: .began, point: point)
    case .changed:
      terminalView.handleSelection(state: .changed, point: point)
    case .ended, .cancelled, .failed:
      terminalView.handleSelection(state: gesture.state, point: point)
      scrollView.isScrollEnabled = true
    default:
      break
    }
  }

  public func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
    // Tapping during active momentum arrests deceleration without popping up the keyboard.
    if scrollView.isDecelerating {
      return false
    }
    return true
  }

  @objc private func keyboardWillChangeFrame(_ note: Notification) {
    guard avoidKeyboard else { return resetKeyboardInset() }
    guard let window,
          let value = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? NSValue
    else { return }
    let keyboard = window.convert(value.cgRectValue, from: window.screen.coordinateSpace)
    let frame = convert(bounds, to: window)
    let overlap = max(0, frame.maxY - keyboard.minY)
    keyboardOverlap = overlap
    let targetInset = effectiveBottomInset()
    updateFloatingBarVisibility(animated: true)
    guard abs(bottomConstraint.constant + targetInset) > 0.5 else { return }
    bottomConstraint.constant = -targetInset
    let duration = note.userInfo?[UIResponder.keyboardAnimationDurationUserInfoKey] as? Double ?? 0.25
    let curve = note.userInfo?[UIResponder.keyboardAnimationCurveUserInfoKey] as? UInt ?? 7
    UIView.animate(
      withDuration: duration,
      delay: 0,
      options: [.beginFromCurrentState, UIView.AnimationOptions(rawValue: curve << 16)],
      animations: { self.layoutIfNeeded() }
    )
  }

  public func setActive(_ active: Bool) {
    terminalView.setActive(active)
  }

  public func setAvoidKeyboard(_ enabled: Bool) {
    avoidKeyboard = enabled
    if !enabled { resetKeyboardInset() }
  }

  public func setShowFloatingBar(_ enabled: Bool) {
    guard showFloatingBar != enabled else { return }
    showFloatingBar = enabled
    updateFloatingBarVisibility(animated: false)
    let targetInset = effectiveBottomInset()
    if abs(bottomConstraint.constant + targetInset) > 0.5 {
      bottomConstraint.constant = -targetInset
      layoutIfNeeded()
    }
  }

  private func effectiveBottomInset() -> CGFloat {
    if avoidKeyboard && keyboardOverlap > 0.5 {
      return keyboardOverlap
    }
    if showFloatingBar && !isSurfaceFocused {
      return TerminalFloatingBarView.bottomClearance
    }
    return 0
  }

  private func updateFloatingBarVisibility(animated: Bool) {
    let shouldShow = showFloatingBar && !isSurfaceFocused && keyboardOverlap <= 0.5
    let targetInset = effectiveBottomInset()
    let applyInset = {
      if abs(self.bottomConstraint.constant + targetInset) > 0.5 {
        self.bottomConstraint.constant = -targetInset
        self.layoutIfNeeded()
      }
    }
    if shouldShow {
      floatingBar.isHidden = false
      floatingBar.isUserInteractionEnabled = true
      if animated {
        UIView.animate(withDuration: 0.18, delay: 0, options: [.beginFromCurrentState, .curveEaseOut]) {
          self.floatingBar.alpha = 1
          self.floatingBar.transform = .identity
          applyInset()
        }
      } else {
        floatingBar.alpha = 1
        floatingBar.transform = .identity
        applyInset()
      }
    } else {
      floatingBar.isUserInteractionEnabled = false
      if animated {
        UIView.animate(withDuration: 0.14, delay: 0, options: [.beginFromCurrentState, .curveEaseIn], animations: {
          self.floatingBar.alpha = 0
          self.floatingBar.transform = CGAffineTransform(translationX: 0, y: 12)
        }, completion: { _ in
          if !self.showFloatingBar || self.isSurfaceFocused || self.keyboardOverlap > 0.5 {
            self.floatingBar.isHidden = true
          }
        })
      } else {
        floatingBar.alpha = 0
        floatingBar.transform = CGAffineTransform(translationX: 0, y: 12)
        floatingBar.isHidden = true
      }
    }
  }

  private func resetKeyboardInset() {
    keyboardOverlap = 0
    let targetInset = effectiveBottomInset()
    guard abs(bottomConstraint.constant + targetInset) > 0.5 else { return }
    bottomConstraint.constant = -targetInset
    layoutIfNeeded()
  }

  public func setFontSize(_ size: CGFloat) {
    guard size > 0, size != fontSize else { return }
    fontSize = size
    terminalView.update(fontSize: fontSize, theme: theme)
    if scrollMode == .local && !isScrollInteracting {
      syncLocalScrollMetrics(snapToBottom: !scrollbarState.isScrolledUp)
    }
  }

  public func applyTheme(_ theme: TermTheme) {
    guard theme != self.theme else { return }
    self.theme = theme
    if let color = UIColor(hex: theme.bg) {
      backgroundColor = color
    }
    let isLight = theme.keyboard == "light"
    let style: UIUserInterfaceStyle = isLight ? .light : .dark
    floatingBar.overrideUserInterfaceStyle = style
    scrollToBottomContainer.overrideUserInterfaceStyle = style
    scrollView.indicatorStyle = isLight ? .black : .white
    terminalView.update(fontSize: fontSize, theme: theme)
  }

  public func feed(base64: String) {
    guard !terminalView.isTornDown else { return }
    feedQueue.async { [weak self] in
      guard let self, !self.terminalView.isTornDown,
            let data = Data(base64Encoded: base64)
      else { return }
      self.terminalView.feed(data)
    }
  }

  public func teardown() {
    terminalView.beginTeardown()
    feedQueue.sync {}
    terminalView.finishTeardown()
  }

  public func paste() { terminalView.pasteFromPasteboard() }
  public func focus() { _ = terminalView.becomeFirstResponder() }
  public func blur() { _ = terminalView.resignFirstResponder() }
}

private extension UIColor {
  convenience init?(hex: String) {
    var value = hex.trimmingCharacters(in: .whitespacesAndNewlines)
    if value.hasPrefix("#") { value.removeFirst() }
    guard value.count == 6, let rgb = UInt32(value, radix: 16) else { return nil }
    self.init(
      red: CGFloat((rgb >> 16) & 0xff) / 255,
      green: CGFloat((rgb >> 8) & 0xff) / 255,
      blue: CGFloat(rgb & 0xff) / 255,
      alpha: 1
    )
  }
}
