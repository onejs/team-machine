import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { pathToFileURL } from 'node:url'
import { launchChromium } from './playwright-launch'

// one command from an edit to native-pixel crops of a design board:
//   bun scripts/capture.ts chip [--id chip-idle] [--theme light] [--label after] [--out dir]
// starts this checkout's web dev server when it is not up, opens the board's
// hidden route on demo data at 3x and crops each case by data-testid.
const BOARDS: Record<string, { route: string; ids: string[] }> = {
  chip: { route: '/dev/chip', ids: ['chip-working', 'chip-idle', 'chip-waiting', 'chip-fast', 'chip-ultrafast'] },
  rows: { route: '/dev/chat', ids: ['rows-collapsed', 'rows-open', 'rows-note'] },
  chat: { route: '/dev/chat', ids: ['chat-typical'] },
  plan: { route: '/dev/chat', ids: ['rows-plan'] },
  goal: { route: '/dev/chat', ids: ['goal-live', 'goal-done'] },
  asks: { route: '/dev/chat', ids: ['ask-plan', 'ask-command'] },
  helpers: { route: '/dev/chat', ids: ['rows-helpers'] },
  handoff: { route: '/dev/chat', ids: ['rows-handoff'] },
  markdown: { route: '/dev/markdown', ids: ['markdown-code'] },
  empty: { route: '/dev/empty', ids: ['empty-chats', 'empty-feed', 'empty-search', 'empty-code'] },
  widgets: {
    route: '/dev/widgets',
    ids: ['widget-tiny', 'widget-small', 'widget-medium', 'widget-large', 'state-fresh', 'state-partial', 'state-stale', 'state-down', 'state-failing', 'state-offline', 'state-waiting'],
  },
}

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    id: { type: 'string', multiple: true },
    theme: { type: 'string', default: 'dark' },
    out: { type: 'string' },
    label: { type: 'string' },
  },
})
const board = BOARDS[positionals[0] ?? '']
if (!board) throw new Error(`usage: capture.ts <${Object.keys(BOARDS).join('|')}> [--id <testid>] [--theme dark|light] [--label <name>]`)
const theme = values.theme
if (theme !== 'dark' && theme !== 'light') throw new Error('--theme is dark or light')

const gui = resolve(import.meta.dirname, '..')
// One at the commit this checkout pins, in a managed Contrast tree, run under its pinned Bun
const pin = readFileSync(join(gui, '../.github/one-v3-sha'), 'utf8').trim()
const framework = (process.env.ONE_V3_ROOT ??= oneTree(pin))
await (await import(pathToFileURL(join(framework, 'scripts/ops/one-v3-release/host-bun.ts')).href)).enterOneBun()

function oneTree(sha: string) {
  const contrast = join(homedir(), 'contrast')
  const tm = (...args: string[]) => Bun.spawnSync(['tm', 'git', 'worktree', ...args, '--project', contrast], { stderr: 'inherit' })
  const find = () => (JSON.parse(tm('list', '--json').stdout.toString()) as { requested_base: string; canonical_path: string }[])
    .find((tree) => tree.requested_base === sha && existsSync(tree.canonical_path))?.canonical_path
  const known = find()
  if (known) return known
  const slug = `one-v3-${sha.slice(0, 10)}`
  // --base defers dependency setup; the second add installs it
  if (tm('add', slug, '--base', sha, '--detach').exitCode !== 0 || tm('add', slug).exitCode !== 0) throw new Error('could not make the One tree')
  return find()!
}

// each checkout keeps its own port, so worktrees never share a server
const slot = parseInt(createHash('sha1').update(gui).digest('hex').slice(0, 4), 16) % 900
const port = 46000 + slot * 3
const state = join(process.env.TM_SCRATCH ?? join(homedir(), '.scratch'), `capture-${slot}`)
const out = resolve(values.out ?? join(state, 'out'))
mkdirSync(out, { recursive: true })
mkdirSync(state, { recursive: true })
const stamp = values.label ?? new Date().toISOString().slice(11, 19).replaceAll(':', '')
const listening = () => fetch(`http://127.0.0.1:${port}/`).then(() => true, () => false)

// a warm server from an earlier pin serves the wrong One, so it is replaced
const served = join(state, 'server.json')
const server = existsSync(served) ? JSON.parse(readFileSync(served, 'utf8')) as { pid: number; framework: string } : undefined
if (server && server.framework !== framework && (await listening())) {
  process.kill(-server.pid)
  while (await listening()) await Bun.sleep(100)
}
if (!(await listening())) {
  // detached, so the next capture is warm
  const log = join(state, 'web.log')
  const child = spawn(process.execPath, ['scripts/one-v3-web.ts', 'dev', '--port', String(port)], {
    cwd: gui,
    detached: true,
    stdio: ['ignore', openSync(log, 'a'), openSync(log, 'a')],
    env: { ...process.env, ONE_PUBLIC_TM_DEMO: '1' },
  })
  child.unref()
  writeFileSync(served, JSON.stringify({ pid: child.pid, framework }))
  for (let waited = 0; !(await listening()); waited += 250) {
    if (waited > 120_000) throw new Error(`the web dev server did not come up on :${port}; see ${log}`)
    await Bun.sleep(250)
  }
}

const browser = await launchChromium()
const page = await browser.newPage({ viewport: { width: 402, height: 874 }, deviceScaleFactor: 3, colorScheme: theme })
await page.goto(`http://127.0.0.1:${port}${board.route}?demo=1`)
await page.evaluate(() => document.fonts.ready)
const files: string[] = []
for (const id of values.id ?? board.ids) {
  const file = join(out, `${id}-${theme}-${stamp}.png`)
  await page.locator(`[data-testid="${id}"]`).screenshot({ path: file, animations: 'disabled' })
  files.push(file)
}
await browser.close()
console.log(files.join('\n'))
