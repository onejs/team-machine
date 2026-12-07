import assert from 'node:assert'
import { zeroReadState } from './zeroReadState'

const base = { complete: false, hasRows: false, awaiting: true, graceElapsed: false }

// nothing is being awaited (fixtures, or disconnected): the caller owns that UI,
// so this must never report a Zero problem.
assert.equal(zeroReadState({ ...base, awaiting: false }), 'ready')
assert.equal(zeroReadState({ ...base, awaiting: false, graceElapsed: true }), 'ready')

// inside the grace window a spinner is honest
assert.equal(zeroReadState(base), 'loading')

// THE REGRESSION: grace elapsed with nothing delivered must stop reading as
// "loading". A phone sat on this state for four and a half hours because it
// could only ever be true or false.
assert.equal(zeroReadState({ ...base, graceElapsed: true }), 'stalled')

// a completed query is ready even if it returned nothing (a genuinely empty
// session list is not a failure)
assert.equal(zeroReadState({ ...base, complete: true }), 'ready')
assert.equal(zeroReadState({ ...base, complete: true, graceElapsed: true }), 'ready')

// rows on screen mean the read is usable even before the query reports complete
assert.equal(zeroReadState({ ...base, hasRows: true }), 'ready')
assert.equal(zeroReadState({ ...base, hasRows: true, graceElapsed: true }), 'ready')

// stalled is recoverable: data arriving after the grace window returns to ready
assert.equal(
  zeroReadState({ complete: true, hasRows: true, awaiting: true, graceElapsed: true }),
  'ready'
)

console.log('zeroReadState.test passed')
