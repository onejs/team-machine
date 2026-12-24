import { isSessionSocketFrame } from '../../../features/tm/cloud/sessionSocketProtocol'
import type { ServerWebSocket } from 'bun'

import { CAPABILITY_WS_PROTOCOL } from '../../../features/tm/cloud/capabilityCarrier'
import {
  CapabilityStreamGuards,
  SOCKET_FIRST_RECORD_DEADLINE_MS,
  createCapabilityDataPlane,
} from '../../../features/tm/cloud/capabilityDataPlane'
import { CAPABILITY_STREAM_MAX_CHUNK_BYTES } from '../../../features/tm/cloud/streamFraming'
import { parseStrictJSON } from '../../../features/tm/cloud/strictJSON'
import type { MachineCapabilityAuthority } from './capability-authority'
import { startWebSocketHeartbeat } from './websocket-heartbeat'

const DEFAULT_CAPABILITY_PORT = 5_853
const WEBSOCKET_OPEN = 1
const MAX_PENDING_UPSTREAM_RECORDS = 16
const MAX_PENDING_UPSTREAM_BYTES = CAPABILITY_STREAM_MAX_CHUNK_BYTES
const MAX_SESSION_MESSAGE_BYTES = 64 * 1024
// Ceiling for a `term.history` page. The daemon answers with raw bytes in a
// base64 JSON frame, so the reply is about 4/3 of this plus an envelope and
// still has to clear MAX_SESSION_MESSAGE_BYTES on the way back.
const MAX_TERMINAL_HISTORY_BYTES = 40 * 1024

type LoopbackWebSocketConstructor = new (
  url: string,
  options: { headers: Readonly<Record<string, string>> },
) => WebSocket

const memberPath = '/api/access/member'
type MemberSocket = {
  member: true
  upstream?: WebSocket
  waiting?: string[]
  deadline?: ReturnType<typeof setTimeout>
  heartbeat?: ReturnType<typeof setInterval>
}

type SocketData = {
  authorized: ReturnType<ReturnType<typeof createCapabilityDataPlane>['authorizeSocket']>
  upstream?: WebSocket
  inbound?: ReturnType<SocketData['authorized']['acceptInbound']>
  pendingInbound?: Array<{ readonly plaintext: Uint8Array; readonly final: boolean }>
  pendingInboundBytes?: number
  inboundFinished?: boolean
  outboundFinished?: boolean
  peerTimer?: ReturnType<typeof setTimeout>
  firstRecordTimer?: ReturnType<typeof setTimeout>
  recordTimer?: ReturnType<typeof setTimeout>
  expiryTimer?: ReturnType<typeof setTimeout>
  idleTimer?: ReturnType<typeof setTimeout>
  heartbeatTimer?: ReturnType<typeof setInterval>
}

