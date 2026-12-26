import { constants } from 'node:fs'
import { open, readFile } from 'node:fs/promises'

import {
  cloudCommandReturnsResult,
  isTaskWriteMutation,
  parseCloudCommandAcknowledgement,
  type CloudCommandAcknowledgementV1,
  type CloudCommandEnvelopeV1,
  type CloudCommandKind,
} from '../../../features/tm/cloud/controlProtocol'
import { parseCapabilityRequest } from '../../../features/tm/cloud/capabilityRequest'
import {
  CLOUD_COMMAND_CLOCK_SKEW_MS,
  CLOUD_COMMAND_MAX_LIFETIME_MS,
  decryptCloudCommand,
  encryptCloudCommandResult,
  type CloudCommandJSON,
} from '../../../features/tm/encryption/commandEnvelope'
import type { MachineCapabilityAuthority } from './capability-authority'
import { assertOwnerOnly, writeOwnerOnlyJSON } from './owner-file'

const COMMAND_RESULT_MAX_BYTES = 262_144

export type DaemonMachineClient = {
  applyCommand(
    command: CloudCommandEnvelopeV1,
    payload: CloudCommandJSON,
    requestingDeviceID: string,
  ): Promise<CloudCommandJSON | void>
}

export type AppliedCommandStore = {
  get(commandID: string): CloudCommandAcknowledgementV1 | undefined
  ensureCapacity(expiresAtMs: number, nowMs: number): Promise<void>
  mark(
    acknowledgement: CloudCommandAcknowledgementV1,
    expiresAtMs: number,
  ): Promise<void>
}

export type AddressedCloudCommand = {
  readonly requesting_device_id: string
  readonly envelope: CloudCommandEnvelopeV1
}

export function createCloudCommandProcessor(options: {
  networkID: string
  machineID: string
  epoch: number
  contentKey: Uint8Array
  daemon: Pick<DaemonMachineClient, 'applyCommand'>
  applied: AppliedCommandStore
  randomBytes: (length: number) => Uint8Array
  acknowledge(acknowledgement: CloudCommandAcknowledgementV1): Promise<void>
  now?: () => number
}) {
  // independent authority and ordinary drains may apply concurrently. keep
  // pruning and receipt writes ordered without holding storage across RPCs.
  let ledger: Promise<unknown> = Promise.resolve()
  const withLedger = (operation: () => Promise<void>) => {
    const next = ledger.then(operation)
    ledger = next.catch(() => {})
    return next
  }
  return {
    async apply(item: AddressedCloudCommand) {
      const envelope = item.envelope
      const acknowledgement = { version: 1 as const, command_id: envelope.command_id }
      const storedAcknowledgement = options.applied.get(envelope.command_id)
      if (storedAcknowledgement) {
        await options.acknowledge(storedAcknowledgement)
        return
      }

      let payload: CloudCommandJSON
      let appliedAcknowledgement: CloudCommandAcknowledgementV1
      try {
        assertCommandRoute(
          envelope,
          item.requesting_device_id,
          options.networkID,
          options.machineID,
          options.epoch,
        )
        payload = decryptCloudCommand({ envelope, contentKey: options.contentKey })
        const now = (options.now ?? Date.now)()
        assertCommandFreshness(envelope, now)
        await withLedger(() => options.applied.ensureCapacity(envelope.expires_at_ms, now))
        assertCommandFreshness(envelope, (options.now ?? Date.now)())
      } catch (error) {
        await options.acknowledge({
          ...acknowledgement,
          status:
            error instanceof ExpiredCloudCommandError
              ? 'expired'
              : 'failed',
          ...(error instanceof ExpiredCloudCommandError
            ? {}
            : { error: commandErrorMessage(error) }),
        })
        return
      }
      let daemonApplied = false
      try {
        if (typeof item.requesting_device_id !== 'string' || !item.requesting_device_id) {
          throw new Error('cloud command requesting device is missing')
        }
        const resultPayload = await options.daemon.applyCommand(
          envelope,
          payload,
          item.requesting_device_id,
        )
        daemonApplied = true
        if (cloudCommandReturnsResult(envelope.kind) !== (resultPayload !== undefined)) {
          throw new Error('cloud command result shape does not match its kind')
        }
        appliedAcknowledgement = {
          ...acknowledgement,
          status: 'applied',
          ...(resultPayload === undefined
            ? {}
            : {
                result: encryptCloudCommandResult({
                  networkID: options.networkID,
                  epoch: options.epoch,
                  contentKey: options.contentKey,
                  commandID: envelope.command_id,
                  machineID: options.machineID,
                  recipientDeviceID: item.requesting_device_id,
                  payload: resultPayload,
                  randomBytes: options.randomBytes,
                }),
              }),
        }
      } catch (error) {
        if (error instanceof RetryCloudCommandError) throw error
        // the daemon already answered success, so a result that cannot be
        // packaged leaves the outcome unconfirmed instead of a refusal.
        if (daemonApplied) {
          throw new RetryCloudCommandError(
            `applied cloud command result could not be packaged: ${commandErrorMessage(error)}`,
          )
        }
        await options.acknowledge({
          ...acknowledgement,
          status: 'failed',
          error: commandErrorMessage(error),
        })
        return
      }
      try {
        await withLedger(() => options.applied.mark(appliedAcknowledgement, envelope.expires_at_ms))
      } catch (error) {
        throw new RetryCloudCommandError(
          `persist applied cloud command failed: ${error instanceof Error ? error.message : error}`,
        )
      }
      await options.acknowledge(appliedAcknowledgement)
    },
  }
}

function assertCommandFreshness(envelope: CloudCommandEnvelopeV1, now: number) {
  if (!Number.isSafeInteger(now) || now <= 0) {
    throw new Error('cloud command clock is unavailable')
  }
  if (
    envelope.expires_at_ms - envelope.issued_at_ms > CLOUD_COMMAND_MAX_LIFETIME_MS ||
    envelope.issued_at_ms > now + CLOUD_COMMAND_CLOCK_SKEW_MS ||
    envelope.expires_at_ms <= now
  ) {
    throw new ExpiredCloudCommandError('cloud command is outside its authenticated lifetime')
  }
}

function assertCommandRoute(
  envelope: CloudCommandEnvelopeV1,
  requestingDeviceID: string,
  networkID: string,
  machineID: string,
  epoch: number,
) {
  if (
    envelope.network_id !== networkID ||
    envelope.requesting_device_id !== requestingDeviceID ||
    envelope.machine_id !== machineID ||
    envelope.epoch !== epoch
  ) {
    throw new Error('cloud command route or key epoch mismatch')
  }
}

