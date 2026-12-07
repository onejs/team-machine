import { useMemo } from 'react'
import type { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import { overviewAgentPresentations, type OverviewAgentPresentations } from '../../overviewModel'

type CatalogRows = ReturnType<typeof useMachineConfigCatalogGlobals>['rows']

// configured agents' labels and standing state. keyed by a
// signature so a catalog row update (a new session id) does not rebuild
// every card. callers pass the catalog rows they already read.
export function useOverviewAgentPresentations(catalogRows: CatalogRows): OverviewAgentPresentations {
  const signature = useMemo(
    () => JSON.stringify([...overviewAgentPresentations(catalogRows)]),
    [catalogRows],
  )
  return useMemo<OverviewAgentPresentations>(() => new Map(JSON.parse(signature)), [signature])
}
