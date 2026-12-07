import SwiftUI
import TeamMachineTerminal

struct TerminalTheme: Codable {
  let bg: String
  let fg: String
  let cursor: String
  let ansi: [String]
  let keyboard: String
}

@MainActor private let terminals = NSMapTable<NSString, GhosttyTerminalView>.strongToWeakObjects()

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

private struct TerminalSurface: UIViewRepresentable {
  let props: Terminal

  final class Coordinator {
    let id: String
    var ready = false
    init(id: String) { self.id = id }
  }

  func makeCoordinator() -> Coordinator { Coordinator(id: props.instanceId) }

  func makeUIView(context: Context) -> GhosttyTerminalView {
    let view = GhosttyTerminalView(frame: .zero)
    terminals.setObject(view, forKey: props.instanceId as NSString)
    return view
  }

  func updateUIView(_ view: GhosttyTerminalView, context: Context) {
    view.onData = props.onData
    view.onSizeChange = props.onResize
    view.onFocusChange = props.onFocus
    view.setActive(props.active)
    view.setFontSize(props.fontSize)
    view.setAvoidKeyboard(props.avoidKeyboard)
    view.setShowFloatingBar(props.showFloatingBar)
    if let theme = props.theme {
      view.applyTheme(TermTheme(bg: theme.bg, fg: theme.fg, cursor: theme.cursor, ansi: theme.ansi, keyboard: theme.keyboard))
    }
    if !context.coordinator.ready {
      context.coordinator.ready = true
      props.onReady()
    }
  }

  static func dismantleUIView(_ view: GhosttyTerminalView, coordinator: Coordinator) {
    terminals.removeObject(forKey: coordinator.id as NSString)
    view.blur()
    view.onData = nil
    view.onSizeChange = nil
    view.onFocusChange = nil
    view.teardown()
  }
}