export function startCapabilitySidecar(options: {
  readonly authority: Pick<MachineCapabilityAuthority, 'authorize' | 'sharedSecret'>
  readonly daemonOrigin: string
  readonly daemonHeaders: Readonly<Record<string, string>>
  readonly port?: number
  readonly fetch?: typeof fetch
  readonly randomBytes?: (length: number) => Uint8Array
  readonly now?: () => number
  readonly onRefused?: (error: unknown, request?: Request) => void
  readonly webSocket?: LoopbackWebSocketConstructor
  /** Test seam only — see `CapabilityDataPlaneConfig.idleTimeoutMs`. */
  readonly idleTimeoutMs?: number
}) {
  const port = options.port ?? DEFAULT_CAPABILITY_PORT
  const now = options.now ?? Date.now
  const daemonHeaders = Object.freeze({ ...options.daemonHeaders })
  const randomBytes =
    options.randomBytes ?? ((length: number) => crypto.getRandomValues(new Uint8Array(length)))
  const UpstreamWebSocket =
    options.webSocket ?? (WebSocket as unknown as LoopbackWebSocketConstructor)
  const streamGuards = new CapabilityStreamGuards()
  const dataPlane = createCapabilityDataPlane({
    authority: options.authority,
    daemonOrigin: options.daemonOrigin,
    daemonHeaders,
    sharedSecret: (fingerprint) => options.authority.sharedSecret(fingerprint),
    randomBytes,
    now,
    streamGuards,
    fetch: options.fetch,
    onRefused: options.onRefused,
    idleTimeoutMs: options.idleTimeoutMs,
  })

  // member packets are authenticated end to end. neither direction gets daemon credentials.
  const memberURL = new URL(memberPath, options.daemonOrigin)
  const streamURL = new URL(memberURL)
  streamURL.protocol = memberURL.protocol === 'https:' ? 'wss:' : 'ws:'
  const server = Bun.serve<SocketData | MemberSocket>({
    hostname: '127.0.0.1',
    port,
    fetch(request, bunServer) {
      const url = new URL(request.url)
      const upgrade = request.headers.get('upgrade')?.toLowerCase() === 'websocket'
      if (url.pathname === memberPath && !url.search) {
        if (upgrade && request.method === 'GET' && bunServer.upgrade(request, { data: { member: true } })) return
        if (upgrade || request.method !== 'POST') return new Response(null, { status: 405 })
        return forwardMember(request, memberURL)
      }
      if (!upgrade) {
        return dataPlane.handle(request)
      }
      try {
        const authorized = dataPlane.authorizeSocket(request)
        const upgraded = bunServer.upgrade(request, {
          headers: { 'sec-websocket-protocol': CAPABILITY_WS_PROTOCOL },
          data: { authorized },
        })
        if (upgraded) return undefined
        authorized.close()
        return refusal(new Error('websocket upgrade was refused'), options.onRefused, request)
      } catch (error) {
        return refusal(error, options.onRefused, request)
      }
    },
    websocket: {
      backpressureLimit: CAPABILITY_STREAM_MAX_CHUNK_BYTES,
      closeOnBackpressureLimit: true,
      open(socket) {
        const data = socket.data
        if ('member' in data) {
          data.deadline = setTimeout(() => socket.close(1008), SOCKET_FIRST_RECORD_DEADLINE_MS)
          return
        }
        try {
          data.peerTimer = setTimeout(
            () => socket.close(1008, 'descriptor deadline expired'),
            Math.max(0, data.authorized.peerDescriptorDeadlineMs - now()),
          )
          data.expiryTimer = setTimeout(
            () => socket.close(1008, 'capability stream expired'),
            Math.max(0, data.authorized.expiresAtMs - now()),
          )
          data.idleTimer = idleTimer(socket, data.authorized.idleTimeoutMs)
          data.heartbeatTimer = startWebSocketHeartbeat(
            socket,
            data.authorized.idleTimeoutMs,
          )
          if (socket.send(JSON.stringify(data.authorized.descriptor)) <= 0) {
            throw new Error('capability descriptor backpressure limit reached')
          }
          const requestPath = data.authorized.authorization.proof.path
          const requestQuery = data.authorized.authorization.proof.query
          const sessionID = data.authorized.authorization.sessionID
          if (
            !sessionID ||
            (requestPath !== `/api/sessions/${sessionID}/terminal` &&
              requestPath !== `/api/sessions/${sessionID}/timeline`) ||
            requestQuery !== ''
          ) {
            throw new Error('capability websocket target is invalid')
          }
          const conversation = data.authorized.authorization.grant.scope.path_prefix ===
            `/api/sessions/${sessionID}/timeline`
          const upstreamURL = new URL(`${options.daemonOrigin}/ws`)
          upstreamURL.protocol = upstreamURL.protocol === 'https:' ? 'wss:' : 'ws:'
          const upstream = new UpstreamWebSocket(upstreamURL.toString(), {
            headers: daemonHeaders,
          })
          upstream.binaryType = 'arraybuffer'
          upstream.onopen = () => {
            try {
              if (socket.readyState !== WEBSOCKET_OPEN) {
                upstream.close()
                return
              }
              const pending = data.pendingInbound ?? []
              data.pendingInbound = undefined
              data.pendingInboundBytes = undefined
              for (const decoded of pending) {
                if (decoded.plaintext.byteLength > 0) {
                  if (upstream.bufferedAmount > MAX_PENDING_UPSTREAM_BYTES) {
                    throw new Error('daemon websocket send queue is full')
                  }
                  const forward = sessionClientMessage(decoded.plaintext, sessionID, conversation)
                  if (forward !== undefined) upstream.send(forward)
                }
                if (decoded.final) upstream.close(1000)
              }
            } catch {
              socket.close(1008, 'invalid capability stream')
            }
          }
          upstream.onmessage = (event) => {
            try {
              if (typeof event.data !== 'string') {
                throw new Error('daemon session websocket message must be text')
              }
              const plaintext = sessionServerMessage(event.data, sessionID, conversation)
              if (!plaintext) return
              if (socket.send(data.authorized.encode(plaintext, { final: false })) <= 0) {
                throw new Error('capability websocket backpressure limit reached')
              }
              resetIdle(socket)
            } catch {
              socket.close(1011, 'daemon websocket stream failed')
            }
          }
          upstream.onclose = () => {
            if (socket.readyState === WEBSOCKET_OPEN) {
              try {
                if (socket.send(data.authorized.finishOutbound()) <= 0) {
                  throw new Error('capability websocket backpressure limit reached')
                }
                data.outboundFinished = true
                if (data.inboundFinished) socket.close(1000)
              } catch {
                socket.close(1008, 'capability stream failed')
              }
            }
          }
          upstream.onerror = () => socket.close(1011, 'daemon websocket failed')
          data.upstream = upstream
        } catch {
          clearSocketTimers(data)
          data.upstream?.close()
          socket.close(1011, 'capability stream setup failed')
        }
      },
      message(socket, message) {
        const data = socket.data
        if ('member' in data) {
          if (typeof message !== 'string' || message.length > CAPABILITY_STREAM_MAX_CHUNK_BYTES) return socket.close(1008)
          // only a machine sharing through this relay sends more than its first packet. the daemon ends the rest.
          if (data.upstream) {
            if (data.upstream.readyState === WEBSOCKET_OPEN) return void data.upstream.send(message)
            data.waiting ??= []
            if (data.waiting.push(message) > 8) socket.close(1008)
            return
          }
          if (message.length > 8192) return socket.close(1008)
          const upstream = data.upstream = new WebSocket(streamURL.href)
          upstream.onopen = () => {
            clearTimeout(data.deadline)
            data.heartbeat = startWebSocketHeartbeat(socket, 60_000)
            for (const text of [message, ...(data.waiting ?? [])]) upstream.send(text)
            data.waiting = undefined
          }
          upstream.onmessage = event => {
            if (typeof event.data !== 'string' || socket.send(event.data) <= 0) socket.close(1011)
          }
          upstream.onerror = () => socket.close(1011)
          upstream.onclose = () => socket.close(1000)
          return
        }
        try {
          if (!data.inbound) {
            if (typeof message !== 'string') throw new Error('stream descriptor must be text')
            data.inbound = data.authorized.acceptInbound(message)
            if (data.peerTimer) clearTimeout(data.peerTimer)
            data.firstRecordTimer = setTimeout(
              () => socket.close(1008, 'first record deadline expired'),
              SOCKET_FIRST_RECORD_DEADLINE_MS,
            )
            return
          }
          if (typeof message === 'string') throw new Error('capability record must be binary')
          const decodedRecords = data.inbound.push(new Uint8Array(message))
          if (decodedRecords.length > 0 && data.firstRecordTimer) {
            clearTimeout(data.firstRecordTimer)
            data.firstRecordTimer = undefined
          }
          scheduleRecordDeadline(socket, now)
          if (decodedRecords.length > 0) resetIdle(socket)
          for (const decoded of decodedRecords) {
            if (data.upstream?.readyState === WEBSOCKET_OPEN) {
              if (decoded.plaintext.byteLength > 0) {
                if (data.upstream.bufferedAmount > MAX_PENDING_UPSTREAM_BYTES) {
                  throw new Error('daemon websocket send queue is full')
                }
                const forward = sessionClientMessage(
                  decoded.plaintext,
                  data.authorized.authorization.sessionID!,
                  data.authorized.authorization.grant.scope.path_prefix ===
                    `/api/sessions/${data.authorized.authorization.sessionID}/timeline`,
                )
                if (forward !== undefined) data.upstream.send(forward)
              }
            } else {
              const pending = data.pendingInbound ?? []
              const pendingBytes = data.pendingInboundBytes ?? 0
              if (
                pending.length >= MAX_PENDING_UPSTREAM_RECORDS ||
                pendingBytes + decoded.plaintext.byteLength > MAX_PENDING_UPSTREAM_BYTES
              ) {
                throw new Error('daemon websocket send queue is full')
              }
              pending.push(decoded)
              data.pendingInbound = pending
              data.pendingInboundBytes = pendingBytes + decoded.plaintext.byteLength
            }
            if (decoded.final) {
              data.inbound.finish()
              data.inboundFinished = true
              if (data.upstream?.readyState === WEBSOCKET_OPEN) data.upstream.close(1000)
              if (data.outboundFinished) socket.close(1000)
            }
          }
        } catch {
          socket.close(1008, 'invalid capability stream')
        }
      },
      // a pong is proof the peer is still on the other end, which is exactly what
      // the idle timeout is there to detect. it carries no capability payload and
      // is never decoded, so it cannot extend a stream's authorized lifetime —
      // the grant's own expiry timer is untouched by it.
      pong(socket) {
        if (!('member' in socket.data) && socket.readyState === WEBSOCKET_OPEN) resetIdle(socket)
      },
      close(socket) {
        if ('member' in socket.data) {
          clearTimeout(socket.data.deadline)
          clearInterval(socket.data.heartbeat)
          socket.data.upstream?.close()
          return
        }
        clearSocketTimers(socket.data)
        socket.data.upstream?.close()
        socket.data.authorized.close()
      },
    },
  })

  return {
    port: server.port,
    stop() {
      server.stop(true)
      streamGuards.clear()
    },
  }
}

