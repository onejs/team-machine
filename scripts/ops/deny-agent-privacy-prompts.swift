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
  case removableVolume(x: Int, y: Int, question: String)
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

func readPrompt(in capture: [String: Any], within bounds: CGRect? = nil) -> PromptImage? {
  guard let base64 = capture["screenshot_png_b64"] as? String,
        let data = Data(base64Encoded: base64),
        let source = CGImageSourceCreateWithData(data as CFData, nil),
        let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { return nil }
  let request = VNRecognizeTextRequest()
  request.recognitionLevel = .accurate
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
  }
  // the question wraps over two or three stacked, left-aligned lines.
  let sorted = lines.sorted { $0.box.maxY > $1.box.maxY }
  let text = sorted.map { $0.text.string }.joined(separator: " ")
  if isICloudSignIn(text) { return .iCloudSignIn }
  if isAgentScreenRecordingPrompt(text) { return .agentScreenRecording }
  guard let first = sorted.firstIndex(where: { $0.text.string.contains("would like") }) else { return nil }
  var block = [sorted[first]]
  for line in sorted[(first + 1)...] where abs(line.box.minX - block[0].box.minX) < 0.02 {
    if block.map({ $0.text.string }).joined(separator: " ").contains("removable volume") { break }
    let previous = block[block.count - 1].box
    guard previous.minY - line.box.maxY < min(previous.height, line.box.height) else { break }
    block.append(line)
  }
  let question = block.map { $0.text.string }.joined(separator: " ")
  guard question.contains("would like to"), question.contains("removable volume") else { return nil }
  // Vision boxes are normalized with the origin at the bottom left. "Don't Allow" may share a line with "Allow".
  let area = block.map(\.box).reduce(CGRect.null) { $0.union($1) }
  let near = area.insetBy(dx: -0.1, dy: 0)
  let buttons = lines.compactMap { line -> CGPoint? in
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
  let region = request.regionOfInterest
  let x = (region.minX + button.x * region.width) * CGFloat(image.width)
  let y = (1 - region.minY - button.y * region.height) * CGFloat(image.height)
  return .removableVolume(x: Int(x.rounded()), y: Int(y.rounded()), question: question)
}

// text recognition reads the same dialog slightly differently per crop ("volume." vs "volumea"), so the
// desktop button belongs to the prompt when the same app is named, not when the whole sentence matches.
func requester(_ question: String) -> String {
  question.components(separatedBy: " would like")[0]
}

func answerFromScreen(window id: Int, bounds: CGRect, question: String) -> Bool {
  let desktop = cua("get_desktop_state", ["session": session, "max_image_dimension": 0])
  guard let capture = desktop["capture_id"] as? String,
        case let .removableVolume(x, y, visibleQuestion)? = readPrompt(in: desktop, within: bounds),
        requester(visibleQuestion) == requester(question) else { return false }
  if dry { print("window \(id): would allow: \(visibleQuestion) (screen)"); return true }
  let result = cua("click", ["session": session, "x": x, "y": y, "capture_id": capture,
                             "scope": "desktop", "delivery_mode": "foreground"])
  if result["refusal"] != nil || result["effect"] as? String == "refused" {
    print("window \(id): left for the user: \(visibleQuestion) (screen: \(result["refusal"] ?? result["code"] ?? "refused"))")
    return false
  }
  print("window \(id): allowed: \(visibleQuestion) (screen: \(result["summary"] ?? "no reply"))")
  return true
}

// a proof app asking for local network access needs it to reach the dev server, so Allow (the OCR route as for volumes).
let localNetworkQuestion = "devices on local networks"

func knownPromptButton(in capture: [String: Any], within bounds: CGRect) -> (x: Int, y: Int, question: String, button: String)? {
  guard let base64 = capture["screenshot_png_b64"] as? String,
        let data = Data(base64Encoded: base64),
        let source = CGImageSourceCreateWithData(data as CFData, nil),
        let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { return nil }
  let display = CGDisplayBounds(CGMainDisplayID())
  guard !bounds.isEmpty, display.contains(bounds) else { return nil }
  let request = VNRecognizeTextRequest()
  request.recognitionLevel = .accurate
  request.usesLanguageCorrection = false
  request.regionOfInterest = CGRect(x: (bounds.minX - display.minX) / display.width, y: (display.maxY - bounds.maxY) / display.height,
                                    width: bounds.width / display.width, height: bounds.height / display.height)
  guard (try? VNImageRequestHandler(cgImage: image).perform([request])) != nil else { return nil }
  let lines = (request.results ?? []).compactMap { observation in
    observation.topCandidates(1).first.map { (text: $0, box: observation.boundingBox) }
  }.sorted { $0.box.maxY > $1.box.maxY }
  let text = lines.map { $0.text.string }.joined(separator: " ")
  guard text.contains(localNetworkQuestion), !isAgentScreenRecordingPrompt(text) else { return nil }
  let answer = (question: localNetworkQuestion, button: "Allow")
  // a line ending in the label is the button; "Don't Allow" and "Allow" can read as one line, so the box is the last word's.
  let buttons = lines.compactMap { line -> CGPoint? in
    let string = line.text.string
    guard string == answer.button || (string.hasSuffix(" " + answer.button) && !string.hasPrefix("Don")) || string.hasSuffix("Don't Allow " + answer.button),
          let box = (try? line.text.boundingBox(for: string.index(string.endIndex, offsetBy: -answer.button.count)..<string.endIndex))?.boundingBox else { return nil }
    return CGPoint(x: box.midX, y: box.midY)
  }
  guard buttons.count == 1, let button = buttons.first else { return nil }
  let region = request.regionOfInterest
  return (Int(((region.minX + button.x * region.width) * CGFloat(image.width)).rounded()),
          Int(((1 - region.minY - button.y * region.height) * CGFloat(image.height)).rounded()), answer.question, answer.button)
}

