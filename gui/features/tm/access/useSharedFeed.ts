import { useEffect, useState } from 'react'
import { sendMember, subscribeMember, type Member, type SharedChat, type Transcript } from './member'

// what one shared chat has said since it was shared, and the reply being written to it
export function useSharedFeed(member: Member, chat: SharedChat) {
  const [feed, setFeed] = useState<Transcript>({ messages: [], question: null })
  const [draft, setDraft] = useState('')
  const [sending, setSending] = useState(false)
  const [error, setError] = useState('')
  const [closed, setClosed] = useState(false)
  useEffect(() => subscribeMember<Transcript>(member, chat, (row) => {
    setFeed((previous) => ({ ...row, messages: previous.messages.concat(row.messages) }))
  }, () => setClosed(true)), [member, chat.target, chat.generation])
  async function submit() {
    if (!draft.trim() || sending) return false
    setSending(true)
    setError('')
    try {
      await sendMember(member, chat, draft, feed.question?.id)
      setDraft('')
      return true
    } catch {
      setError('Couldn’t send this message.')
      return false
    } finally {
      setSending(false)
    }
  }
  return { ...feed, draft, setDraft, sending, error, closed, submit }
}

export const sharedAuthor = (author: string, chat: SharedChat, owner: string) =>
  author === 'assistant' ? chat.title : author === 'Owner' ? owner : author
