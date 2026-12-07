import {
  buildSessionChat,
  buildSessionChatSegments,
  buildSessionSummary,
  collapsedUserMessageText,
  editDiffLines,
  editExcerpt,
  eventItemFilePaths,
  eventLineText,
  extractActiveTools,
  fileDiffPreviewPlaceholder,
  fleetCommandLabel,
  formatCommandText,
  formatTimeSeparator,
  isDefinitelyCollapsibleUserMessage,
  isRowAutoDisclosed,
  MAX_FILE_BURST_CARDS,
  nextFeedEntry,
  normalizeSummaryMarkdown,
  noticeParts,
  partitionEventGroupItems,
  shouldShowUserMessagePreview,
  stripUserMetadataWrappers,
  trailingToolGroup,
  userMessageAccessibilityPreview,
  wrapLongTokensForNative,
  type ChatRow,
} from './sessionFeedModel'
import type { ActivityItem } from '~/features/tm/types'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`SESSION_FEED_MODEL_FAIL ${message}`)
    process.exit(1)
  }
}

const completedTool: ActivityItem = {
  id: 'tool-10', kind: 'tool', title: 'exec_command', body: 'echo done',
  status: 'done', seq: 10, tsMs: 100,
}
const completedGroup = trailingToolGroup(buildSessionChat([completedTool], false))
assert(completedGroup?.type === 'eventGroup' && completedGroup.seq === 10 && !completedGroup.anyRunning, 'the completed tail remains the spinner candidate')
assert(!trailingToolGroup(buildSessionChat([
  completedTool,
  { id: 'reply-11', kind: 'assistant', title: 'assistant', body: 'Done', seq: 11, tsMs: 101 },
], false)), 'committed prose ends the tool group')

const oldQuestion: ActivityItem = {
  id: 'q-old',
  kind: 'question',
  title: 'question',
  body: 'Old prompt?',
  options: ['ship', 'old no'],
  tsMs: 10,
  seq: 10,
}

const currentQuestion: ActivityItem = {
  id: 'q-current',
  kind: 'question',
  title: 'question',
  body: 'Current prompt?',
  options: ['ship', 'hold'],
  tsMs: 30,
  seq: 30,
}

const unrelatedLaterUser: ActivityItem = {
  id: 'u-later',
  kind: 'user',
  title: 'user',
  body: 'not an answer',
  tsMs: 40,
  seq: 40,
}

const rows = buildSessionChat([oldQuestion, currentQuestion, unrelatedLaterUser], true)
const questions = rows.filter((row) => row.type === 'question')

assert(questions.length === 2, 'questions remain in the chat')
assert(questions[0]?.id === 'q-old' && questions[0].answerable === false, 'old question is not answerable')
assert(questions[0]?.answerStatus === undefined, 'unrelated later user text does not mark old question answered')
assert(questions[1]?.id === 'q-current' && questions[1].answerable === true, 'latest pending question is answerable')

const sameLabelRows = buildSessionChat(
  [
    oldQuestion,
    currentQuestion,
    {
      id: 'u-same-label',
      kind: 'user',
      title: 'user',
      body: 'ship',
      status: 'answered',
      tsMs: 31,
      seq: 31,
    },
  ],
  false
)
const sameLabelQuestions = sameLabelRows.filter((row) => row.type === 'question')
assert(sameLabelQuestions[0]?.answerStatus === undefined, 'same-label answer does not mark an old question answered')
assert(sameLabelQuestions[1]?.answerStatus === 'answered', 'same-label answer applies only to the latest question')

const answeredRows = buildSessionChat(
  [
    currentQuestion,
    {
      id: 'u-answer',
      kind: 'user',
      title: 'user',
      body: 'ship',
      status: 'answered',
      tsMs: 31,
      seq: 31,
    },
  ],
  false
)
const answeredQuestion = answeredRows.find((row) => row.type === 'question')

assert(answeredQuestion?.type === 'question', 'answered question row remains visible')
assert(answeredQuestion?.answerable === false, 'answered question does not keep active options')
assert(answeredQuestion?.answerStatus === 'answered', 'explicit answer row marks the question answered')

const notAwaitingRows = buildSessionChat([currentQuestion], false)
const inactiveQuestion = notAwaitingRows.find((row) => row.type === 'question')
assert(inactiveQuestion?.type === 'question' && inactiveQuestion.answerable === false, 'questions are inactive when session is not awaiting')

const sameTimestampRows = buildSessionChat(
  [
    { id: 'tool-1', kind: 'tool', title: 'read_file', body: 'path: a.ts', tsMs: 1000, seq: 8 },
    { id: 'user-1', kind: 'user', title: 'user', body: 'now do it', tsMs: 1000, seq: 9 },
  ],
  false
)
assert(sameTimestampRows[0]?.type === 'eventGroup', 'tool row renders before same-timestamp user by seq')
assert(sameTimestampRows[1]?.type === 'user', 'user row keeps seq order after same-timestamp tool')

// a user message and the assistant reply it triggered land in the same activity
// batch with the SAME timestamp and no distinguishing seq → the user must still
// sort first. (input order is reply-then-message to prove the comparator reorders.)
const tieNoSeqRows = buildSessionChat(
  [
    { id: 'asst-tie', kind: 'assistant', title: 'assistant', body: 'the answer is 4', tsMs: 2000 },
    { id: 'user-tie', kind: 'user', title: 'user', body: 'what is 2+2', tsMs: 2000 },
  ],
  false
)
assert(tieNoSeqRows[0]?.type === 'user', 'same-timestamp, no-seq: user message sorts before the assistant reply')
assert(tieNoSeqRows[1]?.type === 'assistant', 'same-timestamp, no-seq: assistant reply follows the user message')

// the realistic case: the user message has NO seq but the assistant reply DOES, same
// timestamp. the old comparator treated the missing seq as MAX and pushed the user
// message BELOW the reply — this guards that regression.
const tiePartialSeqRows = buildSessionChat(
  [
    { id: 'asst-seq', kind: 'assistant', title: 'assistant', body: 'done', tsMs: 3000, seq: 7 },
    { id: 'user-noseq', kind: 'user', title: 'user', body: 'go', tsMs: 3000 },
  ],
  false
)
assert(tiePartialSeqRows[0]?.type === 'user', 'same-timestamp, seq-less user still sorts before a seq tagged assistant reply')
assert(tiePartialSeqRows[1]?.type === 'assistant', 'same-timestamp, seq tagged assistant reply follows the seq-less user message')

const pendingBottomRows = buildSessionChat(
  [
    { id: 'queued-local', kind: 'user', title: 'user', body: 'waiting for accept', status: 'queued', tsMs: 1 },
    { id: 'confirmed-after', kind: 'assistant', title: 'assistant', body: 'already confirmed', tsMs: 2, seq: 2 },
  ],
  false
)
assert(pendingBottomRows.at(-1)?.id === 'queued-local', 'queued local user message stays at the bottom until confirmed')
const pendingBelowStreamingRows = buildSessionChat(
  [
    { id: 'sending-local', kind: 'user', title: 'user', body: 'still pending', status: 'sending', tsMs: 3 },
  ],
  false,
  { text: 'live assistant text', tsMs: 2, seq: 2 }
)
assert(
  pendingBelowStreamingRows.map((row) => row.id).join(',') === 'assistant:2,sending-local',
  'a pending local message remains the final chat row while assistant text streams'
)

const failedChronologyRows = buildSessionChat(
  [
    { id: 'failed-local', kind: 'user', title: 'user', body: 'did not send', status: 'failed', tsMs: 1 },
    { id: 'confirmed-after', kind: 'assistant', title: 'assistant', body: 'newer durable row', tsMs: 2, seq: 2 },
  ],
  false
)
assert(failedChronologyRows[0]?.id === 'failed-local', 'a failed local row keeps its chronological position')
assert(failedChronologyRows[1]?.id === 'confirmed-after', 'newer durable rows stay after the failed row')

// summary activity items are not rendered in the live mobile chat.
const summaryActivityRows = buildSessionChat(
  [
    { id: 'sum-1', kind: 'summary', title: 'rolling summary', body: 'did stuff', tsMs: 1000, seq: 1 },
    { id: 'asst-1', kind: 'assistant', title: 'assistant', body: 'real prose', tsMs: 1001, seq: 2 },
  ],
  false
)
assert(summaryActivityRows.length === 1, 'summary activity items are dropped from the chat')
assert(summaryActivityRows[0]?.type === 'assistant', 'only the live assistant prose remains')

const summaryRows = buildSessionSummary([
  { id: 'asst-hidden', kind: 'assistant', title: 'assistant', body: 'full chat must not show', tsMs: 900, seq: 1 },
  {
    id: 'sum-1',
    kind: 'summary',
    title: '## Latest work',
    body: '### Current state\n- wired summary mode\n  - nested item\n1. tested model\n\n`Team Machine` still streams',
    tsMs: 1000,
    seq: 2,
  },
])
assert(summaryRows.length === 1, 'summary mode projects only summary activity')
assert(!summaryRows[0]?.text.includes('full chat'), 'summary mode excludes full chat activity text')
assert(
  summaryRows[0]?.text === 'Latest work Current state. wired summary mode. nested item. tested model `Team Machine` still streams',
  `summary markdown is flattened for designer summary mode: ${summaryRows[0]?.text}`
)
assert(!summaryRows[0]?.text.includes('\n'), 'summary mode collapses list newlines into one wall of text')

assert(
  normalizeSummaryMarkdown('| key | value |\n| --- | --- |\n| status | **done** |') === 'key, value. status, **done**',
  'summary markdown table whitespace collapses without table formatting'
)

const toolRows = buildSessionChat(
  [
    { id: 'tool-a', kind: 'tool', title: 'read_file', body: 'path: a.ts', status: 'done', tsMs: 1000, seq: 1 },
    { id: 'tool-b', kind: 'tool', title: 'rg', body: 'pattern: chat', status: 'done', tsMs: 1001, seq: 2 },
    { id: 'assistant', kind: 'assistant', title: 'assistant', body: 'I found it.', tsMs: 1002, seq: 3 },
    { id: 'tool-c', kind: 'tool', title: 'bun test', body: 'sessionFeedModel', status: 'running', tsMs: 1003, seq: 4 },
  ],
  false
)
const firstToolGroup = toolRows[0]
assert(firstToolGroup?.type === 'eventGroup' && firstToolGroup.kind === 'activity', 'consecutive tool calls fold into an activity group')
assert(firstToolGroup?.type === 'eventGroup' && firstToolGroup.items.length === 2, 'tool group carries both tool calls')
assert(firstToolGroup?.type === 'eventGroup' && firstToolGroup.hiddenCount === 0, 'tool group reports no omitted details')
assert(toolRows[1]?.type === 'assistant', 'assistant prose breaks a tool run')
assert(toolRows[2]?.type === 'eventGroup' && toolRows[2].kind === 'activity', 'single tool after prose still renders as compact activity row')

