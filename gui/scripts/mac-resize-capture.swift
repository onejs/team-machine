import AppKit
import CoreMedia
import ScreenCaptureKit

final class Capture: NSObject, SCStreamOutput {
  func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
    guard let info = (CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]])?.first,
          let status = info[.status] as? Int,
          let rect = info[.screenRect] as? NSDictionary,
          let bounds = CGRect(dictionaryRepresentation: rect) else { return }
    let time = sample.presentationTimeStamp.seconds
    print("\(time) \(status) \(bounds.width) \(bounds.height)")
    fflush(stdout)
  }
}

@main struct ResizeCapture {
  static func main() async {
    do { try await capture() } catch {
      FileHandle.standardError.write(Data((error.localizedDescription + "\n").utf8))
      exit(1)
    }
  }

  @MainActor private static func capture() async throws {
    NSApplication.shared.setActivationPolicy(.prohibited)
    guard CommandLine.arguments.count == 2, CGPreflightScreenCaptureAccess(), let pid = Int32(CommandLine.arguments[1]) else {
      throw NSError(domain: "Window capture requires existing Screen Recording access", code: 1)
    }
    let deadline = ContinuousClock.now + .seconds(10)
    while ContinuousClock.now < deadline && kill(pid, 0) == 0 {
      let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
      if let window = content.windows.first(where: { $0.owningApplication?.processID == pid && $0.windowLayer <= 0 && $0.frame.width >= 320 }) {
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let config = SCStreamConfiguration()
        config.width = 320
        config.height = 240
        config.showsCursor = false
        config.minimumFrameInterval = CMTime(value: 1, timescale: 240)
        config.queueDepth = 5
        let stream = SCStream(filter: filter, configuration: config, delegate: nil)
        let output = Capture()
        try stream.addStreamOutput(output, type: .screen, sampleHandlerQueue: DispatchQueue(label: "frame-times"))
        try await stream.startCapture()
        while kill(pid, 0) == 0 { try await Task.sleep(for: .milliseconds(100)) }
        withExtendedLifetime(output) {}
        return
      }
      try await Task.sleep(for: .milliseconds(20))
    }
    throw NSError(domain: "Benchmark window did not appear", code: 2)
  }
}
