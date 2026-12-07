import { createHash, randomBytes as nodeRandomBytes } from 'node:crypto'
import { readdir, readFile, stat } from 'node:fs/promises'
import { isAbsolute, join } from 'node:path'

import type { EncryptionKeyring } from 'limesync/client'
import type { ApiSendDelivery } from '../../../features/tm/api'

import {
  parseFleetLoopDefinition,
  parseFleetLoopRegistration,
  type FleetLoopDefinitionV1,
  type FleetLoopFinishedV1,
  type FleetLoopRegistrationV1,
  type FleetLoopRunUpdateV1,
} from '../../../features/tm/cloud/fleetLoopProtocol'
import {
  decryptFleetLoopSecret,
  encryptFleetLoopSecret,
} from '../../../features/tm/encryption/fleetLoopEnvelope'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import type { FleetLoopRow } from '../../../features/tm/zeroSchema'
import { assertOwnerOnly } from './owner-file'
import { teamMachineStateDir } from './state-paths'
import {
  refreshCloudViewAfterServerMutation,
  requireCloudMutationSuccess,
  type CloudMutationResult,
} from './writer-core'

const PROBE_TIMEOUT_MS = 25_000
const ELIGIBILITY_TIMEOUT_MS = 5_000
// a probe that ignores SIGTERM or leaves a grandchild holding its pipe must
// not keep the run alive: the lease would renew forever and no machine could
// take the loop over.
const KILL_GRACE_MS = 2_000
const OUTPUT_DRAIN_MS = 1_000
// one bound for the whole probe phase (key lookup, probe, task/alert and
// finish). a run that reaches it records a failure and releases its lease.
const RUN_DEADLINE_MS = PROBE_TIMEOUT_MS + 60_000
const LOCAL_RESPONSE_LIMIT = 262_144
const LOCAL_REQUEST_TIMEOUT_MS = 30_000
const OUTPUT_LIMIT = 64_000
// bearer tokens are minted per run, so a raw token in a receipt would both
// expose a credential and change the failure signature on every run. redact at
// the single point where child output enters the receipt.
const BEARER_TOKEN_PATTERN = /\bBearer\s+[A-Za-z0-9\-._~+/=]+/gi
const BEARER_REDACTED = 'Bearer [REDACTED]'
// the failure receipt keeps each output line's arrival time so a shared-budget
// failure still names the slow stage. bounds keep one chatty probe from
// bloating the encrypted record: the timeline renders head and tail slices.
const TIMED_LINE_LIMIT = 1_000
const TIMED_LINE_CHARS = 500
const TIMELINE_HEAD_LINES = 12
const TIMELINE_TAIL_LINES = 12
const TIMELINE_LINE_LIMIT = 160
const TIMELINE_HEADER = 'probe stages (arrival order, elapsed):'
const TASK_POLL_MS = 5_000
const CLAIM_COOLDOWN_MS = 10_000
// how long an edge-side claim decision trusts its copy of the coordinator
// rows, and how long a stood-down loop waits before rechecking.
const COORDINATOR_ROWS_TTL_MS = 60_000
// slack past the coordinator's own longest cycle before the edge treats a
// quiet coordinator row as abandoned and takes the loop over.
const COORDINATOR_STAND_DOWN_SLACK_MS = 60_000

type LocalDaemon = {
  readonly origin: string
  readonly headers: Readonly<Record<string, string>>
}

type MutationInvoker = {
  register(input: FleetLoopRegistrationV1): Promise<CloudMutationResult>
  claim(input: {
    readonly version: 1
    readonly loop_id: string
    readonly lease_token: string
  }): Promise<CloudMutationResult>
  heartbeat(input: FleetLoopRunUpdateV1): Promise<CloudMutationResult>
  started(input: {
    readonly version: 1
    readonly loop_id: string
    readonly lease_token: string
    readonly run_number: number
    readonly task_id: string
    readonly session_id: string
  }): Promise<CloudMutationResult>
  finish(input: FleetLoopFinishedV1): Promise<CloudMutationResult>
}

export function refreshFleetLoopMutations(
  mutate: MutationInvoker,
  transport: { flush(): Promise<void> },
): MutationInvoker {
  const refresh = (server: Promise<CloudMutationResult>) =>
    refreshCloudViewAfterServerMutation({ server }, transport).server
  return {
    register: (input) => refresh(mutate.register(input)),
    claim: (input) => refresh(mutate.claim(input)),
    heartbeat: (input) => refresh(mutate.heartbeat(input)),
    started: (input) => refresh(mutate.started(input)),
    finish: (input) => refresh(mutate.finish(input)),
  }
}

type FleetLoopSpecV1 = {
  readonly version: 1
  readonly loop_id: string
  readonly title: string
  readonly interval_ms: number
  readonly retry_delay_ms: number
  readonly timeout_ms: number
  readonly lease_ms: number
  readonly alert_after_failures: number
  readonly definition: FleetLoopDefinitionV1
}

type TaskRecord = {
  readonly id: string
  readonly status: string
  readonly title?: string
  readonly labels?: readonly string[]
}

type SessionView = {
  readonly live: boolean
}

