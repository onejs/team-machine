import { Stack, style, useParams, usePathname, useSafeAreaInsets, useScreen } from 'one'
import * as UI from 'one/ui'
import { useEffect, useMemo, useRef, useState, type ComponentRef, type ReactNode } from 'react'
import { ArrowUp, Users } from '~/interface/icons/lucide'
import { column, fill, row, textSize } from '~/interface/layout'
import { ACCESS_LEVELS } from '~/features/tm/access/levels'
import { connectLink, useSharedLinks } from '~/features/tm/access/links'
import type { Member, SharedChat } from '~/features/tm/access/member'
import { sharedAuthor, useSharedFeed } from '~/features/tm/access/useSharedFeed'
import { IS_MACOS } from '~/features/tm/platform'
import { WorkspaceGlass } from '~/ui/WorkspaceGlass'
import { AssistantMarkdown } from '../mobile/ChatMarkdown'
import { CHAT_TEXT, COMPOSER_FONT_SIZE, COMPOSER_RADIUS, CONVERSATION_GUTTER, CONVERSATION_MAX_WIDTH, MAC_CHAT_CONTENT_INSET } from '../style'
import { WorkspaceContent } from '../workspace/WorkspaceSurface'
import { sharedChatFromPath } from '../workspace/chats/chatUrl'
import { SharingDivider } from './SharingDivider'

const PAGE = 200
const NEAR_END = 80
const COMPOSER_CLEARANCE = 76
const screen = style(column, fill, { position: 'relative', minHeight: 0 })
const middle = style(column, fill, { alignItems: 'center', justifyContent: 'center', padding: 28, gap: 16 })
const notice = style(textSize[4], { fontSize: 14, lineHeight: '20px', textAlign: 'center', color: 'var(--color10)' })
const inset = IS_MACOS ? MAC_CHAT_CONTENT_INSET : CONVERSATION_GUTTER
const transcript = style(column, {
  width: '100%', maxWidth: CONVERSATION_MAX_WIDTH + inset, marginInline: 'auto', paddingInline: inset, gap: 20,
})
const turn = style(column, { gap: 4 })
const author = style(textSize[3], { fontSize: CHAT_TEXT.detail, fontWeight: '600', color: 'var(--color10)' })
const words = style({
  fontSize: CHAT_TEXT.body, lineHeight: `${CHAT_TEXT.bodyLineHeight}px`, whiteSpace: 'pre-wrap', color: 'var(--color12)',
})
const earlier = style({
  alignSelf: 'center', border: 0, padding: '6px 12px', borderRadius: 999, fontSize: 13,
  color: 'var(--color11)', backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})
const dock = style(column, { position: 'absolute', left: 0, right: 0, bottom: 0, paddingBottom: 16 })
const bar = style(row, {
  height: COMPOSER_RADIUS * 2, alignItems: 'center', gap: 8, paddingLeft: 16, paddingRight: 10,
})
const input = style(fill, {
  minWidth: 0, height: 28, padding: 0, borderWidth: 0, outline: 'none', backgroundColor: 'transparent', fontSize: COMPOSER_FONT_SIZE, color: 'var(--color12)',
})
const send = style(row, {
  width: 28, height: 28, border: 0, padding: 0, borderRadius: 999, alignItems: 'center', justifyContent: 'center',
  backgroundColor: { default: 'transparent', hover: 'var(--color5)', active: 'var(--color6)' },
})

function useSharedChat() {
  const pathname = usePathname()
  const params = useParams<{ device: string; target: string }>()
  const { device, target } = params.device && params.target ? params : sharedChatFromPath(pathname) ?? { device: '', target: '' }
  const link = useSharedLinks().find((entry) => entry.member.device === device)
  return { link, chat: link?.chats.find((entry) => entry.target === target), owner: link?.owner ?? 'the owner' }
}

