import type { FetchRequest } from '../types'
import { createCloudCommandBodies } from './commandBodies'
import { apiErrorDetail, TeamMachineHttpError } from '../apiError'
import { requireLiveTransport } from '../frozenDemo'
import type { CloudCommandJSON } from '../encryption/commandEnvelope'
import { EnrollmentKeyring } from '../encryption/enrollmentKeyring'
import {
  cloudRouteEnvelopeEpoch,
  decryptCloudRouteOrigin,
} from '../encryption/routeEnvelope'
import { encryptionRandomBytes } from '../encryption/random'
import { zero } from '../zero/core'
import {
  cloudCommandReturnsResult,
  parseCloudCommandAcknowledgement,
  type CloudCommandKind,
} from './controlProtocol'
import { sendPinnedCloudCommand, sendPinnedCloudCommandWithResult } from './commandSend'
import {
  assembleCloudTarget,
  type AssembledCloudTarget,
} from './cloudTargetAssembly'
import {
  createBootstrapMachineRegistry,
  createCloudControlPlane,
  createMaterializedCloudControlPlaneLookup,
  type CloudControlPlane,
} from './cloudControlPlane'
import {
  registerPinnedCloudZeroResolver,
  setCloudZeroRequired,
  waitForCloudZeroMounted,
} from './cloudZeroTarget'
import type { CloudEdgeInputs } from './registerCloudEdge'
import { createPinnedCapabilityClient, type PinnedCapabilityClient } from './capabilityClient'
import type {
  CapabilityRequestIntent,
  CapabilityResourceKind,
} from './capabilityRequest'
import { nextCloudCommandID } from './commandID'
import { postCloudSessionInput } from './cloudSessionInput'
import {
  createFleetRegistryStore,
  verifySignedFleetMembership,
  type FleetRegistryPersistence,
  type SignedFleetMembershipV1,
} from './fleetRegistry'
import {
  createFleetRouteResolver,
  FleetRouteProbeStatusError,
  type FleetRouteCandidate,
  type FleetRouteConnector,
} from './fleetRouteResolver'
import { parsePinnedMachineEncryptionKey } from './machineTrust'
import {
  activeCloudBootstrapMachineID,
  activeCloudConnection,
  cloudState,
  publishTransportStatus,
  registerActiveFleetRegistry,
  requireActiveControlPlane,
} from './cloudConnectionState'

const capabilityClients = new Map<string, Promise<PinnedCapabilityClient>>()
const capabilityClientMachines = new Map<string, string>()
const machineProbeClients = new Map<string, Promise<PinnedCapabilityClient>>()
const fleetInstalls = new Map<string, Promise<void>>()
const CLOUD_COMMAND_RESULT_DEADLINE_MS = 15_000

function assertFleetRouteActive(signal: AbortSignal): void {
  if (signal.aborted) {
    throw signal.reason instanceof Error
      ? signal.reason
      : new Error('fleet route authentication was cancelled')
  }
}

function clearPublishedMachineRoute(machineID: string): void {
  if (cloudState.directRoutes.delete(machineID)) publishTransportStatus()
}

const authenticateFleetCandidate: FleetRouteConnector<string> = async ({
  candidate,
  pinnedMachineKey,
  signal,
}) => {
  assertFleetRouteActive(signal)
  const machineID = pinnedMachineKey.machine_id
  let client: PinnedCapabilityClient | undefined
  for (let attempt = 0; attempt < 2; attempt += 1) {
    assertFleetRouteActive(signal)
    let pending = machineProbeClients.get(machineID)
    if (!pending) {
      pending = createPinnedCapabilityClient({
        snapshot: activeCloudConnection(),
        controlPlane: requireActiveControlPlane(),
        machineID,
        intent: { purpose: 'machine-probe' },
        beforeMachineCommand: ensureActiveFleetInstalled,
      })
      machineProbeClients.set(machineID, pending)
    }
    try {
      client = await pending
    } catch (error) {
      if (machineProbeClients.get(machineID) === pending) machineProbeClients.delete(machineID)
      throw error
    }
    if (Date.now() < client.expiresAtMs) break
    if (machineProbeClients.get(machineID) === pending) machineProbeClients.delete(machineID)
    client = undefined
  }
  if (!client) throw new Error('fresh cloud machine probe grant is already expired')
  assertFleetRouteActive(signal)
  const response = await client.fetchFromCarrier(candidate.origin, '/api/cloud/identity', signal)
  assertFleetRouteActive(signal)
  if (response.prelude.status !== 200) {
    throw new FleetRouteProbeStatusError(response.prelude.status)
  }
  const identity = parsePinnedMachineEncryptionKey(
    JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(response.body)),
  )
  return { identity, carrier: candidate.origin }
}

