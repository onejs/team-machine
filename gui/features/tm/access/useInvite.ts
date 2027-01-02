import { IS_MOBILE } from '../platform'
import { closeInvite, leaveLink, openInvite, useOpenInvite, useSharedLinks } from './links'

// an opened invitation and what to tell the person about it
export function useInvite() {
  const invite = useOpenInvite()
  const member = useSharedLinks().find((entry) => entry.member.device === invite?.device)
  const link = invite?.failed ? undefined : member
  const step = !invite ? undefined
    : invite.failed === 'used' ? { title: 'This invitation can’t be used', detail: 'Invitations work once and expire within a day. Ask for a new one.' }
    : invite.failed ? { title: 'Couldn’t reach their Mac', detail: 'It may be asleep or offline, or this device has no connection.', retry: () => void openInvite(invite.url) }
    : link ? { title: 'Match this number', number: link.member.number, detail: `Ask the person who invited you to choose this number. Their chats then appear ${IS_MOBILE ? 'on Home' : 'in your sidebar'}.` }
    : { detail: 'Connecting…' }
  return {
    step,
    // closing keeps waiting in the background. leaving gives the invitation up.
    close: closeInvite,
    leave: member && member.status !== 'ready' ? () => void leaveLink(member.member.device) : undefined,
  }
}
