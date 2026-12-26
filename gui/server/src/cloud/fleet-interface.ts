import type { HydratedCloudCommandRow } from '../../../features/tm/cloud/commandBodies'
import { randomBytes, timingSafeEqual } from 'node:crypto'

import type { ServerWebSocket } from 'bun'

import { attachmentMultipart } from '../../../features/tm/cloud/attachmentMultipart'
import { isFleetTaskProject } from '../../../features/tm/cloud/fleetTaskProtocol'
import { FLEET_TASK_PAGE_ROWS } from '../../../features/tm/data/fleetTask/queries'

import type { MutatorResultDetails } from 'limesync/zero'

import {
  cloudCommandRequiresSession,
  parseCloudCommandAcknowledgement,
  type CloudCommandEnvelopeV1,
  type CloudCommandKind,
} from '../../../features/tm/cloud/controlProtocol'
import {
  CLOUD_COMMAND_MAX_LIFETIME_MS,
  decryptCloudCommand,
  decryptCloudCommandResult,
  encryptCloudCommand,
  type CloudCommandJSON,
} from '../../../features/tm/encryption/commandEnvelope'
import type {
  CloudMachineRouteRow,
  CloudSourceCursorRow,
  MachineWithStorage,
  MessageRow,
  ProjectRow,
  SessionRow,
  WorktreeRow,
} from '../../../features/tm/zeroSchema'
import { encodedWorkspacePath, type CapabilityRequestIntent } from '../../../features/tm/cloud/capabilityRequest'
import type { PinnedMachineEncryptionKeyV1 } from '../../../features/tm/cloud/machineTrust'
import type {
  FleetCapabilityRoute,
  FleetCapabilityRuntime,
  FleetCapabilityTarget,
} from './fleet-capability-runtime'
import { startWebSocketHeartbeat } from './websocket-heartbeat'

export const FLEET_INTERFACE_VERSION = 1 as const
export const FLEET_INTERFACE_MAX_MACHINES = 128
export const FLEET_INTERFACE_MAX_SESSIONS_PER_MACHINE = 1_000
export const FLEET_INTERFACE_MAX_JSON_BYTES = 4 * 1024 * 1024
export const FLEET_INTERFACE_MAX_FETCH_BYTES = 32 * 1024 * 1024
// base64 of the owner's 10 MiB attachment limit
const ATTACHMENT_UPLOAD_MAX_B64 = Math.ceil((10 * 1024 * 1024) / 3) * 4

const BRIDGE_TOKEN_LIFETIME_MS = 15_000
const BRIDGE_IDLE_TIMEOUT_MS = 60_000
const WEBSOCKET_OPEN = 1

export type FleetSidecarPhase = 'starting' | 'enrolled' | 'connected' | 'serving'
export type ProjectionState = 'complete' | 'stale' | 'missing'
export type FleetLivenessState = 'fresh' | 'stale' | 'expired'

export type FleetMembership = {
  readonly expectedMachineIDs: readonly string[]
  readonly observedAtMs: number
  readonly networkID?: string
  readonly adminIdentityPublicKey?: string
  readonly machinePins?: readonly PinnedMachineEncryptionKeyV1[]
}

export type FleetProjectionRows = {
  readonly machines: readonly MachineWithStorage[]
  readonly sessions: readonly SessionRow[]
  readonly messages: readonly MessageRow[]
  readonly projects: readonly ProjectRow[]
  readonly worktrees: readonly WorktreeRow[]
  readonly routes: readonly CloudMachineRouteRow[]
  readonly cursors: readonly CloudSourceCursorRow[]
}

export type FleetInterfaceState = {
  instanceID: string
  phase: FleetSidecarPhase
  enrollment: {
    state: 'unconfigured' | 'pending' | 'enrolled'
    machineID: string | null
    currentEpoch: number | null
  }
  zero: {
    connected: boolean
    lastServerContactMs: number | null
  }
  ackedSeq: number
  membership: FleetMembership
  rows: FleetProjectionRows
  capabilities?: FleetCapabilityRuntime
}

export type FleetCompleteness = {
  machine_id: string
  expected: boolean
  state: ProjectionState
  cursor: {
    present: boolean
    acked_seq: number | null
    observed_at_ms: number | null
  }
  route: {
    present: boolean
    observed_at_ms: number | null
    age_ms: number | null
    interval_ms: number | null
  }
}

type DaemonConnection = {
  readonly origin: string
  readonly headers: Readonly<Record<string, string>>
}

type Registration = {
  version: 1
  instance_id: string
  pid: number
  port: number
  phase: FleetSidecarPhase
  started_at_ms: number
}

type SnapshotRequest = {
  version: 1
  deadline_ms: number
  machines?: string[]
  sessions: {
    limit_per_machine: number
    cursor?: string
    session_id?: string
  }
  include_self: boolean
  allow_truncated?: boolean
  metadata?: {
    messages_per_session: number
    accounts?: boolean
    project_git_overview_repo_ids?: string[]
  }
  continuation?: string
}

export type FleetGitOverviewRow = {
  repo_id: string
  machine_id: string
  checked_at_ms: number
  branch: string
  head: string
  commits: readonly unknown[]
  pace: readonly unknown[]
}
export type FleetAccountRow = { machine_id: string; providers: unknown; harness_versions?: unknown }

type SnapshotData = ReturnType<typeof snapshotResponse>
type SnapshotStream = {
  snapshot: SnapshotData
  signature: string
  expiresAtMs: number
  machine: number
  collection: number
  row: number
  expiryTimer?: ReturnType<typeof setTimeout>
}

type ResolveRequest = {
  version: 1
  deadline_ms: number
  ref: string
  machine_id?: string
}

type CommandEnqueueRequest = {
  version: 1
  deadline_ms: number
  command_id: string
  machine_id: string
  session_id?: string
  kind: CloudCommandKind
  payload: CloudCommandJSON
  expires_at_ms: number
}

type CommandWaitRequest = {
  version: 1
  deadline_ms: number
  command_id: string
}

export type FleetCommandTransport = {
  readonly networkID: string
  readonly epoch: number
  readonly contentKey: Uint8Array
  readonly requestingDeviceID: string
  readonly randomBytes: (length: number) => Uint8Array
  enqueue(envelope: CloudCommandEnvelopeV1): {
    readonly server: Promise<MutatorResultDetails>
  }
  getCommand(commandID: string, deadlineMs: number): Promise<HydratedCloudCommandRow | undefined>
  waitForCommand(commandID: string, deadlineMs: number): Promise<HydratedCloudCommandRow | undefined>
}

export type FleetCapabilityOpenKind = 'terminal' | 'conversation'
export type FleetCapabilityFetchKind =
  | 'attachment_upload'
  | 'commit_diff'
  | 'drift'
  | 'machine_search'
  | 'machine_usage'
  | 'launch_lookup'
  | 'launch_settle'
  | 'project_share'
  | 'session_context'
  | 'session_diff'
  | 'session_git'
  | 'session_source'
  | 'session_terminal'
  | 'session_timeline'
  | 'session_turns'
  | 'session_output'
  | 'session_changes'
  | 'session_secret'
  | 'session_transcript_detail'
  | 'session_transcript'
  | 'session_conversation_export'
  | 'share'
  | 'spawn_preview'
  | 'workspace_file'
  | 'worktree_diff'
  | 'worktree_git'

type CapabilityTarget = {
  machine_id: string
  session_id?: string
}

type CapabilityOpenRequest = {
  version: 1
  deadline_ms: number
  target: CapabilityTarget
  kind: FleetCapabilityOpenKind
}

type CapabilityFetchRequest = {
  version: 1
  deadline_ms: number
  target: CapabilityTarget
  kind: FleetCapabilityFetchKind
  args: Record<string, unknown>
  max_bytes: number
  allow_truncated?: boolean
  caller_authority?: string
}

type BridgeEntry = {
  readonly token: string
  readonly upstream: ReturnType<FleetCapabilityRoute['client']['openSessionSocket']>
  readonly expiresAtMs: number
  readonly streamExpiresAtMs: number
  readonly idleTimeoutMs: number
  local?: ServerWebSocket<BridgeSocketData>
  timer?: ReturnType<typeof setTimeout>
  heartbeatTimer?: ReturnType<typeof setInterval>
  attached: boolean
  closed: boolean
}

type BridgeSocketData = {
  readonly bridge: BridgeEntry
}

export type FleetTaskSnapshot = {
  readonly id: string
  readonly project: string
  readonly version: number
  readonly status: string
  readonly claimed_by?: string
  readonly updated_at: number
  // the daemon's canonical task file, decrypted.
  readonly record: string
}

export type FleetTaskWrite = Omit<FleetTaskSnapshot, 'version'> & { readonly base_version: number }

// `project` empty pages every project; `after` empty starts at the first id.
export type FleetTaskPageQuery = {
  readonly project: string
  readonly since: number
  readonly open: boolean
  readonly after: string
  readonly limit: number
}

export type FleetTaskTransport = {
  get(id: string, deadlineMs: number, afterVersion?: number): Promise<FleetTaskSnapshot | undefined>
  list(query: FleetTaskPageQuery, deadlineMs: number): Promise<readonly FleetTaskSnapshot[]>
  put(write: FleetTaskWrite): Promise<'committed' | 'conflict'>
}

// a list page stops short of the response bound; the caller asks again after the last id.
const FLEET_TASK_PAGE_BYTES = 3 * 1024 * 1024

export type FleetInterface = {
  readonly port: number
  readonly instanceID: string
  update(update: Partial<Omit<FleetInterfaceState, 'instanceID'>>): void
  setCommandTransport(command: FleetCommandTransport): void
  setTaskTransport(tasks: FleetTaskTransport): void
  registerNow(): Promise<void>
  stop(): void
}

