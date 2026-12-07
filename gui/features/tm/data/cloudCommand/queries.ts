import { markSingularQuery, zql } from '../queryBuilder'

// commands are the only cloud rows visible to machine-writer credentials. The
// sync host validates that machine_id matches the authenticated writer before
// resolving this named query.
export const pendingCloudCommandsByMachine = (props: { machine_id: string }) =>
  zql.cloud_command
    .where('machine_id', props.machine_id)
    .where('state', 'pending')
    .orderBy('created_at_ms', 'asc')
    .orderBy('command_id', 'asc')

// a phone sees only commands it requested. The sync host validates the device
// id against the authenticated credential before this query is resolved.
export const cloudCommandByDevice = (props: {
  command_id: string
  requesting_device_id: string
}) =>
  zql.cloud_command
    .where('command_id', props.command_id)
    .where('requesting_device_id', props.requesting_device_id)
    .one()
markSingularQuery(cloudCommandByDevice)
