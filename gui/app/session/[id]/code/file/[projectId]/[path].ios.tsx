import { useParams } from 'one'
import { CodeFileScreen } from '~/interface/tm/mobile/next/CodeBrowser.native'

export default function SessionCodeFileRoute() {
  const { projectId, path } = useParams<{ projectId: string; path: string }>()
  return <CodeFileScreen projectId={projectId!} path={path!} />
}
