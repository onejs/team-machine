import { expect, test } from 'bun:test'
import { mkdtemp, mkdir, rm, writeFile, chmod } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

test('writer gate ignores another build crash marker but refuses the candidate crash', async () => {
  const root = await mkdtemp(join(tmpdir(), 'tm-cloud-guard-'))
  try {
    await writeFile(join(root, 'cloud-writer.json'), '{}')
    const readiness = join(root, 'runtime/cloud-writer/readiness')
    await mkdir(readiness, { recursive: true })
    await writeFile(join(readiness, 'cloud-writer-candidate.ready'), 'ready')
    const cli = join(root, 'tm')
    await writeFile(cli, '#!/bin/sh\necho "cloud writer running"\n')
    await chmod(cli, 0o700)
    const guard = new URL('../../../../scripts/deploy/cloud-guard.ts', import.meta.url).pathname
    const cases = [
      { buildSha: 'previous', runtime: undefined, expectCode: 0 },
      { buildSha: undefined, runtime: undefined, expectCode: 0 },
      { buildSha: 'candidate', runtime: '/deploy/cloud-writer-previous.js', expectCode: 0 },
      { buildSha: 'candidate', runtime: '/deploy/cloud-writer-candidate.js', expectCode: 1 },
      { buildSha: 'candidate', runtime: undefined, expectCode: 1 },
    ]
    for (const entry of cases) {
      await writeFile(
        join(root, 'cloud-writer.failed'),
        JSON.stringify({
          ...(entry.buildSha !== undefined ? { buildSha: entry.buildSha } : {}),
          ...(entry.runtime !== undefined ? { runtime: entry.runtime } : {}),
          lastFailure: 'probe failure',
        }),
      )
      const child = Bun.spawn(['bun', guard, 'writer', cli, 'candidate'], {
        env: { ...Bun.env, TM_HOME: root, TM_CLOUD_CONFIG: '' }, stdout: 'pipe', stderr: 'pipe',
      })
      const [code, stderr] = await Promise.all([child.exited, new Response(child.stderr).text()])
      expect(code).toBe(entry.expectCode)
      if (entry.expectCode === 1) expect(stderr).toContain('probe failure')
      // stale markers belong to the supervisor, so the gate never deletes them.
      expect(await Bun.file(join(root, 'cloud-writer.failed')).exists()).toBe(true)
    }
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('manifest gate checks the configured network mutator rather than the stateless Worker', async () => {
  const root = await mkdtemp(join(tmpdir(), 'tm-cloud-manifest-guard-'))
  const sourceRoot = new URL('../../../..', import.meta.url).pathname
  const hashProcess = Bun.spawnSync(['bun', join(sourceRoot, 'gui/server/src/cloud/manifest-hash.ts')])
  expect(hashProcess.exitCode).toBe(0)
  const manifestHash = hashProcess.stdout.toString().trim()
  const headProcess = Bun.spawnSync(['git', 'rev-parse', 'HEAD'], { cwd: sourceRoot })
  expect(headProcess.exitCode).toBe(0)
  const headSHA = headProcess.stdout.toString().trim()
  const paths: string[] = []
  let networkMatches = true
  const server = Bun.serve({ hostname: '127.0.0.1', port: 0, fetch(request) {
    const path = new URL(request.url).pathname
    paths.push(path)
    return Response.json({ version: 1, schemaID: 'probe', manifestHash: (path === '/net-probe/cloud-manifest') === networkMatches ? manifestHash : '0'.repeat(64), sourceSHA: headSHA })
  } })
  try {
    const config = join(root, 'cloud-writer.json')
    await writeFile(config, JSON.stringify({ origin: `http://127.0.0.1:${server.port}/net-probe` }))
    const child = Bun.spawn(['bun', join(sourceRoot, 'scripts/deploy/cloud-guard.ts'), 'manifest', sourceRoot, headSHA], {
      env: { ...Bun.env, TM_HOME: root, TM_CLOUD_CONFIG: config, TM_CLOUD_WORKER_ORIGIN: '' }, stdout: 'pipe', stderr: 'pipe',
    })
    const code = await child.exited
    expect(code).toBe(0)
    expect(paths).toEqual(['/net-probe/cloud-manifest'])
    // a current stateless Worker cannot vouch for an outdated network object.
    networkMatches = false
    paths.length = 0
    const refused = Bun.spawn(['bun', join(sourceRoot, 'scripts/deploy/cloud-guard.ts'), 'manifest', sourceRoot, headSHA], {
      env: { ...Bun.env, TM_HOME: root, TM_CLOUD_CONFIG: config, TM_CLOUD_WORKER_ORIGIN: '' }, stdout: 'pipe', stderr: 'pipe',
    })
    expect(await refused.exited).toBe(3)
    expect(paths).toEqual(['/net-probe/cloud-manifest'])
  } finally {
    server.stop(true)
    await rm(root, { recursive: true, force: true })
  }
})

test('source gate refuses a daemon whose Worker-affecting source the live Worker lacks', async () => {
  const root = await mkdtemp(join(tmpdir(), 'tm-cloud-source-guard-'))
  const sourceRoot = new URL('../../../..', import.meta.url).pathname
  const guard = join(sourceRoot, 'scripts/deploy/cloud-guard.ts')
  // controlled history exercises the source gate directly. the preceding test
  // covers manifest hashing and HTTP admission through the manifest gate.
  const repo = join(root, 'repo')
  const gitEnv = {
    ...Object.fromEntries(Object.entries(Bun.env).filter(([key]) => !key.startsWith('GIT_'))),
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_CONFIG_GLOBAL: '/dev/null',
  }
  const git = (args: string[], stdin?: string) => {
    const child = Bun.spawnSync(['git', ...args], {
      cwd: repo,
      env: gitEnv,
      stdin: stdin === undefined ? undefined : Buffer.from(stdin),
    })
    expect(child.exitCode, `git ${args.join(' ')}: ${child.stderr.toString()}`).toBe(0)
    return child.stdout.toString().trim()
  }
  try {
    await mkdir(repo)
    git(['init', '--bare', '--quiet', '--template='])
    // the gate reads commit objects and paths; a bare history needs no working-tree commit.
    git(['fast-import', '--quiet'], `commit refs/heads/base
mark :1
committer Team Machine Test <team-machine-deploy-test@example.invalid> 1 +0000
data <<END
base
END
M 100644 inline gui/server/a.ts
data <<END
export const a = 'v1'
END
M 100644 inline gui/server/src/cloud/worker.ts
data <<END
import { a } from '../../a'
export default a
END
M 100644 inline gui/features/tm/store.tsx
data <<END
export const s = 'v1'
END
M 100644 inline daemon.txt
data <<END
v1
END

commit refs/heads/daemon-only
mark :2
committer Team Machine Test <team-machine-deploy-test@example.invalid> 2 +0000
data <<END
daemon only
END
from :1
M 100644 inline daemon.txt
data <<END
v2
END

commit refs/heads/gui-only
committer Team Machine Test <team-machine-deploy-test@example.invalid> 3 +0000
data <<END
gui only
END
from :2
M 100644 inline gui/features/tm/store.tsx
data <<END
export const s = 'v2'
END

commit refs/heads/worker-change
committer Team Machine Test <team-machine-deploy-test@example.invalid> 4 +0000
data <<END
worker change
END
from :2
M 100644 inline gui/server/a.ts
data <<END
export const a = 'v2'
END

done
`)
    const [base, daemonOnly, guiOnly, workerChange] = git([
      'rev-parse', 'refs/heads/base', 'refs/heads/daemon-only', 'refs/heads/gui-only', 'refs/heads/worker-change',
    ]).split('\n')
    let served: Record<string, string> = {}
    const runGate = async (sourceSHA: string) => {
      const child = Bun.spawn(['bun', guard, 'source', 'https://worker.invalid/net-probe', served.sourceSHA ?? '', sourceSHA, 'probe'], {
        cwd: repo,
        env: gitEnv,
        stdout: 'pipe', stderr: 'pipe',
      })
      const [code, stderr] = await Promise.all([child.exited, new Response(child.stderr).text()])
      return { code, stderr }
    }
    // same source passes.
    served = { sourceSHA: daemonOnly }
    expect((await runGate(daemonOnly)).code).toBe(0)
    // a Worker behind on daemon-only changes passes: it needs no redeploy.
    served = { sourceSHA: base }
    expect((await runGate(daemonOnly)).code).toBe(0)
    // a Worker behind on a GUI-only file the Worker bundle never imports passes: no republish.
    served = { sourceSHA: daemonOnly }
    const gui = await runGate(guiOnly)
    expect(gui.stderr).toBe('')
    expect(gui.code).toBe(0)
    // a Worker behind on Worker-affecting changes refuses with the fix command.
    served = { sourceSHA: daemonOnly }
    const refused = await runGate(workerChange)
    expect(refused.code).toBe(3)
    expect(refused.stderr).toContain('cd gui && bun run cloud:deploy')
    expect(refused.stderr).toContain('gui/server/a.ts')
    // a Worker ahead of the build passes: it already has this build's Worker source.
    served = { sourceSHA: workerChange }
    expect((await runGate(daemonOnly)).code).toBe(0)
    // unknown, unrecorded, and missing identities refuse closed.
    served = { sourceSHA: '0'.repeat(40) }
    expect((await runGate(daemonOnly)).code).toBe(1)
    served = { sourceSHA: 'unrecorded' }
    const unrecorded = await runGate(daemonOnly)
    expect(unrecorded.code).toBe(3)
    expect(unrecorded.stderr).toContain('cd gui && bun run cloud:deploy')
    served = {}
    expect((await runGate(daemonOnly)).code).toBe(3)
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('manifest gate retries a transient curl stall without waiting out http errors', async () => {
  const root = await mkdtemp(join(tmpdir(), 'tm-cloud-manifest-retry-'))
  const sourceRoot = new URL('../../../..', import.meta.url).pathname
  const hashProcess = Bun.spawnSync(['bun', join(sourceRoot, 'gui/server/src/cloud/manifest-hash.ts')])
  expect(hashProcess.exitCode).toBe(0)
  const manifestHash = hashProcess.stdout.toString().trim()
  const headProcess = Bun.spawnSync(['git', 'rev-parse', 'HEAD'], { cwd: sourceRoot })
  expect(headProcess.exitCode).toBe(0)
  const headSHA = headProcess.stdout.toString().trim()
  let hits = 0
  const server = Bun.serve({ hostname: '127.0.0.1', port: 0, fetch(request) {
    hits += 1
    const path = new URL(request.url).pathname
    expect(path).toBe('/net-probe/cloud-manifest')
    return Response.json({ version: 1, schemaID: 'probe', manifestHash, sourceSHA: headSHA })
  } })
  try {
    const realCurl = Bun.spawnSync(['sh', '-c', 'command -v curl']).stdout.toString().trim()
    expect(realCurl.length).toBeGreaterThan(0)
    const fakebin = join(root, 'fakebin')
    await mkdir(fakebin, { recursive: true })
    const count = join(root, 'curl-count')
    await writeFile(count, '0')
    await writeFile(join(fakebin, 'curl'), `#!/bin/sh\nn=$(cat "${count}" 2>/dev/null || echo 0)\nn=$((n + 1))\necho "$n" > "${count}"\nif [ "$n" -eq 1 ]; then\n  echo "curl: (28) Operation timed out after 20001 milliseconds with 0 bytes received" >&2\n  exit 28\nfi\nexec "${realCurl}" "$@"\n`)
    await chmod(join(fakebin, 'curl'), 0o700)
    const config = join(root, 'cloud-writer.json')
    await writeFile(config, JSON.stringify({ origin: `http://127.0.0.1:${server.port}/net-probe` }))
    const child = Bun.spawn(['bun', join(sourceRoot, 'scripts/deploy/cloud-guard.ts'), 'manifest', sourceRoot, headSHA], {
      env: { ...Bun.env, TM_HOME: root, TM_CLOUD_CONFIG: config, TM_CLOUD_WORKER_ORIGIN: '', TM_CLOUD_MANIFEST_RETRY_DELAY_SECONDS: '0', PATH: `${fakebin}:${Bun.env.PATH}` }, stdout: 'pipe', stderr: 'pipe',
    })
    const [code, stderr] = await Promise.all([child.exited, new Response(child.stderr).text()])
    expect(code).toBe(0)
    expect(hits).toBe(1)
    expect(Number((await Bun.file(count).text()).trim())).toBe(2)
    expect(stderr).toContain('attempt 1 failed (curl 28)')
  } finally {
    server.stop(true)
    await rm(root, { recursive: true, force: true })
  }
})
