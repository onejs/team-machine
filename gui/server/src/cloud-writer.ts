import { daemonHomePath } from '../../../scripts/lib/daemon-home'
import { createInlineCommandConversion } from './cloud/inline-command-conversion'
import { daemonRestartOwner, DaemonRestarting } from './cloud/daemon-restart'
import { sendPinnedCloudCommandWithResult } from '../../features/tm/cloud/commandSend'
import { parseSignedFleetMembership, type SignedFleetMembershipV1 } from '../../features/tm/cloud/fleetRegistry'
import {
  createFleetMembershipRefreshTask,
  FLEET_MEMBERSHIP_REFRESH_INTERVAL_MS,
  refreshParticipantFleetMembership,
} from './cloud/fleet-membership-refresh'
import { createCloudCommandBodies } from '../../features/tm/cloud/commandBodies'
import { randomBytes as nodeRandomBytes } from 'node:crypto'
import { readFile, rename, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

import { Zero } from 'limesync/zero'
import { createWakeTokenFetcher, ensureHttpPullTransport } from 'limesync/client'

import { createCloudControlPlane } from '../../features/tm/cloud/cloudControlPlane'
import { withMachineStorage } from '../../features/tm/machineStorage'
import type { AssembledCloudTarget } from '../../features/tm/cloud/cloudTargetAssembly'
import { parsePinnedMachineEncryptionKey } from '../../features/tm/cloud/machineTrust'
import type { DeviceKeyStore } from '../../features/tm/encryption/deviceKeyStoreContract'
import { publicRecipient } from '../../features/tm/encryption/enrollmentCrypto'
import {
  cloudRouteEnvelopeEpoch,
  decryptCloudRouteOrigin,
} from '../../features/tm/encryption/routeEnvelope'
import { queries } from 'limesync:app/server'
import { createFleetTaskTransport } from './cloud/fleet-task-transport'
import {
  MACHINE_WRITER_FLEET_STANDING_QUERIES,
  MACHINE_WRITER_FLEET_POINT_QUERIES,
} from '../../features/tm/data/machineWriterFleetQueries'
import { createEdgeEncryptionEnrollmentTransport } from '../../features/tm/encryption/edgeTransport'
import { encryptCloudRouteOrigin } from '../../features/tm/encryption/routeEnvelope'
import { teamMachineZeroSchema, type FleetLoopRow, type MachineStorageRow } from '../../features/tm/zeroSchema'
import { CLOUD_MACHINE_LEASE_INTERVAL_MS, type CloudCommandAcknowledgementV1 } from '../../features/tm/cloud/controlProtocol'
import {
  cloudWriterConfigPath,
  createTeamMachineCloudCodec,
  loadCloudKeyring,
  loadCloudWriterConfig,
} from './cloud/codec'
import { createMachineCapabilityAuthority } from './cloud/capability-authority'
import { startCapabilitySidecar } from './cloud/capability-sidecar'
import {
  readCloudCommandView,
  startCloudCommandSubscription,
  type CloudCommandResultView,
  type CloudCommandView,
} from './cloud/command-subscription'
import { createEnrollmentApprovalScheduler, reconcileTeamMachineEnrollmentApprovals } from './cloud/enrollment-approver'
import { loadMachineDeviceKey } from './cloud/enroll-machine'
import { createFleetLoopRunner, refreshFleetLoopMutations } from './cloud/fleet-loop-runner'
import { createFleetViewHold, type FleetView } from './cloud/fleet-view-hold'
import { createFleetCapabilityRuntime } from './cloud/fleet-capability-runtime'
import {
  createCloudCommandProcessor,
  createDaemonMachineClient,
  daemonRefusal,
  createFileAppliedCommandStore,
} from './cloud/machine-control'
import {
  FLEET_INTERFACE_MAX_MACHINES,
  startFleetInterface,
  type FleetInterface,
  type FleetInterfaceState,
  type FleetCommandTransport,
  type FleetMembership,
  type FleetProjectionRows,
  type FleetAccountRow,
  type FleetGitOverviewRow,
} from './cloud/fleet-interface'
import { CLOUD_WRITER_ROLE, createCloudMutators, type CloudWriterContext } from './cloud/mutators'
import { teamMachineStateDir } from './cloud/state-paths'
import { createSQLiteKVStoreProvider } from './cloud/sqlite-kv'
import {
  cloudDrainCooldownMs,
  cloudSpendCircuitRefusal,
  CLOUD_WRITER_ZERO_MAX_HEADER_LENGTH,
  CloudSpendCircuitOpenError,
  drainCloudOutboxOnce,
  flushStableCloudTransport,
  refreshCloudViewAfterServerMutation,
  refreshCloudViewBehindServerMutation,
  requireCloudMutationSuccess,
  type CloudMutationResult,
  type DaemonCloudClient,
} from './cloud/writer-core'
import type { CloudRowBatch } from './cloud/batch'

type ServeInfo = { addr: string; token?: string }

const secureRandom = (length: number) => new Uint8Array(nodeRandomBytes(length))
const CLOUD_IDLE_POLL_INTERVAL_MS = 1_000
// A drain that uploads a few rows with nothing queued behind it is trickle,
// and trickle at 1Hz is the burn: a 3-row batch costs the same edge commit
// (cursor upsert, spend reservation, one standing-query re-evaluation per
// subscriber) as a full one, which metered ~8 batches/sec fleet-wide against
// the 100,000/day network budget above. Lingering coalesces the next seconds
// of trickle into one batch. Only replication-idle rows wait: the loop itself
// stays at 1s, heartbeats and loop ticks are untouched, and rows accumulate
// in the daemon outbox rather than being skipped.
const CLOUD_TRICKLE_LINGER_MS = 5_000
// a route-only participant releases its fleet views this long after the last
// local request; the next request waits for one hydrating pull.
const ROUTE_ONLY_FLEET_VIEW_IDLE_MS = 10 * 60_000
const GIT_OVERVIEW_VIEW_IDLE_MS = 2 * 60_000
// a request waits at most this long, and at most half its own deadline, for
// released views to hydrate, then answers from what arrived. projection
// completeness reports any machine still missing.
const FLEET_VIEW_HYDRATE_MS = 10_000

const REFUSAL_LOG_WINDOW_MS = 60_000
// loops-only reads the coordinator's loop rows this often. the shortest loop
// interval is 30s, so this bounds how late a due run starts.
const FLEET_LOOPS_ONLY_POLL_INTERVAL_MS = 2_000
// a daemon request that never answers must not freeze loop scheduling or hold
// a transition open; the next tick retries.
const FLEET_LOOPS_ONLY_REQUEST_TIMEOUT_MS = 30_000
// the caller's deadline also bounds the encrypted body fetches that read an
// acknowledgement. waiting for the row until that same instant left them no
// time: a wait that expired, or an ack seen at the last moment, aborted its
// body fetch and reported a raw "The operation timed out." instead of the
// pending state. the row wait ends this long before the caller gives up, but
// never takes more than a quarter of the wait. a body fetch that still outlasts
// the caller's deadline reads as pending too: the caller has stopped waiting.
const CLOUD_COMMAND_HYDRATE_RESERVE_MS = 2_000
const CLOUD_COMMAND_HYDRATE_RESERVE_SHARE = 0.25
const REFUSAL_LOG_KEYS = 256
const refusalLog = new Map<string, { at: number; suppressed: number }>()

async function publishWriterReadiness(path: string) {
  const next = `${path}.${process.pid}.next`
  await writeFile(next, `${process.pid}\n`)
  await rename(next, path)
  await rm(`${path}.progress`, { force: true })
}

export async function runCloudWriter() {
  if (process.env.TM_CLOUD_WRITER_LOOPS_ONLY === '1') return runFleetLoopsOnly()
  const config = await loadCloudWriterConfig()
  // A writer credential is minted for exactly one machine: the edge pins its
  // `sourceID` to that machine id and scopes every named query to it. A state
  // directory copied from another machine keeps that machine's credential, so
  // the writer authenticates, then is refused on its own machine's rows with a
  // remote 400 that names neither identity. Both identities are already on
  // disk, so prove they agree before any cloud traffic. This also stops the
  // worse case the copy allows: publishing this machine's outbox to the cloud
  // under another machine's id.
  const machineKey = await loadMachineDeviceKey()
  if (machineKey.keyFingerprint !== config.encryptionKeyFingerprint) {
    throw new Error(
      `cloud writer credential belongs to another machine: ${cloudWriterConfigPath()} is enrolled for encryption key ${config.encryptionKeyFingerprint}, but machine ${machineKey.deviceID} holds ${machineKey.keyFingerprint}; enroll this machine's own cloud writer`,
    )
  }
  const stateDir = teamMachineStateDir()
  const readyFile = process.env.TM_CLOUD_WRITER_READY_FILE
  const reportStartupProgress = async (phase: number) => {
    if (readyFile) await writeFile(`${readyFile}.progress`, `${phase}\n`)
  }
  const bodies = createCloudCommandBodies({ origin: config.origin, authorization: () => ({ auth: config.authToken }) })
  const codec = await createTeamMachineCloudCodec(config)
  const transport = ensureHttpPullTransport({
    origin: config.origin,
    payloadCodec: codec,
    // Fleet loops promise detection within one minute even if a wake packet is
    // lost. A 30-second pull is the independent upper bound; edge wake still
    // makes healthy clients react faster.
    pullIntervalMs: 30_000,
    wake: {
      getToken: createWakeTokenFetcher(`${config.origin}/wake-token`, {
        headers: { authorization: `Bearer ${config.authToken}` },
      }),
    },
  })
  const mutators = createCloudMutators({
    networkID: config.networkID,
    codecID: codec.compatibilityID,
  })
  const daemonConnection = await createDaemonConnection()
  const daemon = daemonConnection.outbox
  // route-only publishes the route lease and serves commands and capability
  // fetches for a machine whose policy keeps replication off: it never reads
  // the outbox, runs fleet loops or approves enrollments.
  const routeOnly = process.env.TM_CLOUD_WRITER_ROUTE_ONLY === '1'
  const firstBatch: Pick<CloudRowBatch, 'sourceID' | 'ackedSeq'> = routeOnly
    ? { sourceID: machineKey.deviceID, ackedSeq: 0 }
    : (await daemon.getBatch()).batch
  let ackedSeq = firstBatch.ackedSeq
  await reportStartupProgress(1)
  console.error('[team-machine cloud-writer] daemon outbox reached')
  const keyring = await loadCloudKeyring(config.keyringPath)
  const currentKey = await keyring.current()
  if (!currentKey) throw new Error('cloud writer current content key is missing')
  if (machineKey.deviceID !== firstBatch.sourceID) {
    throw new Error('cloud writer machine identity does not match the daemon outbox')
  }
  const capabilityAuthority = await createMachineCapabilityAuthority({
    networkID: config.networkID,
    machineID: firstBatch.sourceID,
    epoch: currentKey.epoch,
    local: daemonConnection.local,
  })
  const membership = parseFleetMembership(await daemonConnection.fleetMembership())
  const instanceID = nodeRandomBytes(16).toString('hex')
  const emptyRows: FleetProjectionRows = {
    machines: [],
    sessions: [],
    messages: [],
    projects: [],
    worktrees: [],
    routes: [],
    cursors: [],
  }
  const fleetState: FleetInterfaceState = {
    instanceID,
    phase: 'starting',
    enrollment: {
      state: 'pending',
      machineID: firstBatch.sourceID,
      currentEpoch: null,
    },
    zero: { connected: false, lastServerContactMs: null },
    ackedSeq,
    membership,
    rows: emptyRows,
  }
  // assigned once the fleet views exist; until then a request answers from
  // the empty projection, as it always has during startup.
  let demandFleetViews: ((deadlineMs: number) => Promise<void>) | undefined
  let loadFleetAccounts: ((deadlineMs: number) => Promise<readonly FleetAccountRow[]>) | undefined
  let loadFleetGitOverviews: ((deadlineMs: number) => Promise<readonly FleetGitOverviewRow[]>) | undefined
  let fleetInterface: FleetInterface | undefined
  fleetInterface = startFleetInterface({
    token: daemonConnection.sidecarToken,
    daemon: daemonConnection.local,
    state: fleetState,
    accounts: async (deadlineMs) => (await loadFleetAccounts?.(deadlineMs)) ?? [],
    projectGitOverviews: async (deadlineMs) => (await loadFleetGitOverviews?.(deadlineMs)) ?? [],
    demand: async (deadlineMs) => {
      const nowMs = Date.now()
      await demandFleetViews?.(nowMs + Math.min(FLEET_VIEW_HYDRATE_MS, (deadlineMs - nowMs) / 2))
    },
  })
  fleetInterface.update({
    phase: 'enrolled',
    enrollment: {
      state: 'enrolled',
      machineID: firstBatch.sourceID,
      currentEpoch: currentKey.epoch,
    },
  })
  let capabilitySidecar: ReturnType<typeof startCapabilitySidecar> | undefined
  try {
    capabilitySidecar = startCapabilitySidecar({
      authority: capabilityAuthority,
      daemonOrigin: daemonConnection.local.origin,
      daemonHeaders: daemonConnection.local.headers,
      randomBytes: secureRandom,
      onRefused: (error, request) => {
        // scanners hit this port continuously; log each distinct refusal once
        // per window with a suppressed count instead of one line per request.
        const key = [
          error instanceof Error ? error.message : String(error),
          request?.method,
          request ? new URL(request.url).pathname : undefined,
          request?.headers.get('user-agent'),
        ].join('\u0000')
        const now = Date.now()
        const seen = refusalLog.get(key)
        if (seen && now - seen.at < REFUSAL_LOG_WINDOW_MS) {
          seen.suppressed += 1
          return
        }
        if (refusalLog.size >= REFUSAL_LOG_KEYS) refusalLog.clear()
        refusalLog.set(key, { at: now, suppressed: 0 })
        const requestURL = request ? new URL(request.url) : undefined
        const userAgent = request?.headers
          .get('user-agent')
          ?.replaceAll(/[\u0000-\u001f\u007f]/g, '')
          .slice(0, 160)
        console.error(
          [
            `cloud capability request refused: ${error instanceof Error ? error.message : String(error)}`,
            request ? `method=${request.method}` : undefined,
            requestURL ? `path=${requestURL.pathname}` : undefined,
            request
              ? `grant=${request.headers.has('x-team-machine-capability')} proof=${request.headers.has('x-team-machine-capability-proof')}`
              : undefined,
            userAgent ? `user-agent=${JSON.stringify(userAgent)}` : undefined,
            seen?.suppressed ? `suppressed=${seen.suppressed}` : undefined,
          ]
            .filter(Boolean)
            .join(' '),
        )
      },
    })
    const applied = await createFileAppliedCommandStore(
      join(stateDir, 'cloud-control', `${safeStorageComponent(config.networkID)}.applied.json`),
    )
    const daemonCommands = createDaemonMachineClient({
      ...daemonConnection.local,
      capabilityAuthority,
    })
    const enrollmentApprovals = config.approvesDeviceEnrollments
      ? (() => {
          const transport = createEdgeEncryptionEnrollmentTransport({
            networkOrigin: config.origin,
            authToken: config.enrollmentAuthToken,
          })
          return createEnrollmentApprovalScheduler({
            reconcile: () =>
              reconcileTeamMachineEnrollmentApprovals({
                networkID: config.networkID,
                epoch: currentKey.epoch,
                contentKey: currentKey.key,
                machineKey,
                transport,
                local: daemonConnection.local,
                randomBytes: secureRandom,
              }),
          })
        })()
      : undefined
    const writerContext: CloudWriterContext = {
      // this context runs only the client-side no-op branch. the cloud server
      // supplies its own context from authenticated machine claims.
      role: CLOUD_WRITER_ROLE,
      sourceID: firstBatch.sourceID,
      networkID: config.networkID,
    }
    const legacyZeroStoreRoot = join(
      stateDir,
      'cloud-zero',
      safeStorageComponent(config.networkID),
      safeStorageComponent(firstBatch.sourceID),
    )
    const zeroStoreRoot = join(
      stateDir,
      'cloud-zero-sqlite-v1',
      safeStorageComponent(config.networkID),
      safeStorageComponent(firstBatch.sourceID),
    )

    await reportStartupProgress(2)
    console.error('[team-machine cloud-writer] opening cloud sync')
    const zero = new Zero({
      server: config.origin,
      userID: firstBatch.sourceID,
      auth: config.authToken,
      schema: teamMachineZeroSchema,
      mutators,
      context: writerContext,
      kvStore: createSQLiteKVStoreProvider(zeroStoreRoot),
      storageKey: `team-machine-cloud-writer-v3-${config.networkID}-${firstBatch.sourceID}`,
      maxHeaderLength: CLOUD_WRITER_ZERO_MAX_HEADER_LENGTH,
    })
    if (
      membership.networkID !== config.networkID ||
      !membership.adminIdentityPublicKey ||
      !membership.machinePins
    ) {
      throw new Error('verified fleet membership is missing capability trust material')
    }
    const selfPin = membership.machinePins.find(
      (pin) => pin.machine_id === firstBatch.sourceID,
    )
    if (!selfPin) throw new Error('verified fleet membership omits this machine')
    const capabilityStore = writerCapabilityStore({
      machineKey,
      networkID: config.networkID,
      epoch: currentKey.epoch,
      contentKey: currentKey.key,
    })
    const capabilitySnapshot: AssembledCloudTarget = Object.freeze({
      target: Object.freeze({
        networkOrigin: config.origin,
        auth: config.authToken,
        store: capabilityStore,
        status: Object.freeze({
          version: 1,
          state: 'active',
          network_id: config.networkID,
          enrollment_request_id: `writer:${firstBatch.sourceID}`,
          recipient_device_id: firstBatch.sourceID,
          recipient: Object.freeze(publicRecipient(machineKey)),
          current_epoch: currentKey.epoch,
          wrapped_epochs: Object.freeze([currentKey.epoch]),
          acknowledged_epochs: Object.freeze([currentKey.epoch]),
        }),
      }),
      pinnedMachineKey: Object.freeze({ ...selfPin }),
      adminIdentityPublicKey: membership.adminIdentityPublicKey,
      networkID: config.networkID,
    })
    const machinePins = new Map(
      membership.machinePins.map((pin) => [pin.machine_id, Object.freeze({ ...pin })]),
    )
    const trustedAdminIdentityPublicKey = membership.adminIdentityPublicKey
    const trustedSelfPin = selfPin
    const refreshFleetMembership = async () => {
      await refreshParticipantFleetMembership({
        machineID: firstBatch.sourceID,
        local: await daemonConnection.fleetMembership(),
        fetchCoordinator: (pin) => sendPinnedCloudCommandWithResult({
          target: capabilitySnapshot.target,
          machineID: pin.machine_id,
          registryMachinePin: pin,
          sessionID: null,
          kind: 'fleet-membership',
          payload: {},
          commandID: `fleet-membership:${instanceID}:${nodeRandomBytes(16).toString('hex')}`,
          randomBytes: secureRandom,
          enqueue: capabilityControlPlane.enqueue,
          waitForCommand: capabilityControlPlane.waitForCommand,
          deadlineMs: 15_000,
        }),
        install: daemonConnection.installFleetMembership,
      })
      const next = parseFleetMembership(await daemonConnection.fleetMembership())
      if (
        next.networkID !== config.networkID ||
        next.adminIdentityPublicKey !== trustedAdminIdentityPublicKey ||
        !next.machinePins
      ) {
        throw new Error('refreshed fleet membership changed its verified trust root')
      }
      const nextMachineIDs = next.machinePins.map((pin) => pin.machine_id)
      if (
        nextMachineIDs.length > FLEET_INTERFACE_MAX_MACHINES ||
        new Set(nextMachineIDs).size !== nextMachineIDs.length
      ) {
        throw new Error('refreshed fleet membership has invalid machine pins')
      }
      const nextSelfPin = next.machinePins.find((pin) => pin.machine_id === firstBatch.sourceID)
      if (
        !nextSelfPin ||
        nextSelfPin.public_key !== trustedSelfPin.public_key ||
        nextSelfPin.key_fingerprint !== trustedSelfPin.key_fingerprint
      ) {
        throw new Error('refreshed fleet membership changed this machine trust pin')
      }
      machinePins.clear()
      for (const pin of next.machinePins) {
        machinePins.set(pin.machine_id, Object.freeze({ ...pin }))
      }
      fleetInterface.update({ membership: next })
    }
    // a route-only participant answers fleet requests only for local callers,
    // so it holds these views while requests arrive instead of for its
    // lifetime (see createFleetViewHold).
    const fleetViews = createFleetViewHold({
      open: () => ({
        machines: zero.materialize(
          MACHINE_WRITER_FLEET_STANDING_QUERIES.machines.query() as never,
        ) as unknown as FleetView<FleetProjectionRows['machines']>,
        storage: zero.materialize(
          MACHINE_WRITER_FLEET_STANDING_QUERIES.storage.query() as never,
        ) as unknown as FleetView<readonly MachineStorageRow[]>,
        sessions: zero.materialize(
          MACHINE_WRITER_FLEET_STANDING_QUERIES.sessions.query() as never,
        ) as unknown as FleetView<FleetProjectionRows['sessions']>,
        recentSessions: zero.materialize(
          MACHINE_WRITER_FLEET_STANDING_QUERIES.recentSessions.query() as never,
        ) as unknown as FleetView<FleetProjectionRows['sessions']>,
        projects: zero.materialize(
          MACHINE_WRITER_FLEET_STANDING_QUERIES.projects.query() as never,
        ) as unknown as FleetView<FleetProjectionRows['projects']>,
        worktrees: zero.materialize(
          MACHINE_WRITER_FLEET_STANDING_QUERIES.worktrees.query() as never,
        ) as unknown as FleetView<FleetProjectionRows['worktrees']>,
        cursors: zero.materialize(
          MACHINE_WRITER_FLEET_STANDING_QUERIES.cursors.query() as never,
        ) as unknown as FleetView<FleetProjectionRows['cursors']>,
      }),
      transport,
      idleMs: routeOnly ? ROUTE_ONLY_FLEET_VIEW_IDLE_MS : undefined,
    })
    const routeViews = createFleetViewHold({
      open: () => ({
        routes: zero.materialize(
          MACHINE_WRITER_FLEET_STANDING_QUERIES.routes.query() as never,
        ) as unknown as FleetView<FleetProjectionRows['routes']>,
      }),
      transport,
      idleMs: routeOnly ? ROUTE_ONLY_FLEET_VIEW_IDLE_MS : undefined,
    })
    loadFleetAccounts = async (deadlineMs) => {
      const hold = createFleetViewHold({
        open: () => ({
          accounts: zero.materialize(
            MACHINE_WRITER_FLEET_POINT_QUERIES.accounts.query() as never, { ttl: 0 },
          ) as unknown as FleetView<readonly FleetAccountRow[]>,
        }),
        transport,
        idleMs: 0,
      })
      try {
        return (await hold.demand(deadlineMs)).accounts.data
      } finally {
        hold.destroy()
      }
    }
    type StoredGitOverview = {
      project_id: string; machine_id: string; repo_id: string; checked_at_ms: number
      branch: string; head: string; commits: string; pace: string
    }
    const gitOverviewViews = createFleetViewHold({
      open: () => ({
        overviews: zero.materialize(
          MACHINE_WRITER_FLEET_POINT_QUERIES.projectGitOverviews.query() as never, { ttl: 0 },
        ) as unknown as FleetView<readonly StoredGitOverview[]>,
      }),
      transport,
      idleMs: GIT_OVERVIEW_VIEW_IDLE_MS,
    })
    loadFleetGitOverviews = async (deadlineMs) => {
      const alreadyOpen = !!gitOverviewViews.current()
      const views = await gitOverviewViews.demand(deadlineMs)
      if (alreadyOpen) await flushStableCloudTransport(transport, deadlineMs)
      const decoded = await codec.decodePull({
        cookie: 0, lastMutationIDChanges: {},
        rowsPatch: views.overviews.data.map((value) => ({
          op: 'put', tableName: 'project_git_overview', value,
        })),
      })
      return decoded.unchanged ? [] : decoded.rowsPatch.flatMap((row) => {
        if (!isRecord(row) || row.op !== 'put' || !isRecord(row.value)) return []
        const { repo_id, machine_id, checked_at_ms, branch, head, commits, pace } = row.value
        return typeof repo_id === 'string' && typeof machine_id === 'string' &&
          typeof checked_at_ms === 'number' && Number.isSafeInteger(checked_at_ms) && checked_at_ms > 0 &&
          typeof branch === 'string' && typeof head === 'string' &&
          Array.isArray(commits) && Array.isArray(pace)
          ? [{ repo_id, machine_id, checked_at_ms, branch, head, commits, pace }] : []
      })
    }
    const fleetRows = (): FleetProjectionRows => {
      const views = fleetViews.current()
      const routes = routeViews.current()?.routes.data ?? emptyRows.routes
      if (!views) return { ...emptyRows, routes }
      return {
        machines: withMachineStorage(views.machines.data, views.storage.data),
        sessions: [...views.sessions.data, ...views.recentSessions.data],
        // timeline bodies come from the machine that owns them through a
        // bounded capability fetch. nothing stands up message views in
        // every writer.
        messages: [],
        projects: views.projects.data,
        worktrees: views.worktrees.data,
        routes,
        cursors: views.cursors.data,
      }
    }
    demandFleetViews = async (deadlineMs) => {
      await Promise.all([fleetViews.demand(deadlineMs), routeViews.demand(deadlineMs)])
      fleetInterface.update({ rows: fleetRows() })
    }
    const lookupViews = () => fleetViews.demand(Date.now() + FLEET_VIEW_HYDRATE_MS)
    const capabilityControlPlane = createCloudControlPlane({
      client: zero as Parameters<typeof createCloudControlPlane>[0]['client'],
      hydrateCommandRow: bodies.hydrateRow,
      // these bounded views are already maintained for the writer's fleet
      // projection. Capability routing must not create fresh Zero views for
      // every session-content request.
      lookup: {
        machineRoute: async (machineID) =>
          (await routeViews.demand(Date.now() + FLEET_VIEW_HYDRATE_MS)).routes.data.find((row) => row.machine_id === machineID),
        project: async (projectID) =>
          (await lookupViews()).projects.data.find((row) => row.project_id === projectID),
        session: async (sessionID) => {
          const views = await lookupViews()
          return views.sessions.data.find((row) => row.id === sessionID) ??
            views.recentSessions.data.find((row) => row.id === sessionID)
        },
        worktree: async (worktreeID) =>
          (await lookupViews()).worktrees.data.find((row) => row.worktree_id === worktreeID),
      },
      requestingDeviceID: firstBatch.sourceID,
      enqueue: (envelope) => ({
        server: bodies.storeCommand(envelope).then((reference) => refreshCloudViewBehindServerMutation(
          zero.mutate(mutators.cloud_command.enqueue(reference)), transport,
        ).server),
      }),
      registry: {
        requireMachinePin(machineID) {
          const pin = machinePins.get(machineID)
          if (!pin) throw new Error(`verified fleet membership has no pin for ${machineID}`)
          return pin
        },
      },
      decryptRoute: async (lease) => {
        const tunnelKey = await keyring.get(cloudRouteEnvelopeEpoch(lease.tunnel_origin))
        if (!tunnelKey) throw new Error('cloud route content key is unavailable')
        return {
          tunnel_origin: decryptCloudRouteOrigin({
            networkID: config.networkID,
            machineID: lease.machine_id,
            contentKey: tunnelKey,
            field: 'tunnel',
            index: 0,
            envelope: lease.tunnel_origin,
          }),
          tailscale_origins: await Promise.all(
            lease.tailscale_origins.map(async (envelope, index) => {
              const contentKey = await keyring.get(cloudRouteEnvelopeEpoch(envelope))
              if (!contentKey) throw new Error('cloud route content key is unavailable')
              return decryptCloudRouteOrigin({
                networkID: config.networkID,
                machineID: lease.machine_id,
                contentKey,
                field: 'tailscale',
                index,
                envelope,
              })
            }),
          ),
        }
      },
    })
    fleetInterface.update({
      capabilities: createFleetCapabilityRuntime({
        snapshot: capabilitySnapshot,
        controlPlane: capabilityControlPlane,
      }),
    })
    fleetInterface.update({
      phase: 'connected',
      zero: { connected: true, lastServerContactMs: Date.now() },
    })
    const acknowledge = async (acknowledgement: CloudCommandAcknowledgementV1) => {
      const result = await refreshCloudViewAfterServerMutation(
        zero.mutate(mutators.cloud_command.acknowledge(await bodies.storeAcknowledgement(acknowledgement))),
        transport,
      ).server
      requireWriterCloudMutationSuccess(result)
    }
    const processor = createCloudCommandProcessor({
      networkID: config.networkID,
      machineID: firstBatch.sourceID,
      epoch: currentKey.epoch,
      contentKey: currentKey.key,
      daemon: daemonCommands,
      applied,
      randomBytes: secureRandom,
      acknowledge,
    })
    const inlineConversion = createInlineCommandConversion({
      bodies,
      convert: async (reference) => {
        requireWriterCloudMutationSuccess(
          await refreshCloudViewAfterServerMutation(
            zero.mutate(mutators.cloud_command.convert(reference)),
            transport,
          ).server,
        )
      },
      acknowledge,
    })
    const commandSubscription = startCloudCommandSubscription({
      // Zero's context generic is invariant even though queries never consume
      // the writer's client-only mutator context. The runtime query remains the
      // ordinary generated named query.
      view: zero.materialize(
        queries.cloudCommand.pendingCloudCommandsByMachine({
          machine_id: firstBatch.sourceID,
        }) as never,
      ) as unknown as CloudCommandView,
      processor: {
        async apply(item) {
          const envelope = await inlineConversion.load(item.envelope)
          if (envelope) await processor.apply({ ...item, envelope })
        },
      },
      onError(error) {
        console.error(`cloud command application failed: ${error instanceof Error ? error.message : String(error)}`)
      },
    })
    const readCommand = (
      commandID: string,
      deadlineMs: number,
      waitForTerminal: boolean,
    ) => {
      const startedMs = Date.now()
      const rowDeadlineMs = Math.max(
        startedMs,
        deadlineMs - Math.min(
          CLOUD_COMMAND_HYDRATE_RESERVE_MS,
          (deadlineMs - startedMs) * CLOUD_COMMAND_HYDRATE_RESERVE_SHARE,
        ),
      )
      return readCloudCommandView({
        view: zero.materialize(
          queries.cloudCommand.cloudCommandByDevice({
            command_id: commandID,
            requesting_device_id: firstBatch.sourceID,
          }) as never,
          { ttl: 0 },
        ) as unknown as CloudCommandResultView,
        transport,
        deadlineMs: rowDeadlineMs,
        waitForTerminal,
      }).then((row) => row ? bodies.hydrateRow(row, deadlineMs) : undefined)
        .catch((error: unknown) => {
          if (waitForTerminal && error instanceof Error && error.name === 'TimeoutError') return undefined
          throw error
        })
    }
    const commandTransport: FleetCommandTransport = {
      networkID: config.networkID,
      epoch: currentKey.epoch,
      contentKey: currentKey.key,
      requestingDeviceID: firstBatch.sourceID,
      randomBytes: secureRandom,
      enqueue: (envelope) => ({
        server: bodies.storeCommand(envelope).then((reference) => refreshCloudViewBehindServerMutation(
          zero.mutate(mutators.cloud_command.enqueue(reference)), transport,
        ).server),
      }),
      getCommand: (commandID, deadlineMs) =>
        readCommand(commandID, deadlineMs, false),
      waitForCommand: (commandID, deadlineMs) =>
        readCommand(commandID, deadlineMs, true),
    }
    fleetInterface.setCommandTransport(commandTransport)
    // route-only sidecars serve tasks too: every machine with a sidecar reaches the task rows.
    fleetInterface.setTaskTransport(createFleetTaskTransport({
      networkID: config.networkID,
      keyring,
      currentKey,
      randomBytes: secureRandom,
      transport,
      byId: (id) => zero.materialize(queries.fleetTask.fleetTaskById({ id }) as never, { ttl: 0 }) as never,
      page: (query) => zero.materialize(queries.fleetTask.fleetTasksPage(query) as never, { ttl: 0 }) as never,
      put: (put) => zero.mutate(mutators.fleet_task.put(put)).server,
    }))
    // Zero's context generic is invariant even though this named query has no
    // parameters or client mutator context. Keep the assertion at this query
    // boundary and expose only the view shape the runner consumes.
    const fleetLoopView = routeOnly ? undefined : zero.materialize(
      MACHINE_WRITER_FLEET_STANDING_QUERIES.loops.query() as never,
    ) as unknown as {
      readonly data: readonly FleetLoopRow[]
      destroy(): void
    }
    const fleetLoopRunner = createFleetLoopRunner({
      networkID: config.networkID,
      machineID: firstBatch.sourceID,
      keyring,
      currentKey,
      daemon: daemonConnection.local,
      mutate: refreshFleetLoopMutations({
        register: (input) => zero.mutate(mutators.fleet_loop.register(input)).server,
        claim: (input) => zero.mutate(mutators.fleet_loop.claim(input)).server,
        heartbeat: (input) => zero.mutate(mutators.fleet_loop.heartbeat(input)).server,
        started: (input) => zero.mutate(mutators.fleet_loop.started(input)).server,
        finish: (input) => zero.mutate(mutators.fleet_loop.finish(input)).server,
      }, transport),
      // the edge table and the federation coordinator cannot see each other.
      // an unknown coordinator (unreachable, or no row for the loop) reads as
      // absent and this runner proceeds, so the probe keeps running through a
      // coordinator outage; a fresh coordinator row stands this side down.
      coordinatorRows: () => readCoordinatorLoopRows(daemonConnection.local),
    })
    const configuredFleetLoops = routeOnly
      ? 0
      : await fleetLoopRunner.registerConfiguredLoops()
    if (configuredFleetLoops > 0) {
      console.error(`registered ${configuredFleetLoops} fleet recovery loop(s)`)
    }
    let nextHeartbeatAt = 0
    let nextDrainAtMs = 0
    let spendBlockedUntil = 0
    let reportedSpendBlockUntil = 0
    let legacyCacheRetired = false
    let readinessPublished = false
    let schemaHoldReason: string | undefined
    fleetInterface.update({ phase: 'serving' })
    await reportStartupProgress(3)
    console.error('[team-machine cloud-writer] cloud sync open; entering drain loop')
    const membershipRefresh = createFleetMembershipRefreshTask({
      refresh: refreshFleetMembership,
      intervalMs: FLEET_MEMBERSHIP_REFRESH_INTERVAL_MS,
      onError(error) {
        const reason = error instanceof Error ? error.message : 'unknown refresh error'
        console.error(`signed fleet membership refresh failed; retaining verified membership: ${reason}`)
      },
    })

    try {
      let stopped = false
      const stopping = new AbortController()
      for (const signal of ['SIGINT', 'SIGTERM'] as const) {
        process.on(signal, () => {
          stopped = true
          stopping.abort()
        })
      }

      let lastDaemonState: 'serving' | 'restarting' | undefined
      let lastHeartbeatAt = 0
      while (!stopped) {
        fleetInterface.update({
          ackedSeq,
          rows: fleetRows(),
        })
        fleetViews.tick()
        routeViews.tick()
        gitOverviewViews.tick()
        if (fleetLoopView) fleetLoopRunner.tick(fleetLoopView.data)
        void membershipRefresh.tick()
        const spendingAvailable = Date.now() >= spendBlockedUntil
        // allSettled keeps the independent route heartbeat alive when metered
        // replication or enrollment work is refused. Promise.all would abandon
        // the other results after the first rejection.
        // The drain alone is paced: loop ticks, the route heartbeat, and the
        // fleet interface stay on the 1s loop while trickle uploads linger.
        // Skipping the drain only leaves rows queued in the daemon outbox; the
        // cursor advances exclusively through a successful upload below.
        const restart = await daemonRestartOwner()
        const restarting = restart !== undefined
        const drainDue = !restarting && !routeOnly && spendingAvailable && Date.now() >= nextDrainAtMs
        const [drained, heartbeat, approvals] = await Promise.allSettled([
          drainDue
            ? drainCloudOutboxOnce(
                daemon,
                {
                  applyBatch: async (batch) => {
                    const result = await zero.mutate(mutators.cloud.applyBatch(batch)).server
                    requireWriterCloudMutationSuccess(result)
                  },
                },
                ackedSeq,
              )
            : Promise.resolve(undefined),
          (async () => {
            const now = Date.now()
            const daemonState = restarting ? 'restarting' : 'serving'
            const transition = daemonState !== lastDaemonState
            if (now < nextHeartbeatAt && !transition) return false
            if (transition && now < lastHeartbeatAt + 1000) return false
            const views = transition ? await routeViews.demand(now + FLEET_VIEW_HYDRATE_MS) : undefined
            // sample even while uploads are held so a lease cannot certify old rows.
            const sourceObservation = routeOnly || restarting
              ? undefined
              : await daemon.getBatch(undefined, 1)
            const candidates = await daemonConnection.routeCandidates(restarting)
            const mutation = zero.mutate(
              mutators.cloud_machine_route.heartbeat({
                version: 1,
                machine_id: firstBatch.sourceID,
                // the hostname and tailnet addresses are sealed here, so the
                // edge stores and forwards opaque strings and only an enrolled
                // client can dial them.
                tunnel_origin: encryptCloudRouteOrigin({
                  networkID: config.networkID,
                  machineID: firstBatch.sourceID,
                  epoch: currentKey.epoch,
                  contentKey: currentKey.key,
                  field: 'tunnel',
                  index: 0,
                  origin: config.tunnelOrigin,
                  randomBytes: secureRandom,
                }),
                tailscale_origins: candidates.tailscale_origins.map((origin, index) =>
                  encryptCloudRouteOrigin({
                    networkID: config.networkID,
                    machineID: firstBatch.sourceID,
                    epoch: currentKey.epoch,
                    contentKey: currentKey.key,
                    field: 'tailscale',
                    index,
                    origin,
                    randomBytes: secureRandom,
                  }),
                ),
                machine_public_key: config.encryptionPublicKey,
                encryption_key_fingerprint: config.encryptionKeyFingerprint,
                interval_ms: CLOUD_MACHINE_LEASE_INTERVAL_MS,
                daemon_state: daemonState,
                ...(sourceObservation
                  ? {
                      source_head_seq: sourceObservation.headSeq,
                      source_sequence_epoch: sourceObservation.batch.sequenceEpoch,
                    }
                  : {}),
              }),
            )
            const result = await (transition
              ? refreshCloudViewAfterServerMutation(mutation, transport) : mutation).server
            requireWriterCloudMutationSuccess(result)
            if (transition) {
              await new Promise<void>((resolve) => setTimeout(resolve, 0))
            }
            lastHeartbeatAt = Date.now()
            if (!transition || views?.routes.data.some((row) => row.machine_id === firstBatch.sourceID && row.daemon_state === daemonState)) {
              lastDaemonState = daemonState
            }
            nextHeartbeatAt = lastHeartbeatAt + CLOUD_MACHINE_LEASE_INTERVAL_MS
            if (restart && lastDaemonState === 'restarting') {
              const advertised = join(stateDir, 'daemon-restart.advertised')
              const next = advertised + '.next'
              await writeFile(next, restart.token)
              await rename(next, advertised)
            }
            // no drain certifies a route-only runtime, so the first accepted
            // lease does.
            if (routeOnly && !readinessPublished && readyFile) {
              await publishWriterReadiness(readyFile)
              readinessPublished = true
            }
            return true
          })(),
          spendingAvailable && !routeOnly
            ? enrollmentApprovals?.tick() ?? Promise.resolve({ attempted: false as const })
            : Promise.resolve({ attempted: false as const }),
        ])
        const refusal = [drained, heartbeat, approvals]
          .map((outcome) => (outcome.status === 'rejected' ? outcome.reason : undefined))
          .find((reason) => reason instanceof CloudSpendCircuitOpenError)
        if (refusal instanceof CloudSpendCircuitOpenError) {
          spendBlockedUntil = Math.max(spendBlockedUntil, refusal.retryAtMs)
          if (reportedSpendBlockUntil !== spendBlockedUntil) {
            reportedSpendBlockUntil = spendBlockedUntil
            console.error(
              `[team-machine cloud-writer] server spend circuit open; pausing metered writes until ` +
                `${new Date(spendBlockedUntil).toISOString()} while route heartbeats remain active: ` +
                refusal.message,
            )
          }
          // an older edge may still meter the heartbeat during a rolling deploy.
          // pace that refusal instead of spinning until the edge update lands.
          if (
            heartbeat.status === 'rejected' &&
            heartbeat.reason instanceof CloudSpendCircuitOpenError
          ) {
            nextHeartbeatAt = Date.now() + CLOUD_MACHINE_LEASE_INTERVAL_MS
          }
        }
        // publication and lease failures remain fatal except the spend pause.
        if (
          drained.status === 'rejected' &&
          !(drained.reason instanceof DaemonRestarting) &&
          !(drained.reason instanceof CloudSpendCircuitOpenError)
        ) {
          throw drained.reason
        }
        if (
          heartbeat.status === 'rejected' &&
          !(heartbeat.reason instanceof DaemonRestarting) &&
          !(heartbeat.reason instanceof CloudSpendCircuitOpenError)
        ) {
          throw heartbeat.reason
        }
        if (
          approvals.status === 'rejected' &&
          !(approvals.reason instanceof CloudSpendCircuitOpenError)
        ) {
          throw approvals.reason
        }
        const result = drained.status === 'fulfilled' ? drained.value : undefined
        const enrollmentApproval =
          approvals.status === 'fulfilled' ? approvals.value : { attempted: false as const }
        if (enrollmentApproval.attempted && 'error' in enrollmentApproval) {
          const reason =
            enrollmentApproval.error instanceof Error
              ? enrollmentApproval.error.message
              : 'unknown reconciliation error'
          console.error(`cloud enrollment approval reconciliation failed: ${reason}`)
        }
        if (result) {
          ackedSeq = result.ackedSeq
          nextDrainAtMs =
            Date.now() +
            cloudDrainCooldownMs(result, {
              idleMs: CLOUD_IDLE_POLL_INTERVAL_MS,
              trickleMs: CLOUD_TRICKLE_LINGER_MS,
            })
        }
        if (result?.schemaHold) {
          if (schemaHoldReason !== result.schemaHold) {
            console.error(
              `cloud outbox held for a compatible writer runtime: ${result.schemaHold}; cursor remains ${ackedSeq}`,
            )
          }
          schemaHoldReason = result.schemaHold
          // a held batch is live, but it has not proven publishing readiness.
          if (readinessPublished && readyFile) {
            await rm(readyFile, { force: true })
          }
          readinessPublished = false
        } else if (result) {
          schemaHoldReason = undefined
        }
        // The supervisor alone can be alive while this runtime rejects every
        // batch. Publish readiness only after a complete, non-failing drain.
        if (
          result &&
          !result.schemaHold &&
          !readinessPublished &&
          readyFile
        ) {
          await publishWriterReadiness(readyFile)
          readinessPublished = true
        }
        if (result || (heartbeat.status === 'fulfilled' && heartbeat.value)) {
          fleetInterface.update({
            ackedSeq,
            zero: { connected: true, lastServerContactMs: Date.now() },
          })
        }
        if (result && !result.schemaHold && !legacyCacheRetired) {
          // the JSON store rewrote the entire Zero DAG on every commit. remove
          // that reconstructible cache only after SQLite completes a live cycle.
          await rm(legacyZeroStoreRoot, { recursive: true, force: true })
          legacyCacheRetired = true
        }
        const now = Date.now()
        const waitMs =
          now < spendBlockedUntil
            ? Math.max(0, Math.min(spendBlockedUntil, nextHeartbeatAt) - now)
            : CLOUD_IDLE_POLL_INTERVAL_MS
        await waitUnlessStopping(waitMs, stopping.signal)
      }
    } finally {
      await membershipRefresh.stop()
      fleetLoopRunner.stop()
      fleetLoopView?.destroy()
      fleetViews.destroy()
      routeViews.destroy()
      gitOverviewViews.destroy()
      commandSubscription.stop()
      await zero.close()
    }
  } finally {
    capabilitySidecar?.stop()
    capabilityAuthority.close()
    fleetInterface.stop()
  }
}

// reads the coordinator's lease rows for the edge-side loop runner, which
// stands down while the coordinator actively serves the same loop id. the
// local daemon forwards participants to the coordinator, so this works from
// any machine. undefined means unknown (daemon unreachable, refusal), and the
// runner proceeds, so the probe keeps running through a coordinator outage.
async function readCoordinatorLoopRows(daemon: {
  origin: string
  headers: Readonly<Record<string, string>>
}): Promise<readonly FleetLoopRow[] | undefined> {
  try {
    const response = await fetch(`${daemon.origin}/api/fleet-loops`, {
      headers: daemon.headers,
      signal: AbortSignal.timeout(FLEET_LOOPS_ONLY_REQUEST_TIMEOUT_MS),
    })
    if (!response.ok) return undefined
    return (await response.json()) as readonly FleetLoopRow[]
  } catch {
    return undefined
  }
}

// loops-only runs this machine's fleet loops while machine policy keeps the
// cloud off. the federation coordinator holds the schedule and leases
// (src/fleet_loop_leases.rs) and applies the edge's transitions, reached
// through the local daemon, so this opens no cloud connection.
async function runFleetLoopsOnly() {
  const config = await loadCloudWriterConfig()
  const machineKey = await loadMachineDeviceKey()
  if (machineKey.keyFingerprint !== config.encryptionKeyFingerprint) {
    throw new Error(
      `cloud writer credential belongs to another machine: ${cloudWriterConfigPath()} is enrolled for encryption key ${config.encryptionKeyFingerprint}, but machine ${machineKey.deviceID} holds ${machineKey.keyFingerprint}; enroll this machine's own cloud writer`,
    )
  }
  const keyring = await loadCloudKeyring(config.keyringPath)
  const currentKey = await keyring.current()
  if (!currentKey) throw new Error('cloud writer current content key is missing')
  const daemon = (await createDaemonConnection()).local
  const transition = (op: string) => async (input: unknown): Promise<CloudMutationResult> => {
    const response = await fetch(`${daemon.origin}/api/fleet-loops/${op}`, {
      method: 'POST',
      headers: { ...daemon.headers, 'content-type': 'application/json' },
      body: JSON.stringify(input),
      signal: AbortSignal.timeout(FLEET_LOOPS_ONLY_REQUEST_TIMEOUT_MS),
    })
    if (!response.ok) throw await daemonRefusal(response, `fleet loop ${op} failed`)
    return (await response.json()) as CloudMutationResult
  }
  const runner = createFleetLoopRunner({
    networkID: config.networkID,
    machineID: machineKey.deviceID,
    keyring,
    currentKey,
    daemon,
    mutate: {
      register: transition('register'),
      claim: transition('claim'),
      heartbeat: transition('heartbeat'),
      started: transition('started'),
      finish: transition('finish'),
    },
  })
  // ready once this runtime is alive: a coordinator outage, or a coordinator
  // still on an older build during a rollout, leaves runs due and retries
  // registration instead of crash-looping this runtime.
  if (process.env.TM_CLOUD_WRITER_READY_FILE) {
    const readyFile = process.env.TM_CLOUD_WRITER_READY_FILE
    await publishWriterReadiness(readyFile)
  }
  const stopping = new AbortController()
  for (const signal of ['SIGINT', 'SIGTERM'] as const) {
    process.on(signal, () => stopping.abort())
  }
  let registered = false
  let reportedFailureAt = 0
  const reportFailure = (reason: string) => {
    if (Date.now() - reportedFailureAt < REFUSAL_LOG_WINDOW_MS) return
    reportedFailureAt = Date.now()
    console.error(`fleet loops waiting on the federation coordinator: ${reason}`)
  }
  try {
    while (!stopping.signal.aborted) {
      try {
        if (!registered) {
          const count = await runner.registerConfiguredLoops()
          registered = true
          console.error(`registered ${count} fleet recovery loop(s) with the federation coordinator`)
        }
        const response = await fetch(`${daemon.origin}/api/fleet-loops`, {
          headers: daemon.headers,
          signal: AbortSignal.timeout(FLEET_LOOPS_ONLY_REQUEST_TIMEOUT_MS),
        })
        if (!response.ok) throw await daemonRefusal(response, 'fleet loop rows failed')
        runner.tick((await response.json()) as readonly FleetLoopRow[])
      } catch (error) {
        reportFailure(error instanceof Error ? error.message : String(error))
      }
      await waitUnlessStopping(FLEET_LOOPS_ONLY_POLL_INTERVAL_MS, stopping.signal)
    }
  } finally {
    runner.stop()
  }
}

function requireWriterCloudMutationSuccess(result: Parameters<typeof requireCloudMutationSuccess>[0]) {
  const refusal = cloudSpendCircuitRefusal(result)
  if (refusal) throw refusal
  requireCloudMutationSuccess(result)
}

/**
 * Waits `ms`, or until the process is asked to stop, whichever comes first.
 *
 * A spend-circuit wait runs until midnight UTC in the worst case, so the timer
 * has to be abandonable. Otherwise SIGTERM would set a flag the loop only reads
 * hours later, and shutdown would hang for the length of the wait.
 *
 * Every wait removes its own abort listener. This is called once per loop
 * iteration, which at the idle interval is once a second for the life of the
 * process, so a subscription that outlived its wait would accumulate for days.
 */
function waitUnlessStopping(ms: number, stopping: AbortSignal) {
  if (stopping.aborted) return Promise.resolve()
  return new Promise<void>((resolve) => {
    const settle = () => {
      clearTimeout(timer)
      stopping.removeEventListener('abort', settle)
      resolve()
    }
    const timer = setTimeout(settle, ms)
    stopping.addEventListener('abort', settle, { once: true })
  })
}

async function createDaemonConnection(): Promise<{
  outbox: DaemonCloudClient
  sidecarToken: string
  local: { origin: string; headers: Readonly<Record<string, string>> }
  fleetMembership(): Promise<SignedFleetMembershipV1>
  installFleetMembership(signed: SignedFleetMembershipV1): Promise<void>
  routeCandidates(restarting?: boolean): Promise<{
    readonly tailscale_origins: readonly string[]
  }>
}> {
  const infoPath = process.env.TM_SERVE_INFO || daemonHomePath(teamMachineStateDir(), 'serve.info')
  const info = JSON.parse(await readFile(infoPath, 'utf8')) as ServeInfo
  const sidecarTokenPath = process.env.TM_CLOUD_SIDECAR_TOKEN_FILE
  if (!sidecarTokenPath) throw new Error('TM_CLOUD_SIDECAR_TOKEN_FILE is required')
  const sidecarToken = (await readFile(sidecarTokenPath, 'utf8')).trim()
  if (!/^[0-9a-f]{64}$/i.test(sidecarToken)) throw new Error('invalid cloud sidecar credential')
  const origin = `http://${loopbackAuthority(info.addr)}`
  const headers = {
    ...(info.token ? { authorization: `Bearer ${info.token}` } : {}),
    'x-team-machine-cloud-writer': sidecarToken,
  }
  async function daemonFetch(url: string, init: RequestInit) {
    try {
      return await fetch(url, init)
    } catch (error) {
      if (await daemonRestartOwner()) throw new DaemonRestarting('daemon is restarting')
      throw error
    }
  }
  let candidates = parseRouteCandidates(await (await daemonFetch(`${origin}/api/cloud/route-candidates`, { headers })).json())
  const outbox: DaemonCloudClient = {
    async getBatch(after, limit = 250) {
      const cursor = after === undefined ? '' : `&after=${after}`
      const response = await daemonFetch(`${origin}/api/cloud/rows?limit=${limit}${cursor}`, { headers })
      if (!response.ok) throw new Error(`daemon cloud rows failed: ${response.status}`)
      // The daemon supervises this sidecar out of the same build, so a missing
      // or malformed head is a protocol break rather than an older peer.
      const headSeq = Number(response.headers.get('x-team-machine-cloud-head-seq') ?? NaN)
      if (!Number.isSafeInteger(headSeq) || headSeq < 0) {
        throw new Error('daemon cloud rows omitted the outbox head sequence')
      }
      return { batch: (await response.json()) as CloudRowBatch, headSeq }
    },
    async acknowledge(sourceID, throughSeq, sequenceEpoch) {
      const response = await daemonFetch(`${origin}/api/cloud/ack`, {
        method: 'POST',
        headers: { ...headers, 'content-type': 'application/json' },
        // the epoch rides along so the daemon can refuse an acknowledgement
        // minted under numbering it has since rotated away from.
        body: JSON.stringify({ version: 1, sourceID, throughSeq, sequenceEpoch }),
      })
      if (!response.ok) throw new Error(`daemon cloud acknowledgement failed: ${response.status}`)
    },
    async reportRefused(sourceID, sessionIDs) {
      const response = await daemonFetch(`${origin}/api/cloud/refused`, {
        method: 'POST',
        headers: { ...headers, 'content-type': 'application/json' },
        body: JSON.stringify({ version: 1, sourceID, sessionIDs }),
      })
      // A refusal here means the daemon would not drop the poison rows, so
      // the next drain would serve the same refused batch again. Surface it
      // rather than looping on a report the daemon keeps refusing.
      if (!response.ok) {
        throw new Error(
          `daemon cloud refused-sessions report for ${sessionIDs.length} session(s) failed: ${response.status} ` +
            `${(await response.text()).trim()}`,
        )
      }
      console.warn(
        `cloud edge refused ${sessionIDs.length} session(s) not owned by ${sourceID}; ` +
          `the daemon drops those pending rows (${sessionIDs.join(', ')})`,
      )
    },
    async rewind(sourceID, throughSeq, sequenceEpoch) {
      const response = await daemonFetch(`${origin}/api/cloud/ack/rewind`, {
        method: 'POST',
        headers: { ...headers, 'content-type': 'application/json' },
        body: JSON.stringify({ version: 1, sourceID, throughSeq, sequenceEpoch }),
      })
      // A refusal here means the disputed rows are already compacted away, so
      // the range genuinely cannot be re-sent and `rotate-sequence-epoch` is
      // the remaining recovery. Surface it rather than looping on a rewind the
      // daemon will keep refusing.
      if (!response.ok) {
        throw new Error(
          `daemon cloud cursor rewind to ${throughSeq} failed: ${response.status} ` +
            `${(await response.text()).trim()}`,
        )
      }
      console.warn(
        `cloud edge holds only ${throughSeq} of the ${sourceID} outbox it acknowledged; ` +
          'rewound the local cursor so that range ships again',
      )
    },
  }
  return {
    outbox,
    sidecarToken,
    local: { origin, headers },
    async fleetMembership() {
      const response = await fetch(`${origin}/api/cloud/fleet-membership`, {
        headers,
      })
      if (!response.ok) throw new Error(`daemon fleet membership failed: ${response.status}`)
      return parseSignedFleetMembership(await response.json())
    },
    async installFleetMembership(signed) {
      const response = await fetch(`${origin}/api/cloud/fleet-membership`, {
        method: 'POST',
        headers: { ...headers, 'content-type': 'application/json' },
        body: JSON.stringify(signed),
      })
      if (!response.ok) throw await daemonRefusal(response, 'daemon fleet membership install failed')
    },
    async routeCandidates(restarting = false) {
      if (restarting) return candidates
      const response = await daemonFetch(`${origin}/api/cloud/route-candidates`, {
        headers,
      })
      if (!response.ok) throw new Error(`daemon route candidates failed: ${response.status}`)
      candidates = parseRouteCandidates(await response.json())
      return candidates
    },
  }
}

function parseFleetMembership(value: unknown): FleetMembership {
  if (
    !isRecord(value) ||
    value.version !== 1 ||
    typeof value.admin_identity_public_key !== 'string' ||
    !isRecord(value.snapshot)
  ) {
    throw new Error('invalid daemon fleet membership')
  }
  const snapshot = value.snapshot
  if (
    typeof snapshot.network_id !== 'string' ||
    !Array.isArray(snapshot.machines) ||
    !Number.isSafeInteger(snapshot.issued_at_ms)
  ) {
    throw new Error('invalid daemon fleet membership')
  }
  const machinePins = snapshot.machines.flatMap((entry) => {
    if (
      !isRecord(entry) ||
      entry.state !== 'active' ||
      !isRecord(entry.encryption_key)
    ) {
      return []
    }
    return [parsePinnedMachineEncryptionKey(entry.encryption_key)]
  })
  return {
    expectedMachineIDs: machinePins.map((pin) => pin.machine_id),
    observedAtMs: snapshot.issued_at_ms as number,
    networkID: snapshot.network_id,
    adminIdentityPublicKey: value.admin_identity_public_key,
    machinePins,
  }
}

function parseRouteCandidates(value: unknown) {
  if (!isRecord(value)) throw new Error('invalid daemon route candidates')
  const keys = Object.keys(value).sort()
  if (keys.length !== 2 || keys[0] !== 'tailscale_origins' || keys[1] !== 'version' || value.version !== 1) {
    throw new Error('invalid daemon route candidates')
  }
  return {
    tailscale_origins: parseOrigins(value.tailscale_origins),
  }
}

function parseOrigins(value: unknown): readonly string[] {
  if (!Array.isArray(value) || value.length > 8 || value.some((origin) => typeof origin !== 'string')) {
    throw new Error('invalid daemon route candidates')
  }
  return Object.freeze([...value])
}

function writerCapabilityStore(options: {
  machineKey: Awaited<ReturnType<typeof loadMachineDeviceKey>>
  networkID: string
  epoch: number
  contentKey: Uint8Array
}): DeviceKeyStore {
  const readOnly = () => Promise.reject(new Error('cloud writer capability key store is read-only'))
  return Object.freeze({
    availability: async () => ({
      available: false as const,
      reason: 'cloud writer keys are loaded from owner-only machine state',
    }),
    listDeviceKeys: async (deviceID: string) =>
      deviceID === options.machineKey.deviceID ? [options.machineKey] : [],
    saveDeviceKey: readOnly,
    removeDeviceKey: readOnly,
    listContentKeys: async (networkID: string) =>
      networkID === options.networkID
        ? [
            {
              version: 1 as const,
              networkID,
              epoch: options.epoch,
              key: options.contentKey.slice(),
              installedAtMs: 0,
            },
          ]
        : [],
    saveContentKey: readOnly,
    removeContentKey: readOnly,
  })
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function loopbackAuthority(addr: string) {
  const url = new URL(`http://${addr}`)
  return `127.0.0.1:${url.port}`
}

function safeStorageComponent(value: string) {
  if (!/^[a-zA-Z0-9._-]+$/.test(value) || value === '.' || value === '..') {
    throw new Error(`invalid cloud storage identity ${value}`)
  }
  return value
}
