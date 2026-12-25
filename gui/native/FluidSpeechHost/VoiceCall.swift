import AVFoundation
import Foundation
import UIKit

// one live conversation: the microphone goes up a websocket as 24 kHz pcm and the
// answer plays as it arrives. ios's voice processing takes the speaker's own sound
// back out of the microphone, so talking over the answer works without headphones.
// everything that is not sound passes through as json for the app to handle.
@MainActor final class VoiceCall: PeachModule {
  private let audio = VoiceCallAudio()
  private var socket: URLSessionWebSocketTask?
  private var messageHandler: ((String) -> Void)?
  private var speakingHandler: ((Bool) -> Void)?
  private var endHandler: ((String) -> Void)?

  init() {}

  func onMessage(_ handler: @escaping (String) -> Void) { messageHandler = handler }
  func onSpeaking(_ handler: @escaping (Bool) -> Void) { speakingHandler = handler }
  func onEnd(_ handler: @escaping (String) -> Void) { endHandler = handler }

  func start(_ url: String, _ hello: String) async throws {
    stop()
    guard let url = URL(string: url) else { throw VoiceCallError("The Mac's address is not valid.") }
    guard await AVAudioApplication.requestRecordPermission() else {
      throw VoiceCallError("Allow the microphone for this app in Settings.")
    }
    let configuration = URLSessionConfiguration.ephemeral
    // a quiet stretch sends nothing back, which must not count as a timeout.
    configuration.timeoutIntervalForRequest = 24 * 60 * 60
    let session = URLSession(configuration: configuration)
    let socket = session.webSocketTask(with: url)
    session.finishTasksAndInvalidate()
    self.socket = socket
    socket.resume()
    // before the microphone opens, so a refusal from the mac arrives either way.
    receive(from: socket)
    try await socket.send(.string(hello))
    guard self.socket === socket else { return }
    do {
      try await audio.start(
        send: { [weak socket] data in socket?.send(.data(data)) { _ in } },
        speaking: { [weak self] value in DispatchQueue.main.async { self?.speakingHandler?(value) } },
        failed: { [weak self] message in DispatchQueue.main.async { self?.end(message, from: socket) } }
      )
    } catch {
      stop()
      throw error
    }
    guard self.socket === socket else { return audio.stop() }
    UIApplication.shared.isIdleTimerDisabled = true
  }

  func send(_ message: String) { socket?.send(.string(message)) { _ in } }

  func setMuted(_ muted: Bool) { audio.setMuted(muted) }

  func stop() {
    guard let socket else { return }
    self.socket = nil
    socket.cancel(with: .normalClosure, reason: nil)
    audio.stop()
    UIApplication.shared.isIdleTimerDisabled = false
  }

  private func end(_ reason: String, from ended: URLSessionWebSocketTask) {
    guard socket === ended else { return }
    stop()
    endHandler?(reason)
  }

  private func receive(from socket: URLSessionWebSocketTask) {
    let audio = audio
    socket.receive { [weak self] result in
      switch result {
      case .success(.data(let data)): audio.play(data)
      case .success(.string(let text)):
        if text == #"{"type":"flush"}"# { audio.flush() }
        else { DispatchQueue.main.async { self?.deliver(text, from: socket) } }
      case .success: break
      case .failure(let error):
        let reason = socket.closeCode == .invalid ? error.localizedDescription : ""
        DispatchQueue.main.async { self?.end(reason, from: socket) }
        return
      }
      DispatchQueue.main.async { self?.receiveNext(from: socket) }
    }
  }

  private func receiveNext(from socket: URLSessionWebSocketTask) {
    if self.socket === socket { receive(from: socket) }
  }

  private func deliver(_ text: String, from socket: URLSessionWebSocketTask) {
    if self.socket === socket { messageHandler?(text) }
  }
}

private struct VoiceCallError: LocalizedError {
  let errorDescription: String?
  init(_ message: String) { errorDescription = message }
}

