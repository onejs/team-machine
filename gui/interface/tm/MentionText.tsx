import { Fragment, memo, useMemo, type ReactNode } from 'react'
import { style } from 'one'
import * as UI from 'one/ui'
import { useSessionMentionRows } from '~/features/tm/store'
import { row } from '~/interface/layout'
import { mentionLink } from './mentionLinkStyle'
import { openSessionMention } from './openSessionMention'
import { findMentions, linkifyMentions } from './sessionMentions'
import { SessionMarks, type SessionMarksSession } from './SessionModelChip'

export function useMentionMarkdown(text: string) {
  const rows = useSessionMentionRows(text.includes('@'))
  return useMemo(() => rows ? linkifyMentions(text, rows) : text, [rows, text])
}

const mentionButton = style(row, {
  alignItems: 'center',
  gap: 4,
  flexShrink: 1,
  minWidth: 0,
  opacity: { default: 1, active: 0.55 },
})
const mentionMarks = style({ alignSelf: 'center', flexShrink: 0 })

// every inline agent mention: @slug opening that agent's chat. `marks` follows it
// with the agent's account and model mark; collapsed activity rows always pass it.
// `inline` keeps it a run of the surrounding paragraph's text.
export const SessionMention = memo(function SessionMention({
  id,
  label,
  marks,
  inline = false,
  labelStyle = mentionLink,
  children,
}: {
  id: string
  label: string
  marks?: SessionMarksSession
  inline?: boolean
  labelStyle?: ReturnType<typeof style>
  children?: ReactNode
}) {
  if (inline) {
    return (
      <span
        {...labelStyle}
        role="link"
        onClick={(event) => {
          event.stopPropagation()
          openSessionMention(id)
        }}
      >
        {children ?? label}
      </span>
    )
  }
  return (
    <UI.Button
      {...mentionButton}
      nativeButton={false}
      render={<span />}
      role="link"
      aria-label={`Open ${label}`}
      onClick={(event) => {
        event.stopPropagation()
        openSessionMention(id)
      }}
    >
      <span {...labelStyle} aria-hidden="true">{children ?? label}</span>
      {marks ? <span {...mentionMarks} aria-hidden="true"><SessionMarks session={marks} scale={1.15} /></span> : null}
    </UI.Button>
  )
})

export const MentionText = memo(function MentionText({
  text,
  formatSegment,
}: {
  text: string
  formatSegment?: (segment: string) => string
}) {
  const rows = useSessionMentionRows(text.includes('@'))
  const mentions = useMemo(() => rows ? findMentions(text, rows) : [], [rows, text])
  const format = formatSegment ?? ((segment: string) => segment)
  if (!mentions.length) return format(text)
  const nodes = []
  let offset = 0
  for (const { start, end, id } of mentions) {
    const before = text.slice(offset, start)
    offset = end
    nodes.push(
      <Fragment key={start}>
        {format(before)}
        <SessionMention inline id={id} label={text.slice(start, end)}>{format(text.slice(start, end))}</SessionMention>
      </Fragment>
    )
  }
  return (
    <>
      {nodes}
      {format(text.slice(offset))}
    </>
  )
})
