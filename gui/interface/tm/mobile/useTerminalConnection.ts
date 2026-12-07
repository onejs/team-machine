import { useCallback, useEffect, useInsertionEffect, useRef, useState, useSyncExternalStore } from 'react'
import { TeamMachineClient, base64ToBytes, bytesToBase64, terminalInputBase64 } from '~/features/tm/api'
import { loadConnectionProfile, resolveConnectionEndpoint, type ConnectionProfile } from '~/features/tm/connectionProfile'
import {
  fleetMachineForUrl,
  normalizeEndpointUrl,
  type ApiFleetEndpointMachine,
} from '~/features/tm/fleetEndpoints'
import { recordDiagnosticEvent, redactUrl } from '~/features/tm/diagnostics'
import { recordTerminalConnect } from '~/features/tm/perfProbe'
import { IS_MACOS } from '~/features/tm/platform'
import { DEMO_FIXTURE } from '~/features/tm/storeConfig'
import {
  cloudConnectionMode,
  openActiveCloudTerminalSocket,
  subscribeCloudConnectionMode,
  type CloudConnectionMode,
} from '~/features/tm/cloud/cloudConnectionRuntime'
import {
  applyTerminalInputControl,
  createTerminalInputLane,
  enqueueTerminalInput,
  pendingTerminalInputFrames,
  type TerminalInputLane,
} from '~/features/tm/terminalInputProtocol'

export type TerminalConnStatus = 'connecting' | 'live' | 'error'
type TerminalSocket = WebSocket | Awaited<ReturnType<typeof openActiveCloudTerminalSocket>>
// `open` resolves null to skip a path that would repeat one already tried.
type TerminalPath = { label: string; open: () => Promise<TerminalSocket | null> }

export function isFatalTerminalError(reason: string): boolean {
  const lower = reason.toLowerCase()
  // only a session that is gone stops reconnecting. an owner that is offline or
  // restarting ("no connected peer owns session", "connection refused") comes
  // back, and reconnect already backs off to 30s.
  return (
    lower.includes('failed to attach to wrapper terminal') ||
    lower.includes('session not found') ||
    lower.includes('could not resolve session ref') ||
    lower.includes('unknown_target')
  )
}

function isPairedOwner(
  owner: ApiFleetEndpointMachine | undefined,
  profile: ConnectionProfile | null | undefined,
): boolean {
  if (!owner || !profile) return false
  if (
    profile.machineEncryptionKey?.machine_id &&
    owner.machine_id === profile.machineEncryptionKey.machine_id
  ) {
    return true
  }
  if (
    profile.tunnelUrl &&
    owner.tunnel_url &&
    normalizeEndpointUrl(profile.tunnelUrl) === normalizeEndpointUrl(owner.tunnel_url)
  ) {
    return true
  }
  if (profile.urls?.length && owner.urls?.length) {
    const profileUrls = new Set(profile.urls.map(normalizeEndpointUrl))
    return owner.urls.some((url) => profileUrls.has(normalizeEndpointUrl(url)))
  }
  return false
}

type TerminalRouting = {
  profile: ConnectionProfile | null
  baseUrl: string
  machineId?: string | null
  connectionMode: CloudConnectionMode
}

function terminalPaths({
  profile,
  baseUrl,
  machineId,
  connectionMode,
  sessionId,
  token,
}: TerminalRouting & { sessionId: string; token?: string }): TerminalPath[] {
  if (connectionMode === 'blocked' || connectionMode === 'browser') return []
  const preference = profile?.transport ?? 'auto'
  const catalog = profile?.fleetEndpoints
  const connected = fleetMachineForUrl(catalog, baseUrl)
  const connectedLabel = connected?.label || hostOf(baseUrl)
  const owner = machineId
    ? catalog?.machines.find((machine) => machine.machine_id === machineId)
    : undefined
  const pin = profile?.pin
  const allowsTunnel = !!pin && (preference === 'auto' || preference === 'tunnel')
  const paths: TerminalPath[] = []

  function tunnel(label: string, url: string): TerminalPath {
    return {
      label,
      open: async () =>
        new WebSocket(new TeamMachineClient({ baseUrl: url, token: '', pin }, 'daemon').wsUrl()),
    }
  }

  function connectedDaemon(label: string): TerminalPath {
    return {
      label,
      open: async () =>
        new WebSocket(new TeamMachineClient({ baseUrl, token }, 'daemon').wsUrl()),
    }
  }

  if (owner && connected && owner.machine_id !== connected.machine_id) {
    // reuse the coordinator that answered the app's reachability check. its
    // federation connection to the owner is already open.
    if (connected.role === 'coordinator' && preference !== 'cloud') {
      paths.push(connectedDaemon(`${connectedLabel} relay`))
    }
    if (owner.tunnel_url && allowsTunnel) {
      paths.push(tunnel(`${owner.label || owner.machine_id} tunnel`, owner.tunnel_url))
    }
    if (
      profile && profile.urls.length > 0 && isPairedOwner(owner, profile)
      && (preference === 'auto' || preference === 'direct')
    ) {
      paths.push({
        label: `${owner.label || owner.machine_id} direct`,
        open: async () => {
          const endpoint = await resolveConnectionEndpoint({ ...profile, transport: 'direct' }, undefined, 1)
          if (!endpoint) throw new Error('owner direct candidate did not answer')
          return new WebSocket(
            new TeamMachineClient({ baseUrl: endpoint.baseUrl, token: endpoint.token ?? '', pin: '' }, 'daemon').wsUrl(),
          )
        },
      })
    }
    const coordinator = catalog?.machines.find((machine) => machine.role === 'coordinator')
    if (
      connected.role !== 'coordinator' && coordinator?.tunnel_url && allowsTunnel
      && coordinator.machine_id !== owner.machine_id
    ) {
      paths.push(tunnel(`${coordinator.label || 'coordinator'} tunnel relay`, coordinator.tunnel_url))
    }
  } else if (connectionMode === 'daemon') {
    paths.push(connectedDaemon(connectedLabel))
  } else if (profile && preference !== 'cloud') {
    let resolvedTransport: string | null = null
    paths.push({
      label: connectedLabel,
      open: async () => {
        const endpoint = await resolveConnectionEndpoint(profile)
        if (!endpoint) throw new Error('no direct or tunnel route answered')
        resolvedTransport = endpoint.transport
        return new WebSocket(
          new TeamMachineClient(
            { baseUrl: endpoint.baseUrl, token: endpoint.token ?? '', pin: endpoint.pin ?? '' },
            'daemon',
          ).wsUrl(),
        )
      },
    })
    if (profile.tunnelUrl && pin && preference === 'auto') {
      const pairedTunnel = tunnel(`${connectedLabel} tunnel`, profile.tunnelUrl)
      paths.push({
        ...pairedTunnel,
        open: async () => resolvedTransport === 'tunnel' ? null : pairedTunnel.open(),
      })
    }
  }
  if (connectionMode === 'edge') {
    paths.push({
      label: CLOUD_RELAY_LABEL,
      open: () =>
        openActiveCloudTerminalSocket({
          sessionID: sessionId,
          path: `/api/sessions/${encodeURIComponent(sessionId)}/terminal`,
        }),
    })
  }
  return paths
}

