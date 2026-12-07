import AppKit

private let directDownloadBundleId = "dev.teammachine.one-v3"
private let suppressedKey = "TeamMachineMoveToApplicationsSuppressed"

// offers to move the notarized direct download into /Applications and relaunch it there.
// the Mac App Store, Dev and QA builds differ in bundle identifier or carry no Sparkle feed.
@MainActor final class MoveToApplications: PeachModule {
  private var offered = false

  init() {}

  func offerIfNeeded() async {
    let bundle = Bundle.main
    guard
      !offered,
      bundle.bundleIdentifier == directDownloadBundleId,
      bundle.object(forInfoDictionaryKey: "SUFeedURL") != nil,
      !UserDefaults.standard.bool(forKey: suppressedKey)
    else { return }
    offered = true
    let source = bundle.bundleURL.standardizedFileURL
    let installed = Self.installDirectories
    guard !installed.contains(where: { source.path.hasPrefix($0.path + "/") }) else { return }
    let destination = Self.applicationsDirectory.appendingPathComponent(source.lastPathComponent)
    let replacing = FileManager.default.fileExists(atPath: destination.path)

    let alert = NSAlert()
    alert.messageText = "Move to Applications folder?"
    alert.informativeText = replacing
      ? "Team Machine is running from outside your Applications folder. Moving it replaces the copy already in Applications, then reopens it from there."
      : "Team Machine is running from outside your Applications folder. Move it there so it can keep itself up to date."
    alert.addButton(withTitle: "Move to Applications Folder")
    alert.addButton(withTitle: "Do Not Move")
    alert.showsSuppressionButton = true
    alert.suppressionButton?.title = "Do not ask again"
    let response = alert.runModal()
    if response != .alertFirstButtonReturn {
      if alert.suppressionButton?.state == .on { UserDefaults.standard.set(true, forKey: suppressedKey) }
      return
    }
    do {
      try await Self.install(source: source, destination: destination)
    } catch {
      let failure = NSAlert(error: error)
      failure.messageText = "Team Machine could not be moved"
      failure.runModal()
      return
    }
    Self.relaunch(destination)
  }

  private static var applicationsDirectory: URL { URL(filePath: "/Applications", directoryHint: .isDirectory) }

  private static var installDirectories: [URL] {
    [applicationsDirectory, FileManager.default.homeDirectoryForCurrentUser.appending(path: "Applications", directoryHint: .isDirectory)]
  }

  private static func install(source: URL, destination: URL) async throws {
    let manager = FileManager.default
    if let running = NSRunningApplication.runningApplications(withBundleIdentifier: directDownloadBundleId)
      .first(where: { $0.bundleURL?.standardizedFileURL == destination }) {
      running.terminate()
      for _ in 0..<50 where !running.isTerminated { try await Task.sleep(for: .milliseconds(100)) }
      guard running.isTerminated else { throw CocoaError(.fileWriteUnknown, userInfo: [NSLocalizedDescriptionKey: "The copy in Applications is still running."]) }
    }
    let replacing = manager.fileExists(atPath: destination.path)
    let writable = manager.isWritableFile(atPath: destination.deletingLastPathComponent().path)
    if writable {
      if replacing { try manager.trashItem(at: destination, resultingItemURL: nil) }
      try manager.copyItem(at: source, to: destination)
    } else {
      // a standard administrator prompt, run by the system's own authorization
      try await Task.detached { try copyAsAdministrator(source: source, destination: destination) }.value
    }
    // a copy keeps the download's quarantine, which would translocate the moved app again on relaunch
    clearQuarantine(destination)
    // the original is left behind on a read-only disk image and moved to the Trash elsewhere
    try? manager.trashItem(at: originalLocation(of: source), resultingItemURL: nil)
  }

  private static func clearQuarantine(_ root: URL) {
    let paths = [root.path] + (FileManager.default.enumerator(atPath: root.path)?.compactMap { ($0 as? String).map { root.appending(path: $0).path } } ?? [])
    for path in paths { removexattr(path, "com.apple.quarantine", XATTR_NOFOLLOW) }
  }

  // a quarantined app launched from Downloads runs from a read-only translocated mount of its real location
  private static func originalLocation(of url: URL) -> URL {
    typealias Original = @convention(c) (CFURL, UnsafeMutablePointer<Unmanaged<CFError>?>?) -> Unmanaged<CFURL>?
    guard
      let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "SecTranslocateCreateOriginalPathForURL"),
      let original = unsafeBitCast(symbol, to: Original.self)(url as CFURL, nil)?.takeRetainedValue()
    else { return url }
    return original as URL
  }

  private nonisolated static func copyAsAdministrator(source: URL, destination: URL) throws {
    let script = [
      "on run argv",
      "do shell script \"/bin/rm -rf \" & quoted form of item 2 of argv & \" && /usr/bin/ditto \" & quoted form of item 1 of argv & \" \" & quoted form of item 2 of argv with administrator privileges",
      "end run",
    ]
    let process = Process()
    process.executableURL = URL(filePath: "/usr/bin/osascript")
    process.arguments = script.flatMap { ["-e", $0] } + [source.path, destination.path]
    let errors = Pipe()
    process.standardError = errors
    try process.run()
    process.waitUntilExit()
    guard process.terminationStatus == 0 else {
      let text = String(decoding: errors.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
      throw CocoaError(.fileWriteNoPermission, userInfo: [NSLocalizedDescriptionKey: text.contains("User canceled") ? "Moving to Applications was canceled." : text])
    }
  }

  private static func relaunch(_ destination: URL) {
    // open after this process exits so the single running copy owns its state
    let process = Process()
    process.executableURL = URL(filePath: "/bin/sh")
    process.arguments = ["-c", "while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; exec /usr/bin/open \"$1\"", String(ProcessInfo.processInfo.processIdentifier), destination.path]
    try? process.run()
    NSApp.terminate(nil)
  }
}
