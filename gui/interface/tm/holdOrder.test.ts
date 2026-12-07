import { holdOrder } from './holdOrder'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

type Item = { id: string; rank: number }
const key = (item: Item) => item.id
const ids = (list: Item[]) => list.map((i) => i.id).join(',')

// a freshly recency-sorted list (b is now newest → first)
const resorted: Item[] = [
  { id: 'b', rank: 0 },
  { id: 'a', rank: 1 },
  { id: 'c', rank: 2 },
]

// empty prev order → straight passthrough (first render / resync case)
assert(ids(holdOrder(resorted, [], key)) === 'b,a,c', 'empty prevOrder passes items through unchanged')

// known items hold their committed order despite the re-sort
assert(
  ids(holdOrder(resorted, ['a', 'b', 'c'], key)) === 'a,b,c',
  'known items hold the committed order despite a recency re-sort'
)

// a genuinely-new item appends at the END, held items keep their order
assert(
  ids(holdOrder(resorted, ['a', 'c'], key)) === 'a,c,b',
  'new item appends at the end, held order preserved'
)

// a removed item drops out without disturbing the rest
assert(
  ids(holdOrder([{ id: 'a', rank: 0 }, { id: 'c', rank: 1 }], ['a', 'b', 'c'], key)) === 'a,c',
  'removed item drops out, held order preserved'
)

// keyOf is honored (order frozen by key, not array position or rank)
assert(
  ids(holdOrder(resorted, ['c', 'b', 'a'], key)) === 'c,b,a',
  'order is frozen by key via keyOf, independent of the incoming sort'
)

console.log('PASS holdOrder')
