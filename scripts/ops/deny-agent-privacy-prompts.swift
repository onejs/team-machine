#!/usr/bin/env swift
// answers macOS privacy prompts that agents raise, and lists every other pending system prompt untouched.
// every removable-volume prompt gets "Allow": one unanswered request holds the whole removable-volume
// approval queue, so every open on that disk waits (docs/removable-volume-access.md). a fixed list of tool names kept missing the
// requester: an agent's scratch "probe" binary held stowe-64's queue for an hour on 2026-10-31.
// screen recording consent stays with the user. other agent prompts get "Don't Allow";
// the designated requirement (dev.team-machine.agent) keeps the answer across deploys.
// needs the CuaDriver daemon with Accessibility (docs/computer-use.md). when the driver cannot resolve a
// prompt's accessibility tree, it reads the screen instead (docs/removable-volume-access.md, 2026-11-11).
//
//   swift scripts/ops/deny-agent-privacy-prompts.swift          answer agent prompts, report the rest
//   swift scripts/ops/deny-agent-privacy-prompts.swift --dry    report only
import AppKit
import CoreGraphics
import CoreML
import Darwin
import Foundation
import ImageIO
import Vision

let dry = CommandLine.arguments.contains("--dry")

// macOS or a cache sweep can delete ~/Library/Caches/cua-driver under the live daemon (2026-10-30, stowe-64): it keeps
// listening on an unlinked socket nobody can reach. kickstart -k restarts the launchd service with a fresh socket.
let socketPath = NSHomeDirectory() + "/Library/Caches/cua-driver/cua-driver.sock"
if !dry && !FileManager.default.fileExists(atPath: socketPath) {
  let restart = Process()
  restart.executableURL = URL(fileURLWithPath: "/bin/launchctl")
  restart.arguments = ["kickstart", "-k", "gui/\(getuid())/com.team-machine.cua-driver"]
  try! restart.run()
  restart.waitUntilExit()
  for _ in 0..<50 where !FileManager.default.fileExists(atPath: socketPath) { Thread.sleep(forTimeInterval: 0.2) }
  print("cua-driver socket was missing; restarted the service")
}

func cua(_ tool: String, _ args: [String: Any]) -> [String: Any] {
  let process = Process()
  process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
  let json = String(data: try! JSONSerialization.data(withJSONObject: args), encoding: .utf8)!
  process.arguments = ["cua-driver", "call", tool, json]
  let out = Pipe()
  process.standardOutput = out
  try! process.run()
  let data = out.fileHandleForReading.readDataToEndOfFile()
  process.waitUntilExit()
  return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? ["refusal": "cua-driver gave no json"]
}

// a prompt whose accessibility tree cua-driver cannot tie to its window (ax_window_unresolved on macOS 27.2)
// has no elements to read or click, so the answerer reads the screen: it presses Allow only under a visible
// "removable volume" question, with the same desktop-pixel click docs/computer-use.md describes.
enum PromptImage {
  case iCloudSignIn
  case agentScreenRecording
  case removableVolume(question: String, button: (x: Int, y: Int)?)
}

func isICloudSignIn(_ text: String) -> Bool {
  text.contains("Sign in to iCloud") && text.contains("Enter the password for your Apple Account")
}

func isAgentScreenRecordingPrompt(_ text: String) -> Bool {
  let question = text.lowercased()
  return question.contains("tm-agent") && (question.contains("private window picker")
    || (question.contains("screen") && (question.contains("record") || question.contains("capture"))))
}

func reportScreenRecordingPrompt(_ window: Int) {
  print("window \(window): left for the user: tm-agent Screen Recording")
}

func textLines(in capture: [String: Any], within bounds: CGRect? = nil, level: VNRequestTextRecognitionLevel = .accurate) -> (image: CGImage, region: CGRect, lines: [(text: VNRecognizedText, box: CGRect)])? {
  guard let base64 = capture["screenshot_png_b64"] as? String,
        let data = Data(base64Encoded: base64),
        let source = CGImageSourceCreateWithData(data as CFData, nil),
        let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { return nil }
  let request = VNRecognizeTextRequest()
  request.recognitionLevel = level
  guard let devices = try? request.supportedComputeStageDevices[.main],
        let cpu = devices.first(where: { if case .cpu = $0 { return true }; return false })
  else { return nil }
  request.setComputeDevice(cpu, for: .main)
  request.usesLanguageCorrection = false
  if let bounds {
    let display = CGDisplayBounds(CGMainDisplayID())
    guard !bounds.isEmpty, display.contains(bounds) else { return nil }
    request.regionOfInterest = CGRect(
      x: (bounds.minX - display.minX) / display.width,
      y: (display.maxY - bounds.maxY) / display.height,
      width: bounds.width / display.width,
      height: bounds.height / display.height
    )
  }
  guard (try? VNImageRequestHandler(cgImage: image).perform([request])) != nil else { return nil }
  let lines = (request.results ?? []).compactMap { observation in
    observation.topCandidates(1).first.map { (text: $0, box: observation.boundingBox) }
  }.sorted { $0.box.maxY > $1.box.maxY }
  return (image, request.regionOfInterest, lines)
}

func imageShowsText(_ capture: [String: Any]) -> Bool {
  textLines(in: capture).map { !$0.lines.isEmpty } ?? true
}