export function createFleetLoopRunner(options: {
  readonly networkID: string
  readonly machineID: string
  readonly keyring: EncryptionKeyring
  readonly currentKey: { readonly epoch: number; readonly key: Uint8Array }
  readonly daemon: LocalDaemon
  readonly mutate: MutationInvoker
  readonly randomBytes?: (length: number) => Uint8Array
  readonly now?: () => number
  readonly coordinatorRows?: () => Promise<readonly FleetLoopRow[] | undefined>
}) {
  const randomBytes = options.randomBytes ?? ((length) => new Uint8Array(nodeRandomBytes(length)))
  const now = options.now ?? Date.now
  const active = new Map<string, Promise<void>>()
  const pendingClaims = new Set<Promise<void>>()
  const claiming = new Set<string>()
  const claimingUntil = new Map<string, number>()
  const stopController = new AbortController()
  let coordinatorCache: { at: number; rows: readonly FleetLoopRow[] } | undefined
  let coordinatorPending: Promise<readonly FleetLoopRow[]> | undefined
  let runnerStopped = false

  const readCoordinatorRows = (time: number): Promise<readonly FleetLoopRow[]> => {
    if (!options.coordinatorRows) return Promise.resolve([])
    if (coordinatorCache && time - coordinatorCache.at < COORDINATOR_ROWS_TTL_MS) {
      return Promise.resolve(coordinatorCache.rows)
    }
    if (!coordinatorPending) {
      const pending = options
        .coordinatorRows()
        .then((rows) => {
          const resolved = rows ?? []
          coordinatorCache = { at: now(), rows: resolved }
          return resolved
        })
        .catch(() => {
          coordinatorCache = { at: now(), rows: [] }
          return [] as const
        })
        .finally(() => {
          if (coordinatorPending === pending) coordinatorPending = undefined
        })
      coordinatorPending = pending
    }
    return coordinatorPending
  }

  return {
    async registerConfiguredLoops(directory = fleetLoopConfigDir()) {
      const registrations = await loadFleetLoopRegistrations({
        directory,
        networkID: options.networkID,
        currentKey: options.currentKey,
        randomBytes,
      })
      for (const registration of registrations) {
        requireCloudMutationSuccess(await options.mutate.register(registration))
      }
      return registrations.length
    },
    tick(rows: readonly FleetLoopRow[]) {
      if (runnerStopped) return
      const time = now()
      for (const row of rows) {
        if (!row.enabled) continue
        if (
          row.lease_owner_machine_id === options.machineID &&
          row.lease_token &&
          row.run_number > 0 &&
          (row.lease_expires_at_ms ?? 0) > time
        ) {
          const key = runKey(row)
          if (!active.has(key)) {
            const run = executeOwnedRun(row, options, randomBytes, () => runnerStopped)
              .catch((error) => {
                console.error(
                  `fleet loop ${row.loop_id} failed: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`,
                )
              })
              .finally(() => active.delete(key))
            active.set(key, run)
          }
          continue
        }
        if (
          row.next_run_at_ms > time ||
          (row.lease_expires_at_ms ?? 0) > time ||
          claiming.has(row.loop_id) ||
          (claimingUntil.get(row.loop_id) ?? 0) > time
        ) {
          continue
        }
        claiming.add(row.loop_id)
        claimingUntil.set(row.loop_id, time + CLAIM_COOLDOWN_MS)
        const claimTask = readCoordinatorRows(time)
          .then(async (coordinatorRows) => {
            if (runnerStopped) return undefined
            const checkTime = now()
            const coordinatorHolder = coordinatorServesLoop(coordinatorRows, row, checkTime)
            if (coordinatorHolder) {
              claimingUntil.set(row.loop_id, checkTime + COORDINATOR_ROWS_TTL_MS)
              console.error(
                `fleet loop ${row.loop_id} stands down: the federation coordinator serves run ${coordinatorHolder.run_number} from ${coordinatorHolder.last_machine_id ?? 'an unknown machine'}`,
              )
              return undefined
            }
            const eligible = await machineCanRun(row, options.keyring, stopController.signal)
            if (runnerStopped) return undefined
            if (!eligible) {
              claimingUntil.set(row.loop_id, now() + 60_000)
              return undefined
            }
            claimingUntil.set(row.loop_id, now() + CLAIM_COOLDOWN_MS)
            const leaseToken = encodeBase64URL(randomBytes(32))
            return options.mutate
              .claim({ version: 1, loop_id: row.loop_id, lease_token: leaseToken })
              .then(requireCloudMutationSuccess)
          })
          .catch((error) => {
            if (runnerStopped) return
            claimingUntil.set(row.loop_id, now() + CLAIM_COOLDOWN_MS)
            console.error(
              `fleet loop ${row.loop_id} eligibility or claim failed: ${error instanceof Error ? error.message : String(error)}`,
            )
          })
          .finally(() => {
            claiming.delete(row.loop_id)
            pendingClaims.delete(claimTask)
          })
        pendingClaims.add(claimTask)
      }
    },
    async settled() {
      while (pendingClaims.size > 0 || active.size > 0) {
        await Promise.allSettled([...pendingClaims, ...active.values()])
      }
    },
    stop() {
      runnerStopped = true
      stopController.abort()
      const inflight = [...pendingClaims, ...active.values()]
      active.clear()
      claiming.clear()
      claimingUntil.clear()
      return Promise.allSettled(inflight).then(() => undefined)
    },
  }
}

// failure identity for alert dedupe: the lane plus the work. the shared error survives
// runner restarts and failover, so build stack locations and replacement session ids
// do not identify a new failure.
export function fleetLoopFailureSignature(value: string) {
  return value
    // stage timings move on every run, so the appended timeline cannot take
    // part in repeat-failure identity or every recurrence alerts again.
    .replace(/\nprobe stages \(arrival order, elapsed\):[\s\S]*$/, '')
    .replace(/\n\s+at [^\n]*/g, '')
    .replace(/recovery session \S+ exited before completing task /g, 'recovery session exited before completing task ')
    .trim()
}

export function fleetLoopConfigDir() {
  return process.env.TM_FLEET_LOOP_DIR ?? join(teamMachineStateDir(), 'fleet-loops')
}

