import SwiftUI

struct TerminalTheme: Codable {
  let bg: String
  let fg: String
  let cursor: String
  let ansi: [String]
  let keyboard: String
}

@MainActor private let terminals = NSMapTable<NSString, GhosttySurface>.strongToWeakObjects()

@MainActor final class TerminalCommands: PeachModule {
  init() {}

  func feed(_ id: String, _ base64: String) { terminals.object(forKey: id as NSString)?.feed(base64: base64) }
  func paste(_ id: String) { terminals.object(forKey: id as NSString)?.paste() }
  func focus(_ id: String) { terminals.object(forKey: id as NSString)?.focus() }
  func blur(_ id: String) { terminals.object(forKey: id as NSString)?.blur() }
}

public struct Terminal: View {
  let instanceId: String
  let active: Bool
  let fontSize: Double
  let avoidKeyboard: Bool
  let showFloatingBar: Bool
  let theme: TerminalTheme?
  let onData: (String) -> Void
  let onResize: (Int, Int) -> Void
  let onFocus: (Bool) -> Void
  let onReady: () -> Void

  public var body: some View { TerminalSurface(props: self) }
}

private struct TerminalSurface: NSViewRepresentable {
  let props: Terminal

  func makeCoordinator() -> String { props.instanceId }

  func makeNSView(context: Context) -> GhosttySurface {
    let view = GhosttySurface(frame: .zero)
    terminals.setObject(view, forKey: props.instanceId as NSString)
    return view
  }

  func updateNSView(_ view: GhosttySurface, context: Context) {
    view.onData = props.onData
    view.onSizeChange = props.onResize
    view.onFocusChange = props.onFocus
    view.onReady = props.onReady
    view.update(fontSize: props.fontSize, theme: props.theme)
  }

  static func dismantleNSView(_ view: GhosttySurface, coordinator: String) {
    terminals.removeObject(forKey: coordinator as NSString)
    view.onReady = nil
    view.blur()
    view.onData = nil
    view.onSizeChange = nil
    view.onFocusChange = nil
  }
}
