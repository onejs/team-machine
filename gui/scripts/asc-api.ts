#!/usr/bin/env bun
// minimal app store connect api client — generates the ES256 JWT and makes one call.
// usage: bun scripts/asc-api.ts <METHOD> <PATH> [jsonBody]
//   bun scripts/asc-api.ts GET '/v1/builds?filter[app]=6778793243&limit=5'
//   bun scripts/asc-api.ts POST /v1/betaTesters '{"data":{...}}'
//
// creds (no account ids committed): reads the key id + issuer from the env, or from
// ~/contrast/.env as a fallback, and the .p8 from ~/.appstoreconnect/private_keys/.
//   APPLE_API_KEY    = key id  (e.g. S9UN56J6PA)
//   APPLE_API_ISSUER = issuer id (uuid)
import { createSign } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'

function fromContrastEnv(name: string): string | undefined {
  try {
    const env = readFileSync(`${homedir()}/contrast/.env`, 'utf8')
    const m = env.match(new RegExp(`^${name}=(.*)$`, 'm'))
    return m ? m[1].trim() : undefined
  } catch {
    return undefined
  }
}

const KEY_ID = process.env.APPLE_API_KEY || fromContrastEnv('APPLE_API_KEY')
const ISSUER = process.env.APPLE_API_ISSUER || fromContrastEnv('APPLE_API_ISSUER')
if (!KEY_ID || !ISSUER) {
  console.error('missing APPLE_API_KEY / APPLE_API_ISSUER (env or ~/contrast/.env)')
  process.exit(1)
}
const KEY_DIR = process.env.ASC_PRIVATE_KEY_DIR || join(homedir(), '.appstoreconnect/private_keys')
const KEY_PATH = join(KEY_DIR, `AuthKey_${KEY_ID}.p8`)

const b64url = (b: string | Uint8Array) => Buffer.from(b).toString('base64url')

function makeJwt() {
  const header = b64url(JSON.stringify({ alg: 'ES256', kid: KEY_ID, typ: 'JWT' }))
  const now = Math.floor(Date.now() / 1000)
  const payload = b64url(
    JSON.stringify({ iss: ISSUER, iat: now, exp: now + 1000, aud: 'appstoreconnect-v1' })
  )
  const signingInput = `${header}.${payload}`
  // ieee-p1363 gives the raw r||s signature ASC wants (not DER).
  const sig = createSign('SHA256')
    .update(signingInput)
    .sign({ key: readFileSync(KEY_PATH), dsaEncoding: 'ieee-p1363' })
  return `${signingInput}.${b64url(sig)}`
}

const method = process.argv[2] || 'GET'
const path = process.argv[3] || '/v1/apps'
const body = process.argv[4]

const res = await fetch(`https://api.appstoreconnect.apple.com${path}`, {
  method,
  headers: {
    Authorization: `Bearer ${makeJwt()}`,
    'Content-Type': 'application/json',
  },
  body: body ?? undefined,
})
const text = await res.text()
console.log(res.status)
console.log(text ? JSON.stringify(JSON.parse(text), null, 2) : '(no body)')