export function SharedChatLayout() {
  const { chat, owner } = useSharedChat()
  const { collapsed } = useScreen().split!
  return (
    <WorkspaceContent clearTabBar>
      <Stack screenOptions={{
        title: chat?.title ?? 'Shared chat',
        headerSubtitle: chat ? `From ${owner}, ${ACCESS_LEVELS[chat.level].label.toLowerCase()}` : undefined,
        headerBackVisible: collapsed,
        ...(IS_MACOS ? {} : { headerShown: false }),
      }} />
    </WorkspaceContent>
  )
}

export function SharedChatScreen() {
  const { link, chat, owner } = useSharedChat()
  if (link && chat && link.status === 'ready') {
    return <SharedFeed key={chat.target + chat.generation} chat={chat} member={link.member} owner={owner} />
  }
  if (link?.status === 'offline') {
    return <Notice text={`Can’t reach ${owner}’s Mac right now.`}>
      <UI.Button {...earlier} onClick={() => connectLink(link.member.device)}>Try Again</UI.Button>
    </Notice>
  }
  return <Notice text={link?.status === 'connecting' ? 'Connecting…' : 'This chat is no longer shared with you.'} />
}

function Notice({ text, children }: { text: string; children?: ReactNode }) {
  return <div {...middle}><Users size={30} color="color9" /><span {...notice}>{text}</span>{children}</div>
}

function SharedFeed({ member, chat, owner }: { member: Member; chat: SharedChat; owner: string }) {
  const { messages, question, draft, setDraft, sending, error, closed, submit } = useSharedFeed(member, chat)
  const [limit, setLimit] = useState(PAGE)
  const scroll = useRef<ComponentRef<typeof UI.Scroll>>(null)
  const atEnd = useRef(true)
  const { top } = useSafeAreaInsets()
  const shown = useMemo(() => messages.slice(-limit), [limit, messages])
  useEffect(() => {
    if (messages.length && atEnd.current) requestAnimationFrame(() => scroll.current?.scrollToEnd({ animated: false }))
  }, [messages.length])
  if (closed) return <Notice text="This chat is unavailable." />
  return (
    <div {...screen}>
      <UI.Scroll
        ref={scroll}
        style={{ flex: 1 }}
        onScroll={({ offset, viewport, content }) => { atEnd.current = content.height - offset.y - viewport.height < NEAR_END }}
      >
        <div {...transcript} style={{ paddingTop: (IS_MACOS ? top : 0) + 16, paddingBottom: COMPOSER_CLEARANCE }}>
          {shown.length < messages.length
            ? <UI.Button {...earlier} onClick={() => setLimit((value) => value + PAGE)}>Show earlier messages</UI.Button>
            : <SharingDivider text={`${owner} shared from here`} />}
          {shown.map((message) => (
            <div {...turn} key={message.seq}>
              <span {...author}>{sharedAuthor(message.author, chat, owner)}</span>
              {message.author === 'assistant' ? <AssistantMarkdown text={message.text} /> : <span {...words}>{message.text}</span>}
            </div>
          ))}
          {messages.length || question ? null : <span {...notice}>Nothing new yet. Messages sent from now on appear here.</span>}
          {question ? <span {...words}>{question.prompt}</span> : null}
          {error ? <span {...author} role="alert">{error}</span> : null}
        </div>
      </UI.Scroll>
      {chat.level === 'read' ? null : (
        <div {...dock}>
          <div {...transcript}>
            <WorkspaceGlass radius={COMPOSER_RADIUS}>
              <div {...bar}>
                <input
                  {...input}
                  value={draft}
                  aria-label="Message"
                  placeholder={question ? 'Answer' : `Message ${chat.title}`}
                  onChange={(event) => setDraft(event.currentTarget.value)}
                  onKeyDown={(event) => { if (event.key === 'Enter') void submit() }}
                />
                <UI.Button {...send} aria-label="Send" disabled={sending || !draft.trim()} onClick={() => void submit()}>
                  <ArrowUp size={16} color={draft.trim() ? 'color12' : 'color8'} />
                </UI.Button>
              </div>
            </WorkspaceGlass>
          </div>
        </div>
      )}
    </div>
  )
}
