import { worktreeSpawnSessionId } from './api'

const failures: string[] = []

function assert(condition: unknown, message: string) {
  if (!condition) failures.push(message)
}

assert(
  worktreeSpawnSessionId({ session_id: ' ab-spawned ' }) === 'ab-spawned',
  'spawn response session_id should be trimmed and returned'
)

try {
  worktreeSpawnSessionId({ session_id: '' })
  assert(false, 'missing spawn session_id should throw')
} catch (error) {
  assert(
    error instanceof Error && error.message === 'spawn response missing session_id',
    'missing spawn session_id should fail before routing to /session/undefined'
  )
}

if (failures.length) {
  console.error(`SPAWN_RESPONSE_FAIL ${failures.join('; ')}`)
  process.exit(1)
}

console.log('spawnResponse.test passed')
