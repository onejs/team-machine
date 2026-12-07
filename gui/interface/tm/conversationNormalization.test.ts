import type { ActivityItem, ShareItem } from '~/features/tm/types'
import {
  boundedConversationActivityPreview,
  conversationQuestionIdentity,
  normalizeConversation,
} from './conversationNormalization'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`CONVERSATION_NORMALIZATION_FAIL ${message}`)
    process.exit(1)
  }
}

function ids(items: ReturnType<typeof normalizeConversation>['timeline']) {
  return items.map((item) => item.id).join(',')
}

const causalOrder = normalizeConversation({
  activity: [
    { id: 'assistant', kind: 'assistant', title: 'assistant', body: 'done', tsMs: 1_000, seq: 7 },
    { id: 'user', kind: 'user', title: 'user', body: 'go', tsMs: 1_000 },
    { id: 'tool', kind: 'tool', title: 'exec', tsMs: 1_000 },
    { id: 'question', kind: 'question', title: 'question', body: 'continue?', tsMs: 1_000 },
    { id: 'proof', kind: 'share', title: 'proof', tsMs: 1_000 },
  ],
})
assert(
  ids(causalOrder.timeline) === 'user,tool,question,assistant,proof',
  'same-timestamp rows follow causal user/activity/question/assistant/attachment order even with a partial seq'
)

const reconciled = normalizeConversation({
  activity: [
    { id: 'queued', kind: 'user', title: 'user', body: 'optimistic', status: 'queued', tsMs: 1 },
    { id: 'failed', kind: 'user', title: 'user', body: 'retry me', status: 'failed', tsMs: 2 },
    { id: 'stream', kind: 'assistant', title: 'assistant', body: 'partial', streaming: true, tsMs: 3 },
    { id: 'durable', kind: 'assistant', title: 'assistant', body: 'saved', tsMs: 4 },
  ],
  pendingUsers: 'pin',
  includeStreamingAssistant: false,
})
assert(ids(reconciled.timeline) === 'failed,durable', 'failed rows stay chronological while pending and live assistant rows reconcile separately')
assert(reconciled.pendingUsers.map((item) => item.id).join(',') === 'queued', 'only queued/sending users are pinned after durable rows')

const sentMidTurn = normalizeConversation({
  activity: [
    { id: 'prev-reply', kind: 'assistant', title: 'assistant', body: 'working', tsMs: 100, seq: 10 },
    { id: 'local:s1:1', kind: 'user', title: 'user', body: 'hey', status: 'sent', tsMs: 200, seq: 99 },
    { id: 'tool-1', kind: 'tool', title: 'exec', body: 'cargo test', tsMs: 250, seq: 12 },
    { id: 'live-reply', kind: 'assistant', title: 'assistant', body: 'streaming...', streaming: true, tsMs: 300 },
  ],
  pendingUsers: 'pin',
  includeStreamingAssistant: false,
})
assert(
  ids(sentMidTurn.timeline) === 'prev-reply,local:s1:1,tool-1' && sentMidTurn.pendingUsers.length === 0,
  'a provisional send sequence cannot put a user below a command that started later'
)

const sentWithLaterReply = normalizeConversation({
  activity: [
    { id: 'local:s1:1', kind: 'user', title: 'user', body: 'hey', status: 'sent', tsMs: 200, seq: 11 },
    { id: 'reply-after', kind: 'assistant', title: 'assistant', body: 'got it', tsMs: 400, seq: 12 },
  ],
  pendingUsers: 'pin',
  includeStreamingAssistant: false,
})
assert(
  ids(sentWithLaterReply.timeline) === 'local:s1:1,reply-after' && sentWithLaterReply.pendingUsers.length === 0,
  'a sent row un-pins chronologically once a later durable assistant reply lands'
)

const questionActivity: ActivityItem[] = [
  { id: 'old', kind: 'question', title: 'question', options: ['old choice'], tsMs: 10, seq: 10 },
  { id: 'latest', kind: 'question', title: 'question', options: ['ship', 'hold'], tsMs: 20, seq: 20 },
  { id: 'answer', kind: 'user', title: 'user', body: 'ship', status: 'answered', tsMs: 21, seq: 21 },
]
const questionState = normalizeConversation({ activity: questionActivity, awaiting: true }).question
assert(questionState.activeQuestionId === 'latest', 'only the latest question is active while awaiting')
assert(questionState.answerStatus === 'answered', 'an explicit option answer resolves only the latest question')
assert(
  conversationQuestionIdentity(questionActivity[1]!) !== conversationQuestionIdentity({ ...questionActivity[1]!, options: ['ship', 'cancel'] }),
  'a changed option set changes the question semantic identity without changing its server id'
)

const preview = boundedConversationActivityPreview(Array.from({ length: 8 }, (_, index) => index + 1))
assert(preview.join(',') === '1,2,3,6,7,8', 'operational previews retain only the first and latest three records')

// an upload carries the daemon's send time and its message the client's, so
// either clock order must still put the upload directly above its message.
const upload = (id: string, tsMs: number): ActivityItem => ({
  id: `share:${id}`,
  kind: 'share',
  title: 'clip.mov',
  tsMs,
  share: { id, kind: 'file', title: 'clip.mov', path: `/home/attachments/att-${id.repeat(32)}.mov`, createdAtMs: tsMs },
})
const uploadMessage = (id: string, tsMs: number, seq: number): ActivityItem => ({
  id: `msg:${id}`,
  kind: 'user',
  title: 'user',
  body: `[file 1] /home/attachments/att-${id.repeat(32)}.mov`,
  tsMs,
  seq,
})
for (const [label, messageTs, uploadTs] of [['message first', 100, 150], ['upload first', 150, 100], ['tied', 100, 100]] as const) {
  const sent = normalizeConversation({
    activity: [{ id: 'reply', kind: 'assistant', title: 'assistant', body: 'ok', tsMs: 50, seq: 1 }, uploadMessage('a', messageTs, 2), upload('a', uploadTs)],
  })
  assert(ids(sent.timeline) === 'reply,share:a,msg:a', `an upload sits above its message (${label})`)
}

console.log(`CONVERSATION_NORMALIZATION_PASS cases=${cases}`)
