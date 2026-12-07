#!/usr/bin/env bun

import { spawnSync } from 'node:child_process'
import { resolve } from 'node:path'
import { parseArgs } from 'node:util'

const gui = resolve(import.meta.dirname, '..')
const { values } = parseArgs({
  options: {
    outfile: { type: 'string' },
    metafile: { type: 'string' },
  },
})
if (!values.outfile) {
  console.error('usage: bun scripts/bundle-cloud-writer.ts --outfile <path> [--metafile <path>]')
  process.exit(2)
}

const bun = process.execPath
const prepare = spawnSync(bun, ['run', 'generate'], { cwd: gui, stdio: 'inherit' })
if (prepare.status !== 0) process.exit(prepare.status ?? 1)

const args = [
  'build',
  'server/src/service-runtime.ts',
  '--target=bun',
  `--outfile=${resolve(values.outfile)}`,
]
if (values.metafile) args.push(`--metafile=${resolve(values.metafile)}`)
const bundled = spawnSync(bun, args, { cwd: gui, stdio: 'inherit' })
process.exit(bundled.status ?? 1)
