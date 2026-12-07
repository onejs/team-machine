import { type Href, type useRouter } from 'one'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'

// Back-button semantics for the native stack: pop when there's history,
// otherwise reset to home. Plain `router.replace('/')` was wrong for two
// reasons — it left the popped screen mounted (stale header carried over to the
// next session, see CHAT-HEADER-MISMATCH) and it diverged from the native
// swipe-back gesture. We still need the home fallback because a deep-link
// (`team-machine://session/<id>`) mounts a screen with nothing under it to pop, and
// a bare `back()` there would strand the user. One helper, every back affordance
// routes through it.
export function navigateBack(router: ReturnType<typeof useRouter>) {
  // clear focus immediately on a back tap so the keyboard never lingers behind
  // the pop (the swipe-back path is covered by screen unmount cleanup).
  dismissMobileKeyboard()
  if (router.canGoBack()) {
    router.back()
  } else {
    router.replace('/' as Href)
  }
}