func readPrompt(in capture: [String: Any], within bounds: CGRect? = nil) -> PromptImage? {
  // accurate OCR can compile neural engine models even with a CPU request. keep it for buttons and 1x misses.
  if bounds == nil, let quick = textLines(in: capture, level: .fast),
     isICloudSignIn(quick.lines.map { $0.text.string }.joined(separator: " ")) { return .iCloudSignIn }
  guard let (image, region, sorted) = textLines(in: capture, within: bounds) else { return nil }
  let text = sorted.map { $0.text.string }.joined(separator: " ")
  if isICloudSignIn(text) { return .iCloudSignIn }
  if isAgentScreenRecordingPrompt(text) { return .agentScreenRecording }
  guard let first = sorted.firstIndex(where: { $0.text.string.contains("would like") || $0.text.string.hasSuffix(" would") }) else { return nil }
  var block = [sorted[first]]
  for line in sorted[(first + 1)...] where abs(line.box.minX - block[0].box.minX) < 0.02 {
    if block.map({ $0.text.string }).joined(separator: " ").contains("removable volume") { break }
    let previous = block[block.count - 1].box
    guard previous.minY - line.box.maxY < min(previous.height, line.box.height) else { break }
    block.append(line)
  }
  let question = block.map { $0.text.string }.joined(separator: " ")
  guard question.contains("would like to"), question.contains("removable volume") else { return nil }
  // the window crop identifies the requester. only the matching desktop capture supplies a button.
  if bounds == nil { return .removableVolume(question: question, button: nil) }
  // Vision boxes are normalized with the origin at the bottom left. "Don't Allow" may share a line with "Allow".
  let area = block.map(\.box).reduce(CGRect.null) { $0.union($1) }
  let near = area.insetBy(dx: -0.1, dy: 0)
  let buttons = sorted.compactMap { line -> CGPoint? in
    let string = line.text.string
    let words = string.split(separator: " ")
    guard words.last == "Allow", words.count == 1 || words[words.count - 2] == "Allow",
          let box = (try? line.text.boundingBox(for: string.index(string.endIndex, offsetBy: -5)..<string.endIndex))?.boundingBox,
          area.minY - box.midY > 0, area.minY - box.midY < 0.4,
          near.contains(CGPoint(x: box.midX, y: area.midY)) else { return nil }
    return CGPoint(x: box.midX, y: box.midY)
  }
  guard buttons.count == 1, let button = buttons.first else { return nil }
  // vision reports boxes relative to the recognition region.
  let x = (region.minX + button.x * region.width) * CGFloat(image.width)
  let y = (1 - region.minY - button.y * region.height) * CGFloat(image.height)
  return .removableVolume(question: question, button: (Int(x.rounded()), Int(y.rounded())))
}

// text recognition reads the same dialog slightly differently per crop ("volume." vs "volumea"), so the
// desktop button belongs to the prompt when the same app is named, not when the whole sentence matches.
func requester(_ question: String) -> String {
  question.components(separatedBy: " would like")[0]
}

var unansweredPrompts: [String] = []
// a frame that shows no question or ignores its button has no live prompt behind it.
var stuckPrompts = Set<Int>()

// a posted click can leave the dialog up, so only a closed window counts as answered.
func confirmClosed(_ id: Int, _ button: String, _ question: String) {
  for _ in 0..<20 {
    guard let visible = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]],
          visible.contains(where: { $0[kCGWindowNumber as String] as? Int == id }) else { return }
    usleep(100_000)
  }
  stuckPrompts.insert(id)
  print("window \(id): still open after pressing \(button): \(question)")
}

func answerFromScreen(window id: Int, bounds: CGRect, question: String) -> Bool {
  let desktop = cua("get_desktop_state", ["session": session, "max_image_dimension": 0])
  guard let capture = desktop["capture_id"] as? String,
        case let .removableVolume(visibleQuestion, (x, y)?)? = readPrompt(in: desktop, within: bounds),
        requester(visibleQuestion) == requester(question) else { return false }
  if dry { print("window \(id): would allow: \(visibleQuestion) (screen)"); return true }
  let result = cua("click", ["session": session, "x": x, "y": y, "capture_id": capture,
                             "scope": "desktop", "delivery_mode": "foreground"])
  if result["refusal"] != nil || result["effect"] as? String == "refused" {
    print("window \(id): left for the user: \(visibleQuestion) (screen: \(result["refusal"] ?? result["code"] ?? "refused"))")
    return false
  }
  print("window \(id): allowed: \(visibleQuestion) (screen: \(result["summary"] ?? "no reply"))")
  confirmClosed(id, "Allow", visibleQuestion)
  return true
}

// a proof app asking for local network access needs it to reach the dev server, so Allow (the OCR route as for volumes).
let localNetworkQuestion = "devices on local networks"

func networkPromptLabel(_ text: String) -> String {
  // keep the requester when legible, never the surrounding desktop text.
  let pattern = #"Allow [“"][\w .+-]{1,80}[”"] to find (?:and connect to )?devices on local networks"#
  return text.range(of: pattern, options: .regularExpression).map { String(text[$0]) } ?? localNetworkQuestion
}

func knownPromptAnswer(_ text: String) -> (question: String, button: String)? {
  guard !isAgentScreenRecordingPrompt(text) else { return nil }
  if text.contains(localNetworkQuestion) {
    return (networkPromptLabel(text), "Allow")
  }
  let agentPattern = #"Allow [“"]tm-agent[”"] [^?.]{1,80}[?.]?"#
  if let match = text.range(of: agentPattern, options: .regularExpression) {
    return (String(text[match]), "Don't Allow")
  }
  return nil
}

func promptButtonCenter(in line: (text: VNRecognizedText, box: CGRect), label: String) -> CGPoint? {
  let string = line.text.string
  let range: Range<String.Index>
  if label == "Allow" {
    guard string == label || (string.hasSuffix(" " + label) && !string.hasPrefix("Don"))
      || string.hasSuffix("Don't Allow " + label) || string.hasSuffix("Don’t Allow " + label) else { return nil }
    range = string.index(string.endIndex, offsetBy: -label.count)..<string.endIndex
  } else {
    let prefix = string.hasSuffix(" Allow Allow") && string.hasPrefix("Don")
      ? string.index(string.endIndex, offsetBy: -" Allow".count)
      : string.endIndex
    let candidate = string[..<prefix]
    guard candidate == "Don't Allow" || candidate == "Don’t Allow" else { return nil }
    range = string.startIndex..<prefix
  }
  guard let box = (try? line.text.boundingBox(for: range))?.boundingBox else { return nil }
  return CGPoint(x: box.midX, y: box.midY)
}

