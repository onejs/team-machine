import { useEffect, useMemo } from 'react'
import { useLocalSearchParams, useRouter } from 'one'
import { ShareFolderScreen } from '~/interface/tm/mobile/ShareScreen'
import { navigateBack } from '~/interface/tm/mobile/navBack'
import { parseShareFolderRouteParams } from '~/interface/tm/shareNavigation'

export default function ShareFolderRoute() {
  const router = useRouter()
  const params = useLocalSearchParams<{ projectId?: string | string[]; path?: string | string[]; title?: string | string[]; shareId?: string | string[]; sessionId?: string | string[]; machineId?: string | string[] }>()
  const folder = useMemo(() => parseShareFolderRouteParams(params), [params])

  useEffect(() => {
    if (!folder) navigateBack(router)
  }, [folder, router])

  if (!folder) return null
  return <ShareFolderScreen {...folder} />
}