export function startFleetInterface(options: {
  token: string
  daemon: DaemonConnection
  state: FleetInterfaceState
  command?: FleetCommandTransport
  /** resolves once the fleet rows a request reads are held, or by the deadline. */
  demand?: (deadlineMs: number) => Promise<void>
  accounts?: (deadlineMs: number) => Promise<readonly FleetAccountRow[]>
  projectGitOverviews?: (deadlineMs: number) => Promise<readonly FleetGitOverviewRow[]>
  startedAtMs?: number
  now?: () => number
  /** test seam only. */
  bridgeIdleTimeoutMs?: number
}): FleetInterface {
  const now = options.now ?? Date.now
  const startedAtMs = options.startedAtMs ?? now()
  let state = options.state
  let command = options.command
  let tasks: FleetTaskTransport | undefined
  const demand = options.demand ?? (async () => {})
  const commandEnvelopes = new Map<string, CloudCommandEnvelopeV1>()
  const snapshots = new Map<string, SnapshotStream>()
  let stopped = false
  const bridges = new Map<string, BridgeEntry>()
  let server: ReturnType<typeof Bun.serve<BridgeSocketData>>
  server = Bun.serve<BridgeSocketData>({
    hostname: '127.0.0.1',
    port: 0,
    async fetch(request, bunServer) {
      const peer = server.requestIP(request)
      if (!peer || !isLoopback(peer.address)) {
        return contractError('bad_request', 'fleet interface is loopback-only', 403)
      }
      const url = new URL(request.url)
      if ((request.headers.get('upgrade') ?? '').toLowerCase() === 'websocket') {
        const token = bridgeToken(url.pathname)
        const bridge = token ? bridges.get(token) : undefined
        if (!bridge || bridge.attached || bridge.expiresAtMs <= now()) {
          return contractError('route_unavailable', 'capability bridge is unavailable', 404)
        }
        bridge.attached = true
        bridges.delete(bridge.token)
        if (bridge.timer) clearTimeout(bridge.timer)
        bridge.timer = undefined
        if (bunServer.upgrade(request, { data: { bridge } })) return undefined
        closeBridge(bridge, 1011, 'loopback bridge upgrade failed')
        return contractError('route_unavailable', 'capability bridge upgrade failed', 502)
      }
      const writer = request.headers.get('x-team-machine-cloud-writer')
      if (!credentialMatches(writer, options.token)) {
        return contractError('bad_request', 'invalid fleet interface credential', 401)
      }
      if (request.method !== 'POST') {
        return contractError('bad_request', 'fleet interface requires POST', 405)
      }
      try {
        const value = await request.json()
        if (url.pathname === '/v1/status') {
          await demand(parseStatusRequest(value, now()).deadline_ms)
          requireMembershipBounds(state)
          return jsonResponse(statusResponse(state, now()))
        }
        if (url.pathname === '/v1/fleet.snapshot') {
          const input = parseSnapshotRequest(value, now())
          const repoIDs = input.metadata?.project_git_overview_repo_ids
          if (repoIDs) {
            requireEnrollment(state)
            requireMembershipBounds(state)
            const requested = new Set(repoIDs)
            const members = new Set(state.membership.expectedMachineIDs)
            const latest: Record<string, FleetGitOverviewRow> = Object.create(null)
            for (const row of (await options.projectGitOverviews?.(input.deadline_ms)) ?? []) {
              if (row.machine_id !== state.enrollment.machineID && members.has(row.machine_id)
                && requested.has(row.repo_id)
                && row.checked_at_ms > (latest[row.repo_id]?.checked_at_ms ?? 0)) {
                latest[row.repo_id] = row
              }
            }
            return boundedJSONResponse({
              version: 1,
              instance_id: state.instanceID,
              complete: true,
              membership_source: 'signed_fleet_membership',
              truncated: false,
              next_cursor: null,
              machines: [],
              continuation: null,
              project_git_overviews: latest,
            })
          }
          await demand(input.deadline_ms)
          requireEnrollment(state)
          requireMembershipBounds(state)
          const accounts = input.metadata?.accounts && !input.continuation
            ? await options.accounts?.(input.deadline_ms)
            : undefined
          return snapshotPageResponse(state, input, now(), snapshots, accounts)
        }
        if (url.pathname === '/v1/fleet.resolve') {
          const input = parseResolveRequest(value, now())
          await demand(input.deadline_ms)
          requireEnrollment(state)
          requireMembershipBounds(state)
          return boundedJSONResponse(resolveResponse(state, input, now()))
        }
        if (url.pathname === '/v1/command.enqueue') {
          const input = parseCommandEnqueueRequest(value, now())
          await demand(input.deadline_ms)
          requireCommandReady(state, command)
          return boundedJSONResponse(
            await enqueueCommand(state, command!, commandEnvelopes, input, now),
          )
        }
        if (url.pathname === '/v1/command.wait') {
          const input = parseCommandWaitRequest(value, now())
          requireCommandReady(state, command)
          const row = await command!.waitForCommand(input.command_id, input.deadline_ms)
          return boundedJSONResponse(commandResponse(state, command!, input.command_id, row, now()))
        }
        if (url.pathname === '/v1/task.get') {
          const input = exactObject(value, ['version', 'deadline_ms', 'id', 'after_version'])
          assertDeadline(input.deadline_ms, now())
          if (
            input.version !== 1 ||
            !identifier(input.id, 128) ||
            (input.after_version !== undefined &&
              (!Number.isSafeInteger(input.after_version) || (input.after_version as number) < 0))
          ) throw badRequest('invalid task get request')
          const ready = requireTasksReady(state, tasks)
          const afterVersion = input.after_version as number | undefined
          const readDeadline = input.deadline_ms - (afterVersion === undefined ? 0 : 1_000)
          const task = await beforeDeadline(
            input.deadline_ms,
            now,
            taskRead(ready.get(input.id, readDeadline, afterVersion)),
          )
          return boundedJSONResponse({ version: 1, instance_id: state.instanceID, task: task ?? null })
        }
        if (url.pathname === '/v1/task.list') {
          const input = exactObject(value, ['version', 'deadline_ms', 'since', 'open', 'project', 'after'])
          assertDeadline(input.deadline_ms, now())
          if (
            input.version !== 1 ||
            !Number.isSafeInteger(input.since) ||
            typeof input.open !== 'boolean' ||
            (input.project !== undefined && !isFleetTaskProject(input.project)) ||
            (input.after !== undefined && !identifier(input.after, 128))
          ) {
            throw badRequest('invalid task list request')
          }
          const ready = requireTasksReady(state, tasks)
          const query = {
            project: (input.project as string | undefined) ?? '',
            since: input.since as number,
            open: input.open,
            after: (input.after as string | undefined) ?? '',
            limit: FLEET_TASK_PAGE_ROWS,
          }
          const rows = await beforeDeadline(
            input.deadline_ms,
            now,
            taskRead(ready.list(query, input.deadline_ms)),
          )
          const page: FleetTaskSnapshot[] = []
          let bytes = 0
          for (const row of rows) {
            bytes += Buffer.byteLength(JSON.stringify(row)) + 1
            if (page.length > 0 && bytes > FLEET_TASK_PAGE_BYTES) break
            page.push(row)
          }
          return boundedJSONResponse({
            version: 1,
            instance_id: state.instanceID,
            tasks: page,
            more: page.length < rows.length || rows.length === FLEET_TASK_PAGE_ROWS,
          })
        }
        if (url.pathname === '/v1/task.put') {
          const input = exactObject(value, [
            'version',
            'deadline_ms',
            'id',
            'project',
            'base_version',
            'status',
            'claimed_by',
            'updated_at',
            'record',
          ])
          assertDeadline(input.deadline_ms, now())
          if (
            input.version !== 1 ||
            !identifier(input.id, 128) ||
            !isFleetTaskProject(input.project) ||
            !Number.isSafeInteger(input.base_version) ||
            (input.base_version as number) < 0 ||
            !identifier(input.status, 32) ||
            (input.claimed_by !== undefined && !identifier(input.claimed_by, 256)) ||
            !Number.isSafeInteger(input.updated_at) ||
            typeof input.record !== 'string'
          ) {
            throw badRequest('invalid task put request')
          }
          const ready = requireTasksReady(state, tasks)
          const write: FleetTaskWrite = {
            id: input.id,
            project: input.project,
            base_version: input.base_version as number,
            status: input.status,
            ...(input.claimed_by === undefined ? {} : { claimed_by: input.claimed_by }),
            updated_at: input.updated_at as number,
            record: input.record,
          }
          // a write cut off by a sidecar restart has an unknown outcome; the
          // compare-and-set makes a retry safe, so it reads as unavailable.
          const outcome = await beforeDeadline(input.deadline_ms, now, ready.put(write)).catch(
            (error: unknown) => {
              if (error instanceof FleetContractError) throw error
              throw new FleetContractError(
                'zero_disconnected',
                `task write outcome unknown: ${error instanceof Error ? error.message : String(error)}`,
                503,
              )
            },
          )
          if (outcome === 'committed') {
            return boundedJSONResponse({
              version: 1,
              instance_id: state.instanceID,
              outcome,
              task_version: write.base_version + 1,
            })
          }
          const current = await beforeDeadline(
            input.deadline_ms,
            now,
            ready.get(write.id, input.deadline_ms),
          )
          return boundedJSONResponse({
            version: 1,
            instance_id: state.instanceID,
            outcome,
            current: current ?? null,
          })
        }
        if (url.pathname === '/v1/capability.open') {
          const input = parseCapabilityOpenRequest(value, now())
          await demand(input.deadline_ms)
          requireEnrollment(state)
          const capabilities = requireCapabilities(state)
          const opened = await beforeDeadline(
            input.deadline_ms,
            now,
            openCapabilityBridge(
              capabilities,
              input,
              bridges,
              now,
              options.bridgeIdleTimeoutMs ?? BRIDGE_IDLE_TIMEOUT_MS,
            ),
          )
          return boundedJSONResponse({
            version: 1,
            instance_id: state.instanceID,
            target: input.target,
            bridge: {
              url: `ws://127.0.0.1:${server.port}/bridge/${opened.bridge.token}`,
              expires_at_ms: opened.bridge.expiresAtMs,
              stream_expires_at_ms: opened.bridge.streamExpiresAtMs,
              idle_timeout_ms: opened.bridge.idleTimeoutMs,
            },
            remote: {
              machine_id: opened.route.machineID,
              key_verified: true,
              carrier: opened.route.carrier,
            },
          })
        }
        if (url.pathname === '/v1/capability.fetch') {
          const input = parseCapabilityFetchRequest(value, now())
          await demand(input.deadline_ms)
          requireEnrollment(state)
          const capabilities = requireCapabilities(state)
          const fetched = await beforeDeadline(
            input.deadline_ms,
            now,
            fetchCapabilityBody(capabilities, input, now),
          )
          return new Response(fetched.body, {
            status: 200,
            headers: {
              'content-type': fetched.contentType,
              'content-length': String(fetched.body.byteLength),
              'x-team-machine-fleet-version': '1',
              'x-team-machine-instance-id': state.instanceID,
              'x-team-machine-remote-status': String(fetched.status),
              ...(fetched.location ? { 'x-team-machine-remote-location': fetched.location } : {}),
              'x-team-machine-remote-machine-id': fetched.route.machineID,
              'x-team-machine-key-verified': 'true',
              'x-team-machine-carrier': fetched.route.carrier,
              'x-team-machine-truncated': String(fetched.truncated),
              'x-team-machine-dropped-bytes': String(fetched.droppedBytes),
            },
          })
        }
        return contractError('bad_request', 'unknown fleet interface operation', 404)
      } catch (error) {
        if (error instanceof FleetContractError) {
          return contractError(error.code, error.message, error.status, error.data)
        }
        return contractError(
          'bad_request',
          error instanceof Error ? error.message : 'invalid fleet interface request',
          400,
        )
      }
    },
    websocket: {
      open(socket) {
        const bridge = socket.data.bridge
        bridge.local = socket
        resetBridgeIdle(bridge)
        bridge.heartbeatTimer = startWebSocketHeartbeat(socket, bridge.idleTimeoutMs)
        bridge.upstream.onmessage = (event) => {
          if (typeof event.data !== 'string' || socket.readyState !== WEBSOCKET_OPEN) return
          resetBridgeIdle(bridge)
          if (socket.send(event.data) <= 0) {
            closeBridge(bridge, 1011, 'capability bridge backpressure')
          }
        }
        bridge.upstream.onerror = () => closeBridge(bridge, 1011, 'remote capability stream failed')
        bridge.upstream.onclose = (event) => closeBridge(bridge, event.code || 1000, event.reason)
      },
      message(socket, message) {
        const bridge = socket.data.bridge
        if (typeof message !== 'string') {
          closeBridge(bridge, 1003, 'capability bridge accepts text frames only')
          return
        }
        try {
          resetBridgeIdle(bridge)
          bridge.upstream.send(message)
        } catch {
          closeBridge(bridge, 1011, 'remote capability stream is unavailable')
        }
      },
      pong(socket) {
        if (socket.readyState === WEBSOCKET_OPEN) resetBridgeIdle(socket.data.bridge)
      },
      close(socket, code, reason) {
        closeBridge(socket.data.bridge, code || 1000, reason)
      },
    },
  })
  const port = server.port
  if (!port) {
    server.stop(true)
    throw new Error('fleet interface did not bind an ephemeral port')
  }

  const registration = (): Registration => ({
    version: 1,
    instance_id: state.instanceID,
    pid: process.pid,
    port,
    phase: state.phase,
    started_at_ms: startedAtMs,
  })
  const registerNow = async () => {
    if (stopped) return
    const response = await fetch(`${options.daemon.origin}/api/cloud/fleet-interface/register`, {
      method: 'POST',
      headers: {
        ...options.daemon.headers,
        'content-type': 'application/json',
      },
      body: JSON.stringify(registration()),
    })
    if (!response.ok) {
      throw new Error(`daemon fleet interface registration failed: ${response.status}`)
    }
  }
  const retry = setInterval(() => {
    void registerNow().catch((error) => {
      console.error(error instanceof Error ? error.message : String(error))
    })
  }, 5_000)
  void registerNow().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error))
  })

  return {
    port,
    instanceID: state.instanceID,
    update(update) {
      const previousPhase = state.phase
      state = { ...state, ...update, instanceID: state.instanceID }
      if (state.phase !== previousPhase) {
        void registerNow().catch((error) => {
          console.error(error instanceof Error ? error.message : String(error))
        })
      }
    },
    setCommandTransport(next) {
      command = next
    },
    setTaskTransport(next) {
      tasks = next
    },
    registerNow,
    stop() {
      if (stopped) return
      stopped = true
      clearInterval(retry)
      for (const bridge of bridges.values()) {
        closeBridge(bridge, 1012, 'fleet sidecar stopped')
      }
      bridges.clear()
      for (const stream of snapshots.values()) clearTimeout(stream.expiryTimer)
      snapshots.clear()
      state.capabilities?.stop()
      server.stop(true)
    },
  }
}