const prependedToolRows = buildSessionChat(
  [
    { id: 'tool-older', kind: 'tool', title: 'read_file', tsMs: 999, seq: 0 },
    { id: 'tool-a', kind: 'tool', title: 'read_file', tsMs: 1000, seq: 1 },
    { id: 'tool-b', kind: 'tool', title: 'rg', tsMs: 1001, seq: 2 },
    { id: 'assistant', kind: 'assistant', title: 'assistant', body: 'I found it.', tsMs: 1002, seq: 3 },
  ],
  false
)
assert(
  prependedToolRows[0]?.id === firstToolGroup?.id,
  'prepending into an activity run preserves its disclosure and native anchor identity'
)

const appendedTailRows = buildSessionChat(
  [
    { id: 'assistant', kind: 'assistant', title: 'assistant', body: 'Working.', tsMs: 1000, seq: 1 },
    { id: 'tail-tool-a', kind: 'tool', title: 'read_file', tsMs: 1001, seq: 2 },
    { id: 'tail-tool-b', kind: 'tool', title: 'rg', tsMs: 1002, seq: 3 },
  ],
  false
)
const appendedTailRowsNext = buildSessionChat(
  [
    { id: 'assistant', kind: 'assistant', title: 'assistant', body: 'Working.', tsMs: 1000, seq: 1 },
    { id: 'tail-tool-a', kind: 'tool', title: 'read_file', tsMs: 1001, seq: 2 },
    { id: 'tail-tool-b', kind: 'tool', title: 'rg', tsMs: 1002, seq: 3 },
    { id: 'tail-tool-c', kind: 'tool', title: 'bun test', tsMs: 1003, seq: 4 },
  ],
  false
)
assert(
  appendedTailRows.at(-1)?.id === appendedTailRowsNext.at(-1)?.id,
  'appending into the live activity run preserves its disclosure identity'
)

const closedTailRows = buildSessionChat(
  [
    { id: 'assistant', kind: 'assistant', title: 'assistant', body: 'Working.', tsMs: 1000, seq: 1 },
    { id: 'tail-tool-a', kind: 'tool', title: 'read_file', tsMs: 1001, seq: 2 },
    { id: 'tail-tool-b', kind: 'tool', title: 'rg', tsMs: 1002, seq: 3 },
    { id: 'tail-reply', kind: 'assistant', title: 'assistant', body: 'Done.', tsMs: 1003, seq: 4 },
  ],
  false
)
const liveTailGroup = appendedTailRows.at(-1)
const closedTailGroup = closedTailRows.at(-2)
assert(
  liveTailGroup?.type === 'eventGroup' &&
    closedTailGroup?.type === 'eventGroup' &&
    closedTailGroup.id === liveTailGroup.id &&
    liveTailGroup.disclosureIds?.some((id) => closedTailGroup.disclosureIds?.includes(id)) === true,
  'a live activity run closed by a reply keeps its row and the disclosure opened while it ran'
)

const fourToolGroup = buildSessionChat(
  Array.from({ length: 4 }, (_, index) => ({
    id: `four-tool-${index + 1}`,
    kind: 'tool' as const,
    title: 'exec_command',
    body: JSON.stringify({ cmd: `command ${index + 1}` }),
    tsMs: 1_000 + index,
    seq: index + 1,
  })),
  false
)[0]
assert(
  fourToolGroup?.type === 'eventGroup' && fourToolGroup.items.length === 4 && fourToolGroup.hiddenCount === 0,
  'a four-item group keeps all four items without hiding a single line behind an earlier count'
)

const fiveToolGroup = buildSessionChat(
  Array.from({ length: 5 }, (_, index) => ({
    id: `short-tool-${index + 1}`,
    kind: 'tool' as const,
    title: 'exec_command',
    body: JSON.stringify({ cmd: `command ${index + 1}` }),
    tsMs: 1_000 + index,
    seq: index + 1,
  })),
  false
)[0]
assert(
  fiveToolGroup?.type === 'eventGroup' &&
    fiveToolGroup.items.length === 3 &&
    fiveToolGroup.items.map((item) => item.id).join(',') === 'short-tool-3,short-tool-4,short-tool-5' &&
    fiveToolGroup.hiddenCount === 2,
  'a five-item group shows only the last three items with two earlier hidden'
)

const rawCommandGroup = buildSessionChat(
  [
    { id: 'raw-command-1', kind: 'tool', title: 'cargo test -p api-doc fold_event_into_parts', tsMs: 1_000, seq: 1 },
    { id: 'raw-command-2', kind: 'tool', title: 'cargo run --bin mock-harness -- --session streaming-pipeline', tsMs: 2_000, seq: 2 },
  ],
  false
)[0]
assert(
  rawCommandGroup?.type === 'eventGroup' && rawCommandGroup.summary === 'Ran 2 commands',
  'raw command titles use the same compositional command summary as structured exec calls'
)

const storedToolGroupRows = buildSessionChat(
  [
    {
      id: 'activity-turn-1',
      kind: 'tool',
      title: '14 actions',
      status: 'done',
      tsMs: 14_000,
      seq: 14,
      groupCount: 14,
      groupSummary: { run: 13, edit: 1, read: 0, search: 0, fetch: 0, todo: 0, other: 0, failed: 0 },
      groupItems: [
        {
          id: 'tool-1',
          kind: 'tool',
          title: 'exec_command',
          body: JSON.stringify({ cmd: 'find the activity source' }),
          status: 'done',
          tsMs: 1_000,
          seq: 1,
        },
        {
          id: 'tool-2',
          kind: 'tool',
          title: 'exec_command',
          body: JSON.stringify({ cmd: 'read the activity model' }),
          status: 'done',
          tsMs: 2_000,
          seq: 2,
        },
        {
          id: 'tool-3',
          kind: 'tool',
          title: 'exec_command',
          body: JSON.stringify({ cmd: 'trace the mobile renderer' }),
          status: 'done',
          tsMs: 3_000,
          seq: 3,
        },
        {
          id: 'tool-12',
          kind: 'tool',
          title: 'exec_command',
          body: JSON.stringify({ cmd: 'rg "activity_group" src gui' }),
          status: 'done',
          tsMs: 12_000,
          seq: 12,
        },
        {
          id: 'file-13',
          kind: 'file',
          title: 'modified',
          body: 'src/sync/writer.rs',
          status: 'done',
          tsMs: 13_000,
          seq: 13,
        },
        {
          id: 'tool-14',
          kind: 'tool',
          title: 'exec_command',
          body: JSON.stringify({ cmd: 'cargo test --bin tm sync::writer' }),
          status: 'done',
          tsMs: 14_000,
          seq: 14,
        },
      ],
    },
  ],
  false
)
const storedToolGroup = storedToolGroupRows[0]
assert(storedToolGroupRows.length === 1, 'stored activity group renders as one chat row')
assert(
  storedToolGroup?.type === 'eventGroup' && storedToolGroup.totalCount === 14,
  'stored activity group displays the server total instead of its preview length'
)
assert(
  storedToolGroup?.type === 'eventGroup' && storedToolGroup.items.length === 3,
  'stored activity group keeps only the latest three items for display'
)
assert(
  storedToolGroup?.type === 'eventGroup' && storedToolGroup.hiddenCount === 11,
  'stored activity group reports the exact earlier count omitted before the tail'
)
assert(
  storedToolGroup?.type === 'eventGroup' && storedToolGroup.summary === 'Ran 13 commands, edited a file',
  'stored activity group uses the server facet counts instead of recounting its bounded preview'
)
assert(
  storedToolGroup?.type === 'eventGroup' && storedToolGroup.id.includes('activity-turn-1'),
  'stored activity group identity stays tied to the stored row as preview items rotate'
)
assert(
  storedToolGroup?.type === 'eventGroup' && formatCommandText(storedToolGroup.items[2]!) === 'cargo test --bin tm sync::writer',
  'stored activity group renders the command rather than raw JSON'
)

const oldDaemonToolGroup = buildSessionChat(
  [
    {
      id: 'old-daemon-activity-turn',
      kind: 'tool',
      title: '139 actions',
      status: 'done',
      tsMs: 139_000,
      seq: 139,
      groupCount: 139,
      groupSummary: { run: 0, edit: 0, read: 0, search: 0, fetch: 0, todo: 0, other: 139, failed: 0 },
      groupItems: Array.from({ length: 3 }, (_, index) => ({
        id: `old-daemon-tool-${index + 1}`,
        kind: 'tool' as const,
        title: 'exec_command',
        body: JSON.stringify({ cmd: `recent command ${index + 1}` }),
        tsMs: 137_000 + index * 1_000,
        seq: 137 + index,
      })),
    },
  ],
  false
)[0]
assert(
  oldDaemonToolGroup?.type === 'eventGroup'
    && oldDaemonToolGroup.summary === 'Used 139 tools'
    && oldDaemonToolGroup.hiddenCount === 136,
  'old daemon preview reports the authoritative total and exact hidden count'
)

const activeStoredToolGroup = buildSessionChat(
  [
    {
      id: 'activity-turn-1',
      kind: 'tool',
      title: '14 actions',
      status: 'running',
      tsMs: 14_000,
      seq: 14,
      groupCount: 14,
      groupSummary: storedToolGroup?.type === 'eventGroup' ? storedToolGroup.summaryCounts : undefined,
      groupItems: storedToolGroup?.type === 'eventGroup'
        ? storedToolGroup.items
            .filter((item) => item.kind === 'tool' || item.kind === 'file')
            .map((item) => ({ ...item, kind: item.kind as 'tool' | 'file' }))
        : [],
    },
    {
      id: 'tool-15',
      kind: 'tool',
      title: 'exec_command',
      body: 'bun run typecheck',
      status: 'running',
      tsMs: 15_000,
      seq: 15,
    },
  ],
  false
)[0]
assert(
  activeStoredToolGroup?.type === 'eventGroup' &&
    activeStoredToolGroup.items.length === 3 &&
    activeStoredToolGroup.hiddenCount === 12,
  'live activity keeps the tail three preview and updated earlier count instead of growing the expanded row'
)
assert(
  activeStoredToolGroup?.type === 'eventGroup' && activeStoredToolGroup.items.at(-1)?.id === 'tool-15',
  'live activity keeps the newest command in the retained preview'
)

const fileRows = buildSessionChat(
  [
    { id: 'file-a', kind: 'file', title: 'modified', body: 'a.ts', tsMs: 1000, seq: 1 },
    { id: 'file-b', kind: 'file', title: 'modified', body: 'b.ts', tsMs: 1001, seq: 2 },
    { id: 'tool-a', kind: 'tool', title: 'read_file', body: 'path: a.ts', tsMs: 1002, seq: 3 },
  ],
  false
)
assert(fileRows.length === 1, 'adjacent file/tool noise compacts into one activity row')
assert(fileRows[0]?.type === 'eventGroup' && fileRows[0].kind === 'activity' && fileRows[0].items.length === 3, 'activity row carries interleaved file and tool details')
assert(fileRows[0]?.type === 'eventGroup' && fileRows[0].hiddenCount === 0, 'activity row reports no omitted details')
assert(
  fileRows[0]?.type === 'eventGroup' && fileRows[0].summary === 'Edited 2 files, read a file',
  'mobile and desktop share one activity summary: the total, not a per-kind inventory'
)