export function createDaemonMachineClient(options: {
  origin: string
  headers: Readonly<Record<string, string>>
  capabilityAuthority: Pick<MachineCapabilityAuthority, 'mint'>
  fetch?: typeof fetch
}): DaemonMachineClient {
  const request = options.fetch ?? fetch
  const daemonOrigin = options.origin
  const daemonHeaders = options.headers
  const call = async (callOptions: {
    method?: 'GET' | 'POST' | 'PUT'
    path: string
    requestingDeviceID?: string
    payload?: unknown
    result?: boolean
    pendingSpawn?: boolean
    worktreeResult?: boolean
    daemonErrorResult?: boolean
    messengerOrigin?: string
    respawnOrigin?: string
  }): Promise<CloudCommandJSON | void> => {
    let response: Response
    try {
      response = await request(`${daemonOrigin}${callOptions.path}`, {
        method: callOptions.method ?? 'POST',
        headers: {
          ...daemonHeaders,
          ...(callOptions.messengerOrigin ? { 'x-team-machine-messenger-origin': callOptions.messengerOrigin } : {}),
          ...(callOptions.respawnOrigin ? { 'x-team-machine-respawn-origin': callOptions.respawnOrigin } : {}),
          ...(callOptions.requestingDeviceID
            ? { 'x-team-machine-cloud-device': callOptions.requestingDeviceID }
            : {}),
          ...(callOptions.payload === undefined ? {} : { 'content-type': 'application/json' }),
        },
        ...(callOptions.payload === undefined ? {} : { body: JSON.stringify(callOptions.payload) }),
      })
    } catch (error) {
      throw new RetryCloudCommandError(
        `local daemon command request failed: ${error instanceof Error ? error.message : error}`,
      )
    }
    if (callOptions.pendingSpawn && response.status === 504) {
      // a known session owns this launch even while startup exceeds the HTTP
      // budget. token-only and unreadable answers remain unconfirmed.
      try {
        const failure = await readBoundedJSON(response)
        const error = isRecord(failure) ? failure.error : undefined
        const data = isRecord(error) ? error.data : undefined
        if (
          isRecord(error) && error.code === 'deadline_exceeded' &&
          isRecord(data) && typeof data.pending_session_id === 'string' &&
          data.pending_session_id.trim()
        ) {
          return { session_id: data.pending_session_id }
        }
      } catch {
        // an absent receipt cannot prove that the daemon refused the launch.
      }
      throw new RetryCloudCommandError(`local daemon command failed: ${response.status}`)
    }
    if (!response.ok && callOptions.daemonErrorResult) {
      // an answered unknown outcome must retain its status across the carrier.
      let body: CloudCommandJSON
      try {
        body = await readBoundedJSON(response)
      } catch {
        throw new RetryCloudCommandError('daemon response is unreadable; retain request id')
      }
      return { daemon_error: { status: response.status, body } }
    }
    if (response.status >= 500) {
      throw new RetryCloudCommandError(`local daemon command failed: ${response.status}`)
    }
    if (!response.ok) {
      if (callOptions.worktreeResult) {
        // preserve the daemon's disposition inside the encrypted result. the
        // requester must distinguish an answered refusal from unknown delivery.
        return { daemon_error: { status: response.status, body: await readBoundedJSON(response) } }
      }
      throw await daemonRefusal(response, 'local daemon rejected cloud command')
    }
    if (!callOptions.result) {
      await response.body?.cancel()
      return
    }
    // a success status means the daemon applied the command, so an
    // unreadable body is an unknown outcome, never a refusal.
    try {
      return await readBoundedJSON(response)
    } catch {
      throw new RetryCloudCommandError(
        callOptions.daemonErrorResult
          ? 'daemon response is unreadable; retain request id'
          : 'local daemon command succeeded but its result is unreadable; retain request id',
      )
    }
  }

  return {
    async applyCommand(command, value, requestingDeviceID) {
      const payload = parseLocalCommandPayload(command.kind, value)
      if (
        command.kind === 'capability-request' ||
        command.kind === 'machine-capability-request'
      ) {
        return {
          grant: await options.capabilityAuthority.mint(command, payload, requestingDeviceID),
        }
      }
      if (!command.session_id) {
        switch (command.kind) {
          case 'task-write': {
            const clientID = command.command_id
            const receipt = await call({
              path: '/zero/push', requestingDeviceID, result: true,
              payload: {
                clientGroupID: `cloud-task:${requestingDeviceID}`,
                pushVersion: 1,
                mutations: [{ clientID, id: 1, type: 'custom', name: payload.name, args: [payload.input] }],
              },
            })
            const results = isRecord(receipt) && isRecord(receipt.pushResponse) ? receipt.pushResponse.mutations : undefined
            const row = Array.isArray(results) && results.length === 1 ? results[0] : undefined
            if (!isRecord(row) || !isRecord(row.id) || row.id.clientID !== clientID || row.id.id !== 1 || !isRecord(row.result)) {
              throw new RetryCloudCommandError('task write has no matching daemon commit receipt')
            }
            if (row.result.error) throw new Error(String(row.result.message ?? row.result.error))
            return
          }
          case 'spawn':
            return call({
              path: '/api/spawn',
              pendingSpawn: true,
              requestingDeviceID,
              payload,
              result: true,
            })
          case 'worktree-create': {
            const worktreeBody = payload.body
            if (!isRecord(worktreeBody)) throw new Error('invalid worktree-create payload')
            return call({
              path: `/api/projects/${encodeURIComponent(String(payload.project_id))}/worktrees`,
              requestingDeviceID,
              payload: { ...worktreeBody, request_id: worktreeBody.request_id ?? command.command_id },
              result: true,
              worktreeResult: true,
            })
          }
          case 'worktree-review':
            return call({
              path: `/api/worktrees/${encodeURIComponent(String(payload.worktree_id))}/git/review`,
              requestingDeviceID,
              payload: record(payload.body, 'worktree-review body'),
              result: true,
              worktreeResult: true,
            })
          case 'worktree-spawn': {
            const spawnOptions = record(payload.options, 'worktree-spawn options')
            return call({
              path: `/api/worktrees/${encodeURIComponent(String(payload.worktree_id))}/spawn`,
              requestingDeviceID,
              // the logical id survives a fresh encrypted transport attempt;
              // commands without a caller id retain custody on redelivery.
              payload: { ...spawnOptions, request_id: spawnOptions.request_id ?? command.command_id },
              result: true,
              pendingSpawn: true,
              worktreeResult: true,
            })
          }
          case 'machine-rename':
          case 'machine-update':
            if (payload.machine_id !== command.machine_id) throw new Error('wrong machine for ' + command.kind)
            return call({ path: '/api/network/' + command.kind.slice(8), requestingDeviceID, payload, result: true })
          case 'model-setting-save':
            return call({
              method: 'PUT',
              path: '/api/config/models/' + encodeURIComponent(String(payload.name)),
              requestingDeviceID,
              payload: payload.change,
              result: true,
            })
          case 'speech-config-save':
            return call({
              method: 'PUT',
              path: '/api/config/speech',
              requestingDeviceID,
              payload: payload.config,
              result: true,
            })
          case 'fleet-policy-append':
            return call({
              path: '/api/fleet/policies',
              requestingDeviceID,
              payload,
              result: true,
            })
          case 'account-credential-save':
            return call({
              path: `/api/machines/${encodeURIComponent(command.machine_id)}/account-credential`,
              requestingDeviceID,
              payload,
              result: true,
            })
          case 'landing-check': {
            const response = await call({
              path: `/api/machines/${encodeURIComponent(command.machine_id)}/landing-check`,
              requestingDeviceID,
              payload,
              result: true,
              daemonErrorResult: true,
            })
            if (isRecord(response) && isRecord(response.daemon_error)) return response
            if (!isRecord(response) || !isRecord(response.payload)) throw new RetryCloudCommandError('invalid landing check receipt; retain request id')
            return response.payload as CloudCommandJSON
          }
          case 'messenger-post':
            return call({
              path: `/api/messenger/accounts/${encodeURIComponent(String(payload.account))}/post`,
              requestingDeviceID,
              messengerOrigin: String(payload.origin),
              payload: payload.body,
              result: true,
            })
          case 'agent-stop': {
            // the host route wraps its result like every machine route; the
            // carrier carries only the stop result, so the origin wraps it once.
            const response = await call({
              path: `/api/machines/${encodeURIComponent(command.machine_id)}/agent-stop`,
              requestingDeviceID,
              payload,
              result: true,
            })
            const stop = isRecord(response) ? response.payload : undefined
            if (!isRecord(stop) || typeof stop.agent !== 'string' || !Array.isArray(stop.stopped)) {
              throw new Error('invalid agent-stop result')
            }
            return stop as CloudCommandJSON
          }
          case 'agent-start': {
            const response = await call({
              path: `/api/machines/${encodeURIComponent(command.machine_id)}/agent-start`,
              requestingDeviceID,
              payload,
              result: true,
            })
            const start = isRecord(response) ? response.payload : undefined
            if (!isRecord(start) || typeof start.agent !== 'string' || !(start.session === null || typeof start.session === 'string')) {
              throw new Error('invalid agent-start result')
            }
            return start as CloudCommandJSON
          }
          case 'accounts':
            return call({
              method: 'GET',
              path:
                typeof payload.provider === 'string' && typeof payload.account === 'string'
                  ? `/api/accounts?refresh=true&provider=${encodeURIComponent(payload.provider)}&account=${encodeURIComponent(payload.account)}`
                  : '/api/accounts',
              requestingDeviceID,
              result: true,
            })
          case 'account-status': {
            const response = await call({
              path: `/api/machines/${encodeURIComponent(command.machine_id)}/account-status`,
              requestingDeviceID,
              payload,
              result: true,
            })
            const change = isRecord(response) ? response.payload : undefined
            if (!isRecord(change) || typeof change.changed !== 'number' || !Array.isArray(change.accounts)) {
              throw new Error('invalid account-status result')
            }
            return change as CloudCommandJSON
          }
          case 'local-servers-scan':
            return call({
              path: '/api/local-servers/scan',
              requestingDeviceID,
              result: true,
            })
          case 'plugin-action':
            return call({
              path: '/api/plugins/actions',
              requestingDeviceID,
              payload,
            })
          case 'fleet-membership':
            return call({
              method: 'GET',
              path: '/api/cloud/fleet-membership',
              requestingDeviceID,
              result: true,
            })
          case 'fleet-membership-install':
            return call({
              path: '/api/cloud/fleet-membership',
              requestingDeviceID,
              payload,
            })
          default:
            throw new Error(`${command.kind} command requires a session`)
        }
      }
      const session = encodeURIComponent(command.session_id)
      switch (command.kind) {
        case 'worktree-adopt':
          return call({
            path: '/api/worktrees/adopt-remote',
            requestingDeviceID,
            // these bindings come from the authenticated envelope, never its payload.
            payload: {
              target: payload.target,
              owner_session: command.session_id,
              owner_machine: requestingDeviceID,
            },
            result: true,
          })
        case 'worktree-release':
          return call({
            path: '/api/worktrees/release-remote',
            requestingDeviceID,
            // these bindings come from the authenticated envelope, never its payload.
            payload: {
              target: payload.target,
              owner_session: command.session_id,
              owner_machine: requestingDeviceID,
            },
            result: true,
          })
        case 'worktree-remove':
          return call({
            path: '/api/worktrees/remove-remote',
            requestingDeviceID,
            payload: {
              target: payload.target,
              owner_session: command.session_id,
              owner_machine: requestingDeviceID,
            },
            result: true,
          })
        case 'worktree-authority':
          return call({
            path: `/api/sessions/${session}/worktree-authority`,
            requestingDeviceID,
            payload,
            result: true,
          })
        case 'send':
          return call({
            path: `/api/sessions/${session}/send`,
            requestingDeviceID,
            payload: {
              ...payload,
              client_message_id: command.command_id,
            },
            result: true,
          })
        case 'answer':
          return call({
            path: `/api/sessions/${session}/answer`,
            requestingDeviceID,
            payload,
            result: true,
          })
        case 'command':
          return call({
            path: `/api/sessions/${session}/command`,
            requestingDeviceID,
            payload,
          })
        case 'stop': {
          const query = new URLSearchParams()
          for (const key of ['preserve_children', 'orphan_ok']) {
            if (payload[key] === true) query.set(key, 'true')
          }
          for (const key of ['reason', 'successor']) {
            if (typeof payload[key] === 'string') query.set(key, payload[key])
          }
          return call({
            path: `/api/sessions/${session}/stop${query.size ? `?${query}` : ''}`,
            requestingDeviceID,
          })
        }
        case 'summarize':
          return call({
            path: `/api/sessions/${session}/summarize`,
            requestingDeviceID,
            payload,
            result: true,
          })
        case 'handoff':
          return call({
            path: `/api/sessions/${session}/handoff`,
            requestingDeviceID,
            payload,
            result: true,
          })
        case 'respawn': {
          const { cloud_origin, ...body } = payload
          return call({
            path: `/api/sessions/${session}/${payload.resume_mode ? 'resume' : 'respawn'}`,
            requestingDeviceID,
            payload: { ...body, request_id: command.command_id },
            ...(typeof cloud_origin === 'string' ? { respawnOrigin: cloud_origin } : {}),
            result: true,
          })
        }
        case 'compact-at':
          return call({ path: `/api/sessions/${session}/compact-at`, requestingDeviceID, payload, result: true })
        case 'throttle':
          return call({ path: `/api/sessions/${session}/throttle`, requestingDeviceID, payload, result: true })
        case 'organize':
        case 'detach':
        case 'move-to-machine':
          return call({
            path: `/api/sessions/${session}/${command.kind}`,
            requestingDeviceID,
            payload,
            daemonErrorResult: true,
            result: true,
          })
        case 'pause':
          return call({ path: `/api/sessions/${session}/pause`, requestingDeviceID, payload, result: true })
        case 'session-settings':
          return call({
            path: `/api/sessions/${session}/settings`,
            requestingDeviceID,
            payload,
            result: true,
          })
        case 'session-view':
          return call({
            method: 'GET',
            path: `/api/sessions/${session}`,
            requestingDeviceID,
            result: true,
          })
        case 'workflow-start':
          return call({
            path: `/api/sessions/${session}/workflow-runs`,
            requestingDeviceID,
            payload,
            result: true,
          })
        case 'workflow-status':
          return call({
            method: 'GET',
            path: `/api/sessions/${session}/workflow-runs/${encodeURIComponent(String(payload.run_id))}`,
            requestingDeviceID,
            result: true,
          })
        case 'interrupt':
          return call({
            path: `/api/sessions/${session}/interrupt`,
            requestingDeviceID,
          })
        case 'continue':
          return call({
            path: `/api/sessions/${session}/continue`,
            requestingDeviceID,
            payload,
            result: true,
          })
        default:
          throw new Error(`${command.kind} command must not name a session`)
      }
    },
  }
}

