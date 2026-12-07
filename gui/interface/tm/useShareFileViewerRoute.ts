import { useLocalSearchParams, useRouter } from 'one'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { useSharesByIds } from '~/features/share/useShare'
import { useOptionalTeamMachineConnectionValue } from '~/features/tm/store'
import { navigateBack } from './mobile/navBack'
import { consumeShareFileViewer } from './shareStore'
import { shareFileViewUrl } from './shareUrls'

export function useShareFileViewerRoute() {
  const router = useRouter()
  const { shareId } = useLocalSearchParams<{ shareId?: string }>()
  const [pending] = useState(() => consumeShareFileViewer())
  const data = !shareId || pending?.item.id === shareId ? pending : null
  const ids = useMemo(() => shareId && !data ? [shareId] : [], [data, shareId])
  const { items, result } = useSharesByIds(ids)
  const connection = useOptionalTeamMachineConnectionValue()
  const item = data?.item ?? items[0]

  const onBack = useCallback(() => {
    navigateBack(router)
  }, [router])

  useEffect(() => {
    if (!item && (!shareId || result?.type === 'complete')) onBack()
  }, [item, onBack, result?.type, shareId])

  const viewUrl = data ? data.viewUrl : connection && item ? shareFileViewUrl(connection, item) : undefined
  return { item, viewUrl, initialContent: data?.initialContent, onBack, shareId }
}