const formattedCommand = eventLineText({
  id: 'tool-json',
  kind: 'tool',
  title: 'exec',
  body: JSON.stringify({
    cmd: 'bun test interface/tm/mobile/sessionFeedModel.test.ts',
    env: { FORCE_COLOR: '1', CI: false },
  }),
})
assert(
  formattedCommand === 'bun test interface/tm/mobile/sessionFeedModel.test.ts',
  'command JSON renders as the readable command text'
)
assert(
  formatCommandText({
    id: 'tool-condensed',
    kind: 'tool',
    title: 'exec_command',
    body: 'cmd: rg "queued" gui/interface',
  }) === 'rg "queued" gui/interface',
  'condensed command args drop the raw tool label and cmd prefix'
)
assert(
  eventLineText({
    id: 'tool-composite-exec',
    kind: 'tool',
    title: 'exec',
    body: 'const rows = await Promise.all([tools.exec_command({ cmd: "rg foo" }), tools.view_image({ path: "/tmp/a.png" })])',
  }) === 'rg foo',
  'composite executor source renders the first command instead of a generic action label'
)
assert(
  eventLineText({
    id: 'tool-composite-exec-json',
    kind: 'tool',
    title: 'exec',
    body: 'const r = await tools.exec_command({"cmd":"git log --oneline --decorate origin/main..HEAD","workdir":"/Users/developer/team-machine","yield_time_ms":10000}); text(r.ou…',
  }) === 'git log --oneline --decorate origin/main..HEAD',
  'real code-mode JSON arguments retain the exact command when the outer preview is truncated'
)
assert(
  eventLineText({
    id: 'tool-composite-exec-jobs',
    kind: 'tool',
    title: 'exec',
    body: 'const jobs=[\n ["tracking-options",{cmd:"git log -1 --format=\'%H %s\' HEAD",max_output_tokens:2000}],\n ["capture",{cmd:"jq -c . log.jsonl"}]\n];\nconst res=await Promise.allSettled(jobs.map(([,a])=>tools.exec_command(a)));',
  }) === "git log -1 --format='%H %s' HEAD",
  'a code-mode jobs list built before the call still names its command'
)
assert(fleetCommandLabel('tm task create --help') === undefined, 'task help is not a created task')
const templateCommand = {
  id: 'tool-composite-exec-template',
  kind: 'tool' as const,
  title: 'exec',
  body: 'const r = await tools.exec_command({cmd:`rg -n "chat" gui/…',
}
assert(
  eventLineText(templateCommand) === 'rg -n "chat" gui/' &&
    formatCommandText(templateCommand) === 'rg -n "chat" gui/',
  'expanded rows and details both recover the literal command prefix from Codex template strings'
)
assert(
  eventLineText({
    id: 'tool-composite-exec-truncated-command',
    kind: 'tool',
    title: 'exec',
    body: 'const r = await tools.exec_command({cmd:"rg -n \\"activity.tool_call\\" /Users/developer/.team-machine/scopes/team-machine/logs/m10463.events.jsonl | tail -20 and then a long suffix…',
  }) === 'rg -n "activity.tool_call" /Users/developer/.team-machine/scopes/team-machine/logs/m10463.events.jsonl | tail -20 and then a long suffix',
  'a command truncated before its closing quote still exposes its honest visible prefix'
)
assert(
  eventLineText({
    id: 'tool-composite-image',
    kind: 'tool',
    title: 'exec',
    body: 'const image = await tools.view_image({ path: "/tmp/a.png" })',
  }) === 'view image /tmp/a.png',
  'composite image source includes the useful target'
)
assert(
  eventLineText({
    id: 'tool-apply-patch',
    kind: 'tool',
    title: 'apply_patch',
    body: '*** Begin Patch\n*** Update File: gui/a.ts\n@@\n-old\n+new\n*** End Patch',
  }) === 'apply changes',
  'patch payload renders as a plain action label'
)
assert(
  eventLineText({
    id: 'tool-apply-patch-json',
    kind: 'tool',
    title: 'apply_patch',
    body: '{"input":"*** Begin Patch\\n*** Update File: gui/a.ts\\n*** End Patch"}',
  }) === 'apply changes',
  'json-wrapped patch payload renders as a plain action label'
)
assert(
  eventLineText({
    id: 'tool-code-mode-apply-patch-truncated',
    kind: 'tool',
    title: 'exec',
    body: 'const patch = "*** Begin Patch\\n*** Delete File: /Users/developer/.worktrees/example/docs/audit.md\\n*** End Pat…',
  }) === 'apply changes',
  'a code-mode patch preview truncated before tools.apply_patch hides its raw source'
)
assert(
  eventLineText({
    id: 'tool-shell-patch-marker',
    kind: 'tool',
    title: 'exec',
    body: 'echo "*** Begin Patch"',
  }) === 'echo "*** Begin Patch"',
  'an ordinary shell command mentioning a patch marker remains visible'
)
assert(
  eventLineText({
    id: 'tool-write-stdin',
    kind: 'tool',
    title: 'write_stdin',
    body: 'session_id: 63655, chars, yield_time_ms: 1000, max_output_tokens: 12000',
  }) === 'continue command',
  'condensed command continuation hides internal session and timing parameters'
)
assert(
  eventLineText({
    id: 'tool-wait',
    kind: 'tool',
    title: 'wait',
    body: 'cell_id: 11, yield_time_ms: 10000, max_tokens: 30000',
  }) === 'wait for command',
  'condensed command wait hides internal cell and timing parameters'
)
assert(
  eventLineText({
    id: 'tool-shell-mentions-tools',
    kind: 'tool',
    title: 'exec',
    body: '{"cmd":"rg \\"tools.exec_command\\" gui/"}',
  }) === 'rg "tools.exec_command" gui/',
  'ordinary shell commands mentioning tools keep their command text'
)

const longToolBody = `{"cmd":"${'x'.repeat(900)}"}`
const longToolRows = buildSessionChat(
  [{ id: 'tool-long', kind: 'tool', title: 'exec', body: longToolBody, tsMs: 1000, seq: 1 }],
  false
)
const longTool = longToolRows[0]
assert(
  longTool?.type === 'eventGroup' && (longTool.items[0]?.body?.length ?? 0) > 260,
  'expanded command details keep more than the old one-line 260 character cap'
)

const oversizedJsonRows = buildSessionChat(
  [
    {
      id: 'tool-oversized-json',
      kind: 'tool',
      title: 'exec',
      body: JSON.stringify({ cmd: 'x'.repeat(2300), env: { CI: true } }),
      tsMs: 1000,
      seq: 1,
    },
  ],
  false
)
const oversizedJson = oversizedJsonRows[0]
const oversizedJsonFormatted =
  oversizedJson?.type === 'eventGroup' ? eventLineText(oversizedJson.items[0]!) : ''
assert(
  oversizedJsonFormatted.startsWith('x'),
  'oversized valid JSON is parsed to command text before display truncation'
)
assert(
  !oversizedJsonFormatted.trimStart().startsWith('{') && !oversizedJsonFormatted.startsWith('cmd: '),
  'oversized valid JSON must not fall back to raw JSON or a cmd prefix'
)

const stateOnlyRows = buildSessionChat(
  [
    { id: 'state-a', kind: 'state', title: 'unknown', tsMs: 1000, seq: 1 },
    { id: 'state-b', kind: 'state', title: 'turn', tsMs: 1001, seq: 2 },
  ],
  false
)
assert(stateOnlyRows.length === 1, 'state marker noise collapses into one activity row')
assert(
  stateOnlyRows[0]?.type === 'eventGroup' && stateOnlyRows[0].items[0]?.title === 'session activity',
  'generic unknown activity labels are replaced before rendering'
)

// separators mark day turns only: a sixteen-minute gap on the same day is
// not worth a marker since every message already prints its own time.
const localNoon = new Date(2027, 4, 15, 12, 0, 0).getTime()
const timeRows = buildSessionChat(
  [
    { id: 'u-1', kind: 'user', title: 'user', body: 'first', tsMs: localNoon, seq: 1 },
    { id: 'u-2', kind: 'user', title: 'user', body: 'nearby', tsMs: localNoon + 60_000, seq: 2 },
    { id: 'u-3', kind: 'user', title: 'user', body: 'later', tsMs: localNoon + 16 * 60_000, seq: 3 },
  ],
  false
).filter((row) => row.daySeparator !== undefined)
assert(timeRows.length === 1, 'same-day gaps render no timestamp separators after the first')

const dayTurnRows = buildSessionChat(
  [
    { id: 'u-4', kind: 'user', title: 'user', body: 'today', tsMs: localNoon, seq: 1 },
    { id: 'u-5', kind: 'user', title: 'user', body: 'tomorrow', tsMs: localNoon + 24 * 60 * 60_000, seq: 2 },
  ],
  false
).filter((row) => row.daySeparator !== undefined)
assert(dayTurnRows.length === 2, 'timestamp separators appear initially and at day turns')

// a backfill that prepends same-day rows must not delete any row the native
// list may be anchored on: the old first row keeps its id and only loses its label.
const backfillTail = [
  { id: 'u-6', kind: 'user' as const, title: 'user', body: 'newer', tsMs: localNoon + 60_000, seq: 6 },
]
const backfillBefore = buildSessionChat(backfillTail, false)
const backfillAfter = buildSessionChat(
  [{ id: 'u-5b', kind: 'user', title: 'user', body: 'older', tsMs: localNoon, seq: 5 }, ...backfillTail],
  false
)
assert(
  backfillBefore.every((row) => backfillAfter.some((after) => after.id === row.id)),
  'prepending older rows keeps every loaded row id'
)
assert(
  backfillBefore[0]?.daySeparator !== undefined &&
    backfillAfter.find((row) => row.id === 'u-6')?.daySeparator === undefined,
  'the day label moves to the new first row'
)
const pagedTail = buildSessionChatSegments(backfillTail, false, true, undefined, { omitLeadingDaySeparator: true }).timelineRows
assert(
  pagedTail[0]?.daySeparator === undefined,
  'omitting leading day separator while older pages remain keeps anchor row height stable on load-more'
)

const epochPlaceholderRows = buildSessionChat(
  [
    { id: 'tool-zero', kind: 'tool', title: 'error', body: 'failed before timestamp', tsMs: 0, seq: 1 },
    { id: 'assistant-real', kind: 'assistant', title: 'assistant', body: 'real update', tsMs: 1_800_000_000_000, seq: 2 },
  ],
  false
)
const epochTimeRows = epochPlaceholderRows.filter((row) => row.daySeparator !== undefined)
assert(epochTimeRows.length === 1, 'epoch placeholder timestamps do not render date separators')
assert(
  !formatTimeSeparator(epochTimeRows[0]!.daySeparator!).includes('1969'),
  'epoch placeholder timestamp never renders as 1969'
)