export async function loadFleetLoopRegistrations(options: {
  readonly directory: string
  readonly networkID: string
  readonly currentKey: { readonly epoch: number; readonly key: Uint8Array }
  readonly randomBytes: (length: number) => Uint8Array
}) {
  let names: string[]
  try {
    names = (await readdir(options.directory)).filter((name) => name.endsWith('.json')).sort()
  } catch (error) {
    if (isNodeError(error) && error.code === 'ENOENT') return []
    throw error
  }
  const registrations: FleetLoopRegistrationV1[] = []
  for (const name of names) {
    const path = join(options.directory, name)
    await assertOwnerOnly(path)
    const source = JSON.parse(await readFile(path, 'utf8')) as unknown
    const spec = parseFleetLoopSpec(source)
    const revision = createHash('sha256').update(canonicalJSON(spec)).digest('base64url')
    registrations.push(
      parseFleetLoopRegistration({
        version: 1,
        loop_id: spec.loop_id,
        revision,
        title: spec.title,
        definition: encryptFleetLoopSecret({
          networkID: options.networkID,
          epoch: options.currentKey.epoch,
          contentKey: options.currentKey.key,
          loopID: spec.loop_id,
          purpose: 'definition',
          sequence: 0,
          value: spec.definition,
          randomBytes: options.randomBytes,
        }),
        interval_ms: spec.interval_ms,
        retry_delay_ms: spec.retry_delay_ms,
        timeout_ms: spec.timeout_ms,
        lease_ms: spec.lease_ms,
        alert_after_failures: spec.alert_after_failures,
      }),
    )
  }
  return registrations
}

export function parseFleetLoopSpec(value: unknown): FleetLoopSpecV1 {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error('invalid fleet loop spec')
  }
  const body = value as Record<string, unknown>
  const expected = [
    'version',
    'loop_id',
    'title',
    'interval_ms',
    'retry_delay_ms',
    'timeout_ms',
    'lease_ms',
    'alert_after_failures',
    'definition',
  ]
  if (Object.keys(body).length !== expected.length || expected.some((key) => !(key in body))) {
    throw new Error('fleet loop spec contains unknown or missing fields')
  }
  const registration = parseFleetLoopRegistration({
    ...body,
    revision: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA',
    definition: {
      version: 1,
      suite: 'XChaCha20-Poly1305-HKDF-SHA256',
      network_id: 'validation',
      epoch: 1,
      loop_id: body.loop_id,
      purpose: 'definition',
      sequence: 0,
      nonce: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA',
      ciphertext: 'AA',
    },
  })
  return Object.freeze({
    version: 1,
    loop_id: registration.loop_id,
    title: registration.title,
    interval_ms: registration.interval_ms,
    retry_delay_ms: registration.retry_delay_ms,
    timeout_ms: registration.timeout_ms,
    lease_ms: registration.lease_ms,
    alert_after_failures: registration.alert_after_failures,
    definition: parseFleetLoopDefinition(body.definition),
  })
}

async function executeOwnedRun(
  row: FleetLoopRow,
  options: {
    readonly networkID: string
    readonly machineID: string
    readonly keyring: EncryptionKeyring
    readonly daemon: LocalDaemon
    readonly mutate: MutationInvoker
    readonly now?: () => number
  },
  randomBytes: (length: number) => Uint8Array,
  runnerStopped: () => boolean,
) {
  const leaseToken = row.lease_token
  if (!leaseToken) return
  const run = {
    version: 1 as const,
    loop_id: row.loop_id,
    lease_token: leaseToken,
    run_number: row.run_number,
  }
  let leaseLost = false
  let definition: FleetLoopDefinitionV1 | undefined
  let incidentRow = row
  let deadlineTimer: ReturnType<typeof setTimeout> | undefined
  const shouldStop = () => leaseLost || runnerStopped()
  try {
    requireCloudMutationSuccess(await options.mutate.heartbeat(run))
  } catch (error) {
    console.error(
      `fleet loop ${row.loop_id} discarded a stale lease before running its probe: ${error instanceof Error ? error.message : String(error)}`,
    )
    return
  }
  if (runnerStopped()) return
  const heartbeat = setInterval(
    () => {
      if (shouldStop()) return
      void options.mutate
        .heartbeat(run)
        .then(requireCloudMutationSuccess)
        .catch((error) => {
          leaseLost = true
          console.error(
            `fleet loop ${row.loop_id} lost its lease: ${error instanceof Error ? error.message : String(error)}`,
          )
        })
    },
    Math.max(10_000, Math.floor(row.lease_ms / 3)),
  )
  // the heartbeat below renews this lease for as long as the promise is
  // pending. bound the probe phase so a stuck probe or daemon call ends in a
  // recorded failure and a released lease the other machines can claim.
  deadlineTimer = setTimeout(() => {
    if (shouldStop()) return
    leaseLost = true
    console.error(
      `fleet loop ${row.loop_id} run ${row.run_number} exceeded its ${RUN_DEADLINE_MS}ms deadline on ${options.machineID}; releasing its lease`,
    )
    void finishFailed(
      incidentRow,
      definition,
      run,
      options,
      `fleet loop run exceeded its ${RUN_DEADLINE_MS}ms deadline without recording an outcome`,
      randomBytes,
    ).catch((error) => {
      console.error(
        `fleet loop ${row.loop_id} run ${row.run_number} could not record its deadline failure: ${error instanceof Error ? error.message : String(error)}`,
      )
    })
  }, RUN_DEADLINE_MS)
  try {
    const key = await options.keyring.get(row.definition.epoch)
    if (!key) throw new Error(`content key epoch ${row.definition.epoch} is unavailable`)
    const secret = decryptFleetLoopSecret({ envelope: row.definition, contentKey: key })
    definition = parseFleetLoopDefinition(secret)
    if (row.state === 'running' && row.last_task_id && row.last_session_id) {
      // a recovery run is governed by its own timeout_ms, not the probe bound.
      clearTimeout(deadlineTimer)
      deadlineTimer = undefined
      await monitorAgent(
        row,
        definition,
        run,
        options,
        key,
        randomBytes,
        shouldStop,
        () => leaseLost && !runnerStopped(),
      )
      return
    }

    const probe = await runProbe(definition)
    if (shouldStop()) return
    if (probe.exitCode === 0) {
      await recordSuccessfulRun(row, definition, run, options, key, randomBytes)
      return
    }

    const previousTask = row.last_task_id
      ? await findTask(options.daemon, row.last_task_id).catch(() => undefined)
      : undefined
    const taskID =
      previousTask && previousTask.status !== 'done' && previousTask.status !== 'canceled'
        ? previousTask.id
        : !definition.recovery_enabled &&
            row.consecutive_failures > 0 &&
            row.last_task_id &&
            !previousTask
          ? row.last_task_id
          : !definition.recovery_enabled
            ? (
                await findOpenIncidentTask(options.daemon, row)
              )?.id ?? (await createRecoveryTask(options.daemon, row, definition, probe)).id
          : (await createRecoveryTask(options.daemon, row, definition, probe)).id
    incidentRow = { ...row, last_task_id: taskID }
    if (shouldStop()) return
    if (row.consecutive_failures === 0) {
      try {
        await sendNotification(options.daemon, definition, incidentRow, {
          title: `${row.title} failed`,
          envelope: `Runner: ${options.machineID}; probe ran ${probe.startedAt} to ${probe.finishedAt}`,
          message: `${probe.summary}\n${definition.recovery_enabled ? `Starting an automatic recovery agent on ${options.machineID}.` : 'Automatic recovery is disabled.'}`,
        })
      } catch (error) {
        const message = `notification delivery failed: ${error instanceof Error ? error.message : String(error)}`
        console.error(`fleet loop ${row.loop_id} ${message}`)
        if (definition.notification_session) {
          await recordFailedRun(row, run, options, `${probe.summary}\n${message}`, randomBytes, key, taskID)
          return
        }
      }
    }
    if (!definition.recovery_enabled) {
      await recordFailedRun(row, run, options, probe.summary, randomBytes, key, taskID)
      return
    }
    const sessionID = await spawnRecoveryAgent(options.daemon, row, definition, taskID, probe)
    requireCloudMutationSuccess(
      await options.mutate.started({
        ...run,
        task_id: taskID,
        session_id: sessionID,
      }),
    )
    // a newly started recovery uses its own timeout_ms, as a resumed one does.
    clearTimeout(deadlineTimer)
    deadlineTimer = undefined
    await monitorAgent(
      { ...row, last_task_id: taskID, last_session_id: sessionID },
      definition,
      run,
      options,
      key,
      randomBytes,
      shouldStop,
      () => leaseLost && !runnerStopped(),
    )
  } catch (error) {
    if (shouldStop()) return
    await finishFailed(
      incidentRow,
      definition,
      run,
      options,
      error instanceof Error ? (error.stack ?? error.message) : String(error),
      randomBytes,
    )
  } finally {
    leaseLost = true
    clearInterval(heartbeat)
    clearTimeout(deadlineTimer)
  }
}

