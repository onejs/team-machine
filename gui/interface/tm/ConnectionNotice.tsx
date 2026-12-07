import { useEffect, useState, type ReactNode } from 'react'
import { style, useRouter } from 'one'
import * as UI from 'one/ui'
import { mountedCloudZeroConnection } from '~/features/tm/cloud/cloudZeroTarget'
import { nowMs } from '~/features/tm/now'
import { IS_MACOS } from '~/features/tm/platform'
import { providerLabel } from '~/features/tm/providerLabel'
import { useTeamMachineConnection, useTeamMachineMachineRowsSelector } from '~/features/tm/store'
import { lastSyncAt } from '~/features/tm/zero/syncHistory'
import { useZeroConnectionState } from '~/features/tm/zeroClient'
import { zeroServerUrl } from '~/features/tm/zeroClientHelpers'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { Clock, TriangleAlert, WifiOff } from '~/interface/icons/lucide'
import { column, row } from '~/interface/layout'
import { CHAT_TEXT, composerPillShadow, composerSurface, useShadowScheme } from './style'
import { timeAgo } from './textUtils'
import { WorkspaceGlass } from '~/ui/WorkspaceGlass'

// a reconnect that settles this fast is not worth a notice
const GRACE_MS = 2500
const NOTICE_RADIUS = 18

type NoticeAction = { label: string; onPress(): void }
type NoticeKind = 'offline' | 'warning' | 'limit'
export type ConnectionNoticeModel = { title: string; detail?: string; kind: NoticeKind; action?: NoticeAction }

export function useConnectionNotice(session?: SessionRow): ConnectionNoticeModel | null {
  const { connection, reconnect } = useTeamMachineConnection()
  const router = useRouter()
  const zeroState = useZeroConnectionState()
  const machineId = session?.machine_id
  const machine = useTeamMachineMachineRowsSelector(
    (rows) => rows.find((row) => machineId ? row.machine_id === machineId : row.role === 'self'),
  )
  const name = machine?.label || 'your machine'
  // demo data has no connection of its own, only machines that are up or down
  const real = connection.status !== 'fixture'
  const auth = real && (connection.failedStep === 'daemon-auth' || (!connection.failedStep && zeroState.name === 'needs-auth'))
  const setup = real && (connection.failedStep === 'app' || connection.status === 'disconnected')
  // the daemon poll stays quiet while sync is up, so sync falling back to connecting is the first sign of a lost daemon
  const syncReconnecting = real && connection.status === 'live' && zeroState.name === 'connecting'
  const reconnecting = (real && connection.status === 'connecting' && !auth) || syncReconnecting
  const unreachable = real && connection.status === 'error' && !auth && !setup
  const machineDown = machine?.online === false
  const syncStopped = real && zeroState.name === 'error'
  const providerStopped = session?.state === 'errored'
  const limitWedged = session?.state === 'limit_wedged'
  const urgent = auth || setup || providerStopped || limitWedged
  const transient = reconnecting || unreachable || machineDown || syncStopped
  const shown = useAfter(transient && !urgent, GRACE_MS) || urgent
  useTicking(shown, 30_000)
  if (!shown) return null

  const lastSync = lastSyncAt(mountedCloudZeroConnection()?.origin ?? zeroServerUrl(connection.url))
  const synced = lastSync ? timeAgo(lastSync) : undefined
  const openSettings = { label: 'Open settings', onPress: () => void router.push('/settings') }
  const retry = { label: 'Reconnect', onPress: reconnect }
  if (setup) return { title: 'Connect a machine', detail: 'Chats appear once Team Machine reaches a running machine.', kind: 'offline', action: openSettings }
  if (auth) return { title: `Sign in to ${name} again`, detail: 'New messages and sends resume after sign-in.', kind: 'offline', action: openSettings }
  if (reconnecting) return { title: `Reconnecting to ${name}…`, detail: synced && `Last synced ${synced}`, kind: 'offline', action: syncReconnecting ? { label: 'Retry now', onPress: reconnect } : undefined }
  const viewMachine = machineId
    ? { label: 'View machine', onPress: () => void router.push({ pathname: '/machine/[id]', params: { id: machineId } }) }
    : undefined
  if (unreachable && !machine) {
    return { title: 'Can’t reach your machine', detail: 'Check that Team Machine is running on it, then reconnect.', kind: 'offline', action: retry }
  }
  if (unreachable) {
    return {
      title: `${name} is offline`,
      detail: synced ? `Showing what synced ${synced}. Messages send when it’s back.` : 'Messages send when it’s back.',
      kind: 'offline',
      action: retry,
    }
  }
  if (machineDown) {
    const seen = machine.last_seen_ms ? timeAgo(machine.last_seen_ms) : undefined
    return { title: `${name} is offline`, detail: seen && `Last seen ${seen}`, kind: 'offline', action: viewMachine }
  }
  if (syncStopped) return { title: `Sync with ${name} stopped`, detail: synced && `Last synced ${synced}`, kind: 'offline', action: retry }
  const agent = session?.harness ? providerLabel(session.harness) : 'The agent'
  if (limitWedged) {
    const account = session?.launch_account?.name?.trim()
    return {
      title: `${agent} hit its usage limit`,
      detail: account
        ? `Account ${account} is out of quota. Switch accounts or wait for reset.`
        : 'Waiting for quota reset or a handoff to another account.',
      kind: 'limit',
      action: { label: 'View accounts', onPress: () => void router.push('/dashboard') },
    }
  }
  return {
    title: `${agent} stopped with an error`,
    detail: `${name} is still online.`,
    kind: 'warning',
    action: viewMachine,
  }
}

