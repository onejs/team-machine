import { describe, expect, test } from 'bun:test'
import { fakeSession } from '~/features/tm/testRows'
import { descendantSessionIds, organizeCandidateTargets } from './sessionPlacementTargets'

describe('descendantSessionIds', () => {
  test('collects the whole subtree across levels', () => {
    const sessions = [
      fakeSession('root'),
      fakeSession('child', { parent_id: 'root' }),
      fakeSession('grandchild', { parent_id: 'child' }),
      fakeSession('other'),
    ]
    expect([...descendantSessionIds('root', sessions)].sort()).toEqual(['child', 'grandchild'])
    expect([...descendantSessionIds('child', sessions)]).toEqual(['grandchild'])
    expect([...descendantSessionIds('other', sessions)]).toEqual([])
  })

  test('ignores cycles outside the selected subtree', () => {
    const sessions = [
      fakeSession('loopy', { parent_id: 'loopy' }),
      fakeSession('a', { parent_id: 'b' }),
      fakeSession('b', { parent_id: 'a' }),
      fakeSession('leaf', { parent_id: 'a' }),
    ]
    expect([...descendantSessionIds('root', sessions)]).toEqual([])
    expect([...descendantSessionIds('a', sessions)].sort()).toEqual(['b', 'leaf'])
  })
})

describe('organizeCandidateTargets', () => {
  test('excludes self, subtree, summarizers, and exited rows; newest first', () => {
    const me = fakeSession('me', { slug: 'me', last_state_change_ms: 100 })
    const sessions = [
      me,
      fakeSession('child', { slug: 'child', parent_id: 'me', last_state_change_ms: 300 }),
      fakeSession('old', { slug: 'old', last_state_change_ms: 50 }),
      fakeSession('new', { slug: 'new', last_state_change_ms: 200 }),
      fakeSession('sidecar', { slug: 'sidecar', kind: 'summarizer', last_state_change_ms: 400 }),
      fakeSession('dead', { slug: 'dead', state: 'exited', exited_at_ms: 10, last_state_change_ms: 500 }),
    ]
    const targets = organizeCandidateTargets(me, sessions)
    expect(targets.map((t) => t.id)).toEqual(['new', 'old'])
  })

  test('keeps the current parent as a candidate', () => {
    const me = fakeSession('me', { slug: 'me', parent_id: 'parent' })
    const sessions = [me, fakeSession('parent', { slug: 'parent' })]
    expect(organizeCandidateTargets(me, sessions).map((t) => t.id)).toEqual(['parent'])
  })
})
