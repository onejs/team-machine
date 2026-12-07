import { expect, test } from 'bun:test'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { convertConfig, convertContext } from './migrate'

test('a machine set that replaces a shared file scopes both copies per machine', async () => {
  const root = mkdtempSync(join(tmpdir(), 'tm-migrate-'))
  const repo = join(root, 'repo')
  const out = join(root, 'tree')
  const write = (path: string, text: string) => {
    mkdirSync(dirname(join(repo, path)), { recursive: true })
    writeFileSync(join(repo, path), text)
  }
  write('sets/base.toml', 'config = ["fleet-principals"]\n')
  write('sets/linux.toml', 'config = ["linux-principals", { source = "config/shims/simctl", destination = "git-guard/simctl" }]\n')
  write('config/fleet-principals/principals.yaml', 'fleet\n')
  write('config/linux-principals/principals.yaml', 'linux\n')
  write('config/shims/simctl', 'shim\n')
  write('machines/mc-a.toml', 'label = "mac"\nsets = ["base"]\n')
  write('machines/mc-b.toml', 'label = "linux"\nsets = ["linux"]\n')
  await convertContext(repo, out)
  expect(existsSync(join(out, 'principals.yaml'))).toBe(false)
  expect(readFileSync(join(out, 'machines/mac/principals.yaml'), 'utf8')).toBe('fleet\n')
  expect(readFileSync(join(out, 'machines/linux/principals.yaml'), 'utf8')).toBe('linux\n')
  expect(existsSync(join(out, 'git-guard/simctl'))).toBe(false)
  expect(readFileSync(join(out, 'machines/linux/git-guard/simctl'), 'utf8')).toBe('shim\n')
})

test('a machine keeps its non-script files at their old path, executable', async () => {
  const root = mkdtempSync(join(tmpdir(), 'tm-migrate-'))
  const config = join(root, 'config')
  mkdirSync(join(config, 'scripts'), { recursive: true })
  writeFileSync(join(config, 'scripts/runner-hook.sh'), '#!/bin/sh\n')
  chmodSync(join(config, 'scripts/runner-hook.sh'), 0o755)
  await convertConfig(config, join(root, 'tree'))
  expect(statSync(join(root, 'tree', 'scripts/runner-hook.sh')).mode & 0o777).toBe(0o755)
})

test('history-backup.yaml overrides drop stale artifacts fields from migrated settings.json', async () => {
  const root = mkdtempSync(join(tmpdir(), 'tm-migrate-'))
  const config = join(root, 'config')
  mkdirSync(config, { recursive: true })
  writeFileSync(
    join(config, 'config.yaml'),
    'artifacts:\n  capture:\n    provider_raw: true\n  sync:\n    default_destination: r2\n    destinations:\n      r2:\n        remote: r2:example-bucket\n        prefix: agentbus-logs/{machine_id}/{scope}/{session_id}\ntunnel:\n  auto_start: true\n',
  )
  writeFileSync(
    join(config, 'history-backup.yaml'),
    'artifacts:\n  capture:\n    provider_raw: false\n  sync:\n    default_destination: r2\n    destinations:\n      r2:\n        remote: r2:example-bucket/agent-history\n        prefix: "{machine_id}/{scope}/{session_id}"\n        max_bytes: 5368709120\n',
  )
  const report = await convertConfig(config, join(root, 'tree'))
  expect(report.local).toEqual({ tunnel: { auto_start: true } })
})
