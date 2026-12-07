import { zql } from '../queryBuilder'

// launch targets each known machine can run. rows are projected by the daemon
// from local config + federation inventory; env and secrets stay local.
export const machineAgents = () =>
  zql.machine_agent
    .orderBy('machine_id', 'asc')
    .orderBy('project_id', 'asc')
    .orderBy('agent_key', 'asc')
    .limit(300)

export const machineAgentsByMachine = (props: { machine_id: string }) =>
  zql.machine_agent
    .where('machine_id', props.machine_id)
    .orderBy('available', 'desc')
    .orderBy('project_id', 'asc')
    .orderBy('agent_key', 'asc')
    .limit(100)
