import { markSingularQuery, zql } from '../queryBuilder'

// the encrypted cloud control plane resolves every read through the ordinary
// named-query registry, so the edge can apply authenticated query semantics.
export const cloudMachineRouteById = (props: { machine_id: string }) =>
  zql.cloud_machine_route.where('machine_id', props.machine_id).one()
markSingularQuery(cloudMachineRouteById)

export const fleetMachineRoutes = () => zql.cloud_machine_route.orderBy('updated_at_ms', 'desc').limit(128)