function requireMembershipBounds(state: FleetInterfaceState) {
  if (new Set(state.membership.expectedMachineIDs).size > FLEET_INTERFACE_MAX_MACHINES) {
    throw new FleetContractError(
      'bounds_exceeded',
      'signed fleet membership exceeds the 128-machine interface bound',
      413,
    )
  }
}

function requireEnrollment(state: FleetInterfaceState) {
  if (state.enrollment.state !== 'enrolled' || state.enrollment.currentEpoch === null) {
    throw new FleetContractError('enrollment_unavailable', 'cloud enrollment is not ready', 503)
  }
}

function taskRead<T>(operation: Promise<T>): Promise<T> {
  return operation.catch((error) => {
    throw new FleetContractError(
      'internal',
      error instanceof Error ? error.message : 'fleet task read failed',
      500,
    )
  })
}

function requireTasksReady(
  state: FleetInterfaceState,
  tasks: FleetTaskTransport | undefined,
): FleetTaskTransport {
  requireEnrollment(state)
  if (!state.zero.connected) {
    throw new FleetContractError('zero_disconnected', 'cloud Zero connection is unavailable', 503)
  }
  if (!tasks) {
    throw new FleetContractError('sidecar_unavailable', 'cloud task service is not ready', 503)
  }
  return tasks
}

function requireCommandReady(
  state: FleetInterfaceState,
  command: FleetCommandTransport | undefined,
): asserts command is FleetCommandTransport {
  requireEnrollment(state)
  if (!state.zero.connected) {
    throw new FleetContractError('zero_disconnected', 'cloud Zero connection is unavailable', 503)
  }
  if (state.phase !== 'serving' || !command) {
    throw new FleetContractError('sidecar_unavailable', 'cloud command service is not ready', 503)
  }
}

async function enqueueCommand(
  state: FleetInterfaceState,
  command: FleetCommandTransport,
  commandEnvelopes: Map<string, CloudCommandEnvelopeV1>,
  input: CommandEnqueueRequest,
  now: () => number,
) {
  let nowMs = now()
  for (const [commandID, envelope] of commandEnvelopes) {
    if (envelope.expires_at_ms <= nowMs) commandEnvelopes.delete(commandID)
  }
  if (!state.membership.expectedMachineIDs.includes(input.machine_id)) {
    throw new FleetContractError(
      'unknown_target',
      `unknown command target machine ${input.machine_id}`,
      404,
      projectionData(state, nowMs),
    )
  }
  const lookupDeadline = () => new FleetContractError(
    'deadline_exceeded',
    'command receipt lookup deadline exceeded; no enqueue attempted for this request',
    504,
    { command_id: input.command_id, phase: 'receipt_lookup', enqueue_attempted: false },
  )
  let existing: HydratedCloudCommandRow | undefined
  try {
    existing = await command.getCommand(input.command_id, input.deadline_ms)
  } catch (error) {
    if (error instanceof Error && error.name === 'TimeoutError') throw lookupDeadline()
    // a failed lookup cannot rule out a previously accepted command.
    throw new FleetContractError(
      'internal',
      `cloud command receipt lookup outcome is unknown: ${error instanceof Error ? error.message : String(error)}`,
      500,
      { ...projectionData(state, nowMs), command_id: input.command_id },
    )
  }
  if (existing) {
    commandEnvelopes.set(input.command_id, existing.envelope)
    const envelope = existing.envelope
    const sameRoute =
      envelope.machine_id === input.machine_id &&
      envelope.session_id === (input.session_id ?? null) &&
      envelope.kind === input.kind &&
      envelope.expires_at_ms === input.expires_at_ms
    const samePayload =
      sameRoute &&
      JSON.stringify(decryptCloudCommand({ envelope, contentKey: command.contentKey })) ===
        JSON.stringify(input.payload)
    if (!samePayload) {
      throw new FleetContractError('bad_request', 'command id belongs to different content', 409)
    }
    return commandResponse(state, command, input.command_id, existing, now())
  }
  // an incomplete lookup is not proof of absence. even a completed lookup
  // can exhaust the request budget; never begin a new mutation after that.
  nowMs = now()
  if (nowMs >= input.deadline_ms) throw lookupDeadline()
  const cached = commandEnvelopes.get(input.command_id)
  const envelope =
    cached ??
    encryptCloudCommand({
      networkID: command.networkID,
      epoch: command.epoch,
      contentKey: command.contentKey,
      issuedAtMs: nowMs,
      lifetimeMs: input.expires_at_ms - nowMs,
      commandID: input.command_id,
      requestingDeviceID: command.requestingDeviceID,
      machineID: input.machine_id,
      sessionID: input.session_id ?? null,
      kind: input.kind,
      payload: input.payload,
      randomBytes: command.randomBytes,
    })
  if (cached) {
    const sameRoute =
      cached.machine_id === input.machine_id &&
      cached.session_id === (input.session_id ?? null) &&
      cached.kind === input.kind &&
      cached.expires_at_ms === input.expires_at_ms
    const samePayload =
      sameRoute &&
      JSON.stringify(decryptCloudCommand({ envelope: cached, contentKey: command.contentKey })) ===
        JSON.stringify(input.payload)
    if (!samePayload) {
      throw new FleetContractError('bad_request', 'command id belongs to different content', 409)
    }
  } else {
    commandEnvelopes.set(input.command_id, envelope)
  }
  let result
  try {
    result = await command.enqueue(envelope).server
  } catch (error) {
    // this request may have failed before its mutation, but a prior attempt
    // or a durable mutation can still deliver the same logical launch.
    throw new FleetContractError(
      'internal',
      `cloud command enqueue outcome is unknown: ${error instanceof Error ? error.message : String(error)}`,
      500,
      { ...projectionData(state, nowMs), command_id: input.command_id },
    )
  }
  if (result.type !== 'success') {
    // include enough context to identify a stale writer.
    throw new FleetContractError(
      'internal',
      `cloud command enqueue failed: ${result.error.message}`,
      500,
      projectionData(state, nowMs),
    )
  }
  return commandResponse(state, command, input.command_id, undefined, nowMs)
}

