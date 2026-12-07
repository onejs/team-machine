export function sessionFeedKeyboardOffset({
  keyboardHeight,
  keyboardGap,
  keyboardRestingLift,
  restingComposerHeight,
  dockedComposerHeight,
}: {
  keyboardHeight: number
  keyboardGap: number
  keyboardRestingLift: number
  restingComposerHeight: number
  dockedComposerHeight: number
}) {
  const lift = keyboardHeight > 0 ? Math.max(0, keyboardHeight + keyboardGap - keyboardRestingLift) : 0
  const releasedReserve = Math.max(0, restingComposerHeight - dockedComposerHeight)
  return releasedReserve - lift
}
