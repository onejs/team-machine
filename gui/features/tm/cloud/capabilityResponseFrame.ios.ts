import type { CapabilityStreamDecoder } from './streamFraming'

const BACKGROUND_FRAME_BYTES = 256 * 1024

export function decodeCapabilityResponseFrame(decoder: CapabilityStreamDecoder, frame: Uint8Array) {
  return frame.byteLength >= BACKGROUND_FRAME_BYTES
    ? decoder.decode(frame, 'background')
    : decoder.decode(frame)
}
