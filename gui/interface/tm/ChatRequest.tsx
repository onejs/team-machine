import { useMemo, useState, type ReactNode } from 'react'
import { style } from 'one'
import * as UI from 'one/ui'
import type { ActivityItem } from '~/features/tm/types'
import { isLive, SESSION_STOPPING } from '~/features/tm/sessionView'
import { useTeamMachineCommands, useTeamMachineConnection } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { MessageCircleQuestion, ShieldAlert } from '~/interface/icons/lucide'
import { column, row } from '~/interface/layout'
import { CHROME_FONT_MONO } from '~/interface/skins/skinTokens'
import { ChatNoticeCard, ConnectionNoticeRow, useConnectionNotice } from './ConnectionNotice'
import { useTerminalToggle } from '~/features/session/mainSurfacePref'
import { CHAT_TEXT } from './style'

export type ChatRequest = NonNullable<SessionRow['pending_question']>

export function pendingChatRequest(session: SessionRow): ChatRequest | undefined {
  const request = session.pending_question
  return request && session.awaiting_answer && isLive(session) ? request : undefined
}

// the transcript also carries the request as a question row; the card replaces it
export function withoutRequestRow(rows: ActivityItem[], request: ChatRequest | undefined) {
  if (!request) return rows
  const matching = rows.findLastIndex((item) =>
    item.kind === 'question' && (item.body?.trim() || item.title) === request.prompt
  )
  return matching < 0 ? rows : rows.toSpliced(matching, 1)
}

export function ChatRequestCard({ session, request }: { session: SessionRow; request: ChatRequest }) {
  const { answerSession } = useTeamMachineCommands()
  const { connection } = useTeamMachineConnection()
  const terminal = useTerminalToggle(session)
  const [submission, setSubmission] = useState<{ label: string; failed?: boolean }>()
  const signIn = request.request_id === 'sign-in'
  const lines = request.prompt.trim().split('\n')
  const title = signIn ? 'Sign in required' : (lines[0]?.trim() || 'The agent is asking')
  const detail = signIn
    ? request.prompt.trim().replace(/\s*·\s*/g, ', ')
    : lines.slice(1).join('\n').trim()
  const options = request.options ?? []
  const approval = !!request.approval
  const primary = approval ? Math.max(0, options.findIndex((option) => /^(yes|allow|approve)\b/i.test(option.label))) : -1
  const connected = connection.status === 'live' || connection.status === 'fixture'
  const answerable = connected && session.state !== SESSION_STOPPING && (!submission || !!submission.failed)
  const Icon = approval || signIn ? ShieldAlert : MessageCircleQuestion

  function answer(label: string, index: number) {
    setSubmission({ label })
    Promise.resolve(answerSession(session.id, { label, index, requestId: request.request_id })).catch(() =>
      setSubmission({ label, failed: true })
    )
  }

  const status = signIn
    ? undefined
    : !submission
      ? connected ? undefined : 'You can answer once the machine is back.'
      : submission.failed ? `Couldn’t send “${submission.label}”. Try again.` : `Sending “${submission.label}”…`
  return (
    <div {...card} data-request-id={request.request_id} role="group" aria-label={title}>
      <span {...iconColumn}>
        <Icon size={16} color={approval || signIn ? 'var(--orange10)' : 'var(--color11)'} />
      </span>
      <div {...body}>
        <span {...titleText}>{title}</span>
        {detail ? <span {...(approval ? code : detailText)}>{detail}</span> : null}
        {signIn && terminal && !terminal.shown ? (
          <div {...buttons}>
            <UI.Button {...primaryButton} onClick={terminal.toggle}>
              <span {...primaryButtonText}>Open terminal</span>
            </UI.Button>
          </div>
        ) : options.length ? (
          <div {...(approval ? buttons : choices)}>
            {options.map((option, index) => approval ? (
              <UI.Button
                key={`${option.label}:${index}`}
                {...(index === primary ? primaryButton : button)}
                disabled={!answerable}
                aria-description={option.description}
                onClick={() => answer(option.label, index)}
              >
                <span {...(index === primary ? primaryButtonText : buttonText)}>{option.label}</span>
              </UI.Button>
            ) : (
              <UI.Button
                key={`${option.label}:${index}`}
                {...choice}
                disabled={!answerable}
                onClick={() => answer(option.label, index)}
              >
                <span {...choiceIndex}>{index + 1}</span>
                <span {...choiceText}>
                  <span {...choiceLabel}>{option.label}</span>
                  {option.description ? <span {...detailText}>{option.description}</span> : null}
                </span>
              </UI.Button>
            ))}
          </div>
        ) : null}
        {request.accepts_text ? <span {...detailText}>Or type what to change.</span> : null}
        {status ? <span {...statusText} role="status" style={{ color: submission?.failed ? 'var(--red10)' : undefined }}>{status}</span> : null}
      </div>
    </div>
  )
}

