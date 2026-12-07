import { useParams } from 'one'
import { CommitScreen } from '~/interface/tm/mobile/next/CodeView.native'

export default function SessionCommitRoute() {
  const { sha, projectId } = useParams<{ sha: string; projectId?: string }>()
  return <CommitScreen sha={sha ?? ''} projectId={projectId ?? ''} />
}
