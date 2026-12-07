// Guards FIXTURE_ONLY mode (demo and capture runs): the
// view-model demo fixture must convert into raw Zero rows that flow through the
// real read-path models, otherwise fixture mode renders empty (the regression
// this file exists to prevent — consumers read sessionRows, not the view-model).
// Run: bun features/tm/fixtureRows.test.ts

import * as MOCK from './mock'
import { buildFixtureRows } from './fixtureRows'
import { sessionParticipant } from './sessionView'
import { buildOverview } from '../../interface/tm/overviewModel'
import { sessionsForProject, projectForSession } from '../../interface/tm/workspaceModel'
import { buildSessionGroups } from '../../interface/tm/mobile/groupSessions'

let fail = 0
const ok = (c: unknown, m: string) => {
  if (!c) {
    console.error('FAIL', m)
    fail++
  } else console.log('ok  ', m)
}

const rows = buildFixtureRows(MOCK)
const scaledRows = buildFixtureRows(MOCK, 400)
const smallScaledRows = buildFixtureRows(MOCK, 3)

// conversion completeness — every fixture entity becomes a row.
ok(rows.sessions.length === Object.keys(MOCK.SESSIONS).length, 'every session converts to a row')
ok(rows.projects.length === MOCK.PROJECTS.length, 'every project converts to a row')
ok(rows.machines.length === Object.keys(MOCK.MACHINES).length, 'every machine converts to a row')
ok(rows.worktrees.length === Object.keys(MOCK.TREES).length, 'every tree converts to a worktree row')
ok(
  rows.machineConfigCatalogs.filter((catalog) => catalog.project_id !== null).length === rows.projects.length,
  'every fixture project has a Zero config catalog row',
)
ok(scaledRows.sessions.length === 400, 'perf scale produces the requested session count')
ok(smallScaledRows.sessions.length === 3, 'perf scale also supports smaller exact fixtures')
const scaledIds = new Set(scaledRows.sessions.map((session) => session.id))
ok(rows.sessions.every((session) => scaledIds.has(session.id)), 'larger fixtures preserve the seeded session routes')
ok(
  scaledIds.size === 400,
  'perf scale gives every session a stable unique id'
)
ok(
  scaledRows.sessions.every((session) =>
    projectForSession(session, scaledRows.projects, scaledRows.worktrees)
  ),
  'scaled sessions preserve valid project/worktree relationships'
)

// the relational links resolve by foreign key (no denormalized arrays).
ok(
  rows.sessions.every((s) => projectForSession(s, rows.projects, rows.worktrees)),
  'every session resolves a project via FK'
)

// the overview board renders a card per live session with real content.
const cards = buildOverview(rows.sessions, rows.projects, rows.worktrees, rows.machines)
ok(cards.length === rows.sessions.length, 'overview renders a card per live session')
ok(cards.every((c) => !!c.projectName), 'every overview card resolves a workspace name')
ok(cards.some((c) => c.headline || c.summary.length), 'overview cards carry summary content')
ok(cards.some((c) => c.awaiting), 'awaiting-answer fixtures surface as awaiting cards')

// the session sidebar groups under projects and the Team Machine list is populated.
const teamMachine = rows.projects.find((p) => p.project_id === 'team-machine')
ok(!!teamMachine, 'Team Machine project row exists')
if (teamMachine) {
  ok(
    sessionsForProject(teamMachine, rows.worktrees, rows.sessions, rows.machines).length > 0,
    'Team Machine project lists sessions'
  )
}
const groups = buildSessionGroups('project', rows.sessions, rows.machines, rows.projects, rows.worktrees)
ok(groups.some((g) => g.label === 'team-machine' && g.sessions.length > 0), 'a Team Machine group with sessions exists')

// participants (avatar ring) derive purely from the harness on each row.
const participants = [...new Set(rows.sessions.map((s) => sessionParticipant(s).id))]
ok(participants.length > 0, 'participants derive from session rows')
ok(participants.every((id) => id.startsWith('agent:')), 'participant ids are agent:<harness>')
ok(rows.shareItems.length >= 3, 'fixture shares populate the desktop inbox feed')
ok(rows.shareItems.every((item) => !!item.session_id), 'fixture shares are session-bound tm share rows')
ok(rows.inboxItems.some((item) => item.kind === 'share'), 'fixture inbox has share items for the All feed')
ok(rows.inboxItems.some((item) => item.kind === 'alert'), 'fixture inbox includes an alert that the share feed must ignore')

// chat author resolution: every fixture message's `from` must resolve in the
// store's derived participant map ({ you + agent:<harness> per session }), or
// avatars/own-bubble alignment break in fixture mode (the live keying:
// agent messages = 'agent:<harness>', human = 'you').
const participantMap: Record<string, unknown> = { you: { kind: 'human' } }
for (const s of rows.sessions) {
  const p = sessionParticipant(s)
  participantMap[p.id] = p
}
ok(
  MOCK.CONVERSATION.every((m) => participantMap[m.from]),
  `every fixture message author resolves (${MOCK.CONVERSATION.map((m) => m.from).join(', ')})`
)

if (fail) {
  console.error(`${fail} failure(s)`)
  process.exit(1)
}
console.log('FIXTURE_ROWS_TEST_PASS')
