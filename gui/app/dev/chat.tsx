import { style } from 'one'
import { demoAnswer } from '~/features/tm/demoFixture'
import { DEMO_QUESTION } from '~/features/tm/demoWorkspace'
import type { ActivityItem } from '~/features/tm/types'
import { column } from '~/interface/layout'
import { HandoffDividerRow, PendingHandoffRow } from '~/interface/tm/mobile/PendingHandoffRow'
import { renderChatRow } from '~/interface/tm/mobile/SessionFeed'
import { PHONE_CHAT_ACTIVITY } from '~/interface/tm/mobile/phoneChatFixture'
import { buildSessionChatSegments } from '~/interface/tm/mobile/sessionFeedModel'

// hidden design boards for chat: a turn's activity rows (`scripts/capture.ts rows`) and a
// typical chat with every row kind and the assistant's markdown forms (`scripts/capture.ts chat`)
const t0 = 1780579000000
// after the phone fixture's seqs, so the two conversations never interleave
let seq = 100
const item = (kind: ActivityItem['kind'], title: string, body: string, status?: string): ActivityItem =>
  ({ id: `rows-${++seq}`, seq, tsMs: t0 + seq * 1000, kind, title, body, status })
const run = (cmd: string, status = 'done') => item('tool', 'exec_command', JSON.stringify({ cmd }), status)
const read = (path: string) => item('tool', 'Read', JSON.stringify({ file_path: path }), 'done')
const say = (text: string) => item('assistant', 'assistant', text)
const wake = (text: string) => ({ ...item('user', 'user', `[team-machine] wake: ${text}`), id: `wake:${seq}` })
const system = (text: string): ActivityItem => ({ ...item('user', 'user', `[team-machine] ${text}`), sender: { kind: 'system', component: 'daemon' } })
const NOTE = [
  'Replaced the one-native-portal seam with the engine Photos contract.',
  'Paging, permissions and exports now go through PhotoKit on the compiled receiver.',
  'The SDK bindings and the Nitro receiver compiled separate copies of OneSDKRuntime; they now share one module.',
  'Validated on the iPhone 17 Pro simulator: cold open, scrollback, export of 40 assets.',
  'Remaining: the HMR edit path still reloads the whole bundle, tracked on the lane task.',
  'Landing after the CI run on origin/landing finishes.',
  'Captures are in the share folder.',
].join(' ')

const ACTIVITY: ActivityItem[] = [
  item('user', 'user', 'Retire the stub seams and tell me what is left.', 'done'),
  run('git status --short'),
  read('gui/interface/tm/mobile/SessionFeed.tsx'),
  say('Synced the worktree; waiting for the CI run to finish.'),
  run(`tm task update t-mx1 --note "${NOTE}"`),
  run('tm wait --job w-b59d1f'),
  wake('the build you were waiting on finished.'),
  run('bun run check:types --scope gui'),
  wake('job w-b59d1f finished clean in 4m.'),
  system('Worker x cannot continue because its provider account hit a hard limit.\nIt was moved to another account and resumed.'),
  run('cargo test -p tm session::turns'),
  read('src/session/turns.rs'),
  say('The run is green. Two checks failed on beast.'),
  run('tm task create "Series: One SDK seams retired" --parent t-mx1'),
  run('tm send peach-app-proofs-lead "Both fixtures pass on beast."'),
  run('tm run --who model:neon --slug cache-eviction-policy --prompt "Size the LRU by bytes."'),
  run('tm send cache-eviction-policy "Use the replay trace for the hit rate."'),
  run('bun test sync', 'failed'),
  read('src/sync/merge.ts'),
  run('git diff --stat'),
  say('Fixed the cursor and landed it.'),
]

// agy's checklist: each update_steps call restates the list, and the row keeps the newest
const steps = (...status: string[]) => item('tool', 'Run update_steps', JSON.stringify({
  steps: ['Read the tile cache', 'Bound the cache by bytes', 'Run bun run test:map', 'Write up the hit rate'].map((title, index) => ({ title, status: status[index] ?? 'pending' })),
}), 'done')
const PLAN = buildSessionChatSegments([
  item('user', 'user', 'Size the tile cache by bytes and measure the hit rate.', 'done'),
  steps('in_progress'),
  read('src/map/cache.ts'),
  steps('done', 'in_progress'),
  run('bun run test:map', 'running'),
  steps('done', 'done', 'in_progress'),
], false, false).timelineRows

const { timelineRows } = buildSessionChatSegments(ACTIVITY, false, false)
const OPEN = timelineRows.find((row) => row.type === 'eventGroup' && row.items.length > 2)
const NOTE_ROW = timelineRows.find((row) => row.type === 'fleet' && row.chips.length === 1 && !!row.chips[0]?.message)

const markdown = [0, 1, 2, 3].map((format) => say(demoAnswer('Sync conflict resolution', 'src/sync/merge.ts', 'bun run test:sync', 49 + format, 17, format)))
const question: ActivityItem = { ...item('question', 'question', DEMO_QUESTION.text, 'waiting'), options: DEMO_QUESTION.options }
// a chat opens with its spawn receipt, which shares a line with the opening time
const spawn: ActivityItem = { id: 'rows-spawn', seq: 0, tsMs: PHONE_CHAT_ACTIVITY[0]!.tsMs - 1000, kind: 'lifecycle', title: 'spawn claude', body: '' }
const TYPICAL = buildSessionChatSegments(
  [spawn, ...PHONE_CHAT_ACTIVITY.slice(0, 16), ...ACTIVITY.slice(1), ...markdown, question],
  true,
  false,
).timelineRows

const board = style(column, { flexShrink: 0, gap: 16, paddingTop: 24, backgroundColor: 'var(--background)' })

export default function ChatDesignRoute() {
  return (
    <div {...board}>
      <div {...column} data-testid="rows-collapsed">
        {timelineRows.map((row) => renderChatRow(row, () => {}, { compactMac: false, sessionId: 'rows' }))}
      </div>
      <div {...column} data-testid="rows-plan">
        {PLAN.map((row) => renderChatRow(row, () => {}, { compactMac: false, sessionId: 'plan' }))}
      </div>
      <div {...column} data-testid="chat-typical">
        {TYPICAL.map((row) => renderChatRow(row, () => {}, { compactMac: false, sessionId: 'chat' }))}
      </div>
      <div {...column} data-testid="rows-handoff">
        {renderChatRow({ type: 'notice', id: 'rows-handoff-ref', text: 'Resumed session', tsMs: t0 + 180_000 }, () => {}, { compactMac: false, sessionId: 'handoff' })}
        <PendingHandoffRow handoff={{ sourceId: 'handoff', fromLabel: 'Opus', fromHarness: 'claude', toLabel: 'Sol', toHarness: 'codex' }} />
        <HandoffDividerRow from={{ label: 'Opus', harness: 'claude' }} to={{ label: 'Sol', harness: 'codex' }} tsMs={t0 + 240_000} />
      </div>
      {OPEN ? (
        <div {...column} data-testid="rows-open">
          {renderChatRow(OPEN, () => {}, { compactMac: false, sessionId: 'rows', disclosed: true })}
        </div>
      ) : null}
      {NOTE_ROW ? (
        <div {...column} data-testid="rows-note">
          {renderChatRow(NOTE_ROW, () => {}, { compactMac: false, sessionId: 'rows', disclosed: true })}
        </div>
      ) : null}
    </div>
  )
}
