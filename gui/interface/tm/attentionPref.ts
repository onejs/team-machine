import { uiState } from './uiState'

// where chats that need the person show: copied into a section leading the
// board, or marked in their own place
export type AttentionPlacement = 'section' | 'inline'

export const ATTENTION_PLACEMENT_OPTIONS: readonly { id: AttentionPlacement; label: string }[] = [
  { id: 'section', label: 'At the top of the list' },
  { id: 'inline', label: 'In place, with a wave' },
]

const placement = uiState<AttentionPlacement>(
  'attentionPlacement',
  'section',
  (stored): stored is AttentionPlacement => stored === 'section' || stored === 'inline',
)

export const useAttentionPlacement = placement.use
export const setAttentionPlacement = placement.set
