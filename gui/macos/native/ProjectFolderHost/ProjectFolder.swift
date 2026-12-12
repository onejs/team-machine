import AppKit

@MainActor final class ProjectFolder: PeachModule {
  init() {}

  func choose() async -> String {
    let panel = NSOpenPanel()
    panel.title = "Choose a Project Folder"
    panel.prompt = "Use Folder"
    panel.canChooseDirectories = true
    panel.canChooseFiles = false
    panel.allowsMultipleSelection = false
    panel.canCreateDirectories = true

    let response: NSApplication.ModalResponse
    if let window = NSApp.keyWindow {
      response = await panel.beginSheetModal(for: window)
    } else {
      response = panel.runModal()
    }
    guard response == .OK else { return "" }
    return panel.url?.path ?? ""
  }
}