func knownPromptButton(in capture: [String: Any], within bounds: CGRect) -> (x: Int, y: Int, question: String, button: String)? {
  guard let (image, region, lines) = textLines(in: capture, within: bounds) else { return nil }
  let text = lines.map { $0.text.string }.joined(separator: " ")
  guard let answer = knownPromptAnswer(text) else { return nil }
  // a line matching the label is the button; "Don't Allow" and "Allow" can read as one line.
  let buttons = lines.compactMap { promptButtonCenter(in: $0, label: answer.button) }
  guard buttons.count == 1, let button = buttons.first else { return nil }
  return (Int(((region.minX + button.x * region.width) * CGFloat(image.width)).rounded()),
          Int(((1 - region.minY - button.y * region.height) * CGFloat(image.height)).rounded()), answer.question, answer.button)
}

func answerKnownPrompt(window id: Int, bounds: CGRect) -> Bool {
  let desktop = cua("get_desktop_state", ["session": session, "max_image_dimension": 0])
  guard let capture = desktop["capture_id"] as? String, let answer = knownPromptButton(in: desktop, within: bounds) else { return false }
  if dry { print("window \(id): would press \(answer.button): \(answer.question) (screen)"); return true }
  let result = cua("click", ["session": session, "x": answer.x, "y": answer.y, "capture_id": capture,
                             "scope": "desktop", "delivery_mode": "foreground"])
  if result["refusal"] != nil || result["effect"] as? String == "refused" {
    print("window \(id): left for the user: \(answer.question) (screen: \(result["refusal"] ?? result["code"] ?? "refused"))")
    return false
  }
  print("window \(id): pressed \(answer.button): \(answer.question) (screen: \(result["summary"] ?? "no reply"))")
  confirmClosed(id, answer.button, answer.question)
  return true
}

func securityAgentWindows(_ windows: [[String: Any]]) -> [[String: Any]] {
  windows.filter {
    $0[kCGWindowOwnerName as String] as? String == "SecurityAgent"
      && ($0[kCGWindowLayer as String] as? Int ?? 0) > 0
  }
}
let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
let prompts = windows.filter { $0[kCGWindowOwnerName as String] as? String == "UserNotificationCenter" }
let authorizationPrompts = securityAgentWindows(windows)
let accessibilityPrompts = windows.filter { $0[kCGWindowOwnerName as String] as? String == "universalAccessAuthWarn" }
let launchServicesPrompts = windows.filter { $0[kCGWindowOwnerName as String] as? String == "CoreServicesUIAgent" && ($0[kCGWindowLayer as String] as? Int ?? 0) > 0 }
// a reused session reanimates its last click on every inspection; each run owns and removes its cursor.
let session = "deny-agent-prompts-\(ProcessInfo.processInfo.processIdentifier)"
var hiddenVolumePrompts: [String] = []
var installPrompts: [Int: String] = [:]
// cancel doesn't stick when identityservicesd renews a stale identity. never end a shared presenter.
func endICloudSignIn(_ window: [String: Any]) throws {
  guard let id = window[kCGWindowNumber as String] as? Int,
        let pid = window[kCGWindowOwnerPID as String] as? Int,
        let visible = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]]
  else { return }
  let owned = visible.filter { $0[kCGWindowOwnerPID as String] as? Int == pid }
  guard owned.contains(where: { $0[kCGWindowNumber as String] as? Int == id }) else { return }
  guard owned.count == 1 else {
    print("window \(id): left for the user: Sign in to iCloud")
    return
  }
  try endDialogHelper([window], executable: "/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter", label: "iCloud sign-in")
}

// a missing window capture can still leave an unobstructed sign-in sheet on the desktop.
func visibleICloudSheet(_ visible: [[String: Any]], id: Int, bounds: CGRect) -> Bool {
  guard let console = CGSessionCopyCurrentDictionary() as? [String: Any],
        console["kCGSSessionOnConsoleKey"] as? Bool == true, console["CGSSessionScreenIsLocked"] as? Bool != true,
        let index = visible.firstIndex(where: { $0[kCGWindowNumber as String] as? Int == id }),
        !bounds.isEmpty, CGDisplayBounds(CGMainDisplayID()).contains(bounds) else { return false }
  for other in visible[..<index] {
    if other[kCGWindowLayer as String] as? Int32 == CGWindowLevelForKey(.cursorWindow) { continue }
    guard let box = other[kCGWindowBounds as String] as? [String: Any],
          let frame = CGRect(dictionaryRepresentation: box as CFDictionary), !frame.intersects(bounds) else { return false }
  }
  let desktop = cua("get_desktop_state", ["session": session, "max_image_dimension": 0])
  if case .iCloudSignIn? = readPrompt(in: desktop, within: bounds) { return true }
  return false
}

