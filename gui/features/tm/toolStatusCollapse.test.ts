import { __teamMachineDataModel } from './dataModelExports'
import type { ApiTimelineEntry } from './api'
import { dropSupersededRunningToolActivity } from '../session/timelineModel'

// plain-script test (run via `bun <file>`), matching the repo's other model tests.
//
// guards the "activity indicator never stops" bug: the daemon emits each tool call
// as TWO timeline rows — a `running` row then a separate `done`/`error` row, same
// tool+args, with NO shared id (src/turns.rs build_timeline drops tool_call_id).
// left alone the stale `running` row lingers next to its `done` row, so the chat's
// event group keeps a still-running item and shows a perpetual spinner ("Updated …"
// never stops loading). timelineToActivity must collapse running→done: drop the
// `running` row once a later terminal row for the same tool+args supersedes it, but
// keep a genuinely in-flight tool (running with no terminal yet) so its spinner shows.

const { timelineToActivity } = __teamMachineDataModel

function tool(seq: number, name: string, args: string, status: string): ApiTimelineEntry {
  return {
    seq,
    id: `evt-${String(seq).padStart(6, '0')}`,
    ts_ms: seq * 1000,
    role: 'tool',
    kind: 'tool_call',
    tool: name,
    args_preview: args,
    status,
  }
}

function assert(condition: boolean, message: string) {
  if (!condition) throw new Error(message)
}

const runningOf = (items: { kind?: string; status?: string; body?: string }[]) =>
  items.filter((i) => i.kind === 'tool' && i.status === 'running')

// ── completed pairs collapse, the in-flight tail keeps its spinner ───────────
// mirrors a real probe: 6 completed Bash/Read calls (running→done) + 1 trailing
// Read still in flight (running, no done yet).
const entries: ApiTimelineEntry[] = [
  tool(11, 'Bash', 'tm session', 'running'),
  tool(12, 'Bash', 'tm session', 'done'),
  tool(13, 'Read', '/a/ios-release.md', 'running'),
  tool(14, 'Read', '/a/ios-release.md', 'done'),
  tool(15, 'Bash', 'ls -la ~/3pc', 'running'),
  tool(16, 'Bash', 'ls -la ~/3pc', 'done'),
  tool(27, 'Read', '/a/ota-orchestrator.ts', 'running'), // genuinely in flight
]

const activity = timelineToActivity(entries)
const stillRunning = runningOf(activity)

assert(
  stillRunning.length === 1,
  `exactly the in-flight tool should remain running, got ${stillRunning.length}: ${JSON.stringify(stillRunning)}`
)
assert(
  stillRunning[0].body?.includes('ota-orchestrator') ?? false,
  `the surviving running tool must be the in-flight Read, got ${JSON.stringify(stillRunning[0])}`
)
// the three completed tools survive as their `done` rows (collapsed, not dropped).
const doneTools = activity.filter((i) => i.kind === 'tool' && i.status === 'done')
assert(doneTools.length === 3, `all three completed tools should keep their done row, got ${doneTools.length}`)
// one row per logical tool call: 3 done + 1 in-flight running = 4 (was 7 raw).
const toolRows = activity.filter((i) => i.kind === 'tool')
assert(toolRows.length === 4, `expected 4 collapsed tool rows, got ${toolRows.length}`)

// ── back-to-back same-tool calls pair in order, not cross-matched ────────────
// two Bash calls with the SAME args back to back: running#1, done#1, running#2,
// done#2. both running rows must collapse (no stale spinner), leaving 2 done rows.
const repeated: ApiTimelineEntry[] = [
  tool(1, 'Bash', 'echo hi', 'running'),
  tool(2, 'Bash', 'echo hi', 'done'),
  tool(3, 'Bash', 'echo hi', 'running'),
  tool(4, 'Bash', 'echo hi', 'done'),
]
const repeatedActivity = timelineToActivity(repeated)
assert(
  runningOf(repeatedActivity).length === 0,
  `back-to-back identical tool calls must all collapse, ${runningOf(repeatedActivity).length} left running`
)
assert(
  repeatedActivity.filter((i) => i.kind === 'tool').length === 2,
  'two identical completed calls should render as two done rows'
)