export async function createFileAppliedCommandStore(path: string): Promise<AppliedCommandStore> {
  type Entry = ReturnType<typeof parseStoredAppliedEntry>
  const entries = new Map<string, Entry>()
  let snapshotBytes = 0
  let journalBytes = 0
  let earliestExpiry = Infinity
  const retain = (entry: Entry) => {
    const id = entry.acknowledgement.command_id
    const existing = entries.get(id)
    if (existing && JSON.stringify(existing) !== JSON.stringify(entry)) {
      throw new Error('applied cloud command acknowledgement changed')
    }
    entries.set(id, entry)
    earliestExpiry = Math.min(earliestExpiry, entry.expires_at_ms)
  }
  const prune = (nowMs: unknown) => {
    assertCommandLedgerTime('command clock', nowMs)
    earliestExpiry = Infinity
    for (const [id, entry] of entries) {
      if (entry.expires_at_ms + CLOUD_COMMAND_CLOCK_SKEW_MS < nowMs) entries.delete(id)
      else earliestExpiry = Math.min(earliestExpiry, entry.expires_at_ms)
    }
  }
  const snapshot = () => ({ version: 2, entries: [...entries.values()] })
  try {
    await assertOwnerOnly(path)
    const bytes = await readFile(path)
    // the first line is an atomic snapshot; subsequent lines are durable deltas.
    // a torn final append was never acknowledged and can be discarded on restart.
    const end = bytes.lastIndexOf(10) + 1
    let records: unknown[]
    let normalizeSnapshot = false
    try {
      records = [JSON.parse(bytes.toString('utf8'))]
      snapshotBytes = bytes.byteLength
      normalizeSnapshot = bytes.indexOf(10) !== bytes.byteLength - 1
    } catch {
      if (!end) throw new Error('invalid cloud applied-command ledger')
      records = bytes.subarray(0, end).toString('utf8').trimEnd()
        .split('\n').map((line) => JSON.parse(line))
      snapshotBytes = bytes.indexOf(10) + 1
      journalBytes = end - snapshotBytes
    }
    const value = records.shift()
    if (!isRecord(value) || value.version !== 2 || !Array.isArray(value.entries)) {
      throw new Error('invalid cloud applied-command ledger')
    }
    for (const entry of value.entries) retain(parseStoredAppliedEntry(entry))
    for (const record of records) {
      if (isRecord(record) && record.prune_before_ms !== undefined) {
        prune(record.prune_before_ms)
      } else {
        retain(parseStoredAppliedEntry(record))
      }
    }
    if (normalizeSnapshot) {
      const value = snapshot()
      await writeOwnerOnlyJSON(path, value)
      snapshotBytes = Buffer.byteLength(JSON.stringify(value)) + 1
    } else if (journalBytes > 0 || (end && end < bytes.byteLength)) {
      const file = await open(path, 'r+')
      try {
        if (end < bytes.byteLength) await file.truncate(end)
        // complete records may come from a process that died before fsync.
        await file.sync()
      } finally {
        await file.close()
      }
    }
  } catch (error) {
    if (!isMissingFile(error)) throw error
    await writeOwnerOnlyJSON(path, snapshot())
    snapshotBytes = Buffer.byteLength(JSON.stringify(snapshot())) + 1
  }
  let failure: unknown
  let pending: Promise<unknown> = Promise.resolve()
  const ordered = (operation: () => Promise<void>) => {
    const next = pending.then(async () => {
      if (failure) throw failure
      try {
        await operation()
      } catch (error) {
        // an uncertain write must never become an in-memory replay receipt.
        // restart replays only complete records before accepting more commands.
        failure = error
        throw error
      }
    })
    pending = next.catch(() => {})
    return next
  }
  const append = async (value: unknown) => {
    const line = `${JSON.stringify(value)}\n`
    const file = await open(path, constants.O_APPEND | constants.O_WRONLY)
    try {
      await file.writeFile(line, 'utf8')
      await file.sync()
    } finally {
      await file.close()
    }
    journalBytes += Buffer.byteLength(line)
  }
  const compact = async () => {
    // rewrite at most once per snapshot's worth of deltas, amortizing IO even
    // when most receipts expire. atomic replacement leaves one recovery file.
    if (journalBytes < Math.max(snapshotBytes, 1_048_576)) return
    const value = snapshot()
    await writeOwnerOnlyJSON(path, value)
    snapshotBytes = Buffer.byteLength(JSON.stringify(value)) + 1
    journalBytes = 0
  }
  return {
    get(commandID) {
      if (failure) throw failure
      return entries.get(commandID)?.acknowledgement
    },
    async ensureCapacity(expiresAtMs, nowMs) {
      assertCommandLedgerTime('command expiry', expiresAtMs)
      assertCommandLedgerTime('command clock', nowMs)
      return ordered(async () => {
        if (earliestExpiry + CLOUD_COMMAND_CLOCK_SKEW_MS >= nowMs) return
        await append({ prune_before_ms: nowMs })
        prune(nowMs)
        await compact()
      })
    },
    async mark(acknowledgement, expiresAtMs) {
      if (acknowledgement.status !== 'applied') {
        throw new Error('only applied cloud commands belong in the applied ledger')
      }
      assertCommandLedgerTime('command expiry', expiresAtMs)
      return ordered(async () => {
        const existing = entries.get(acknowledgement.command_id)?.acknowledgement
        if (existing) {
          if (JSON.stringify(existing) !== JSON.stringify(acknowledgement)) {
            throw new Error('applied cloud command acknowledgement changed')
          }
          return
        }
        const entry = { acknowledgement, expires_at_ms: expiresAtMs }
        await append(entry)
        retain(entry)
        await compact()
      })
    },
  }
}