async function monitorAgent(
  row: FleetLoopRow,
  definition: FleetLoopDefinitionV1,
  run: FleetLoopRunUpdateV1,
  options: {
    readonly networkID: string
    readonly machineID: string
    readonly daemon: LocalDaemon
    readonly mutate: MutationInvoker
  },
  contentKey: Uint8Array,
  randomBytes: (length: number) => Uint8Array,
  shouldStop: () => boolean,
  leaseInvalidated: () => boolean,
) {
  if (!row.last_task_id || !row.last_session_id) {
    throw new Error('fleet loop running state is missing its task or session')
  }
  const deadline = Date.now() + row.timeout_ms
  while (!shouldStop()) {
    const [task, session] = await Promise.all([
      findTask(options.daemon, row.last_task_id),
      localJSON<SessionView>(
        options.daemon,
        `/api/sessions/${encodeURIComponent(row.last_session_id)}`,
      ).catch(() => undefined),
    ])
    if (task?.status === 'done') {
      const verification = await runProbe(definition)
      if (shouldStop()) return
      if (verification.exitCode === 0) {
        await recordSuccessfulRun(row, definition, run, options, contentKey, randomBytes)
      } else {
        await finishFailed(
          row,
          definition,
          run,
          options,
          [
            `recovery task ${row.last_task_id} was marked done but the production probe is still failing`,
            verification.summary,
            verification.detail,
          ]
            .filter(Boolean)
            .join('\n'),
          randomBytes,
          contentKey,
        )
      }
      return
    }
    if (Date.now() >= deadline) {
      await localJSON(
        options.daemon,
        `/api/sessions/${encodeURIComponent(row.last_session_id)}/stop`,
        {},
      ).catch(() => undefined)
      await finishFailed(
        row,
        definition,
        run,
        options,
        `recovery agent exceeded ${definition.cwd} loop timeout`,
        randomBytes,
        contentKey,
      )
      return
    }
    if (!session?.live) {
      await finishFailed(
        row,
        definition,
        run,
        options,
        `recovery session ${row.last_session_id} exited before completing task ${row.last_task_id}`,
        randomBytes,
        contentKey,
      )
      return
    }
    await delay(TASK_POLL_MS)
  }
  if (leaseInvalidated()) {
    await localJSON(
      options.daemon,
      `/api/sessions/${encodeURIComponent(row.last_session_id)}/stop`,
      {},
    ).catch(() => undefined)
  }
}

async function recordSuccessfulRun(
  row: FleetLoopRow,
  definition: FleetLoopDefinitionV1,
  run: FleetLoopRunUpdateV1,
  options: {
    readonly machineID: string
    readonly mutate: MutationInvoker
    readonly daemon: LocalDaemon
    readonly networkID: string
  },
  contentKey: Uint8Array,
  randomBytes: (length: number) => Uint8Array,
) {
  // recovery closes the failure notification; healthy loops stay quiet.
  if (row.consecutive_failures > 0) {
    try {
      await sendNotification(options.daemon, definition, row, {
        title: `${row.title} recovered`,
        message: `Production probe passed on ${options.machineID} after ${row.consecutive_failures} consecutive ${row.consecutive_failures === 1 ? 'failure' : 'failures'}.`,
      })
    } catch (error) {
      const message = `recovery notification delivery failed: ${error instanceof Error ? error.message : String(error)}`
      // the probe is green, so the loop is healthy whether or not the consumer
      // hears about it. recording a failure here kept consecutive_failures above
      // zero and retried the same undeliverable notice every interval forever.
      console.error(`fleet loop ${row.loop_id} ${message}`)
    }
  }
  requireCloudMutationSuccess(await options.mutate.finish({ ...run, outcome: 'succeeded' }))
  console.error(`fleet loop ${row.loop_id} run ${row.run_number} probe passed on ${options.machineID}`)
}

