import type { MutatorResultDetails } from 'limesync/zero'

import type { HydratedCloudCommandRow } from './commandBodies'
import { queries } from 'limesync:app/server'
import { zero } from '../zero/core'
import type {
  CloudCommandRow,
  CloudMachineRouteRow,
  ProjectRow,
  SessionRow,
  WorktreeRow,
} from '../zeroSchema'
import {
  cloudSessionRouteState,
  parseCloudMachineLease,
  parseCloudMachineRoute,
  parseCloudSessionRouteDescriptor,
  type CloudCommandEnvelopeV1,
  type CloudMachineLeaseV1,
  type CloudMachineRouteV1,
  type CloudSessionRouteDescriptorV1,
} from './controlProtocol'
import type { PinnedMachineEncryptionKeyV1 } from './machineTrust'

const ROUTE_RESOLUTION_DEADLINE_MS = 15_000

export type CloudMachinePinRegistry = {
  requireMachinePin(machineID: string): PinnedMachineEncryptionKeyV1
}

export type ResolvedCloudSession = {
  readonly route: CloudSessionRouteDescriptorV1
  readonly registryMachinePin: PinnedMachineEncryptionKeyV1
}

export type ResolvedCloudMachine = {
  readonly machineID: string
  readonly registryMachinePin: PinnedMachineEncryptionKeyV1
}

export type ResolvedCloudMachineRoute = {
  readonly route: CloudMachineRouteV1 & {
    readonly online: boolean
    readonly lease_expires_at_ms: number
  }
  readonly registryMachinePin: PinnedMachineEncryptionKeyV1
}

/**
 * Opens the sealed origins on a lease. The control plane never holds the
 * content key itself; the connection runtime supplies this from the enrollment
 * keyring for the epoch the envelopes name.
 */
export type CloudRouteDecrypter = (
  lease: CloudMachineLeaseV1,
) => Promise<Pick<CloudMachineRouteV1, 'tunnel_origin' | 'tailscale_origins'>>

export type CloudControlPlane = {
  resolveMachine(machineID: string): PinnedMachineEncryptionKeyV1
  resolveMachineRoute(machineID: string): Promise<ResolvedCloudMachineRoute>
  resolveProject(projectID: string): Promise<ResolvedCloudMachine>
  resolveWorktree(worktreeID: string): Promise<ResolvedCloudMachine>
  resolveSession(sessionID: string): Promise<ResolvedCloudSession>
  waitForSessionStopped(sessionID: string, deadlineAtMs: number): Promise<void>
  enqueue(envelope: CloudCommandEnvelopeV1): {
    readonly server: Promise<MutatorResultDetails>
  }
  waitForCommand(commandID: string, deadlineAtMs: number): Promise<HydratedCloudCommandRow>
}

type CloudZeroClient = Pick<typeof zero, 'materialize'>

type CloudSessionLookupRow = Pick<SessionRow, 'id' | 'machine_id' | 'state'>

export type CloudControlPlaneLookup = {
  machineRoute(
    machineID: string,
    deadlineAtMs: number,
    now: () => number,
  ): Promise<CloudMachineRouteRow | undefined>
  project(
    projectID: string,
    deadlineAtMs: number,
    now: () => number,
  ): Promise<ProjectRow | undefined>
  session(
    sessionID: string,
    deadlineAtMs: number,
    now: () => number,
  ): Promise<CloudSessionLookupRow | undefined>
  worktree(
    worktreeID: string,
    deadlineAtMs: number,
    now: () => number,
  ): Promise<WorktreeRow | undefined>
}

export function createMaterializedCloudControlPlaneLookup(
  client: CloudZeroClient,
): CloudControlPlaneLookup {
  return {
    machineRoute: (machineID, deadlineAtMs, now) =>
      readCompleteView(
        client.materialize(
          queries.cloudMachineRoute.cloudMachineRouteById({ machine_id: machineID }),
          { ttl: 0 },
        ),
        deadlineAtMs,
        now,
      ),
    project: (projectID, deadlineAtMs, now) =>
      readCompleteView(
        client.materialize(
          queries.project.projectById({ project_id: projectID }),
          { ttl: 0 },
        ),
        deadlineAtMs,
        now,
      ),
    session: (sessionID, deadlineAtMs, now) =>
      readCompleteView(
        client.materialize(queries.session.sessionById({ id: sessionID }), { ttl: 0 }),
        deadlineAtMs,
        now,
      ),
    worktree: (worktreeID, deadlineAtMs, now) =>
      readCompleteView(
        client.materialize(
          queries.worktree.worktreeById({ worktree_id: worktreeID }),
          { ttl: 0 },
        ),
        deadlineAtMs,
        now,
      ),
  }
}

