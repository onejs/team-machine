import { encodeBase64URL } from './encryption/encoding'
import { encryptionRandomBytes } from './encryption/random'

export const MAX_PENDING_TERMINAL_INPUTS = 512

export type TerminalInputLane = {
  readonly sessionID: string
  streamID: string
  nextSequence: number
  pending: Map<number, string>
}

export type TerminalInputFrame = {
  readonly op: 'term.input'
  readonly session: string
  readonly stream_id: string
  readonly input_seq: number
  readonly bytes_b64: string
}

export type TerminalInputControlResult = {
  readonly handled: boolean
  readonly invalid: boolean
  readonly replay: readonly TerminalInputFrame[]
}

export function createTerminalInputLane(sessionID: string): TerminalInputLane {
  return {
    sessionID,
    streamID: `term:${encodeBase64URL(encryptionRandomBytes(12))}`,
    nextSequence: 1,
    pending: new Map(),
  }
}

export function enqueueTerminalInput(
  lane: TerminalInputLane,
  bytesB64: string,
): TerminalInputFrame | undefined {
  if (!bytesB64) return undefined
  if (lane.pending.size >= MAX_PENDING_TERMINAL_INPUTS) {
    throw new Error('terminal input queue is full')
  }
  const frame = terminalInputFrame(lane, lane.nextSequence, bytesB64)
  lane.nextSequence += 1
  lane.pending.set(frame.input_seq, bytesB64)
  return frame
}

export function pendingTerminalInputFrames(lane: TerminalInputLane): TerminalInputFrame[] {
  return Array.from(lane.pending, ([sequence, bytesB64]) =>
    terminalInputFrame(lane, sequence, bytesB64),
  )
}

export function applyTerminalInputControl(
  lane: TerminalInputLane,
  message: Record<string, unknown>,
): TerminalInputControlResult {
  if (typeof message.type !== 'string' || !message.type.startsWith('term.input.')) {
    return { handled: false, invalid: false, replay: [] }
  }
  if (message.session_id !== lane.sessionID || message.stream_id !== lane.streamID) {
    return { handled: true, invalid: false, replay: [] }
  }
  if (message.type === 'term.input.ack') {
    if (
      typeof message.input_seq !== 'number' ||
      !Number.isSafeInteger(message.input_seq) ||
      message.input_seq < 1
    ) {
      return { handled: true, invalid: true, replay: [] }
    }
    for (const sequence of lane.pending.keys()) {
      if (sequence <= message.input_seq) lane.pending.delete(sequence)
    }
    return { handled: true, invalid: false, replay: [] }
  }
  if (message.type !== 'term.input.reset') {
    return { handled: true, invalid: true, replay: [] }
  }
  if (
    typeof message.next_input_seq !== 'number' ||
    !Number.isSafeInteger(message.next_input_seq) ||
    message.next_input_seq < 1
  ) {
    return { handled: true, invalid: true, replay: [] }
  }

  const pendingBytes = Array.from(lane.pending.values())
  lane.streamID = `term:${encodeBase64URL(encryptionRandomBytes(12))}`
  lane.pending = new Map()
  lane.nextSequence = message.next_input_seq
  for (const bytesB64 of pendingBytes) {
    lane.pending.set(lane.nextSequence, bytesB64)
    lane.nextSequence += 1
  }
  return {
    handled: true,
    invalid: false,
    replay: pendingTerminalInputFrames(lane),
  }
}

function terminalInputFrame(
  lane: TerminalInputLane,
  inputSequence: number,
  bytesB64: string,
): TerminalInputFrame {
  return {
    op: 'term.input',
    session: lane.sessionID,
    stream_id: lane.streamID,
    input_seq: inputSequence,
    bytes_b64: bytesB64,
  }
}
