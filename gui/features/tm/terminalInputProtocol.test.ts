import { expect, test } from 'bun:test'

import {
  applyTerminalInputControl,
  createTerminalInputLane,
  enqueueTerminalInput,
  pendingTerminalInputFrames,
} from './terminalInputProtocol'

test('terminal input reset resequences only unacknowledged bytes under a fresh stream', () => {
  const lane = createTerminalInputLane('session-1')
  const firstStream = lane.streamID
  enqueueTerminalInput(lane, 'YQ==')
  enqueueTerminalInput(lane, 'Yg==')
  enqueueTerminalInput(lane, 'Yw==')

  expect(
    applyTerminalInputControl(lane, {
      type: 'term.input.ack',
      session_id: 'session-1',
      stream_id: firstStream,
      input_seq: 1,
    }),
  ).toEqual({ handled: true, invalid: false, replay: [] })

  const reset = applyTerminalInputControl(lane, {
    type: 'term.input.reset',
    session_id: 'session-1',
    stream_id: firstStream,
    next_input_seq: 7,
  })
  expect(reset.handled).toBe(true)
  expect(reset.invalid).toBe(false)
  expect(lane.streamID).not.toBe(firstStream)
  expect(reset.replay.map((frame) => [frame.input_seq, frame.bytes_b64])).toEqual([
    [7, 'Yg=='],
    [8, 'Yw=='],
  ])
  expect(lane.nextSequence).toBe(9)
  expect(pendingTerminalInputFrames(lane)).toEqual([...reset.replay])
})

test('terminal input control fails closed on malformed acknowledgements', () => {
  const lane = createTerminalInputLane('session-1')
  expect(
    applyTerminalInputControl(lane, {
      type: 'term.input.ack',
      session_id: 'session-1',
      stream_id: lane.streamID,
      input_seq: 1.5,
    }),
  ).toEqual({ handled: true, invalid: true, replay: [] })
})