// a long user message must render VERBATIM — never truncated. the user's own
// words have to stay fully readable and copyable (regression: an 800-char cap
// silently cut off long sends, and the clipped text was all you could copy out).
const longUserBody = `Team Machine message from agent ${'x'.repeat(2200)}`
const longUserRows = buildSessionChat(
  [{ id: 'u-long', kind: 'user', title: 'user', body: longUserBody, tsMs: 50, seq: 50 }],
  false
)
const longUser = longUserRows.find((row) => row.type === 'user')
const longUserText = longUser?.type === 'user' ? longUser.text : ''
assert(longUser?.type === 'user', 'long user row remains visible')
assert(longUserText === longUserBody, 'long user message renders verbatim — never truncated')
assert(!longUserText.endsWith('...'), 'long user message is not cut off with an ellipsis')

// the agent's prose reply is shown in full too (same data-loss class).
const longAssistantBody = `reply ${'y'.repeat(5000)}`
const longAssistantRows = buildSessionChat(
  [{ id: 'a-long', kind: 'assistant', title: 'assistant', body: longAssistantBody, tsMs: 60, seq: 60 }],
  false
)
const longAssistant = longAssistantRows.find((row) => row.type === 'assistant')
const longAssistantText = longAssistant?.type === 'assistant' ? longAssistant.text : ''
assert(longAssistantText === longAssistantBody, 'long assistant message renders verbatim — never truncated')

const attachActivity: ActivityItem[] = [
  { id: 'u1', kind: 'user', title: 'user', body: 'take a look', tsMs: 100, seq: 1 },
  { id: 'a1', kind: 'assistant', title: 'assistant', body: 'here you go', tsMs: 200, seq: 2 },
]
function imageShare(id: string, tsMs: number, seq: number): ActivityItem {
  const share = { id, kind: 'file' as const, title: 'shot.png', path: 'shot.png', mimeType: 'image/png', createdAtMs: tsMs }
  return { id, kind: 'share', title: share.title, share, tsMs, seq }
}
const attachRows = buildSessionChat([
  ...attachActivity,
  imageShare('s1', 150, 1),
  imageShare('s2', 160, 1),
  { id: 'lifecycle', kind: 'lifecycle', title: 'Session ended', tsMs: 170, seq: 1 },
  imageShare('s3', 180, 1),
], false)
assert(
  attachRows.map((r) => r.type).join(',') === 'user,attachment,notice,attachment,assistant',
  'a lifecycle notice appears in its timeline position and separates galleries'
)
const attachRow = attachRows.find((r) => r.type === 'attachment')
assert(
  attachRow?.type === 'attachment' && attachRow.group.type === 'gallery' &&
    attachRow.group.items.map((item) => item.id).join(',') === 's1,s2',
  'adjacent image shares become one gallery in timeline order'
)
// no attachments → identical to the plain-feed shape (backward compatible).
const plain = buildSessionChat(attachActivity, false)
assert(plain.every((r) => r.type !== 'attachment'), 'no attachment rows when none are shared')

const streamingRows = buildSessionChat(
  [
    { id: 'u-stream', kind: 'user', title: 'user', body: 'write it', status: 'sending', tsMs: 100, seq: 1 },
    { id: 'derived-stream', kind: 'assistant', title: 'assistant', body: 'stale partial', streaming: true, tsMs: 190, seq: 2 },
  ],
  false,
  { text: 'partial response', tsMs: 200, seq: 2 }
)
const streamingAssistant = streamingRows.at(-1)
assert(streamingAssistant?.type === 'assistant', 'streaming assistant renders immediately before pending sends')
assert(
  streamingAssistant?.type === 'assistant' && streamingAssistant.text === 'partial response',
  'streaming assistant row uses the live WebSocket text'
)
assert(streamingRows.at(-2)?.id === 'u-stream', 'a response that started after a send stays below that send')
assert(
  streamingRows.filter((row) => row.type === 'assistant').length === 1,
  'streaming slot replaces the derived activity overlay instead of duplicating it'
)
const finalizedStreamingRows = buildSessionChat([
  { id: 'u-stream', kind: 'user', title: 'user', body: 'write it', tsMs: 100, seq: 1 },
  { id: 'durable-assistant', kind: 'assistant', title: 'assistant', body: 'complete response', tsMs: 210, seq: 3 },
], false)
const finalizedAssistant = finalizedStreamingRows.at(-1)
assert(
  finalizedAssistant?.type === 'assistant' && finalizedAssistant.text === 'complete response',
  'the durable assistant row replaces the transient slot after completion'
)

// ── one natural line per activity item ──────────────────────────────────────
// the chat renders these as plain prose, so no raw JSON, no `key: ` noise, and no
// full absolute path may survive into the line.
assert(
  eventLineText({ id: 'l1', kind: 'tool', title: 'exec', body: JSON.stringify({ cmd: 'bun test feed' }) }) ===
    'bun test feed',
  'a shell command renders alone, without its exec label'
)
assert(
  eventLineText({ id: 'l2', kind: 'tool', title: 'read_file', body: 'file_path: /Users/developer/team-machine/gui/interface/tm/mobile/SessionFeed.tsx' }) ===
    'read_file mobile/SessionFeed.tsx',
  'a self-evident path arg drops its key and shortens to the last two segments'
)
assert(
  eventLineText({ id: 'l3', kind: 'tool', title: 'rg', body: 'pattern: chat' }) === 'rg chat',
  'a pattern arg reads as prose after the tool name'
)
const jsonLine = eventLineText({
  id: 'l4',
  kind: 'tool',
  title: 'Grep',
  body: '{"pattern":"queued","glob":"*.tsx"}',
})
assert(
  !jsonLine.includes('{') && !jsonLine.includes('"'),
  `raw JSON args must never reach the chat line, got ${jsonLine}`
)
assert(jsonLine === 'Grep queued', 'JSON args condense to their meaningful value')
assert(
  eventLineText({ id: 'l5', kind: 'state', title: 'unknown' }) === 'unknown',
  'an item with no args falls back to its title'
)
assert(
  eventLineText({ id: 'l6', kind: 'tool', title: 'exec', body: JSON.stringify({ cmd: 'y'.repeat(400) }) }).length <= 180,
  'a pathological arg is clamped to one readable line'
)

const inboxAnswerRows = buildSessionChat([
  {
    id: 'inbox-answer:i-123-42-0',
    kind: 'user',
    title: 'user',
    body: 'inbox answer i-123-42-0 (Ship (after QA):\nLight and Dark?): Yes, thanks!\nTell @reviewer.',
  },
  {
    id: 'r42:evt-000123',
    kind: 'user',
    title: 'user',
    body: 'inbox answer i-123 (Which account?): Use mine.',
  },
  {
    id: 'r42:evt-000124',
    kind: 'user',
    title: 'user',
    body: 'inbox answer i-example (example): ordinary text',
  },
], false)
assert(
  inboxAnswerRows.map((row) => row.type === 'user' && row.text).join('|') ===
    'Yes, thanks!\nTell @reviewer.|Use mine.|inbox answer i-example (example): ordinary text',
  'inbox answer bubbles use the reply text for current and historical rows',
)

assert(
  stripUserMetadataWrappers('Ship it\n\n[This message was dictated via voice.]') === 'Ship it',
  'trailing voice dictation marker is stripped from user bubbles',
)
assert(
  stripUserMetadataWrappers('[This message was dictated via voice.]\n\nLooks good!') === 'Looks good!',
  'leading voice dictation marker is stripped from user bubbles',
)
assert(
  stripUserMetadataWrappers('Run the audit\n\n[team-machine launch-id: r365791]') === 'Run the audit',
  'trailing launch-id marker is stripped from user bubbles',
)
assert(
  stripUserMetadataWrappers('[This message was dictated via voice.]\n\nFix it\n\n[team-machine launch-id: r365791]') === 'Fix it',
  'both leading voice note and trailing launch-id are stripped together',
)
assert(
  stripUserMetadataWrappers('[This message was dictated via voice.]') === '[This message was dictated via voice.]',
  'a message containing only a metadata wrapper is not blanked',
)
assert(
  stripUserMetadataWrappers('Quoted:\n  [This message was dictated via voice.]') ===
    'Quoted:\n  [This message was dictated via voice.]',
  'indented literal marker lines are preserved and not stripped as generated metadata',
)
const metadataWrappedUserRows = buildSessionChat([
  { id: 'u-voice', kind: 'user', title: 'user', body: 'Hello there\n\n[This message was dictated via voice.]', tsMs: 100, seq: 1 },
  { id: 'u-pending', kind: 'user', title: 'user', body: 'Pending voice\n\n[This message was dictated via voice.]', status: 'sending', tsMs: 101 },
], false)
assert(
  metadataWrappedUserRows.map((row) => row.type === 'user' && row.text).join('|') === 'Hello there|Pending voice',
  'both durable and pending user bubbles strip raw voice metadata wrappers for display',
)
assert(
  metadataWrappedUserRows.every((row) => row.type === 'user' && row.rawText?.endsWith('[This message was dictated via voice.]')),
  'stripped user rows preserve rawText so retries resend the original payload unchanged',
)

const agentMail = '[team-machine] agent mail from s314537 (track-n-owner)\nFirst line\n\nSecond line\n[team-machine] end agent mail'
const [agentMailRow, quotedMailRow, launchedMailRow] = buildSessionChat([
  { id: 'mail', kind: 'user', title: 'user', body: agentMail, seq: 10 },
  { id: 'quote', kind: 'user', title: 'user', body: agentMail.split('\n').slice(0, -1).join('\n'), seq: 11 },
  { id: 'launched', kind: 'user', title: 'user', body: `${agentMail}\n\n[team-machine launch-id: s336902]`, seq: 12 },
], false)
assert(launchedMailRow?.type === 'user' && launchedMailRow.sender?.kind === 'principal' && launchedMailRow.sender.id === 's314537' && launchedMailRow.text === 'First line\n\nSecond line',
  'agent mail followed by a launch-id line still shows its sender')
assert(
  agentMailRow?.type === 'user' && agentMailRow.text === 'First line\n\nSecond line' &&
    agentMailRow.rawText === agentMail && agentMailRow.sender?.kind === 'principal' &&
    agentMailRow.sender.id === 's314537' && agentMailRow.sender.label === 'track-n-owner',
  'historical agent mail displays the sender and body and preserves the original text',
)
assert(quotedMailRow?.type === 'user' && !quotedMailRow.sender && quotedMailRow.text.startsWith('[team-machine]'),
  'an incomplete mail envelope remains ordinary user text')

