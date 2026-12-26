import { style } from 'one'
import { lazy, Suspense, useCallback, useMemo } from 'react'
import { useSessionActivity, useTeamMachineRosterSession, useTeamMachineSessionsSelector } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { FileText, Terminal } from '~/interface/icons/lucide'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { openFeedEventDetail } from '../../mobile/feedEventDetail'
import { openSessionTerminal } from '../../mobile/next/openSessionTerminal'
import { liveChildrenForSession, sameLiveChildren, useChatAttachments, type ChatBoardTarget } from '../../mobile/RecentSharesRow'
import { useChatRunning } from '../../mobile/useChatRunning'
import { formatStatusDuration } from '../../overviewModel'
import { SessionMarks } from '../../SessionModelChip'
import { SharePreviewCard } from '../../SharePreviewCard'
import { SIDEBAR_ICON_COLOR, SIDEBAR_TEXT_INSET, SidebarRow, SidebarSectionLabel } from '../../sidebarParts'
import { useNowTick } from '../../useNowTick'
import { closeSideSplit, openInSideSplit, openShareInSideSplit } from '../splitState'

// the Tasks view reaches the workspace sections, which load this split
const TasksTab = lazy(() => import('~/screens/tabs/TasksTab').then((module) => ({ default: module.TasksTab })))

export const CHAT_BOARD_TITLES: Record<ChatBoardTarget, string> = {
  tasks: 'Tasks',
  family: 'Agents',
  attachments: 'Shares',
  activity: 'Running',
}

const cards = style(column, fill, { overflowY: 'auto', paddingInline: 16, paddingBottom: 16, gap: 8 })
const list = style(column, fill, { overflowY: 'auto', paddingBottom: 16 })
const waitRow = style(row, { minHeight: 27, flexShrink: 0, alignItems: 'center', gap: 12, paddingInline: SIDEBAR_TEXT_INSET })
const waitLabel = style(textSize[3], fill, singleLine, { minWidth: 0, fontSize: 13, lineHeight: '17px', color: 'var(--color12)' })
const waitTime = style(textSize[1], { flexShrink: 0, color: 'var(--color10)' })
const emptyNote = style(textSize[3], { paddingInline: SIDEBAR_TEXT_INSET, paddingTop: 8, color: 'var(--color10)' })

function AgentRow({ id, label }: { id: string; label: string }) {
  const session = useTeamMachineRosterSession(id)
  return (
    <SidebarRow
      label={session?.slug || label}
      subtitle={session?.latest_summary_headline ?? undefined}
      trailing={session ? <SessionMarks session={session} logoOnly /> : null}
      onPress={() => openInSideSplit({ kind: 'chat', sessionId: id })}
    />
  )
}

function AgentsBoard({ sessionId }: { sessionId: string }) {
  const selectChildren = useCallback(
    (sessions: { readonly rows: readonly SessionRow[] }) => liveChildrenForSession(sessions.rows, sessionId),
    [sessionId],
  )
  const { agents } = useTeamMachineSessionsSelector(selectChildren, sameLiveChildren)
  return (
    <div {...list}>
      {agents.length ? agents.map((agent) => <AgentRow key={agent.id} id={agent.id} label={agent.label} />) : (
        <span {...emptyNote}>No agents running for this chat.</span>
      )}
    </div>
  )
}

function SharesBoard({ sessionId }: { sessionId: string }) {
  const activity = useSessionActivity(sessionId)
  const transcriptShares = useMemo(() => (activity ?? []).flatMap((item) => (item.share ? [item.share] : [])), [activity])
  const shares = useChatAttachments(sessionId, transcriptShares)
  if (!shares.length) return <div {...list}><span {...emptyNote}>Nothing shared in this chat yet.</span></div>
  return (
    <div {...cards}>
      {shares.map((item) => <SharePreviewCard key={item.id} item={item} onOpen={() => openShareInSideSplit(item)} />)}
    </div>
  )
}

function RunningBoard({ sessionId }: { sessionId: string }) {
  const { live, activeTools, jobs, waits } = useChatRunning(sessionId, true)
  const now = useNowTick(30_000, waits.length > 0)
  if (!activeTools.length && !jobs.length && !waits.length) {
    return <div {...list}><span {...emptyNote}>{live ? 'Nothing running besides the chat.' : 'This chat is not running.'}</span></div>
  }
  return (
    <div {...list}>
      {activeTools.length ? <SidebarSectionLabel title="Commands" /> : null}
      {activeTools.map((tool) => (
        <SidebarRow
          key={tool.id}
          icon={tool.filePath ? <FileText size={15} color={SIDEBAR_ICON_COLOR} /> : <Terminal size={15} color={SIDEBAR_ICON_COLOR} />}
          label={tool.label}
          onPress={() => openFeedEventDetail({
            kind: tool.filePath ? 'file' : 'command',
            title: tool.label,
            command: tool.command,
            status: tool.status,
            statusDetail: tool.statusDetail,
            sessionId,
            callId: tool.callId,
            filePath: tool.filePath,
          })}
        />
      ))}
      {jobs.length ? <SidebarSectionLabel title="Shell jobs" /> : null}
      {jobs.map((job) => (
        <SidebarRow key={job.id} icon={<Terminal size={15} color={SIDEBAR_ICON_COLOR} />} label={job.label} onPress={() => openSessionTerminal(job.id)} />
      ))}
      {waits.length ? <SidebarSectionLabel title="Waiting on" /> : null}
      {waits.map((wait) => (
        <div key={wait.id} {...waitRow}>
          <span {...waitLabel}>{wait.label}</span>
          <span {...waitTime}>{formatStatusDuration(wait.started_at_ms, now)}</span>
        </div>
      ))}
    </div>
  )
}

// what the main chat's composer chips open beside it
export function ChatBoardPane({ board, sessionId }: { board: ChatBoardTarget; sessionId: string }) {
  if (board === 'family') return <AgentsBoard sessionId={sessionId} />
  if (board === 'attachments') return <SharesBoard sessionId={sessionId} />
  if (board === 'activity') return <RunningBoard sessionId={sessionId} />
  return (
    <Suspense fallback={null}>
      <TasksTab
        wide={false}
        sessionId={sessionId}
        titled={false}
        onOpenSession={(id) => (id === sessionId ? closeSideSplit() : openInSideSplit({ kind: 'chat', sessionId: id }))}
      />
    </Suspense>
  )
}
