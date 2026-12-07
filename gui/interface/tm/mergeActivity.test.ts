import { ACTIVITY_MAX, mergeActivity } from '../../features/session/timelineModel'
import type { ActivityItem } from '../../features/tm/types'

// plain-script test (run via `bun <file>`), matching the repo's other model tests.
// guards the activity-feed cap: a long-running session must not grow
// activityBySession[id] (or mergeActivity's per-event cost) without bound.

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`MERGE_ACTIVITY_FAIL ${message}`)
    process.exit(1)
  }
}
function eq(actual: unknown, expected: unknown, message: string) {
  cases++
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    console.error(`MERGE_ACTIVITY_FAIL ${message}: got ${JSON.stringify(actual)} expected ${JSON.stringify(expected)}`)
    process.exit(1)
  }
}

function item(id: string, tsMs: number): ActivityItem {
  return { id, kind: 'tool', title: id, tsMs }
}

// dedup by id, latest-write-wins (secondary overrides primary)
{
  const merged = mergeActivity([item('a', 1), item('b', 2)], [{ ...item('a', 1), title: 'a2' }])
  eq(merged.map((i) => i.id), ['a', 'b'], 'dedupes by id')
  eq(
    merged.find((i) => i.id === 'a')?.title,
    'a2',
    'secondary overrides primary for same id'
  )
}

// sorts ascending by tsMs (timeline reads oldest→newest)
{
  const merged = mergeActivity([item('c', 30), item('a', 10)], [item('b', 20)])
  eq(merged.map((i) => i.id), ['a', 'b', 'c'], 'sorts ascending by tsMs')
}

// the cap: feeding more than ACTIVITY_MAX keeps the most-recent ACTIVITY_MAX
{
  const many = Array.from({ length: ACTIVITY_MAX + 250 }, (_, i) => item(`e${i}`, i + 1))
  const merged = mergeActivity(many, [])
  eq(merged.length, ACTIVITY_MAX, 'caps length at ACTIVITY_MAX')
  eq(merged[merged.length - 1].id, `e${ACTIVITY_MAX + 250 - 1}`, 'keeps the newest item')
  eq(merged[0].id, `e${250}`, 'drops the oldest items past the cap')
}

// the regression that mattered: applyFrame re-runs mergeActivity(fullArray, [one]) on
// EVERY ws frame. simulate a long busy session — the accumulated array must stay
// bounded at ACTIVITY_MAX (was unbounded before the cap).
{
  let acc: ActivityItem[] = []
  for (let seq = 0; seq < ACTIVITY_MAX * 5; seq++) {
    acc = mergeActivity(acc, [item(`ev${seq}`, seq + 1)])
  }
  assert(acc.length === ACTIVITY_MAX, `accumulation stays bounded (got ${acc.length})`)
  eq(acc[acc.length - 1].id, `ev${ACTIVITY_MAX * 5 - 1}`, 'newest event survives accumulation')
  // and the oldest surviving item is exactly cap-distance back — proves we trim, not grow
  eq(acc[0].id, `ev${ACTIVITY_MAX * 5 - ACTIVITY_MAX}`, 'oldest surviving item is cap-distance back')
}

console.log(`MERGE_ACTIVITY_PASS cases=${cases}`)
