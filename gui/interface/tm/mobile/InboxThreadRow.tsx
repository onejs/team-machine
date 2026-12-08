import { One, style } from 'one'
import * as UI from 'one/ui'
import {
  Check,
  FileText,
  MessageCircleQuestion,
  Package,
  TriangleAlert,
  VolumeX,
} from '~/interface/icons/lucide'
import { memo, useCallback, useEffect, useRef, useState } from 'react'
import type { InboxThread } from '~/features/tm/inbox/inboxModel'
import type { InboxItemRow } from '~/features/tm/zeroSchema'
import { answerSecretRequest, secretRequestChoices } from '~/features/tm/secrets/secretRequest'
import { Glass } from '~/ui/Glass'
import { hideFeedback, showFeedback } from '~/interface/platform/toastFeedback'
import { repoThemeName } from '../repoTheme'
import { relativeTime } from '../textUtils'
import { column, fill, lines, row, singleLine, textSize } from '~/interface/layout'
import { IS_MOBILE } from '~/features/tm/platform'

const inboxThreadRowBase = style(column, { width: '100%' })
const inboxThreadRow = style(inboxThreadRowBase, {
  opacity: { default: 1, active: 0.6 },
})

const threadContent = style(row, { alignItems: 'flex-start', gap: 10, padding: '11px 16px' })

const inboxThreadRowBox = style(column, {
  width: 8,
  height: 8,
  borderRadius: 999,
  backgroundColor: 'var(--color9)',
  marginTop: 6,
})

const inboxThreadRowColumn = style(column, fill, { minWidth: 0, gap: 2 })

const threadHeading = style(row, { alignItems: 'center', gap: 6, minWidth: 0 })

const inboxThreadRowText = style(textSize[4], fill, singleLine, { letterSpacing: -0.3 })

const threadMachine = style(textSize[1], singleLine, { color: 'var(--color9)' })

const threadLatestTitle = style(textSize[3], lines[2], fill, { color: 'var(--color11)', letterSpacing: -0.2 })

const threadTimestamp = style(textSize[1], { color: 'var(--color9)', fontVariant: 'tabular-nums' })

const threadLatest = style(row, { alignItems: 'flex-start', gap: 5, minWidth: 0 })
// marks beside a wrapping line sit on its first line, not the block's middle
const firstLine = style(row, { height: 'var(--f-lineHeight-3)', alignItems: 'center', flexShrink: 0 })

const threadAnswerText = style(textSize[3], singleLine, fill, { color: 'var(--color9)', letterSpacing: -0.2 })

// a phone stacks full-width choices for the thumb; a pointer gets a row of buttons sized to their words
const inboxQuestionOptionsColumn = IS_MOBILE
  ? style(column, { gap: 'var(--c-space-2)', marginTop: 'var(--c-space-2)' })
  : style(row, { flexWrap: 'wrap', gap: 'var(--c-space-2)', marginTop: 'var(--c-space-2)' })

// a glass capsule: the material is a layer under the label
const answer = style(row, {
  position: 'relative',
  zIndex: 0,
  alignItems: 'center',
  justifyContent: 'center',
  gap: 'var(--c-space-2)',
  minHeight: IS_MOBILE ? 44 : 30,
  padding: IS_MOBILE ? 'var(--c-space-2) var(--c-space-4)' : '5px 14px',
  borderRadius: 9999,
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'transparent',
  backgroundColor: 'transparent',
  userSelect: 'none',
  opacity: { default: 1, active: 0.7, disabled: 0.45 },
})
const answerSelected = style(answer, { backgroundColor: 'var(--color4)', borderColor: 'var(--color8)' })
const answerFailed = style(answerSelected, { borderColor: 'var(--red8)' })
const glassLayer = { position: 'absolute', top: 0, right: 0, bottom: 0, left: 0, zIndex: -1 } as const
const answerLabel = style(lines[3], {
  fontFamily: 'var(--f-family)',
  fontSize: IS_MOBILE ? 17 : 13,
  lineHeight: IS_MOBILE ? '22px' : '18px',
  fontWeight: IS_MOBILE ? '700' : '500',
  color: 'var(--color12)',
  textAlign: 'center',
  userSelect: 'none',
})
const answerLabelFill = style(answerLabel, fill)

const countPillBox = style(column, {
  padding: '1px 7px',
  borderRadius: 999,
  backgroundColor: 'var(--color3)',
})

const countPillText = style(textSize[1], {
  color: 'var(--color9)',
  fontWeight: '800',
  fontVariant: 'tabular-nums',
})