async function forwardMember(request: Request, url: URL) {
  const length = Number(request.headers.get('content-length'))
  if (!Number.isSafeInteger(length) || length < 1 || length > MAX_SESSION_MESSAGE_BYTES) {
    return new Response(null, { status: 413 })
  }
  const result = await fetch(url, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: await request.arrayBuffer(),
    redirect: 'error', signal: AbortSignal.timeout(10_000),
  })
  return new Response(result.ok ? result.body : null, {
    status: result.ok ? 200 : result.status === 504 ? 504 : 404, headers: { 'content-type': 'application/json', 'cache-control': 'no-store' },
  })
}

function idleTimer(socket: ServerWebSocket<SocketData | MemberSocket>, delay: number) {
  return setTimeout(() => socket.close(1008, 'idle timeout expired'), delay)
}

function resetIdle(socket: ServerWebSocket<SocketData | MemberSocket>) {
  if ('member' in socket.data) return
  if (socket.data.idleTimer) clearTimeout(socket.data.idleTimer)
  socket.data.idleTimer = idleTimer(socket, socket.data.authorized.idleTimeoutMs)
}

function scheduleRecordDeadline(socket: ServerWebSocket<SocketData | MemberSocket>, now: () => number) {
  if ('member' in socket.data) return
  if (socket.data.recordTimer) clearTimeout(socket.data.recordTimer)
  socket.data.recordTimer = undefined
  const deadline = socket.data.inbound?.recordDeadlineAtMs()
  if (deadline === undefined) return
  socket.data.recordTimer = setTimeout(
    () => socket.close(1008, 'record deadline expired'),
    Math.max(0, deadline - now()),
  )
}

