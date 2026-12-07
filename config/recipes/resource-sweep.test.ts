import { expect, test } from 'bun:test'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import type { ProcessSample, ScriptContext } from 'team-machine'

test('requests simulator shutdown for an ended boot owner after its claim is gone', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'tm-resource-sweep-'))
  const calls = join(dir, 'stop-calls')
  const env = { PATH: dir, SIM_CLAIM_FILE: join(dir, 'claims'), TM_TEST_STOP_CALLS: calls }
  const saved = Object.keys(env).map((name) => [name, process.env[name]] as const)
  try {
    Object.assign(process.env, env)
    const owned = 'A0000000-0000-0000-0000-000000000000'
    const borrowed = 'B0000000-0000-0000-0000-000000000000'
    const busy = 'C0000000-0000-0000-0000-000000000000'
    const devices = [owned, borrowed, busy].map((udid) => ({ udid, name: 'iPhone', state: 'Booted' }))
    writeFileSync(join(dir, 'xcrun'),
      "#!/bin/sh\n[ \"$*\" = 'simctl list devices --json' ] || exit 2\n"
      + "printf '%s\\n' '" + JSON.stringify({ devices: { ios: devices } }) + "'\n",
      { mode: 0o700 })
    writeFileSync(join(dir, 'tm'), "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$TM_TEST_STOP_CALLS\"\n",
      { mode: 0o700 })
    const { ClaimedResources } = await import('./resource-sweep')
    const boot = 20_000
    const grace = 1_000
    const sample: ProcessSample = {
      machine: 'fixture',
      machine_label: 'fixture',
      interval_start_ms: null,
      idle_sessions: [],
      ended_grace_ms: grace,
      cpu: [],
      suspended: [],
      emulators: [],
      simulator_boots: [
        { udid: owned, boot_ms: boot, owner: 's-ended' },
        { udid: borrowed, boot_ms: boot, owner: null },
        { udid: busy, boot_ms: boot, owner: 's-busy' },
      ],
    }
    const ctx: ScriptContext = {
      loginHome: dir, home: dir, ownerHome: dir, stateDir: dir,
      cwd: dir, platform: 'darwin', arch: process.arch, useKeychain: false,
    }
    await new ClaimedResources().tick(sample, 40_000, ctx, async (id) => {
      if (id === 's-ended') return { live: false, local: true, state: 'exited', exited_at_ms: 30_000 }
      return { live: true, local: true, state: 'running' }
    })
    expect(readFileSync(calls, 'utf8').trim()).toBe(
      '_resource-stop simulator ' + owned + ' ' + boot + ' ' + grace,
    )
  } finally {
    for (const [name, value] of saved) {
      if (value === undefined) delete process.env[name]
      else process.env[name] = value
    }
    rmSync(dir, { recursive: true, force: true })
  }
})
