import type { TeamMachineCommands } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { sessionDisplaySlug } from '../workspaceModel'

export type PipCloseReason = {
  id: string
  sessions: string
  recipients: string
  send: (text: string) => Promise<void>
}

type PendingSessionClose = { row: SessionRow; closed: Promise<boolean> }

export function sessionCloseReasonAction(
  closes: readonly PendingSessionClose[],
  sessions: readonly SessionRow[],
  openCloseReason: (reason: PipCloseReason) => void,
  sendMessage: TeamMachineCommands['sendMessageToSession'],
  keepUndo = false,
) {
  const closingIds = new Set(closes.map(({ row }) => row.id))
  const byParent = new Map<string, PendingSessionClose[]>()
  for (const close of closes) {
    const parent = close.row.parent_id
    if (!parent || closingIds.has(parent)) continue
    const children = byParent.get(parent) ?? []
    children.push(close)
    byParent.set(parent, children)
  }
  if (!byParent.size) return undefined

  const id = `close-reason:${Date.now()}:${[...closingIds].join(',')}`
  const sentTo = new Set<string>()
  return {
    label: 'Reason',
    dismissOnPress: !keepUndo,
    onPress: () => openCloseReason({
      id,
      sessions: [...byParent.values()].flat().map(({ row }) => sessionDisplaySlug(row)).join(', '),
      recipients: [...byParent.keys()].map((parent) => {
        const row = sessions.find((session) => session.id === parent)
        return row ? sessionDisplaySlug(row) : parent
      }).join(', '),
      send: async (text: string) => {
        let anyClosed = false
        for (const [parent, children] of byParent) {
          const outcomes = await Promise.all(children.map(({ closed }) => closed))
          const ended = children.filter((_, index) => outcomes[index]).map(({ row }) => sessionDisplaySlug(row))
          if (!ended.length) continue
          anyClosed = true
          if (sentTo.has(parent)) continue
          await sendMessage(parent, `I closed ${ended.join(', ')}. ${text}`, undefined, {
            hold: { until: 'next_wake' },
            confirmDelivery: true,
          })
          sentTo.add(parent)
        }
        if (!anyClosed) throw new Error('Session close was canceled or failed')
      },
    }),
  }
}