async function finishFailed(
  row: FleetLoopRow,
  definition: FleetLoopDefinitionV1 | undefined,
  run: FleetLoopRunUpdateV1,
  options: {
    readonly networkID: string
    readonly machineID: string
    readonly daemon: LocalDaemon
    readonly mutate: MutationInvoker
    readonly keyring?: EncryptionKeyring
  },
  message: string,
  randomBytes: (length: number) => Uint8Array,
  knownKey?: Uint8Array,
) {
  const key = knownKey ?? (await options.keyring?.get(row.definition.epoch))
  if (!key) throw new Error(`content key epoch ${row.definition.epoch} is unavailable`)
  let previousMessage: string | undefined
  if (row.last_error && row.consecutive_failures >= row.alert_after_failures) {
    const previousKey = row.last_error.epoch === row.definition.epoch
      ? key
      : await options.keyring?.get(row.last_error.epoch)
    if (previousKey) {
      try {
        const previous = decryptFleetLoopSecret({ envelope: row.last_error, contentKey: previousKey })
        if (typeof previous === 'string') previousMessage = previous
      } catch {
        // an unreadable previous error cannot establish a duplicate.
      }
    }
  }
  const repeated =
    previousMessage !== undefined &&
    fleetLoopFailureSignature(previousMessage) === fleetLoopFailureSignature(message)
  // an unreadable definition cannot authorize a notification destination.
  if (definition && row.consecutive_failures + 1 >= row.alert_after_failures && !repeated) {
    try {
      await sendNotification(options.daemon, definition, row, {
        title: `${row.title} recovery failed`,
        message: `${message.slice(0, 800)}\nAnother machine may retry after the recovery delay.`,
        sessionID: row.last_session_id ?? undefined,
      })
    } catch (error) {
      message += `\nNotification delivery failed: ${error instanceof Error ? error.message : String(error)}`
    }
  }
  await recordFailedRun(row, run, options, message, randomBytes, key, row.last_task_id ?? undefined)
}

async function recordFailedRun(
  row: FleetLoopRow,
  run: FleetLoopRunUpdateV1,
  options: {
    readonly networkID: string
    readonly machineID: string
    readonly mutate: MutationInvoker
    readonly keyring?: EncryptionKeyring
  },
  message: string,
  randomBytes: (length: number) => Uint8Array,
  knownKey?: Uint8Array,
  taskID?: string,
) {
  // record failed runs so repeated retries remain visible.
  console.error(
    `fleet loop ${row.loop_id} run ${row.run_number} failed on ${options.machineID}: ${failedRunLogExcerpt(message)}`,
  )
  const key = knownKey ?? (await options.keyring?.get(row.definition.epoch))
  if (!key) throw new Error(`content key epoch ${row.definition.epoch} is unavailable`)
  const error = encryptFleetLoopSecret({
    networkID: options.networkID,
    epoch: row.definition.epoch,
    contentKey: key,
    loopID: row.loop_id,
    purpose: 'error',
    sequence: row.run_number,
    value: message.slice(0, 262_144),
    randomBytes,
  })
  requireCloudMutationSuccess(
    await options.mutate.finish({
      ...run,
      outcome: 'failed',
      error,
      ...(taskID === undefined ? {} : { task_id: taskID }),
    }),
  )
}

// a probe summary leads with its exit and trails the probe output, so the
// first line can name a passing stage while the stage that explains the exit
// sits at the tail. the runtimes append framing after the error (stack
// frames, code snippets, version banners) that names the runtime rather than
// the failure, so the log keeps the head and the last line that explains it.
// the excerpt only reorders message content, never outside of it.
const RUN_FRAME_LINE = /^\s*(at\s|\^+|\d+\s*\||bun v\d)/i

function failedRunLogExcerpt(message: string): string {
  const lines = message
    .split('\n')
    .map((line) => line.replace(/\r/g, '').trim())
    .filter((line) => line.length > 0)
  const head = (lines[0] ?? '').slice(0, 400)
  let tail: string | undefined
  for (let index = lines.length - 1; index >= 1; index--) {
    // timed timeline entries carry an arrival prefix; judge the content, so a
    // trailing framing line cannot become the tail through its timestamp.
    if (!RUN_FRAME_LINE.test(lines[index].replace(/^\+\d+\.\d+s /, ''))) {
      tail = lines[index]
      break
    }
  }
  if (tail === undefined || tail === lines[0]) return head
  const stages = stageDigest(message)
  return `${head}${stages ? ` ... stages ${stages}` : ''} ... ${tail.slice(0, 200)}`
}

// the single-line log cannot carry the whole timeline, so it compresses the
// timed stages to a digest: arrival order, elapsed, framing dropped. enough to
// see which stage spent the shared budget.
const TIMED_ENTRY_PATTERN = /^\+(\d+\.\d+)s (.*)$/

function stageDigest(message: string): string | undefined {
  const marker = `\n${TIMELINE_HEADER}\n`
  const start = message.indexOf(marker)
  if (start === -1) return undefined
  const entries: string[] = []
  for (const raw of message.slice(start + marker.length).split('\n')) {
    const match = TIMED_ENTRY_PATTERN.exec(raw.trim())
    if (!match) continue
    const content = match[2].trim()
    if (content.length === 0 || RUN_FRAME_LINE.test(content)) continue
    entries.push(`+${match[1]}s ${content.slice(0, 48)}`)
  }
  if (entries.length === 0) return undefined
  const shown =
    entries.length <= 12
      ? entries
      : [...entries.slice(0, 8), `+${entries.length - 12} more`, ...entries.slice(-4)]
  return shown.join(' | ').slice(0, 400)
}