function commandResponse(
  state: FleetInterfaceState,
  command: FleetCommandTransport,
  commandID: string,
  supplied: HydratedCloudCommandRow | undefined,
  nowMs: number,
) {
  const row = supplied
  if (!row) {
    return {
      version: 1,
      instance_id: state.instanceID,
      command_id: commandID,
      state: 'pending',
    }
  }
  if (row.command_id !== commandID || row.requesting_device_id !== command.requestingDeviceID) {
    throw new FleetContractError('bad_request', 'cloud command identity mismatch', 400)
  }
  if (row.envelope.expires_at_ms <= nowMs && !row.acknowledgement) {
    return {
      version: 1,
      instance_id: state.instanceID,
      command_id: commandID,
      state: 'expired',
    }
  }
  if (!row.acknowledgement) {
    return {
      version: 1,
      instance_id: state.instanceID,
      command_id: commandID,
      state: 'pending',
    }
  }
  const acknowledgement = parseCloudCommandAcknowledgement(row.acknowledgement)
  if (acknowledgement.status === 'expired') {
    return {
      version: 1,
      instance_id: state.instanceID,
      command_id: commandID,
      state: 'expired',
      acknowledged_at_ms: row.acknowledged_at_ms ?? null,
    }
  }
  if (acknowledgement.status === 'failed') {
    return {
      version: 1,
      instance_id: state.instanceID,
      command_id: commandID,
      state: 'failed',
      error: acknowledgement.error,
      acknowledged_at_ms: row.acknowledged_at_ms ?? null,
    }
  }
  return {
    version: 1,
    instance_id: state.instanceID,
    command_id: commandID,
    state: 'acked-applied',
    ...(acknowledgement.result
      ? {
          result: decryptCloudCommandResult({
            envelope: acknowledgement.result,
            contentKey: command.contentKey,
          }),
        }
      : {}),
    acknowledged_at_ms: row.acknowledged_at_ms ?? null,
  }
}

function requireCapabilities(state: FleetInterfaceState) {
  if (!state.capabilities || state.phase !== 'serving') {
    throw new FleetContractError('writer_unavailable', 'capability authority is not serving', 503)
  }
  return state.capabilities
}

async function openCapabilityBridge(
  capabilities: FleetCapabilityRuntime,
  input: CapabilityOpenRequest,
  bridges: Map<string, BridgeEntry>,
  now: () => number,
  idleTimeoutMs: number,
) {
  const abort = new AbortController()
  const target = capabilityTarget(input.target, true)
  try {
    const route = await capabilities.connect(target, { purpose: input.kind }, abort.signal)
    const upstream = route.client.openSessionSocketFromCarrier(
      route.carrierOrigin,
      `/api/sessions/${encodeURIComponent(target.sessionID!)}/${input.kind === 'conversation' ? 'timeline' : 'terminal'}`,
    )
    await sessionSocketReady(upstream, input.deadline_ms, now)
    const token = randomBytes(24).toString('base64url')
    const bridge: BridgeEntry = {
      token,
      upstream,
      expiresAtMs: Math.min(route.client.expiresAtMs, now() + BRIDGE_TOKEN_LIFETIME_MS),
      streamExpiresAtMs: route.client.expiresAtMs,
      idleTimeoutMs,
      attached: false,
      closed: false,
    }
    bridge.timer = setTimeout(() => {
      bridges.delete(token)
      closeBridge(bridge, 1008, 'capability bridge token expired')
    }, Math.max(0, bridge.expiresAtMs - now()))
    bridges.set(token, bridge)
    return { bridge, route }
  } catch (error) {
    abort.abort(error)
    if (error instanceof FleetContractError) throw error
    throw new FleetContractError(
      'route_unavailable',
      error instanceof Error ? error.message : 'verified capability route is unavailable',
      502,
    )
  }
}

async function fetchCapabilityBody(
  capabilities: FleetCapabilityRuntime,
  input: CapabilityFetchRequest,
  now: () => number,
) {
  const abort = new AbortController()
  const mapped = mapFetchRequest(input)
  const launch = input.kind === 'launch_lookup' || input.kind === 'launch_settle'
  if (launch && !input.caller_authority) {
    throw badRequest('launch operations require caller authority')
  }
  if (input.caller_authority && mapped.intent.purpose !== 'session-read' && !launch) {
    throw badRequest('caller authority requires a session content read or launch operation')
  }
  let route: FleetCapabilityRoute
  try {
    route = await capabilities.connect(mapped.target, mapped.intent, abort.signal)
  } catch (error) {
    abort.abort(error)
    throw new FleetContractError(
      'route_unavailable',
      error instanceof Error ? error.message : 'verified capability route is unavailable',
      502,
    )
  }
  let status = 0
  let contentType = 'application/octet-stream'
  let location = ''
  let kept = 0
  let total = 0
  const chunks: Uint8Array[] = []
  const payload = mapped.upload ? attachmentMultipart({ ...mapped.upload, randomBytes }) : mapped.json
  try {
    await route.client.stream(
      payload ? 'POST' : 'GET',
      mapped.path,
      mapped.query,
      payload?.body ?? new Uint8Array(),
      payload?.contentType ?? '',
      {
        onPrelude(prelude) {
          status = prelude.status
          contentType = prelude.headers['content-type'] ?? contentType
          location = prelude.headers['location'] ?? ''
        },
        onChunk(chunk) {
          total += chunk.byteLength
          if (kept >= input.max_bytes) return
          const accepted = chunk.slice(0, input.max_bytes - kept)
          chunks.push(accepted)
          kept += accepted.byteLength
        },
      },
      input.caller_authority,
    )
  } catch (error) {
    abort.abort(error)
    throw new FleetContractError(
      'route_unavailable',
      error instanceof Error ? error.message : 'capability fetch failed',
      502,
    )
  }
  const droppedBytes = Math.max(0, total - kept)
  if (droppedBytes > 0 && !input.allow_truncated) {
    throw new FleetContractError(
      'bounds_exceeded',
      `capability fetch body exceeds ${input.max_bytes} bytes`,
      413,
      { max_bytes: input.max_bytes, body_bytes: total },
    )
  }
  if (now() >= input.deadline_ms) {
    throw new FleetContractError('deadline_exceeded', 'fleet interface deadline elapsed in sidecar', 504, {
      side: 'sidecar',
    })
  }
  return {
    route,
    status,
    contentType,
    location,
    body: concatBytes(chunks, kept),
    truncated: droppedBytes > 0,
    droppedBytes,
  }
}

