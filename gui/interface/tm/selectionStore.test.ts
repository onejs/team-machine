// Behavior tests for the shared row selection store. This store is the fix
// for the "drag-scrub freezes the sidebar" incident — moving the hot row
// out of React's render tree so a scrub re-renders only the two rows whose
// active state flips, not the whole ControlRoom chrome.
//
// The hard invariants:
//   1. equality short-circuit: set(same id) → no listener fires (the
//      scrub-step-stays-on-same-row must not paint)
//   2. null/undefined coerce to '' (no '== null' surprise in caller code)
//   3. multiple subscribers all fire on change
//   4. unsubscribe stops listener firing
//   5. snapshots are primitives (the id string) → useSyncExternalStore
//      referential equality is exact (no re-render on no-op set)
//
// Run: bun interface/tm/selectionStore.test.ts

import { createSelectionStore } from './selectionStore'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

// ── initial id, default empty ────────────────────────────────────────────────
{
  const s = createSelectionStore()
  check('default initial id is empty string', s.getActiveId() === '')
}
{
  const s = createSelectionStore('seed-42')
  check('initial id honored', s.getActiveId() === 'seed-42')
}

// ── set + subscribe basic ────────────────────────────────────────────────────
{
  const s = createSelectionStore()
  let fires = 0
  s.subscribe(() => {
    fires++
  })
  s.setActiveId('a')
  check('set notifies subscribers', fires === 1 && s.getActiveId() === 'a')
}

// ── equality short-circuit: no notify on same id ─────────────────────────────
{
  const s = createSelectionStore('a')
  let fires = 0
  s.subscribe(() => {
    fires++
  })
  s.setActiveId('a')
  check('set(same) does NOT notify', fires === 0)
  s.setActiveId('b')
  check('set(different) notifies', fires === 1)
  s.setActiveId('b')
  check('set(same again) does NOT notify', fires === 1)
}

// ── null/undefined coerce to empty string (so callers can pass either) ──────
{
  const s = createSelectionStore('seeded')
  let fires = 0
  s.subscribe(() => {
    fires++
  })
  // null and undefined both coerce → '' is a real change
  s.setActiveId(null as unknown as string)
  check('null id coerced to empty string', s.getActiveId() === '' && fires === 1)
  // setting null again (which coerces to '') is a no-op
  s.setActiveId(undefined as unknown as string)
  check('undefined id (already empty) → no notify', fires === 1)
  s.setActiveId('a')
  check('back from empty → notifies', fires === 2 && s.getActiveId() === 'a')
}

// ── multiple subscribers ─────────────────────────────────────────────────────
{
  const s = createSelectionStore()
  let a = 0
  let b = 0
  const unsubA = s.subscribe(() => {
    a++
  })
  const unsubB = s.subscribe(() => {
    b++
  })
  s.setActiveId('x')
  check('both subscribers fire on change', a === 1 && b === 1)
  unsubA()
  s.setActiveId('y')
  check('after one unsub, only the other fires', a === 1 && b === 2)
  unsubB()
  s.setActiveId('z')
  check('after both unsub, nothing fires', a === 1 && b === 2 && s.getActiveId() === 'z')
}

// ── snapshot identity: getActiveId returns the same primitive on repeat ─────
{
  // useSyncExternalStore's no-re-render guarantee depends on the snapshot being
  // the same primitive across reads when nothing changed. For a string, that's
  // a value-equality guarantee — pin it explicitly so a future refactor that
  // accidentally wraps the id in an object would fail loudly.
  const s = createSelectionStore('keep-me')
  const a = s.getActiveId()
  const b = s.getActiveId()
  check('repeated getActiveId returns the same primitive value', a === b && a === 'keep-me')
}

// ── unsubscribe is idempotent (callers may double-unsub on cleanup) ─────────
{
  const s = createSelectionStore()
  const unsub = s.subscribe(() => {})
  unsub()
  unsub() // should not throw
  check('double-unsubscribe is a no-op (does not throw)', true)
}

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('selectionStore.test passed')
