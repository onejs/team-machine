// Behavior tests for the browser-style tab/session navigation stack.
// Used by the ControlRoom's back/forward chevrons — a regression in cursor
// math or truncation would either break "go back" or let a tab jump to a
// session the user already navigated away from.
// Run: bun interface/tm/navigationHistory.test.ts

import { NavigationHistory, type NavEntry } from './navigationHistory'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

function e(tabId: string, sessionId?: string): NavEntry {
  return sessionId === undefined ? { tabId } : { tabId, sessionId }
}

// ── empty state: can't go anywhere, peek is null ─────────────────────────────
{
  const h = new NavigationHistory()
  check('empty: cannot go back', !h.canGoBack())
  check('empty: cannot go forward', !h.canGoForward())
  check('empty: peek is null', h.peek() === null)
  check('empty: goBack returns null', h.goBack() === null)
  check('empty: goForward returns null', h.goForward() === null)
  check('empty: length is 0', h.length === 0)
}

// ── single push: peek lands, but can't go back from the FIRST entry ──────────
{
  const h = new NavigationHistory()
  h.push(e('tabA', 's1'))
  check('1 push: peek matches', h.peek()?.tabId === 'tabA' && h.peek()?.sessionId === 's1')
  check('1 push: cannot go back from the first entry', !h.canGoBack())
  check('1 push: cannot go forward', !h.canGoForward())
  check('1 push: length is 1', h.length === 1)
}

// ── push dedupe: pushing the same entry twice doesn't move the cursor ────────
{
  const h = new NavigationHistory()
  h.push(e('tabA', 's1'))
  h.push(e('tabA', 's1'))
  check('duplicate push is a no-op (length=1)', h.length === 1)
}
{
  // BUT pushing a DIFFERENT session in the same tab is a real navigation
  const h = new NavigationHistory()
  h.push(e('tabA', 's1'))
  h.push(e('tabA', 's2'))
  check('same tab + different session = real push', h.length === 2 && h.peek()?.sessionId === 's2')
}

// ── back/forward cursor walk ─────────────────────────────────────────────────
{
  const h = new NavigationHistory()
  h.push(e('A'))
  h.push(e('B'))
  h.push(e('C'))
  check('3 pushes: peek is C', h.peek()?.tabId === 'C')
  check('canGoBack after C', h.canGoBack())
  check('back → B', h.goBack()?.tabId === 'B')
  check('back → A', h.goBack()?.tabId === 'A')
  check('back at start → null', h.goBack() === null)
  check('forward → B', h.goForward()?.tabId === 'B')
  check('forward → C', h.goForward()?.tabId === 'C')
  check('forward at end → null', h.goForward() === null)
}

// ── branching: pushing while not at the tail truncates the forward stack ─────
{
  const h = new NavigationHistory()
  h.push(e('A'))
  h.push(e('B'))
  h.push(e('C'))
  h.goBack() // now at B
  h.goBack() // now at A
  h.push(e('D')) // branches from A, drops B + C
  check('branch truncates forward', h.length === 2)
  check('branch peek is D', h.peek()?.tabId === 'D')
  check('cannot go forward after branch', !h.canGoForward())
}

// ── ring cap at MAX_HISTORY (50) — overflow drops the OLDEST entry ───────────
{
  const h = new NavigationHistory()
  for (let i = 0; i < 55; i += 1) h.push(e(`t${i}`))
  check('overflow length capped at 50', h.length === 50)
  check('newest survived', h.peek()?.tabId === 't54')
  // walk back to the oldest surviving — the first 5 were dropped, so t5 is now first
  while (h.canGoBack()) h.goBack()
  check('oldest 5 dropped; t5 is the new floor', h.peek()?.tabId === 't5')
}

// ── reset: with no entry → fully empty; with entry → 1-entry history ─────────
{
  const h = new NavigationHistory()
  h.push(e('A'))
  h.push(e('B'))
  h.reset()
  check('reset clears history', h.length === 0 && h.peek() === null && !h.canGoBack())
}
{
  const h = new NavigationHistory()
  h.push(e('A'))
  h.push(e('B'))
  h.reset(e('Z', 's9'))
  check('reset with entry seeds 1-element history', h.length === 1 && h.peek()?.tabId === 'Z' && h.peek()?.sessionId === 's9')
  check('reset with entry: still cannot go back', !h.canGoBack())
}

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('navigationHistory.test passed')