function parseStoredAppliedEntry(value: unknown) {
  if (!isRecord(value) || !Object.hasOwn(value, 'acknowledgement')) {
    throw new Error('invalid stored cloud command entry')
  }
  assertCommandLedgerTime('stored command expiry', value.expires_at_ms)
  const acknowledgement = parseCloudCommandAcknowledgement(value.acknowledgement)
  if (acknowledgement.status !== 'applied') {
    throw new Error('invalid stored cloud command acknowledgement')
  }
  return {
    acknowledgement,
    expires_at_ms: value.expires_at_ms,
  }
}

function assertCommandLedgerTime(label: string, value: unknown): asserts value is number {
  if (!Number.isSafeInteger(value) || (value as number) <= 0) {
    throw new Error(`${label} is invalid`)
  }
}

function validateCredential(body: Record<string, CloudCommandJSON>, companion = false) {
  exactKeys(body, ['version', 'provider', 'account', 'credential_file', 'source_machine_id', 'updated_at_ms', 'cipher', 'nonce', 'ciphertext', 'plaintext_sha256', 'companions'])
  if (body.version !== 1 || body.cipher !== 'xchacha20poly1305' ||
      ['provider', 'account', 'credential_file', 'source_machine_id', 'nonce', 'ciphertext', 'plaintext_sha256'].some(
        (key) => typeof body[key] !== 'string' || !body[key]) ||
      !Number.isSafeInteger(body.updated_at_ms) ||
      (body.companions !== undefined && (!Array.isArray(body.companions) || companion))) {
    throw new Error('invalid encrypted account credential payload')
  }
  if (Array.isArray(body.companions)) {
    for (const item of body.companions) validateCredential(record(item, 'account companion'), true)
  }
}

