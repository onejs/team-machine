import { useParams } from 'one'
import { TaskCommitDiffScreen } from '~/interface/tm/mobile/TaskCommitDiffScreen'

export default function TaskCommitDiffRoute() {
  const { sha, projectId } = useParams<{ sha?: string; projectId?: string }>()
  return <TaskCommitDiffScreen sha={sha ?? ''} projectId={projectId ?? undefined} />
}
