import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import openapiTS, { astToString } from 'openapi-typescript'

const root = resolve(import.meta.dir, '../../..')
const input = Bun.argv[2]
const bin = input ? resolve(input) : join(root, 'build/debug/tm')
if (!input) {
  const build = Bun.spawn(['scripts/build/cargo.ts', 'build', '--bin', 'tm'], {
    cwd: root,
    stdout: 'inherit',
    stderr: 'inherit',
  })
  if ((await build.exited) !== 0) throw new Error('Building the Team Machine daemon failed')
}

const state = await mkdtemp(join(tmpdir(), 'team-machine-client-'))
const daemon = Bun.spawn([bin, 'daemon', 'serve', '--isolated', '--bind', '127.0.0.1', '--port', '0'], {
  cwd: state,
  env: { ...process.env, TM_HOME: state },
  stdout: 'ignore',
  stderr: 'inherit',
})

try {
  // an organized home keeps it under runtime/daemon
  const candidates = [join(state, 'runtime/daemon/serve.info'), join(state, 'serve.info')]
  const deadline = Date.now() + 30_000
  let infoPath: string | undefined
  while (!infoPath) {
    for (const candidate of candidates) if (await Bun.file(candidate).exists()) infoPath = candidate
    if (infoPath) break
    if (daemon.exitCode !== null || Date.now() >= deadline) {
      throw new Error('The isolated daemon did not write serve.info')
    }
    await Bun.sleep(100)
  }
  const { addr } = JSON.parse(await readFile(infoPath, 'utf8')) as { addr: string }
  const token = (await readFile(join(state, 'serve-token'), 'utf8')).trim()
  const response = await fetch(`http://${addr}/doc`, {
    headers: { Authorization: `Bearer ${token}` },
    signal: AbortSignal.timeout(10_000),
  })
  if (!response.ok) throw new Error(`Fetching the daemon schema failed with HTTP ${response.status}`)
  const ast = await openapiTS(await response.json())
  const file = join(import.meta.dir, '../src/api-types.ts')
  await Bun.write(file, '// Generated from the Team Machine daemon. Run bun run --cwd packages/client generate.\n\n' + astToString(ast))
  console.log(`Generated ${file}`)
} finally {
  daemon.kill()
  await daemon.exited
  await rm(state, { recursive: true, force: true })
}
