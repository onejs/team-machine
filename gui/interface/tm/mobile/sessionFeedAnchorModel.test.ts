import { sessionFeedKeyboardOffset } from './sessionFeedAnchorModel'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

{
  const splitOffset = sessionFeedKeyboardOffset({
    keyboardHeight: 300,
    keyboardGap: 8,
    keyboardRestingLift: 80,
    restingComposerHeight: 600,
    dockedComposerHeight: 150,
  })
  assert(
    splitOffset === 222,
    'docking releases the split reserve before applying the keyboard lift'
  )
  assert(
    sessionFeedKeyboardOffset({
      keyboardHeight: 300,
      keyboardGap: 8,
      keyboardRestingLift: 80,
      restingComposerHeight: 150,
      dockedComposerHeight: 150,
    }) === -228,
    'a fully docked feed follows the keyboard without releasing reserve'
  )
  assert(
    sessionFeedKeyboardOffset({
      keyboardHeight: 0,
      keyboardGap: 8,
      keyboardRestingLift: 0,
      restingComposerHeight: 150,
      dockedComposerHeight: 150,
    }) === 0,
    'a closed keyboard leaves the feed in place'
  )
}

console.log('sessionFeedAnchorModel.test passed')
