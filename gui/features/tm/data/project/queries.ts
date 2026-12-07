import { markSingularQuery, zql } from '../queryBuilder'

// cloud project names are encrypted, so the query uses a clear stable key and
// the workspace hook sorts after decryption.
export const projects = () => zql.project.orderBy('project_id', 'asc').limit(200)

export const fleetProjects = () => zql.project.orderBy('project_id', 'asc').limit(4_096)

export const projectById = (props: { project_id: string }) =>
  zql.project.where('project_id', props.project_id).one()
markSingularQuery(projectById)

export const projectGitOverviews = () => zql.project_git_overview.orderBy('checked_at_ms', 'desc').limit(200)
