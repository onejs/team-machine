import AppKit
import GhosttyKit

public struct TermTheme: Codable {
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

final class GhosttyRuntime {
  static let shared = GhosttyRuntime()

  private static let didBecomeActive = NSApplication.didBecomeActiveNotification
  private static let willResignActive = NSApplication.willResignActiveNotification
  private static var clipboardText: String { NSPasteboard.general.string(forType: .string) ?? "" }
  private static func ringBell() { NSSound.beep() }

  private let context = GhosttyRuntimeContext()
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
        DispatchQueue.main.async {
          guard let surface = view.surface else { return }
          let string = GhosttyRuntime.clipboardText
          string.withCString {
            // the native Paste action is the user confirmation. Complete this
            // one request directly so Ghostty never asks the PTY to approve it.
            ghostty_surface_complete_clipboard_request(surface, $0, state, true)
          }
        }
        return true
      },
      confirm_read_clipboard_cb: nil,
      write_clipboard_cb: { _, type, contents, count, confirm in
        guard type == GHOSTTY_CLIPBOARD_STANDARD, !confirm, let contents else { return }
        let plainText = UnsafeBufferPointer(start: contents, count: count).first { item in
          item.mime.map { String(cString: $0) } == "text/plain"
        }
        guard let text = plainText?.data else { return }
        let clipboard = NSPasteboard.general
        clipboard.clearContents()
        clipboard.setString(String(cString: text), forType: .string)
      },
      close_surface_cb: { _, _ in }
    )
    let app = ghostty_app_new(&runtime, config)
    self.app = app
    context.app = app

    NotificationCenter.default.addObserver(
      forName: Self.didBecomeActive,
      object: nil,
      queue: .main
    ) { [weak self] _ in
      if let app = self?.app { ghostty_app_set_focus(app, true) }
    }
    NotificationCenter.default.addObserver(
      forName: Self.willResignActive,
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

  static func makeConfig(fontSize: CGFloat, theme: TermTheme?, transparent: Bool = false) -> ghostty_config_t? {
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
      "copy-on-select = false",
      // touch pans always control the local viewport. terminal mouse reports
      // would send them into Claude instead and leave scrollback pinned.
      "mouse-reporting = false",
      "window-padding-x = 0",
      "window-padding-y = 0",
      // Ghostty's native byte-backed scrollback. This replaces the old hidden
      // parser + BufferLine splice path entirely.
      "scrollback-limit = 50000000",
    ]
    if transparent { lines.append("background-opacity = 0") }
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
      DispatchQueue.main.async {
        view.isScrolledUp = value.offset + value.len < value.total
      }
      return true
    case GHOSTTY_ACTION_RING_BELL:
      DispatchQueue.main.async {
        Self.ringBell()
      }
      return true
    case GHOSTTY_ACTION_QUIT_TIMER:
      return true
    default:
      return false
    }
  }

}
