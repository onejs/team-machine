import AVFoundation
import FluidAudio
import Foundation

// on-device speech to text through FluidAudio: Parakeet Ultra (`ultra`) and
// Phonon-2 (`phonon2`). models download only when the user asks for them in
// speech settings; recording keeps 16 kHz mono samples, commits quiet-split
// prefixes once the live tail reaches 18s so long dictations stay O(1) on the
// Neural Engine, and skips partial passes across silent intervals.

private enum FluidSpeechError: LocalizedError {
  case unknownModel(String)
  case unsupported(String)
  case notDownloaded
  case permissionDenied
  case noInput
  case notRecording

  var errorDescription: String? {
    switch self {
    case .unknownModel(let id): return "Unknown speech model \(id)."
    case .unsupported(let name): return "\(name) needs a newer iOS version."
    case .notDownloaded: return "Download this speech model in Speech settings first."
    case .permissionDenied: return "Microphone access is off for Team Machine."
    case .noInput: return "No microphone input is available."
    case .notRecording: return "Not recording."
    }
  }
}

private func asrVersion(_ id: String) throws -> AsrModelVersion {
  switch id {
  case "parakeet-ultra": return .ultra
  case "phonon-2": return .phonon2
  default: throw FluidSpeechError.unknownModel(id)
  }
}

private func ensureSupported(_ id: String) throws {
  if id == "phonon-2" {
    guard #available(iOS 18, *) else { throw FluidSpeechError.unsupported("Phonon-2") }
  }
}

// fifo staging buffer filled synchronously from the audio tap so capture never
// spawns a Swift Task per ~85 ms audio callback
private final class SampleBuffer: @unchecked Sendable {
  private let lock = NSLock()
  private var pending: [Float] = []

  func append(_ ptr: UnsafeBufferPointer<Float>) {
    lock.lock()
    pending.append(contentsOf: ptr)
    lock.unlock()
  }

  func drain(into destination: inout [Float]) {
    lock.lock()
    if !pending.isEmpty {
      destination.append(contentsOf: pending)
      pending.removeAll(keepingCapacity: true)
    }
    lock.unlock()
  }

  func clear() {
    lock.lock()
    pending.removeAll(keepingCapacity: false)
    lock.unlock()
  }
}

private func rms(_ slice: ArraySlice<Float>) -> Float {
  guard !slice.isEmpty else { return 0 }
  var sum: Float = 0
  for sample in slice { sum += sample * sample }
  return sqrt(sum / Float(slice.count))
}

// picks the quietest 200 ms window center in [from, to) so prefix commits land on pauses
private func findQuietSplit(in samples: [Float], from: Int, to: Int) -> Int {
  let window = 3200
  let step = 1600
  let end = min(to, samples.count)
  guard end - from >= window else { return end }
  var bestSplit = end
  var bestEnergy = Float.greatestFiniteMagnitude
  var start = from
  while start + window <= end {
    let energy = rms(samples[start..<(start + window)])
    if energy < bestEnergy {
      bestEnergy = energy
      bestSplit = start + window / 2
    }
    start += step
  }
  return bestSplit
}

private func joinTranscript(_ committed: String, _ tail: String) -> String {
  let a = committed.trimmingCharacters(in: .whitespacesAndNewlines)
  let b = tail.trimmingCharacters(in: .whitespacesAndNewlines)
  if a.isEmpty { return b }
  if b.isEmpty { return a }
  return "\(a) \(b)"
}

