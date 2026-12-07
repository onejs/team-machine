import { expect, test } from 'bun:test'

import { Zero, defineMutator, defineMutators } from 'limesync/zero'

import { teamMachineZeroSchema, type TaskRow } from '../../zeroSchema'
import {
  ACTIVE_TASK_STATUSES,
  ACTIVE_TASK_WINDOW,
  mergeTaskQueryRows,
  tasksByStatuses,
} from './queries'

function fakeTask(id: string, overrides: Partial<TaskRow> = {}): TaskRow {
  return {
    id,
    machine_id: null,
    project: 'team-machine',
    title: id,
    status: 'open',
    body: '',
    active_form: null,
    assignees: [],
    labels: [],
    priority: null,
    parent_id: null,
    blocked_by: [],
    placement: null,
    backend: 'git',
    claimed_by: null,
    claimed_at: null,
    sessions: [],
    commits: [],
    recovery_ref: null,
    evidence: null,
    links: [],
    extra: null,
    created_at: 1,
    updated_at: 1,
    ...overrides,
  }
}

test('a newer finished row replaces the stale active copy during a status transition', () => {
  const staleActive = fakeTask('transitioning', {
    status: 'in_progress',
    updated_at: 100,
  })
  const finished = fakeTask('transitioning', {
    status: 'done',
    updated_at: 200,
  })

  expect(mergeTaskQueryRows([staleActive], [finished])).toEqual([finished])
})

test('newer finished history cannot evict older active umbrella roots from the task tree read', async () => {
  const mutators = defineMutators({
    seed: defineMutator<TaskRow, typeof teamMachineZeroSchema>(async ({ tx, args }) => {
      await tx.mutate.task.upsert(args)
    }),
  })
  const zero = new Zero({
    server: null,
    userID: 'task-query-test',
    storageKey: crypto.randomUUID(),
    schema: teamMachineZeroSchema,
    mutators,
    logSink: { log() {} },
  })

  try {
    await zero.mutate(
      mutators.seed(
        fakeTask('umbrella-root', {
          status: 'open',
          labels: ['organization:umbrella'],
          updated_at: 1,
        }),
      ),
    ).client
    await zero.mutate(
      mutators.seed(
        fakeTask('reparented-child', {
          status: 'open',
          parent_id: 'umbrella-root',
          updated_at: 1_000,
        }),
      ),
    ).client

    for (let index = 0; index < 501; index++) {
      await zero.mutate(
        mutators.seed(
          fakeTask(`closed-${index}`, {
            status: index % 2 === 0 ? 'done' : 'canceled',
            updated_at: 2_000 + index,
          }),
        ),
      ).client
    }

    const active = await zero.run(
      tasksByStatuses({ statuses: [...ACTIVE_TASK_STATUSES], limit: ACTIVE_TASK_WINDOW }),
    )
    expect(active.map((row) => row.id)).toEqual(['reparented-child', 'umbrella-root'])
  } finally {
    await zero.close()
  }
})
