import {
  addPendingMessage,
  applySendDelivery,
  newLocalMessageId,
  pendingUserMessage,
} from '../session/sendModel'
import { EMPTY_MODEL } from './storeRuntime'

// the daemon holds a send to a temporarily unreachable owner on the fleet
// command queue and acks pending_offline (src/delivery.rs). the edge row must
// read queued — failed would make the sender resend a second copy — while
// terminal and unknown statuses keep failing closed.

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`SEND_OFFLINE_QUEUE_FAIL ${message}`)
    process.exit(1)
  }
}

function settled(delivery: { status: string; reason?: string; question?: string }) {
  const id = newLocalMessageId('s1')
  const added = addPendingMessage(EMPTY_MODEL, 's1', pendingUserMessage(id, 'flag answer', 1))
  return applySendDelivery(added, 's1', id, delivery).activityBySession.s1[0]
}

{
  const row = settled({ status: 'pending_offline', reason: 'its owner did not acknowledge within the wait (fleet command c1 held for it)' })
  assert(row.status === 'queued', 'pending_offline shows queued, never failed')
  assert(
    row.statusDetail === 'its owner did not acknowledge within the wait (fleet command c1 held for it)',
    'pending_offline retains the daemon reason with its lease evidence',
  )
}

{
  const row = settled({ status: 'pending_offline' })
  assert(row.status === 'queued', 'pending_offline without a reason still shows queued')
  assert(
    typeof row.statusDetail === 'string' && !/not delivered/i.test(row.statusDetail),
    'pending_offline without a reason never claims failure',
  )
}

{
  const row = settled({ status: 'offline', reason: 'target agent is gone' })
  assert(row.status === 'failed', 'terminal offline stays failed')
  assert(row.statusDetail === 'target agent is gone', 'terminal offline retains its reason')
  assert(settled({ status: 'cold_target' }).status === 'failed', 'cold_target stays failed')
  assert(settled({ status: 'rejected_self' }).status === 'failed', 'rejected_self stays failed')
  assert(settled({ status: 'bogus_future_status' }).status === 'failed', 'unknown status fails closed')
}

console.log(`sendOfflineQueue.test passed (${cases} cases)`)
