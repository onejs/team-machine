import { uiState } from '../uiState'

// how long the composer's timed hold waits before it sends on its own.
export const SEND_LATER_CHOICES = [5, 10, 30, 60] as const

const minutes = uiState<number>(
  'sendLaterMinutes',
  10,
  (stored): stored is number => typeof stored === 'number' && SEND_LATER_CHOICES.includes(stored as never),
)

export const setSendLaterMinutes = minutes.set
export const useSendLaterMinutes = minutes.use
export const sendLaterMinutes = minutes.get
