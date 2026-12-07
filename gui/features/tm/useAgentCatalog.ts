import { useMemo } from 'react'
import type { ApiAgentCatalog } from './api'
import { useMachineConfigCatalogRow } from '../workspace/useWorkspace'

const EMPTY_AGENT_CATALOG: ApiAgentCatalog = {
  revision: '',
  runners: { revision: '', runners: [] },
  agents: [],
}

export function useAgentCatalog(machineId: string | undefined, projectId: string | undefined) {
  const catalog = useMachineConfigCatalogRow(machineId, projectId)
  return useMemo(() => {
    if (!machineId) {
      return { catalog: EMPTY_AGENT_CATALOG, error: '', loading: false }
    }
    if (catalog.row) return { catalog: catalog.row.agent_catalog, error: '', loading: false }
    const loading = catalog.result?.type !== 'complete'
    return {
      catalog: EMPTY_AGENT_CATALOG,
      error: loading ? '' : 'agent catalog unavailable for this machine and project',
      loading,
    }
  }, [catalog.result?.type, catalog.row, machineId])
}
