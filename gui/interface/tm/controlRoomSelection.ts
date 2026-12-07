import { uiState } from './uiState'
import type { TaskFilter } from '~/features/tasks/taskView'

const taskFilterIds = ['active', 'blocked', 'finished'] as const

const isString = (stored: unknown): stored is string => typeof stored === 'string'

export const desktopDashboardScope = uiState<string>('desktopDashboardScope', 'overview', isString)
export const desktopTaskFilter = uiState<TaskFilter>(
  'desktopTaskFilter',
  'active',
  (stored): stored is TaskFilter => taskFilterIds.some((id) => id === stored),
)
export const desktopSelectedTask = uiState<string>('desktopSelectedTask', '', isString)

export const useDesktopDashboardScope = () => desktopDashboardScope.use()
export const useDesktopTaskFilter = () => desktopTaskFilter.use()
export const useDesktopSelectedTask = () => desktopSelectedTask.use()
