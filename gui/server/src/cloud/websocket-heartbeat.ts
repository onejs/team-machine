import type { ServerWebSocket } from 'bun'

const WEBSOCKET_OPEN = 1

/** Keep a quiet live socket from being mistaken for an abandoned one. */
export function startWebSocketHeartbeat<T>(
  socket: ServerWebSocket<T>,
  idleTimeoutMs: number,
) {
  const interval = Math.max(50, Math.floor(idleTimeoutMs / 3))
  return setInterval(() => {
    if (socket.readyState !== WEBSOCKET_OPEN) return
    try {
      socket.ping()
    } catch {
      // the idle timer owns closure when the peer no longer answers.
    }
  }, interval)
}
