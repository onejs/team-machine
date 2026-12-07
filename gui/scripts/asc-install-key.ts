import { chmodSync, mkdirSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'

for (const name of ['APPLE_API_KEY', 'APPLE_API_ISSUER', 'APPLE_AUTH_KEY_P8']) {
  if (!process.env[name]) {
    console.error(`::error::${name} is required`)
    process.exit(1)
  }
}
const directory = process.env.ASC_PRIVATE_KEY_DIR ?? join(homedir(), '.appstoreconnect/private_keys')
const keyPath = join(directory, `AuthKey_${process.env.APPLE_API_KEY}.p8`)
mkdirSync(directory, { recursive: true, mode: 0o700 })
writeFileSync(keyPath, process.env.APPLE_AUTH_KEY_P8!, { mode: 0o600 })
chmodSync(keyPath, 0o600)