export function computeTerminalRouteLabels(routing: TerminalRouting): string[] {
  return terminalPaths({ ...routing, sessionId: '' }).map(({ label }) => label)
}

const RECONNECT_DELAY_MS = 1000
const ATTACH_TIMEOUT_MS = 10_000
const ALTERNATE_ROUTE_TIMEOUT_MS = 1500
// the cloud capability proxy caps terminal frames at 64 KiB. 32 KiB of raw
// history remains below that ceiling after base64 and JSON framing. other
// paths take the daemon's own page ceiling.
const CLOUD_HISTORY_PAGE_BYTES = 32 * 1024
const HISTORY_PAGE_BYTES = 128 * 1024
const CLOUD_RELAY_LABEL = 'cloud relay'
const PATH_FAILURE_SKIP_MS = 5 * 60_000
const recentPathFailures = new Map<string, number>()
const TERMINAL_REPLAY_LIMIT_BYTES = 4 * 1024 * 1024
const TERM_RESET_BYTES = base64ToBytes('G2M=')
const TERM_ALT_SCREEN_BYTES = base64ToBytes('G1s/MTA0OWg=')
const TERM_SGR_RESET_BYTES = base64ToBytes('G1tt')
const TERM_CLEAR_SCREEN_BYTES = base64ToBytes('G1sySg==')
const TERM_HOME_BYTES = base64ToBytes('G1tI')
const TERM_FRAME_RE = /"type"\s*:\s*"(term\.|notice")/
const WS_OPEN = 1

function textBytes(value: string): Uint8Array {
  const bytes = new Uint8Array(value.length)
  for (let i = 0; i < value.length; i += 1) {
    bytes[i] = value.charCodeAt(i) & 0x7f
  }
  return bytes
}

export type TerminalScreenModes = {
  alternateScreen: boolean
  mouseReporting: boolean
}

// inspect a self-contained rehydrate screen blob to determine whether the
// terminal ends on its alternate screen buffer and whether the child program
// left wheel-capable mouse tracking active, matching Ghostty stream_terminal.zig
// scalar transitions (9/1000/1002/1003).
export function inspectScreenModes(screenBytes: Uint8Array): TerminalScreenModes {
  let alternateScreen = false
  let mouseEvent: 'none' | 'x10' | 'normal' | 'button' | 'any' = 'none'
  let i = 0
  while (i < screenBytes.length) {
    if (screenBytes[i] !== 0x1b) {
      i += 1
      continue
    }
    if (i + 1 >= screenBytes.length) break
    if (screenBytes[i + 1] === 0x63) {
      alternateScreen = false
      mouseEvent = 'none'
      i += 2
      continue
    }
    if (screenBytes[i + 1] === 0x5b && i + 2 < screenBytes.length && screenBytes[i + 2] === 0x3f) {
      let j = i + 3
      while (j < screenBytes.length) {
        const b = screenBytes[j]
        if ((b >= 0x30 && b <= 0x39) || b === 0x3b) {
          j += 1
          continue
        }
        break
      }
      if (j < screenBytes.length && (screenBytes[j] === 0x68 || screenBytes[j] === 0x6c)) {
        const enable = screenBytes[j] === 0x68
        let num = 0
        let hasDigits = false
        for (let k = i + 3; k <= j; k += 1) {
          const b = k < j ? screenBytes[k] : 0x3b
          if (b >= 0x30 && b <= 0x39) {
            num = num * 10 + (b - 0x30)
            hasDigits = true
          } else {
            if (hasDigits) {
              if (num === 1049 || num === 1047 || num === 47) alternateScreen = enable
              else if (num === 9) mouseEvent = enable ? 'x10' : 'none'
              else if (num === 1000) mouseEvent = enable ? 'normal' : 'none'
              else if (num === 1002) mouseEvent = enable ? 'button' : 'none'
              else if (num === 1003) mouseEvent = enable ? 'any' : 'none'
            }
            num = 0
            hasDigits = false
          }
        }
        i = j + 1
        continue
      }
    }
    i += 1
  }
  return {
    alternateScreen,
    mouseReporting: mouseEvent === 'normal' || mouseEvent === 'button' || mouseEvent === 'any',
  }
}