// ── collapsed user message keeps its first lines and bounds native layout ──────
assert(
  collapsedUserMessageText('short single-line prompt') === 'short single-line prompt',
  'a short single-line user message passes through unchanged when collapsed'
)
assert(
  !isDefinitelyCollapsibleUserMessage('short single-line prompt'),
  'a short single-line user message requires native line-wrap measurement'
)
assert(
  !isDefinitelyCollapsibleUserMessage('line one\nline two') && isDefinitelyCollapsibleUserMessage('one\ntwo\nthree\nfour'),
  'a message is definitely collapsible once it has more lines than the collapsed preview shows'
)
assert(
  isDefinitelyCollapsibleUserMessage('a'.repeat(500)),
  'a long single-line message is definitely collapsible without hidden text measurement'
)
assert(
  collapsedUserMessageText('first line\n' + 'x'.repeat(70_000)).length <= 201 && collapsedUserMessageText('first line\n' + 'x'.repeat(70_000)).startsWith('first line\nxxx'),
  'a multiline 70KB user message collapses to a bounded preview of its first lines'
)
assert(
  collapsedUserMessageText('\n\nfirst line  \nsecond line') === 'first line\nsecond line' &&
    collapsedUserMessageText('one\ntwo\nthree\nfour') === 'one\ntwo\nthree…',
  'collapsed user message trims blank edges and marks only lines it leaves out'
)
assert(
  wrapLongTokensForNative('short ordinary words stay untouched') === 'short ordinary words stay untouched',
  'wrapLongTokensForNative leaves normal prose untouched'
)
const wrappedShareId = wrapLongTokensForNative('share-folder-m151782-38fdcf46d527b4ea-1a20a53227f-e51381b8844c25f7')
assert(
  wrappedShareId.includes('m151782-\u200B38fdcf46d527') && wrappedShareId.replace(/\u200B/g, '') === 'share-folder-m151782-38fdcf46d527b4ea-1a20a53227f-e51381b8844c25f7',
  'wrapLongTokensForNative inserts zero-width break opportunities inside long share ids without altering characters'
)
const wrappedHashPath = wrapLongTokensForNative('/Users/alex/att-bf220be8e9bb07c320a487e618ec8d25.png')
assert(
  wrappedHashPath.includes('bf220be8e9bb\u200B07c320a487e6\u200B18ec8d25') && wrappedHashPath.replace(/\u200B/g, '') === '/Users/alex/att-bf220be8e9bb07c320a487e618ec8d25.png',
  'wrapLongTokensForNative inserts zero-width breaks inside long unbroken hex filenames'
)
const mixedEmojiToken = 'abcdefghijk🤖abcdefghijklmn'
const wrappedEmojiToken = wrapLongTokensForNative(mixedEmojiToken)
assert(
  wrappedEmojiToken === 'abcdefghijk🤖\u200Babcdefghijkl\u200Bmn' && !Buffer.from(wrappedEmojiToken, 'utf8').toString('utf8').includes('\uFFFD'),
  'wrapLongTokensForNative never splits UTF-16 surrogate emoji pairs'
)
const combiningAccentToken = 'abcdefghijke\u0301abcdefghijklmn'
assert(
  wrapLongTokensForNative(combiningAccentToken) === 'abcdefghijke\u0301\u200Babcdefghijkl\u200Bmn',
  'wrapLongTokensForNative never splits combining accents from their base character'
)
const zwjAndKeycapToken = 'abcdefghijk👨‍👩‍👧‍👦#\uFE0F\u20E3abcdefghijkl'
assert(
  wrapLongTokensForNative(zwjAndKeycapToken) === 'abcdefghijk👨‍👩‍👧‍👦\u200B#\uFE0F\u20E3abcdefghijk\u200Bl',
  'wrapLongTokensForNative keeps ZWJ emoji and keycap delimiter sequences whole'
)
const longCollapsedSingleLine = collapsedUserMessageText('z'.repeat(70_000))
assert(
  longCollapsedSingleLine.length <= 201 && longCollapsedSingleLine.endsWith('…'),
  'a single-line 70KB user message clamps its collapsed display string before native layout'
)
const hugeAccessibilityPreview = userMessageAccessibilityPreview(`first line\n${'m'.repeat(70_000)}`)
assert(
  hugeAccessibilityPreview.length <= 240 && hugeAccessibilityPreview.startsWith('first line m'),
  'accessibility label preview collapses whitespace and bounds length for huge user messages'
)

const spawnNotice = noticeParts('spawn by alex on dev-128: direct request', '4:10 PM', 'you')
assert(spawnNotice.label === 'Started by you' && spawnNotice.meta === '4:10 PM', 'spawn notice collapses to who started it and the time')
assert(noticeParts('spawn by cli:local-cli: direct request').label === 'Started', 'spawn notice without a starter never prints the receipt actor')
assert(spawnNotice.detail === 'spawn by alex on dev-128: direct request', 'spawn notice detail keeps the full receipt')
const stoppedNotice = noticeParts('stopped by alex: finished from mobile', '4:12 PM')
assert(stoppedNotice.label === 'Stopped' && stoppedNotice.meta === '4:12 PM', 'stop notice collapses to its verb and time')
const endedNotice = noticeParts('Session ended', '4:15 PM')
assert(endedNotice.label === 'Session ended' && endedNotice.meta === '4:15 PM' && endedNotice.detail === undefined, 'session ended stays one line')
const otherNotice = noticeParts('something bespoke happened', '4:20 PM')
assert(otherNotice.label === 'something bespoke happened' && otherNotice.detail === undefined, 'unknown notices stay verbatim')

const lifecycleFilterRows = buildSessionChat([
  { id: 'lc-spawn', kind: 'lifecycle', title: 'spawn by alex on dev-128: direct request', tsMs: 1_700_000_000_000, seq: 1 },
  { id: 'lc-starting', kind: 'lifecycle', title: 'Starting', tsMs: 1_700_000_001_000, seq: 2 },
  { id: 'lc-user', kind: 'user', title: 'user', body: 'hi', tsMs: 1_700_000_002_000, seq: 3 },
  { id: 'lc-resumed', kind: 'lifecycle', title: 'Resumed on main', tsMs: 1_700_000_003_000, seq: 4 },
  { id: 'lc-respawn', kind: 'lifecycle', title: 'respawn by lead: handoff', tsMs: 1_700_000_004_000, seq: 5 },
  { id: 'lc-interrupt', kind: 'lifecycle', title: 'interrupt by alex: paused', tsMs: 1_700_000_005_000, seq: 6 },
  { id: 'lc-stopped', kind: 'lifecycle', title: 'stopped by alex: done', tsMs: 1_700_000_006_000, seq: 7 },
  { id: 'lc-spawn-later', kind: 'lifecycle', title: 'spawn by operator: new run', tsMs: 1_700_000_006_500, seq: 8 },
  { id: 'lc-finished', kind: 'lifecycle', title: 'finish by agent: complete', tsMs: 1_700_000_007_000, seq: 9 },
  { id: 'lc-ended', kind: 'lifecycle', title: 'Session ended', tsMs: 1_700_000_008_000, seq: 10 },
], false)
assert(
  lifecycleFilterRows.filter((row) => row.type === 'notice').map((row) => row.id).join(',') ===
    'lc-spawn,lc-resumed,lc-respawn,lc-interrupt,lc-stopped,lc-spawn-later,lc-finished,lc-ended',
  'the opening spawn notice stays and only an initial Starting notice is omitted',
)

const fleetRows = buildSessionChat(
  [
    { id: 'ls', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'ls' }), status: 'done', tsMs: 1, seq: 1 },
    { id: 'send', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'cd ~/x && tm send rsi "hi"' }), status: 'done', tsMs: 2, seq: 2 },
    { id: 'run', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'rid=$(tm run --slug fixer --cwd ~/x)' }), status: 'done', tsMs: 3, seq: 3 },
    { id: 'cat', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'cat a' }), status: 'done', tsMs: 4, seq: 4 },
  ],
  false
)
assert(
  fleetRows.map((row) => row.type).join(',') === 'eventGroup,fleet,eventGroup'
    && fleetRows[1]?.type === 'fleet'
    && fleetRows[1].chips.map((chip) => chip.label).join('|') === 'Messaged rsi|Started fixer',
  'consecutive fleet commands become one chip row between tool bursts'
)

const runShellRows = buildSessionChat(
  [
    { id: 'local', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'tm run local -c "git status"' }), status: 'done', tsMs: 1, seq: 1 },
    { id: 'win', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'tm run --window quiet --max 60s -- cargo test' }), status: 'done', tsMs: 2, seq: 2 },
    { id: 'pool', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'tm run --pool profiling -- bun test' }), status: 'done', tsMs: 3, seq: 3 },
    { id: 'machine', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: "tm run --machine mac-3 --wait -- /bin/zsh -lc 'ls -la'" }), status: 'done', tsMs: 4, seq: 4 },
    { id: 'trunc-local', kind: 'tool', title: 'exec_command', body: 'const r = await Promise.allSettled([ tools.exec_command({cmd:"tm task show t-1"}), tools.exec_command({cmd:"tm run lo…', status: 'done', tsMs: 5, seq: 5 },
    { id: 'trunc-dash', kind: 'tool', title: 'exec_command', body: 'const r = await Promise.allSettled([ tools.write_stdin({session_id:1}), tools.exec_command({cmd:"tm run --…', status: 'done', tsMs: 6, seq: 6 },
    { id: 'trunc-machine', kind: 'tool', title: 'exec_command', body: 'const r = await Promise.allSettled([ tools.write_stdin({session_id:1}), tools.exec_command({cmd:"tm run --m…', status: 'done', tsMs: 7, seq: 7 },
    { id: 'trunc-wait', kind: 'tool', title: 'exec_command', body: 'tools.exec_command({cmd:"tm run --machine mac-5 --window narrow --wait…', status: 'done', tsMs: 8, seq: 8 },
  ],
  false,
)
assert(
  runShellRows.length === 1 && runShellRows[0]?.type === 'eventGroup',
  'tm run local, remote/window/pool shell commands, and truncated previews collapse into normal tool rows instead of Started an agent'
)

const realAgentRunRows = buildSessionChat(
  [
    { id: 'agent-group', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'tm run --group md --slug worker-1 --prompt "fix it"' }), status: 'done', tsMs: 10, seq: 1 },
    { id: 'agent-who', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'tm run --who model:sol -p "audit"' }), status: 'done', tsMs: 20, seq: 2 },
    { id: 'agent-pos', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'tm run claude' }), status: 'done', tsMs: 30, seq: 3 },
  ],
  false,
)
assert(
  realAgentRunRows.length === 1
    && realAgentRunRows[0]?.type === 'fleet'
    && realAgentRunRows[0].chips.map((c) => c.label).join('|') === 'Started worker-1|Started an agent|Started an agent',
  'genuine tm run agent launches still render as Started chips'
)

const shareRows = buildSessionChat(
  [
    attachActivity[0]!,
    imageShare('s1', 157, 3),
    ...([
      ['failed-share', 'error', 140],
      ['running-share', 'running', 155],
      ['visible-attachment', 'done', 160],
      ['missing-attachment', 'done', 180],
    ] as const).map(([id, status, tsMs], index): ActivityItem => ({
      id,
      kind: 'tool',
      title: 'exec_command',
      body: JSON.stringify({ cmd: 'tm share ./shot.png' }),
      status,
      tsMs,
      seq: index + 2,
    })),
  ],
  false,
)
assert(
  shareRows.some((row) => row.type === 'attachment' && row.group.id === 'gallery-s1')
    && shareRows.flatMap((row) => row.type === 'fleet' ? row.chips.map((chip) => [chip.item.id, chip.error, chip.running].join(':')) : []).join(',')
      === 'failed-share:true:false,running-share:false:true,missing-attachment:false:false',
  'only suppress a completed share whose matching attachment appears in the timeline'
)

