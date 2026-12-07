import { style, useParams, useSafeAreaInsets } from 'one'
import { useWindow } from 'one/desktop'
import { useCallback, useEffect, useRef } from 'react'
import { useSession } from '~/features/session/useSession'
import { IS_MACOS } from '~/features/tm/platform'
import { PaneConversationProvider } from '~/features/tm/store'
import { column, fill } from '~/interface/layout'
import { useMacWindowTranslucency } from '../macPrefs'
import { shortWorktreeBranch } from '../overviewModel'
import { useControlRoomRows } from '../useControlRoomRows'
import { ChatPane } from './chats/ChatPane'
import { ShareSplitPane } from './chats/ShareSplitPane'
import { TerminalPane } from './chats/TerminalPane'
import { WorkspaceInsets } from './insets'

const popoutWindow = style(column, fill, {
  backgroundColor: 'transparent',
  position: 'relative',
  overflow: 'hidden',
})

const popoutWindowOpaque = style(popoutWindow, {
  backgroundColor: IS_MACOS ? '-apple-system-window-background' : 'var(--color1)',
})

export function DetachedTerminalWindow() {
  const { id = '' } = useParams<{ id: string }>()
  const { session } = useSession(id)
  const { setTitle } = useWindow()
  const setTitleRef = useRef(setTitle)
  setTitleRef.current = setTitle
  useEffect(() => {
    if (session?.slug) setTitleRef.current(session.slug)
  }, [session?.slug])
  return <TerminalPane sessionId={id} windowMaterial={IS_MACOS} />
}

export function DetachedChatWindow() {
  const { id = '' } = useParams<{ id: string }>()
  const { sessionById, machineById, worktreeById } = useControlRoomRows()
  const session = sessionById.get(id)
  const { setTitle, setSubtitle } = useWindow()
  const winRef = useRef({ setTitle, setSubtitle })
  winRef.current = { setTitle, setSubtitle }
  const safeTop = useSafeAreaInsets().top
  const macTranslucent = useMacWindowTranslucency()
  const topInset = IS_MACOS ? safeTop || 52 : 0
  const translucent = IS_MACOS && macTranslucent
  const machine = session?.machine_id ? machineById.get(session.machine_id) : undefined
  const branch = session?.worktree_id ? worktreeById.get(session.worktree_id)?.branch : undefined
  const title = session ? session.slug || session.id : 'Chat'
  const subtitle = session ? [machine?.label || session.machine_id, branch && shortWorktreeBranch(branch)].filter(Boolean).join(', ') : ''
  useEffect(() => {
    winRef.current.setTitle(title)
    winRef.current.setSubtitle(subtitle)
  }, [title, subtitle])
  return (
    <div {...(translucent ? popoutWindow : popoutWindowOpaque)}>
      <WorkspaceInsets.Provider value={{ top: topInset, wide: false, nativeSplit: false }}>
        {id ? (
          <PaneConversationProvider sessionId={id}>
            <ChatPane sessionId={id} />
          </PaneConversationProvider>
        ) : (
          <ChatPane sessionId={id} />
        )}
      </WorkspaceInsets.Provider>
    </div>
  )
}

export function DetachedShareWindow() {
  const { id = '' } = useParams<{ id: string }>()
  const { setTitle, setSubtitle } = useWindow()
  const winRef = useRef({ setTitle, setSubtitle })
  winRef.current = { setTitle, setSubtitle }
  const safeTop = useSafeAreaInsets().top
  const macTranslucent = useMacWindowTranslucency()
  const topInset = IS_MACOS ? safeTop || 52 : 0
  const translucent = IS_MACOS && macTranslucent
  const onHeaderMeta = useCallback(({ title, subtitle }: { title: string; subtitle: string }) => {
    winRef.current.setTitle(title)
    winRef.current.setSubtitle(subtitle)
  }, [])
  return (
    <div {...(translucent ? popoutWindow : popoutWindowOpaque)}>
      <WorkspaceInsets.Provider value={{ top: topInset, wide: false, nativeSplit: false }}>
        <ShareSplitPane key={id} shareId={id} detached onHeaderMeta={onHeaderMeta} />
      </WorkspaceInsets.Provider>
    </div>
  )
}