// One thread in the inbox list. Two lines, condensed, matching the overview's
// row rhythm — plus a third line that only questions get.
//
// The design decision worth keeping: an unanswered question is not mail, it is
// a blocked agent. It renders its options as inline pills so answering costs
// one tap from the list, with no navigation and no composer. That interaction
// is why the inbox is worth opening rather than another list to scroll, and it
// is why `groupIntoThreads` sorts blocked threads above everything else.

const KIND_ICON = {
  question: MessageCircleQuestion,
  alert: TriangleAlert,
  update: FileText,
  share: Package,
} as const

function kindIcon(kind: string) {
  return KIND_ICON[kind as keyof typeof KIND_ICON] ?? FileText
}

export const InboxThreadRow = memo(function InboxThreadRow({
  thread,
  colorSlot,
  machineLabel,
  onOpen,
  onAnswer,
  listHandlesSelection = false,
}: {
  thread: InboxThread
  colorSlot?: number
  machineLabel?: string
  onOpen: (threadKey: string) => void
  onAnswer: AnswerOptionFn
  listHandlesSelection?: boolean
}) {
  const handlePress = useCallback(() => onOpen(thread.threadKey), [onOpen, thread.threadKey])
  const unread = thread.unread > 0
  const KindIcon = kindIcon(thread.latestKind)
  const blocking = thread.items.find(
    (item) => item.kind === 'question' && item.answered_at_ms == null
  )
  const latest = thread.items[thread.items.length - 1]
  const answered = latest?.kind === 'question' ? latest.answer : null

  const body = (
      <div {...threadContent}>
        {/* the dot carries two facts at once: its presence is unread, its
            color is the lane. one glance answers both. */}
        <div {...inboxThreadRowBox} data-theme={repoThemeName(colorSlot)} style={{ opacity: unread ? 1 : 0 }} />

        <div {...inboxThreadRowColumn}>
          <div {...threadHeading}>
            <span
              {...inboxThreadRowText}
              style={{ fontWeight: unread ? '800' : '600', color: unread ? 'var(--color12)' : 'var(--color11)' }}
            >
              {thread.title}
            </span>
            {thread.muted ? <VolumeX size={12} color="color9" /> : null}
            {machineLabel ? (
              <span {...threadMachine}>
                {machineLabel}
              </span>
            ) : null}
            <span {...threadTimestamp}>
              {relativeTime(thread.lastActivityMs)}
            </span>
          </div>

          <div {...threadLatest}>
            <div {...firstLine}><KindIcon size={13} color={alertTint(thread)} /></div>
            <span {...threadLatestTitle}>
              {thread.latestTitle}
            </span>
            {thread.unread > 0 || (latest?.repeat_count ?? 0) > 0 ? (
              <div {...firstLine} style={{ gap: 5 }}>
                <RepeatCount items={thread.items} />
                <CountPill count={thread.unread} />
              </div>
            ) : null}
          </div>

          {answered ? (
            <div {...threadLatest}>
              <div {...firstLine}><Check size={13} color="color9" /></div>
              <span {...threadAnswerText}>{answered}</span>
            </div>
          ) : null}

          {blocking ? <InboxQuestionOptions key={blocking.item_id} item={blocking} onAnswer={onAnswer} /> : null}
        </div>
      </div>
  )

  if (listHandlesSelection) {
    return (
      <div
        {...inboxThreadRowBase}
        data-testid={`inbox-thread:${thread.threadKey}`}
        aria-label={`${thread.title}, ${thread.unread} unread, latest: ${thread.latestTitle}`}
      >
        {body}
      </div>
    )
  }

  return (
    <UI.Button
      {...inboxThreadRow}
      data-testid={`inbox-thread:${thread.threadKey}`}
      aria-label={`${thread.title}, ${thread.unread} unread, latest: ${thread.latestTitle}`}
      onClick={handlePress}
    >
      {body}
    </UI.Button>
  )
})

// `x14` is the honest render of a collapsed run, and it is also the number an
// escalation rule watches — so the row shows why a rule will fire before it
// fires.
const RepeatCount = memo(function RepeatCount({ items }: { items: InboxItemRow[] }) {
  const latest = items[items.length - 1]
  if (!latest || latest.repeat_count <= 0) return null
  return (
    <span {...threadTimestamp}>
      {`x${latest.repeat_count + 1}`}
    </span>
  )
})

// what answering one option reports. false (or a promise resolving false)
// means the daemon did not take the answer, so the pill offers a retry.
// void keeps fire-and-forget call sites compiling and reads as sent.
export type AnswerOptionResult = boolean | Promise<boolean> | void
export type AnswerOptionFn = (itemId: string, optionIndex: number) => AnswerOptionResult

export type AnswerOptionPhase = 'sent' | 'failed'

