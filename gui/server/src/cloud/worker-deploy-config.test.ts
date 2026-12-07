import { expect, test } from 'bun:test'
import { existsSync, readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { PLACEHOLDER_ROUTE_PATTERN } from './worker-route-pattern'

// guards the deploy contract: cloud:deploy copies server/wrangler.cloud.toml
// to server/.wrangler-cloud.deploy.toml with only the route pattern
// substituted, so the relative entry point must resolve from the template's
// own directory and the committed route must stay the placeholder.
const templatePath = resolve(
  dirname(new URL(import.meta.url).pathname),
  '../../wrangler.cloud.toml',
)
const mainLine = (value: string) => {
  const match = value.match(/^main\s*=\s*"([^"]+)"$/m)
  if (!match) throw new Error('no main entry in wrangler.cloud.toml')
  return match[1]
}
const patternLine = (value: string) => {
  const match = value.match(/^pattern\s*=\s*"([^"]+)"$/m)
  if (!match) throw new Error('no route pattern in wrangler.cloud.toml')
  return match[1]
}

test('committed template entry point resolves from its own directory', () => {
  const template = readFileSync(templatePath, 'utf8')
  expect(existsSync(resolve(dirname(templatePath), mainLine(template)))).toBe(true)
})

test('committed template route stays the deploy-time placeholder', () => {
  const template = readFileSync(templatePath, 'utf8')
  expect(patternLine(template)).toBe(PLACEHOLDER_ROUTE_PATTERN)
})