function mapFetchRequest(input: CapabilityFetchRequest): {
  target: FleetCapabilityTarget
  intent: CapabilityRequestIntent
  path: string
  query: string
  upload?: AttachmentUpload
  json?: { body: Uint8Array; contentType: 'application/json' }
} {
  const args = input.args
  const sessionTarget = () => capabilityTarget(input.target, true)
  const machineTarget = () => capabilityTarget(input.target, false)
  switch (input.kind) {
    case 'attachment_upload': {
      // a participant daemon has no federation link to another participant,
      // so it stages a composer attachment on the owner through this lane.
      const sessionID = requiredID(args, 'session_id')
      const mimeType = requiredString(args, 'mime_type', 128)
      const bytes = Buffer.from(requiredString(args, 'bytes_b64', ATTACHMENT_UPLOAD_MAX_B64), 'base64')
      const chunk = args.chunk === undefined ? undefined : requiredString(args, 'chunk', 64)
      // an absent or empty name goes through as an empty filename, which the
      // owner normalizes to no name exactly as it does for a local upload
      const name = args.name ?? ''
      if (typeof name !== 'string' || name.length > 512) throw badRequest('invalid capability fetch name')
      return {
        target: machineTarget(),
        intent: { purpose: 'attachment-upload' as const },
        path: '/api/attachments',
        query: queryOf(args, ['chunk'], ['session_id', 'name', 'mime_type', 'bytes_b64']),
        upload: { sessionID, name, mimeType, bytes, chunk },
      }
    }
    case 'drift':
      return {
        target: machineTarget(),
        intent: { purpose: 'fleet-read' as const },
        path: '/api/fleet/drift',
        query: queryOf(args, ['path_limit', 'refresh']),
      }
    case 'launch_lookup': {
      assertExactArgs(args, ['launch_token'])
      const token = requiredLaunchToken(args)
      return {
        target: machineTarget(),
        intent: { purpose: 'fleet-read' as const },
        path: '/api/fleet/launch-lookup',
        query: queryOf(args, ['launch_token']),
      }
    }
    case 'launch_settle': {
      // settling writes an abandoned receipt for a missing attempt, so it
      // posts under its own purpose instead of borrowing the fleet read.
      assertExactArgs(args, ['launch_token'])
      const token = requiredLaunchToken(args)
      return {
        target: machineTarget(),
        intent: { purpose: 'launch-settle' as const },
        path: '/api/fleet/launch-settle',
        query: '',
        json: { body: new TextEncoder().encode(JSON.stringify({ launch_token: token })), contentType: 'application/json' },
      }
    }
    case 'machine_search': {
      assertExactArgs(args, ['request'])
      const request = recordObject(JSON.parse(requiredString(args, 'request', 16_384)), 'search request')
      return {
        target: machineTarget(),
        intent: { purpose: 'fleet-search' as const },
        path: '/api/fleet/search',
        query: '',
        json: { body: new TextEncoder().encode(JSON.stringify(request)), contentType: 'application/json' },
      }
    }
    case 'machine_usage': {
      assertExactArgs(args, ['cutoff_ms', 'before_ms'])
      const { cutoff_ms: cutoff, before_ms: before } = args
      if (typeof cutoff !== 'number' || !integerInRange(cutoff, 0, Number.MAX_SAFE_INTEGER)) {
        throw badRequest('invalid usage cutoff_ms')
      }
      if (before !== undefined
        && (typeof before !== 'number' || !integerInRange(before, cutoff + 1, Number.MAX_SAFE_INTEGER))) {
        throw badRequest('invalid usage before_ms')
      }
      return {
        target: machineTarget(),
        intent: { purpose: 'fleet-read' as const },
        path: '/api/fleet/usage',
        query: queryOf(args, ['cutoff_ms', 'before_ms']),
      }
    }
    case 'spawn_preview': {
      // the full original actor and selector plan travel in the signed body;
      // the target retains public-option and forbidden launch-field checks.
      assertExactArgs(args, ['plan', 'automated'])
      const plan = recordObject(JSON.parse(requiredString(args, 'plan', 16_384)), 'spawn preview plan')
      const automated = args.automated ?? false
      if (typeof automated !== 'boolean') throw badRequest('invalid capability fetch automated')
      return {
        target: machineTarget(),
        intent: { purpose: 'spawn-preview' as const },
        path: '/api/fleet/spawn-preview',
        query: '',
        json: { body: new TextEncoder().encode(JSON.stringify({ plan, automated })), contentType: 'application/json' },
      }
    }
    case 'session_transcript':
      return sessionFetch(
        sessionTarget(),
        'transcript',
        queryOf(args, ['since', 'raw', 'tail', 'stderr_since']),
      )
    case 'session_transcript_detail':
      return sessionFetch(
        sessionTarget(),
        'transcript-detail',
        queryOf(args, ['source_first_seq', 'source_last_seq', 'max_bytes']),
      )
    case 'session_conversation_export':
      return sessionFetch(sessionTarget(), 'export', queryOf(args, ['format']))
    case 'session_terminal':
      return sessionFetch(sessionTarget(), 'terminal', '')
    case 'session_turns':
      return sessionFetch(
        sessionTarget(),
        'turns',
        queryOf(args, ['last', 'offset', 'limit', 'since_ms', 'user_messages_only']),
      )
    case 'session_output':
      return sessionFetch(sessionTarget(), 'output', queryOf(args, ['call_id', 'seen']))
    case 'session_changes':
      return sessionFetch(sessionTarget(), 'changes', queryOf(args, []))
    case 'session_secret':
      assertExactArgs(args, ['id'])
      return sessionFetch(sessionTarget(), `secrets/${encodeURIComponent(requiredID(args, 'id'))}`, '')
    case 'session_timeline':
      return sessionFetch(sessionTarget(), 'timeline', queryOf(args, ['since_seq', 'limit', 'aux_cursor']))
    case 'session_context':
      return sessionFetch(
        sessionTarget(),
        'context',
        queryOf(args, ['tail_lines', 'since_seq', 'chunk_limit']),
      )
    case 'session_diff':
      return sessionFetch(sessionTarget(), 'diff', queryOf(args, ['scope', 'turn_id', 'patches', 'path']))
    case 'session_git':
      return sessionFetch(sessionTarget(), 'git', queryOf(args, ['limit']))
    case 'session_source':
      return sessionFetch(
        sessionTarget(),
        'source',
        queryOf(args, ['kind', 'chunk', 'from', 'to', 'from_seq', 'to_seq']),
      )
    case 'commit_diff': {
      const resourceID = requiredID(args, 'resource_id')
      assertExactArgs(args, ['resource_id', 'project_id'])
      return resourceFetch(
        machineTarget(),
        'commit',
        resourceID,
        `/api/commits/${encodeURIComponent(resourceID)}/diff`,
        queryOf(args, ['project_id'], ['resource_id']),
      )
    }
    case 'worktree_diff': {
      const resourceID = requiredID(args, 'resource_id')
      assertExactArgs(args, ['resource_id', 'scope', 'patches', 'path'])
      return resourceFetch(
        machineTarget(),
        'worktree',
        resourceID,
        `/api/worktrees/${encodeURIComponent(resourceID)}/diff`,
        queryOf(args, ['scope', 'patches', 'path'], ['resource_id']),
      )
    }
    case 'worktree_git': {
      const resourceID = requiredID(args, 'resource_id')
      if (args.review === true) {
        assertExactArgs(args, ['resource_id', 'review', 'forge'])
        return resourceFetch(
          machineTarget(),
          'worktree',
          resourceID,
          `/api/worktrees/${encodeURIComponent(resourceID)}/git/review`,
          queryOf(args, ['forge'], ['resource_id', 'review']),
        )
      }
      assertExactArgs(args, ['resource_id', 'limit', 'remote'])
      return resourceFetch(
        machineTarget(),
        'worktree',
        resourceID,
        `/api/worktrees/${encodeURIComponent(resourceID)}/git`,
        queryOf(args, ['limit', 'remote'], ['resource_id']),
      )
    }
    case 'share': {
      const resourceID = requiredID(args, 'resource_id')
      assertExactArgs(args, ['resource_id', 'mode', 'path'])
      const base = `/api/share/item/${encodeURIComponent(resourceID)}`
      const path = args.path === undefined ? '' : requiredString(args, 'path', 8_192)
      if (args.mode === 'browse') {
        const query = new URLSearchParams({ format: 'json' })
        if (path) query.set('path', path)
        return resourceFetch(machineTarget(), 'share', resourceID, `${base}/browse`, query.toString())
      }
      if (args.mode === 'preview') {
        const query = path ? new URLSearchParams({ path }).toString() : ''
        return resourceFetch(machineTarget(), 'share', resourceID, `${base}/preview`, query)
      }
      if (args.mode !== 'view') throw badRequest('invalid capability fetch mode')
      return resourceFetch(
        machineTarget(),
        'share',
        resourceID,
        path ? `${base}/view/${encodedWorkspacePath(path)}` : `${base}/view`,
      )
    }
    case 'project_share': {
      const resourceID = requiredID(args, 'resource_id')
      assertExactArgs(args, ['resource_id', 'path'])
      return resourceFetch(
        machineTarget(),
        'project-share',
        resourceID,
        `/api/share/workspace/${encodeURIComponent(resourceID)}`,
        queryOf(args, ['path'], ['resource_id']),
      )
    }
    case 'workspace_file': {
      const projectID = requiredID(args, 'project_id')
      const path = requiredString(args, 'path', 8_192)
      return {
        target: machineTarget(),
        intent: { purpose: 'workspace-file', project_id: projectID, path },
        path: `/api/share/view/${encodedWorkspacePath(path)}`,
        query: queryOf(args, ['project_id', 'content', 'worktree_id', 'preview'], ['path']),
      }
    }
  }
}

type AttachmentUpload = {
  sessionID: string
  name: string
  mimeType: string
  bytes: Uint8Array
  chunk?: string
}

function sessionFetch(target: FleetCapabilityTarget, suffix: string, query: string) {
  return {
    target,
    intent: { purpose: 'session-read' } as const,
    path: `/api/sessions/${encodeURIComponent(target.sessionID!)}/${suffix}`,
    query,
  }
}

function resourceFetch(
  target: FleetCapabilityTarget,
  resourceKind: 'commit' | 'project-share' | 'share' | 'worktree',
  resourceID: string,
  path: string,
  query = '',
) {
  return {
    target,
    intent: { purpose: 'resource-read' as const, resource_kind: resourceKind, resource_id: resourceID },
    path,
    query,
  }
}

function capabilityTarget(value: CapabilityTarget, requireSession: boolean): FleetCapabilityTarget {
  if (
    typeof value.machine_id !== 'string' ||
    !/^[A-Za-z0-9._:-]{1,128}$/.test(value.machine_id) ||
    (value.session_id !== undefined &&
      (typeof value.session_id !== 'string' || !/^[A-Za-z0-9._:-]{1,256}$/.test(value.session_id))) ||
    requireSession !== (value.session_id !== undefined)
  ) {
    throw badRequest('invalid capability target')
  }
  return { machineID: value.machine_id, sessionID: value.session_id ?? null }
}

function sessionSocketReady(
  socket: ReturnType<FleetCapabilityRoute['client']['openSessionSocket']>,
  deadlineMs: number,
  now: () => number,
) {
  return new Promise<void>((resolve, reject) => {
    let settled = false
    const finish = (error?: unknown) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      if (error) {
        socket.close(1011, 'capability bridge establishment failed')
        reject(error)
      } else {
        resolve()
      }
    }
    const timer = setTimeout(
      () => finish(new Error('capability session establishment deadline elapsed')),
      Math.max(0, deadlineMs - now()),
    )
    socket.onopen = () => finish()
    socket.onerror = (error) => finish(error)
    socket.onclose = (event) =>
      finish(new Error(`capability session closed during establishment (${event.code})`))
  })
}

function resetBridgeIdle(bridge: BridgeEntry) {
  if (bridge.timer) clearTimeout(bridge.timer)
  bridge.timer = setTimeout(
    () => closeBridge(bridge, 1008, 'capability bridge idle timeout'),
    bridge.idleTimeoutMs,
  )
}

