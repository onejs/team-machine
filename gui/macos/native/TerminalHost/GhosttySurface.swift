#if os(macOS)
import AppKit
import GhosttyKit

final class GhosttySurface: NSView, NSTextInputClient {
  private(set) var surface: ghostty_surface_t?
  var onData: ((String) -> Void)?
  var onSizeChange: ((Int, Int) -> Void)?
  var onFocusChange: ((Bool) -> Void)?
  var onReady: (() -> Void)? {
    didSet { reportReady() }
  }
  var isScrolledUp = false

  private var fontSize = 13.0
  private var theme: TermTheme?
  private var configRevision = ""
  private var reportedReady = false
  private var clipboardAuthorized = false
  private var marked = ""
  private var selection = NSRange(location: NSNotFound, length: 0)
  private var keyText: String?

  override init(frame: NSRect) {
    super.init(frame: frame)
    wantsLayer = true
    setAccessibilityElement(true)
    setAccessibilityRole(.textArea)
    setAccessibilityLabel("Terminal")
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

  deinit { if let surface { ghostty_surface_free(surface) } }

  override var acceptsFirstResponder: Bool { true }
  override var isFlipped: Bool { true }

  override func layout() {
    super.layout()
    resizeSurface()
  }

  override func viewDidMoveToWindow() {
    super.viewDidMoveToWindow()
    resizeSurface()
    updateConfig()
  }

  override func viewDidChangeBackingProperties() {
    super.viewDidChangeBackingProperties()
    resizeSurface()
  }

  override func becomeFirstResponder() -> Bool {
    if let surface { ghostty_surface_set_focus(surface, true) }
    onFocusChange?(true)
    return true
  }

  override func resignFirstResponder() -> Bool {
    if let surface { ghostty_surface_set_focus(surface, false) }
    onFocusChange?(false)
    return true
  }

  func focus() { window?.makeFirstResponder(self) }
  func blur() { if window?.firstResponder === self { window?.makeFirstResponder(nil) } }

  func update(fontSize: Double, theme: TerminalTheme?) {
    self.fontSize = fontSize
    self.theme = theme.map { TermTheme(bg: $0.bg, fg: $0.fg, cursor: $0.cursor, ansi: $0.ansi, keyboard: $0.keyboard) }
    updateConfig()
  }

  func feed(base64: String) {
    guard let surface, let data = Data(base64Encoded: base64), !data.isEmpty else { return }
    data.withUnsafeBytes { bytes in
      if let address = bytes.bindMemory(to: CChar.self).baseAddress {
        ghostty_surface_write_output(surface, address, UInt(bytes.count))
      }
    }
  }

  @objc func paste(_ sender: Any?) { paste() }

  func paste() {
    guard let surface else { return }
    clipboardAuthorized = true
    defer { clipboardAuthorized = false }
    let action = "paste_from_clipboard"
    action.withCString { _ = ghostty_surface_binding_action(surface, $0, UInt(action.utf8.count)) }
  }

  func consumeClipboardReadAuthorization() -> Bool {
    defer { clipboardAuthorized = false }
    return clipboardAuthorized
  }

  @objc func copy(_ sender: Any?) {
    guard let surface else { return }
    let action = "copy_to_clipboard"
    action.withCString { _ = ghostty_surface_binding_action(surface, $0, UInt(action.utf8.count)) }
  }

  override func mouseDown(with event: NSEvent) {
    focus()
    sendMouse(event, state: GHOSTTY_MOUSE_PRESS)
  }

  override func mouseDragged(with event: NSEvent) { updateMouse(event) }
  override func mouseUp(with event: NSEvent) { sendMouse(event, state: GHOSTTY_MOUSE_RELEASE) }

  override func scrollWheel(with event: NSEvent) {
    guard let surface else { return }
    let precise = event.hasPreciseScrollingDeltas
    ghostty_surface_mouse_scroll(surface, event.scrollingDeltaX, event.scrollingDeltaY, precise ? 1 : 0)
  }

  override func keyDown(with event: NSEvent) {
    let composing = hasMarkedText()
    keyText = ""
    interpretKeyEvents([event])
    let inserted = keyText ?? ""
    keyText = nil
    if !inserted.isEmpty {
      sendKey(event, action: event.isARepeat ? GHOSTTY_ACTION_REPEAT : GHOSTTY_ACTION_PRESS, text: inserted)
    } else if !composing && !hasMarkedText() {
      let characters = event.characters(byApplyingModifiers: event.modifierFlags.subtracting(.control))
      sendKey(event, action: event.isARepeat ? GHOSTTY_ACTION_REPEAT : GHOSTTY_ACTION_PRESS, text: characters)
    }
  }

  override func keyUp(with event: NSEvent) { sendKey(event, action: GHOSTTY_ACTION_RELEASE, text: nil) }
  override func doCommand(by selector: Selector) {}

  func hasMarkedText() -> Bool { !marked.isEmpty }
  func markedRange() -> NSRange { hasMarkedText() ? NSRange(location: 0, length: marked.utf16.count) : NSRange(location: NSNotFound, length: 0) }
  func selectedRange() -> NSRange { selection }
  func validAttributesForMarkedText() -> [NSAttributedString.Key] { [] }
  func characterIndex(for point: NSPoint) -> Int { NSNotFound }
  func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? { nil }

  func setMarkedText(_ value: Any, selectedRange: NSRange, replacementRange: NSRange) {
    marked = (value as? NSAttributedString)?.string ?? value as? String ?? ""
    selection = selectedRange
    if let surface { marked.withCString { ghostty_surface_preedit(surface, $0, UInt(marked.utf8.count)) } }
  }

  func unmarkText() {
    marked = ""
    selection = NSRange(location: NSNotFound, length: 0)
    if let surface { ghostty_surface_preedit(surface, nil, 0) }
  }

  func insertText(_ value: Any, replacementRange: NSRange) {
    guard let text = (value as? NSAttributedString)?.string ?? value as? String else { return }
    unmarkText()
    if keyText != nil { keyText?.append(text) }
    else if let surface { text.withCString { ghostty_surface_text(surface, $0, UInt(text.utf8.count)) } }
  }

  func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
    guard let surface, let window else { return .zero }
    var x = 0.0, y = 0.0, width = 0.0, height = 0.0
    ghostty_surface_ime_point(surface, &x, &y, &width, &height)
    return window.convertToScreen(convert(NSRect(x: x, y: y, width: width, height: height), to: nil))
  }

