// one launch path for every repo playwright script: sandboxed chromium unless
// the caller opts out. playwright leaves the OS sandbox off by default
// (chromiumSandbox:false), so any script that can reach a URL outside our
// control — directly, by redirect, or through a third-party subresource —
// must launch through here instead of calling chromium.launch itself.
//
// what the sandbox is: the stock chromium renderer sandbox (OS process
// isolation for untrusted web content). what it is not: network isolation —
// redirects and subresources still load. treat it as blast-radius
// containment, not a jail.
// escape hatch: TM_PW_NO_SANDBOX=1 (documented per call site when used).
import { execFileSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'

// a fresh worktree has not installed gui/tools yet.
export function loadPlaywright() {
  const tools = fileURLToPath(new URL('../tools/', import.meta.url))
  if (!existsSync(`${tools}node_modules/playwright`)) {
    execFileSync('bun', ['install', '--frozen-lockfile'], { cwd: tools, stdio: 'inherit' })
  }
  return createRequire(`${tools}package.json`)('playwright')
}

// pure option resolution, unit-tested in playwright-launch.test.ts.
type LaunchOptions = { args?: string[]; chromiumSandbox?: boolean; [key: string]: unknown }

export function resolveLaunchOptions(opts: LaunchOptions = {}) {
  const { args = [], ...rest } = opts
  const cleanArgs = args.filter((a) => a !== '--no-sandbox' && !a.startsWith('--no-sandbox='))
  return { chromiumSandbox: process.env.TM_PW_NO_SANDBOX !== '1', ...rest, args: cleanArgs }
}

export async function launchChromium(opts: LaunchOptions = {}) {
  const { chromium } = loadPlaywright()
  return chromium.launch(resolveLaunchOptions(opts))
}
