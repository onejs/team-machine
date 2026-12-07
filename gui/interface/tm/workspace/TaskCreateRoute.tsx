import { useGlobalSearchParams, useIsFocused } from 'one'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { TaskCreateScreen } from '~/interface/tm/mobile/TasksScreen'

// the create screen, pushed from the Tasks overview + button. Creates through
// the Zero task mutator; the new task appears in the list via the reactive read.
export default function TaskCreateRoute() {
  usePipHidden(useIsFocused())
  const params = useGlobalSearchParams<{ parentId?: string | string[] }>()
  const parentId = Array.isArray(params.parentId) ? params.parentId[0] : params.parentId
  return <TaskCreateScreen parentId={parentId} />
}
