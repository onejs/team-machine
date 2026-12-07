import { markSingularQuery, zql } from '../queryBuilder'

// The create-session and workflow surfaces subscribe to the whole small config
// set once. Machine/project changes are then synchronous local lookups.
export const machineConfigCatalogs = () =>
  zql.machine_config_catalog
    .orderBy('machine_id', 'asc')
    .orderBy('project_id', 'asc')
    .limit(1000)

// Narrow reads for screens that need one catalog, not the whole set. Catalog
// rows are ~119KB each and are rewritten on every config change, so a
// whole-set subscription re-syncs megabytes to every subscriber on every
// rewrite. Prefer these; keep machineConfigCatalogs for bulk admin surfaces.
// The server always projects one machine-level (project_id null) row per
// machine ahead of its project rows, so the global row is the stable source
// for machine-wide config such as pinned agents.
export const machineConfigCatalogByMachineProject = (props: {
  machine_id: string
  project_id?: string
}) => {
  const byMachine = zql.machine_config_catalog.where('machine_id', props.machine_id)
  return (
    props.project_id === undefined
      ? byMachine.where('project_id', 'IS', null)
      : byMachine.where('project_id', props.project_id)
  ).one()
}
markSingularQuery(machineConfigCatalogByMachineProject)

// Machine-level rows only: the pinned-agent source for the overview board.
export const machineConfigCatalogGlobals = () =>
  zql.machine_config_catalog
    .where('project_id', 'IS', null)
    .orderBy('machine_id', 'asc')
    .limit(100)