const fleetRouteResolver = createFleetRouteResolver<string>({
  connectors: {
    lan: authenticateFleetCandidate,
    tailscale: authenticateFleetCandidate,
    'named-tunnel': authenticateFleetCandidate,
  },
  onRouteInvalidated: clearPublishedMachineRoute,
})

cloudState.onResetRegistry = () => {
  capabilityClients.clear()
  capabilityClientMachines.clear()
  machineProbeClients.clear()
  fleetRouteResolver.invalidateNetwork()
}

cloudState.onResetNetwork = () => {
  capabilityClients.clear()
  capabilityClientMachines.clear()
  machineProbeClients.clear()
  fleetRouteResolver.invalidateNetwork()
  fleetInstalls.clear()
}

export function activateCloudConnection(inputs: CloudEdgeInputs): AssembledCloudTarget {
  requireLiveTransport()
  if (!inputs.auth) throw new Error('encrypted cloud connection requires a device bearer')
  const snapshot = assembleCloudTarget({ ...inputs, auth: inputs.auth })
  cloudState.unregister?.()
  cloudState.active = snapshot
  cloudState.activeRegistry = createBootstrapMachineRegistry(snapshot.pinnedMachineKey)
  const connection = snapshot
  const commandBodies = createCloudCommandBodies({
    origin: snapshot.target.networkOrigin,
    authorization: () => ({ auth: snapshot.target.auth }),
  })
  cloudState.activeControlPlane = createCloudControlPlane({
    client: zero,
    hydrateCommandRow: commandBodies.hydrateRow,
    lookup: createMaterializedCloudControlPlaneLookup(zero),
    requestingDeviceID: snapshot.target.status.recipient_device_id,
    enqueue: (envelope) => ({
      server: commandBodies
        .storeCommand(envelope)
        .then((reference) => zero.mutate.cloud_command.enqueue(reference).server),
    }),
    registry: {
      requireMachinePin(machineID) {
        if (cloudState.active !== connection || !cloudState.activeRegistry) {
          throw new Error('encrypted cloud connection changed during fleet resolution')
        }
        return cloudState.activeRegistry.requireMachinePin(machineID)
      },
    },
    decryptRoute: async (lease) => {
      if (cloudState.active !== connection) {
        throw new Error('encrypted cloud connection changed during fleet resolution')
      }
      const networkID = connection.networkID
      const contentKey = await routeContentKey(connection, networkID, lease.tunnel_origin)
      return {
        tunnel_origin: decryptCloudRouteOrigin({
          networkID,
          machineID: lease.machine_id,
          contentKey,
          field: 'tunnel',
          index: 0,
          envelope: lease.tunnel_origin,
        }),
        tailscale_origins: await Promise.all(
          lease.tailscale_origins.map(async (envelope, index) =>
            decryptCloudRouteOrigin({
              networkID,
              machineID: lease.machine_id,
              contentKey: await routeContentKey(connection, networkID, envelope),
              field: 'tailscale',
              index,
              envelope,
            }),
          ),
        ),
      }
    },
  })
  cloudState.registryGeneration += 1
  capabilityClients.clear()
  capabilityClientMachines.clear()
  machineProbeClients.clear()
  cloudState.cloudSyncState = 'connecting'
  fleetRouteResolver.invalidateNetwork()
  fleetInstalls.clear()
  cloudState.activeFleetEnvelope = undefined
  cloudState.runtimeRequired = true
  setCloudZeroRequired(true)
  cloudState.unregister = registerPinnedCloudZeroResolver(async () => snapshot.target)
  publishTransportStatus()
  return snapshot
}

