import { One } from 'one'
import { useLaunchTasks } from '~/features/tasks/useTasks'
import type { CompactTaskRow, SessionRow } from '~/features/tm/zeroSchema'
import { useHeldValue } from './mobile/useStableMenuActions'
import { allLaneSlots, type LaneSlots } from '~/features/tasks/taskSlots'
import { isFinishedTask } from '~/features/tasks/taskView'
import { useLiveSessionTopology, useTaskSlotPreviews } from './useTaskSlotPreviews'

type StaffedLanes = {
  tasks: readonly CompactTaskRow[]
  lanes: readonly LaneSlots[]
}

const emptyStaffedLanes: StaffedLanes = { tasks: [], lanes: [] }

export function useStaffedLanes(sessions: readonly SessionRow[], enabled = true) {
  // keep native Zero queries warm across route switches while holding derived
  // lane recomputation offscreen via useHeldValue.
  const keepQueries = One.platform === 'ios' || One.platform === 'macos' || enabled
  const topology = useLiveSessionTopology(sessions)
  const { rows: tasks } = useLaunchTasks(keepQueries)
  const previews = useTaskSlotPreviews(topology, keepQueries)
  return useHeldValue<StaffedLanes>(
    (previous) => {
      if (!enabled) return previous ?? emptyStaffedLanes
      const lanes = [...allLaneSlots(tasks, topology, previews).values()]
        .filter(({ lane }) => !isFinishedTask(lane.status))
        .sort((a, b) => a.lane.title.localeCompare(b.lane.title) || a.lane.id.localeCompare(b.lane.id))
      return { tasks, lanes }
    },
    [enabled, previews, tasks, topology],
  )
}