// ── an error terminal also supersedes the running row ────────────────────────
const errored: ApiTimelineEntry[] = [
  tool(1, 'Bash', 'false', 'running'),
  tool(2, 'Bash', 'false', 'error'),
]
assert(
  runningOf(timelineToActivity(errored)).length === 0,
  'an error terminal must supersede the running row'
)

// ── the live-data failure modes (measured: up to 58 stuck spinners/session) ──
function assistant(seq: number, text: string): ApiTimelineEntry {
  return { seq, id: `evt-${String(seq).padStart(6, '0')}`, ts_ms: seq * 1000, role: 'assistant', kind: 'message', text }
}

// A. duplicate identical `running` rows but only ONE `done` (the 831-key bug):
// the agent read the same file twice, only one terminal landed, then it spoke.
// last-wins matching orphaned the first running forever; FIFO + the turn-progress
// rule must clear BOTH once the turn produces assistant text.
const dupOneDone: ApiTimelineEntry[] = [
  tool(1, 'Read', '/x.ts', 'running'),
  tool(2, 'Read', '/x.ts', 'running'),
  tool(3, 'Read', '/x.ts', 'done'),
  assistant(4, 'read it'),
]
assert(
  runningOf(timelineToActivity(dupOneDone)).length === 0,
  `duplicate running with one done must clear once the turn speaks, ${runningOf(timelineToActivity(dupOneDone)).length} left`
)

// B. orphan `running` with NO matching `done` at all (codex apply_patch reshapes
// its preview, claude PostToolUse lost): a later turn-level event proves it ended.
const orphan: ApiTimelineEntry[] = [
  tool(1, 'apply_patch', '*** Begin Patch', 'running'),
  assistant(2, 'patched'),
]
assert(
  runningOf(timelineToActivity(orphan)).length === 0,
  'an orphan running tool followed by assistant output must stop spinning'
)

// C. a genuinely slow PARALLEL tool must NOT be cleared by a sibling tool's done.
// runA, runB, doneB with nothing turn-level after → A is still in flight, keep it.
const parallelSlow: ApiTimelineEntry[] = [
  tool(1, 'Bash', 'slow', 'running'),
  tool(2, 'Bash', 'fast', 'running'),
  tool(3, 'Bash', 'fast', 'done'),
]
const parallelRunning = runningOf(timelineToActivity(parallelSlow))
assert(
  parallelRunning.length === 1 && (parallelRunning[0].body?.includes('slow') ?? false),
  `a sibling's done must not clear a still-running parallel tool, got ${JSON.stringify(parallelRunning)}`
)

// D. an in-flight tool in the CURRENT turn (after the prior turn already spoke)
// must keep spinning — turn-progress only clears tools that PRECEDE the last
// turn-level event, never the live tail.
const liveTail: ApiTimelineEntry[] = [
  tool(1, 'Read', '/a', 'running'),
  tool(2, 'Read', '/a', 'done'),
  assistant(3, 'turn one done'),
  tool(4, 'Bash', 'build', 'running'), // current turn, in flight
]
const liveTailRunning = runningOf(timelineToActivity(liveTail))
assert(
  liveTailRunning.length === 1 && (liveTailRunning[0].body?.includes('build') ?? false),
  `the in-flight tool of the current turn must keep its spinner, got ${JSON.stringify(liveTailRunning)}`
)

// A disk snapshot restores projected activity without timeline entries. If Zero
// later stalls with only the terminal row locally available, the same logical
// tool still collapses across that cache/partial-window boundary.
const cachedRunning = timelineToActivity([tool(1, 'Bash', 'echo cached', 'running')])
const partialDone = timelineToActivity([tool(2, 'Bash', 'echo cached', 'done')])
const stalledMerge = dropSupersededRunningToolActivity([...cachedRunning, ...partialDone])
assert(
  runningOf(stalledMerge).length === 0 && stalledMerge.some((item) => item.status === 'done'),
  `partial Zero terminal must supersede its cached running row, got ${JSON.stringify(stalledMerge)}`
)

console.log('toolStatusCollapse.test passed')
