import { style } from 'one'
import { useLayoutEffect } from 'react'
import { useSession } from '~/features/session/useSession'
import { isLive } from '~/features/tm/sessionView'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { column, fill, textSize } from '~/interface/layout'
import { useTerminalByteStream } from '../../mobile/useTerminalConnection'

export const terminalPane = style(column, fill, { position: 'relative', minHeight: 0 })

const terminalNotice = style(textSize[3], {
  position: 'absolute',
  top: 'var(--c-space-2)',
  right: 'var(--c-space-3)',
  zIndex: 1,
})

type Notice = { text: string; color: string } | null

// the session byte stream, input gate and status notice the web and Linux panes
// share; each platform paints the terminal and reads its input itself
export function useWorkspaceTerminal({
  sessionId,
  mounted,
  viewport,
  onFrame,
}: {
  sessionId?: string
  mounted: boolean
  viewport: { cols: number; rows: number } | null
  onFrame: (base64: string) => void
}) {
  const connection = useTeamMachineConnectionValue()
  const { session, result } = useSession(sessionId)
  const { status, error, sendInputBase64, sendResize } = useTerminalByteStream({
    baseUrl: connection.url,
    token: connection.token,
    machineId: session?.machine_id,
    sessionId: sessionId ?? null,
    enabled: !!session && mounted,
    viewportReady: !!viewport,
    cols: viewport?.cols,
    rows: viewport?.rows,
    onFrame,
  })

  useLayoutEffect(() => {
    if (viewport) sendResize(viewport.cols, viewport.rows)
  }, [viewport, sendResize])

  const notice: Notice =
    status === 'error'
      ? { text: error, color: 'var(--red10)' }
      : status === 'connecting'
        ? {
            text: sessionId && (session || result.type !== 'complete') ? 'Connecting…' : 'Session unavailable',
            color: 'var(--color10)',
          }
        : null
  return { canInput: status === 'live' && !!session && isLive(session), sendInputBase64, notice }
}

export function TerminalNotice({ notice }: { notice: Notice }) {
  if (!notice) return null
  return (
    <span {...terminalNotice} style={{ color: notice.color }}>
      {notice.text}
    </span>
  )
}