export function createCloudControlPlane(options: {
  readonly client: CloudZeroClient
  readonly hydrateCommandRow: (row: CloudCommandRow, deadlineAtMs: number) => Promise<HydratedCloudCommandRow>
  readonly lookup: CloudControlPlaneLookup
  readonly requestingDeviceID: string
  readonly enqueue: CloudControlPlane['enqueue']
  readonly registry: CloudMachinePinRegistry
  readonly decryptRoute: CloudRouteDecrypter
  readonly now?: () => number
}): CloudControlPlane {
  const client = options.client
  const now = options.now ?? Date.now
  const resolveMachineRoute = async (machineID: string): Promise<ResolvedCloudMachineRoute> => {
    const deadlineAtMs = now() + ROUTE_RESOLUTION_DEADLINE_MS
    const row = await options.lookup.machineRoute(machineID, deadlineAtMs, now)
    if (!row || row.machine_id !== machineID) {
      throw new Error('cloud machine route is unavailable from the synchronized fleet')
    }
    const lease = parseCloudMachineLease({
      version: 1,
      machine_id: row.machine_id,
      tunnel_origin: row.tunnel_origin,
      tailscale_origins: row.tailscale_origins,
      machine_public_key: row.machine_public_key,
      encryption_key_fingerprint: row.encryption_key_fingerprint,
      interval_ms: row.interval_ms,
    })
    // the row holds sealed origins. Open them, then validate the addresses as
    // strictly as they were validated before they became encrypted.
    const route = parseCloudMachineRoute({
      ...lease,
      ...(await options.decryptRoute(lease)),
    })
    return {
      route: {
        ...route,
        online: row.online_until_ms > now(),
        lease_expires_at_ms: row.online_until_ms,
      },
      registryMachinePin: options.registry.requireMachinePin(machineID),
    }
  }

  return {
    resolveMachine(machineID) {
      return options.registry.requireMachinePin(machineID)
    },
    resolveMachineRoute,
    async resolveProject(projectID) {
      const deadlineAtMs = now() + ROUTE_RESOLUTION_DEADLINE_MS
      const project = await options.lookup.project(projectID, deadlineAtMs, now)
      if (!project || project.project_id !== projectID || !project.machine_id) {
        throw new Error('cloud project is unavailable from the synchronized fleet')
      }
      return {
        machineID: project.machine_id,
        registryMachinePin: options.registry.requireMachinePin(project.machine_id),
      }
    },
    async resolveWorktree(worktreeID) {
      const deadlineAtMs = now() + ROUTE_RESOLUTION_DEADLINE_MS
      const worktree = await options.lookup.worktree(worktreeID, deadlineAtMs, now)
      if (!worktree || worktree.worktree_id !== worktreeID || !worktree.machine_id) {
        throw new Error('cloud worktree is unavailable from the synchronized fleet')
      }
      return {
        machineID: worktree.machine_id,
        registryMachinePin: options.registry.requireMachinePin(worktree.machine_id),
      }
    },
    async resolveSession(sessionID) {
      const deadlineAtMs = now() + ROUTE_RESOLUTION_DEADLINE_MS
      const session = await options.lookup.session(sessionID, deadlineAtMs, now)
      if (!session || session.id !== sessionID || !session.machine_id) {
        throw new Error('cloud session is unavailable from the synchronized fleet')
      }
      const machine = await resolveMachineRoute(session.machine_id)
      const descriptor = parseCloudSessionRouteDescriptor({
        version: 1,
        session_id: sessionID,
        machine_id: session.machine_id,
        state: cloudSessionRouteState(session.state),
        tunnel_origin: machine.route.tunnel_origin,
        tailscale_origins: machine.route.tailscale_origins,
        machine_public_key: machine.route.machine_public_key,
        encryption_key_fingerprint: machine.route.encryption_key_fingerprint,
        online: machine.route.online,
        lease_expires_at_ms: machine.route.lease_expires_at_ms,
      })
      return {
        route: descriptor,
        registryMachinePin: machine.registryMachinePin,
      }
    },
    waitForSessionStopped(sessionID, deadlineAtMs) {
      if (!Number.isFinite(deadlineAtMs) || deadlineAtMs <= now()) {
        return Promise.reject(new Error('cloud session stop deadline expired'))
      }
      const view = client.materialize(queries.session.sessionById({ id: sessionID }), {
        ttl: 0,
      })
      return new Promise<void>((resolve, reject) => {
        let settled = false
        let unsubscribe: (() => void) | undefined
        const finish = (
          session: { readonly id?: string; readonly state?: string } | undefined,
          resultType?: 'unknown' | 'complete' | 'error',
          error?: { readonly message?: string },
        ) => {
          if (settled) return
          if (resultType === 'error') {
            settled = true
            clearTimeout(timer)
            unsubscribe?.()
            view.destroy()
            reject(new Error(error?.message ?? 'cloud session stop subscription failed'))
            return
          }
          if (
            session &&
            session.id === sessionID &&
            cloudSessionRouteState(session.state) === 'running'
          ) return
          if (resultType !== 'complete' && session === undefined) return
          settled = true
          clearTimeout(timer)
          unsubscribe?.()
          view.destroy()
          resolve()
        }
        const timer = setTimeout(() => {
          if (settled) return
          settled = true
          unsubscribe?.()
          view.destroy()
          reject(new Error('cloud session did not stop before the deadline'))
        }, deadlineAtMs - now())
        unsubscribe = view.addListener((data, resultType, error) => {
          finish(data, resultType, error)
        })
        if (settled) unsubscribe()
        finish(view.data)
      })
    },
    enqueue(envelope) {
      return options.enqueue(envelope)
    },
    waitForCommand(commandID, deadlineAtMs) {
      if (!Number.isFinite(deadlineAtMs) || deadlineAtMs <= now()) {
        return Promise.reject(new Error('cloud command result deadline expired'))
      }
      const view = client.materialize(
        queries.cloudCommand.cloudCommandByDevice({
          command_id: commandID,
          requesting_device_id: options.requestingDeviceID,
        }),
        { ttl: 0 },
      )
      return new Promise<CloudCommandRow>((resolve, reject) => {
        let settled = false
        let unsubscribe: (() => void) | undefined
        const finish = (result: CloudCommandRow | undefined, error?: unknown) => {
          if (settled) return
          if (error) {
            settled = true
            clearTimeout(timer)
            unsubscribe?.()
            view.destroy()
            reject(error)
            return
          }
          if (
            !result ||
            (result.state !== 'applied' &&
              result.state !== 'failed' &&
              result.state !== 'expired')
          ) return
          if (result.command_id !== commandID) {
            settled = true
            clearTimeout(timer)
            unsubscribe?.()
            view.destroy()
            reject(new Error('cloud command result identity mismatch'))
            return
          }
          settled = true
          clearTimeout(timer)
          unsubscribe?.()
          view.destroy()
          resolve(result)
        }
        const timer = setTimeout(() => {
          if (settled) return
          settled = true
          unsubscribe?.()
          view.destroy()
          reject(new Error('cloud command result timed out'))
        }, deadlineAtMs - now())
        unsubscribe = view.addListener((data, resultType, error) => {
          finish(
            data,
            resultType === 'error'
              ? new Error(error?.message ?? 'cloud command subscription failed')
              : undefined,
          )
        })
        if (settled) unsubscribe()
        finish(view.data)
      }).then((row) => options.hydrateCommandRow(row, deadlineAtMs))
    },
  }
}