export async function refreshActiveFleetRegistry(
  persistence: FleetRegistryPersistence,
  options: { readonly requireFresh: boolean; readonly signal?: AbortSignal },
) {
  const cancelled = () => {
    if (options.signal?.aborted) throw new Error('fleet registry refresh was cancelled')
  }
  const connection = activeCloudConnection()
  await waitForCloudZeroMounted(connection.networkID, 15_000, options.signal)
  cancelled()
  const store = await createFleetRegistryStore({
    networkID: connection.networkID,
    bootstrapAdminPin: connection.pinnedMachineKey,
    persistence,
  })
  cancelled()
  if (store.snapshot()) registerActiveFleetRegistry(store)

  let signed: SignedFleetMembershipV1
  try {
    signed = verifySignedFleetMembership(
      await sendActiveCloudMachineCommand({
        machineID: connection.pinnedMachineKey.machine_id,
        kind: 'fleet-membership',
        payload: {},
        commandID: nextCloudCommandID(
          connection.pinnedMachineKey.machine_id,
          'fleet-membership',
        ),
      }),
      connection.adminIdentityPublicKey,
    )
    cancelled()
  } catch (error) {
    cancelled()
    if (!options.requireFresh && store.snapshot()) return store
    throw error
  }
  if (
    signed.snapshot.network_id !== connection.networkID ||
    signed.snapshot.admin_machine_id !== connection.pinnedMachineKey.machine_id
  ) {
    throw new Error('fleet membership does not match the physical cloud anchor')
  }
  cancelled()
  await store.applyAuthenticatedSnapshot(signed.snapshot, connection.pinnedMachineKey)
  cancelled()
  registerActiveFleetRegistry(store)
  cloudState.activeFleetEnvelope = signed
  fleetInstalls.clear()
  return store
}

export async function sendActiveCloudCommand(options: {
  readonly sessionID: string
  readonly kind: CloudCommandKind
  readonly payload: CloudCommandJSON
  readonly commandID: string
}) {
  const snapshot = activeCloudConnection()
  const controlPlane = requireActiveControlPlane()
  const resolved = await controlPlane.resolveSession(options.sessionID)
  await ensureActiveFleetInstalled(resolved.route.machine_id)
  return sendPinnedCloudCommand({
    target: snapshot.target,
    machineID: resolved.route.machine_id,
    registryMachinePin: resolved.registryMachinePin,
    sessionID: options.sessionID,
    kind: options.kind,
    payload: options.payload,
    commandID: options.commandID,
    randomBytes: encryptionRandomBytes,
    enqueue: controlPlane.enqueue,
  })
}

export async function stopActiveCloudSession(options: {
  readonly sessionID: string
  readonly commandID: string
}) {
  const snapshot = activeCloudConnection()
  const controlPlane = requireActiveControlPlane()
  const resolved = await controlPlane.resolveSession(options.sessionID)
  await ensureActiveFleetInstalled(resolved.route.machine_id)
  await sendActiveCloudCommandAndWait({
    snapshot,
    controlPlane,
    machineID: resolved.route.machine_id,
    registryMachinePin: resolved.registryMachinePin,
    sessionID: options.sessionID,
    kind: 'stop',
    payload: { reason: 'app stop' },
    commandID: options.commandID,
  })
}

export async function sendActiveCloudMachineCommand(options: {
  readonly machineID: string
  readonly kind: CloudCommandKind
  readonly payload: CloudCommandJSON
  readonly commandID: string
}) {
  const snapshot = activeCloudConnection()
  const controlPlane = requireActiveControlPlane()
  if (
    options.kind !== 'fleet-membership' &&
    options.kind !== 'fleet-membership-install'
  ) {
    await ensureActiveFleetInstalled(options.machineID)
  }
  if (!cloudCommandReturnsResult(options.kind)) {
    throw new Error(`${options.kind} is not a machine result command`)
  }
  return sendActiveCloudCommandWithResult({
    snapshot,
    controlPlane,
    machineID: options.machineID,
    registryMachinePin: controlPlane.resolveMachine(options.machineID),
    sessionID: null,
    kind: options.kind,
    payload: options.payload,
    commandID: options.commandID,
  })
}