const card = style(row, {
  alignItems: 'flex-start',
  gap: 10,
  padding: '12px 14px 14px 12px',
  pointerEvents: 'auto',
})
const iconColumn = style(column, { width: 20, height: 20, alignItems: 'center', justifyContent: 'center', flexShrink: 0 })
const body = style(column, { flex: 1, minWidth: 0, gap: 10 })
const titleText = style({
  fontSize: CHAT_TEXT.label,
  lineHeight: '20px',
  fontWeight: '600',
  color: 'var(--color12)',
  userSelect: 'text',
})
const detailText = style({
  fontSize: CHAT_TEXT.detail,
  lineHeight: `${CHAT_TEXT.detailLineHeight}px`,
  color: 'var(--color10)',
  whiteSpace: 'pre-wrap',
  userSelect: 'text',
})
const code = style({
  fontFamily: CHROME_FONT_MONO,
  fontSize: CHAT_TEXT.detail,
  lineHeight: `${CHAT_TEXT.detailLineHeight}px`,
  color: 'var(--color12)',
  backgroundColor: 'color-mix(in srgb, var(--color12) 7%, transparent)',
  borderRadius: 8,
  padding: '8px 10px',
  whiteSpace: 'pre-wrap',
  overflowWrap: 'anywhere',
  userSelect: 'text',
})
const buttons = style(row, { flexWrap: 'wrap', gap: 8 })
const button = style(column, {
  minHeight: 32,
  paddingInline: 12,
  paddingBlock: 7,
  alignItems: 'flex-start',
  justifyContent: 'center',
  borderRadius: 8,
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color5)', active: 'var(--color6)' },
})
// the one filled control, drawn like the composer's send disc
const primaryButton = style(button, {
  backgroundColor: { default: 'var(--color12)', hover: 'var(--color11)', active: 'var(--color11)' },
})
const buttonText = style({ fontSize: CHAT_TEXT.label, lineHeight: '18px', fontWeight: '500', color: 'var(--color12)', textAlign: 'left' })
const primaryButtonText = style(buttonText, { color: 'var(--color1)' })
const choices = style(column, { gap: 6 })
const choice = style(row, {
  alignItems: 'flex-start',
  gap: 10,
  padding: '8px 10px',
  borderRadius: 8,
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color5)', active: 'var(--color6)' },
})
const choiceIndex = style({ fontSize: CHAT_TEXT.detail, lineHeight: '20px', color: 'var(--color10)', minWidth: 10 })
const choiceText = style(column, { flex: 1, minWidth: 0, gap: 2 })
const choiceLabel = style({ fontSize: CHAT_TEXT.label, lineHeight: '20px', fontWeight: '500', color: 'var(--color12)' })
const statusText = style({ fontSize: CHAT_TEXT.detail, lineHeight: `${CHAT_TEXT.detailLineHeight}px`, color: 'var(--color10)' })

// what needs the reader above the composer: the machine first, then the agent's request
export function ChatNotices({ session }: { session: SessionRow }) {
  const notice = useConnectionNotice(session)
  const request = pendingChatRequest(session)
  if (!notice && !request) return null
  return <NoticeStack session={session} notice={notice} request={request} />
}

// the notices as a chat feed's tail, after `before`: no tail when there is nothing
// to show, and the same element until something changes, so the feed's end stays put
export function useChatNoticesTail(session: SessionRow | undefined, before?: ReactNode) {
  const notice = useConnectionNotice(session)
  const request = session && pendingChatRequest(session)
  return useMemo(() => {
    const notices = session && (notice || request)
      ? <div {...feedInset}><NoticeStack session={session} notice={notice} request={request} /></div>
      : null
    return before || notices ? <>{before}{notices}</> : undefined
  }, [before, notice, request, session])
}

function NoticeStack({ session, notice, request }: {
  session: SessionRow
  notice: ReturnType<typeof useConnectionNotice>
  request: ChatRequest | undefined
}) {
  return (
    <div {...stack}>
      {notice ? <ChatNoticeCard><ConnectionNoticeRow notice={notice} /></ChatNoticeCard> : null}
      {request ? (
        <ChatNoticeCard key={request.request_id}>
          <ChatRequestCard session={session} request={request} />
        </ChatNoticeCard>
      ) : null}
    </div>
  )
}

const stack = style(column, { gap: 8, pointerEvents: 'none' })
const feedInset = style({ paddingInline: 16, paddingTop: 8 })