async function runProbe(definition: FleetLoopDefinitionV1) {
  const cwd = expandCwd(definition.cwd)
  const startedAt = new Date().toISOString()
  const result = await runCommand(definition.probe_command, cwd, PROBE_TIMEOUT_MS)
  return {
    ...result,
    startedAt,
    finishedAt: new Date().toISOString(),
    summary:
      result.exitCode === 0
        ? 'Production probe passed.'
        : `Production probe exited ${result.exitCode} (${result.termination})${result.detail ? `: ${result.detail.slice(-800)}` : '.'}${formatStageTimeline(result.timeline, result.droppedTimelineLines)}`,
  }
}

function redactSecrets(value: string): string {
  return value.replace(BEARER_TOKEN_PATTERN, BEARER_REDACTED)
}

type TimedLine = {
  readonly elapsedMs: number
  readonly line: string
}

// every line keeps its arrival time even past the text bound, so a verbose
// child still leaves an attributable stage timeline. head and tail slices keep
// both the slow early stage and the failing one.
function formatStageTimeline(lines: readonly TimedLine[], droppedLines = 0): string {
  if (lines.length === 0) return ''
  const rendered = lines.map(
    (entry) => `+${(entry.elapsedMs / 1000).toFixed(1)}s ${entry.line.slice(0, TIMELINE_LINE_LIMIT)}`,
  )
  const shown =
    rendered.length <= TIMELINE_HEAD_LINES + TIMELINE_TAIL_LINES && droppedLines === 0
      ? rendered
      : [
          ...rendered.slice(0, TIMELINE_HEAD_LINES),
          `… (+${rendered.length - TIMELINE_HEAD_LINES - TIMELINE_TAIL_LINES + droppedLines} more lines)`,
          ...rendered.slice(-TIMELINE_TAIL_LINES),
        ]
  return `\n${TIMELINE_HEADER}\n${shown.join('\n')}`
}

async function runCommand(
  command: readonly string[],
  cwd: string,
  timeoutMs: number,
  signal?: AbortSignal,
) {
  if (signal?.aborted) {
    return {
      exitCode: -1,
      detail: '',
      deadlineFired: false,
      signal: null,
      termination: 'runner stopped before command started',
      timeline: [] as TimedLine[],
      droppedTimelineLines: 0,
    }
  }
  const child = Bun.spawn([...command], {
    cwd,
    stdout: 'pipe',
    stderr: 'pipe',
  })
  // keep stage timings so slow sections can be identified.
  const startMs = Date.now()
  let releaseDrain: () => void = () => undefined
  const release = new Promise<void>((resolve) => {
    releaseDrain = resolve
  })
  const stdoutReading = readTimedText(child.stdout, startMs, release)
  const stderrReading = readTimedText(child.stderr, startMs, release)
  let deadlineFired = false
  let killTimer: ReturnType<typeof setTimeout> | undefined
  const killChild = () => {
    child.kill()
    // a probe that traps SIGTERM still has to end, or its run can never
    // record an outcome. SIGKILL cannot be trapped.
    if (!killTimer) {
      killTimer = setTimeout(() => child.kill(9), KILL_GRACE_MS)
    }
  }
  const timer = setTimeout(() => {
    deadlineFired = true
    killChild()
  }, timeoutMs)
  const onAbort = () => {
    killChild()
  }
  signal?.addEventListener('abort', onAbort, { once: true })
  if (signal?.aborted) killChild()
  try {
    const exitCode = await child.exited
    clearTimeout(timer)
    clearTimeout(killTimer)
    releaseDrain()
    // a descendant can hold the inherited pipes open after the probe exits.
    // stop draining them after a grace instead of waiting on the run forever.
    const [stdout, stderr] = await Promise.all([stdoutReading, stderrReading])
    const detail = [redactSecrets(stdout.text.trim()), redactSecrets(stderr.text.trim())]
      .filter(Boolean)
      .join('\n')
      .slice(-OUTPUT_LIMIT)
    const timeline = [...stdout.lines, ...stderr.lines].sort(
      (a, b) => a.elapsedMs - b.elapsedMs,
    )
    const droppedTimelineLines = stdout.droppedLines + stderr.droppedLines
    const exitSignal = child.signalCode
    // a signal or shell-style exit code cannot identify its sender.
    const termination = [
      deadlineFired ? `runner deadline fired after ${timeoutMs}ms` : 'runner deadline did not fire',
      `exit code ${exitCode}`,
      exitSignal ? `signal ${exitSignal}; sender unknown` : 'no signal observed',
    ].join('; ')
    return {
      exitCode,
      detail,
      deadlineFired,
      signal: exitSignal,
      termination,
      timeline,
      droppedTimelineLines,
    }
  } finally {
    // if the exit wait threw, still let the pipe readers finish on their
    // grace instead of pinning on an inherited descriptor.
    signal?.removeEventListener('abort', onAbort)
    releaseDrain()
    clearTimeout(timer)
    clearTimeout(killTimer)
  }
}

async function createRecoveryTask(
  daemon: LocalDaemon,
  row: FleetLoopRow,
  definition: FleetLoopDefinitionV1,
  probe: { readonly exitCode: number; readonly detail: string; readonly summary: string },
) {
  const body = [
    `Fleet loop: ${row.loop_id}`,
    `Failed probe: ${redactSecrets(definition.probe_command.join(' '))}`,
    '',
    probe.summary,
    probe.detail,
    '',
    definition.recovery_enabled
      ? 'The recovery agent must reproduce the failure, fix its owning layer, validate the real runtime, deploy only when authorized by the loop prompt, and mark this task done only after the probe is green.'
      : definition.notification_session
        ? `The standing consumer ${definition.notification_session} owns this incident. Keep this task open until it investigates the failure and the production probe is green.`
        : 'Automatic recovery is disabled. Keep this task open until a human investigates the failure and the production probe is green.',
  ].join('\n')
  return localJSON<{ readonly id: string }>(daemon, '/api/tasks', {
    title: `${definition.recovery_enabled ? 'Recover' : 'Investigate'} ${row.title}`,
    body,
    status: 'open',
    assignees: definition.notification_session ? [definition.notification_session] : [],
    labels: ['fleet-loop', row.loop_id],
    priority: 4,
    cwd: expandCwd(definition.cwd),
  })
}