function parseLocalCommandPayload(kind: CloudCommandKind, value: CloudCommandJSON) {
  const body = record(value, `${kind} command payload`)
  switch (kind) {
    case 'task-write':
      exactKeys(body, ['name', 'input'])
      if (!isTaskWriteMutation(body.name) || !isRecord(body.input)) throw new Error('invalid task write')
      return body
    case 'send':
      exactKeys(body, [
        'text',
        'enter',
        'source_session',
        'bypass_attached_human',
        'priority',
        'hold',
        'cloud_service_sender',
      ])
      if (
        typeof body.text !== 'string' ||
        body.text.length > 262_144 ||
        (body.enter !== undefined && typeof body.enter !== 'boolean') ||
        (body.source_session !== undefined && typeof body.source_session !== 'string') ||
        (body.bypass_attached_human !== undefined &&
          typeof body.bypass_attached_human !== 'boolean') ||
        (body.priority !== undefined &&
          body.priority !== 'regular' &&
          body.priority !== 'priority' &&
          body.priority !== 'urgent') ||
        (body.hold !== undefined && !validSendHold(body.hold)) ||
        (body.cloud_service_sender !== undefined && !validCloudServiceSender(body.cloud_service_sender))
      ) {
        throw new Error('invalid send command payload')
      }
      return body
    case 'answer': {
      exactKeys(body, ['text', 'option_index', 'option_label', 'enter', 'request_id'])
      const selections = [body.text, body.option_index, body.option_label].filter(
        (entry) => entry !== undefined,
      )
      if (
        selections.length !== 1 ||
        (body.text !== undefined && typeof body.text !== 'string') ||
        (body.option_index !== undefined &&
          (!Number.isSafeInteger(body.option_index) || Number(body.option_index) < 0)) ||
        (body.option_label !== undefined && typeof body.option_label !== 'string') ||
        (body.request_id !== undefined && (typeof body.request_id !== 'string' || !/^[a-f0-9]{32}$/.test(body.request_id))) ||
        (body.enter !== undefined && typeof body.enter !== 'boolean')
      ) {
        throw new Error('invalid answer command payload')
      }
      return body
    }
    case 'command':
      exactKeys(body, ['text'])
      if (typeof body.text !== 'string' || !body.text.startsWith('/') || body.text.length > 262_144) {
        throw new Error('invalid slash-command payload')
      }
      return body
    case 'spawn':
      assertSpawnPayload(body, true, 'spawn')
      return body
    case 'stop':
      exactKeys(body, ['preserve_children', 'orphan_ok', 'reason', 'successor'])
      for (const key of ['preserve_children', 'orphan_ok']) {
        if (body[key] !== undefined && typeof body[key] !== 'boolean') throw new Error('invalid stop payload')
      }
      for (const key of ['reason', 'successor']) {
        if (body[key] != null && typeof body[key] !== 'string') throw new Error('invalid stop payload')
      }
      return body
    case 'session-view':
    case 'interrupt':
      exactKeys(body, [])
      return body
    case 'summarize':
      exactKeys(body, ['timeout_secs'])
      if (
        body.timeout_secs !== undefined &&
        (!Number.isSafeInteger(body.timeout_secs) || Number(body.timeout_secs) <= 0)
      ) {
        throw new Error('invalid summarize payload')
      }
      return body
    case 'continue':
      exactKeys(body, ['text'])
      if (body.text !== undefined && typeof body.text !== 'string') {
        throw new Error('invalid continue payload')
      }
      return body
    case 'handoff':
      exactKeys(body, ['fidelity', 'lines', 'message'])
      if (
        (body.fidelity !== 'summary' && body.fidelity !== 'full') ||
        (body.lines !== undefined &&
          (!Number.isSafeInteger(body.lines) || Number(body.lines) < 0)) ||
        (body.message !== undefined && typeof body.message !== 'string')
      ) {
        throw new Error('invalid handoff payload')
      }
      return body
    case 'respawn':
      exactKeys(body, [...launchSpecKeys, 'resume', 'resume_mode', 'cwd', 'keep_original', 'request_id', 'idle', 'handoff', 'account_authority', 'reroute', 'confirm_model_change', 'confirm_resume', 'fork_before', 'target_machine', 'cloud_origin'])
      if (
        typeof body.resume !== 'boolean' ||
        (body.cloud_origin !== undefined && (typeof body.cloud_origin !== 'string' || !body.cloud_origin || body.cloud_origin.length > 16_384)) ||
        (body.resume_mode !== undefined && (!body.resume || !['check', 'summary'].includes(String(body.resume_mode)))) ||
        (body.idle !== undefined && typeof body.idle !== 'boolean') ||
        (body.reroute !== undefined && typeof body.reroute !== 'boolean') ||
        (body.confirm_model_change !== undefined && typeof body.confirm_model_change !== 'boolean') ||
        (body.confirm_resume !== undefined && typeof body.confirm_resume !== 'boolean') ||
        (body.fork_before !== undefined && (!body.resume || !Number.isSafeInteger(body.fork_before) || Number(body.fork_before) < 1)) ||
        (body.account_authority != null && (typeof body.account_authority !== 'string' || !body.account_authority.trim())) ||
        (body.handoff != null && typeof body.handoff !== 'string') ||
        (body.keep_original !== undefined && typeof body.keep_original !== 'boolean') ||
        (body.request_id != null &&
          (typeof body.request_id !== 'string' || !body.request_id || body.request_id.length > 200 || /[\x00-\x1f]/.test(body.request_id))) ||
        !validLaunchSpec(body) ||
        (body.agent != null && !validQualifiedAgentId(body.agent)) ||
        (body.cwd != null && (body.resume || typeof body.cwd !== 'string' || !body.cwd)) ||
        (body.target_machine != null && (typeof body.target_machine !== 'string' || !body.target_machine.trim()))
      ) {
        throw new Error('invalid respawn payload')
      }
      return body
    case 'compact-at':
      exactKeys(body, ['tokens'])
      if (!Number.isSafeInteger(body.tokens) || Number(body.tokens) <= 0) throw new Error('invalid compact-at payload')
      return body
    case 'organize':
      exactKeys(body, ['parent'])
      if (typeof body.parent !== 'string' || !body.parent) throw new Error('invalid organize payload')
      return body
    case 'detach':
      exactKeys(body, [])
      return body
    case 'move-to-machine':
      exactKeys(body, ['machine_id'])
      if (typeof body.machine_id !== 'string' || !body.machine_id) throw new Error('invalid move to machine payload')
      return body
    case 'pause':
      exactKeys(body, ['op'])
      if (body.op !== 'pause' && body.op !== 'resume' && body.op !== 'take') throw new Error('invalid pause payload')
      return body
    case 'throttle':
      exactKeys(body, ['interval_ms', 'off', 'flush'])
      if (
        (body.interval_ms != null && (!Number.isSafeInteger(body.interval_ms) || Number(body.interval_ms) <= 0)) ||
        (body.off !== undefined && typeof body.off !== 'boolean') ||
        (body.flush !== undefined && typeof body.flush !== 'boolean') ||
        (body.off === true && body.interval_ms != null)
      ) throw new Error('invalid throttle payload')
      return body
    case 'session-settings':
      if ('restart_policy' in body) {
        exactKeys(body, ['restart_policy'])
        if (body.restart_policy !== 'off' && body.restart_policy !== 'same_group' && body.restart_policy !== 'same_model') {
          throw new Error('invalid restart policy')
        }
        return body
      }
      if ('final_updates' in body) {
        exactKeys(body, ['final_updates'])
        if (typeof body.final_updates !== 'boolean') throw new Error('invalid final updates setting')
        return body
      }
      exactKeys(body, ['runner', 'options', 'interrupt'])
      if (
        !validRunnerId(body.runner) ||
        !validRunnerOptions(body.options) ||
        (body.interrupt !== undefined && typeof body.interrupt !== 'boolean')
      ) {
        throw new Error('invalid session-settings payload')
      }
      return body
    case 'worktree-create':
      exactKeys(body, ['project_id', 'body'])
      if (typeof body.project_id !== 'string' || !isRecord(body.body)) {
        throw new Error('invalid worktree-create payload')
      }
      assertLogicalRequestID(body.body.request_id)
      return body
    case 'worktree-adopt':
      exactKeys(body, ['target'])
      if (typeof body.target !== 'string' || !body.target || body.target.length > 4096) {
        throw new Error('invalid worktree-adopt payload')
      }
      return body
    case 'worktree-remove':
    case 'worktree-release':
      exactKeys(body, ['target'])
      if (typeof body.target !== 'string' || !body.target || body.target.length > 4096) {
        throw new Error('invalid worktree-release payload')
      }
      return body
    case 'worktree-authority':
      exactKeys(body, ['worktree_id', 'project_id', 'machine_id'])
      if ([body.worktree_id, body.project_id, body.machine_id].some(
        (value) => typeof value !== 'string' || !value || value.length > 128,
      )) {
        throw new Error('invalid worktree-authority payload')
      }
      return body
    case 'worktree-spawn':
      exactKeys(body, ['worktree_id', 'options'])
      if (typeof body.worktree_id !== 'string' || !isRecord(body.options)) {
        throw new Error('invalid worktree-spawn payload')
      }
      assertSpawnPayload(body.options, false, 'worktree-spawn')
      return body
    case 'worktree-review':
      exactKeys(body, ['worktree_id', 'body'])
      if (typeof body.worktree_id !== 'string' || !isRecord(body.body)) {
        throw new Error('invalid worktree-review payload')
      }
      assertLogicalRequestID(body.body.request_id)
      return body
    case 'workflow-start':
      exactKeys(body, [
        'workflow_id',
        'definition_revision',
        'composer_text',
        'args',
      ])
      if (
        typeof body.workflow_id !== 'string' ||
        !body.workflow_id ||
        typeof body.definition_revision !== 'string' ||
        !body.definition_revision ||
        (body.composer_text !== undefined && typeof body.composer_text !== 'string') ||
        !isRecord(body.args) ||
        Object.values(body.args).some((value) => typeof value !== 'string')
      ) {
        throw new Error('invalid workflow-start payload')
      }
      return body
    case 'workflow-status':
      exactKeys(body, ['run_id'])
      if (typeof body.run_id !== 'string' || !body.run_id) {
        throw new Error('invalid workflow-status payload')
      }
      return body
    case 'landing-check':
      // the receiver owns the recipe and validates every source/shard field.
      // no command, env, delegated authority or backend parameter crosses here.
      if (body.operation === 'start') {
        exactKeys(body, ['operation', 'check'])
        if (!isRecord(body.check)) throw new Error('invalid landing check')
        exactKeys(body.check, ['request_id', 'project_id', 'base', 'head', 'checker', 'shard', 'shards', 'repair', 'prefix_parent'])
      } else if (body.operation === 'cancel' || body.operation === 'release') {
        exactKeys(body, ['operation', 'project_id', 'request_id'])
      } else throw new Error('invalid landing check operation')
      return body
    case 'messenger-post':
      exactKeys(body, ['account', 'origin', 'body'])
      if (typeof body.account !== 'string' || !/^[a-z0-9][a-z0-9_-]*$/.test(body.account) ||
        typeof body.origin !== 'string' || !/^[A-Za-z0-9_-]{1,16384}$/.test(body.origin) || !isRecord(body.body)) {
        throw new Error('invalid messenger-post payload')
      }
      exactKeys(body.body, ['channel', 'thread', 'text', 'reuseParent'])
      return body
    case 'agent-stop':
    case 'agent-start':
      exactKeys(body, ['agent'])
      if (typeof body.agent !== 'string' || !body.agent || body.agent.length > 128) {
        throw new Error(`invalid ${kind} payload`)
      }
      return body
    // an empty body reads; a provider and account re-probe that one account.
    case 'accounts':
      if (Object.keys(body).length === 0) return body
      exactKeys(body, ['provider', 'account'])
      if (
        typeof body.provider !== 'string' || !body.provider || body.provider.length > 64 ||
        typeof body.account !== 'string' || !body.account || body.account.length > 128
      ) {
        throw new Error('invalid accounts payload')
      }
      return body
    // one named account: pause/resume, per-agent disables, or both; never --all.
    case 'account-status':
      exactKeys(body, ['provider', 'account', 'status', 'all', 'issued_at_ms', 'disabled_agents'])
      if (
        typeof body.provider !== 'string' || !body.provider || body.provider.length > 64 ||
        typeof body.account !== 'string' || !body.account || body.account.length > 128 ||
        (body.status !== undefined && body.status !== 'paused' && body.status !== 'unknown') ||
        (body.status === undefined && body.disabled_agents === undefined) ||
        body.all !== false ||
        (body.issued_at_ms !== undefined &&
          (typeof body.issued_at_ms !== 'number' ||
            !Number.isSafeInteger(body.issued_at_ms) || body.issued_at_ms <= 0)) ||
        (body.disabled_agents !== undefined &&
          (!Array.isArray(body.disabled_agents) ||
            body.disabled_agents.length > 64 ||
            body.disabled_agents.some((agent) => typeof agent !== 'string' || !agent.trim() || agent.length > 128)))
      ) {
        throw new Error('invalid account-status payload')
      }
      return body
    case 'machine-rename':
      exactKeys(body, ['machine_id', 'label'])
      if (typeof body.machine_id !== 'string' || typeof body.label !== 'string') throw new Error('invalid machine rename')
      return body
    case 'machine-update':
      exactKeys(body, ['machine_id'])
      if (typeof body.machine_id !== 'string') throw new Error('invalid machine update')
      return body
    case 'model-setting-save':
      exactKeys(body, ['name', 'change'])
      if (typeof body.name !== 'string' || !/^[a-zA-Z0-9_-][a-zA-Z0-9._-]*$/.test(body.name) || !isRecord(body.change)) {
        throw new Error('invalid model setting')
      }
      return body
    case 'speech-config-save':
      exactKeys(body, ['config'])
      if (!isRecord(body.config)) throw new Error('invalid speech-config payload')
      exactKeys(body.config, ['stt_engine', 'custom_dictionary'])
      if (
        (body.config.stt_engine !== 'system-speech' &&
          body.config.stt_engine !== 'parakeet-ultra' &&
          body.config.stt_engine !== 'phonon-2') ||
        !Array.isArray(body.config.custom_dictionary) ||
        body.config.custom_dictionary.some((word) => typeof word !== 'string')
      ) {
        throw new Error('invalid speech-config payload')
      }
      return body
    case 'fleet-policy-append':
      exactKeys(body, ['id', 'topic', 'kind', 'text', 'replaces', 'removed'])
      if (
        typeof body.id !== 'string' || typeof body.topic !== 'string' ||
        (body.kind !== 'standing' && body.kind !== 'temporary') ||
        typeof body.text !== 'string' ||
        (body.replaces !== undefined && typeof body.replaces !== 'string') ||
        (body.removed !== undefined && typeof body.removed !== 'boolean')
      ) throw new Error('invalid fleet policy update')
      return body
    case 'account-credential-save':
      if ('registration' in body) {
        exactKeys(body, ['registration', 'envelope'])
        const profile = record(body.registration, 'account profile')
        exactKeys(profile, ['home', 'make_default', 'display_email'])
        if (typeof profile.home !== 'string' || typeof profile.make_default !== 'boolean' ||
            (profile.display_email !== undefined && typeof profile.display_email !== 'string')) {
          throw new Error('invalid account registration')
        }
        validateCredential(record(body.envelope, 'account credential'))
      } else if ('default_account' in body) {
        exactKeys(body, ['provider', 'default_account'])
        if (typeof body.provider !== 'string' || typeof body.default_account !== 'string') throw new Error('invalid account selection')
      } else if (!('version' in body)) {
        exactKeys(body, ['provider', 'account'])
        if (typeof body.provider !== 'string' || typeof body.account !== 'string') throw new Error('invalid account removal')
      } else {
        validateCredential(body)
      }
      return body
    case 'local-servers-scan':
    case 'fleet-membership':
      exactKeys(body, [])
      return body
    case 'plugin-action':
      exactKeys(body, ['scope', 'plugin', 'action', 'args'])
      if (
        ['scope', 'plugin', 'action'].some((key) => typeof body[key] !== 'string' || !body[key]) ||
        !isRecord(body.args) || Object.values(body.args).some((value) => typeof value !== 'string')
      ) throw new Error('invalid plugin action')
      return body
    case 'fleet-membership-install':
      exactKeys(body, ['version', 'admin_identity_public_key', 'snapshot', 'signature'])
      if (
        body.version !== 1 ||
        typeof body.admin_identity_public_key !== 'string' ||
        !isRecord(body.snapshot) ||
        typeof body.signature !== 'string'
      ) {
        throw new Error('invalid fleet-membership-install payload')
      }
      return body
    case 'capability-request':
    case 'machine-capability-request':
      return { ...parseCapabilityRequest(value) } as Record<string, CloudCommandJSON>
  }
}