function closeBridge(bridge: BridgeEntry, code: number, reason: string) {
  if (bridge.closed) return
  bridge.closed = true
  if (bridge.timer) clearTimeout(bridge.timer)
  bridge.timer = undefined
  if (bridge.heartbeatTimer) clearInterval(bridge.heartbeatTimer)
  bridge.heartbeatTimer = undefined
  try {
    bridge.upstream.close(code, reason)
  } catch {}
  try {
    bridge.local?.close(code, reason)
  } catch {}
}

function bridgeToken(pathname: string) {
  const match = pathname.match(/^\/bridge\/([A-Za-z0-9_-]{32})$/)
  return match?.[1]
}

function requiredID(args: Record<string, unknown>, key: string) {
  const value = requiredString(args, key, 256)
  if (!/^[A-Za-z0-9._:-]+$/.test(value)) throw badRequest(`invalid capability fetch ${key}`)
  return value
}

function requiredLaunchToken(args: Record<string, unknown>) {
  const token = requiredString(args, 'launch_token', 128)
  if (!/^lt-[a-zA-Z0-9_-]{1,125}$/.test(token)) throw badRequest('invalid launch token')
  return token
}

function requiredString(args: Record<string, unknown>, key: string, max: number) {
  const value = args[key]
  if (typeof value !== 'string' || !value || value.length > max) {
    throw badRequest(`invalid capability fetch ${key}`)
  }
  return value
}

function assertExactArgs(args: Record<string, unknown>, allowed: readonly string[]) {
  if (Object.keys(args).some((key) => !allowed.includes(key))) {
    throw badRequest('capability fetch args contain unknown fields')
  }
}

function queryOf(
  args: Record<string, unknown>,
  allowed: readonly string[],
  ignored: readonly string[] = [],
) {
  assertExactArgs(args, [...allowed, ...ignored])
  const query = new URLSearchParams()
  for (const key of allowed) {
    const value = args[key]
    if (value === undefined || value === null) continue
    if (typeof value !== 'string' && typeof value !== 'number' && typeof value !== 'boolean') {
      throw badRequest(`invalid capability fetch arg ${key}`)
    }
    query.set(key, String(value))
  }
  const encoded = query.toString()
  return encoded ? `?${encoded}` : ''
}

function concatBytes(chunks: readonly Uint8Array[], length: number) {
  const body = new Uint8Array(length)
  let offset = 0
  for (const chunk of chunks) {
    body.set(chunk, offset)
    offset += chunk.byteLength
  }
  return body
}

async function beforeDeadline<T>(deadlineMs: number, now: () => number, operation: Promise<T>) {
  const remaining = deadlineMs - now()
  if (remaining <= 0) {
    throw new FleetContractError('deadline_exceeded', 'fleet interface deadline elapsed in sidecar', 504, {
      side: 'sidecar',
    })
  }
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await Promise.race([
      operation,
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () =>
            reject(
              new FleetContractError(
                'deadline_exceeded',
                'fleet interface deadline elapsed in sidecar',
                504,
                { side: 'sidecar' },
              ),
            ),
          remaining,
        )
      }),
    ])
  } finally {
    if (timer) clearTimeout(timer)
  }
}

export function projectionCompleteness(
  membership: FleetMembership,
  rows: Pick<FleetProjectionRows, 'routes' | 'cursors'>,
  nowMs: number,
): readonly FleetCompleteness[] {
  const routeByMachine = new Map(rows.routes.map((row) => [row.machine_id, row]))
  const cursorByMachine = new Map(rows.cursors.map((row) => [row.source_id, row]))
  const expectedMachineIDs = [...new Set(membership.expectedMachineIDs)]
    .sort()
    .slice(0, FLEET_INTERFACE_MAX_MACHINES)
  const expectedMachineIDSet = new Set(expectedMachineIDs)
  const completenessFor = (machineID: string, expected: boolean): FleetCompleteness => {
    const route = routeByMachine.get(machineID)
    const cursor = cursorByMachine.get(machineID)
    const interval = route?.interval_ms ?? null
    const age = route ? Math.max(0, nowMs - route.updated_at_ms) : null
    const fresh = route && interval !== null && age !== null && age <= interval * 2
      && nowMs <= route.online_until_ms
    // a route stays reachable while replication is paused. only a cursor in
    // the observed generation that covers its head certifies the cached rows.
    const caughtUp = route?.source_head_seq != null && route.source_sequence_epoch != null
      && cursor?.sequence_epoch === route.source_sequence_epoch
      && cursor.through_seq >= route.source_head_seq
    return {
      machine_id: machineID,
      expected,
      // an active route absent from signed membership is a roster mismatch,
      // even when its cursor happens to cover the published source head.
      state: !expected
        ? 'stale'
        : !route && !cursor
          ? 'missing'
          : cursor && fresh && caughtUp
            ? 'complete'
            : 'stale',
      cursor: {
        present: Boolean(cursor),
        acked_seq: cursor?.through_seq ?? null,
        // only a covered source observation timestamps this cursor.
        observed_at_ms: caughtUp ? route?.updated_at_ms ?? null : null,
      },
      route: {
        present: Boolean(route),
        observed_at_ms: route?.updated_at_ms ?? null,
        age_ms: age,
        interval_ms: interval,
      },
    } satisfies FleetCompleteness
  }
  const unexpectedMachineIDs = [...routeByMachine.values()]
    .filter((route) => {
      const age = Math.max(0, nowMs - route.updated_at_ms)
      return (
        !expectedMachineIDSet.has(route.machine_id) &&
        route.interval_ms > 0 &&
        age <= route.interval_ms * 2 &&
        nowMs <= route.online_until_ms
      )
    })
    .map((route) => route.machine_id)
    .sort()
    .slice(0, FLEET_INTERFACE_MAX_MACHINES)
  return [
    ...expectedMachineIDs.map((machineID) => completenessFor(machineID, true)),
    ...unexpectedMachineIDs.map((machineID) => completenessFor(machineID, false)),
  ]
}

export function cloudLeaseLiveness(
  route: CloudMachineRouteRow | undefined,
  nowMs: number,
  projectionComplete: boolean,
) {
  const interval = route?.interval_ms ?? null
  const observed = route?.updated_at_ms ?? null
  const age = observed === null ? null : Math.max(0, nowMs - observed)
  let state: FleetLivenessState = 'expired'
  if (route && interval && age !== null) {
    if (nowMs > route.online_until_ms || age > interval * 12) state = 'expired'
    else if (age > interval * 2 || !projectionComplete) state = 'stale'
    else state = 'fresh'
  }
  return {
    source: 'cloud_lease' as const,
    state,
    observed_at_ms: observed,
    age_ms: age,
    interval_ms: interval,
    projection_complete: projectionComplete,
  }
}

function statusResponse(state: FleetInterfaceState, nowMs: number) {
  const completeness = projectionCompleteness(state.membership, state.rows, nowMs)
  return {
    version: 1,
    instance_id: state.instanceID,
    phase: state.phase,
    enrollment: {
      state: state.enrollment.state,
      machine_id: state.enrollment.machineID,
      current_epoch: state.enrollment.currentEpoch,
    },
    zero: {
      connected: state.zero.connected,
      last_server_contact_ms: state.zero.lastServerContactMs,
    },
    outbox: { acked_seq: state.ackedSeq },
    membership: {
      source: 'signed_fleet_membership',
      expected_machine_ids: [...state.membership.expectedMachineIDs],
      observed_at_ms: state.membership.observedAtMs,
    },
    projection: {
      complete: completeness.every((row) => row.expected && row.state === 'complete'),
      machines: completeness,
    },
  }
}

function snapshotResponse(
  state: FleetInterfaceState, input: SnapshotRequest, nowMs: number,
  accounts: readonly FleetAccountRow[] = [],
) {
  const accountsByMachine = new Map(accounts.map((row) => [row.machine_id, row]))
  const completeness = projectionCompleteness(state.membership, state.rows, nowMs)
  const selfMachineID = state.enrollment.machineID
  const selectedMachineIDs = new Set(
    input.machines?.length ? input.machines : completeness.map((row) => row.machine_id),
  )
  if (!input.include_self && selfMachineID) selectedMachineIDs.delete(selfMachineID)
  const selectedCompleteness = completeness.filter((row) => selectedMachineIDs.has(row.machine_id))
  const routeByMachine = new Map(state.rows.routes.map((row) => [row.machine_id, row]))
  const machineByID = new Map(state.rows.machines.map((row) => [row.machine_id, row]))
  const offset = parseCursor(input.sessions.cursor)
  const messageLimit = input.metadata?.messages_per_session ?? 0
  const messagesBySession = messageLimit > 0 ? groupBy(state.rows.messages, (row) => row.session_id) : undefined
  const sessionID = input.sessions.session_id
  const sessionsByMachine = groupBy(
    sessionID === undefined ? state.rows.sessions : state.rows.sessions.filter((row) => row.id === sessionID),
    (row) => row.machine_id ?? '',
  )
  const projects = sessionID === undefined ? state.rows.projects : []
  const projectsByMachine = groupBy(projects, (row) => row.machine_id ?? '')
  const projectOwners = new Map(projects.map((row) => [row.project_id, row.machine_id]))
  const worktreesByMachine = groupBy(
    sessionID === undefined ? state.rows.worktrees : [],
    (row) => row.machine_id || projectOwners.get(row.project_id) || '',
  )
  let truncated = false
  const machines = selectedCompleteness.map((projection) => {
    const includeInventory = projection.expected && sessionID === undefined
    const allSessions = projection.expected ? sessionsByMachine.get(projection.machine_id) ?? [] : []
    if (sessionID === undefined && input.sessions.limit_per_machine > 0) {
      allSessions.sort((left, right) => (right.last_state_change_ms ?? 0) - (left.last_state_change_ms ?? 0))
    }
    if (allSessions.length > offset + input.sessions.limit_per_machine) truncated = true
    const sessions = allSessions.slice(offset, offset + input.sessions.limit_per_machine).map((row) => ({
      row,
      liveness: cloudLeaseLiveness(routeByMachine.get(projection.machine_id), nowMs, projection.state === 'complete'),
      messages: newest(messagesBySession?.get(row.id) ?? [], messageLimit, (item) => item.seq),
    }))
    const machine = projection.expected ? machineByID.get(projection.machine_id) : undefined
    const inventory = accountsByMachine.get(projection.machine_id)
    const route = routeByMachine.get(projection.machine_id)
    const restarting = route?.daemon_state === 'restarting' && nowMs <= route.online_until_ms
      && nowMs - route.updated_at_ms <= route.interval_ms * 2
    return {
      completeness: projection,
      machine: machine
        ? {
            ...machine,
            daemon_restarting: restarting,
            ...(inventory
              ? { account_providers: inventory.providers, harness_versions: inventory.harness_versions }
              : {}),
          }
        : restarting ? { machine_id: projection.machine_id, daemon_restarting: true } : null,
      sessions,
      projects: includeInventory ? projectsByMachine.get(projection.machine_id) ?? [] : [],
      worktrees: includeInventory ? worktreesByMachine.get(projection.machine_id) ?? [] : [],
    }
  })
  if (truncated && !input.allow_truncated) {
    throw new FleetContractError('bounds_exceeded', 'fleet snapshot exceeds the requested session bound', 413)
  }
  return {
    version: 1,
    instance_id: state.instanceID,
    complete: selectedCompleteness.every((row) => row.state === 'complete'),
    membership_source: 'signed_fleet_membership',
    truncated,
    next_cursor: truncated ? String(offset + input.sessions.limit_per_machine) : null,
    machines,
  }
}

