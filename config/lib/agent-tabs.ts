import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

type Tab = { window: number; index: number; url: string; front: boolean }
type Opened = { at: number; session: string; url: string; key: string }
type BrowserTabs = { counts: Map<string, number>; claimed: Map<string, string[]> }

export function openedUrls(stateDir: string, machine: string, now: number): Opened[] {
  let text: string
  try {
    text = readFileSync(join(stateDir, 'opened-urls.tsv'), 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return []
    throw error
  }
  return text.split('\n').flatMap((line) => {
    const [stamp, session, marker, url] = line.split('\t')
    const at = Number(stamp) * 1000
    if (!Number.isSafeInteger(at) || !session || !url || (marker && marker !== machine)
      || now - at >= 24 * 60 * 60_000) return []
    return [{ at, session, url, key: line }]
  })
}

function countsByUrl(tabs: Tab[]) {
  const counts = new Map<string, number>()
  for (const { url } of tabs) counts.set(url, (counts.get(url) ?? 0) + 1)
  return counts
}

function probe(browser: string, action: string, input?: string) {
  const result = spawnSync('tm', ['_automation-probe', browser, 'false', action], {
    encoding: 'utf8', input, timeout: 6000,
  })
  if (result.status !== 0) throw result.error ?? new Error(result.stderr.trim() || 'automation unavailable')
  return result.stdout
}

const browsers = ['com.apple.Safari', 'com.google.Chrome']

export class AgentTabs {
  private consumed = new Set<string>()
  private previous = new Map<string, BrowserTabs>()
  private unavailable = new Set<string>()

  async tick(ledger: Opened[], now: number, isDone: (session: string) => Promise<boolean>) {
    const views = new Map<string, { tabs: Tab[]; counts: Map<string, number> }>()
    let complete = true
    for (const browser of browsers) {
      try {
        const { status, tabs } = JSON.parse(probe(browser, 'list')) as { status: unknown; tabs: Tab[] | null }
        if (status === 'Unknown') throw new Error('automation permission unknown')
        if (!tabs) {
          this.previous.delete(browser)
          continue
        }
        const counts = countsByUrl(tabs)
        const prior = this.previous.get(browser)
        if (this.unavailable.delete(browser) && prior) prior.counts = counts
        views.set(browser, { tabs, counts })
      } catch (error) {
        complete = false
        this.unavailable.add(browser)
        console.error(`${browser} tabs: ${error}`)
      }
    }

    const currentKeys = new Set(ledger.map(({ key }) => key))
    for (const key of this.consumed) if (!currentKeys.has(key)) this.consumed.delete(key)
    if (complete) {
      const pending = ledger.filter(({ at, key }) => now - at <= 3 * 60_000 && !this.consumed.has(key))
        .sort((a, b) => a.at - b.at)
      const claims = new Map<string, { browser: string; remaining: number } | null>()
      for (const { url, key, session } of pending) {
        if (!claims.has(url)) {
          const growth = [...views].flatMap(([browser, { counts }]) => {
            const prior = this.previous.get(browser)
            const remaining = (counts.get(url) ?? 0) - (prior?.counts.get(url) ?? 0)
            return prior && remaining > 0 ? [{ browser, remaining }] : []
          })
          claims.set(url, growth.length === 1 ? growth[0]! : null)
        }
        const claim = claims.get(url)
        if (!claim || claim.remaining <= 0) continue
        const urls = this.previous.get(claim.browser)!.claimed
        const sessions = urls.get(url) ?? []
        sessions.push(session)
        urls.set(url, sessions)
        this.consumed.add(key)
        claim.remaining--
      }
    }

    const idle = spawnSync('/usr/sbin/ioreg', ['-c', 'IOHIDSystem', '-d', '4'], { encoding: 'utf8', timeout: 2000 })
    const idleNs = Number(/"HIDIdleTime" = (\d+)/.exec(idle.stdout ?? '')?.[1])
    const userActive = !Number.isFinite(idleNs) || idleNs < 5 * 60 * 1e9
    for (const [browser, { tabs, counts }] of views) {
      const prior = this.previous.get(browser) ?? { counts, claimed: new Map<string, string[]>() }
      prior.counts = counts
      this.previous.set(browser, prior)
      const ordered = tabs.filter((tab) => !(userActive && tab.front))
        .sort((a, b) => a.window - b.window || b.index - a.index)
      const close: Tab[] = []
      const forget: { url: string; seen: string[]; done: string[] }[] = []
      for (const [url, holders] of prior.claimed) {
        const open = counts.get(url) ?? 0
        const seen = holders.slice(Math.max(0, holders.length - open))
        if (!seen.length) {
          prior.claimed.delete(url)
          continue
        }
        prior.claimed.set(url, seen)
        if (open !== seen.length) continue
        const done = (await Promise.all(seen.map(async (id) => (await isDone(id)) ? id : undefined)))
          .filter((id): id is string => id !== undefined)
        const selected = ordered.filter((tab) => tab.url === url).slice(0, done.length)
        if (selected.length) {
          close.push(...selected)
          forget.push({ url, seen, done: done.slice(0, selected.length) })
        }
      }
      if (!close.length) continue
      try {
        close.sort((a, b) => a.window - b.window || b.index - a.index)
        const count = Number(probe(browser, 'close', JSON.stringify(close)).trim())
        if (count !== close.length) continue
        for (const { url, seen, done } of forget) {
          for (const id of done) seen.splice(seen.indexOf(id), 1)
          if (!seen.length) prior.claimed.delete(url)
        }
      } catch (error) {
        console.error(`${browser} tab close: ${error}`)
      }
    }
  }
}