export async function sendActiveCloudProjectCommand(options: {
  readonly projectID: string
  readonly kind: CloudCommandKind
  readonly payload: CloudCommandJSON
  readonly commandID: string
}) {
  const snapshot = activeCloudConnection()
  const controlPlane = requireActiveControlPlane()
  const resolved = await controlPlane.resolveProject(options.projectID)
  await ensureActiveFleetInstalled(resolved.machineID)
  if (!cloudCommandReturnsResult(options.kind)) {
    throw new Error(`${options.kind} is not a project result command`)
  }
  return sendActiveCloudCommandWithResult({
    snapshot,
    controlPlane,
    machineID: resolved.machineID,
    registryMachinePin: resolved.registryMachinePin,
    sessionID: null,
    kind: options.kind,
    payload: options.payload,
    commandID: options.commandID,
  })
}

export async function sendActiveCloudWorktreeCommand(options: {
  readonly worktreeID: string
  readonly kind: CloudCommandKind
  readonly payload: CloudCommandJSON
  readonly commandID: string
}) {
  const snapshot = activeCloudConnection()
  const controlPlane = requireActiveControlPlane()
  const resolved = await controlPlane.resolveWorktree(options.worktreeID)
  await ensureActiveFleetInstalled(resolved.machineID)
  if (!cloudCommandReturnsResult(options.kind)) {
    throw new Error(`${options.kind} is not a worktree result command`)
  }
  return sendActiveCloudCommandWithResult({
    snapshot,
    controlPlane,
    machineID: resolved.machineID,
    registryMachinePin: resolved.registryMachinePin,
    sessionID: null,
    kind: options.kind,
    payload: options.payload,
    commandID: options.commandID,
  })
}

export async function sendActiveCloudSessionCommandWithResult(options: {
  readonly sessionID: string
  readonly machineID?: string
  readonly kind: CloudCommandKind
  readonly payload: CloudCommandJSON
  readonly commandID: string
}) {
  const snapshot = activeCloudConnection()
  const controlPlane = requireActiveControlPlane()
  const resolved = options.machineID
    ? {
        machineID: options.machineID,
        registryMachinePin: controlPlane.resolveMachine(options.machineID),
      }
    : await controlPlane.resolveSession(options.sessionID).then(({ route, registryMachinePin }) => ({
        machineID: route.machine_id,
        registryMachinePin,
      }))
  await ensureActiveFleetInstalled(resolved.machineID)
  if (!cloudCommandReturnsResult(options.kind)) {
    throw new Error(`${options.kind} is not a session result command`)
  }
  return sendActiveCloudCommandWithResult({
    snapshot,
    controlPlane,
    machineID: resolved.machineID,
    registryMachinePin: resolved.registryMachinePin,
    sessionID: options.sessionID,
    kind: options.kind,
    payload: options.payload,
    commandID: options.commandID,
  })
}

export async function fetchActiveCloudSession(options: {
  readonly sessionID: string
  readonly path: string
  readonly query?: string
  readonly fetch?: FetchRequest
  readonly signal?: AbortSignal
}) {
  const client = await activeCapabilityClient(
    options.sessionID,
    { purpose: 'session-read' },
    options.fetch,
  )
  return client.fetch(options.path, options.query, options.signal)
}

export async function fetchActiveCloudSessionJSON<Result>(options: {
  readonly sessionID: string
  readonly path: string
  readonly query?: string
  readonly fetch?: FetchRequest
  readonly signal?: AbortSignal
}): Promise<Result> {
  const response = await fetchActiveCloudSession(options)
  if (response.prelude.status < 200 || response.prelude.status >= 300) {
    throw new Error(`cloud session read failed: ${response.prelude.status}`)
  }
  return JSON.parse(
    new TextDecoder('utf-8', { fatal: true }).decode(response.body),
  ) as Result
}