private final class VoiceCallAudio: @unchecked Sendable {
  private static let wire = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 24000, channels: 1, interleaved: true)!
  private static let playback = AVAudioFormat(standardFormatWithSampleRate: 24000, channels: 1)!
  private let queue = DispatchQueue(label: "tm.voice-call.audio")
  private var engine: AVAudioEngine?
  private var player: AVAudioPlayerNode?
  private var observers: [NSObjectProtocol] = []
  private var queued = 0
  // buffers scheduled before a flush still report back after it
  private var generation = 0
  private var restarts: [Date] = []
  private var muted = false
  private var send: ((Data) -> Void)?
  private var speaking: ((Bool) -> Void)?
  private var failed: ((String) -> Void)?

  func start(send: @escaping (Data) -> Void, speaking: @escaping (Bool) -> Void, failed: @escaping (String) -> Void) async throws {
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      queue.async {
        self.send = send
        self.speaking = speaking
        self.failed = failed
        self.muted = false
        continuation.resume(with: Result {
          let session = AVAudioSession.sharedInstance()
          try session.setCategory(.playAndRecord, mode: .voiceChat, options: [.defaultToSpeaker, .allowBluetoothHFP])
          try session.setActive(true)
          do { try self.begin() } catch {
            self.end()
            throw error
          }
          self.observe()
        })
      }
    }
  }

  private func begin() throws {
    let engine = AVAudioEngine()
    try engine.inputNode.setVoiceProcessingEnabled(true)
    let player = AVAudioPlayerNode()
    engine.attach(player)
    self.engine = engine
    self.player = player
    try run(engine, player)
  }

  private func run(_ engine: AVAudioEngine, _ player: AVAudioPlayerNode) throws {
    engine.connect(player, to: engine.mainMixerNode, format: Self.playback)
    var converter: AVAudioConverter?
    engine.inputNode.installTap(onBus: 0, bufferSize: 2400, format: nil) { [weak self] buffer, _ in
      // voice processing can hand over several channels; the first is the cleaned voice.
      if converter?.inputFormat != buffer.format {
        converter = AVAudioConverter(from: buffer.format, to: Self.wire)
        if buffer.format.channelCount > 1 { converter?.channelMap = [0] }
      }
      guard let self, let converter else { return }
      let capacity = AVAudioFrameCount(Double(buffer.frameLength) * 24000 / buffer.format.sampleRate) + 16
      guard let out = AVAudioPCMBuffer(pcmFormat: Self.wire, frameCapacity: capacity) else { return }
      var consumed = false
      converter.convert(to: out, error: nil) { _, status in
        status.pointee = consumed ? .noDataNow : .haveData
        defer { consumed = true }
        return consumed ? nil : buffer
      }
      guard out.frameLength > 0, let samples = out.int16ChannelData?[0] else { return }
      let data = Data(bytes: samples, count: Int(out.frameLength) * 2)
      self.queue.async {
        // the services keep time by the microphone, so muting sends silence.
        self.send?(self.muted ? Data(count: data.count) : data)
      }
    }
    engine.prepare()
    try engine.start()
    player.play()
  }

  private func observe() {
    let center = NotificationCenter.default
    observers = [
      // headphones connecting or leaving, and voice processing settling in, stop the engine.
      // the same engine starts again: a new one would turn voice processing on afresh, which
      // is itself a change and would never end.
      center.addObserver(forName: .AVAudioEngineConfigurationChange, object: nil, queue: nil) { [weak self] note in
        guard let self else { return }
        self.queue.async {
          guard let engine = self.engine, let player = self.player, note.object as? AVAudioEngine === engine, !engine.isRunning else { return }
          self.restarts = self.restarts.filter { $0.timeIntervalSinceNow > -5 } + [Date()]
          guard self.restarts.count <= 8 else { self.failed?("The microphone kept restarting."); return }
          self.dropQueued()
          engine.inputNode.removeTap(onBus: 0)
          do { try self.run(engine, player) } catch { self.failed?(error.localizedDescription) }
        }
      },
      center.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: nil) { [weak self] note in
        guard (note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt) == AVAudioSession.InterruptionType.began.rawValue else { return }
        self?.failed?("Another app took the microphone.")
      },
    ]
  }

  func play(_ data: Data) {
    queue.async {
      let frames = AVAudioFrameCount(data.count / 2)
      guard frames > 0, let player = self.player, self.engine?.isRunning == true,
        let buffer = AVAudioPCMBuffer(pcmFormat: Self.playback, frameCapacity: frames),
        let samples = buffer.floatChannelData?[0]
      else { return }
      buffer.frameLength = frames
      data.withUnsafeBytes { raw in
        for index in 0..<Int(frames) {
          samples[index] = Float(Int16(littleEndian: raw.loadUnaligned(fromByteOffset: index * 2, as: Int16.self))) / 32768
        }
      }
      let generation = self.generation
      self.queued += 1
      if self.queued == 1 { self.speaking?(true) }
      player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { [weak self] _ in
        guard let self else { return }
        self.queue.async {
          guard generation == self.generation else { return }
          self.queued -= 1
          if self.queued == 0 { self.speaking?(false) }
        }
      }
    }
  }

  func flush() {
    queue.async {
      guard let player = self.player else { return }
      self.dropQueued()
      player.stop()
      player.play()
    }
  }

  func setMuted(_ muted: Bool) { queue.async { self.muted = muted } }

  func stop() { queue.async { self.end() } }

  private func dropQueued() {
    generation += 1
    if queued > 0 { speaking?(false) }
    queued = 0
  }

  private func tearDownEngine() {
    dropQueued()
    engine?.inputNode.removeTap(onBus: 0)
    engine?.stop()
    engine = nil
    player = nil
  }

  private func end() {
    observers.forEach(NotificationCenter.default.removeObserver)
    observers = []
    tearDownEngine()
    send = nil
    speaking = nil
    failed = nil
    try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
  }
}