  private func resizeSurface() {
    guard let window, bounds.width > 0, bounds.height > 0 else { return }
    if surface == nil, let app = GhosttyRuntime.shared.app {
      var config = ghostty_surface_config_new()
      config.platform_tag = GHOSTTY_PLATFORM_MACOS
      config.platform.macos.nsview = Unmanaged.passUnretained(self).toOpaque()
      config.userdata = config.platform.macos.nsview
      config.scale_factor = window.backingScaleFactor
      config.font_size = Float(fontSize)
      config.backend_type = GHOSTTY_BACKEND_EXTERNAL
      config.write_callback = { surface, bytes, count in
        guard let surface, let bytes, let user = ghostty_surface_userdata(surface) else { return }
        let view = Unmanaged<GhosttySurface>.fromOpaque(user).takeUnretainedValue()
        let payload = Data(bytes: bytes, count: count).base64EncodedString()
        DispatchQueue.main.async { [weak view] in view?.onData?(payload) }
      }
      config.resize_callback = { surface, columns, rows, _, _ in
        guard let surface, let user = ghostty_surface_userdata(surface) else { return }
        let view = Unmanaged<GhosttySurface>.fromOpaque(user).takeUnretainedValue()
        DispatchQueue.main.async { [weak view] in view?.onSizeChange?(Int(columns), Int(rows)) }
      }
      surface = ghostty_surface_new(app, &config)
      updateConfig()
      reportReady()
    }
    guard let surface else { return }
    ghostty_surface_set_content_scale(surface, window.backingScaleFactor, window.backingScaleFactor)
    if let display = window.screen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
      ghostty_surface_set_display_id(surface, display.uint32Value)
    }
    let pixels = convertToBacking(bounds).size
    ghostty_surface_set_size(surface, UInt32(pixels.width), UInt32(pixels.height))
  }

  private func reportReady() {
    guard surface != nil, !reportedReady, let onReady else { return }
    reportedReady = true
    onReady()
  }

  private func updateConfig() {
    guard let surface else { return }
    let transparent = window?.isOpaque == false
    let revision = ([String(fontSize), String(transparent), theme?.bg ?? "", theme?.fg ?? "", theme?.cursor ?? ""] + (theme?.ansi ?? [])).joined(separator: "|")
    guard configRevision != revision, let config = GhosttyRuntime.makeConfig(fontSize: fontSize, theme: theme, transparent: transparent) else { return }
    configRevision = revision
    ghostty_surface_update_config(surface, config)
    ghostty_config_free(config)
  }

  private func sendKey(_ event: NSEvent, action: ghostty_input_action_e, text: String?) {
    guard let surface else { return }
    var key = ghostty_input_key_s()
    key.action = action
    key.keycode = UInt32(event.keyCode)
    key.mods = modifiers(event.modifierFlags)
    key.consumed_mods = modifiers(event.modifierFlags.subtracting([.control, .command]))
    key.unshifted_codepoint = event.characters(byApplyingModifiers: [])?.unicodeScalars.first?.value ?? 0
    if let text, let value = text.unicodeScalars.first?.value, value >= 0x20, !(0xF700...0xF8FF).contains(value) {
      text.withCString {
        key.text = $0
        _ = ghostty_surface_key(surface, key)
      }
    } else {
      _ = ghostty_surface_key(surface, key)
    }
  }

  private func sendMouse(_ event: NSEvent, state: ghostty_input_mouse_state_e) {
    guard let surface else { return }
    updateMouse(event)
    _ = ghostty_surface_mouse_button(surface, state, GHOSTTY_MOUSE_LEFT, modifiers(event.modifierFlags))
  }

  private func updateMouse(_ event: NSEvent) {
    guard let surface else { return }
    let point = convert(event.locationInWindow, from: nil)
    ghostty_surface_mouse_pos(surface, point.x, point.y, modifiers(event.modifierFlags))
  }

  private func modifiers(_ flags: NSEvent.ModifierFlags) -> ghostty_input_mods_e {
    var value: UInt32 = 0
    if flags.contains(.shift) { value |= GHOSTTY_MODS_SHIFT.rawValue }
    if flags.contains(.control) { value |= GHOSTTY_MODS_CTRL.rawValue }
    if flags.contains(.option) { value |= GHOSTTY_MODS_ALT.rawValue }
    if flags.contains(.command) { value |= GHOSTTY_MODS_SUPER.rawValue }
    if flags.contains(.capsLock) { value |= GHOSTTY_MODS_CAPS.rawValue }
    return ghostty_input_mods_e(rawValue: value)
  }
}
#endif