const shareReadRows = buildSessionChat(
  ['tm share', 'tm share list --json --limit 400 2>/dev/null', 'tm share --help 2>&1', 'tm share ./a.md > /tmp/out.log 2>&1'].map((cmd, index): ActivityItem => ({
    id: `read-${index}`,
    kind: 'tool',
    title: 'exec_command',
    body: JSON.stringify({ cmd }),
    status: 'done',
    tsMs: 200 + index * 10,
    seq: index + 1,
  })),
  false,
)
assert(
  shareReadRows.flatMap((row) => row.type === 'fleet' ? row.chips.map((chip) => chip.label) : []).join('|') === 'Shared a.md',
  'share subcommands and shell redirections are not shares'
)

const plumbingRows = buildSessionChat(
  [
    {
      id: 'spawn:r2:1', kind: 'user', title: 'user', tsMs: 1000, seq: 1,
      body: '[team-machine] You were launched by session `coordinator` to do the work below. This is your assignment: start on it now rather than waiting for further confirmation.\n\nLead the platform work.',
    },
    {
      id: 'spawn:r3:1', kind: 'user', title: 'user', tsMs: 1001, seq: 2,
      body: 'Spawned by session `r2` (`lead`): you are assigned Team Machine task t-1: Fix it\nStatus: open\n\nThis launch claims the task for your session. Link commits and mark the task done when complete. Record progress, findings and results as notes on this task (`tm task update t-1 --note`), never as messages. Message your launcher only when you are stopped and cannot do any useful work until it decides; a result, a plan or a finished step is not a blocker.\n\nTask body:\nFix the row.\n\n[team-machine] For a finite assignment, after recording the task result, run `tm finish -m "<your concise result>"` as a shell command in this session. It records the result and notifies your launcher. A final assistant reply alone does not deliver the result. For a continuing role, follow its waiting and succession instructions instead.',
    },
    {
      id: 'r2:evt-1', kind: 'user', title: 'user', tsMs: 1002, seq: 3,
      body: '<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n<summary>Background command "Build the app" completed (exit code 2)</summary>\n</task-notification>',
    },
    {
      id: 'r2:evt-2', kind: 'user', title: 'user', tsMs: 1003, seq: 4,
      body: '[tm wait] job w-1 finished with exit 0 in 5s.\nRead output with `tm wait w-1`.',
    },
  ],
  false
)
const [launchRow, taskRow, plumbingGroup] = plumbingRows
assert(
  launchRow?.type === 'user' && launchRow.text === 'Lead the platform work.'
    && launchRow.sender?.kind === 'principal' && launchRow.sender.id === 'coordinator',
  'a launch brief shows only the brief, sent by its launcher'
)
assert(
  taskRow?.type === 'user'
    && taskRow.text === 'Spawned by session `r2` (`lead`): you are assigned Team Machine task t-1: Fix it\nStatus: open\n\nTask body:\nFix the row.'
    && taskRow.sender?.kind === 'principal' && taskRow.sender.id === 'r2',
  'a task launch drops the fixed claim and finish sentences'
)
const [notification, wait] = plumbingGroup?.type === 'eventGroup' ? plumbingGroup.items : []
assert(
  plumbingRows.length === 3 && notification?.body === '"Build the app" completed (exit code 2)'
    && notification.status === 'failed' && notification.statusDetail?.startsWith('<task-notification>'),
  'a background command notification is one event line that keeps its raw text'
)
assert(
  wait?.body === 'job w-1 finished with exit 0 in 5s.' && wait.status === 'done',
  'a finished wait delivered as a prompt is one event line'
)

// a finished turn folds its calls and in-between sentences under one row; the reply stays out
const T = Date.UTC(2026, 10, 28)
const turnActivity: ActivityItem[] = [
  { id: 'ask-1', kind: 'user', title: 'user', body: 'fix it', tsMs: T + 10_000, seq: 1 },
  { id: 'cmd-1', kind: 'tool', title: 'exec_command', body: 'rg foo', status: 'done', tsMs: T + 11_000, seq: 2 },
  { id: 'say-1', kind: 'assistant', title: 'assistant', body: 'Found it, editing now.', tsMs: T + 12_000, seq: 3 },
  { id: 'edit-1', kind: 'file', title: 'apply_patch', body: 'a.ts', status: 'done', tsMs: T + 13_000, seq: 4 },
  { id: 'cmd-2', kind: 'tool', title: 'exec_command', body: 'bun test', status: 'failed', tsMs: T + 14_000, seq: 5 },
  { id: 'done-1', kind: 'assistant', title: 'assistant', body: 'Fixed.', tsMs: T + 82_000, seq: 6 },
  { id: 'close-1', kind: 'tool', title: 'exec_command', body: 'tm finish', status: 'done', tsMs: T + 83_000, seq: 7 },
  { id: 'ask-2', kind: 'user', title: 'user', body: 'and the docs?', tsMs: T + 90_000, seq: 8 },
  { id: 'cmd-3', kind: 'tool', title: 'exec_command', body: 'ls docs', status: 'done', tsMs: T + 91_000, seq: 9 },
]
const finished = buildSessionChatSegments(turnActivity, false, true, { lastTurnRunning: true }).timelineRows
const work = finished.find((row) => row.type === 'work')
const folded = finished.filter((row) => row.workId)
assert(
  work?.type === 'work' && work.label === 'Worked for 1m 12s'
    && work.summary === 'Ran 2 commands, edited a file 1 failed',
  'a finished turn folds to one row timed from the message to the reply, with its calls summed'
)
assert(
  finished.indexOf(work!) === 1 && folded.map((row) => row.type).join() === 'eventGroup,assistant,eventGroup,fleet'
    && folded.every((row) => row.workId === work!.id),
  'the calls, the sentence between them and the calls after the reply sit under the fold'
)
const reply = finished.find((row) => row.type === 'assistant' && row.text === 'Fixed.')
assert(
  reply && !reply.workId && finished.indexOf(reply) === finished.indexOf(folded.at(-1)!) + 1,
  'the reply that closed the turn stays outside the fold, after every call it holds'
)
assert(
  finished.filter((row) => row.type === 'work').length === 1 && !finished.at(-1)?.workId,
  'the running turn stays open'
)
const settled = buildSessionChatSegments(turnActivity, false, true, { lastTurnRunning: false }).timelineRows
assert(
  settled.filter((row) => row.type === 'work').length === 2 && settled.at(-1)?.workId,
  'once the agent stops, the last turn folds too, even without a reply'
)
const proseOnly = buildSessionChatSegments([
  { id: 'ask-3', kind: 'user', title: 'user', body: 'hi', tsMs: 1_000, seq: 1 },
  { id: 'say-3', kind: 'assistant', title: 'assistant', body: 'Hello.', tsMs: 2_000, seq: 2 },
  { id: 'say-4', kind: 'assistant', title: 'assistant', body: 'Anything else?', tsMs: 3_000, seq: 3 },
], false, true, { lastTurnRunning: false }).timelineRows
assert(!proseOnly.some((row) => row.type === 'work' || row.workId), 'a turn of only prose does not fold')
const untimed = buildSessionChatSegments([
  { id: 'ask-5', kind: 'user', title: 'user', body: 'go', tsMs: 0, seq: 1 },
  { id: 'cmd-5', kind: 'tool', title: 'exec_command', body: 'ls', status: 'done', tsMs: T + 1_000, seq: 2 },
  { id: 'say-5', kind: 'assistant', title: 'assistant', body: 'Done.', tsMs: T + 6_000, seq: 3 },
], false, true, { lastTurnRunning: false }).timelineRows.find((row) => row.type === 'work')
assert(
  !buildSessionChatSegments(turnActivity, false).timelineRows.some((row) => row.type === 'work' || row.workId),
  'without fold the timeline keeps every call in line, as the phone shows it'
)
assert(untimed?.type === 'work' && untimed.label === 'Worked for 5s', 'a message without a time counts the turn from its first call')

const editItem = {
  id: 'edit-1',
  kind: 'tool' as const,
  title: 'edit_file',
  body: JSON.stringify({ path: '/repo/gui/App.tsx', find: 'const a = 1', replace: 'const a = 2' }),
}
assert(eventItemFilePaths(editItem)[0] === '/repo/gui/App.tsx', 'an edit call names its file')
assert(editExcerpt(editItem) === '− const a = 1\n+ const a = 2', 'an edit call shows its own change')
const truncatedEdit = {
  ...editItem,
  body: '{"path":"/repo/gui/App.tsx","find":" line one\\n line two","replace":" line 1',
}
assert(
  editExcerpt(truncatedEdit)?.startsWith('−  line one\n line two'),
  'a capped edit preview still yields its find string'
)
const unterminatedEdit = {
  ...editItem,
  body: '{"path":"/repo/gui/App.tsx","find":" double contentPainted',
}
assert(
  editExcerpt(unterminatedEdit) === '−  double contentPainted',
  'an edit preview cut inside its find string still yields it'
)
assert(
  eventItemFilePaths({ id: 'run-1', kind: 'tool', title: 'bash', body: 'ls' }).length === 0,
  'a command names no file'
)
assert(
  eventItemFilePaths({ id: 'file-1', kind: 'file', title: 'modified', body: 'gui/App.tsx' })[0] === 'gui/App.tsx',
  'a file row names its path'
)
const patch = `*** Begin Patch
*** Update File: /repo/gui/App.tsx
@@
-const a = 1
+const a = 2
@@ function setup()
 keep()
+setup()
*** Add File: App.tsx
+export default function Main() {}
*** Update File: docs/old.md
*** Move to: docs/New title.md
@@
-# Old heading
+# New heading
*** Delete File: legacy.md
*** End Patch`
const patchPaths = ['/repo/gui/App.tsx', 'App.tsx', 'docs/New title.md', 'legacy.md']
const patchItem = { id: 'patch-1', kind: 'tool', title: 'apply_patch', body: patch } as const
for (const item of [
  patchItem,
  { ...patchItem, body: JSON.stringify({ input: patch }) },
  { ...patchItem, title: 'exec', body: `const patch = ${JSON.stringify(patch)}; await tools.apply_patch(patch)` },
  { ...patchItem, title: 'exec', body: `await tools.apply_patch(\`${patch}\`)` },
]) {
  assert(JSON.stringify(eventItemFilePaths(item)) === JSON.stringify(patchPaths), 'every patch file is available by its own path')
  const group = buildSessionChat([{ ...item, status: 'done', tsMs: T }], false)[0]
  if (group?.type !== 'eventGroup') throw new Error('a patch should form a file burst')
  const files = partitionEventGroupItems(group, 0).fileEntries
  assert(JSON.stringify(files.map((file) => file.path)) === JSON.stringify(patchPaths), 'same-named files and moved or deleted files get separate cards')
  assert(
    JSON.stringify(files.map((file) => file.diff.filter((line) => line.kind === 'add').map((line) => line.text)))
      === JSON.stringify([['const a = 2', 'setup()'], ['export default function Main() {}'], ['# New heading'], []]),
    'each card carries its own patch lines across every hunk',
  )
}
assert(
  editDiffLines(patchItem, '/repo/gui/App.tsx').map((line) => line.kind).join(' ') === 'hunk del add hunk ctx add',
  'a patch keeps the hunk boundaries and context for the selected file',
)
assert(
  eventItemFilePaths({ ...patchItem, body: `${patch.split('*** Add File:')[0]}*** Add File: bad-filename…` }).join(' ') === '/repo/gui/App.tsx',
  'a partial header does not create a card for a truncated path',
)
assert(
  eventItemFilePaths({ id: 'read-live', kind: 'tool', title: 'Read', body: '{"file_path":"docs/New title.md"}' })[0] === 'docs/New title.md'
    && eventItemFilePaths({ id: 'read-bare', kind: 'tool', title: 'Read', body: '/repo/gui/assets/icon.png' })[0] === '/repo/gui/assets/icon.png'
    && eventItemFilePaths({ id: 'read-text', kind: 'tool', title: 'Read', body: 'reading the config' }).length === 0,
  'a read call supplies the file path even without a diff',
)

