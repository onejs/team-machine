import { uiState } from '../uiState'

export type FeedHistoryLoad = 'fast' | 'more' | 'most'

export type FeedHistoryConfig = {
  id: FeedHistoryLoad
  label: string
  page: number
  subtitle: string
}

export const FEED_HISTORY_OPTIONS: readonly FeedHistoryConfig[] = [
  { id: 'fast', label: 'Fast', page: 30, subtitle: '30 messages' },
  { id: 'more', label: 'More', page: 75, subtitle: '75 messages' },
  { id: 'most', label: 'Most', page: 150, subtitle: '150 messages' },
]

export function feedHistoryConfig(id: FeedHistoryLoad): FeedHistoryConfig {
  return FEED_HISTORY_OPTIONS.find((option) => option.id === id) ?? FEED_HISTORY_OPTIONS[0]!
}

const pref = uiState<FeedHistoryLoad>(
  'feedHistoryLoad',
  'more',
  (stored): stored is FeedHistoryLoad => stored === 'fast' || stored === 'more' || stored === 'most',
)

export const setFeedHistoryLoad = pref.set
export const useFeedHistoryLoad = pref.use
export function useFeedHistoryConfig(): FeedHistoryConfig {
  return feedHistoryConfig(useFeedHistoryLoad())
}
