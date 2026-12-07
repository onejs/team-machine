import { useParams } from 'one'
import { CommitScreen } from '~/interface/tm/mobile/next/CodeView.native'

export default function CommitRoute() {
  const { sha, projectId } = useParams<{ sha: string; projectId?: string }>()
  return <CommitScreen sha={sha ?? ''} projectId={projectId ?? ''} />
}
