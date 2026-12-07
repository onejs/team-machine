import { expect, test } from 'bun:test'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  PLACEHOLDER_ROUTE_PATTERN,
  isDeployableRoutePattern,
  resolveWorkerRoutePattern,
} from './worker-route-pattern'

const readFile = (files: Record<string, string>) => (path: string) =>
  Object.hasOwn(files, path) ? files[path] : null

test('explicit route wins and the placeholder never deploys', () => {
  const env = { TM_CLOUD_WORKER_ROUTE: 'cloud.tunnel-demo-1.example.net' }
  expect(resolveWorkerRoutePattern(env, readFile({}))).toBe('cloud.tunnel-demo-1.example.net')
  for (const bad of [
    '',
    '   ',
    PLACEHOLDER_ROUTE_PATTERN,
    'https://cloud.tunnel-demo-1.example.net',
    'cloud.tunnel-demo-1.example.net/path',
    'cloud.tunnel-demo-1.example.net:8443',
    'not a host',
    'localhost',
  ]) {
    expect(() => resolveWorkerRoutePattern({ TM_CLOUD_WORKER_ROUTE: bad }, readFile({}))).toThrow()
  }
})

test('route falls back to worker origin env, then config files', () => {
  const files = {
    '/fleet/cloud-writer.json': JSON.stringify({ origin: 'https://cloud.tunnel-demo-2.example.net/net-1' }),
    '/fleet/bootstrap.json': JSON.stringify({ workerOrigin: 'https://cloud.tunnel-demo-3.example.net/net-2' }),
  }
  expect(
    resolveWorkerRoutePattern(
      { TM_CLOUD_WORKER_ORIGIN: 'https://cloud.tunnel-demo-9.example.net/net-9' },
      readFile(files),
    ),
  ).toBe('cloud.tunnel-demo-9.example.net')
  expect(
    resolveWorkerRoutePattern({ TM_CLOUD_CONFIG: '/fleet/cloud-writer.json' }, readFile(files)),
  ).toBe('cloud.tunnel-demo-2.example.net')
  expect(
    resolveWorkerRoutePattern({ TM_CLOUD_CONFIG: '/fleet/bootstrap.json' }, readFile(files)),
  ).toBe('cloud.tunnel-demo-3.example.net')
  // missing, unreadable, and non-HTTPS origins are skipped, not fatal.
  expect(() =>
    resolveWorkerRoutePattern({ TM_CLOUD_CONFIG: '/fleet/missing.json' }, readFile(files)),
  ).toThrow(/no Worker route configured/)
  expect(() =>
    resolveWorkerRoutePattern(
      { TM_CLOUD_CONFIG: '/fleet/bootstrap.json', HOME: '/nonexistent-tm-home' },
      () => 'not json{{{',
    ),
  ).toThrow(/no Worker route configured/)
})

test('cli prints the pattern and refuses without configuration', async () => {
  const root = await mkdtemp(join(tmpdir(), 'tm-route-pattern-'))
  try {
    await writeFile(join(root, 'cloud-writer.json'), JSON.stringify({ origin: 'https://cloud.tunnel-demo-4.example.net/net-4' }))
    const script = new URL('./worker-route-pattern.ts', import.meta.url).pathname
    const run = (env: Record<string, string>) =>
      Bun.spawn(['bun', script], { env: { ...Bun.env, ...env }, stdout: 'pipe', stderr: 'pipe' })
    const ok = run({ TM_CLOUD_CONFIG: join(root, 'cloud-writer.json'), HOME: root })
    expect(await ok.exited).toBe(0)
    expect((await new Response(ok.stdout).text()).trim()).toBe('cloud.tunnel-demo-4.example.net')
    const missing = run({ TM_CLOUD_CONFIG: '', HOME: root })
    expect(await missing.exited).toBe(1)
    expect(await new Response(missing.stderr).text()).toContain('TM_CLOUD_WORKER_ROUTE')
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('placeholder shapes never count as deployable', () => {
  expect(isDeployableRoutePattern(PLACEHOLDER_ROUTE_PATTERN)).toBe(false)
  expect(isDeployableRoutePattern('CLOUD.TUNNEL-ALPHA.EXAMPLE.INVALID')).toBe(false)
})
