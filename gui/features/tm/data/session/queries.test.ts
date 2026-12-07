import { expect, test } from 'bun:test'

import { Zero, defineMutator, defineMutators } from 'limesync/zero'

import { fakeSession, fakeSessionRoster } from '../../testRows'
import {
  teamMachineZeroSchema,
  type SessionRosterRow,
  type SessionRow,
} from '../../zeroSchema'
import {
  mergeSessionQueryRows,
  mobileRecentExitedSessionRoster,
  mobileSessionRoster,
  recentExitedSessions,
  sessions,
} from './queries'

test('a closed query row replaces the stale live copy during a lifecycle update', () => {
  const staleLive = fakeSession('transitioning', {
    kind: 'worker',
    state: 'idle',
    exited_at_ms: null,
    last_state_change_ms: 100,
  })
  const closed = fakeSession('transitioning', {
    kind: 'worker',
    state: 'exited',
    exited_at_ms: 200,
    last_state_change_ms: 200,
  })

  const rows = mergeSessionQueryRows([staleLive], [closed])
  expect(rows).toEqual([closed])
})

test('newer exited history cannot displace an older live hierarchy from the session read', async () => {
  const mutators = defineMutators({
    seed: defineMutator<SessionRow, typeof teamMachineZeroSchema>(async ({ tx, args }) => {
      await tx.mutate.session.upsert(args)
    }),
  })
  const zero = new Zero({
    server: null,
    userID: 'session-query-test',
    storageKey: crypto.randomUUID(),
    schema: teamMachineZeroSchema,
    mutators,
    logSink: { log() {} },
  })

  try {
    await zero.mutate(
      mutators.seed(
        fakeSession('parent', {
          kind: 'worker',
          state: 'idle',
          last_state_change_ms: 1,
        }),
      ),
    ).client
    await zero.mutate(
      mutators.seed(
        fakeSession('child', {
          kind: 'worker',
          state: 'running',
          parent_id: 'parent',
          last_state_change_ms: 2,
        }),
      ),
    ).client

    const now = Date.now()
    for (let index = 0; index < 301; index++) {
      await zero.mutate(
        mutators.seed(
          fakeSession(`exited-${index}`, {
            kind: 'worker',
            state: 'exited',
            exited_at_ms: now + index,
            last_state_change_ms: now + index,
          }),
        ),
      ).client
    }

    const rows = await zero.run(sessions())
    expect(rows.map((row) => row.id)).toEqual(['child', 'parent'])
  } finally {
    await zero.close()
  }
})

const rosterMutators = () =>
  defineMutators({
    seed: defineMutator<SessionRow, typeof teamMachineZeroSchema>(async ({ tx, args }) => {
      await tx.mutate.session.upsert(args)
    }),
    seedRoster: defineMutator<SessionRosterRow, typeof teamMachineZeroSchema>(
      async ({ tx, args }) => {
        await tx.mutate.session_roster.upsert(args)
      },
    ),
  })

// one registry instance serves both the client and the test's mutate calls:
// Zero matches the exact mutator reference, so a second identical registry
// reads as unregistered.
function openRosterZero(mutators: ReturnType<typeof rosterMutators>) {
  return new Zero({
    server: null,
    userID: 'session-roster-query-test',
    storageKey: crypto.randomUUID(),
    schema: teamMachineZeroSchema,
    mutators,
    logSink: { log() {} },
  })
}

// session fixtures with the roster row derived from each one, the way the
// daemon projects it. seeding both tables from one shape is what lets the
// parity assertions below catch a predicate that drifts on either side.
async function seedSessionAndRoster(
  zero: ReturnType<typeof openRosterZero>,
  mutators: ReturnType<typeof rosterMutators>,
  id: string,
  overrides: Partial<SessionRow>,
) {
  const session = fakeSession(id, overrides)
  await zero.mutate(mutators.seed(session)).client
  await zero
    .mutate(
      mutators.seedRoster(
        fakeSessionRoster(id, overrides),
      ),
    )
    .client
}

