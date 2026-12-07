import { readFile } from 'node:fs/promises'
import { join } from 'node:path'

import { fleetLoopConfigDir, parseFleetLoopSpec } from './fleet-loop-runner'
import { writeOwnerOnlyJSON } from './owner-file'

const sourcePath = process.argv[2]
if (!sourcePath) {
  throw new Error('usage: bun run fleet-loop:install -- <loop-spec.json>')
}

const spec = parseFleetLoopSpec(JSON.parse(await readFile(sourcePath, 'utf8')))
const destination = join(fleetLoopConfigDir(), `${spec.loop_id}.json`)
await writeOwnerOnlyJSON(destination, spec)
console.log(destination)