func processList() throws -> [String]? {
  let process = Process()
  process.executableURL = URL(fileURLWithPath: "/bin/ps")
  process.arguments = ["-axo", "pid=,ppid=,uid=,comm="]
  let output = Pipe()
  process.standardOutput = output
  try process.run()
  let info = String(decoding: output.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
  process.waitUntilExit()
  guard process.terminationStatus == 0 else { return nil }
  return info.split(separator: "\n").map {
    $0.split(maxSplits: 3, whereSeparator: \.isWhitespace).joined(separator: " ")
  }
}

// keep recording desktops clear without closing work. track only window identities, never titles.
func tidyBackgroundWindows(_ windows: [[String: Any]]) {
  let root = URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent(".team-machine")
  let state = root.appendingPathComponent("state/desktop-windows.json")
  func read(_ url: URL) -> [String: Any]? {
    guard let data = try? Data(contentsOf: url) else { return nil }
    return try? JSONSerialization.jsonObject(with: data) as? [String: Any]
  }
  guard let host = read(root.appendingPathComponent("machine.json"))?["label"] as? String,
        ["studio-64", "pro-128", "pro-64", "mini-16", "ci-64", "air-24", "air-16"].contains(host) else { return }
  let before = read(state) as? [String: Double] ?? [:]
  let now = Date().timeIntervalSince1970
  let idle = [CGEventType.mouseMoved, .leftMouseDown, .keyDown].allSatisfy {
    CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: $0) >= 900
  }
  var seen: [String: Double] = [:]
  var stale: [NSRunningApplication] = []
  if idle {
    var visible: [Int32: [Int]] = [:]
    for window in windows {
      guard window[kCGWindowLayer as String] as? Int == 0,
            let pid = window[kCGWindowOwnerPID as String] as? Int32,
            let id = window[kCGWindowNumber as String] as? Int else { continue }
      visible[pid, default: []].append(id)
    }
    let apps = ["com.apple.systempreferences", "com.apple.dt.Devices", "dev.kdrag0n.MacVirt",
                "com.apple.Terminal", "com.apple.Safari", "com.google.Chrome"]
    for (pid, ids) in visible {
      guard let app = NSRunningApplication(processIdentifier: pid), !app.isHidden, !app.isActive,
            app.isFinishedLaunching, let bundle = app.bundleIdentifier, apps.contains(bundle),
            let launch = app.launchDate else { continue }
      let key = "\(pid):\(launch.timeIntervalSince1970):\(ids.sorted())"
      let since = before[key] ?? now
      seen[key] = since
      if now - since >= 1800 { stale.append(app) }
    }
  }
  if !dry && seen != before {
    try? JSONEncoder().encode(seen).write(to: state, options: .atomic)
  }
  guard !stale.isEmpty, let queue = read(root.appendingPathComponent("windows/state.json")),
        (queue["grants"] as? [Any])?.isEmpty == true, (queue["pending"] as? [Any])?.isEmpty == true,
        (cua("list_sessions", [:])["sessions"] as? [Any])?.isEmpty == true,
        let processes = try? processList(),
        !processes.contains(where: { $0.range(of: #"(?:/| )(?:screencapture\w*|ffmpeg|OBS|QuickTime Player|ScreenFlow)$"#, options: .regularExpression) != nil }) else { return }
  for app in stale where processes.contains(where: { $0.hasPrefix("\(app.processIdentifier) 1 ") }) && !app.isActive && !app.isTerminated && !app.isHidden {
    if dry { print("would hide inactive app pid \(app.processIdentifier)") }
    else { _ = app.hide() }
  }
}

func secureStoreRequester(_ line: String) -> Bool {
  let command = line.lowercased()
  return command.contains("team machine") || command.contains("teammachine") ||
    command.hasSuffix("/one") || command.hasSuffix(" one")
}

func teamMachineProofRunning(_ build: (name: String, id: String), _ processes: [String]) -> Bool {
  !NSRunningApplication.runningApplications(withBundleIdentifier: build.id).isEmpty ||
    processes.contains { $0.contains("/\(build.name).app/Contents/MacOS/") }
}

func antigravityRequester(_ line: String) -> Bool {
  let command = line.lowercased()
  return command.contains("antigravity") || command.hasSuffix("/agy") || command.hasSuffix(" agy")
}

// a playwright browser runs with --use-mock-keychain and never asks, so only a main browser without it counts.
func chromeForTestingRequester(_ line: String) -> Bool {
  guard line.hasSuffix("/Contents/MacOS/Google Chrome for Testing"),
        let pid = line.split(separator: " ").first else { return false }
  let process = Process()
  process.executableURL = URL(fileURLWithPath: "/bin/ps")
  process.arguments = ["-o", "args=", "-p", String(pid)]
  let output = Pipe()
  process.standardOutput = output
  guard (try? process.run()) != nil else { return true }
  let args = String(decoding: output.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
  process.waitUntilExit()
  return !args.contains("--use-mock-keychain")
}

// macos still launches assistantd to checkpoint analytics when mdm disables siri.
func disabledAssistantRequest(_ tree: String, _ processes: [String]) -> Bool {
  let executable = "/System/Library/PrivateFrameworks/AssistantServices.framework/Versions/A/Support/assistantd"
  guard tree.contains("AXStaticText = \"assistantd wants to use the “login” keychain.\""),
        processes.contains(where: { $0.hasSuffix(" 1 \(getuid()) \(executable)") }) else { return false }
  let policy = URL(fileURLWithPath: "/Library/Managed Preferences/com.apple.applicationaccess.plist")
  let restrictions = try? NSDictionary(contentsOf: policy, error: ())
  return restrictions?["allowAssistant"] as? Bool == false
}

// apple daemons ask for the login keychain after securityd restarts. nobody answers on a mac running ci jobs,
// and the pending window can stop securityd for every job there (ci-64, 2026-12-24).
func unattendedSystemKeychainRequest(_ tree: String, _ processes: [String]) -> Bool {
  ["accountsd", "Transparent network proxy for Apple system services"].contains {
    tree.contains("AXStaticText = \"\($0) wants to use the “login” keychain.\"")
  } && processes.contains { $0.contains("/actions-runner") && $0.contains("/Runner.Worker") }
}

// securityagent names the tool, not its pid. allow anonymous fallback only if every live match is a managed build.
func managedOrGone(_ processes: [String], matching match: (String) -> Bool) -> Bool {
  let matches = processes.filter(match)
  if matches.isEmpty { return true }
  let home = NSHomeDirectory()
  let uid = String(getuid())
  var byPID: [Substring: [Substring]] = [:]
  for line in processes {
    let row = line.split(separator: " ", maxSplits: 3)
    if row.count == 4 && row[2] == uid { byPID[row[0]] = row }
  }
  return matches.allSatisfy { line in
    var row = line.split(separator: " ", maxSplits: 3)
    guard row.count == 4, row[2] == uid else { return false }
    var seen = Set<Substring>()
    while seen.insert(row[1]).inserted, let parent = byPID[row[1]] {
      let executable = parent[3]
      if executable == "\(home)/team-machine/.deploy/tm-agent" ||
          (executable.hasPrefix("\(home)/actions-runner") && executable.hasSuffix("/bin/Runner.Worker")) { return true }
      row = parent
    }
    return false
  }
}

// a dialog helper whose windows nothing here can read or answer is ended: launchd or the next request replaces it,
// and a requester that still needs the access asks again and surfaces itself. The accessibility request helper held
// a window open for 18 days on ci-64 (agents get that access through the MDM profile); one CoreServicesUIAgent held
// ten stacked "no application set to open the URL" and "damaged application" dialogs, which no click reliably clears.
func endDialogHelper(_ windows: [[String: Any]], executable: String, label: String) throws {
  for window in windows {
    guard let pid = window[kCGWindowOwnerPID as String] as? Int, let target = pid_t(exactly: pid),
          let id = window[kCGWindowNumber as String] as? Int,
          try processList()?.contains("\(pid) 1 \(getuid()) \(executable)") == true else { continue }
    if dry { print("\(label) window \(id): would end its dialog helper"); continue }
    kill(target, SIGTERM)
    usleep(200_000)
    if kill(target, 0) == 0 { _ = kill(target, SIGKILL) }
    print("\(label) window \(id): ended its dialog helper")
  }
}
try endDialogHelper(accessibilityPrompts, executable: "/System/Library/PrivateFrameworks/UniversalAccess.framework/Versions/A/Resources/universalAccessAuthWarn.app/Contents/MacOS/universalAccessAuthWarn", label: "accessibility")
try endDialogHelper(launchServicesPrompts, executable: "/System/Library/CoreServices/CoreServicesUIAgent.app/Contents/MacOS/CoreServicesUIAgent", label: "launch-services")

func securityAgentSummary(_ tree: String) -> String {
  let text = tree.split(separator: "\n")
    .filter { $0.contains("wants to") || $0.contains("cannot be found") || $0.contains("trying to") }
    .prefix(2)
    .joined(separator: " ")
  return text.isEmpty ? String(tree.prefix(200)) : String(text.prefix(300))
}

func activeProcessSummary(_ processes: [String], matching match: (String) -> Bool) -> String {
  let hits = processes.filter(match).prefix(3).map { line -> String in
    let parts = line.split(separator: " ", maxSplits: 3)
    guard parts.count == 4 else { return line }
    let binary = (String(parts[3]) as NSString).lastPathComponent
    return "\(parts[0]):\(binary)"
  }
  return hits.isEmpty ? "" : " [\(hits.joined(separator: ", "))]"
}

func inspectSecurityAgentWindow(_ window: [String: Any], session: String) -> String? {
  guard let pid = window[kCGWindowOwnerPID as String] as? Int,
        let id = window[kCGWindowNumber as String] as? Int else { return nil }
  let state = cua("get_window_state", ["pid": pid, "window_id": id, "session": session,
                                       "include_screenshot": false, "timeout_ms": 1000, "max_elements": 32])
  let tree = state["tree_markdown"] as? String ?? ""
  guard !tree.isEmpty else { return nil }
  return "SecurityAgent window \(id): \(securityAgentSummary(tree))"
}

let needsCua = !prompts.isEmpty || !authorizationPrompts.isEmpty
let noPrompts = !needsCua && accessibilityPrompts.isEmpty && launchServicesPrompts.isEmpty
if needsCua { _ = cua("start_session", ["session": session]) }
else if noPrompts { print("no pending system prompts") }

// securityagent reveals queued requests one at a time.
var batch = authorizationPrompts
var inspected = Set<Int>()
for pass in 0..<4 {
  guard !batch.isEmpty, let processes = try processList() else { break }
  let proofBuilds = [
    (name: "Team Machine Dev", id: "dev.teammachine.one-v3.dev"),
    (name: "Team Machine QA", id: "dev.teammachine.one-v3.fixture"),
  ]
  let secureStoreRequesterRunning = processes.contains(where: secureStoreRequester)
  var attempted = [(pid: Int, id: Int, button: String, request: String, queued: Bool, permitsAgentRestart: Bool)]()
  for window in batch {
    guard let pid = window[kCGWindowOwnerPID as String] as? Int,
          let id = window[kCGWindowNumber as String] as? Int, inspected.insert(id).inserted else { continue }
    var target: [String: Any] = ["pid": pid, "window_id": id, "session": session,
                                 "include_screenshot": false, "timeout_ms": 1000, "max_elements": 32]
    var state = cua("get_window_state", target)
    let tree = state["tree_markdown"] as? String ?? ""
    if tree.contains("AXButton (Install Software)") {
      let request = tree.contains("DevicesSystemUpdater is trying to install Apple software.")
        ? "Xcode DeviceHub (DevicesSystemUpdater) requests software installation authorization."
        : "A software installation is requesting authorization. Identify the installer before proceeding."
      installPrompts[id] = request
      print("authorization window \(id): \(request)")
      continue
    }
    let proofBuild = proofBuilds.first {
      tree.contains("\($0.name) wants to use your confidential information stored in “One.SecureStore”")
    }
    let isSecureStore = proofBuild != nil ||
      tree.contains("Team Machine wants to use your confidential information stored in “One.SecureStore”") ||
      tree.contains("\"One wants to use your confidential information stored in “One.SecureStore” in your keychain.\"")
    let isAntigravity = tree.contains("A keychain cannot be found to store “antigravity.”")
    let isChromiumSafeStorage =
      tree.contains("Google Chrome for Testing wants to use your confidential information stored in “Chromium Safe Storage” in your keychain.")
    let githubRequester = ["swift-package", "xcodebuild"].first {
      tree.contains("\($0) wants to use your confidential information stored in “github.com” in your keychain.")
    }
    let assistant = disabledAssistantRequest(tree, processes)
    let systemRequest = unattendedSystemKeychainRequest(tree, processes)
    let queued = githubRequester != nil || assistant || systemRequest
    if pass > 0 && !queued { continue }
    let isSwiftPackageKeychain = githubRequester != nil
    // chrome starts without a keychain and asks to create one; cancelling makes it keep its own password store.
    let isChromeKeychainMissing = ["Chrome", "Chromium"].contains { tree.contains("A keychain cannot be found to store “\($0).”") }
    // a host can carry a numbered copy (tm-signing-2) when the original keychain was recreated.
    let signingRequester = ["codesign", "security"].first {
      tree.range(of: "\($0) wants to use the “tm-signing(-[0-9]+)?” keychain.", options: .regularExpression) != nil
    }
    let disk = tree.contains("diskutil wants to make changes.") &&
      tree.contains("Enter your password to continue with “diskutil”.")
    let cancelRequester = disk ? "diskutil" : signingRequester
    let label = disk ? "authorization" : "keychain"
    guard queued || isChromiumSafeStorage || isSecureStore || isAntigravity || cancelRequester != nil || isChromeKeychainMissing else {
      let summary = securityAgentSummary(tree)
      installPrompts[id] = "Unclassified SecurityAgent request (window \(id)): \(summary)"
      print("authorization window \(id): inspect unclassified SecurityAgent request: \(summary)")
      continue
    }
    let request = isChromiumSafeStorage ? "Chromium Safe Storage" : isSwiftPackageKeychain ? "\(githubRequester!) github.com"
      : isChromeKeychainMissing ? "Chrome keychain" : isSecureStore ? "One SecureStore"
      : assistant ? "MDM-disabled assistantd" : systemRequest ? "system login keychain" : disk ? "diskutil" : signingRequester != nil ? "tm-signing" : "Antigravity storage"
    let activeMatches: (String) -> Bool = isSecureStore
      ? { line in
        if let proofBuild { return line.contains("/\(proofBuild.name).app/Contents/MacOS/") }
        return secureStoreRequester(line)
      }
      : isAntigravity ? antigravityRequester
      : (cancelRequester ?? githubRequester).map { name in { $0.hasSuffix("/\(name)") || $0.hasSuffix(" \(name)") } }
      ?? (isChromiumSafeStorage ? chromeForTestingRequester : { _ in false })
    let button: String
    if (isSecureStore && !(proofBuild.map { teamMachineProofRunning($0, processes) } ?? secureStoreRequesterRunning))
         || (isChromiumSafeStorage && processes.contains(where: chromeForTestingRequester) == false)
         || (isSwiftPackageKeychain && managedOrGone(processes, matching: activeMatches)) {
      button = "Deny"
    } else if assistant || systemRequest || isChromeKeychainMissing || ((isAntigravity || cancelRequester != nil) && !processes.contains(where: activeMatches)) {
      button = "Cancel"
    } else {
      installPrompts[id] = "Keychain request held open by active requester: \(request)\(activeProcessSummary(processes, matching: activeMatches))"
      print("\(label) window \(id): inspect \(request)")
      continue
    }
    if state["tree_format"] as? String == "markdown", state["degraded_reason"] == nil {
      target["tree_format"] = "elements"
      state = cua("get_window_state", target)
    }
    let buttons = (state["elements"] as? [[String: Any]] ?? []).filter {
      $0["role"] as? String == "AXButton" && $0["label"] as? String == button && $0["enabled"] as? Bool == true
    }
    guard state["app_name"] as? String == "SecurityAgent", state["window_id"] as? Int == id,
          buttons.count == 1, let token = buttons.first?["element_token"] as? String else {
      installPrompts[id] = "Stale \(label) prompt for \(request): \(button) button unavailable"
      print("\(label) window \(id): inspect stale request; \(button) button unavailable for \(request)")
      continue
    }
    if dry { print("\(label) window \(id): would press \(button) for \(request)"); continue }
    if let proofBuild {
      guard let fresh = try processList(), !teamMachineProofRunning(proofBuild, fresh) else {
        installPrompts[id] = "Keychain request held open by active requester: \(request)\(activeProcessSummary(processes, matching: activeMatches))"
        print("\(label) window \(id): inspect \(request)")
        continue
      }
    }
    if isAntigravity || isChromiumSafeStorage || cancelRequester != nil || isSwiftPackageKeychain {
      let fresh = try processList()
      let safe = fresh.map { isSwiftPackageKeychain ? managedOrGone($0, matching: activeMatches) : !$0.contains(where: activeMatches) }
      if safe != true {
        installPrompts[id] = "Keychain request held open by active requester: \(request)\(activeProcessSummary(fresh ?? processes, matching: activeMatches))"
        print("\(label) window \(id): inspect \(request)")
        continue
      }
    }
    _ = cua("click", ["pid": pid, "window_id": id, "element_token": token, "session": session])
    attempted.append((pid, id, button, request, queued, isAntigravity || (isSecureStore && proofBuild == nil)))
  }
  batch = []
  if !attempted.isEmpty {
    var remaining: [[String: Any]] = []
    for attempt in 0..<10 {
      guard let visible = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] else { break }
      remaining = securityAgentWindows(visible)
      let anyAttempted = attempted.contains { action in
        remaining.contains { $0[kCGWindowOwnerPID as String] as? Int == action.pid && $0[kCGWindowNumber as String] as? Int == action.id }
      }
      if !anyAttempted || attempt == 9 { break }
      usleep(100_000)
    }
    if let owner = remaining.first?[kCGWindowOwnerPID as String] as? Int, let pid = pid_t(exactly: owner),
       remaining.allSatisfy({ window in
         window[kCGWindowOwnerPID as String] as? Int == owner &&
           attempted.contains { $0.permitsAgentRestart && $0.pid == owner && $0.id == window[kCGWindowNumber as String] as? Int }
       }),
       let fresh = try processList(),
       !fresh.contains(where: { line in
         secureStoreRequester(line) || antigravityRequester(line) || chromeForTestingRequester(line)
       }) {
      let executable = "/System/Library/Frameworks/Security.framework/Versions/A/MachServices/SecurityAgent.bundle/Contents/MacOS/SecurityAgent"
      let expected = "\(pid) 1 \(getuid()) \(executable)"
      if fresh.contains(expected), kill(pid, SIGTERM) == 0 {
        // an abandoned SecurityAgent can ignore TERM even though launchd will replace it.
        usleep(200_000)
        if try processList()?.contains(expected) == true { _ = kill(pid, SIGKILL) }
        if let after = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] {
          remaining = securityAgentWindows(after)
        }
      }
    }
    for action in attempted {
      let stillVisible = remaining.contains {
        $0[kCGWindowOwnerPID as String] as? Int == action.pid && $0[kCGWindowNumber as String] as? Int == action.id
      }
      if !stillVisible && action.queued {
        batch = remaining.filter { $0[kCGWindowOwnerPID as String] as? Int == action.pid }
      }
      let label = action.request == "diskutil" ? "authorization" : "keychain"
      print("\(label) window \(action.id): \(stillVisible ? "still visible after" : "cleared after") \(action.button) for \(action.request)")
    }
  }
}

for window in prompts {
  let pid = window[kCGWindowOwnerPID as String] as! Int
  let id = window[kCGWindowNumber as String] as! Int
  let target: [String: Any] = ["pid": pid, "window_id": id, "session": session]
  var ax = target
  ax["include_screenshot"] = false
  var state = cua("get_window_state", ax)
  if state["tree_format"] as? String == "markdown", state["degraded_reason"] == nil {
    ax["tree_format"] = "elements"
    state = cua("get_window_state", ax)
  }
  let elements = state["elements"] as? [[String: Any]] ?? []
  // a glass alert adds a child _NSGlassEffectWindow numbered right after its _NSAlertPanel, with no
  // accessibility tree of its own (pro-128, 2026-12-18). the readable panel reports the prompt.
  if elements.isEmpty, prompts.contains(where: {
    $0[kCGWindowOwnerPID as String] as? Int == pid && $0[kCGWindowNumber as String] as? Int == id - 1
  }), !(cua("get_window_state", ["pid": pid, "window_id": id - 1, "session": session, "include_screenshot": false,
                                  "tree_format": "elements"])["elements"] as? [[String: Any]] ?? []).isEmpty {
    print("window \(id): glass backing of prompt window \(id - 1)")
    continue
  }
  if elements.isEmpty {
    // the presenter launch anchors the log search even after the requester exits.
    func unreadable(_ reason: String) -> String {
      var info = proc_bsdinfo()
      let size = Int32(MemoryLayout.size(ofValue: info))
      let found = proc_pidinfo(pid_t(pid), PROC_PIDTBSDINFO, 0, &info, size) == size
      let started = found ? " started \(Date(timeIntervalSince1970: Double(info.pbi_start_tvsec)).ISO8601Format())" : ""
      return "window \(id): left for the user: unreadable prompt (presenter PID \(pid)\(started), \(reason))"
    }
    // screen-recording preflight can block WindowServer while securityd is stalled.
    if !authorizationPrompts.isEmpty {
      print(unreadable("authorization dialog present"))
      continue
    }
    var pixels = target
    pixels["include_accessibility_tree"] = false
    pixels["max_image_dimension"] = 0
    let image = cua("get_window_state", pixels)
    let observation = (image["background_input"] as? [String: Any])?["observation"] as? [String: Any]
    let unavailable = observation?["one_shot_capture"] as? String == "unavailable" || image["refusal"] != nil
    let captureValid = image["screenshot_frame_valid"] as? Bool == true
    let prompt = captureValid ? readPrompt(in: image) : nil
    let bounds = (window[kCGWindowBounds as String] as? [String: Any]).flatMap {
      CGRect(dictionaryRepresentation: $0 as CFDictionary)
    }
    switch prompt {
    case .iCloudSignIn?:
      try endICloudSignIn(window)
    case .agentScreenRecording?:
      reportScreenRecordingPrompt(id)
    case let .removableVolume(question, _)?:
      if let bounds, answerFromScreen(window: id, bounds: bounds, question: question) { continue }
      hiddenVolumePrompts.append("window \(id): \(question)")
      print("window \(id): left for the user: \(question) (hidden)")
    case nil:
      let visible = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]]
      if let visible, !visible.contains(where: {
        ($0[kCGWindowNumber as String] as? Int) == id && ($0[kCGWindowOwnerPID as String] as? Int) == pid
      }) {
        print("window \(id): closed before inspection")
        continue
      }
      if unavailable, let visible, let bounds, visibleICloudSheet(visible, id: id, bounds: bounds) {
        try endICloudSignIn(window)
        continue
      }
      if !unavailable, let bounds, answerKnownPrompt(window: id, bounds: bounds) { continue }
      // the backing can outlive its alert: it stays on screen, 75pt wider on each side, with the closed panel hidden (ci-64, 2026-12-21).
      // a live prompt can hide its panel the same way, so only one that shows no question is a leftover (studio-64, 2026-12-24).
      let closedPanel = (CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as? [[String: Any]] ?? []).first {
        $0[kCGWindowOwnerPID as String] as? Int == pid && $0[kCGWindowNumber as String] as? Int == id - 1
          && $0[kCGWindowIsOnscreen as String] as? Bool != true
      }
      if let bounds, let panel = closedPanel?[kCGWindowBounds as String] as? NSDictionary, let panelFrame = CGRect(dictionaryRepresentation: panel),
         bounds == panelFrame.insetBy(dx: -75, dy: -75) {
        // a frame that cannot be captured alone is read from the screen.
        if !captureValid, case let .removableVolume(question, _)? =
             readPrompt(in: cua("get_desktop_state", ["session": session, "max_image_dimension": 0]), within: bounds),
           answerFromScreen(window: id, bounds: bounds, question: question) { continue }
        if !captureValid || !imageShowsText(image) {
          stuckPrompts.insert(id)
          print("window \(id): glass backing of closed prompt window \(id - 1)")
          continue
        }
      }
      // an ssh command that scripts an app leaves its request open after it exits. nothing waits for the answer.
      if captureValid, let running = try processList(), !running.contains(where: { $0.hasSuffix("osascript") }),
         let text = textLines(in: image)?.lines.map({ $0.text.string }).joined(separator: " "),
         text.contains("sshd-keygen-wrapper"), text.contains("wants access to control") {
        stuckPrompts.insert(id)
        print("window \(id): abandoned ssh request to control an app")
        continue
      }
      let report = unreadable(unavailable ? "capture unavailable" : "no question on screen")
      unansweredPrompts.append(report)
      print(report)
    }
    continue
  }
  let observations = state["observations"] as? [[String: Any]] ?? []
  let texts = (elements + observations).compactMap { element -> String? in
    guard element["role"] as? String == "AXStaticText" else { return nil }
    return (element["label"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? element["value"] as? String
  }
  // agent prompts read "Allow …", removable-volume prompts "“X” would like to access files on a removable volume."
  let question = texts.first { $0.hasPrefix("Allow") || $0.contains("would like to") } ?? texts.joined(separator: " | ")
  if isICloudSignIn(question) {
    try endICloudSignIn(window)
    continue
  }
  if isAgentScreenRecordingPrompt(texts.joined(separator: " ")) {
    reportScreenRecordingPrompt(id)
    continue
  }
  // the deny button's apostrophe varies between releases, so it matches by prefix.
  let button = { (matches: (String) -> Bool) in
    elements.first { $0["role"] as? String == "AXButton" && ($0["label"] as? String).map(matches) == true }
  }
  let requester = question.components(separatedBy: "\u{201C}").dropFirst().first?.components(separatedBy: "\u{201D}").first
  let isAgentPrompt = requester == "tm-agent" && question.hasPrefix("Allow")
  let isVolumePrompt = question.contains("removable volume")
  let verb = isVolumePrompt ? "allow" : "deny"
  let answer = button(isVolumePrompt ? { $0 == "Allow" } : { $0.hasPrefix("Don") })
  guard isAgentPrompt || isVolumePrompt, let token = answer?["element_token"] as? String else {
    unansweredPrompts.append("window \(id): \(question)")
    print("window \(id): left for the user: \(question)")
    continue
  }
  if dry { print("window \(id): would \(verb): \(question)"); continue }
  let result = cua("click", ["pid": pid, "window_id": id, "element_token": token, "session": session])
  print("window \(id): \(verb == "allow" ? "allowed" : "denied"): \(question) (\(result["summary"] ?? result["refusal"] ?? "no reply"))")
}
// the presenter restarts on the next request, so end it once nothing but stuck frames is left on it.
if let stuck = prompts.first(where: { stuckPrompts.contains($0[kCGWindowNumber as String] as? Int ?? -1) }),
   let visible = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]],
   visible.filter({ $0[kCGWindowOwnerName as String] as? String == "UserNotificationCenter" })
     .allSatisfy({ stuckPrompts.contains($0[kCGWindowNumber as String] as? Int ?? -1) }) {
  try endDialogHelper([stuck], executable: "/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter", label: "stuck prompt")
}
let closeCuaSession = {
  if needsCua { _ = cua("end_session", ["session": session]) }
}
let scheduled = ProcessInfo.processInfo.environment["TM_SCHEDULED_COMMAND_ID"] ?? ""
if scheduled == "volume-prompt-answer" && noPrompts { tidyBackgroundWindows(windows) }
if !dry && (scheduled == "volume-prompt-answer" || scheduled == "volume-prompt-answer-internal-toolchain") {
  if !hiddenVolumePrompts.isEmpty {
    closeCuaSession()
    FileHandle.standardError.write(Data("error: a removable-volume prompt could not be answered automatically; inspect it on the host\n".utf8))
    FileHandle.standardError.write(Data((hiddenVolumePrompts.joined(separator: "\n") + "\n").utf8))
    exit(1)
  }
  // a prompt nothing here answers holds its requester until someone traces the requester and fixes the access.
  if !unansweredPrompts.isEmpty {
    closeCuaSession()
    FileHandle.standardError.write(Data(("error: a system prompt nothing answers is open; trace its requester\n" + unansweredPrompts.joined(separator: "\n") + "\n").utf8))
    exit(1)
  }
  if !authorizationPrompts.isEmpty,
     let visible = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] {
    let pending = securityAgentWindows(visible)
    var installs: [String] = []
    var missing = 0
    for window in pending {
      if let id = window[kCGWindowNumber as String] as? Int, let recorded = installPrompts[id] {
        installs.append(recorded)
      } else if let inspected = inspectSecurityAgentWindow(window, session: session) {
        installs.append(inspected)
      } else {
        missing += 1
      }
    }
    var messages = Array(Set(installs)).sorted()
    if missing > 0 {
      messages.append("A SecurityAgent prompt is still present. Identify the requester and the access it needs.")
    }
    if !messages.isEmpty {
      closeCuaSession()
      FileHandle.standardError.write(Data((messages.joined(separator: "\n") + "\n").utf8))
      exit(1)
    }
  }
}
closeCuaSession()