function readCompleteView<Row>(
  view: {
    addListener(
      listener: (
        data: Row,
        resultType: 'unknown' | 'complete' | 'error',
        error?: { readonly message?: string },
      ) => void,
    ): () => void
    destroy(): void
  },
  deadlineAtMs: number,
  now: () => number,
): Promise<Row> {
  return new Promise<Row>((resolve, reject) => {
    let settled = false
    let unsubscribe: (() => void) | undefined
    const settle = (run: () => void) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      unsubscribe?.()
      view.destroy()
      run()
    }
    const timer = setTimeout(
      () => settle(() => reject(new Error('cloud fleet route synchronization timed out'))),
      Math.max(0, deadlineAtMs - now()),
    )
    unsubscribe = view.addListener((data, resultType, error) => {
      if (resultType === 'error') {
        settle(() =>
          reject(new Error(error?.message ?? 'cloud fleet route synchronization failed')),
        )
      } else if (resultType === 'complete') {
        settle(() => resolve(data))
      }
    })
    if (settled) unsubscribe()
  })
}

export function createBootstrapMachineRegistry(
  bootstrapPin: PinnedMachineEncryptionKeyV1,
): CloudMachinePinRegistry {
  return Object.freeze({
    requireMachinePin(machineID: string) {
      if (machineID !== bootstrapPin.machine_id) {
        throw new Error(`machine ${machineID} is not yet present in the trusted fleet registry`)
      }
      return bootstrapPin
    },
  })
}