const ANSI_ESCAPE_RE = /\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])/g
const ZERO_WIDTH_CLUSTER_RE = /^[\p{Mn}\p{Me}\p{Cf}\x00-\x1f\x7f]+$/u
const EMOJI_PRESENTATION_RE = /\p{Emoji_Presentation}/u
const GRAPHEME_SEGMENTER = typeof Intl !== 'undefined' && 'Segmenter' in Intl
  ? new Intl.Segmenter(undefined, { granularity: 'grapheme' })
  : null

function isWideCodePoint(cp: number): boolean {
  return (
    (cp >= 0x1100 && cp <= 0x115f)
    || cp === 0x2329
    || cp === 0x232a
    || (cp >= 0x2e80 && cp <= 0x303e)
    || (cp >= 0x3040 && cp <= 0xa4cf)
    || (cp >= 0xac00 && cp <= 0xd7a3)
    || (cp >= 0xf900 && cp <= 0xfaff)
    || (cp >= 0xfe10 && cp <= 0xfe19)
    || (cp >= 0xfe30 && cp <= 0xfe6f)
    || (cp >= 0xff00 && cp <= 0xff60)
    || (cp >= 0xffe0 && cp <= 0xffe6)
    || (cp >= 0x1f1e6 && cp <= 0x1f1ff)
    || (cp >= 0x20000 && cp <= 0x3fffd)
  )
}

function graphemeCellWidth(cluster: string): number {
  if (!cluster || ZERO_WIDTH_CLUSTER_RE.test(cluster)) return 0
  if (cluster.includes('\ufe0e')) return 1
  if (cluster.includes('\ufe0f') || EMOJI_PRESENTATION_RE.test(cluster)) return 2
  const first = cluster.codePointAt(0)
  if (first === undefined) return 0
  return isWideCodePoint(first) ? 2 : 1
}

// simulate terminal cell placement per grapheme so wide glyphs hitting the
// final column insert Ghostty's padding cell and wrap to the next row.
function terminalWrappedLineRows(line: string, cols: number): number {
  const plain = line.replace(ANSI_ESCAPE_RE, '').replace(/\r/g, '')
  if (!plain) return 1
  let rows = 1
  let col = 0
  if (GRAPHEME_SEGMENTER) {
    for (const { segment } of GRAPHEME_SEGMENTER.segment(plain)) {
      const w = graphemeCellWidth(segment)
      if (w === 0) continue
      const cellW = Math.min(w, cols)
      if (col > 0 && col + cellW > cols) {
        rows += 1
        col = cellW
      } else {
        col += cellW
      }
    }
    return rows
  }
  for (const ch of plain) {
    const w = graphemeCellWidth(ch)
    if (w === 0) continue
    const cellW = Math.min(w, cols)
    if (col > 0 && col + cellW > cols) {
      rows += 1
      col = cellW
    } else {
      col += cellW
    }
  }
  return rows
}

// count physical terminal rows occupied by ANSI-styled scrollback bytes when
// reflowed to viewportCols, placing each grapheme to account for wide-glyph padding.
function countWrappedRows(bytes: Uint8Array, viewportCols: number): number {
  const cols = Math.max(1, viewportCols)
  const text = new TextDecoder().decode(bytes)
  const lines = text.split('\n')
  let rows = 0
  for (const line of lines) {
    rows += terminalWrappedLineRows(line, cols)
  }
  return rows
}

function takeFirstRows(bytes: Uint8Array, keepRows: number): Uint8Array {
  if (keepRows <= 0) return new Uint8Array(0)
  let seen = 0
  for (let i = 0; i < bytes.length; i += 1) {
    if (bytes[i] === 0x0a) {
      seen += 1
      if (seen === keepRows) {
        return bytes.subarray(0, i + 1)
      }
    }
  }
  return bytes
}

function stripTrailingLineEnding(bytes: Uint8Array): Uint8Array {
  if (bytes.length >= 2 && bytes[bytes.length - 2] === 0x0d && bytes[bytes.length - 1] === 0x0a) {
    return bytes.subarray(0, bytes.length - 2)
  }
  if (bytes.length >= 1 && bytes[bytes.length - 1] === 0x0a) {
    return bytes.subarray(0, bytes.length - 1)
  }
  return bytes
}

export type ScrollbackChunkInput = {
  startRow: number
  endRow: number
  bytesB64: string
}

// install authoritative wrapper-rendered scrollback chunks ahead of the current
// screen with zero blank seam rows and full ANSI color fidelity.
export function resetThenScreenWithScrollback(
  screenB64: string,
  chunks: readonly ScrollbackChunkInput[],
  viewportRows: number,
  baselineCols = 0,
  viewportCols = 0,
  maxScrollbackRows?: number,
): string {
  const ordered = [...chunks].sort((a, b) => a.startRow - b.startRow)
  const decoded: Uint8Array[] = []
  let totalBytes = 0
  let totalRows = 0
  for (const chunk of ordered) {
    const rowLimit = maxScrollbackRows !== undefined ? maxScrollbackRows : chunk.endRow
    if (chunk.startRow >= rowLimit) continue
    let bytes = base64ToBytes(chunk.bytesB64)
    if (bytes.length === 0) continue
    let effectiveEndRow = chunk.endRow
    if (effectiveEndRow > rowLimit) {
      const keep = rowLimit - chunk.startRow
      bytes = takeFirstRows(bytes, keep)
      effectiveEndRow = rowLimit
      if (bytes.length === 0) continue
    }
    decoded.push(bytes)
    totalBytes += bytes.length
    totalRows += Math.max(0, effectiveEndRow - chunk.startRow)
  }
  if (decoded.length === 0 || totalRows === 0) {
    return resetThenScreen(screenB64)
  }
  const combined = new Uint8Array(totalBytes)
  let copyOffset = 0
  for (const bytes of decoded) {
    combined.set(bytes, copyOffset)
    copyOffset += bytes.length
  }
  // strip the single trailing CRLF on the final scrollback row so pushing it
  // into scrollback never inserts an empty separator row above the live screen.
  const scrollback = stripTrailingLineEnding(combined)
  const screen = stripLeadingReset(base64ToBytes(screenB64))
  const effectiveRows = Math.max(1, viewportRows)
  const needsReflowCount =
    totalRows < effectiveRows
    && viewportCols > 0
    && baselineCols > 0
    && baselineCols !== viewportCols
  const occupiedRows = needsReflowCount
    ? countWrappedRows(scrollback, viewportCols)
    : totalRows
  const linesToPush = Math.min(effectiveRows, Math.max(1, occupiedRows))
  const moveToBottom = textBytes(`\x1b[${effectiveRows};1H`)
  const push = new Uint8Array(linesToPush).fill(0x0a)
  const parts = [
    TERM_RESET_BYTES,
    scrollback,
    TERM_SGR_RESET_BYTES,
    moveToBottom,
    push,
    TERM_CLEAR_SCREEN_BYTES,
    TERM_HOME_BYTES,
    screen,
  ]
  const merged = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0))
  let offset = 0
  for (const part of parts) {
    merged.set(part, offset)
    offset += part.length
  }
  return bytesToBase64(merged)
}