function clearSocketTimers(data: SocketData) {
  if (data.peerTimer) clearTimeout(data.peerTimer)
  if (data.firstRecordTimer) clearTimeout(data.firstRecordTimer)
  if (data.recordTimer) clearTimeout(data.recordTimer)
  if (data.expiryTimer) clearTimeout(data.expiryTimer)
  if (data.idleTimer) clearTimeout(data.idleTimer)
  if (data.heartbeatTimer) clearInterval(data.heartbeatTimer)
}

function refusal(
  error: unknown,
  onRefused?: (error: unknown, request?: Request) => void,
  request?: Request,
) {
  try {
    onRefused?.(error, request)
  } catch {}
  return new Response('forbidden', {
    status: 403,
    headers: {
      'content-type': 'text/plain; charset=utf-8',
      'content-length': '9',
      'cache-control': 'no-store',
      connection: 'close',
    },
  })
}

// Returns the text to forward upstream, or `undefined` to REFUSE this one frame
// and keep the socket. It never throws: a frame this proxy will not forward is
// an application-layer problem with that frame, not a corrupt capability
// stream, and killing the terminal over it takes the whole session down with
// it. A client that sent an op this proxy did not know (`term.history` did
// exactly this) got `socket.close(1008)`, and since the client clears its
// pending state on close and reconnects, the terminal went permanently blank in
// a reconnect loop. Refusing the frame degrades that to "this one op does
// nothing", which is what the next unknown op should cost too.
function sessionClientMessage(
  bytes: Uint8Array, sessionID: string, conversation: boolean,
): string | undefined {
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_SESSION_MESSAGE_BYTES) return undefined
  let text: string
  let value: unknown
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(bytes)
    value = parseStrictJSON(text)
  } catch {
    return undefined
  }
  if (!isRecord(value) || value.session !== sessionID || typeof value.op !== 'string') {
    return undefined
  }
  const keys = Object.keys(value).sort()
  if (conversation) {
    if (
      value.op !== 'subscribe' ||
      !allowed(keys, ['op', 'session', 'since_seq', 'summary_only']) ||
      !nonNegativeInteger(value.since_seq) ||
      typeof value.summary_only !== 'boolean'
    ) return undefined
    return JSON.stringify({ ...value, skip_summary_replay: true })
  }
  switch (value.op) {
    case 'term.attach':
      // history and focus are optional: older clients omit them.
      if (
        !allowed(keys, ['authoritative', 'op', 'session', 'viewport']) &&
        !allowed(keys, ['authoritative', 'history', 'op', 'session', 'viewport']) &&
        !allowed(keys, ['authoritative', 'focus', 'op', 'session', 'viewport']) &&
        !allowed(keys, ['authoritative', 'focus', 'history', 'op', 'session', 'viewport'])
      )
        return undefined
      if (value.authoritative !== true) return undefined
      if ('history' in value && typeof value.history !== 'boolean') return undefined
      if ('focus' in value && typeof value.focus !== 'boolean') return undefined
      if (!validViewport(value.viewport)) return undefined
      break
    case 'term.viewport':
      if (!allowed(keys, ['focus', 'op', 'session', 'viewport'])) return undefined
      if (typeof value.focus !== 'boolean') return undefined
      if (!validViewport(value.viewport)) return undefined
      break
    case 'term.resize':
      if (!allowed(keys, ['op', 'session', 'viewport'])) return undefined
      if (!validViewport(value.viewport)) return undefined
      break
    case 'term.focus':
    case 'term.detach':
      if (!allowed(keys, ['op', 'session'])) return undefined
      break
    // scrollback paging. The reply rides the same 64 KiB frame ceiling as every
    // other server message, so the requested page must fit once base64 and the
    // JSON envelope are added; a page that does not fit would be dropped on the
    // way back and the client would wait out its timer for nothing.
    case 'term.history':
      if (!allowed(keys, ['max_bytes', 'op', 'session', 'until_offset'])) return undefined
      if (!nonNegativeInteger(value.until_offset)) return undefined
      if (!positiveInteger(value.max_bytes) || value.max_bytes > MAX_TERMINAL_HISTORY_BYTES) {
        return undefined
      }
      break
    case 'term.input':
      if (!allowed(keys, ['bytes_b64', 'input_seq', 'op', 'session', 'stream_id'])) return undefined
      if (
        typeof value.stream_id !== 'string' ||
        !/^[A-Za-z0-9._:-]{1,128}$/.test(value.stream_id) ||
        !positiveInteger(value.input_seq) ||
        typeof value.bytes_b64 !== 'string' ||
        value.bytes_b64.length === 0 ||
        value.bytes_b64.length > MAX_SESSION_MESSAGE_BYTES ||
        !/^[A-Za-z0-9+/]+={0,2}$/.test(value.bytes_b64)
      ) {
        return undefined
      }
      break
    default:
      return undefined
  }
  return text
}

