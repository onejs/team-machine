import { useParams } from 'one'
import {
  INBOX_ALL_PROJECTS,
  INBOX_UNSORTED_PROJECTS,
  type InboxGroupBy,
  type InboxProjectFilter,
} from '~/features/tm/inbox/inboxModel'
import InboxThreadScreen from '~/interface/tm/mobile/InboxThreadScreen'

// one inbox thread, pushed from the inbox list. `group` is the list's grouping
// mode, because that is what decides which items share this key.
export default function InboxThreadRoute() {
  const { threadKey, group, project } = useParams<{
    threadKey: string
    group?: InboxGroupBy
    project?: string
  }>()
  const key = threadKey ?? ''
  const projectFilter: InboxProjectFilter =
    project === INBOX_ALL_PROJECTS ||
    project === INBOX_UNSORTED_PROJECTS ||
    project?.startsWith('project:')
      ? (project as InboxProjectFilter)
      : INBOX_ALL_PROJECTS
  return (
    <InboxThreadScreen
      key={`${key}:${projectFilter}`}
      threadKey={key}
      groupBy={group ?? 'agent'}
      projectFilter={projectFilter}
    />
  )
}