export async function sendActiveCloudSessionInput(options: {
  readonly sessionID: string
  readonly bytesB64: string
  readonly fetch?: FetchRequest
}): Promise<void> {
  const client = await activeCapabilityClient(
    options.sessionID,
    { purpose: 'session-input' },
    options.fetch,
  )
  await postCloudSessionInput(client, options)
}

export async function fetchActiveCloudResource(options: {
  readonly machineID: string
  readonly resourceKind: CapabilityResourceKind
  readonly resourceID: string
  readonly path: string
  readonly query?: string
  readonly fetch?: FetchRequest
  readonly signal?: AbortSignal
}) {
  const client = await activeCapabilityClient(
    null,
    {
      purpose: 'resource-read',
      resource_kind: options.resourceKind,
      resource_id: options.resourceID,
    },
    options.fetch,
    options.machineID,
  )
  return client.fetch(options.path, options.query, options.signal)
}

export async function streamActiveCloudResource(options: {
  readonly machineID: string
  readonly resourceKind: CapabilityResourceKind
  readonly resourceID: string
  readonly path: string
  readonly query?: string
  readonly method?: 'GET' | 'POST'
  readonly body?: Uint8Array
  readonly contentType?: string
  readonly fetch?: FetchRequest
  readonly onPrelude: Parameters<PinnedCapabilityClient['stream']>[5]['onPrelude']
  readonly onChunk: Parameters<PinnedCapabilityClient['stream']>[5]['onChunk']
}) {
  const client = await activeCapabilityClient(
    null,
    {
      purpose: 'resource-read',
      resource_kind: options.resourceKind,
      resource_id: options.resourceID,
    },
    options.fetch,
    options.machineID,
  )
  return client.stream(
    options.method ?? 'GET',
    options.path,
    options.query ?? '',
    options.body ?? new Uint8Array(),
    options.contentType ?? '',
    {
      onPrelude: options.onPrelude,
      onChunk: options.onChunk,
    },
  )
}

export async function fetchActiveCloudResourceJSON<Result>(
  options: Parameters<typeof fetchActiveCloudResource>[0],
): Promise<Result> {
  const response = await fetchActiveCloudResource(options)
  if (response.prelude.status < 200 || response.prelude.status >= 300) {
    let body: unknown
    try {
      body = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(response.body))
    } catch {
      // an upstream error can have a non-json body
    }
    throw new TeamMachineHttpError(
      response.prelude.status,
      apiErrorDetail(body) || 'cloud resource read failed',
      body,
    )
  }
  return JSON.parse(
    new TextDecoder('utf-8', { fatal: true }).decode(response.body),
  ) as Result
}

export async function fetchActiveCloudWorktreeJSON<Result>(options: {
  readonly worktreeID: string
  readonly path: string
  readonly query?: string
  readonly signal?: AbortSignal
}): Promise<Result> {
  const resolved = await requireActiveControlPlane().resolveWorktree(options.worktreeID)
  return fetchActiveCloudResourceJSON({
    machineID: resolved.machineID,
    resourceKind: 'worktree',
    resourceID: options.worktreeID,
    path: options.path,
    query: options.query,
    signal: options.signal,
  })
}

export async function fetchActiveCloudProjectJSON<Result>(options: {
  readonly projectID: string
  readonly path: string
  readonly query?: string
  readonly fetch?: FetchRequest
}): Promise<Result> {
  const resolved = await requireActiveControlPlane().resolveProject(options.projectID)
  return fetchActiveCloudResourceJSON({
    machineID: resolved.machineID,
    resourceKind: 'project-share',
    resourceID: options.projectID,
    path: options.path,
    query: options.query,
    fetch: options.fetch,
  })
}

// a read in a project's checkout, or under a machine's home when it names the machine instead.
export async function fetchActiveCloudWorkspaceFile(options: ({ readonly projectID: string } | { readonly machineID: string }) & {
  readonly path: string
  readonly requestPath: string
  readonly query?: string
  readonly fetch?: FetchRequest
}) {
  const project = 'projectID' in options ? { project_id: options.projectID } : {}
  const machineID = 'machineID' in options
    ? options.machineID
    : (await requireActiveControlPlane().resolveProject(options.projectID)).machineID
  const client = await activeCapabilityClient(
    null,
    { purpose: 'workspace-file', ...project, path: options.path },
    options.fetch,
    machineID,
  )
  return client.fetch(options.requestPath, options.query)
}

