import AppKit
import QuickLookUI
import SwiftUI

public struct SharedFile: View {
  let uri: String
  let title: String

  public var body: some View { FileProxy(uri: uri, title: title) }
}

public struct QuickLookButton: View {
  let onPreview: () -> Void

  public var body: some View {
    Button(action: onPreview) { Image(systemName: "eye") }
      .controlSize(.small)
      .accessibilityLabel("Quick Look")
      .help("Quick Look")
  }
}

@MainActor final class ImageFilePreview: PeachModule {
  private weak var sourceWindow: NSWindow?
  private lazy var control = FilePathControl()
  private var request = 0

  init() {}

  func begin() -> Int {
    request += 1
    sourceWindow = NSApp.keyWindow
    return request
  }

  func show(_ ticket: Int, _ uri: String, _ title: String) {
    guard ticket == request, NSApp.isActive, let window = sourceWindow,
          window === NSApp.keyWindow, let url = URL(string: uri), url.isFileURL,
          let content = window.contentView else { return }
    if control.superview !== content {
      control.removeFromSuperview()
      content.addSubview(control)
    }
    control.restoreFocus = window.firstResponder
    control.show(url, title: title)
    control.openPreview()
  }
}

private struct FileProxy: NSViewRepresentable {
  let uri: String
  let title: String

  func makeNSView(context: Context) -> FilePathControl { FilePathControl() }

  func updateNSView(_ view: FilePathControl, context: Context) {
    let url = URL(string: uri)
    view.show(url?.isFileURL == true ? url : nil, title: title)
  }
}

private final class FilePathControl: NSPathControl, NSPathControlDelegate, QLPreviewPanelDataSource, NSServicesMenuRequestor {
  weak var restoreFocus: NSResponder?
  private var file: URL?
  private weak var preview: QLPreviewPanel?

  init() {
    super.init(frame: .zero)
    isEditable = false
    focusRingType = .default
    delegate = self
    target = self
    action = #selector(selectFile)
    doubleAction = #selector(look)
    setDraggingSourceOperationMask(.copy, forLocal: false)
    setDraggingSourceOperationMask(.copy, forLocal: true)
    NSApp.registerServicesMenuSendTypes([.fileURL], returnTypes: [])
  }

  required init?(coder: NSCoder) { fatalError() }

  func show(_ url: URL?, title: String) {
    if file == url && pathItems.first?.title == title { return }
    file = url
    self.url = url
    let item = pathItems.last ?? NSPathControlItem()
    item.title = title
    item.image = url.map { NSWorkspace.shared.icon(forFile: $0.path) }
    pathItems = [item]
    isEnabled = url != nil
    setAccessibilityLabel(title)
    toolTip = url == nil ? nil : "Quick Look " + title
    preview?.reloadData()
  }

  func pathControl(_ pathControl: NSPathControl, shouldDrag item: NSPathControlItem, with pasteboard: NSPasteboard) -> Bool {
    file != nil && item.url == file
  }

  override var acceptsFirstResponder: Bool { true }

  override func keyDown(with event: NSEvent) {
    if event.charactersIgnoringModifiers == " " && event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty {
      look()
    } else {
      super.keyDown(with: event)
    }
  }

  override func menu(for event: NSEvent) -> NSMenu? {
    guard file != nil else { return nil }
    window?.makeFirstResponder(self)
    let menu = NSMenu()
    for (title, action) in [("Quick Look", #selector(look)), ("Share…", #selector(shareFile)), ("Reveal in Finder", #selector(reveal))] {
      menu.addItem(withTitle: title, action: action, keyEquivalent: "").target = self
    }
    return menu
  }

  @objc private func selectFile() { window?.makeFirstResponder(self) }

  @objc private func look() {
    if let preview, preview.isVisible { preview.orderOut(nil) }
    else { openPreview() }
  }

  func openPreview() {
    guard file != nil, let window, window.makeFirstResponder(self), let panel = QLPreviewPanel.shared() else { return }
    panel.updateController()
    panel.makeKeyAndOrderFront(nil)
  }

  override func acceptsPreviewPanelControl(_ panel: QLPreviewPanel!) -> Bool { file != nil }

  override func beginPreviewPanelControl(_ panel: QLPreviewPanel!) {
    preview = panel
    panel.dataSource = self
    panel.reloadData()
  }

  override func endPreviewPanelControl(_ panel: QLPreviewPanel!) {
    panel.dataSource = nil
    preview = nil
    if let restoreFocus {
      if window?.firstResponder === self { window?.makeFirstResponder(restoreFocus) }
      self.restoreFocus = nil
      removeFromSuperview()
    }
  }

  func numberOfPreviewItems(in panel: QLPreviewPanel!) -> Int { file == nil ? 0 : 1 }
  func previewPanel(_ panel: QLPreviewPanel!, previewItemAt index: Int) -> QLPreviewItem! { file as NSURL? }

  @objc private func shareFile() {
    guard let file else { return }
    NSSharingServicePicker(items: [file]).show(relativeTo: bounds, of: self, preferredEdge: .minY)
  }

  @objc private func reveal() {
    if let file { NSWorkspace.shared.activateFileViewerSelecting([file]) }
  }

  override func validRequestor(forSendType send: NSPasteboard.PasteboardType?, returnType receive: NSPasteboard.PasteboardType?) -> Any? {
    if file != nil && send == .fileURL && receive == nil { return self }
    return super.validRequestor(forSendType: send, returnType: receive)
  }

  func writeSelection(to pasteboard: NSPasteboard, types: [NSPasteboard.PasteboardType]) -> Bool {
    guard let file, types.contains(.fileURL) else { return false }
    return pasteboard.writeObjects([file as NSURL])
  }
}
