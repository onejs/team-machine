import { expect, test } from 'bun:test'
import { fakeSession } from '~/features/tm/testRows'
import { buildOverview } from './overviewModel'
import { searchOverview } from './overviewSearchModel'

const sessions = [
  fakeSession('branding', { slug: 'help-get-new-example-app-branding' }),
  fakeSession('shader', { slug: 'creative1bit3Dshader', parent_id: 'branding' }),
  fakeSession('review', { slug: 'shader-review', parent_id: 'shader' }),
  fakeSession('coverage', { slug: 'example-app-one-coverage' }),
  fakeSession('feedback', { slug: 'feedback' }),
]
const cards = buildOverview(sessions, [], [], [])
const ids = (query: string) => searchOverview(cards, query).map((card) => card.sessionId).sort()

test('empty search preserves the existing list', () => {
  expect(searchOverview(cards, ' \n ')).toBe(cards)
})
test('case insensitive terms narrow matching roots and retain their children', () => {
  expect(ids('EXAMPLE-APP branding')).toEqual(['branding', 'review', 'shader'])
  expect(ids('example-app one coverage')).toEqual(['coverage'])
})
test('a nested match retains its ancestry and descendants without siblings', () => {
  expect(ids('creative1bit')).toEqual(['branding', 'review', 'shader'])
  expect(ids('shader-review')).toEqual(['branding', 'review', 'shader'])
})
test('an unavailable parent and a cycle cannot trap search', () => {
  const rows = buildOverview([
    fakeSession('orphan', { slug: 'orphan', parent_id: 'gone' }),
    fakeSession('a', { slug: 'cycle-target', parent_id: 'b' }),
    fakeSession('b', { slug: 'other', parent_id: 'a' }),
  ], [], [], [])
  expect(searchOverview(rows, 'orphan').map((card) => card.sessionId)).toEqual(['orphan'])
  expect(searchOverview(rows, 'cycle-target').map((card) => card.sessionId).sort()).toEqual(['a', 'b'])
})