function useCloudConnectionMode() {
  return useSyncExternalStore(
    subscribeCloudConnectionMode,
    cloudConnectionMode,
    cloudConnectionMode,
  )
}

function hostOf(url: string): string {
  try {
    return new URL(url).host
  } catch {
    return url
  }
}

function flushTerminalInputs(ws: TerminalSocket, lane: TerminalInputLane) {
  if (ws.readyState !== WS_OPEN) return
  for (const frame of pendingTerminalInputFrames(lane)) {
    ws.send(JSON.stringify(frame))
  }
}

function handleTerminalInputControl(
  ws: TerminalSocket,
  message: Record<string, unknown>,
  lane: TerminalInputLane,
) {
  const result = applyTerminalInputControl(lane, message)
  if (result.invalid) {
    ws.close()
    return true
  }
  for (const frame of result.replay) {
    try {
      ws.send(JSON.stringify(frame))
    } catch {
      ws.close()
      break
    }
  }
  return result.handled
}

function stripLeadingReset(bytes: Uint8Array): Uint8Array {
  const [esc, c] = TERM_RESET_BYTES
  return bytes.length >= 2 && bytes[0] === esc && bytes[1] === c ? bytes.subarray(2) : bytes
}

// a wrapper state replaces the whole emulator state. feed one RIS, retained
// history, and the self-contained screen in one native write so Ghostty cannot
// paint an empty reset or a screen with no scrollback.
export function resetThenScreen(screenB64: string, historyB64: readonly string[] = [], rows = 0): string {
  const pages = historyB64.map(base64ToBytes)
  const history = new Uint8Array(pages.reduce((length, page) => length + page.length, 0))
  let historyOffset = 0
  for (const page of pages) {
    history.set(page, historyOffset)
    historyOffset += page.length
  }
  // the wrapper's screen blob is self-contained and already starts with its own
  // ris. drop that duplicate because a second reset after history would erase
  // the scrollback we just installed.
  const screen = stripLeadingReset(base64ToBytes(screenB64))
  // a self-contained alternate-screen snapshot enters 1049 mode inside the
  // screen blob. retained bytes have to enter that same screen first, otherwise
  // they build primary-screen history that becomes inaccessible once the
  // snapshot activates Claude's alternate screen.
  let replayPreamble: Uint8Array = new Uint8Array(0)
  if (history.length > 0) {
    for (let offset = 0; offset <= screen.length - TERM_ALT_SCREEN_BYTES.length; offset += 1) {
      let matches = true
      for (let index = 0; index < TERM_ALT_SCREEN_BYTES.length; index += 1) {
        if (screen[offset + index] !== TERM_ALT_SCREEN_BYTES[index]) {
          matches = false
          break
        }
      }
      if (matches) {
        replayPreamble = TERM_ALT_SCREEN_BYTES
        break
      }
    }
  }
  // retained history is not the bytes that drew this screen, and the screen
  // blob paints rows without erasing them. one line feed per viewport row moves
  // the history tail into scrollback so none of it shows through the screen.
  const scrollOut = history.length > 0 && rows > 0
    ? Uint8Array.of(...TERM_SGR_RESET_BYTES, ...new Array<number>(rows).fill(0x0a), ...TERM_HOME_BYTES)
    : new Uint8Array(0)
  const parts = [TERM_RESET_BYTES, replayPreamble, history, scrollOut, screen]
  const merged = new Uint8Array(parts.reduce((length, part) => length + part.length, 0))
  let offset = 0
  for (const part of parts) {
    merged.set(part, offset)
    offset += part.length
  }
  return bytesToBase64(merged)
}

function joinFrames(framesB64: readonly string[]): string {
  if (framesB64.length === 1) return framesB64[0]
  const frames = framesB64.map(base64ToBytes)
  const merged = new Uint8Array(frames.reduce((length, frame) => length + frame.length, 0))
  let offset = 0
  for (const frame of frames) {
    merged.set(frame, offset)
    offset += frame.length
  }
  return bytesToBase64(merged)
}

// recorded in a synthetic workspace, with the script command's EOF echo removed
const demoTerminalScreen = IS_MACOS && DEMO_FIXTURE
  ? resetThenScreen(terminalInputBase64([
      '\x1b[36mworkspace %\x1b[0m git status --short --branch',
      '## \x1b[32mmain\x1b[m',
      ' \x1b[31mM\x1b[m src/cache-metrics.ts',
      '',
      '\x1b[36mworkspace %\x1b[0m git log -1 --oneline',
      '\x1b[33m6a01948\x1b[m\x1b[33m (\x1b[m\x1b[1;36mHEAD\x1b[m\x1b[33m -> \x1b[m\x1b[1;32mmain\x1b[m\x1b[33m)\x1b[m Measure cache hit rate',
      '',
      '\x1b[36mworkspace %\x1b[0m git diff --stat',
      ' src/cache-metrics.ts | 2 +-',
      ' 1 file changed, 1 insertion(+), 1 deletion(-)',
      '',
      '\x1b[36mworkspace %\x1b[0m ',
    ].join('\r\n')))
  : undefined