function record(value: CloudCommandJSON, label: string): Record<string, CloudCommandJSON> {
  if (!isRecord(value)) throw new Error(`${label} must be an object`)
  return value as Record<string, CloudCommandJSON>
}

function validRunnerOptions(value: unknown) {
  return value === undefined || (
    isRecord(value) &&
    Object.values(value).every((option) => typeof option === 'string' || typeof option === 'boolean')
  )
}

// `local` (kind 'spawn') payloads are applied by POSTing verbatim to the
// daemon's `POST /api/spawn`, so `localKeys` must list exactly the field
// names Rust's `LocalSpawnBody` (src/serve.rs) serializes — see
// `cloud_spawn_body` there, which is the only thing that builds this
// payload for a cloud-routed spawn. A field only one side knows about
// makes every cloud spawn using it fail with "forbidden fields" (Rust ->
// here) or get silently dropped (here -> Rust, since axum ignores unknown
// JSON keys by default).
const launchSpecKeys = [
  'who',
  'tier_authority',
  'compact_at',
  'selection',
  'permissions',
  'artifact_overrides',
  'agent',
  'runner',
  'group',
  'options',
  'effort_level',
  'account',
  'account_strategy',
  'account_pool',
  'execution_target',
  'prompt_override',
  'slug',
  'task',
  'worktree',
  'no_hydrate',
  'in_place',
]

