import { expect, test } from 'bun:test'
import { Zero, defineMutator, defineMutators } from 'limesync/zero'
import { fakeSession } from '../../testRows'
import { teamMachineZeroSchema, type SessionRow } from '../../zeroSchema'
import { sessionWindow } from './queries'

test('the detail query returns only requested ids and keeps their full details fresh', async () => {
  const mutators = defineMutators({
    seed: defineMutator<SessionRow, typeof teamMachineZeroSchema>(async ({ tx, args }) => {
      await tx.mutate.session.upsert(args)
    }),
  })
  const zero = new Zero({
    server: null,
    userID: 'session-window-test',
    storageKey: crypto.randomUUID(),
    schema: teamMachineZeroSchema,
    mutators,
    logSink: { log() {} },
  })
  try {
    for (const id of ['visible', 'selected', 'outside']) {
      await zero.mutate(mutators.seed(fakeSession(id, { last_action: `reading ${id}` }))).client
    }
    const query = sessionWindow({ ids: ['visible', 'selected'] })
    const rows = await zero.run(query)
    expect(rows.map((row) => row.id).sort()).toEqual(['selected', 'visible'])
    expect(rows.find((row) => row.id === 'visible')?.last_action).toBe('reading visible')
    await zero.mutate(mutators.seed(fakeSession('visible', { last_action: 'writing' }))).client
    expect((await zero.run(query)).find((row) => row.id === 'visible')?.last_action).toBe('writing')
    expect(await zero.run(sessionWindow({ ids: [] }))).toEqual([])
  } finally {
    await zero.close()
  }
})