// owns the loaded manager and the bounded capture buffer
private actor FluidSpeechEngine {
  private static let minPartialSamples = 8_000        // 0.5 s at 16 kHz
  private static let minNewSamplesForPartial = 6_400  // 0.4 s of new audio
  private static let commitTriggerSamples = 288_000   // 18 s live tail cap
  private static let commitSearchStart = 192_000      // 12 s
  private static let commitSearchEnd = 256_000        // 16 s
  private static let silenceRmsFloor: Float = 0.0025  // ~ -52 dBFS

  private let buffer: SampleBuffer
  private var manager: AsrManager?
  private var loadedModel: String?
  // one load serves the warm-up and the first pass that needs it
  private var loading: (model: String, task: Task<AsrManager, Error>)?
  private var samples: [Float] = []
  private var committedText = ""
  private var lastPartialCount = 0
  private var hasPartialForTail = false
  private var generation: UInt64 = 0
  private var transcribing = false

  init(buffer: SampleBuffer) {
    self.buffer = buffer
  }

  func manager(for id: String) async throws -> AsrManager {
    if let manager, loadedModel == id { return manager }
    if let loading, loading.model == id { return try await loading.task.value }
    let version = try asrVersion(id)
    guard AsrModels.modelsExist(at: AsrModels.defaultCacheDirectory(for: version), version: version)
    else { throw FluidSpeechError.notDownloaded }
    let task = Task {
      let models = try await AsrModels.loadFromCache(version: version)
      let manager = AsrManager(config: .default)
      try await manager.loadModels(models)
      return manager
    }
    loading = (id, task)
    defer { if loading?.task == task { loading = nil } }
    let manager = try await task.value
    self.manager = manager
    self.loadedModel = id
    return manager
  }

  func release() async {
    await manager?.cleanup()
    manager = nil
    loadedModel = nil
  }

  func reset() {
    generation &+= 1
    buffer.clear()
    samples.removeAll(keepingCapacity: false)
    committedText = ""
    lastPartialCount = 0
    hasPartialForTail = false
  }

  // nil when a pass is already running, there is too little new audio, or the
  // newest interval is pure silence after an already-emitted partial
  func partial(model id: String) async throws -> String? {
    guard !transcribing else { return nil }
    buffer.drain(into: &samples)
    guard samples.count > Self.minPartialSamples else { return nil }
    let newCount = samples.count - lastPartialCount
    guard newCount >= Self.minNewSamplesForPartial else { return nil }
    if hasPartialForTail, rms(samples[lastPartialCount..<samples.count]) < Self.silenceRmsFloor {
      lastPartialCount = samples.count
      return nil
    }

    let startGen = generation
    transcribing = true
    defer { transcribing = false }

    while samples.count >= Self.commitTriggerSamples {
      let split = findQuietSplit(in: samples, from: Self.commitSearchStart, to: Self.commitSearchEnd)
      let prefix = Array(samples[0..<split])
      let chunkText = try await run(model: id, audio: prefix)
      guard generation == startGen else { return nil }
      committedText = joinTranscript(committedText, chunkText)
      samples.removeFirst(split)
      lastPartialCount = max(0, lastPartialCount - split)
      hasPartialForTail = false
      buffer.drain(into: &samples)
    }

    let tailSnapshot = samples
    let tailText = tailSnapshot.count > 1600 ? try await run(model: id, audio: tailSnapshot) : ""
    guard generation == startGen else { return nil }
    lastPartialCount = tailSnapshot.count
    hasPartialForTail = true
    return joinTranscript(committedText, tailText)
  }

  func final(model id: String) async throws -> String {
    let startGen = generation
    while transcribing {
      try await Task.sleep(nanoseconds: 50_000_000)
      guard generation == startGen else { return "" }
    }
    transcribing = true
    defer { transcribing = false }

    buffer.drain(into: &samples)
    while samples.count >= Self.commitTriggerSamples {
      let split = findQuietSplit(in: samples, from: Self.commitSearchStart, to: Self.commitSearchEnd)
      let prefix = Array(samples[0..<split])
      let chunkText = try await run(model: id, audio: prefix)
      guard generation == startGen else { return "" }
      committedText = joinTranscript(committedText, chunkText)
      samples.removeFirst(split)
    }

    let tail = samples
    let tailText = tail.count > 1600 ? try await run(model: id, audio: tail) : ""
    guard generation == startGen else { return "" }
    let full = joinTranscript(committedText, tailText)
    samples.removeAll(keepingCapacity: false)
    committedText = ""
    lastPartialCount = 0
    hasPartialForTail = false
    return full
  }

  func file(model id: String, url: URL) async throws -> String {
    let manager = try await manager(for: id)
    var state = TdtDecoderState.make(decoderLayers: await manager.decoderLayerCount)
    return try await manager.transcribe(url, decoderState: &state).text
  }

  private func run(model id: String, audio: [Float]) async throws -> String {
    let manager = try await manager(for: id)
    var state = TdtDecoderState.make(decoderLayers: await manager.decoderLayerCount)
    return try await manager.transcribe(audio, decoderState: &state).text
  }
}

private final class AudioCaptureState: @unchecked Sendable {
  var sessionActive = false
}

@MainActor final class FluidSpeech: PeachModule {
  private let sampleBuffer = SampleBuffer()
  private let engine: FluidSpeechEngine
  private let audioEngine = AVAudioEngine()
  private let audioQueue = DispatchQueue(label: "tm.fluid-speech.audio")
  private let audioState = AudioCaptureState()
  private var recordingModel: String?
  private var partialTask: Task<Void, Never>?
  private var releaseTask: Task<Void, Never>?
  private var lastPartial = ""
  private var downloadProgress: ((String, Double) -> Void)?
  private var partialTranscript: ((String) -> Void)?

  init() {
    self.engine = FluidSpeechEngine(buffer: sampleBuffer)
  }

  func onDownloadProgress(_ handler: @escaping (String, Double) -> Void) {
    downloadProgress = handler
  }

  func onPartial(_ handler: @escaping (String) -> Void) {
    partialTranscript = handler
  }

  func isSupported(_ id: String) -> Bool {
    (try? ensureSupported(id)) != nil
  }

