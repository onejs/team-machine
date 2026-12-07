import { expect, test } from 'bun:test'
import { mkdtemp, readdir, rm, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { createSQLiteKVStoreProvider } from './sqlite-kv'

test('sqlite KV store commits incrementally and survives a provider restart', async () => {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-zero-sqlite-'))
  try {
    const provider = createSQLiteKVStoreProvider(root)
    const first = provider.create('writer-state')
    const seed = await first.write()
    for (let index = 0; index < 2_000; index++) {
      await seed.put(`entry-${index}`, {
        mutation: index,
        body: { envelope: `${index}`.padEnd(1_024, 'x') },
      })
    }
    await seed.commit()
    seed.release()

    const [databaseFile] = (await readdir(root)).filter(
      (name) => !name.endsWith('-shm') && !name.endsWith('-wal'),
    )
    const inodeBefore = (await stat(join(root, databaseFile))).ino

    const update = await first.write()
    await update.put('entry-1999', {
      mutation: 2_000,
      body: { envelope: 'replacement' },
    })
    await update.commit()
    update.release()
    expect((await stat(join(root, databaseFile))).ino).toBe(inodeBefore)
    expect((await readdir(root)).some((name) => name.endsWith('.tmp'))).toBe(false)
    await first.close()

    const restarted = createSQLiteKVStoreProvider(root).create('writer-state')
    const read = await restarted.read()
    expect(await read.get('entry-0')).toEqual({
      mutation: 0,
      body: { envelope: '0'.padEnd(1_024, 'x') },
    })
    expect(await read.get('entry-1999')).toEqual({
      mutation: 2_000,
      body: { envelope: 'replacement' },
    })
    read.release()
    await restarted.close()

    expect((await stat(root)).mode & 0o777).toBe(0o700)
    expect((await stat(join(root, databaseFile))).mode & 0o777).toBe(0o600)
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('sqlite KV store rolls back an uncommitted transaction', async () => {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-zero-sqlite-'))
  try {
    const first = createSQLiteKVStoreProvider(root).create('writer-state')
    const write = await first.write()
    await write.put('pending', 'not-committed')
    write.release()
    await first.close()

    const restarted = createSQLiteKVStoreProvider(root).create('writer-state')
    const read = await restarted.read()
    expect(await read.has('pending')).toBe(false)
    read.release()
    await restarted.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('sqlite KV provider drops every database artifact', async () => {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-zero-sqlite-'))
  try {
    const provider = createSQLiteKVStoreProvider(root)
    const first = provider.create('writer-state')
    const write = await first.write()
    await write.put('persisted', true)
    await write.commit()
    write.release()
    await first.close()

    await provider.drop('writer-state')
    expect(await readdir(root)).toEqual([])

    const recreated = provider.create('writer-state')
    const read = await recreated.read()
    expect(await read.has('persisted')).toBe(false)
    read.release()
    await recreated.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})
