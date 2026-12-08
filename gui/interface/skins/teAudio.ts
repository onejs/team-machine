import { One } from 'one'
import { encodeSkinSound, SKIN_SAMPLE_RATE as SAMPLE_RATE } from './skinAudio'

export type HardwareSoundKind = 'keyDown' | 'keyUp' | 'sendDown' | 'leverFlip'

// deterministic xorshift32 noise so synthesized mechanical micro-sounds stay identical across launches
function createNoise(seed: number) {
  let state = seed >>> 0
  return () => {
    state ^= state << 13
    state ^= state >>> 17
    state ^= state << 5
    return ((state >>> 0) / 0xffffffff) * 2 - 1
  }
}

// synthesize crisp, matte PBT/ABS tactile micro-sounds (16-34ms) with damped body
// resonance + tiny switch-leaf transient so presses feel physical, never beepy.
function synthSamples(kind: HardwareSoundKind): Float32Array<ArrayBuffer> {
  const durationSec = kind === 'keyUp' ? 0.016 : kind === 'keyDown' ? 0.024 : kind === 'sendDown' ? 0.030 : 0.036
  const length = Math.round(SAMPLE_RATE * durationSec)
  const out = new Float32Array(new ArrayBuffer(length * 4))
  const noise = createNoise(kind === 'keyDown' ? 104729 : kind === 'keyUp' ? 224737 : kind === 'sendDown' ? 350377 : 611953)
  let lp = 0
  let hpPrev = 0

  for (let i = 0; i < length; i++) {
    const t = i / SAMPLE_RATE
    const n = noise()
    lp += (n - lp) * 0.28
    const hp = n - hpPrev * 0.72
    hpPrev = n

    let s = 0
    if (kind === 'keyDown') {
      // soft matte ABS bottom-out thock + subtle micro-switch snap
      const body = Math.sin(2 * Math.PI * (255 - t * 2400) * t) * Math.exp(-t * 175) * 0.62
      const housing = Math.sin(2 * Math.PI * 520 * t) * Math.exp(-t * 280) * 0.28
      const leaf = hp * Math.exp(-t * 680) * 0.34
      const thump = lp * Math.exp(-t * 210) * 0.26
      s = body + housing + leaf + thump
    } else if (kind === 'keyUp') {
      // lighter, higher plastic top-out tick on spring rebound
      const tick = Math.sin(2 * Math.PI * 760 * t) * Math.exp(-t * 360) * 0.30
      const snap = hp * Math.exp(-t * 920) * 0.36
      s = (tick + snap) * 0.72
    } else if (kind === 'sendDown') {
      // slightly deeper, fuller mechanical clack for the active signal-orange send key
      const body = Math.sin(2 * Math.PI * (205 - t * 1800) * t) * Math.exp(-t * 140) * 0.72
      const click = Math.sin(2 * Math.PI * 1380 * t) * Math.exp(-t * 460) * 0.30
      const leaf = hp * Math.exp(-t * 540) * 0.38
      const cavity = lp * Math.exp(-t * 180) * 0.28
      s = body + click + leaf + cavity
    } else {
      // knurled steel toggle lever detent snick (initial release + metallic latch 9ms later)
      const first = (Math.sin(2 * Math.PI * 1650 * t) * 0.35 + hp * 0.42) * Math.exp(-t * 520)
      const dt2 = t - 0.0085
      const latch = dt2 > 0
        ? (Math.sin(2 * Math.PI * 410 * dt2) * 0.55 + Math.sin(2 * Math.PI * 2450 * dt2) * 0.32 + hp * 0.35) * Math.exp(-dt2 * 260)
        : 0
      s = first + latch
    }

    // 1.2ms linear fade-out tail prevents any DC pop at buffer end
    const fadeTail = i > length - 28 ? (length - i) / 28 : 1
    out[i] = Math.tanh(s * 1.15) * fadeTail
  }
  return out
}

const SOUND_VOLUME: Record<HardwareSoundKind, number> = {
  keyDown: 0.26,
  keyUp: 0.16,
  sendDown: 0.32,
  leverFlip: 0.30,
}

