import { __teamMachineDataModel } from './dataModelExports'
import type { ActivityItem, ApiCommitLink, ChangedFile, Msg } from './types'

// plain-script test (run via `bun <file>`), matching the repo's other model tests.
// guards the fetchDone-cascade fix: snapshot refreshes rebuild per-session payloads
// (messages/activity/transcript/changedFiles/commits), so without identity reuse a
// no-change refresh churns those references → MainStage re-renders the
// whole stage + re-posts the webview and the timeline snapshot rebuilds, all for
// nothing. stablePayload must hand back the PREVIOUS reference when the freshly-built
// payload is structurally identical, and a NEW reference only when content actually
// changed. these arrays nest past keepStable's depth cap (a Msg ul/rows block bottoms
// out ~5 levels deep), so the reuse must use the uncapped deepEqual.

const { stablePayload, deepEqual } = __teamMachineDataModel

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`STABLE_PAYLOAD_FAIL ${message}`)
    process.exit(1)
  }
}

// deeply-nested message payload (the case keepStable's depth-4 cap would miss):
// array → Msg → blocks → ul block → items → { lead, text }
function messages(text: string): Msg[] {
  return [
    {
      id: 'm1',
      from: 'agent:claude',
      blocks: [
        { t: 'h', text: 'heading' },
        { t: 'ul', items: [{ lead: 'a', text }, { text: 'second' }] },
        { t: 'rows', rows: [{ k: 'key', v: 'value' }] },
      ],
      tsMs: 1,
    },
  ]
}

function files(additions: number): ChangedFile[] {
  return [
    {
      path: 'src/a.ts',
      status: 'modified',
      additions,
      deletions: 0,
      diff: [{ kind: 'add', text: '+line' }],
    },
  ]
}

function activity(title: string): ActivityItem[] {
  return [{ id: 'a1', kind: 'tool', title, options: ['x', 'y'] }]
}

function commits(confidence: number): ApiCommitLink[] {
  return [
    {
      sha: 'abc123',
      subject: 'fix: stabilize idle poll',
      confidence,
      reasons: ['same session'],
    },
  ]
}

// deepEqual reaches past depth 4 (where keepStable's structurallyEqual bails)
{
  const a = messages('same')
  const b = messages('same')
  assert(deepEqual(a, b), 'deepEqual sees deeply-nested identical messages as equal')
  assert(!deepEqual(messages('same'), messages('changed')), 'deepEqual catches a deep ul-item text change')
}

// the steady-state no-op: a re-poll of identical data keeps the PREVIOUS reference,
// so `changed` stays false and the fetchDone commit serializes nothing.
{
  const prev = messages('hello')
  const reuse = stablePayload(prev, messages('hello'))
  assert(reuse === prev, 'stablePayload reuses prev messages when content is identical')

  const prevFiles = files(3)
  assert(stablePayload(prevFiles, files(3)) === prevFiles, 'stablePayload reuses prev changedFiles when identical')

  const prevActivity = activity('busy')
  assert(stablePayload(prevActivity, activity('busy')) === prevActivity, 'stablePayload reuses prev activity when identical')

  const prevCommits = commits(0.9)
  assert(stablePayload(prevCommits, commits(0.9)) === prevCommits, 'stablePayload reuses prev commits when identical')

  const prevTranscript = ['line 1', 'line 2']
  assert(
    stablePayload(prevTranscript, ['line 1', 'line 2']) === prevTranscript,
    'stablePayload reuses prev transcript when identical'
  )
}

// a real content change must mint a NEW reference so the stage re-renders.
{
  const prev = messages('hello')
  const next = messages('world')
  assert(stablePayload(prev, next) === next, 'stablePayload returns the new payload when content changed')
  assert(stablePayload(files(1), files(2)) !== files(1), 'stablePayload returns new changedFiles on a diff change')
  const prevCommits = commits(0.9)
  const nextCommits = commits(0.5)
  assert(stablePayload(prevCommits, nextCommits) === nextCommits, 'stablePayload returns new commits on attribution change')
}

// first load (no previous entry) always returns the new payload.
{
  const next = messages('first')
  assert(stablePayload(undefined, next) === next, 'stablePayload returns new payload when prev is undefined')
}

console.log(`STABLE_PAYLOAD_PASS cases=${cases}`)