async function spawnRecoveryAgent(
  daemon: LocalDaemon,
  row: FleetLoopRow,
  definition: FleetLoopDefinitionV1,
  taskID: string,
  probe: { readonly detail: string; readonly summary: string },
) {
  const prompt = [
    definition.recovery_prompt.trim(),
    '',
    'Automatic incident context:',
    `- Fleet loop: ${row.loop_id}`,
    `- Run: ${row.run_number}`,
    `- Probe command: ${redactSecrets(definition.probe_command.join(' '))}`,
    `- Probe result: ${probe.summary}`,
    probe.detail ? `- Output:\n${probe.detail}` : '',
    '',
    'Use the linked Team Machine task as the durable source of truth. Mark it done only after the production probe passes. If this machine cannot finish, leave evidence on the task so the next elected machine can continue.',
  ]
    .filter(Boolean)
    .join('\n')
  const response = await localJSON<{
    readonly session_id: string
  }>(daemon, '/api/spawn', {
    cwd: expandCwd(definition.cwd),
    command: [],
    agent: definition.agent,
    options: {
      ...(definition.model ? { model: definition.model } : {}),
      ...(definition.effort ? { effort: definition.effort } : {}),
    },
    prompt_override: prompt,
    slug: `loop-${row.loop_id}`.slice(0, 120),
    task: taskID,
  })
  if (!response.session_id) throw new Error('daemon spawn returned no session id')
  return response.session_id
}

async function findTask(daemon: LocalDaemon, taskID: string) {
  const tasks = await localJSON<readonly TaskRecord[]>(
    daemon,
    `/api/tasks?id=${encodeURIComponent(taskID)}`,
  )
  return tasks.find((task) => task.id === taskID)
}

async function findOpenIncidentTask(daemon: LocalDaemon, row: FleetLoopRow) {
  const query = new URLSearchParams({
    title: `Investigate ${row.title}`,
    label: row.loop_id,
    open: 'true',
  })
  const tasks = await localJSON<readonly TaskRecord[]>(daemon, `/api/tasks?${query}`)
  return tasks.find(
    (task) =>
      task.status !== 'done' &&
      task.status !== 'canceled' &&
      task.title === `Investigate ${row.title}` &&
      task.labels?.includes('fleet-loop') === true &&
      task.labels?.includes(row.loop_id) === true,
  )
}

async function sendNotification(
  daemon: LocalDaemon,
  definition: FleetLoopDefinitionV1,
  row: FleetLoopRow,
  alert: {
    readonly title: string
    readonly message: string
    readonly sessionID?: string
    // who ran the probe and when. appended to the delivered text only: the
    // dedupe identity (client_message_id, /api/alerts digest) never sees it.
    readonly envelope?: string
  },
) {
  if (definition.notification_session) {
    const delivery = await localJSON<ApiSendDelivery>(
      daemon,
      `/api/sessions/${encodeURIComponent(definition.notification_session)}/send`,
      {
        text: [
          alert.title,
          `Fleet loop: ${row.loop_id}`,
          row.last_task_id ? `Task: ${row.last_task_id}` : '',
          alert.message,
          alert.envelope,
        ].filter(Boolean).join('\n'),
        enter: true,
        source_session: `fleet-loop:${row.loop_id}`,
        client_message_id: `fleet-loop:${row.loop_id}:${row.run_number}:${createHash('sha256').update(alert.title).digest('hex')}`,
      },
    )
    switch (delivery?.status) {
      case 'delivered':
      case 'inserted':
      case 'task_note':
      case 'queued_mid_turn':
      case 'already_delivered':
      case 'pending_startup':
      case 'pending_busy':
      case 'pending_question':
      case 'pending_human_attached':
      case 'pending_provider_limit':
      case 'pending_offline':
      case 'throttled':
        return
      default: {
        const reason = delivery && typeof delivery === 'object' && 'reason' in delivery
          ? delivery.reason
          : undefined
        throw new Error(`fleet loop consumer ${definition.notification_session} refused delivery: ${delivery?.status ?? 'missing status'}${reason ? ` (${reason})` : ''}`)
      }
    }
  }
  await localJSON(daemon, '/api/alerts', {
    title: alert.title.slice(0, 120),
    message: alert.message.slice(0, 1_000),
    tier: 'strong',
    ...(alert.sessionID ? { session_id: alert.sessionID } : {}),
  })
}

async function localJSON<T = unknown>(
  daemon: LocalDaemon,
  path: string,
  body?: unknown,
): Promise<T> {
  const response = await fetch(`${daemon.origin}${path}`, {
    method: body === undefined ? 'GET' : 'POST',
    headers: {
      ...daemon.headers,
      ...(body === undefined ? {} : { 'content-type': 'application/json' }),
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    signal: AbortSignal.timeout(LOCAL_REQUEST_TIMEOUT_MS),
  })
  if (!response.ok) {
    const message = (await response.text()).slice(0, 1_000)
    throw new Error(
      `local daemon ${path} failed: ${response.status}${message ? ` ${message}` : ''}`,
    )
  }
  const bytes = new Uint8Array(await response.arrayBuffer())
  if (bytes.byteLength > LOCAL_RESPONSE_LIMIT) {
    throw new Error(`local daemon ${path} response exceeded ${LOCAL_RESPONSE_LIMIT} bytes`)
  }
  if (bytes.byteLength === 0) return undefined as T
  return JSON.parse(new TextDecoder().decode(bytes)) as T
}

async function readTimedText(
  stream: ReadableStream<Uint8Array>,
  startMs: number,
  release: Promise<void>,
): Promise<{ text: string; lines: TimedLine[]; droppedLines: number }> {
  const reader = stream.getReader()
  const chunks: Uint8Array[] = []
  const lines: TimedLine[] = []
  let size = 0
  let drained = false
  let droppedLines = 0
  let carry = ''
  const decoder = new TextDecoder('utf-8')
  const pushLine = (raw: string, elapsedMs: number) => {
    const line = raw.replace(/\r/g, '').trim()
    if (line.length === 0) return
    if (lines.length >= TIMED_LINE_LIMIT) {
      droppedLines += 1
      return
    }
    lines.push({ elapsedMs, line: redactSecrets(line.slice(0, TIMED_LINE_CHARS)) })
  }
  const reading = (async () => {
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      const elapsedMs = Date.now() - startMs
      if (size < OUTPUT_LIMIT) {
        const remaining = OUTPUT_LIMIT - size
        const chunk = value.byteLength > remaining ? value.slice(0, remaining) : value
        chunks.push(chunk)
        size += chunk.byteLength
      }
      carry += decoder.decode(value, { stream: true })
      const parts = carry.split('\n')
      carry = parts.pop() ?? ''
      for (const part of parts) pushLine(part, elapsedMs)
    }
    pushLine(carry + decoder.decode(), Date.now() - startMs)
  })()
    .catch(() => undefined)
    .finally(() => {
      drained = true
    })
  let timer: ReturnType<typeof setTimeout> | undefined
  await Promise.race([
    reading,
    release.then(
      () =>
        new Promise<void>((resolve) => {
          if (drained) resolve()
          else timer = setTimeout(resolve, OUTPUT_DRAIN_MS)
        }),
    ),
  ])
  clearTimeout(timer)
  // the probe may have started a child that inherited this pipe and outlived
  // it. stop reading rather than pinning the run open on that descriptor.
  if (!drained) await reader.cancel().catch(() => undefined)
  const output = new Uint8Array(size)
  let offset = 0
  for (const chunk of chunks) {
    output.set(chunk, offset)
    offset += chunk.byteLength
  }
  return {
    text: new TextDecoder('utf-8', { fatal: false }).decode(output),
    lines,
    droppedLines,
  }
}

