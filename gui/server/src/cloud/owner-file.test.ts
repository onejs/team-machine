import { expect, test } from 'bun:test'
import { mkdtemp, rm, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { loadOrCreateOwnerOnlySecret } from './owner-file'

test('concurrent secret creators publish one complete owner-only value', async () => {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-owner-secret-'))
  const path = join(root, 'state', 'grant-secret')
  try {
    const secrets = await Promise.all(
      Array.from({ length: 64 }, (_, index) =>
        loadOrCreateOwnerOnlySecret(
          path,
          32,
          (length) => new Uint8Array(length).fill(index + 1),
        ),
      ),
    )
    for (const secret of secrets) expect(secret).toEqual(secrets[0])
    expect((await stat(path)).mode & 0o077).toBe(0)
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})