function snapshotPageResponse(
  state: FleetInterfaceState,
  input: SnapshotRequest,
  nowMs: number,
  snapshots: Map<string, SnapshotStream>,
  accounts?: readonly FleetAccountRow[],
) {
  for (const [token, stream] of snapshots) {
    if (stream.expiresAtMs <= nowMs) {
      clearTimeout(stream.expiryTimer)
      snapshots.delete(token)
    }
  }
  const { continuation, ...originalInput } = input
  const signature = JSON.stringify(originalInput)
  let stream: SnapshotStream
  if (continuation) {
    const retained = snapshots.get(continuation)
    if (!retained || retained.signature !== signature) {
      throw badRequest('invalid, expired or mismatched fleet snapshot continuation')
    }
    stream = retained
  } else {
    stream = {
      snapshot: snapshotResponse(state, input, nowMs, accounts), signature,
      expiresAtMs: Math.min(input.deadline_ms, nowMs + 15_000),
      machine: 0, collection: 0, row: 0,
    }
  }
  const nextToken = randomBytes(16).toString('hex')
  const page: SnapshotData & { continuation: string | null } = {
    ...stream.snapshot,
    continuation: nextToken,
    machines: stream.snapshot.machines.map((machine) => ({
      ...machine, sessions: [], projects: [], worktrees: [],
    })),
  }
  let bytes = Buffer.byteLength(JSON.stringify(page))
  if (bytes > FLEET_INTERFACE_MAX_JSON_BYTES) {
    throw new FleetContractError('bounds_exceeded', 'fleet snapshot headers exceed 4 MiB', 413)
  }
  const keys = ['sessions', 'projects', 'worktrees'] as const
  let { machine, collection, row } = stream
  let added = 0
  while (machine < page.machines.length) {
    if (collection === keys.length) {
      machine += 1
      collection = 0
      row = 0
      continue
    }
    const key = keys[collection]!
    const source = stream.snapshot.machines[machine]![key]
    if (row === source.length) {
      collection += 1
      row = 0
      continue
    }
    const target = page.machines[machine]![key] as unknown[]
    const item = source[row]!
    const itemBytes = Buffer.byteLength(JSON.stringify(item)) + (target.length ? 1 : 0)
    if (bytes + itemBytes > FLEET_INTERFACE_MAX_JSON_BYTES) {
      if (!added) {
        throw new FleetContractError('bounds_exceeded', 'fleet snapshot row exceeds 4 MiB', 413)
      }
      break
    }
    target.push(item)
    bytes += itemBytes
    row += 1
    added += 1
  }
  if (machine === page.machines.length) {
    page.continuation = null
  } else {
    if (!continuation && snapshots.size >= 8) {
      throw new FleetContractError('bounds_exceeded', 'fleet snapshot continuation capacity is full', 413)
    }
    const retained: SnapshotStream = { ...stream, machine, collection, row }
    retained.expiryTimer = setTimeout(() => snapshots.delete(nextToken), stream.expiresAtMs - nowMs)
    snapshots.set(nextToken, retained)
  }
  if (continuation) {
    clearTimeout(stream.expiryTimer)
    snapshots.delete(continuation)
  }
  return boundedJSONResponse(page)
}

function resolveResponse(state: FleetInterfaceState, input: ResolveRequest, nowMs: number) {
  const candidates = state.rows.sessions.filter((row) => !input.machine_id || row.machine_id === input.machine_id)
  const exactID = candidates.filter((row) => row.id === input.ref)
  const exactSlug = candidates.filter((row) => row.slug === input.ref)
  const pool = exactID.length
    ? exactID
    : exactSlug.length
      ? exactSlug
      : candidates.filter((row) => row.slug?.startsWith(input.ref) || row.id.startsWith(input.ref))
  const matches = pool.map((row) => ({
    machine_id: row.machine_id ?? '',
    session_id: row.id,
    slug: row.slug ?? null,
    matched_by: row.id === input.ref ? 'id' : row.slug === input.ref ? 'slug' : 'prefix',
  }))
  const projection = projectionData(state, nowMs)
  return {
    version: 1,
    instance_id: state.instanceID,
    matches,
    projection: {
      complete: projection.projection_complete,
      missing_machine_ids: projection.missing_machine_ids,
    },
  }
}

function parseStatusRequest(value: unknown, nowMs: number) {
  const body = exactObject(value, ['version', 'deadline_ms'])
  if (body.version !== 1) throw badRequest('unsupported fleet interface version')
  assertDeadline(body.deadline_ms, nowMs)
  return { deadline_ms: body.deadline_ms }
}

function parseSnapshotRequest(value: unknown, nowMs: number): SnapshotRequest {
  const body = exactObject(value, [
    'version',
    'deadline_ms',
    'sessions',
    'include_self',
    'machines',
    'allow_truncated',
    'metadata',
    'continuation',
  ])
  if (body.version !== 1 || typeof body.include_self !== 'boolean') {
    throw badRequest('invalid fleet snapshot request')
  }
  assertDeadline(body.deadline_ms, nowMs)
  if (body.continuation !== undefined && (
    typeof body.continuation !== 'string' || !/^[a-f0-9]{32}$/.test(body.continuation)
  )) {
    throw badRequest('invalid fleet snapshot continuation')
  }
  const sessions = exactObject(body.sessions, ['limit_per_machine', 'cursor', 'session_id'])
  if (
    typeof sessions.limit_per_machine !== 'number' ||
    !Number.isSafeInteger(sessions.limit_per_machine) ||
    sessions.limit_per_machine < 0 ||
    sessions.limit_per_machine > FLEET_INTERFACE_MAX_SESSIONS_PER_MACHINE ||
    (sessions.cursor !== undefined && typeof sessions.cursor !== 'string')
  ) {
    throw badRequest('invalid fleet snapshot session bound')
  }
  const sessionID = sessions.session_id
  if (sessionID !== undefined && (
    typeof sessionID !== 'string' || sessionID.length === 0 || sessionID.length > 128 ||
    sessions.limit_per_machine !== 1 || sessions.cursor !== undefined
  )) {
    throw badRequest('invalid exact fleet session bound')
  }
  if (
    body.machines !== undefined &&
    (!Array.isArray(body.machines) ||
      body.machines.length > FLEET_INTERFACE_MAX_MACHINES ||
      body.machines.some((value) => typeof value !== 'string'))
  ) {
    throw badRequest('invalid fleet snapshot machine filter')
  }
  if (body.allow_truncated !== undefined && typeof body.allow_truncated !== 'boolean') {
    throw badRequest('invalid fleet snapshot truncation policy')
  }
  let metadata: SnapshotRequest['metadata']
  if (body.metadata !== undefined) {
    const value = exactObject(body.metadata, ['messages_per_session', 'accounts', 'project_git_overview_repo_ids'])
    if (!integerInRange(value.messages_per_session, 0, 200) ||
      (value.accounts !== undefined && typeof value.accounts !== 'boolean')) {
      throw badRequest('invalid fleet snapshot metadata bound')
    }
    const repoIDs = value.project_git_overview_repo_ids
    if (repoIDs !== undefined && (
      !Array.isArray(repoIDs) || repoIDs.length === 0 || repoIDs.length > 200 ||
      repoIDs.some((id) => typeof id !== 'string' || !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(id)) ||
      body.include_self || sessions.limit_per_machine !== 0 || body.continuation !== undefined
    )) {
      throw badRequest('invalid fleet snapshot git overview bound')
    }
    metadata = {
      messages_per_session: value.messages_per_session as number,
      ...(repoIDs === undefined ? {} : { project_git_overview_repo_ids: repoIDs as string[] }),
      ...(value.accounts === true ? { accounts: true } : {}),
    }
  }
  return {
    version: 1,
    deadline_ms: body.deadline_ms as number,
    ...(body.continuation === undefined ? {} : { continuation: body.continuation as string }),
    sessions: {
      limit_per_machine: sessions.limit_per_machine as number,
      ...(sessions.cursor === undefined ? {} : { cursor: sessions.cursor }),
      ...(sessionID === undefined ? {} : { session_id: sessionID }),
    },
    include_self: body.include_self,
    ...(body.machines === undefined ? {} : { machines: body.machines as string[] }),
    ...(body.allow_truncated === undefined ? {} : { allow_truncated: body.allow_truncated }),
    ...(metadata ? { metadata } : {}),
  }
}

