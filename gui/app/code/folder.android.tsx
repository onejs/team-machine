import { Stack, useParams, useRouter, useSafeAreaInsets } from 'one'
import { column, fill } from '~/interface/layout'
import { CodeFolder } from '~/screens/tabs/CodeTab'
import { navigateBack } from '~/interface/tm/mobile/navBack'

export default function CodeFolderRoute() {
  const router = useRouter()
  const { top } = useSafeAreaInsets()
  const { projectId, path, repoName } = useParams<{
    projectId?: string
    path?: string
    repoName?: string
  }>()
  if (!projectId || path === undefined) return null
  return (
    <div {...column} {...fill} style={{ paddingTop: top }}>
      <Stack.Screen options={{ headerShown: false }} />
      <CodeFolder
        projectId={projectId}
        path={path}
        repoName={repoName}
        onBack={() => navigateBack(router)}
        onFolder={(path) =>
          router.push({ pathname: '/code/folder', params: { projectId, path, repoName } })
        }
        onFile={(path) =>
          router.push({ pathname: '/code/file', params: { projectId, path, repoName } })
        }
      />
    </div>
  )
}
