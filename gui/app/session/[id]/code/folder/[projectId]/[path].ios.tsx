import { useParams } from 'one'
import { CodeFolderScreen } from '~/interface/tm/mobile/next/CodeBrowser.native'

export default function SessionCodeFolderRoute() {
  const { id, projectId, path } = useParams<{ id: string; projectId: string; path: string }>()
  return <CodeFolderScreen projectId={projectId!} path={path!} sessionId={id} />
}