type WebAudioBuffer = {
  copyToChannel(source: Float32Array<ArrayBuffer>, channelNumber: number): void
}

type WebAudioGainNode = {
  gain: { value: number }
  connect(dest: unknown): void
}

type WebAudioBufferSource = {
  buffer: WebAudioBuffer | null
  connect(dest: unknown): void
  start(): void
}

type WebAudioContext = {
  state: string
  destination: unknown
  resume(): Promise<void>
  createBuffer(channels: number, length: number, sampleRate: number): WebAudioBuffer
  createBufferSource(): WebAudioBufferSource
  createGain(): WebAudioGainNode
}

type NativePlayer = ReturnType<typeof One.Audio.createPlayer>
const nativePlayers = new Map<HardwareSoundKind, NativePlayer>()
const pendingNativePlayers = new Set<HardwareSoundKind>()
const nativePlayedAt = new Map<HardwareSoundKind, number>()
let webCtx: WebAudioContext | null | undefined
const webBuffers = new Map<HardwareSoundKind, WebAudioBuffer>()
const rawSamples = new Map<HardwareSoundKind, Float32Array<ArrayBuffer>>()

function getSamples(kind: HardwareSoundKind): Float32Array<ArrayBuffer> {
  let samples = rawSamples.get(kind)
  if (!samples) {
    samples = synthSamples(kind)
    rawSamples.set(kind, samples)
  }
  return samples
}

function playWebSound(kind: HardwareSoundKind) {
  if (webCtx === null) return
  try {
    if (!webCtx) {
      const globals = globalThis as unknown as {
        AudioContext?: new () => WebAudioContext
        webkitAudioContext?: new () => WebAudioContext
      }
      const Ctor = globals.AudioContext ?? globals.webkitAudioContext
      if (!Ctor) {
        webCtx = null
        return
      }
      webCtx = new Ctor()
    }
    if (webCtx.state === 'suspended') void webCtx.resume()
    let buffer = webBuffers.get(kind)
    if (!buffer) {
      const samples = getSamples(kind)
      buffer = webCtx.createBuffer(1, samples.length, SAMPLE_RATE)
      buffer.copyToChannel(samples, 0)
      webBuffers.set(kind, buffer)
    }
    const source = webCtx.createBufferSource()
    const gain = webCtx.createGain()
    source.buffer = buffer
    gain.gain.value = SOUND_VOLUME[kind]
    source.connect(gain)
    gain.connect(webCtx.destination)
    source.start()
  } catch {
    // ignore unavailable web audio
  }
}

const REWIND_WINDOW_MS = 50

function startNativePlayer(kind: HardwareSoundKind, player: NativePlayer) {
  const now = performance.now()
  const lastPlayed = nativePlayedAt.get(kind) ?? 0
  nativePlayedAt.set(kind, now)
  // avoid synchronous getPlayerStatus IPC on press/release; micro-sounds are 16-36ms
  if (now - lastPlayed < REWIND_WINDOW_MS) {
    void player.seekTo(0).then(() => player.play()).catch(() => {})
  } else {
    player.play()
  }
}

function playNativeSound(kind: HardwareSoundKind) {
  try {
    const existing = nativePlayers.get(kind)
    if (existing) {
      startNativePlayer(kind, existing)
      return
    }
    if (pendingNativePlayers.has(kind)) return
    pendingNativePlayers.add(kind)
    // keep first-tap WAV encoding and AVPlayer creation off the pointer-down frame
    setTimeout(() => {
      pendingNativePlayers.delete(kind)
      try {
        let player = nativePlayers.get(kind)
        if (!player) {
          const uri = encodeSkinSound(getSamples(kind))
          player = One.Audio.createPlayer(uri)
          player.volume = SOUND_VOLUME[kind]
          nativePlayers.set(kind, player)
        }
        startNativePlayer(kind, player)
      } catch {
        nativePlayers.delete(kind)
      }
    }, 0)
  } catch {
    nativePlayers.delete(kind)
  }
}

export function playHardwareSound(kind: HardwareSoundKind) {
  if (One.platform === 'web') playWebSound(kind)
  else playNativeSound(kind)
}
