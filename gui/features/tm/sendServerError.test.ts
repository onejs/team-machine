import {
  addPendingMessage,
  applySendDelivery,
  deleteFailedLocalMessage,
  failedControlMessage,
  newLocalMessageId,
  pendingUserMessage,
  reviveFailedMessage,
} from '../session/sendModel'
import { classifyMessageDelivery } from './confirmMessageDelivery'
import { EMPTY_MODEL } from './storeRuntime'

// the locally drawn row exists only for the encrypted cloud edge, where no
// daemon replica seeds the Zero row. over the daemon `message.send` writes the
// row itself and these helpers never run.

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`SEND_SERVER_ERROR_FAIL ${message}`)
    process.exit(1)
  }
}

{
  const id = newLocalMessageId('s1')
  const pending = pendingUserMessage(id, 'three visible states', 1)
  assert(pending.status === 'sending', 'a new local row starts in the off-device sending state')
  const added = addPendingMessage(EMPTY_MODEL, 's1', pending)
  const delivered = applySendDelivery(added, 's1', id, { status: 'delivered' })
  assert(delivered.activityBySession.s1[0].status === 'sent', 'edge delivery advances the same row')
  assert(delivered.activityBySession.s1[0].id === id, 'delivery preserves the message identity')
  assert(newLocalMessageId('s1') !== id, 'local ids are unique')
}

{
  const item = failedControlMessage('pick option 2', { message: 'not awaiting an answer' })
  assert(item.kind === 'user' && item.status === 'failed', 'failed control rows are failed user rows')
  assert(item.body === 'pick option 2', 'the rejected text stays visible in the row')
  assert(item.statusDetail === 'not awaiting an answer', 'the daemon reason is the status detail')
  const other = failedControlMessage('again', new Error('boom'))
  assert(item.id !== other.id, 'failed control rows get unique ids')
}

{
  const model = {
    ...EMPTY_MODEL,
    activityBySession: {
      s1: [
        {
          id: 'local:s1:1:1',
          kind: 'user',
          title: 'user',
          body: 'retry me',
          status: 'failed',
          tsMs: 1,
        },
        {
          id: 'durable',
          kind: 'user',
          title: 'user',
          body: 'keep me',
          status: 'failed',
          tsMs: 2,
          seq: 2,
        },
      ],
    },
  } as typeof EMPTY_MODEL
  const revived = reviveFailedMessage(model, 's1', 'local:s1:1:1')
  assert(revived.activityBySession.s1[0].status === 'sending', 'resend restarts the off-device state')
  assert(revived.activityBySession.s1[0].id === 'local:s1:1:1', 'resend keeps the stable message id')
  const deleted = deleteFailedLocalMessage(model, 's1', 'local:s1:1:1')
  assert(deleted.activityBySession.s1.length === 1, 'delete removes one failed local row')
  const preserved = deleteFailedLocalMessage(deleted, 's1', 'durable')
  assert(preserved === deleted, 'delete cannot remove a durable failed row')
}

{
  assert(classifyMessageDelivery(undefined) === 'pending', 'absent row waits for seed')
  assert(classifyMessageDelivery({ status: 'sending' }) === 'pending', 'seeded sending row waits for settlement')
  assert(classifyMessageDelivery({ status: null }) === 'confirmed', 'durable timeline-folded row with null status confirms delivery')
  assert(classifyMessageDelivery({ status: 'queued' }) === 'confirmed', 'queued mailbox row confirms delivery')
  assert(classifyMessageDelivery({ status: 'sent' }) === 'confirmed', 'sent row confirms delivery')
  assert(classifyMessageDelivery({ status: 'failed' }) === 'failed', 'failed row rejects delivery')
}

console.log(`sendServerError.test passed (${cases} cases)`)
