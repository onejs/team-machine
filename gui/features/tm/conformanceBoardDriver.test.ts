import assert from 'node:assert/strict'

import {
  parseConformanceBoardCommand,
  registerConformanceBoardDriver,
  runConformanceBoardCommand,
} from './conformanceBoardDriver'

assert.deepEqual(parseConformanceBoardCommand('scroll/board/to/120/1'), {
  kind: 'scroll-to',
  y: 120,
  animated: true,
})
assert.deepEqual(parseConformanceBoardCommand('scroll/board/to/-100000/0'), {
  kind: 'scroll-to',
  y: -100000,
  animated: false,
})
assert.equal(parseConformanceBoardCommand('scroll/feed/to/120/1'), undefined)
assert.equal(parseConformanceBoardCommand('frame/start/list'), undefined)
assert.throws(() => parseConformanceBoardCommand('scroll/board/to/120'), /invalid/)
assert.throws(() => parseConformanceBoardCommand('scroll/board/to/nope/1'), /invalid/)
assert.throws(() => parseConformanceBoardCommand('scroll/board/to/120/2'), /invalid/)

registerConformanceBoardDriver(null)
assert.equal(
  runConformanceBoardCommand({ kind: 'scroll-to', y: 10, animated: false }),
  false
)
const calls: { y: number; animated: boolean }[] = []
registerConformanceBoardDriver({
  scrollTo: (y, animated) => {
    calls.push({ y, animated })
  },
})
assert.equal(
  runConformanceBoardCommand({ kind: 'scroll-to', y: -100000, animated: false }),
  true
)
assert.deepEqual(calls, [{ y: -100000, animated: false }])
registerConformanceBoardDriver(null)

console.log('conformanceBoardDriver.test passed')
