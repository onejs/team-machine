import { useCallback } from 'react'
import type { FeedEntry } from '~/features/tm/feed/model'
import { answerInboxItem, markInboxRead } from '~/features/tm/inbox/inboxActions'
import { useTeamMachineCommands } from '~/features/tm/store'
import { notifySessionSend } from '~/features/tm/useTeamMachineActions'
import { sharedItemReply, sharedItemSubject } from './floatingPipStack'
import { feedPreviewText } from './textUtils'
import { deliverReply } from './replyDelivery'

export function useFeedReply({ share, question: prompt, needsReply, body, sessionId, unreadInboxIds }: FeedEntry) {
  const commands = useTeamMachineCommands()
  const question = needsReply ? prompt : undefined
  const quote = feedPreviewText(body ?? '').slice(0, 140)
  const markRead = useCallback(() => markInboxRead(unreadInboxIds), [unreadInboxIds])
  const reply = useCallback(async (text: string) => {
    if (question) {
      if (!(await answerInboxItem({ id: question.item_id, text }))) throw new Error('Reply not sent')
      if (sessionId) notifySessionSend(sessionId)
    } else if (sessionId) {
      const message = share
        ? sharedItemReply(sharedItemSubject(share.title, share.id), text)
        : quote ? `> ${quote}\n\n${text}` : text
      await deliverReply(commands, sessionId, message)
    }
    markRead()
  }, [commands, markRead, question, quote, sessionId, share])
  const approvalMessage = !question && !share && quote ? `Approved: “${quote}”` : 'Approved.'
  return { question, markRead, reply, approvalMessage }
}