// one ask's option-press state, shared by every surface that answers an inbox
// question (inbox row, thread pills, pip flag card, desktop rail). the tap
// fires the lightest haptic and marks the choice at once (the mutator writes
// the answer optimistically); the small bottom toast says it is sending, and a
// failure turns it into a retry. a ref mirrors the busy flag so a second tap in
// the same tick cannot double-send.
export function useInboxAnswer(itemId: string, onAnswer: AnswerOptionFn) {
  const [selection, setSelection] = useState<{ index: number; phase: AnswerOptionPhase } | null>(null)
  const busyRef = useRef(false)
  useEffect(() => {
    busyRef.current = false
    setSelection(null)
  }, [itemId])
  const press = useCallback(function send(index: number) {
    if (busyRef.current) return
    busyRef.current = true
    setSelection({ index, phase: 'sent' })
    showFeedback('Sending answer', { durationMs: 30_000 })
    // feedback must never gate the send: if the haptics module throws on a
    // runtime without it, the answer still goes out.
    try {
      void One.Haptics.impact('soft')
    } catch {
      // no haptics on this runtime; the selected state above still reads.
    }
    const fail = () => {
      busyRef.current = false
      setSelection({ index, phase: 'failed' })
      showFeedback('Answer not sent', { durationMs: 6000, action: { label: 'Retry', onPress: () => send(index) } })
    }
    let result: AnswerOptionResult
    try {
      result = onAnswer(itemId, index)
    } catch {
      fail()
      return
    }
    Promise.resolve(result).then((ok) => (ok === false ? fail() : hideFeedback()), fail)
  }, [itemId, onAnswer])
  return { selection, press }
}

// a question's choices: the app's standard glass button, one per line, the
// full width, so each choice reads as a whole sentence and is one easy target.
export const InboxQuestionOptions = memo(function InboxQuestionOptions({
  item,
  onAnswer,
  fillLabel = false,
}: {
  item: InboxItemRow
  onAnswer: AnswerOptionFn
  fillLabel?: boolean
}) {
  const secret = !!item.payload?.secret_request
  const options = secret ? secretRequestChoices(item) : (item.payload?.options ?? [])
  const { selection, press } = useInboxAnswer(
    item.item_id,
    secret ? (_id, index) => answerSecretRequest(item, index) : onAnswer
  )
  if (options.length === 0) return null
  const settled = selection?.phase === 'sent'
  return (
    <div {...inboxQuestionOptionsColumn}>
      {options.map((option, index) => {
        const selected = selection?.index === index
        const failed = selected && selection?.phase === 'failed'
        return (
          <QuestionOption
            key={`${index}:${option.label}`}
            itemId={item.item_id}
            label={option.label}
            fillLabel={fillLabel}
            index={index}
            selected={!!selected}
            disabled={settled && !selected}
            sent={selected && selection?.phase === 'sent'}
            failed={!!failed}
            onPress={() => press(index)}
          />
        )
      })}
    </div>
  )
})

const QuestionOption = memo(function QuestionOption({
  itemId,
  label,
  fillLabel,
  index,
  selected,
  disabled,
  sent,
  failed,
  onPress,
}: {
  itemId: string
  label: string
  fillLabel: boolean
  index: number
  selected: boolean
  disabled: boolean
  sent: boolean
  failed: boolean
  onPress: () => void
}) {
  return (
    <UI.Button
      {...(failed ? answerFailed : selected ? answerSelected : answer)}
      data-testid={`inbox-answer:${itemId}:${index}`}
      aria-label={
        failed
          ? `Answer failed, tap to retry: ${label}`
          : sent
              ? `Answer sent: ${label}`
              : `Answer ${label}`
      }
      onClick={(event) => {
        event.stopPropagation()
        onPress()
      }}
      disabled={disabled}
    >
      <Glass radius={9999} style={glassLayer} />
      {/* a choice is a sentence: it wraps instead of truncating. */}
      <span {...(fillLabel ? answerLabelFill : answerLabel)}>{label}</span>
    </UI.Button>
  )
})

// An alert is tinted only when the SENDER said it was strong. A severity hint
// never decides whether the user is notified — that is the reader's policy —
// but it is honest information about what the sender saw, so the row shows it.
function alertTint(thread: InboxThread) {
  const latest = thread.items[thread.items.length - 1]
  if (latest?.kind === 'alert' && latest.severity === 'strong') return 'red10'
  if (thread.blockingQuestions > 0) return 'color12'
  return 'color9'
}

// A count the user should act on reads as a badge, not a number in a sentence.
// Same treatment RecentSharesRow already gives its count, because it is the
// same idea.
const CountPill = memo(function CountPill({ count }: { count: number }) {
  if (count <= 0) return null
  return (
    <div {...countPillBox}>
      <span {...countPillText}>
        {count}
      </span>
    </div>
  )
})