test('the live roster read returns the same membership as the live session read', async () => {
  const mutators = rosterMutators()
  const zero = openRosterZero(mutators)
  try {
    await seedSessionAndRoster(zero, mutators, 'parent', {
      kind: 'worker',
      state: 'idle',
      last_state_change_ms: 1,
    })
    await seedSessionAndRoster(zero, mutators, 'child', {
      kind: 'worker',
      state: 'running',
      parent_id: 'parent',
      last_state_change_ms: 2,
    })
    // summarizer sidecars stay out of both reads.
    await seedSessionAndRoster(zero, mutators, 'sidecar', {
      kind: 'summarizer',
      state: 'running',
      parent_id: 'parent',
      last_state_change_ms: 3,
    })

    const now = Date.now()
    for (let index = 0; index < 301; index++) {
      await seedSessionAndRoster(zero, mutators, `exited-${index}`, {
        kind: 'worker',
        state: 'exited',
        exited_at_ms: now + index,
        last_state_change_ms: now + index,
      })
    }

    expect((await zero.run(sessions())).map((row) => row.id)).toEqual(['child', 'parent'])
    expect((await zero.run(mobileSessionRoster())).map((row) => row.id)).toEqual([
      'child',
      'parent',
    ])
  } finally {
    await zero.close()
  }
})

test('the recent-exited roster read matches the recent-exited session read', async () => {
  const mutators = rosterMutators()
  const zero = openRosterZero(mutators)
  try {
    const now = Date.now()
    await seedSessionAndRoster(zero, mutators, 'live', {
      kind: 'worker',
      state: 'running',
      last_state_change_ms: now,
    })
    await seedSessionAndRoster(zero, mutators, 'fresh-exit', {
      kind: 'worker',
      state: 'exited',
      exited_at_ms: now - 1_000,
      last_state_change_ms: now - 1_000,
    })
    // outside the 24h window: visible to neither read.
    await seedSessionAndRoster(zero, mutators, 'ancient-exit', {
      kind: 'worker',
      state: 'exited',
      exited_at_ms: now - 25 * 60 * 60 * 1_000,
      last_state_change_ms: now - 25 * 60 * 60 * 1_000,
    })

    expect((await zero.run(recentExitedSessions())).map((row) => row.id)).toEqual(['fresh-exit'])
    expect((await zero.run(mobileRecentExitedSessionRoster())).map((row) => row.id)).toEqual([
      'fresh-exit',
    ])
  } finally {
    await zero.close()
  }
})

test('roster metadata carries the session shape with only the hot details nulled', async () => {
  const mutators = rosterMutators()
  const zero = openRosterZero(mutators)
  try {
    const overrides = {
      kind: 'worker',
      state: 'running',
      title: 'the real title',
      parent_id: 'parent',
      last_state_change_ms: 42,
      activity_status: 'thinking',
      last_action: 'editing files',
    } as const
    await seedSessionAndRoster(zero, mutators, 'detailed', { ...overrides })

    const [row] = await zero.run(mobileSessionRoster())
    expect(row?.id).toBe('detailed')
    expect(row?.state).toBe('running')
    expect(row?.kind).toBe('worker')
    expect(row?.last_state_change_ms).toBe(42)
    // hierarchy, lifecycle, title and attention fields survive exactly.
    expect(row?.metadata.title).toBe('the real title')
    expect(row?.metadata.parent_id).toBe('parent')
    expect(row?.metadata.state).toBe('running')
    expect(row?.metadata.last_state_change_ms).toBe(42)
    // the four hot detail columns are null; the point queries serve them.
    expect(row?.metadata.activity_status).toBeNull()
    expect(row?.metadata.last_action).toBeNull()
    expect(row?.metadata.runner_schema).toBeNull()
    expect(row?.metadata.launch_receipt).toBeNull()
    // decoded metadata merges like the session row it mirrors.
    expect(mergeSessionQueryRows([], [row?.metadata as SessionRow]).map((r) => r.id)).toEqual([
      'detailed',
    ])
  } finally {
    await zero.close()
  }
})
