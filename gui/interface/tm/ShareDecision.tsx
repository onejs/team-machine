import { useCallback, type ReactNode } from 'react'
import { answerInboxItem, markInboxRead } from '~/features/tm/inbox/inboxActions'
import { answerDisplayText } from '~/features/tm/secrets/sealSecret'
import { useInboxItem } from '~/features/tm/inbox/useInbox'
import type { InboxItemRow } from '~/features/tm/zeroSchema'
import { InboxQuestionOptions } from './mobile/InboxThreadRow'
import { AssistantMarkdown } from './mobile/ChatMarkdown'
import { MentionText } from './MentionText'
import { style } from 'one'
import { IS_MOBILE } from '~/features/tm/platform'
import type { ShareAnswerData } from './interactiveMarkdown/types'
import { column, textSize } from '~/interface/layout'

const shareDecision = style(column, {
  padding: 'var(--c-space-3)',
  gap: 'var(--c-space-2)',
  backgroundColor: 'var(--pipBg)',
  borderRadius: IS_MOBILE ? undefined : 12,
  pointerEvents: 'none',
})

const shareDecisionInteractive = style(column, { pointerEvents: 'auto', minWidth: 0, width: '100%' })

const shareDecisionOptions = style(column, { pointerEvents: 'auto' })

const shareDecisionQuestion = style(textSize[3], { color: 'var(--color11)' })

const shareDecisionAnswer = style(textSize[2], { color: 'var(--color10)' })

export function useShareDecision(id?: string) {
  const { row } = useInboxItem(id)
  const question = row?.kind === 'question' ? row : undefined
  const reply = useCallback(async (text: string) => {
    if (!id || !(await answerInboxItem({ id, text }))) throw new Error('Reply not sent')
  }, [id])
  const submitStructured = useCallback(
    async ({ text, answerData }: { text: string; answerData: ShareAnswerData }) => {
      if (!id) return false
      return answerInboxItem({ id, text, answerData })
    },
    [id],
  )
  const markRead = useCallback(() => { if (id) markInboxRead([id]) }, [id])
  return {
    question,
    reply: id && (!question || question.answered_at_ms == null) ? reply : undefined,
    submitStructured: id && (!question || question.answered_at_ms == null) ? submitStructured : undefined,
    markRead,
  }
}

// the question reads as the top of what was shared: it scrolls with the
// caller's page or list, and over a site it lets drags through to the page
// except on its option pills.
export function ShareDecision({ question }: { question?: InboxItemRow }) {
  const answer = useCallback((id: string, optionIndex: number) => answerInboxItem({ id, optionIndex }), [])
  if (!question) return null
  return (
    <div {...shareDecision} data-testid="share-decision">
      <div {...shareDecisionInteractive}>
        <span {...shareDecisionQuestion}>
          {question.title.includes('@') ? <MentionText text={question.title} /> : question.title}
        </span>
      </div>
      {question.body ? (
        <div {...shareDecisionInteractive}>
          <AssistantMarkdown text={question.body} compact />
        </div>
      ) : null}
      {question.answered_at_ms == null ? <div {...shareDecisionOptions}><InboxQuestionOptions item={question} onAnswer={answer} /></div> : question.answer ? <span {...shareDecisionAnswer}>{`You answered: ${answerDisplayText(question.answer)}`}</span> : null}
    </div>
  )
}

export function shareLead(question?: InboxItemRow, caption?: ReactNode) {
  if (!question && !caption) return undefined
  return <><ShareDecision question={question} />{caption}</>
}