  func isModelReady(_ id: String) -> Bool {
    guard let version = try? asrVersion(id) else { return false }
    return AsrModels.modelsExist(at: AsrModels.defaultCacheDirectory(for: version), version: version)
  }

  func downloadModel(_ id: String) async throws {
    try ensureSupported(id)
    let version = try asrVersion(id)
    try await AsrModels.download(version: version) { [weak self] progress in
      DispatchQueue.main.async { [weak self] in
        self?.downloadProgress?(id, progress.fractionCompleted)
      }
    }
  }

  func deleteModel(_ id: String) async throws {
    let version = try asrVersion(id)
    await engine.release()
    let dir = AsrModels.defaultCacheDirectory(for: version)
    try await Task.detached(priority: .utility) {
      if FileManager.default.fileExists(atPath: dir.path) { try FileManager.default.removeItem(at: dir) }
    }.value
  }

  func startRecording(_ id: String) async throws {
    try ensureSupported(id)
    releaseTask?.cancel()
    guard await AVAudioApplication.requestRecordPermission() else { throw FluidSpeechError.permissionDenied }
    guard isModelReady(id) else { throw FluidSpeechError.notDownloaded }
    await engine.reset()
    try await beginCapture()
    recordingModel = id
    lastPartial = ""
    // the microphone records while the model loads; its first pass reads everything captured.
    Task { [engine] in _ = try? await engine.manager(for: id) }
    partialTask = Task { [weak self] in
      while !Task.isCancelled {
        try? await Task.sleep(nanoseconds: 1_500_000_000)
        guard let self, !Task.isCancelled, let model = self.recordingModel else { return }
        if let text = try? await self.engine.partial(model: model), text != self.lastPartial {
          self.lastPartial = text
          self.partialTranscript?(text)
        }
      }
    }
  }

  func stopRecording() async throws -> String {
    guard let id = recordingModel else { throw FluidSpeechError.notRecording }
    endCapture()
    defer { scheduleRelease() }
    return try await engine.final(model: id)
  }

  func cancelRecording() {
    endCapture()
    Task { [engine] in await engine.reset() }
    scheduleRelease()
  }

  func transcribeFile(_ id: String, _ path: String) async throws -> String {
    try ensureSupported(id)
    defer { scheduleRelease() }
    return try await engine.file(model: id, url: URL(fileURLWithPath: path))
  }

  private func beginCapture() async throws {
    let audioEngine = self.audioEngine
    let sampleBuffer = self.sampleBuffer
    let audioState = self.audioState
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      audioQueue.async {
        do {
          let session = AVAudioSession.sharedInstance()
          try session.setCategory(.playAndRecord, mode: .measurement, options: [.defaultToSpeaker, .allowBluetoothHFP])
          try session.setActive(true)
          audioState.sessionActive = true
          let input = audioEngine.inputNode
          let inputFormat = input.outputFormat(forBus: 0)
          guard inputFormat.sampleRate > 0,
            let target = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 16000, channels: 1, interleaved: false),
            let converter = AVAudioConverter(from: inputFormat, to: target)
          else { throw FluidSpeechError.noInput }
          input.installTap(onBus: 0, bufferSize: 4096, format: inputFormat) { buffer, _ in
            let capacity = AVAudioFrameCount(Double(buffer.frameLength) * 16000 / inputFormat.sampleRate) + 16
            guard let out = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: capacity) else { return }
            var consumed = false
            var error: NSError?
            converter.convert(to: out, error: &error) { _, status in
              if consumed {
                status.pointee = .noDataNow
                return nil
              }
              consumed = true
              status.pointee = .haveData
              return buffer
            }
            guard error == nil, let channel = out.floatChannelData?[0] else { return }
            sampleBuffer.append(UnsafeBufferPointer(start: channel, count: Int(out.frameLength)))
          }
          audioEngine.prepare()
          try audioEngine.start()
          continuation.resume()
        } catch {
          if audioState.sessionActive {
            audioState.sessionActive = false
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
          }
          continuation.resume(throwing: error)
        }
      }
    }
  }

  private func endCapture() {
    partialTask?.cancel()
    partialTask = nil
    recordingModel = nil
    let audioEngine = self.audioEngine
    let audioState = self.audioState
    audioQueue.async {
      if audioEngine.isRunning { audioEngine.stop() }
      audioEngine.inputNode.removeTap(onBus: 0)
      if audioState.sessionActive {
        audioState.sessionActive = false
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
      }
    }
  }

  // the loaded encoder holds hundreds of MB; free it a minute after last use
  private func scheduleRelease() {
    releaseTask?.cancel()
    releaseTask = Task { [engine] in
      try? await Task.sleep(nanoseconds: 60_000_000_000)
      if !Task.isCancelled { await engine.release() }
    }
  }
}