func answerKnownPrompt(window id: Int, bounds: CGRect) -> Bool {
  let desktop = cua("get_desktop_state", ["session": session, "max_image_dimension": 0])
  guard let capture = desktop["capture_id"] as? String, let answer = knownPromptButton(in: desktop, within: bounds) else { return false }
  if dry { print("window \(id): would press \(answer.button): \(answer.question) (screen)"); return false }
  let result = cua("click", ["session": session, "x": answer.x, "y": answer.y, "capture_id": capture,
                             "scope": "desktop", "delivery_mode": "foreground"])
  if result["refusal"] != nil || result["effect"] as? String == "refused" {
    print("window \(id): left for the user: \(answer.question) (screen: \(result["refusal"] ?? result["code"] ?? "refused"))")
    return false
  }
  print("window \(id): pressed \(answer.button): \(answer.question) (screen: \(result["summary"] ?? "no reply"))")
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
var unansweredPrompts: [String] = []
var installPrompts: [Int: String] = [:]
// identityservicesd renews a stale identity every couple of minutes (docs/apple-account-prompts.md) and the sheet
// returns after Cancel; ending its helper clears the screen without touching the account or typing its password.
func endICloudSignIn(_ window: [String: Any]) throws {
  try endDialogHelper([window], executable: "/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter", label: "iCloud sign-in")
}
if prompts.isEmpty && authorizationPrompts.isEmpty && accessibilityPrompts.isEmpty && launchServicesPrompts.isEmpty { print("no pending system prompts") }
else { _ = cua("start_session", ["session": session]) }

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

func chromeForTestingRequester(_ line: String) -> Bool {
  line.localizedCaseInsensitiveContains("Google Chrome for Testing")
}

// swiftpm and xcodebuild ask for the login keychain password to read github credentials; nothing here supplies it,
// and a denied request falls back to anonymous access.
func githubKeychainRequesterRunning(_ name: String, _ line: String) -> Bool {
  line.hasSuffix("/\(name)") || line.contains("/\(name) ")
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

if !authorizationPrompts.isEmpty, let processes = try processList() {
  let proofBuilds = [
    (name: "Team Machine Dev", id: "dev.teammachine.one-v3.dev"),
    (name: "Team Machine QA", id: "dev.teammachine.one-v3.fixture"),
  ]
  let secureStoreRequesterRunning = processes.contains(where: secureStoreRequester)
  let antigravityRunning = processes.contains(where: antigravityRequester)
  var attempted = [(pid: Int, id: Int, button: String, permitsAgentRestart: Bool)]()
  for window in authorizationPrompts {
    guard let pid = window[kCGWindowOwnerPID as String] as? Int,
          let id = window[kCGWindowNumber as String] as? Int else { continue }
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
    let isSwiftPackageKeychain = githubRequester != nil
    // chrome starts without a keychain and asks to create one; cancelling makes it keep its own password store.
    let isChromeKeychainMissing = tree.contains("A keychain cannot be found to store “Chrome.”")
    let signingRequester = ["codesign", "security"].first { tree.contains("\($0) wants to use the “tm-signing” keychain.") }
    let isSigningKeychain = signingRequester != nil
    let signingRequesterRunning: (String) -> Bool = { line in
      guard let signingRequester else { return false }
      return line.hasSuffix("/\(signingRequester)") || line.hasSuffix(" \(signingRequester)")
    }
    guard isChromiumSafeStorage || isSecureStore || isAntigravity || isSigningKeychain || isSwiftPackageKeychain || isChromeKeychainMissing else {
      let text = tree.split(separator: "\n").filter { $0.contains("wants to") || $0.contains("cannot be found") || $0.contains("trying to") }.prefix(2).joined(separator: " ")
      installPrompts[id] = "Unclassified SecurityAgent request: \(text.isEmpty ? String(tree.prefix(200)) : String(text.prefix(300)))"
      print("authorization window \(id): inspect unclassified SecurityAgent request")
      continue
    }
    let request = isChromiumSafeStorage ? "Chromium Safe Storage" : isSwiftPackageKeychain ? "\(githubRequester!) github.com"
      : isChromeKeychainMissing ? "Chrome keychain" : isSecureStore ? "One SecureStore"
      : isSigningKeychain ? "tm-signing" : "Antigravity storage"
    let button: String
    if isSecureStore && !(proofBuild.map { teamMachineProofRunning($0, processes) } ?? secureStoreRequesterRunning) {
      button = "Deny"
    } else if (isAntigravity && !antigravityRunning)
                || (isSigningKeychain && !processes.contains(where: signingRequesterRunning)) || isChromeKeychainMissing {
      button = "Cancel"
    } else if isChromiumSafeStorage, try processList()?.contains(where: chromeForTestingRequester) == false {
      button = "Deny"
    } else if let githubRequester, try processList()?.contains(where: { githubKeychainRequesterRunning(githubRequester, $0) }) == false {
      button = "Deny"
    } else {
      print("keychain window \(id): inspect \(request)")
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
      print("keychain window \(id): inspect stale request; \(button) button unavailable")
      continue
    }
    if dry { print("keychain window \(id): would press \(button) on stale request"); continue }
    if let proofBuild {
      guard let fresh = try processList(), !teamMachineProofRunning(proofBuild, fresh) else {
        print("keychain window \(id): inspect \(request)")
        continue
      }
    }
    if isAntigravity || isChromiumSafeStorage || isSigningKeychain || isSwiftPackageKeychain {
      let requester = isAntigravity ? antigravityRequester : isSigningKeychain ? signingRequesterRunning
        : githubRequester.map { name in { githubKeychainRequesterRunning(name, $0) } } ?? chromeForTestingRequester
      guard try processList()?.contains(where: requester) == false else {
        print("keychain window \(id): inspect \(request)")
        continue
      }
    }
    _ = cua("click", ["pid": pid, "window_id": id, "element_token": token, "session": session])
    attempted.append((pid, id, button, !isChromiumSafeStorage && !isSigningKeychain && !isSwiftPackageKeychain && !isChromeKeychainMissing && proofBuild == nil))
  }
  if !attempted.isEmpty,
     let visible = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] {
    var remaining = securityAgentWindows(visible)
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
      print("keychain window \(action.id): \(stillVisible ? "still visible after" : "cleared after") \(action.button)")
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
  if elements.isEmpty {
    // screen-recording preflight can block WindowServer while securityd is stalled.
    if !authorizationPrompts.isEmpty {
      print("window \(id): left for the user: unreadable while an authorization dialog is present")
      continue
    }
    var pixels = target
    pixels["include_accessibility_tree"] = false
    pixels["max_image_dimension"] = 0
    let image = cua("get_window_state", pixels)
    let prompt = image["screenshot_frame_valid"] as? Bool == true ? readPrompt(in: image) : nil
    let bounds = (window[kCGWindowBounds as String] as? [String: Any]).flatMap {
      CGRect(dictionaryRepresentation: $0 as CFDictionary)
    }
    switch prompt {
    case .iCloudSignIn?:
      try endICloudSignIn(window)
    case .agentScreenRecording?:
      reportScreenRecordingPrompt(id)
    case let .removableVolume(_, _, question)?:
      if let bounds, answerFromScreen(window: id, bounds: bounds, question: question) { continue }
      hiddenVolumePrompts.append("window \(id): \(question)")
      print("window \(id): left for the user: hidden removable-volume prompt: \(question)")
    case nil:
      if let bounds, answerKnownPrompt(window: id, bounds: bounds) { continue }
      let report = "window \(id): left for the user: unreadable prompt (\(image["refusal"] ?? state["refusal"] ?? "no question on screen"))"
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
if !prompts.isEmpty || !authorizationPrompts.isEmpty { _ = cua("end_session", ["session": session]) }
let scheduled = ProcessInfo.processInfo.environment["TM_SCHEDULED_COMMAND_ID"] ?? ""
if !dry && (scheduled == "volume-prompt-answer" || scheduled == "volume-prompt-answer-internal-toolchain") {
  if !hiddenVolumePrompts.isEmpty {
    FileHandle.standardError.write(Data("error: a removable-volume prompt could not be answered automatically; inspect it on the host\n".utf8))
    FileHandle.standardError.write(Data((hiddenVolumePrompts.joined(separator: "\n") + "\n").utf8))
    exit(1)
  }
  // a prompt nothing here answers holds its requester until someone traces the requester and fixes the access.
  if !unansweredPrompts.isEmpty {
    FileHandle.standardError.write(Data(("error: a system prompt nothing answers is open; trace its requester\n" + unansweredPrompts.joined(separator: "\n") + "\n").utf8))
    exit(1)
  }
  if !authorizationPrompts.isEmpty,
     let visible = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] {
    let pending = securityAgentWindows(visible)
    let installs = pending.compactMap { window in
      (window[kCGWindowNumber as String] as? Int).flatMap { installPrompts[$0] }
    }
    var messages = Array(Set(installs)).sorted()
    if installs.count < pending.count {
      messages.append("A SecurityAgent prompt is still present. Identify the requester and the access it needs.")
    }
    if !messages.isEmpty {
      FileHandle.standardError.write(Data((messages.joined(separator: "\n") + "\n").utf8))
      exit(1)
    }
  }
}