export async function streamActiveCloudWorkspaceFile(options: {
  readonly projectID: string
  readonly path: string
  readonly requestPath: string
  readonly query?: string
  readonly fetch?: FetchRequest
  readonly onPrelude: Parameters<PinnedCapabilityClient['stream']>[5]['onPrelude']
  readonly onChunk: Parameters<PinnedCapabilityClient['stream']>[5]['onChunk']
}) {
  const resolved = await requireActiveControlPlane().resolveProject(options.projectID)
  const client = await activeCapabilityClient(
    null,
    {
      purpose: 'workspace-file',
      project_id: options.projectID,
      path: options.path,
    },
    options.fetch,
    resolved.machineID,
  )
  return client.stream(
    'GET',
    options.requestPath,
    options.query ?? '',
    new Uint8Array(),
    '',
    {
      onPrelude: options.onPrelude,
      onChunk: options.onChunk,
    },
  )
}

export async function machineForActiveCloudSession(sessionID: string): Promise<string> {
  return (await requireActiveControlPlane().resolveSession(sessionID)).route.machine_id
}

export async function machineForActiveCloudProject(projectID: string): Promise<string> {
  return (await requireActiveControlPlane().resolveProject(projectID)).machineID
}

export function refreshActiveCloudAccountUsage(account: { provider: string; account: string }) {
  const machineID = activeCloudBootstrapMachineID()
  return sendActiveCloudMachineCommand({
    machineID,
    kind: 'accounts',
    payload: account,
    commandID: nextCloudCommandID(machineID, 'accounts'),
  })
}

export async function openActiveCloudTerminalSocket(options: {
  readonly sessionID: string
  readonly path: string
  readonly fetch?: FetchRequest
}) {
  const client = await activeCapabilityClient(
    options.sessionID,
    { purpose: 'terminal' },
    options.fetch,
  )
  return client.openSessionSocket(options.path)
}

export async function openActiveCloudConversationSocket(sessionID: string) {
  const client = await activeCapabilityClient(sessionID, { purpose: 'conversation' })
  return client.openSessionSocket(`/api/sessions/${encodeURIComponent(sessionID)}/timeline`)
}

export async function machineRequest(machineID: string, body: unknown, action: 'login' | 'invite' | 'invite/status' | 'join' | 'rename' | 'update') {
  const purpose = action === 'login' ? 'account-login' : action === 'invite/status' ? 'machine-invite' : `machine-${action}` as const
  const path = action === 'login' ? '/api/accounts/login' : '/api/network/' + action
  const client = await activeCapabilityClient(null, { purpose }, undefined, machineID)
  const response = await client.request('POST', path, '', new TextEncoder().encode(JSON.stringify(body)), 'application/json')
  const value = JSON.parse(new TextDecoder().decode(response.body))
  if (response.prelude.status !== 200) {
    throw new TeamMachineHttpError(response.prelude.status, apiErrorDetail(value), value)
  }
  return value
}

export async function transcribeActiveCloudVoice(options: {
  readonly body: Uint8Array
  readonly contentType: string
  readonly model?: string
  readonly language?: string
  readonly fetch?: FetchRequest
}) {
  const machineID = activeCloudBootstrapMachineID()
  const client = await activeCapabilityClient(
    null,
    { purpose: 'voice' },
    options.fetch,
    machineID,
  )
  const query = new URLSearchParams({
    model: options.model ?? 'tiny.en',
    language: options.language ?? 'en',
  })
  const response = await client.request(
    'POST',
    '/api/voice/transcribe',
    `?${query}`,
    options.body,
    options.contentType,
  )
  if (response.prelude.status < 200 || response.prelude.status >= 300) {
    throw new Error(`voice transcription failed: ${response.prelude.status}`)
  }
  const result = JSON.parse(
    new TextDecoder('utf-8', { fatal: true }).decode(response.body),
  ) as unknown
  if (
    typeof result !== 'object' ||
    result === null ||
    Array.isArray(result) ||
    typeof (result as { text?: unknown }).text !== 'string'
  ) {
    throw new Error('voice transcription returned an invalid result')
  }
  return result as { readonly text: string }
}

