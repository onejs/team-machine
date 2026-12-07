import { createContext, createElement, useContext, useEffect, useMemo, type ReactNode } from 'react'
import { useTaskAssignments } from '~/features/tasks/useTasks'
import { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import { seedSessionViewCursors, useSessionViewCursors } from './mobile/sessionViewCursor'
import { useOverviewAgentPresentations } from './mobile/overview/useOverviewAgentPresentations'
import { useControlRoomOverviewCards } from './useControlRoomOverviewCards'
import { useControlRoomRows } from './useControlRoomRows'

export type ShellOverviewCardsValue = ReturnType<typeof useControlRoomOverviewCards> & {
  machineRows: ReturnType<typeof useControlRoomRows>['rows']['machineRows']
}

const ShellOverviewContext = createContext<ShellOverviewCardsValue | null>(null)

function LiveShellOverviewProvider({ children }: { children: ReactNode }) {
  const value = useShellOverviewCardsSource()
  return createElement(ShellOverviewContext.Provider, { value }, children)
}

export function ShellOverviewProvider({ value, children }: { value?: ShellOverviewCardsValue; children: ReactNode }) {
  if (value !== undefined) return createElement(ShellOverviewContext.Provider, { value }, children)
  return createElement(LiveShellOverviewProvider, null, children)
}

// split-pane sidebars and detail panes share one overview derivation.
export function useShellOverviewCards(): ShellOverviewCardsValue {
  const provided = useContext(ShellOverviewContext)
  if (!provided) throw new Error('ShellOverviewProvider is missing')
  return provided
}

export function useShellOverviewCardsSource(): ShellOverviewCardsValue {
  const { rows } = useControlRoomRows()
  const tasks = useTaskAssignments().rows
  const viewCursors = useSessionViewCursors()
  const agents = useOverviewAgentPresentations(useMachineConfigCatalogGlobals().rows)
  const result = useControlRoomOverviewCards({
    active: true,
    sessionRows: rows.sessionRows,
    projectRows: rows.projectRows,
    worktreeRows: rows.worktreeRows,
    machineRows: rows.machineRows,
    tasks,
    viewedAtBySession: viewCursors.cursors,
    agents,
  })
  useEffect(() => {
    if (viewCursors.hydrated) seedSessionViewCursors(result.cards)
  }, [result.cards, viewCursors.hydrated])
  return useMemo(() => ({ ...result, machineRows: rows.machineRows }), [result, rows.machineRows])
}
