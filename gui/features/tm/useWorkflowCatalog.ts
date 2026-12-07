import { useMemo } from 'react'
import type { ApiWorkflowCatalog } from './api'
import { useMachineConfigCatalogRow } from '../workspace/useWorkspace'

const EMPTY_WORKFLOW_CATALOG: ApiWorkflowCatalog = {
  revision: '',
  workflows: [],
}

export function useWorkflowCatalog(
  open: boolean,
  machineId: string | undefined,
  projectId: string | undefined,
) {
  const catalog = useMachineConfigCatalogRow(
    open ? machineId : undefined,
    open ? projectId : undefined,
  )
  return useMemo(() => {
    if (!open || !machineId) {
      return { catalog: EMPTY_WORKFLOW_CATALOG, error: '', loading: false }
    }
    if (catalog.row) return { catalog: catalog.row.workflow_catalog, error: '', loading: false }
    const loading = catalog.result?.type !== 'complete'
    return {
      catalog: EMPTY_WORKFLOW_CATALOG,
      error: loading ? '' : 'workflow catalog unavailable for this machine and project',
      loading,
    }
  }, [catalog.result?.type, catalog.row, machineId, open])
}
