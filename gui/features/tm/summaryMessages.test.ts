import { __teamMachineDataModel } from './dataModelExports'
import type { Session } from './types'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) {
    console.log(`ok   ${name}`)
  } else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

const session: Session = {
  id: 'ab-test',
  title: 'Codex test',
  status: 'working',
  machineId: 'mc-test',
  participantIds: ['agent:test'],
  harness: 'codex',
  runnerOptions: {},
}

{
  const messages = __teamMachineDataModel.summaryMessages(
    'ab-test',
    session,
    [],
    'terminal line 1\nterminal line 2'
  )
  check('terminal tail is not rendered as chat summary', messages.length === 0, messages)
}

{
  const messages = __teamMachineDataModel.summaryMessages(
    'ab-test',
    {
      ...session,
      latestSummary: {
        seq: 12,
        tsMs: 100,
        headline: 'Real summary headline',
      },
    },
    [],
    'terminal line'
  )
  // latest summary headline renders as a one-line preview in the BODY (so the
  // session card isn't blank between chunks), even though the chrome TITLE
  // path deliberately ignores it (see titleForSession). conformance gate:
  // check-data-model-conformance.ts.
  check(
    'latest summary headline renders as a single-message body preview',
    messages.length === 1 && (messages[0]?.blocks[0]?.t === 'p'),
    messages,
  )
}

{
  const messages = __teamMachineDataModel.summaryMessages(
    'ab-test',
    session,
    [
      {
        seq: 4,
        ts_ms: 200,
        since_pty_offset: 0,
        until_pty_offset: 100,
        body: 'Added compact tool rows and started simulator validation.',
        headline: 'Mobile chat pane overhaul',
        delta_title: 'Tool rows are now compacted before simulator testing',
      },
    ],
    ''
  )
  check('summary chunks render as chat updates', messages.length === 1, messages)
  check('summary chunk uses delta title as row heading', messages[0]?.blocks[0]?.t === 'h' && messages[0].blocks[0].text === 'Tool rows are now compacted before simulator testing', messages)
}

{
  const messages = __teamMachineDataModel.summaryMessages(
    'ab-test',
    session,
    [
      {
        seq: 5,
        ts_ms: 300,
        since_pty_offset: 100,
        until_pty_offset: 200,
        body: 'Kept the latest update readable.',
        headline: 'Mobile chat pane overhaul',
      },
    ],
    ''
  )
  check('stable chunk headline is not repeated as a chat heading', messages[0]?.blocks[0]?.t === 'p', messages)
}

{
  const messages = __teamMachineDataModel.summaryMessages(
    'ab-test',
    {
      ...session,
      awaitingAnswer: true,
    },
    [],
    ''
  )
  check('awaiting answer placeholder still renders without chunks', messages[0]?.blocks[0]?.t === 'p', messages)
}

{
  const title = __teamMachineDataModel.titleForSession({
    id: 'ab-title-10050',
    harness: 'claude',
    command: ['claude'],
    title: null,
    state: 'idle',
    awaiting_answer: false,
    latest_summary: {
      seq: 1,
      ts_ms: 200,
      headline: "You've hit your weekly limit · resets Jun 22 at 5am (Pacific/Honolulu)",
    },
  } as any)
  // null-title sessions fall back to harness + short session id — NOT the
  // latest_summary headline. The headline is live status (e.g. usage-limit
  // errors), not stable identity, so two distinct sessions whose current
  // status happens to match would collapse to identical sidebar rows.
  // Conformance gate: check-data-model-conformance.ts.
  check(
    'null-title sessions fall back to harness + short session id, ignoring the rolling headline',
    title === 'Claude 10050',
    title
  )
}

{
  const title = __teamMachineDataModel.titleForSession({
    id: 'ab-title-22222',
    harness: 'codex',
    command: ['codex'],
    title: null,
    state: 'idle',
    awaiting_answer: false,
    latest_summary: {
      seq: 1,
      ts_ms: 200,
      headline: '(ready)',
    },
  } as any)
  check('placeholder latest summary headline does not become a title', title === 'Codex 22222', title)
}

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('summaryMessages.test passed')
