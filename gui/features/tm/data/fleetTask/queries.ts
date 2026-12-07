import { markSingularQuery, zql } from '../queryBuilder'

// each encrypted record can be 1 MB, so a full page must fit the 32 MiB pull.
export const FLEET_TASK_PAGE_ROWS = 24

export const fleetTaskById = (props: { id: string }) => zql.fleet_task.where('id', props.id).one()
markSingularQuery(fleetTaskById)

// one page, by id, of a project's tasks touched since `since` (and every open one when `open`).
// an empty project pages every project, for the backup export.
export const fleetTasksPage = (props: {
  project: string
  since: number
  open: boolean
  after: string
  limit: number
}) => {
  if (!Number.isSafeInteger(props.limit) || props.limit < 1 || props.limit > FLEET_TASK_PAGE_ROWS) {
    throw new Error(`fleet task page limit must be between 1 and ${FLEET_TASK_PAGE_ROWS}`)
  }
  const page = zql.fleet_task
    .where(({ cmp, or }) =>
      props.open
        ? or(cmp('status', 'NOT IN', ['done', 'canceled']), cmp('updated_at', '>=', props.since))
        : cmp('updated_at', '>=', props.since),
    )
    .where('id', '>', props.after)
    .orderBy('id', 'asc')
    .limit(props.limit)
  return props.project ? page.where('project', props.project) : page
}
