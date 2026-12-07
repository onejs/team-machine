import { router } from 'one'
import { chatHref } from './workspace/chats/chatUrl'

export function openSessionMention(id: string) {
  void router.push(chatHref(id), { scroll: false })
}