function validLaunchSpec(body: Record<string, unknown>) {
  return !(
    (body.who !== undefined &&
      (!Array.isArray(body.who) ||
        body.who.some((selector) => typeof selector !== 'string' || !selector.trim() || /[,\s]/.test(selector.trim())))) ||
    (body.tier_authority != null && (typeof body.tier_authority !== 'string' || !body.tier_authority.trim())) ||
    (body.permissions != null && typeof body.permissions !== 'string') ||
    (body.compact_at != null && (!Number.isSafeInteger(body.compact_at) || Number(body.compact_at) <= 0)) ||
    (body.selection !== undefined &&
      (!isRecord(body.selection) ||
        Object.keys(body.selection).some((key) => !['avoid', 'private', 'contributor'].includes(key)) ||
        (body.selection.avoid !== undefined &&
          (!Array.isArray(body.selection.avoid) ||
            body.selection.avoid.some((tag) => typeof tag !== 'string'))) ||
        (body.selection.private !== undefined && typeof body.selection.private !== 'boolean') ||
        (body.selection.contributor !== undefined && typeof body.selection.contributor !== 'boolean'))) ||
    (body.artifact_overrides !== undefined && !isRecord(body.artifact_overrides)) ||
    (body.agent != null && !validSpawnAgentId(body.agent)) ||
    (body.runner != null && !validRunnerId(body.runner)) ||
    (body.group != null && typeof body.group !== 'string') ||
    !validRunnerOptions(body.options) ||
    (body.effort_level != null && typeof body.effort_level !== 'string') ||
    (body.account != null && typeof body.account !== 'string') ||
    (body.account_strategy != null && typeof body.account_strategy !== 'string') ||
    (body.account_pool !== undefined &&
      (!Array.isArray(body.account_pool) ||
        body.account_pool.some((account) => typeof account !== 'string'))) ||
    (body.prompt_override != null && typeof body.prompt_override !== 'string') ||
    (body.slug != null && typeof body.slug !== 'string') ||
    (body.task != null && typeof body.task !== 'string') ||
    (body.worktree != null && typeof body.worktree !== 'string') ||
    (body.execution_target != null && typeof body.execution_target !== 'string') ||
    (body.no_hydrate !== undefined && typeof body.no_hydrate !== 'boolean') ||
    (body.in_place !== undefined && typeof body.in_place !== 'boolean')
  )
}

function assertSpawnPayload(
  body: Record<string, unknown>,
  local: boolean,
  label: string,
) {
  const worktreeKeys = [
    ...launchSpecKeys,
    'command',
    'parent_id',
    'finish_notice_muted',
    'sidecars_off',
    'summarizer_disabled',
    'inline_mode',
    'inline_capture_provider_raw',
  ]
  const localKeys = [
    'explicit_machine',
    'exec_explicit_cwd',
    'cloud_privilege',
    'cloud_origin',
    ...worktreeKeys,
    'cwd',
    'slot_fence',
    'source_home',
    'project',
    'cwd_implicit',
    'env',
    'spawner_id',
    'adopt_session_id',
    'launch_token',
    'task_record',
    'early_receipt',
    'carried_files',
    'stdin_b64',
    'pty_raw_output',
  ]
  exactKeys(body, local ? localKeys : [...worktreeKeys, 'request_id'])
  if (!local) assertLogicalRequestID(body.request_id)
  if (
    (local && (typeof body.cwd !== 'string' || !body.cwd)) ||
    (body.slot_fence !== undefined && !isRecord(body.slot_fence)) ||
    (body.early_receipt !== undefined && typeof body.early_receipt !== 'boolean') ||
    (body.exec_explicit_cwd !== undefined && typeof body.exec_explicit_cwd !== 'boolean') ||
    (body.source_home !== undefined && typeof body.source_home !== 'string') ||
    (body.cwd_implicit !== undefined && typeof body.cwd_implicit !== 'boolean') ||
    (body.project !== undefined && (!isRecord(body.project) ||
      Object.keys(body.project).some((key) => !['root_commit', 'relpath', 'from_worktree'].includes(key)) ||
      typeof body.project.root_commit !== 'string' ||
      typeof body.project.relpath !== 'string' ||
      typeof body.project.from_worktree !== 'boolean')) ||
    !Array.isArray(body.command) ||
    body.command.some((argument) => typeof argument !== 'string') ||
    !validLaunchSpec(body) ||
    (body.sidecars_off !== undefined &&
      (typeof body.sidecars_off !== 'boolean' || body.summarizer_disabled !== undefined)) ||
    (body.summarizer_disabled !== undefined && typeof body.summarizer_disabled !== 'boolean') ||
    (body.finish_notice_muted !== undefined && typeof body.finish_notice_muted !== 'boolean') ||
    (body.env !== undefined &&
      (!isRecord(body.env) || Object.values(body.env).some((value) => typeof value !== 'string'))) ||
    (body.parent_id !== undefined && typeof body.parent_id !== 'string') ||
    (body.spawner_id !== undefined && typeof body.spawner_id !== 'string') ||
    (body.adopt_session_id !== undefined && typeof body.adopt_session_id !== 'string') ||
    (body.launch_token !== undefined && typeof body.launch_token !== 'string') ||
    (body.task_record !== undefined && typeof body.task_record !== 'string') ||
    (body.stdin_b64 !== undefined && (typeof body.stdin_b64 !== 'string' ||
      // 1 MiB of stdin bytes as base64 (see MAX_EXEC_STDIN_BYTES).
      body.stdin_b64.length > 1_398_104)) ||
    (body.pty_raw_output !== undefined && typeof body.pty_raw_output !== 'boolean') ||
    (body.inline_mode !== undefined &&
      body.inline_mode !== 'control' &&
      body.inline_mode !== 'terminal') ||
    (body.inline_capture_provider_raw !== undefined &&
      typeof body.inline_capture_provider_raw !== 'boolean') ||
    (body.explicit_machine !== undefined && typeof body.explicit_machine !== 'boolean') ||
    (body.cloud_privilege !== undefined && !validCloudPrivilege(body.cloud_privilege)) ||
    (body.cloud_origin !== undefined &&
      (typeof body.cloud_origin !== 'string' || body.cloud_origin.length > 16_384)) ||
    (body.carried_files !== undefined &&
      (!Array.isArray(body.carried_files) || body.carried_files.length > 8 ||
        body.carried_files.some((file) => !isRecord(file) ||
          typeof file.relative_path !== 'string' ||
          typeof file.content_base64 !== 'string' ||
          file.content_base64.length > 349_528)))
  ) {
    throw new Error(`invalid ${label} command payload`)
  }
}