// stacked puts the action under the text, for a narrow column such as the chat list
export function ConnectionNoticeRow({ notice, stacked = false }: { notice: ConnectionNoticeModel; stacked?: boolean }) {
  const Icon = notice.kind === 'offline' ? WifiOff : notice.kind === 'limit' ? Clock : TriangleAlert
  const iconColor = notice.kind === 'limit' ? 'var(--red10)' : 'var(--orange10)'
  const action = notice.action ? (
    <UI.Button {...noticeButton} style={stacked ? { alignSelf: 'flex-start', marginTop: 8 } : undefined} onClick={notice.action.onPress}>
      <span {...noticeButtonText}>{notice.action.label}</span>
    </UI.Button>
  ) : null
  return (
    <div {...noticeRow} role="status" style={stacked ? { alignItems: 'flex-start' } : undefined}>
      <span {...iconColumn}><Icon size={16} color={iconColor} /></span>
      <div {...noticeText}>
        <span {...noticeTitle}>{notice.title}</span>
        {notice.detail ? <span {...noticeDetail}>{notice.detail}</span> : null}
        {stacked ? action : null}
      </div>
      {stacked ? null : action}
    </div>
  )
}

// the frosted card that sits above a composer, shared by connection notices and agent requests
export function ChatNoticeCard({ children }: { children: ReactNode }) {
  const scheme = useShadowScheme()
  return (
    <WorkspaceGlass radius={NOTICE_RADIUS}>
      <div {...noticeCard} style={IS_MACOS ? undefined : { backgroundColor: composerSurface(scheme), boxShadow: composerPillShadow(scheme), backdropFilter: 'blur(20px) saturate(1.8)' }}>
        {children}
      </div>
    </WorkspaceGlass>
  )
}

function useAfter(active: boolean, ms: number) {
  const [elapsed, setElapsed] = useState(false)
  useEffect(() => {
    setElapsed(false)
    if (!active) return
    const timer = setTimeout(() => setElapsed(true), ms)
    return () => clearTimeout(timer)
  }, [active, ms])
  return active && elapsed
}

// keeps "synced 3m ago" true while the notice is up
function useTicking(active: boolean, ms: number) {
  const [, setNow] = useState(nowMs)
  useEffect(() => {
    if (!active) return
    const timer = setInterval(() => setNow(nowMs()), ms)
    return () => clearInterval(timer)
  }, [active, ms])
}

const noticeCard = style(column, {
  borderRadius: NOTICE_RADIUS,
  overflow: 'hidden',
  pointerEvents: 'auto',
})
const noticeRow = style(row, { alignItems: 'center', gap: 10, padding: '10px 10px 10px 12px', minHeight: 52 })
const iconColumn = style(column, { width: 20, height: 20, alignItems: 'center', justifyContent: 'center', flexShrink: 0 })
const noticeText = style(column, { flex: 1, minWidth: 0, gap: 1 })
const noticeTitle = style({ fontSize: CHAT_TEXT.label, lineHeight: '20px', fontWeight: '600', color: 'var(--color12)' })
const noticeDetail = style({ fontSize: CHAT_TEXT.detail, lineHeight: `${CHAT_TEXT.detailLineHeight}px`, color: 'var(--color10)' })
const noticeButton = style(column, {
  minHeight: 32,
  paddingInline: 12,
  justifyContent: 'center',
  borderRadius: 10,
  flexShrink: 0,
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color5)', active: 'var(--color6)' },
})
const noticeButtonText = style({ fontSize: CHAT_TEXT.label, lineHeight: '18px', fontWeight: '500', color: 'var(--color12)' })