export async function uploadActiveCloudAttachment(options: {
  readonly sessionID: string
  readonly body: Uint8Array
  readonly contentType: string
  readonly chunk?: string
  readonly fetch?: FetchRequest
}) {
  const machineID = await machineForActiveCloudSession(options.sessionID)
  const client = await activeCapabilityClient(
    null,
    { purpose: 'attachment-upload' },
    options.fetch,
    machineID,
  )
  const response = await client.request(
    'POST',
    '/api/attachments',
    options.chunk ? `?${new URLSearchParams({ chunk: options.chunk })}` : '',
    options.body,
    options.contentType,
  )
  if (response.prelude.status < 200 || response.prelude.status >= 300) {
    throw new Error(new TextDecoder().decode(response.body) || `Cloud attachment upload failed (${response.prelude.status})`)
  }
  return JSON.parse(
    new TextDecoder('utf-8', { fatal: true }).decode(response.body),
  ) as unknown
}

async function sendActiveCloudCommandWithResult(options: {
  readonly snapshot: AssembledCloudTarget
  readonly controlPlane: CloudControlPlane
  readonly machineID: string
  readonly registryMachinePin: unknown
  readonly sessionID: string | null
  readonly kind: CloudCommandKind
  readonly payload: CloudCommandJSON
  readonly commandID: string
}) {
  return sendPinnedCloudCommandWithResult({
    ...options,
    target: options.snapshot.target,
    randomBytes: encryptionRandomBytes,
    enqueue: options.controlPlane.enqueue,
    waitForCommand: options.controlPlane.waitForCommand,
    deadlineMs:
      options.kind === 'move-to-machine'
        ? 1_800_000
        : options.kind === 'respawn'
          ? 220_000
          : CLOUD_COMMAND_RESULT_DEADLINE_MS,
  })
}

async function routeContentKey(
  connection: AssembledCloudTarget,
  networkID: string,
  envelope: string,
) {
  const epoch = cloudRouteEnvelopeEpoch(envelope)
  const keyring = new EnrollmentKeyring()
  await keyring.hydrate(connection.target.store, networkID, epoch)
  const contentKey = await keyring.get(epoch)
  if (!contentKey || contentKey.byteLength !== 32) {
    throw new Error(`cloud content key epoch ${epoch} is unavailable`)
  }
  return contentKey
}

async function sendActiveCloudCommandAndWait(
  options: Parameters<typeof sendActiveCloudCommandWithResult>[0],
) {
  if (cloudCommandReturnsResult(options.kind)) {
    return sendActiveCloudCommandWithResult(options)
  }
  const envelope = await sendPinnedCloudCommand({
    target: options.snapshot.target,
    machineID: options.machineID,
    registryMachinePin: options.registryMachinePin,
    sessionID: options.sessionID,
    kind: options.kind,
    payload: options.payload,
    commandID: options.commandID,
    randomBytes: encryptionRandomBytes,
    enqueue: options.controlPlane.enqueue,
  })
  const row = await options.controlPlane.waitForCommand(
    options.commandID,
    Date.now() + (options.kind === 'stop' ? 220_000 : CLOUD_COMMAND_RESULT_DEADLINE_MS),
  )
  if (
    row.command_id !== envelope.command_id ||
    row.machine_id !== envelope.machine_id ||
    (row.session_id ?? null) !== envelope.session_id ||
    row.kind !== envelope.kind ||
    row.requesting_device_id !== envelope.requesting_device_id ||
    !row.acknowledgement
  ) {
    throw new Error('cloud command acknowledgement route mismatch')
  }
  const acknowledgement = parseCloudCommandAcknowledgement(row.acknowledgement)
  if (
    acknowledgement.command_id !== envelope.command_id ||
    acknowledgement.status !== 'applied' ||
    acknowledgement.result
  ) {
    throw new Error('cloud command was rejected')
  }
}

