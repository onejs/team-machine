import { useParams } from 'one'
import { CodeFolderScreen } from '~/interface/tm/mobile/next/CodeBrowser.native'

export default function CodeFolderRoute() {
  const { projectId, path } = useParams<{ projectId: string; path: string }>()
  return <CodeFolderScreen projectId={projectId!} path={path!} />
}
