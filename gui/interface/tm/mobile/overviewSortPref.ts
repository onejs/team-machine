import type { OverviewSortMode } from '../overviewModel'
import { uiState } from '../uiState'

const sort = uiState<OverviewSortMode>('overviewSort', 'created', (stored): stored is OverviewSortMode => stored === 'created' || stored === 'updated')

export const setOverviewSort = sort.set
export const useOverviewSort = sort.use
