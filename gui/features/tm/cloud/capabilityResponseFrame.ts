import type { CapabilityStreamDecoder } from './streamFraming'

export function decodeCapabilityResponseFrame(decoder: CapabilityStreamDecoder, frame: Uint8Array) {
  return decoder.decode(frame)
}
