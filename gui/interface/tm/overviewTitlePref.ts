import { uiState } from './uiState'

// what a session row's title shows: its slug, or its id from the more menu
export type OverviewRowTitle = 'slug' | 'id'

const rowTitle = uiState<OverviewRowTitle>('overviewRowTitle', 'slug', (stored): stored is OverviewRowTitle => stored === 'slug' || stored === 'id')

export const useOverviewRowTitle = rowTitle.use
export const toggleOverviewRowTitle = () => rowTitle.set(rowTitle.get() === 'slug' ? 'id' : 'slug')
export const overviewRowTitleToggleLabel = (title: OverviewRowTitle) => (title === 'slug' ? 'Show IDs' : 'Show Slugs')
