import {
  verifySignedFleetMembership,
  type SignedFleetMembershipV1,
} from '../../../features/tm/cloud/fleetRegistry'
import type { PinnedMachineEncryptionKeyV1 } from '../../../features/tm/cloud/machineTrust'

// participants must obtain coordinator updates through the cloud carrier too;
// rereading their local registry cannot recover a missed federation broadcast.
export async function refreshParticipantFleetMembership(options: {
  readonly machineID: string
  readonly local: SignedFleetMembershipV1
  readonly fetchCoordinator: (pin: PinnedMachineEncryptionKeyV1) => Promise<unknown>
  readonly install: (signed: SignedFleetMembershipV1) => Promise<void>
}): Promise<void> {
  const { local, machineID } = options
  const adminID = local.snapshot.admin_machine_id
  if (machineID === adminID) return
  const admin = local.snapshot.machines.find(
    (entry) => entry.state === 'active' && entry.encryption_key.machine_id === adminID,
  )
  if (!admin) throw new Error('verified fleet membership omits the active coordinator')
  const next = verifySignedFleetMembership(
    await options.fetchCoordinator(admin.encryption_key),
    local.admin_identity_public_key,
  )
  if (
    next.snapshot.network_id !== local.snapshot.network_id ||
    next.snapshot.admin_machine_id !== adminID
  ) {
    throw new Error('refreshed fleet membership changed its verified coordinator')
  }
  // the daemon owns monotonic revisions, rotations, revocations and the local
  // machine pin. use its existing verified install, never write the registry.
  await options.install(next)
}

// refresh only recovers a coordinator broadcast this participant missed, so it
// does not need lease cadence. each attempt is an encrypted command round trip
// (row push, body upload, coordinator wake and pull, result upload, result
// push), and at the 15s lease interval every participant's attempts doubled
// the network's durable object requests and rows written.
export const FLEET_MEMBERSHIP_REFRESH_INTERVAL_MS = 5 * 60_000

// the lease loop starts maintenance without awaiting a remote command. one
// attempt owns its resources until it settles; shutdown drains it before Zero.
export function createFleetMembershipRefreshTask(options: {
  readonly refresh: () => Promise<void>
  readonly intervalMs: number
  readonly onError: (error: unknown) => void
  readonly now?: () => number
}) {
  const now = options.now ?? Date.now
  let nextAttemptAt = 0
  let inFlight: Promise<void> | undefined
  let stopped = false
  return {
    tick(): Promise<void> | undefined {
      if (stopped) return
      if (inFlight) return inFlight
      const startedAt = now()
      if (startedAt < nextAttemptAt) return
      nextAttemptAt = startedAt + options.intervalMs
      inFlight = Promise.resolve()
        .then(options.refresh)
        .catch(options.onError)
        .finally(() => { inFlight = undefined })
      return inFlight
    },
    async stop(): Promise<void> {
      stopped = true
      await inFlight
    },
  }
}
