import { expect, test } from 'bun:test'
import type { InboxItemRow } from '../zeroSchema'
import {
  askItems,
  filterCounts,
  filterInboxProject,
  filterItems,
  groupIntoThreads,
  INBOX_ALL_PROJECTS,
  INBOX_UNSORTED_PROJECTS,
  NO_PROJECT_KEY,
  unansweredAskCount,
} from './inboxModel'
function item(itemId: string, overrides: Partial<InboxItemRow> = {}): InboxItemRow {
  return {
    item_id: itemId,
    kind: 'update',
    thread_key: `thread-${itemId}`,
    thread_title: `Agent ${itemId}`,
    title: `Title ${itemId}`,
    body: '',
    session_id: null,
    machine_id: null,
    project_id: null,
    severity: null,
    payload: null,
    created_at_ms: 1,
    read_at_ms: null,
    answered_at_ms: null,
    answer: null,
    answer_data: null,
    muted: false,
    repeat_count: 1,
    last_repeat_ms: 1,
    ...overrides,
  }
}

test('an unanswered question pins its thread above a newer update', () => {
  const threads = groupIntoThreads([
    item('new-update', { thread_key: 'newer', created_at_ms: 300, last_repeat_ms: 300 }),
    item('question', {
      kind: 'question',
      thread_key: 'blocked',
      created_at_ms: 100,
      last_repeat_ms: 100,
    }),
    item('answered', {
      kind: 'question',
      thread_key: 'answered',
      answered_at_ms: 200,
      created_at_ms: 200,
      last_repeat_ms: 200,
    }),
  ])
  expect(threads.map((thread) => thread.threadKey)).toEqual(['blocked', 'newer', 'answered'])
  expect(threads[0]?.blockingQuestions).toBe(1)
})
test('an unanswered question stays pinned after its caller stops waiting', () => {
  const threads = groupIntoThreads([
    item('newer', { thread_key: 'newer', created_at_ms: 300, last_repeat_ms: 300 }),
    item('abandoned', {
      kind: 'question',
      thread_key: 'abandoned',
      payload: { awaiting_answer: false },
      created_at_ms: 100,
      last_repeat_ms: 100,
    }),
  ])
  expect(threads.map((thread) => thread.threadKey)).toEqual(['abandoned', 'newer'])
  expect(threads[0]?.blockingQuestions).toBe(1)
  const answered = threads.flatMap((thread) => thread.items).map((row) =>
    row.kind === 'question' ? { ...row, answered_at_ms: 400 } : row,
  )
  const settled = groupIntoThreads(answered)
  expect(settled.map((thread) => thread.threadKey)).toEqual(['newer', 'abandoned'])
  expect(settled[1]?.blockingQuestions).toBe(0)
})
test('agent grouping uses the latest item metadata and orders thread items oldest first', () => {
  const threads = groupIntoThreads([
    item('latest', {
      thread_key: 'agent-a',
      thread_title: 'Renamed agent',
      title: 'Latest repeat',
      machine_id: 'alpha-32',
      project_id: 'team-machine',
      muted: true,
      created_at_ms: 20,
      last_repeat_ms: 50,
    }),
    item('old', {
      thread_key: 'agent-a',
      read_at_ms: 15,
      created_at_ms: 10,
      last_repeat_ms: 10,
    }),
  ])
  expect(threads).toHaveLength(1)
  expect(threads[0]).toMatchObject({
    threadKey: 'agent-a',
    title: 'Renamed agent',
    latestTitle: 'Latest repeat',
    machineId: 'alpha-32',
    projectId: 'team-machine',
    muted: true,
    unread: 1,
    lastActivityMs: 50,
  })
  expect(threads[0]?.items.map((row) => row.item_id)).toEqual(['old', 'latest'])
})
test('project grouping uses human project identity across machines', () => {
  const threads = groupIntoThreads(
    [
      item('project-old', { project_id: 'proj-local', created_at_ms: 10, last_repeat_ms: 10 }),
      item('project-new', { project_id: 'proj-peer', created_at_ms: 30, last_repeat_ms: 30 }),
      item('none', { project_id: null, created_at_ms: 20, last_repeat_ms: 20 }),
    ],
    'project',
    new Map([
      ['proj-local', 'TeamMachine'],
      ['proj-peer', 'TeamMachine'],
    ]),
  )
  expect(threads.map(({ threadKey, title }) => [threadKey, title])).toEqual([
    ['project:TeamMachine', 'TeamMachine'],
    [NO_PROJECT_KEY, 'Unsorted'],
  ])
  expect(threads[0]?.items.map((row) => row.item_id)).toEqual(['project-old', 'project-new'])
})
test('project filtering groups machine-specific project ids by project name', () => {
  const items = [
    item('local', { project_id: 'proj-local' }),
    item('peer', { project_id: 'proj-peer' }),
    item('other', { project_id: 'proj-other' }),
    item('missing', { project_id: null }),
    item('legacy-scope', { project_id: 'team-machine' }),
  ]
  const projectNames = new Map([
    ['proj-local', 'TeamMachine'],
    ['proj-peer', 'TeamMachine'],
    ['proj-other', 'Soot'],
  ])

  expect(filterInboxProject(items, INBOX_ALL_PROJECTS, projectNames)).toHaveLength(5)
  expect(
    filterInboxProject(items, 'project:TeamMachine', projectNames).map((row) => row.item_id),
  ).toEqual(['local', 'peer'])
  expect(
    filterInboxProject(items, INBOX_UNSORTED_PROJECTS, projectNames).map(
      (row) => row.item_id,
    ),
  ).toEqual(['missing', 'legacy-scope'])
})
test('kind grouping uses plural titles and preserves recency ordering', () => {
  const threads = groupIntoThreads(
    [
      item('share', { kind: 'share', created_at_ms: 40, last_repeat_ms: 40 }),
      item('alert', { kind: 'alert', created_at_ms: 30, last_repeat_ms: 30 }),
      item('update', { kind: 'update', created_at_ms: 20, last_repeat_ms: 20 }),
      item('question', {
        kind: 'question',
        answered_at_ms: 1,
        created_at_ms: 10,
        last_repeat_ms: 10,
      }),
    ],
    'kind',
  )
  expect(threads.map(({ threadKey, title }) => [threadKey, title])).toEqual([
    ['share', 'Shares'],
    ['alert', 'Alerts'],
    ['update', 'Updates'],
    ['question', 'Questions'],
  ])
})
test('unread filtering and filter counts use item read state', () => {
  const items = [
    item('question', { kind: 'question' }),
    item('alert-read', { kind: 'alert', read_at_ms: 2 }),
    item('alert-unread', { kind: 'alert' }),
    item('update', { kind: 'update', read_at_ms: 2 }),
    item('share', { kind: 'share' }),
  ]
  expect(filterItems(items, 'unread').map((row) => row.item_id)).toEqual([
    'question',
    'alert-unread',
    'share',
  ])
  expect(filterItems(items, 'alert').map((row) => row.item_id)).toEqual([
    'alert-read',
    'alert-unread',
  ])
  expect(filterCounts(items)).toEqual({
    all: 5,
    unread: 3,
    question: 1,
    alert: 2,
    update: 1,
    share: 1,
  })
})

test('askItems keeps questions newest first and can scope to a session', () => {
  const items = [
    item('update'),
    item('old', {
      kind: 'question',
      session_id: 's1',
      created_at_ms: 10,
      last_repeat_ms: 10,
    }),
    item('new', {
      kind: 'question',
      session_id: 's2',
      created_at_ms: 30,
      last_repeat_ms: 30,
    }),
    item('answered', {
      kind: 'question',
      session_id: 's1',
      answered_at_ms: 20,
      created_at_ms: 20,
      last_repeat_ms: 20,
    }),
  ]
  expect(askItems(items).map((row) => row.item_id)).toEqual(['new', 'answered', 'old'])
  expect(askItems(items, 's1').map((row) => row.item_id)).toEqual(['answered', 'old'])
  expect(unansweredAskCount(items)).toBe(2)
  expect(unansweredAskCount(items, 's1')).toBe(1)
})
