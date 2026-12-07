import { useCallback, useRef } from 'react'
import { terminalInputBase64 } from './api'
import {
  cloudConnectionMode,
  sendActiveCloudSessionInput,
} from './cloud/cloudConnectionRuntime'
import {
  applyTerminalInputControl,
  createTerminalInputLane,
  enqueueTerminalInput,
  pendingTerminalInputFrames,
  type TerminalInputLane,
} from './terminalInputProtocol'
import { routeTerminalInput } from './terminalInputTransport'

function encodeTerminalInput(text: string, enter: boolean) {
  return terminalInputBase64(enter ? `${text.replace(/\r\n|\r|\n/g, '\r\n')}\r` : text)
}

export function useTerminalInputController({
  send,
  close,
  postInput,
}: {
  send: (frame: unknown) => boolean
  close: () => void
  // POST /api/sessions/{id}/input — the viewport-passive carrier.
  postInput: (sessionID: string, bytesB64: string) => Promise<unknown>
}) {
  const lanesRef = useRef(new Map<string, TerminalInputLane>())
  const sendFrame = useCallback(
    (frame: unknown) => {
      try {
        return send(frame)
      } catch {
        close()
        return false
      }
    },
    [close, send],
  )

  const sendTerminalInput = useCallback(
    async (sessionID: string, text: string, enter = false) => {
      const bytesB64 = encodeTerminalInput(text, enter)
      if (!sessionID || !bytesB64) return
      await routeTerminalInput({
        mode: cloudConnectionMode(),
        sessionID,
        bytesB64,
        sendDaemon: () => {
          let lane = lanesRef.current.get(sessionID)
          if (!lane) {
            lane = createTerminalInputLane(sessionID)
            lanesRef.current.set(sessionID, lane)
          }
          const frame = enqueueTerminalInput(lane, bytesB64)
          if (frame) sendFrame(frame)
        },
        sendEdge: sendActiveCloudSessionInput,
      })
    },
    [sendFrame],
  )

  // Input for a surface that is NOT holding a terminal socket. The lane above
  // rides the WS terminal stream, and on the owning machine a federated
  // term.input is dropped unless that same client already sent term.attach
  // (serve.rs handle_fed_term_ctl creates its FedTermClient only for
  // Attach/Viewport), so a chat surface with no terminal open would lose the
  // keystroke silently, with no ack to fail on. POST /api/sessions/{id}/input has
  // no such requirement: locally it goes straight to the control socket, and for
  // a peer-owned session it rides FedCommand::TermInput, neither of which
  // registers a viewport or resizes the PTY.
  const sendDetachedTerminalInput = useCallback(
    async (sessionID: string, text: string, enter = false) => {
      const bytesB64 = encodeTerminalInput(text, enter)
      if (!sessionID || !bytesB64) return
      await routeTerminalInput({
        mode: cloudConnectionMode(),
        sessionID,
        bytesB64,
        sendDaemon: () => postInput(sessionID, bytesB64),
        sendEdge: sendActiveCloudSessionInput,
      })
    },
    [postInput],
  )

  const flushTerminalInputs = useCallback(() => {
    for (const lane of lanesRef.current.values()) {
      for (const frame of pendingTerminalInputFrames(lane)) {
        if (!sendFrame(frame)) return
      }
    }
  }, [sendFrame])

  const dropTerminalInputLane = useCallback((sessionID: string) => {
    lanesRef.current.delete(sessionID)
  }, [])

  const handleTerminalInputControl = useCallback(
    (message: Record<string, unknown>) => {
      if (typeof message.type !== 'string' || !message.type.startsWith('term.input.')) {
        return false
      }
      if (typeof message.session_id !== 'string') {
        return true
      }
      const lane = lanesRef.current.get(message.session_id)
      if (!lane) return true
      const result = applyTerminalInputControl(lane, message)
      if (result.invalid) {
        lanesRef.current.delete(message.session_id)
        return true
      }
      for (const frame of result.replay) {
        if (!sendFrame(frame)) break
      }
      return result.handled
    },
    [sendFrame],
  )

  return {
    dropTerminalInputLane,
    flushTerminalInputs,
    handleTerminalInputControl,
    sendTerminalInput,
    sendDetachedTerminalInput,
  }
}
