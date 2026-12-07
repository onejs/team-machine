// quick replies the composer offers as one tap: approve, reject, done (for
// when the agent asked you to do something and you did it), you-do-it (hand
// the work back to the agent), and stop-here.
export type ComposerReactions = {
  onApprove?: () => void
  onReject?: () => void
  onDone?: () => void
  onYouDoIt?: () => void
  onStopHere?: () => void
}

export type ComposerReactionsMenuProps = {
  reactions: ComposerReactions
  color: string
  width: number
  height: number
}

export const COMPOSER_REACTION_ACTIONS = [
  { id: 'react-approve', title: 'Approve', symbol: 'hand.thumbsup', handler: 'onApprove' },
  { id: 'react-reject', title: 'Reject', symbol: 'hand.thumbsdown', handler: 'onReject' },
  { id: 'react-done', title: 'Done', symbol: 'checkmark', handler: 'onDone' },
  { id: 'react-you-do-it', title: 'You Do It', symbol: 'sparkles', handler: 'onYouDoIt' },
  { id: 'react-stop-here', title: 'Stop Here', symbol: 'stop.circle', handler: 'onStopHere' },
] as const satisfies ReadonlyArray<{
  id: string
  title: string
  symbol: string
  handler: keyof ComposerReactions
}>

export const DONE_MESSAGE = 'Done. I did what you asked.'
export const YOU_DO_IT_MESSAGE = 'Go ahead and take this on yourself. Use your best judgment and show me the result when it is done.'
export const STOP_HERE_MESSAGE = 'You can go ahead and stop here please.'
