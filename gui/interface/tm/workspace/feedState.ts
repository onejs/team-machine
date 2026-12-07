import { createContext, createElement, useContext, useState, type Dispatch, type PropsWithChildren, type SetStateAction } from 'react'
import { useRouter } from 'one'
import { IS_MOBILE } from '~/features/tm/platform'
import { FEED_FILTER_IDS, type FeedFilter } from '../feedPip'
import { uiState } from '../uiState'

export const workspaceFeedFilter = uiState<FeedFilter>(
  'desktopFeedFilter',
  'all',
  (stored): stored is FeedFilter => FEED_FILTER_IDS.some((id) => id === stored),
)
export const useWorkspaceFeedFilter = () => workspaceFeedFilter.use()

type FeedSelection = readonly [string | undefined, Dispatch<SetStateAction<string | undefined>>]
const FeedFocus = createContext<{ local: FeedSelection; route?: { key?: string } }>({ local: [undefined, () => {}] })

export function FeedFocusProvider({ children, route }: PropsWithChildren<{ route?: { key?: string } }>) {
  const local = useState<string>()
  return createElement(FeedFocus.Provider, { value: { local, route } }, children)
}

export function useFeedFocus(): FeedSelection {
  const { local, route } = useContext(FeedFocus)
  const router = useRouter()
  if (!route) return local
  return [route.key, (update) => {
    const key = typeof update === 'function' ? update(route.key) : update
    const target = key ? { pathname: '/feed/[key]' as const, params: { key } } : '/feed'
    // on desktop the detail route renders the same FeedTab in place; pushing stacks duplicate lists
    const navigate = IS_MOBILE ? router.push : router.replace
    void navigate(target, { scroll: false })
  }]
}