// ── unified fleet verbs, auto-disclosure, and live running tools ─────────────
assert(fleetCommandLabel('tm task create "Ship release"') === 'Created task Ship release', 'tm task create promotes to a fleet chip')
assert(fleetCommandLabel('tm task update t-123 --status done --note "Shipped"') === 'Updated task t-123', 'tm task update with note promotes to a fleet chip')
assert(fleetCommandLabel('tm task update t-123 --status done') === 'Marked t-123 done', 'tm task update status-only puts status in label without fake body')
assert(fleetCommandLabel('tm task slots t-lane --limit 2') === 'Updated slots t-lane', 'tm task slots promotes to a fleet chip')
assert(fleetCommandLabel('tm task list --parent t-lane') === undefined, 'read-only tm task list stays in ordinary command bursts')
assert(fleetCommandLabel('tm wait --board t-lane --digest 1h') === 'Waiting on t-lane', 'tm wait --board promotes to a fleet chip')
assert(fleetCommandLabel('tm wait w-96f1b4') === undefined, 'read-only tm wait status stays in ordinary command bursts')
assert(fleetCommandLabel('tm run land') === 'Queued landing', 'tm run land promotes to a fleet chip')
assert(fleetCommandLabel('tm run land dry_run=true') === undefined, 'dry-run tm run land stays in ordinary command bursts')
assert(fleetCommandLabel('tm git worktree add fix-pip') === 'Created worktree fix-pip', 'tm git worktree add promotes to a fleet chip')
assert(fleetCommandLabel('tm git why commit abc123') === undefined, 'read-only tm git why stays in ordinary command bursts')

const unifiedRows = buildSessionChat([
  { id: 'send-1', kind: 'tool', title: 'bash', body: 'tm send reviewer -m "Ready for review"', status: 'done', seq: 1, tsMs: 100 },
  { id: 'run-active', kind: 'tool', title: 'bash', body: 'cargo test --lib', status: 'running', seq: 2, tsMs: 200 },
], false)
const sendRow = unifiedRows.find((r) => r.type === 'fleet')
const runningGroup = unifiedRows.find((r) => r.type === 'eventGroup')
assert(Boolean(sendRow && isRowAutoDisclosed(sendRow)), 'fleet row with a message auto-discloses identically to tool groups')
assert(Boolean(runningGroup && isRowAutoDisclosed(runningGroup)), 'eventGroup with tools auto-discloses')
const activeTools = extractActiveTools(unifiedRows, true)
assert(activeTools.length === 1 && activeTools[0]?.command === 'cargo test --lib', 'extractActiveTools pulls live trailing running tools while working')
assert(extractActiveTools(unifiedRows, false).length === 0, 'extractActiveTools yields zero tools when not working')
const staleRunningRows = buildSessionChat([
  { id: 'run-stale', kind: 'tool', title: 'bash', body: 'old interrupted cmd', status: 'running', seq: 1, tsMs: 100 },
  { id: 'done-reply', kind: 'assistant', title: 'assistant', body: 'Turn finished.', seq: 2, tsMs: 200 },
], false)
assert(extractActiveTools(staleRunningRows, true).length === 0, 'stale running tool from earlier turn is ignored')
assert(extractActiveTools(buildSessionChat([completedTool], false), true).length === 0, 'idle rows yield zero active tools')

// ── share replies stay human blue with replyTo, unicode escapes decode, taskId binds ──
const userMailReply = buildSessionChat([
  {
    id: 'share-ans-1',
    kind: 'user',
    title: 'user',
    body: '[team-machine] agent mail from user\ninbox answer i-1796158260272-4431-0 (static-frame-path-plan.md): OK, yeah keep an eye on the stub\n[team-machine] end agent mail',
    tsMs: 500,
    seq: 1,
  },
  {
    id: 'share-ans-2',
    kind: 'user',
    title: 'user',
    body: 'About the shared item “plan.md — ~/.scratch/tm-dep-diet-plan” (share share-file-123): And we can definitely start on the cleanup.',
    tsMs: 600,
    seq: 2,
  },
], false)
assert(
  userMailReply[0]?.type === 'user'
    && userMailReply[0].sender === undefined
    && userMailReply[0].text === 'OK, yeah keep an eye on the stub'
    && userMailReply[0].replyTo?.label === 'static-frame-path-plan.md',
  'inbox answer delivered from user stays a human message with replyTo label (never @user incoming bubble)'
)
assert(
  userMailReply[1]?.type === 'user'
    && userMailReply[1].sender === undefined
    && userMailReply[1].text === 'And we can definitely start on the cleanup.'
    && userMailReply[1].replyTo?.label === 'plan.md'
    && userMailReply[1].replyTo?.shareId === 'share-file-123',
  'About the shared item replies strip wrapper prefix into replyTo label and shareId'
)
assert(
  formatCommandText({ id: 'esc-1', kind: 'tool', title: 'bash', body: '{"cmd":"tm task list \\u0026\\u0026 echo ok' }) === 'tm task list && echo ok',
  'truncated JSON command previews unescape unicode sequences like \\u0026'
)
const taskFleetRows = buildSessionChat([
  { id: 't-upd', kind: 'tool', title: 'bash', body: 'tm task update t-mx55gwgm-1pyj0 --status done', status: 'done', tsMs: 700, seq: 1 },
  { id: 'send-ml', kind: 'tool', title: 'bash', body: 'tm send boundary -m "Answer:\nDeclare peach-engine in One."', status: 'done', tsMs: 800, seq: 2 },
], false)
assert(
  taskFleetRows[0]?.type === 'fleet' && taskFleetRows[0].chips[0]?.taskId === 't-mx55gwgm-1pyj0',
  'tm task fleet chips carry their parsed taskId for native TaskDetailView opening'
)
assert(
  taskFleetRows[0]?.type === 'fleet' && taskFleetRows[0].chips[1]?.message === 'Answer:\nDeclare peach-engine in One.',
  'multiline quoted tm send -m messages preserve every line instead of cutting at the first newline'
)
const agyEditItem = {
  id: 'agy-e1',
  kind: 'tool',
  title: 'edit_file',
  body: '{"Path":"/Users/alice/repo/App.tsx","Target":"const x = 1","Replacement":"const x = 2"}',
} as const
assert(
  eventItemFilePaths(agyEditItem)[0] === '/Users/alice/repo/App.tsx'
    && JSON.stringify(editDiffLines(agyEditItem)) === JSON.stringify([{ kind: 'del', text: 'const x = 1' }, { kind: 'add', text: 'const x = 2' }]),
  'PascalCase edit_file args expose both path and miniature diff lines'
)

// ── stable file burst partitioning & huge-diff placeholders ──
const mixedBurstRows = buildSessionChat([
  { id: 'f1', kind: 'tool', title: 'edit_file', body: '{"Path":"/repo/a.ts","Target":"a","Replacement":"a1"}', status: 'done', seq: 1, tsMs: 100 },
  { id: 'f2', kind: 'tool', title: 'edit_file', body: '{"Path":"/repo/b.ts","Target":"b","Replacement":"b1"}', status: 'done', seq: 2, tsMs: 110 },
  { id: 'c1', kind: 'tool', title: 'bash', body: 'echo 1', status: 'done', seq: 3, tsMs: 120 },
  { id: 'c2', kind: 'tool', title: 'bash', body: 'echo 2', status: 'done', seq: 4, tsMs: 130 },
  { id: 'c3', kind: 'tool', title: 'bash', body: 'echo 3', status: 'done', seq: 5, tsMs: 140 },
  { id: 'c4', kind: 'tool', title: 'bash', body: 'echo 4', status: 'done', seq: 6, tsMs: 150 },
  { id: 'c5', kind: 'tool', title: 'bash', body: 'echo 5', status: 'done', seq: 7, tsMs: 160 },
  { id: 'f1-again', kind: 'tool', title: 'edit_file', body: '{"Path":"/repo/a.ts","Target":"a1","Replacement":"a2"}', status: 'done', seq: 8, tsMs: 170 },
], false)
const mixedGroup = mixedBurstRows.find((r): r is Extract<ChatRow, { type: 'eventGroup' }> => r.type === 'eventGroup')
assert(Boolean(mixedGroup), 'mixed file + command burst groups together')
const partitioned = partitionEventGroupItems(mixedGroup!, 0)
assert(
  partitioned.fileEntries.length === 2
    && partitioned.fileEntries[0]?.path === '/repo/a.ts'
    && partitioned.fileEntries[0]?.item.id === 'f1-again'
    && partitioned.fileEntries[1]?.path === '/repo/b.ts',
  'file cards stay visible past later commands and update in place without reordering on re-edit'
)
assert(
  partitioned.nonFileItems.length === 3 && partitioned.remainingNonFile === 2 && partitioned.canRevealNonFile,
  'non-file command rows keep their independent tail-3 preview and earlier count'
)

const tenFileRows = buildSessionChat(
  Array.from({ length: 10 }, (_, i) => ({
    id: `mf-${i}`,
    kind: 'tool' as const,
    title: 'edit_file',
    body: JSON.stringify({ Path: `/repo/file${i}.ts`, Target: 'old', Replacement: 'new' }),
    status: 'done',
    seq: i + 1,
    tsMs: 200 + i,
  })),
  false,
)
const tenFileGroup = tenFileRows.find((r): r is Extract<ChatRow, { type: 'eventGroup' }> => r.type === 'eventGroup')
const tenPartitioned = partitionEventGroupItems(tenFileGroup!, 0)
assert(
  tenPartitioned.fileEntries.length === MAX_FILE_BURST_CARDS
    && tenPartitioned.overflowFiles.length === 10 - MAX_FILE_BURST_CARDS,
  'large multi-file bursts cap the rail and collect remaining files into overflow'
)
assert(
  fileDiffPreviewPlaceholder('gui/bun.lock', 10, 5) === 'Lockfile'
    && fileDiffPreviewPlaceholder('assets/hero.webp', 0, 0) === 'Image'
    && fileDiffPreviewPlaceholder('dist/app.wasm', 0, 0) === 'Binary file'
    && fileDiffPreviewPlaceholder('dist/app.min.js', 5, 5) === 'Generated file'
    && fileDiffPreviewPlaceholder('src/big.ts', 300, 150) === 'Large diff'
    && fileDiffPreviewPlaceholder('src/small.ts', 12, 8) === undefined,
  'fileDiffPreviewPlaceholder classifies lockfiles, binaries, generated files, and huge diffs'
)