// the wrapper sends the screen and live output ahead of bulk scrollback.
export function useTerminalByteStream({
  baseUrl,
  token,
  sessionId,
  machineId,
  enabled,
  viewportReady,
  cols = 80,
  rows = 24,
  onFrame,
}: {
  baseUrl: string
  token?: string
  sessionId: string | null
  // the machine that runs the session, when known. Lets attach go straight to it.
  machineId?: string | null
  // the socket opens as soon as the terminal is enabled; the attach waits for the real
  // viewport, since an authoritative attach sizes the pty.
  enabled: boolean
  viewportReady: boolean
  cols?: number
  rows?: number
  onFrame: (base64: string) => void
}) {
  const connectionMode = useCloudConnectionMode()
  const canConnect = connectionMode !== 'daemon' || !!baseUrl
  const readyForDemo = !demoTerminalScreen || viewportReady
  const routeRef = useRef({ baseUrl, machineId })
  const [status, setStatus] = useState<TerminalConnStatus>('connecting')
  const [error, setError] = useState('')
  const [path, setPath] = useState('')
  const wsRef = useRef<TerminalSocket | null>(null)
  const onFrameRef = useRef(onFrame)
  const viewportRef = useRef({ cols, rows })
  const viewportReadyRef = useRef(viewportReady)
  const attachNowRef = useRef<(() => void) | null>(null)
  const resizeAttachedRef = useRef<(() => void) | null>(null)
  const sessionKeyRef = useRef<string | null>(null)
  const inputLaneRef = useRef(createTerminalInputLane(sessionId ?? ''))
  useInsertionEffect(() => {
    routeRef.current = { baseUrl, machineId }
    onFrameRef.current = onFrame
    viewportRef.current = { cols, rows }
    viewportReadyRef.current = viewportReady
    if (sessionId && sessionKeyRef.current !== sessionId) {
      sessionKeyRef.current = sessionId
      inputLaneRef.current = createTerminalInputLane(sessionId)
    }
  })

  useEffect(() => {
    if (viewportReady) attachNowRef.current?.()
  }, [viewportReady])

  useEffect(() => {
    if (!enabled || !sessionId || !readyForDemo) return
    if (demoTerminalScreen) {
      onFrameRef.current(demoTerminalScreen)
      setStatus('live')
      return
    }
    if (!canConnect) return
    const activeSessionId = sessionId
    let active = true
    let reconnectTimer: ReturnType<typeof setTimeout> | undefined
    let attachTimer: ReturnType<typeof setTimeout> | undefined
    let historyFrame: number | undefined
    let route = routeRef.current
    let paths: TerminalPath[] = []
    let pathIndex = 0
    let failures: string[] = []

    if (connectionMode === 'blocked' || connectionMode === 'browser') {
      setError('encrypted cloud connection is not active')
      setStatus('error')
      return
    }

    let reconnectAttempts = 0

    function reconnect() {
      if (!active || reconnectTimer) return
      const delay = Math.min(30000, RECONNECT_DELAY_MS * Math.pow(2, reconnectAttempts))
      reconnectAttempts += 1
      reconnectTimer = setTimeout(() => {
        reconnectTimer = undefined
        startPaths()
      }, delay)
    }

    let connectStartedAt = performance.now()

    function startPaths() {
      if (!active) return
      connectStartedAt = performance.now()
      route = routeRef.current
      const all = terminalPaths({
        ...route,
        sessionId: activeSessionId,
        connectionMode,
        profile: loadConnectionProfile(),
        token,
      })
      const now = Date.now()
      const untried = all.filter((path) => (recentPathFailures.get(path.label) ?? 0) <= now)
      paths = untried.length ? untried : all
      pathIndex = 0
      failures = []
      void tryPath()
    }

    function pathFailed(label: string, reason: string) {
      if (!active) return
      // every reason reaches the terminal overlay, and socket errors can embed
      // the ws url with its pin, so redact here rather than at each call site.
      const clean = redactUrl(reason)
      failures.push(`${label}: ${clean}`)
      recentPathFailures.set(label, Date.now() + PATH_FAILURE_SKIP_MS)
      recordDiagnosticEvent('terminal.path_failed', {
        sessionId: activeSessionId,
        path: label,
        reason,
      })
      setError(failures.join('; '))
      pathIndex += 1
      void tryPath()
    }

    async function tryPath() {
      if (!active) return
      const current = paths[pathIndex]
      if (!current) {
        if (route.baseUrl !== routeRef.current.baseUrl || route.machineId !== routeRef.current.machineId) {
          startPaths()
          return
        }
        setError(failures.join('; ') || 'no terminal route')
        setStatus('error')
        const hasFatalError = failures.some(isFatalTerminalError)
        if (!hasFatalError) {
          reconnect()
        }
        return
      }
      setStatus('connecting')
      setPath(current.label)
      const timeout = pathIndex + 1 < paths.length ? ALTERNATE_ROUTE_TIMEOUT_MS : ATTACH_TIMEOUT_MS
      const attemptStartedAt = performance.now()
      let remainingRouteMs = timeout
      const openingError = `terminal socket did not open after ${timeout}ms`
      let openingExpired = false
      let failOpening: (() => void) | undefined
      attachTimer = setTimeout(() => {
        attachTimer = undefined
        openingExpired = true
        if (failOpening) failOpening()
        else pathFailed(current.label, openingError)
      }, timeout)
      let opened: TerminalSocket | null
      try {
        opened = await current.open()
      } catch (cause) {
        if (!active || openingExpired) return
        clearTimeout(attachTimer)
        attachTimer = undefined
        pathFailed(current.label, cause instanceof Error ? cause.message : String(cause))
        return
      }
      if (!active || openingExpired) {
        opened?.close()
        return
      }
      if (!opened) {
        clearTimeout(attachTimer)
        attachTimer = undefined
        pathIndex += 1
        void tryPath()
        return
      }
      const ws = opened
      const label = current.label
      const stages: Record<string, number | string> = { pathIndex, path: label, routeMs: Math.round(performance.now() - connectStartedAt) }
      const stage = (name: string) => {
        if (stages[name] === undefined) stages[name] = Math.round(performance.now() - connectStartedAt)
      }
      wsRef.current = ws
      recordDiagnosticEvent('terminal.transport', { sessionId: activeSessionId, path: label })

      // the current screen paints as soon as it arrives. ghostty scrollback is
      // append-only, so authoritative wrapper scrollback chunks (or legacy
      // term.history pages) install afterward in one atomic write ahead of that
      // same screen and the live output since it.
      let baselineScreenB64: string | null = null
      let baselineCols = 0
      let baselineRows = 0
      let baselineModes: TerminalScreenModes = { alternateScreen: false, mouseReporting: false }
      let baselineScrollbackRows: number | null = null
      let baselinePtyOffset = 0
      let baselineInstalled = false
      let scrollbackDone = false
      const scrollbackChunks: ScrollbackChunkInput[] = []
      let scrollbackBytes = 0
      let historyRequested = false
      let historyDone = false
      let historyCursor = 0
      let historyBytes = 0
      let historyPageCount = 0
      const historyPages: string[] = []
      const historyPageBytes = label === CLOUD_RELAY_LABEL ? CLOUD_HISTORY_PAGE_BYTES : HISTORY_PAGE_BYTES
      const outputSinceBaseline: string[] = []
      let outputSinceBaselineBytes = 0
      let attached = false
      let sentViewport: { cols: number; rows: number } | undefined
      let closeError = ''
      const pendingOutput: string[] = []
      let pendingOutputBytes = 0

      function isReplayPending() {
        return !scrollbackDone || !historyDone
      }

      function installBaseline() {
        if (baselineInstalled || baselineScreenB64 === null) return
        baselineInstalled = true
        onFrameRef.current(joinFrames([resetThenScreen(baselineScreenB64), ...pendingOutput]))
        if (isReplayPending()) {
          outputSinceBaseline.push(...pendingOutput)
          outputSinceBaselineBytes += pendingOutputBytes
        }
        pendingOutput.length = 0
        pendingOutputBytes = 0
        markAttached()
      }

      function abandonHistory() {
        scrollbackDone = true
        historyDone = true
        scrollbackChunks.length = 0
        scrollbackBytes = 0
        historyPages.length = 0
        outputSinceBaseline.length = 0
        outputSinceBaselineBytes = 0
      }

      function installAfterPaint(install: () => void) {
        if (historyFrame !== undefined) return
        historyFrame = requestAnimationFrame(() => {
          historyFrame = requestAnimationFrame(() => {
            historyFrame = undefined
            if (active && wsRef.current === ws) install()
          })
        })
      }

      function finishScrollback() {
        if (scrollbackDone || baselineScreenB64 === null) return
        scrollbackDone = true
        if (scrollbackChunks.length > 0 && outputSinceBaselineBytes < TERMINAL_REPLAY_LIMIT_BYTES) {
          const rows = viewportRef.current.rows || baselineRows
          const cols = viewportRef.current.cols || baselineCols
          onFrameRef.current(
            joinFrames([
              resetThenScreenWithScrollback(
                baselineScreenB64,
                scrollbackChunks,
                rows,
                baselineCols,
                cols,
                baselineScrollbackRows ?? undefined,
              ),
              ...outputSinceBaseline,
            ]),
          )
          stage('historyMs')
          recordDiagnosticEvent('terminal.history', {
            sessionId: activeSessionId,
            path: label,
            source: 'wrapper_scrollback',
            chunks: scrollbackChunks.length,
            bytes: scrollbackBytes,
            ms: stages.historyMs,
          })
          abandonHistory()
          return
        }
        // live alt-screen TUIs with mouse reporting (Codex, fullscreen Claude,
        // tmux, nvim) own their own internal scrollback via SGR wheel events;
        // do not inject duplicate plain-text semantic history into alt screen.
        const isLiveAltMouseTui = baselineModes.alternateScreen && baselineModes.mouseReporting
        const backfillInterrupted =
          baselineScrollbackRows !== null && baselineScrollbackRows > 0 && scrollbackChunks.length === 0
        if (!isLiveAltMouseTui && backfillInterrupted && baselinePtyOffset > 0 && !historyRequested) {
          historyRequested = true
          historyDone = false
          requestHistory(baselinePtyOffset)
          return
        }
        abandonHistory()
      }

      function finishHistory() {
        if (historyDone || baselineScreenB64 === null) return
        if (historyPages.length && outputSinceBaselineBytes < TERMINAL_REPLAY_LIMIT_BYTES) {
          onFrameRef.current(
            joinFrames([
              resetThenScreen(baselineScreenB64, historyPages.reverse(), viewportRef.current.rows),
              ...outputSinceBaseline,
            ]),
          )
          stage('historyMs')
          recordDiagnosticEvent('terminal.history', {
            sessionId: activeSessionId,
            path: label,
            source: 'term_history',
            pages: historyPageCount,
            bytes: historyBytes,
            ms: stages.historyMs,
          })
        }
        abandonHistory()
      }

      function requestHistory(untilOffset: number) {
        historyCursor = untilOffset
        try {
          ws.send(JSON.stringify({
            op: 'term.history',
            session: activeSessionId,
            until_offset: untilOffset,
            max_bytes: historyPageBytes,
          }))
        } catch {
          abandonHistory()
        }
      }

      function markAttached() {
        if (attached) return
        attached = true
        recentPathFailures.delete(label)
        stage('liveMs')
        recordTerminalConnect({ sessionId: activeSessionId, ...stages, historyPages: historyPageCount, outcome: 'live' })
        reconnectAttempts = 0
        if (attachTimer) {
          clearTimeout(attachTimer)
          attachTimer = undefined
        }
        setError('')
        setStatus('live')
        resizeAttachedRef.current = publishViewport
        publishViewport()
      }

      function publishViewport() {
        const viewport = viewportRef.current
        if (!sentViewport || (sentViewport.cols === viewport.cols && sentViewport.rows === viewport.rows)) return
        try {
          ws.send(JSON.stringify({ op: 'term.resize', session: activeSessionId, viewport }))
          sentViewport = viewport
        } catch {
          ws.close()
        }
      }

      // a path that cannot attach is dropped here: detach this socket from the
      // hook first so its close does not also schedule a reconnect.
      function fail(reason: string) {
        if (attached || wsRef.current !== ws) return
        recordTerminalConnect({ sessionId: activeSessionId, ...stages, historyPages: historyPageCount, outcome: 'failed', reason })
        if (attachTimer) {
          clearTimeout(attachTimer)
          attachTimer = undefined
        }
        wsRef.current = null
        try {
          ws.close()
        } catch {}
        pathFailed(label, reason)
      }
      failOpening = () => fail(openingError)

      let attachSent = false
      const sendAttach = () => {
        if (attachSent || !active || wsRef.current !== ws) return
        attachSent = true
        stage('attachSentMs')
        attachNowRef.current = null
        // cap the entire route attempt, including resolution and handshake,
        // when another route can serve the same terminal.
        attachTimer = setTimeout(
          () => fail(`terminal did not become ready after ${timeout}ms`),
          remainingRouteMs,
        )
        sentViewport = viewportRef.current
        try {
          ws.send(
            JSON.stringify({
              op: 'term.attach',
              session: activeSessionId,
              viewport: sentViewport,
              authoritative: true,
              history: true,
              focus: true,
            }),
          )
          flushTerminalInputs(ws, inputLaneRef.current)
        } catch {
          ws.close()
        }
      }

      ws.onopen = () => {
        if (!active || wsRef.current !== ws) return
        clearTimeout(attachTimer)
        attachTimer = undefined
        remainingRouteMs = Math.max(0, timeout - (performance.now() - attemptStartedAt))
        stage('wsOpenMs')
        attachNowRef.current = sendAttach
        if (viewportReadyRef.current) sendAttach()
      }

      ws.onmessage = (event: { readonly data: unknown }) => {
        if (!active || wsRef.current !== ws || typeof event.data !== 'string' || !TERM_FRAME_RE.test(event.data)) return
        let message: Record<string, unknown>
        try {
          message = JSON.parse(event.data) as Record<string, unknown>
        } catch {
          return
        }
        if (handleTerminalInputControl(ws, message, inputLaneRef.current)) return
        if (message.session_id && message.session_id !== activeSessionId) return

        switch (message.type) {
          case 'notice':
            // the daemon refuses an attach it cannot serve (an unknown session,
            // a peer it cannot reach) with an error notice and keeps the socket
            // open, so this is the only signal that the path is dead.
            if (message.level === 'error' && message.session_id === activeSessionId) {
              fail(typeof message.message === 'string' ? message.message : 'attach refused')
            }
            break
          case 'term.snapshot': {
            const screenB64 = message.screen_b64
            if (typeof screenB64 !== 'string') return
            // a snapshot replaces the emulator state, so history gathered
            // against the earlier screen no longer lines up with it.
            abandonHistory()
            baselineScreenB64 = screenB64
            baselineInstalled = false
            installBaseline()
            break
          }
          case 'term.state': {
            if (baselineScreenB64 !== null) break
            const screenB64 = message.screen_b64
            if (typeof screenB64 !== 'string') return
            baselineScreenB64 = screenB64
            baselineCols = typeof message.cols === 'number' && message.cols > 0 ? message.cols : 0
            baselineRows = typeof message.rows === 'number' && message.rows > 0 ? message.rows : 0
            baselineModes = inspectScreenModes(base64ToBytes(screenB64))
            baselineScrollbackRows =
              typeof message.scrollback_rows === 'number' && Number.isSafeInteger(message.scrollback_rows)
                ? message.scrollback_rows
                : null
            baselinePtyOffset = typeof message.pty_offset === 'number' && message.pty_offset > 0
              ? message.pty_offset
              : 0
            baselineInstalled = false
            stage('stateMs')
            stages.ptyOffset = baselinePtyOffset > 0 ? baselinePtyOffset : -1
            const isLiveAltMouseTui = baselineModes.alternateScreen && baselineModes.mouseReporting
            if (isLiveAltMouseTui && (baselineScrollbackRows === null || baselineScrollbackRows === 0)) {
              // live alt-screen TUIs with mouse reporting (Codex, fullscreen
              // Claude, tmux, nvim) scroll their own rich viewport via SGR
              // mouse wheel events; keep Ghostty's alternate screen clean.
              scrollbackDone = true
              historyDone = true
            } else if (baselineScrollbackRows !== null) {
              // authoritative wrapper streams real formatted scrollback on
              // term.scrollback/.end right after term.ready.
              historyDone = true
              scrollbackDone = baselineScrollbackRows === 0
            } else if (!historyRequested && baselinePtyOffset > 0) {
              // legacy wrapper without scrollback_rows: fall back to term.history.
              scrollbackDone = true
              historyRequested = true
              requestHistory(baselinePtyOffset)
            } else {
              scrollbackDone = true
              historyDone = true
            }
            installBaseline()
            break
          }
          case 'term.scrollback': {
            if (scrollbackDone || baselineScreenB64 === null) break
            const bytesB64 = message.bytes_b64
            const startRow = message.start_row
            const endRow = message.end_row
            if (
              typeof bytesB64 !== 'string'
              || typeof startRow !== 'number'
              || typeof endRow !== 'number'
              || !Number.isSafeInteger(startRow)
              || !Number.isSafeInteger(endRow)
              || startRow < 0
              || endRow <= startRow
            ) {
              break
            }
            const chunkBytes = Math.ceil((bytesB64.length * 3) / 4)
            if (scrollbackBytes + chunkBytes <= TERMINAL_REPLAY_LIMIT_BYTES) {
              scrollbackChunks.push({ startRow, endRow, bytesB64 })
              scrollbackBytes += chunkBytes
            }
            break
          }
          case 'term.scrollback.end': {
            installAfterPaint(finishScrollback)
            break
          }
          case 'term.history.chunk': {
            if (historyDone || !historyRequested) break
            const bytesB64 = message.bytes_b64
            if (bytesB64 === '' && message.at_log_start === true) {
              installAfterPaint(finishHistory)
              break
            }
            const startOffset = message.start_offset
            if (
              typeof bytesB64 !== 'string'
              || typeof startOffset !== 'number'
              || !Number.isSafeInteger(startOffset)
              || startOffset < 0
              || startOffset >= historyCursor
            ) {
              abandonHistory()
              break
            }
            historyPages.push(bytesB64)
            historyPageCount += 1
            historyBytes += bytesB64.length * 3 / 4
            if (
              message.at_log_start === true
              || startOffset === 0
              || historyBytes >= TERMINAL_REPLAY_LIMIT_BYTES
            ) installAfterPaint(finishHistory)
            else requestHistory(startOffset)
            break
          }
          case 'term.ready':
            if (baselineInstalled) markAttached()
            break
          case 'term.output': {
            const bytesB64 = message.bytes_b64
            if (typeof bytesB64 !== 'string' || !bytesB64) break
            if (baselineInstalled) {
              onFrameRef.current(bytesB64)
              if (isReplayPending()) {
                outputSinceBaseline.push(bytesB64)
                outputSinceBaselineBytes += bytesB64.length * 3 / 4
                if (outputSinceBaselineBytes >= TERMINAL_REPLAY_LIMIT_BYTES) abandonHistory()
              }
            } else {
              pendingOutput.push(bytesB64)
              pendingOutputBytes += bytesB64.length * 3 / 4
              if (pendingOutputBytes >= TERMINAL_REPLAY_LIMIT_BYTES) installBaseline()
            }
            break
          }
          case 'term.stream.end': {
            const reason =
              typeof message.message === 'string' ? message.message : 'terminal wrapper stream ended'
            if (!attached) {
              fail(reason)
              break
            }
            closeError = reason
            ws.close()
            break
          }
        }
      }

      ws.onerror = (event: unknown) => {
        const message = (event as { message?: unknown } | null)?.message
        // the socket error text can embed the url, and with it the token or pin.
        if (typeof message === 'string' && message) closeError = redactUrl(message)
      }
      ws.onclose = (event: unknown) => {
        const wasCurrent = wsRef.current === ws
        if (wasCurrent) {
          wsRef.current = null
          resizeAttachedRef.current = null
          if (historyFrame !== undefined) cancelAnimationFrame(historyFrame)
          historyFrame = undefined
        }
        // only the hook's current socket, on a still-mounted effect, may reconnect.
        // `onFrameRef` feeds whatever terminal is mounted right now, so a
        // superseded socket painting its buffered screen puts the PREVIOUS
        // session's content into the one on screen: switching sessions
        // re-runs this effect, closes the old socket, and its pending screen
        // would land in the new session's terminal. Teardown is the same
        // hazard pointed at an unmounting view.
        if (!active || !wasCurrent) return
        if (!attached) {
          if (attachTimer) {
            clearTimeout(attachTimer)
            attachTimer = undefined
          }
          const code = (event as { code?: unknown } | null)?.code
          pathFailed(label, closeError || `socket closed before attach (${String(code ?? 'no code')})`)
          return
        }
        if (closeError) {
          setError(closeError)
          setStatus('error')
        }
        if (!isFatalTerminalError(closeError)) {
          reconnect()
        }
      }
    }

    setError('')
    setStatus('connecting')
    startPaths()

    return () => {
      active = false
      attachNowRef.current = null
      resizeAttachedRef.current = null
      if (reconnectTimer) clearTimeout(reconnectTimer)
      if (attachTimer) clearTimeout(attachTimer)
      if (historyFrame !== undefined) cancelAnimationFrame(historyFrame)
      const ws = wsRef.current
      if (ws) {
        try {
          ws.close()
        } catch {}
      }
      wsRef.current = null
    }
  }, [enabled, sessionId, readyForDemo, canConnect, token, connectionMode])

  const sendInputBase64 = useCallback(
    (bytes_b64: string) => {
      if (demoTerminalScreen || !sessionId || !bytes_b64) return
      let frame
      try {
        frame = enqueueTerminalInput(inputLaneRef.current, bytes_b64)
      } catch {
        setError('terminal input queue is full')
        setStatus('error')
        return
      }
      const ws = wsRef.current
      if (!frame || !ws || ws.readyState !== WS_OPEN) return
      try {
        ws.send(JSON.stringify(frame))
      } catch {
        ws.close()
      }
    },
    [sessionId],
  )

  const sendResize = useCallback((nextCols: number, nextRows: number) => {
    viewportRef.current = { cols: nextCols, rows: nextRows }
    resizeAttachedRef.current?.()
  }, [])

  return { status, error, path, sendInputBase64, sendResize }
}
