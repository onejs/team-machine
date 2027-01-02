import { useEffect } from 'react'
import { openInvite, startSharedLinks } from '~/features/tm/access/links'
import { joinLink } from '~/features/tm/access/member'
import { Linking } from '~/interface/platform/linking'
import { InviteSheet } from './InviteSheet'

// keeps the Mac connected to the people who share chats with it, and opens their invitations
export function SharedLinksHost() {
  useEffect(() => {
    let active = true
    const open = (url: string | null) => {
      if (active && url && joinLink.test(url)) void openInvite(url)
    }
    void Linking.initialURL().then(open).catch(() => {})
    const unsubscribe = Linking.subscribe(open)
    const stop = startSharedLinks()
    return () => {
      active = false
      unsubscribe()
      stop()
    }
  }, [])
  return <InviteSheet />
}