function sessionServerMessage(
  text: string, sessionID: string, conversation: boolean,
): Uint8Array | undefined {
  const bytes = new TextEncoder().encode(text)
  // drop, do not close: an oversized server frame is one unusable frame, and
  // tearing the socket down over it loses the whole live session.
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_SESSION_MESSAGE_BYTES) return undefined
  const value = parseStrictJSON(text)
  if (
    !isRecord(value) ||
    typeof value.type !== 'string' ||
    !isSessionSocketFrame(value.type, conversation) ||
    value.session_id !== sessionID
  ) {
    return undefined
  }
  return bytes
}

function validViewport(value: unknown) {
  return (
    isRecord(value) &&
    allowed(Object.keys(value).sort(), ['cols', 'rows']) &&
    positiveInteger(value.cols) &&
    positiveInteger(value.rows)
  )
}

// non-throwing exactKeys: the terminal frame validator refuses a frame by
// returning, so every check it makes has to answer rather than throw.
function allowed(actual: string[], required: string[]) {
  return (
    required.every((key) => actual.includes(key)) && actual.every((key) => required.includes(key))
  )
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function positiveInteger(value: unknown): value is number {
  return Number.isSafeInteger(value) && Number(value) > 0
}

function nonNegativeInteger(value: unknown): value is number {
  return Number.isSafeInteger(value) && Number(value) >= 0
}