async function ensureActiveFleetInstalled(machineID: string): Promise<void> {
  const connection = activeCloudConnection()
  if (machineID === connection.pinnedMachineKey.machine_id || !cloudState.activeFleetEnvelope) return
  let pending = fleetInstalls.get(machineID)
  if (!pending) {
    pending = (async () => {
      const controlPlane = requireActiveControlPlane()
      await sendActiveCloudCommandAndWait({
        snapshot: connection,
        controlPlane,
        machineID,
        registryMachinePin: controlPlane.resolveMachine(machineID),
        sessionID: null,
        kind: 'fleet-membership-install',
        payload: cloudState.activeFleetEnvelope!,
        commandID: nextCloudCommandID(machineID, 'fleet-membership-install'),
      })
    })()
    fleetInstalls.set(machineID, pending)
  }
  try {
    await pending
  } catch (error) {
    if (fleetInstalls.get(machineID) === pending) fleetInstalls.delete(machineID)
    throw error
  }
}

async function activeCapabilityClient(
  sessionID: string | null,
  intent: CapabilityRequestIntent,
  request?: FetchRequest,
  machineID?: string,
): Promise<PinnedCapabilityClient> {
  const snapshot = activeCloudConnection()
  const controlPlane = requireActiveControlPlane()
  const resolved = sessionID
    ? await controlPlane.resolveSession(sessionID)
    : await controlPlane.resolveMachineRoute(
        machineID ?? activeCloudBootstrapMachineID(),
      )
  const route = resolved.route
  const resolvedMachineID = route.machine_id
  const candidates: FleetRouteCandidate[] = [
    ...route.tailscale_origins.map((origin) => ({
      kind: 'tailscale' as const,
      origin,
    })),
    { kind: 'named-tunnel', origin: route.tunnel_origin },
  ]
  return fleetRouteResolver.withAuthenticatedRoute(
    {
      pinnedMachineKey: resolved.registryMachinePin,
      candidates,
    },
    async ({ candidate, carrier }) => {
      const previousRoute = cloudState.directRoutes.get(resolvedMachineID)
      if (
        previousRoute?.kind !== candidate.kind ||
        previousRoute.origin !== candidate.origin
      ) {
        cloudState.directRoutes.set(
          resolvedMachineID,
          Object.freeze({
            machineID: resolvedMachineID,
            kind: candidate.kind,
            origin: candidate.origin,
          }),
        )
        publishTransportStatus()
      }
      const key = `${resolvedMachineID}:${sessionID ?? ''}:${JSON.stringify(intent)}:${carrier}`
      let pending = capabilityClients.get(key)
      if (!pending) {
        pending = createPinnedCapabilityClient({
          snapshot,
          controlPlane,
          sessionID,
          machineID: sessionID ? undefined : resolvedMachineID,
          intent,
          fetch: request,
          carrierOrigin: carrier,
          beforeMachineCommand: ensureActiveFleetInstalled,
          onTransportFailure: invalidateMachineRoute,
        })
        capabilityClients.set(key, pending)
        capabilityClientMachines.set(key, resolvedMachineID)
      }
      let client: PinnedCapabilityClient
      try {
        client = await pending
      } catch (error) {
        if (capabilityClients.get(key) === pending) {
          capabilityClients.delete(key)
          capabilityClientMachines.delete(key)
        }
        throw error
      }
      if (Date.now() >= client.expiresAtMs) {
        if (capabilityClients.get(key) === pending) {
          capabilityClients.delete(key)
          capabilityClientMachines.delete(key)
        }
        return activeCapabilityClient(sessionID, intent, request, machineID)
      }
      return client
    },
  )
}

function invalidateMachineRoute(machineID: string): void {
  fleetRouteResolver.invalidateMachine(machineID)
  machineProbeClients.delete(machineID)
  for (const [key, owner] of capabilityClientMachines) {
    if (owner !== machineID) continue
    capabilityClientMachines.delete(key)
    capabilityClients.delete(key)
  }
}