// ── post-fold attachment card fusing & user-attachment side separation ──
const foldedShareSegs = buildSessionChatSegments([
  { id: 'u-att-1', kind: 'user', title: 'check these', body: 'check these', seq: 1, tsMs: 1000 },
  {
    id: 's-user',
    kind: 'share',
    title: 'shot.png',
    seq: 2,
    tsMs: 1001,
    share: {
      id: 'sh-user',
      kind: 'file',
      title: 'shot.png',
      path: '/Users/alice/.team-machine/attachments/att-07b72908f8268c5b8e0e183c6b881643.png',
      mimeType: 'image/png',
      createdAtMs: 1001,
    },
  },
  { id: 't-1', kind: 'tool', title: 'bash', body: 'echo 1', status: 'done', seq: 3, tsMs: 1010 },
  {
    id: 's-1',
    kind: 'share',
    title: 'OneNativeProgressView.swift',
    seq: 4,
    tsMs: 1020,
    share: { id: 'sh-1', kind: 'file', title: 'OneNativeProgressView.swift', path: '/repo/a.swift', createdAtMs: 1020 },
  },
  { id: 't-2', kind: 'tool', title: 'bash', body: 'echo 2', status: 'done', seq: 5, tsMs: 1030 },
  {
    id: 's-2',
    kind: 'share',
    title: 'PeachMount.mm',
    seq: 6,
    tsMs: 1040,
    share: { id: 'sh-2', kind: 'file', title: 'PeachMount.mm', path: '/repo/b.mm', createdAtMs: 1040 },
  },
  { id: 't-3', kind: 'tool', title: 'bash', body: 'echo 3', status: 'done', seq: 7, tsMs: 1050 },
  {
    id: 's-3',
    kind: 'share',
    title: 'painter.cpp',
    seq: 8,
    tsMs: 1060,
    share: { id: 'sh-3', kind: 'file', title: 'painter.cpp', path: '/repo/c.cpp', createdAtMs: 1060 },
  },
  { id: 'a-end', kind: 'assistant', title: 'done', body: 'Worktree is clean.', seq: 9, tsMs: 1070 },
], false, true, { lastTurnRunning: false })
const foldedAttachments = foldedShareSegs.timelineRows.filter(
  (r): r is Extract<ChatRow, { type: 'attachment' }> => r.type === 'attachment'
)
assert(
  foldedAttachments.length === 2
    && foldedAttachments[0]?.group.type === 'gallery'
    && foldedAttachments[1]?.group.type === 'cards'
    && foldedAttachments[1]?.group.items.length === 3
    && foldedAttachments[1]?.group.items.map((i) => i.title).join(',') === 'OneNativeProgressView.swift,PeachMount.mm,painter.cpp',
  'file shares separated by collapsed turn work fuse into one horizontal cards rail after folding'
)

const shareCallTurn: ActivityItem[] = [
  { id: 'u-call', kind: 'user', title: 'Share the capture', seq: 1, tsMs: 1000 },
  { ...completedTool, body: 'tm share /repo/proof.png', seq: 2, tsMs: 2000 },
  { id: 'u-next', kind: 'user', title: 'Continue', seq: 3, tsMs: 3000 },
]
const runningTail = { lastTurnRunning: true }
const beforeShare = buildSessionChatSegments(shareCallTurn, false, true, runningTail).timelineRows
const afterShare = buildSessionChatSegments([...shareCallTurn, {
  id: 'share-proof', kind: 'share', title: 'proof.png', seq: 4, tsMs: 4000,
  share: { id: 'proof', kind: 'file', title: 'proof.png', path: '/repo/proof.png', createdAtMs: 4000 },
}], false, true, runningTail).timelineRows
assert(
  beforeShare.some((row) => row.type === 'fleet') &&
    afterShare.some((row) => row.type === 'attachment') && afterShare.every((row) => row.type !== 'fleet'),
  'a share arriving in the next turn replaces the command chip in the finished turn'
)

const mixedSideSegs = buildSessionChatSegments([
  {
    id: 's-user-file',
    kind: 'share',
    title: 'notes.txt',
    seq: 1,
    tsMs: 2000,
    share: {
      id: 'sh-uf',
      kind: 'file',
      title: 'notes.txt',
      path: '/Users/alice/.team-machine/attachments/att-07b72908f8268c5b8e0e183c6b881643.txt',
      createdAtMs: 2000,
    },
  },
  {
    id: 's-agent-file',
    kind: 'share',
    title: 'report.md',
    seq: 2,
    tsMs: 2001,
    share: { id: 'sh-af', kind: 'file', title: 'report.md', path: '/repo/report.md', createdAtMs: 2001 },
  },
], false)
const mixedSideAttachments = mixedSideSegs.timelineRows.filter(
  (r): r is Extract<ChatRow, { type: 'attachment' }> => r.type === 'attachment'
)
assert(
  mixedSideAttachments.length === 2,
  'user-uploaded attachments stay separate from agent shares so they align to their own side'
)

const duplicateFleetSeqRows = buildSessionChatSegments([
  { id: 's1:tool:204', kind: 'tool', title: 'bash', body: 'tm send worker-a -m "first"', status: 'done', seq: 204, tsMs: 1000 },
  { id: 's1:tool:205', kind: 'tool', title: 'read_file', body: 'a.ts', status: 'done', seq: 205, tsMs: 1001 },
  { id: 's1:fleet:204', kind: 'tool', title: 'bash', body: 'tm send worker-b -m "second"', status: 'done', toolStartSeq: 204, seq: 206, tsMs: 1002 },
  { id: 's1:fleet:204b', kind: 'tool', title: 'bash', body: 'tm send worker-c -m "third"', status: 'done', toolStartSeq: 204, seq: 207, tsMs: 1003 },
], false).timelineRows
const duplicateFleetIds = duplicateFleetSeqRows.map((row) => row.id)
assert(
  new Set(duplicateFleetIds).size === duplicateFleetIds.length,
  'non-adjacent fleet rows sharing a seq never emit duplicate list keys'
)
const mergedFleetChips = duplicateFleetSeqRows
  .filter((row): row is Extract<ChatRow, { type: 'fleet' }> => row.type === 'fleet')
  .flatMap((row) => row.chips.map((chip) => chip.id))
assert(
  new Set(mergedFleetChips).size === mergedFleetChips.length,
  'adjacent fleet chips sharing a seq keep distinct chip keys'
)

// initial hydration from a stale cached window (!loaded -> loaded) must stay
// settled without latching live spring motion, and repeated renders while still
// loading with identical rows must return the exact same entry reference.
{
  const cachedRow: ChatRow = { type: 'assistant', id: 'a1', tsMs: 1_000, text: 'cached' }
  const newerCachedRow: ChatRow = { type: 'assistant', id: 'a2', tsMs: 5_000, text: 'hydrated' }
  const liveRow: ChatRow = { type: 'assistant', id: 'a3', tsMs: 12_000, text: 'new after open' }

  const e1 = nextFeedEntry({
    entry: undefined,
    sessionId: 's1',
    timelineRows: [cachedRow],
    pendingRows: [],
    trailingGroup: undefined,
    liveSlotTsMs: undefined,
    loaded: false,
    now: 2_000,
  })
  assert(e1 && !e1.settled && !e1.live && e1.newest === 1_000, 'initial unloaded entry starts unsettled and non-live')

  const e1Repeat = nextFeedEntry({
    entry: e1,
    sessionId: 's1',
    timelineRows: [cachedRow],
    pendingRows: [],
    trailingGroup: undefined,
    liveSlotTsMs: undefined,
    loaded: false,
    now: 2_050,
  })
  assert(e1Repeat === e1, 'unchanged unloaded render returns the same entry identity (no render loop)')

  const e2 = nextFeedEntry({
    entry: e1,
    sessionId: 's1',
    timelineRows: [cachedRow, newerCachedRow],
    pendingRows: [],
    trailingGroup: undefined,
    liveSlotTsMs: undefined,
    loaded: true,
    now: 10_000,
  })
  assert(e2 && e2.settled && !e2.live && e2.after === 10_000 && e2.newest === 5_000, 'completing initial hydration settles without latching live motion')

  const e3 = nextFeedEntry({
    entry: e2,
    sessionId: 's1',
    timelineRows: [cachedRow, newerCachedRow, liveRow],
    pendingRows: [],
    trailingGroup: undefined,
    liveSlotTsMs: undefined,
    loaded: true,
    now: 12_100,
  })
  assert(e3 && e3.live && e3.newest === 12_000, 'a genuinely new row arriving after open settles latches live motion')

  const eStream = nextFeedEntry({
    entry: e2,
    sessionId: 's1',
    timelineRows: [cachedRow, newerCachedRow],
    pendingRows: [],
    trailingGroup: undefined,
    liveSlotTsMs: 10_500,
    loaded: true,
    now: 10_600,
  })
  assert(eStream && eStream.live, 'a live streaming reply after open latches live motion')

  const eSwitch = nextFeedEntry({
    entry: e3,
    sessionId: 's2',
    timelineRows: [cachedRow],
    pendingRows: [],
    trailingGroup: undefined,
    liveSlotTsMs: undefined,
    loaded: true,
    now: 15_000,
  })
  assert(eSwitch && eSwitch.sessionId === 's2' && !eSwitch.live && eSwitch.settled, 'switching sessions resets live motion')
}

// desktop incoming/medium user bubbles must not flash plain-text preview while
// waiting on ResizeObserver measurement; mobile retains preview while measuring.
assert(
  shouldShowUserMessagePreview({ expanded: false, collapsible: false, needsMeasurement: true, desktop: true }) === false,
  'desktop skips plain-text preview while measuring ambiguous-length user messages',
)
assert(
  shouldShowUserMessagePreview({ expanded: false, collapsible: false, needsMeasurement: true, desktop: false }) === true,
  'mobile keeps collapsed preview while measuring ambiguous-length user messages',
)
assert(
  shouldShowUserMessagePreview({ expanded: false, collapsible: true, needsMeasurement: false, desktop: true }) === true,
  'definitely collapsible desktop user messages show preview when collapsed',
)
assert(
  shouldShowUserMessagePreview({ expanded: true, collapsible: true, needsMeasurement: false, desktop: true }) === false,
  'expanded user messages never show collapsed preview',
)

console.log(`SESSION_FEED_MODEL_PASS cases=${cases}`)
