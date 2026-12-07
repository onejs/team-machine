import { One } from 'one'
import { useCallback, useMemo } from 'react'
import { Alert } from '~/interface/platform/alert'
import { pipPressOrigin, type PipPressEvent } from '~/interface/tm/floatingPipStack'
import { siteProxyUrl } from '~/features/tm/sites'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { useSession } from '~/features/session/useSession'
import { useUrlShares } from '~/features/share/useShare'
import { useSites } from '~/features/site/useSite'
import { useLocalServers, useWorktrees } from '~/features/workspace/useWorkspace'
import { useSiteCard } from '~/interface/tm/SiteCard'
import { useFloatingPip } from '~/interface/tm/FloatingPip'
import { resolveSessionPreviewTarget } from './sessionPreviewTarget'

// preview the selected item in the current deck.
export function useSessionPreview(sessionId: string) {
  const connection = useTeamMachineConnectionValue()
  const { session } = useSession(sessionId)
  const worktrees = useWorktrees()
  const localServers = useLocalServers()
  const shares = useUrlShares()
  const { sites } = useSites()
  const siteCard = useSiteCard()
  const pip = useFloatingPip()

  const previewTarget = useMemo(
    () =>
      resolveSessionPreviewTarget({
        sessionId,
        session,
        worktrees: worktrees.rows,
        localServers: localServers.rows,
        shares,
        sites,
      }),
    [localServers.rows, session, sessionId, shares, sites, worktrees.rows]
  )

  const openPreview = useCallback((event?: PipPressEvent) => {
    if (!previewTarget) {
      Alert.alert('No preview found', 'Ask the agent to run `tm share http://localhost:<port>` from this session.')
      return
    }
    One.Haptics.selection()
    const origin = pipPressOrigin(event)
    if (previewTarget.kind === 'site') {
      siteCard.open(previewTarget.site, {
        proxyUrl: siteProxyUrl(connection, previewTarget.site),
        origin,
      })
      return
    }
    pip.openShare(previewTarget.share, { origin })
  }, [connection, pip, previewTarget, siteCard])

  return { previewTarget, openPreview }
}