function parseResolveRequest(value: unknown, nowMs: number): ResolveRequest {
  const body = exactObject(value, ['version', 'deadline_ms', 'ref', 'machine_id'])
  if (
    body.version !== 1 ||
    typeof body.ref !== 'string' ||
    !body.ref.trim() ||
    body.ref.length > 256 ||
    (body.machine_id !== undefined && typeof body.machine_id !== 'string')
  ) {
    throw badRequest('invalid fleet resolve request')
  }
  assertDeadline(body.deadline_ms, nowMs)
  return {
    version: 1,
    deadline_ms: body.deadline_ms as number,
    ref: body.ref,
    ...(body.machine_id === undefined ? {} : { machine_id: body.machine_id }),
  }
}

function parseCommandEnqueueRequest(value: unknown, nowMs: number): CommandEnqueueRequest {
  const body = exactObject(value, [
    'version',
    'deadline_ms',
    'command_id',
    'machine_id',
    'session_id',
    'kind',
    'payload',
    'expires_at_ms',
  ])
  assertDeadline(body.deadline_ms, nowMs)
  const kind = body.kind as CloudCommandKind
  const sessionID = body.session_id
  if (
    body.version !== 1 ||
    !identifier(body.command_id, 256) ||
    !identifier(body.machine_id, 128) ||
    (sessionID !== undefined && !identifier(sessionID, 256)) ||
    !isCloudCommandKind(kind) ||
    cloudCommandRequiresSession(kind) !== (sessionID !== undefined) ||
    !Number.isSafeInteger(body.expires_at_ms) ||
    (body.expires_at_ms as number) <= nowMs ||
    (body.expires_at_ms as number) - nowMs > CLOUD_COMMAND_MAX_LIFETIME_MS
  ) {
    throw badRequest('invalid command enqueue request')
  }
  return {
    version: 1,
    deadline_ms: body.deadline_ms as number,
    command_id: body.command_id,
    machine_id: body.machine_id,
    ...(sessionID === undefined ? {} : { session_id: sessionID }),
    kind,
    payload: body.payload as CloudCommandJSON,
    expires_at_ms: body.expires_at_ms as number,
  }
}

function parseCommandWaitRequest(value: unknown, nowMs: number): CommandWaitRequest {
  const body = exactObject(value, ['version', 'deadline_ms', 'command_id'])
  assertDeadline(body.deadline_ms, nowMs)
  if (body.version !== 1 || !identifier(body.command_id, 256)) {
    throw badRequest('invalid command wait request')
  }
  return {
    version: 1,
    deadline_ms: body.deadline_ms as number,
    command_id: body.command_id,
  }
}

function isCloudCommandKind(value: unknown): value is CloudCommandKind {
  return [
    'respawn',
    'compact-at',
    'throttle',
    'organize',
    'detach',
    'move-to-machine',
    'pause',
    'worktree-adopt',
    'worktree-release',
    'worktree-remove',
    'worktree-authority',
    'machine-rename',
    'machine-update',
    'model-setting-save',
    'account-credential-save',
    'messenger-post',
    'agent-stop',
    'agent-start',
    'landing-check',
    'send',
    'answer',
    'command',
    'spawn',
    'stop',
    'summarize',
    'handoff',
    'session-view',
    'workflow-start',
    'workflow-status',
    'interrupt',
    'continue',
  ].includes(String(value))
}

function identifier(value: unknown, maximum: number): value is string {
  return typeof value === 'string' && value.length > 0 && value.length <= maximum && /^[A-Za-z0-9._:-]+$/.test(value)
}

function parseCapabilityOpenRequest(value: unknown, nowMs: number): CapabilityOpenRequest {
  const body = exactObject(value, ['version', 'deadline_ms', 'target', 'kind'])
  if (body.version !== 1 || (body.kind !== 'terminal' && body.kind !== 'conversation')) {
    throw badRequest('invalid capability open request')
  }
  assertDeadline(body.deadline_ms, nowMs)
  const target = parseCapabilityTarget(body.target)
  capabilityTarget(target, true)
  return {
    version: 1,
    deadline_ms: body.deadline_ms as number,
    target,
    kind: body.kind,
  }
}

function parseCapabilityFetchRequest(value: unknown, nowMs: number): CapabilityFetchRequest {
  const body = exactObject(value, [
    'version',
    'deadline_ms',
    'target',
    'kind',
    'args',
    'max_bytes',
    'allow_truncated',
    'caller_authority',
  ])
  const kinds = new Set<FleetCapabilityFetchKind>([
    'attachment_upload',
    'commit_diff',
    'drift',
    'machine_search',
    'machine_usage',
    'launch_lookup',
    'launch_settle',
    'project_share',
    'session_context',
    'session_diff',
    'session_git',
    'session_source',
    'session_terminal',
    'session_timeline',
    'session_turns',
    'session_output',
    'session_changes',
    'session_secret',
    'session_transcript_detail',
    'session_transcript',
    'session_conversation_export',
    'share',
    'spawn_preview',
    'workspace_file',
    'worktree_diff',
    'worktree_git',
  ])
  if (
    body.version !== 1 ||
    !kinds.has(body.kind as FleetCapabilityFetchKind) ||
    !integerInRange(body.max_bytes, 1, FLEET_INTERFACE_MAX_FETCH_BYTES) ||
    (body.allow_truncated !== undefined && typeof body.allow_truncated !== 'boolean') ||
    (body.caller_authority !== undefined &&
      (typeof body.caller_authority !== 'string' || body.caller_authority.length > 16_384 ||
        !/^[A-Za-z0-9_-]+$/.test(body.caller_authority)))
  ) {
    throw badRequest('invalid capability fetch request')
  }
  assertDeadline(body.deadline_ms, nowMs)
  const target = parseCapabilityTarget(body.target)
  const args = recordObject(body.args, 'capability fetch args')
  return {
    version: 1,
    deadline_ms: body.deadline_ms as number,
    target,
    kind: body.kind as FleetCapabilityFetchKind,
    ...(body.caller_authority === undefined ? {} : { caller_authority: body.caller_authority as string }),
    args,
    max_bytes: body.max_bytes as number,
    ...(body.allow_truncated === undefined ? {} : { allow_truncated: body.allow_truncated }),
  }
}

function parseCapabilityTarget(value: unknown): CapabilityTarget {
  const body = exactObject(value, ['machine_id', 'session_id'])
  return {
    machine_id: body.machine_id as string,
    ...(body.session_id === undefined ? {} : { session_id: body.session_id as string }),
  }
}

function assertDeadline(value: unknown, nowMs: number): asserts value is number {
  if (!Number.isSafeInteger(value) || (value as number) <= 0) {
    throw badRequest('invalid fleet interface deadline')
  }
  if ((value as number) <= nowMs) {
    throw new FleetContractError('deadline_exceeded', 'fleet interface deadline elapsed in sidecar', 504, {
      side: 'sidecar',
    })
  }
}

function boundedJSONResponse(value: unknown) {
  const body = JSON.stringify(value)
  if (Buffer.byteLength(body) > FLEET_INTERFACE_MAX_JSON_BYTES) {
    return contractError('bounds_exceeded', 'fleet interface response exceeds 4 MiB', 413)
  }
  return new Response(body, {
    status: 200,
    headers: { 'content-type': 'application/json' },
  })
}

function jsonResponse(value: unknown) {
  return Response.json(value)
}

function contractError(code: string, message: string, status: number, data?: unknown) {
  return Response.json(
    {
      version: 1,
      error: {
        code,
        message,
        ...(data === undefined ? {} : { data }),
      },
    },
    { status },
  )
}

class FleetContractError extends Error {
  constructor(
    readonly code: string,
    message: string,
    readonly status: number,
    readonly data?: unknown,
  ) {
    super(message)
  }
}

function badRequest(message: string) {
  return new FleetContractError('bad_request', message, 400)
}

// The contract's rule is that a target error ALWAYS carries which machines the
// projection is missing, so a miss on an incomplete view can never render as a
// bare "not found". Same field names the CLI already decodes in
// `ResolveResponse::require_one` (src/fleet.rs:604-607).
function projectionData(state: FleetInterfaceState, nowMs: number) {
  const missing = projectionCompleteness(state.membership, state.rows, nowMs)
    .filter((row) => row.state !== 'complete')
    .map((row) => row.machine_id)
  return { projection_complete: missing.length === 0, missing_machine_ids: missing }
}

function exactObject(value: unknown, allowed: readonly string[]) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw badRequest('fleet interface body must be an object')
  }
  const body = value as Record<string, unknown>
  const allowedSet = new Set(allowed)
  if (Object.keys(body).some((key) => !allowedSet.has(key))) {
    throw badRequest('fleet interface body has unknown fields')
  }
  return body
}

function recordObject(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw badRequest(`${label} must be an object`)
  }
  return value as Record<string, unknown>
}

function credentialMatches(provided: string | null, expected: string) {
  if (!provided) return false
  const left = Buffer.from(provided)
  const right = Buffer.from(expected)
  return left.length === right.length && timingSafeEqual(left, right)
}

function isLoopback(address: string) {
  return address === '127.0.0.1' || address === '::1' || address === '::ffff:127.0.0.1'
}

function parseCursor(value: string | undefined) {
  if (value === undefined) return 0
  if (!/^(0|[1-9][0-9]{0,8})$/.test(value)) throw badRequest('invalid fleet snapshot cursor')
  return Number(value)
}

function groupBy<T>(rows: readonly T[], key: (row: T) => string) {
  const grouped = new Map<string, T[]>()
  for (const row of rows) {
    const id = key(row)
    const value = grouped.get(id)
    if (value) value.push(row)
    else grouped.set(id, [row])
  }
  return grouped
}

function newest<T>(rows: readonly T[], limit: number, seq: (row: T) => number) {
  if (limit === 0) return []
  return [...rows]
    .sort((left, right) => seq(right) - seq(left))
    .slice(0, limit)
    .reverse()
}

function integerInRange(value: unknown, min: number, max: number) {
  return Number.isSafeInteger(value) && (value as number) >= min && (value as number) <= max
}