function assertLogicalRequestID(value: unknown) {
  if (value !== undefined && (
    typeof value !== 'string' || !value.trim() || value !== value.trim() ||
    new TextEncoder().encode(value).byteLength > 200 || /[\x00-\x1f]/.test(value)
  )) {
    throw new Error('invalid logical request id')
  }
}

function validSpawnAgentId(value: unknown): value is string {
  // short selectors are resolved against the target checkout, just as local launches are.
  return validRunnerId(value) || validQualifiedAgentId(value)
}

function validQualifiedAgentId(value: unknown): value is string {
  if (typeof value !== 'string') return false
  const [scope, id, extra] = value.split(':')
  return (
    (scope === 'global' || scope === 'project') &&
    !!id &&
    id === id.trim() &&
    value === value.trim() &&
    extra === undefined
  )
}

function validRunnerId(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length > 0 &&
    value === value.trim() &&
    !value.includes(':')
  )
}

function exactKeys(value: Record<string, unknown>, allowed: readonly string[]) {
  const allowedSet = new Set(allowed)
  if (Object.keys(value).some((key) => !allowedSet.has(key))) {
    throw new Error('cloud command payload contains forbidden fields')
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function validSendHold(value: unknown): boolean {
  if (!isRecord(value)) return false
  if (value.until === 'next_wake') return Object.keys(value).length === 1
  return value.until === 'deadline' && Object.keys(value).length === 2 &&
    typeof value.at_ms === 'number' && Number.isSafeInteger(value.at_ms) && value.at_ms >= 0
}

function isMissingFile(error: unknown) {
  return isRecord(error) && error.code === 'ENOENT'
}

class RetryCloudCommandError extends Error {}
class ExpiredCloudCommandError extends Error {}

function commandErrorMessage(error: unknown) {
  const message = error instanceof Error ? error.message : String(error)
  if (message.length <= 512) return message
  // startup phases precede the actual refusal, so preserve both ends.
  const marker = '\n... [truncated] ...\n'
  const head = 128
  return message.slice(0, head) + marker + message.slice(-(512 - head - marker.length))
}

async function readBoundedJSON(response: Response): Promise<CloudCommandJSON> {
  const declared = Number(response.headers.get('content-length') ?? 0)
  if (Number.isFinite(declared) && declared > COMMAND_RESULT_MAX_BYTES) {
    await response.body?.cancel()
    throw new Error('local daemon command result is too large')
  }
  const reader = response.body?.getReader()
  if (!reader) throw new Error('local daemon command result is missing')
  const chunks: Uint8Array[] = []
  let length = 0
  for (;;) {
    const { value, done } = await reader.read()
    if (done) break
    length += value.byteLength
    if (length > COMMAND_RESULT_MAX_BYTES) {
      await reader.cancel()
      throw new Error('local daemon command result is too large')
    }
    chunks.push(value)
  }
  const bytes = new Uint8Array(length)
  let offset = 0
  for (const chunk of chunks) {
    bytes.set(chunk, offset)
    offset += chunk.byteLength
  }
  try {
    const value = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes))
    if (
      value === undefined ||
      typeof value === 'bigint' ||
      typeof value === 'function' ||
      typeof value === 'symbol'
    ) {
      throw new Error('not JSON')
    }
    return value as CloudCommandJSON
  } catch {
    throw new Error('local daemon command result is invalid JSON')
  }
}

// authentication belongs to the daemon, which owns the pinned fleet registry.
function validCloudServiceSender(value: unknown): boolean {
  if (!isRecord(value) || !isRecord(value.actor)) return false
  exactKeys(value, ['actor', 'target_machine', 'target_session', 'body_digest', 'proof'])
  const actor = value.actor
  exactKeys(actor, ['claim_version', 'kind', 'id', 'grants', 'issued_at_ms', 'expires_at_ms',
    'machine_id', 'project_id', 'parent_id', 'reply_source_session', 'team_run_id'])
  return actor.kind === 'service' && typeof actor.id === 'string' &&
    typeof actor.machine_id === 'string' && Array.isArray(actor.grants) &&
    ['claim_version', 'issued_at_ms', 'expires_at_ms'].every((key) => Number.isSafeInteger(actor[key])) &&
    ['target_machine', 'target_session', 'body_digest', 'proof']
      .every((key) => typeof value[key] === 'string' && value[key].length > 0)
}

// authentication belongs to the daemon, which owns the pinned fleet registry.
function validCloudPrivilege(value: unknown): boolean {
  if (!isRecord(value)) return false
  exactKeys(value, ['version', 'source_machine', 'target_machine', 'source_session',
    'origin', 'issued_at_ms', 'body_digest', 'proof'])
  if (!isRecord(value.origin)) return false
  const origin = value.origin
  exactKeys(origin, ['session', 'model', 'effort', 'runner'])
  return value.version === 1 && Number.isSafeInteger(value.issued_at_ms) &&
    Number(value.issued_at_ms) > 0 &&
    ['source_machine', 'target_machine', 'source_session', 'body_digest', 'proof']
      .every((key) => typeof value[key] === 'string' && value[key].length > 0) &&
    typeof origin.session === 'string' && origin.session.length > 0 &&
    ['model', 'effort', 'runner'].every((key) => origin[key] === undefined ||
      typeof origin[key] === 'string')
}

// read only the daemon's bounded structured reason, never arbitrary response text.
export async function daemonRefusal(response: Response, context: string): Promise<Error> {
  let message = `${context}: ${response.status}`
  try {
    const failure = await readBoundedJSON(response)
    if (isRecord(failure) && typeof failure.error === 'string') message += `: ${failure.error}`
  } catch {
    // status remains authoritative when a structured reason is unavailable.
  }
  return new Error(commandErrorMessage(new Error(message)))
}