function canonicalJSON(value: FleetLoopSpecV1) {
  return JSON.stringify({
    version: value.version,
    loop_id: value.loop_id,
    title: value.title,
    interval_ms: value.interval_ms,
    retry_delay_ms: value.retry_delay_ms,
    timeout_ms: value.timeout_ms,
    lease_ms: value.lease_ms,
    alert_after_failures: value.alert_after_failures,
    definition: {
      version: value.definition.version,
      cwd: value.definition.cwd,
      eligibility_command: value.definition.eligibility_command,
      probe_command: value.definition.probe_command,
      recovery_enabled: value.definition.recovery_enabled,
      recovery_prompt: value.definition.recovery_prompt,
      agent: value.definition.agent,
      ...(value.definition.model ? { model: value.definition.model } : {}),
      ...(value.definition.effort ? { effort: value.definition.effort } : {}),
      ...(value.definition.notification_session
        ? { notification_session: value.definition.notification_session }
        : {}),
    },
  })
}

function expandCwd(cwd: string) {
  const expanded =
    cwd === '~'
      ? process.env.HOME
      : cwd.startsWith('~/')
        ? process.env.HOME
          ? join(process.env.HOME, cwd.slice(2))
          : undefined
        : cwd
  if (!expanded || !isAbsolute(expanded)) {
    throw new Error(`fleet loop cwd must resolve to an absolute path: ${cwd}`)
  }
  return expanded
}

function runKey(row: FleetLoopRow) {
  return `${row.loop_id}:${row.run_number}:${row.lease_token}`
}

// one loop id must have one lease authority. the coordinator store and the
// edge table cannot see each other, so while the coordinator side shows fresh
// activity for a loop the edge side stands down instead of running a second
// copy. a quiet coordinator row reads as abandoned and the edge takes over,
// which also covers a coordinator outage: its runners cannot claim either.
function coordinatorServesLoop(
  coordinatorRows: readonly FleetLoopRow[],
  row: FleetLoopRow,
  now: number,
): FleetLoopRow | undefined {
  const other = coordinatorRows.find((candidate) => candidate.loop_id === row.loop_id)
  if (!other || !other.enabled || other.run_number === 0) return undefined
  const cycleMs = Math.max(other.interval_ms, other.retry_delay_ms)
  if (now - other.updated_at_ms < 2 * cycleMs + other.lease_ms + COORDINATOR_STAND_DOWN_SLACK_MS) {
    return other
  }
  return undefined
}

async function machineCanRun(
  row: FleetLoopRow,
  keyring: EncryptionKeyring,
  signal?: AbortSignal,
) {
  const key = await keyring.get(row.definition.epoch)
  if (!key) {
    if (signal?.aborted) return false
    // a re-registered definition can move to an epoch this machine has not
    // received yet. say so on the skip channel, or the writer log shows one
    // skip and then silence while the runner keeps evaluating every minute.
    console.error(
      `fleet loop ${row.loop_id} skipped this machine because content key epoch ${row.definition.epoch} is unavailable`,
    )
    return false
  }
  const secret = decryptFleetLoopSecret({ envelope: row.definition, contentKey: key })
  const definition = parseFleetLoopDefinition(secret)
  const cwd = expandCwd(definition.cwd)
  try {
    if (!(await stat(cwd)).isDirectory()) {
      if (signal?.aborted) return false
      console.error(
        `fleet loop ${row.loop_id} skipped this machine because its eligibility directory is not a directory: ${cwd}`,
      )
      return false
    }
  } catch {
    if (signal?.aborted) return false
    console.error(
      `fleet loop ${row.loop_id} skipped this machine because its eligibility directory is unavailable: ${cwd}`,
    )
    return false
  }
  const eligibility = await runCommand(
    definition.eligibility_command,
    cwd,
    ELIGIBILITY_TIMEOUT_MS,
    signal,
  )
  if (signal?.aborted) return false
  if (eligibility.exitCode === 0) return true
  console.error(
    `fleet loop ${row.loop_id} skipped this machine because its eligibility command failed (${eligibility.termination})${eligibility.detail ? `: ${eligibility.detail.slice(-800)}` : ''}`,
  )
  return false
}

function isNodeError(error: unknown): error is NodeJS.ErrnoException {
  return error instanceof Error && 'code' in error
}

function delay(ms: number) {
  return new Promise<void>((resolve) => setTimeout(resolve, ms))
}
