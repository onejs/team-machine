import { openMobileChat } from './mobile/openMobileChat'

export function openSessionMention(id: string) {
  void openMobileChat(id)
}
