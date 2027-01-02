import { One, router, style, useKeyboardValues, useParams, useSafeAreaInsets } from 'one'
import { iOS } from 'one/ios'
import * as UI from 'one/ui'
import { Values } from 'one/values'
import { useEffect, useMemo, useRef, type ComponentRef, type ReactNode } from 'react'
import { ArrowUp, ChevronLeft, Users } from '~/interface/icons/lucide'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { ACCESS_LEVELS } from '~/features/tm/access/levels'
import { connectLink, useSharedLinks } from '~/features/tm/access/links'
import type { Member, SharedChat } from '~/features/tm/access/member'
import { sharedAuthor, useSharedFeed } from '~/features/tm/access/useSharedFeed'
import { SharingDivider } from './SharingDivider'
import { GlassIconButton } from '../GlassIconButton'
import { AssistantMarkdown } from '../mobile/ChatMarkdown'

const Swift = iOS
const RETRY_BUTTON = { buttonStyle: 'bordered', controlSize: 'regular' } as const
const screen = style(column, fill, { backgroundColor: 'var(--color1)' })
const middle = style(column, fill, { alignItems: 'center', justifyContent: 'center', padding: 28, gap: 16 })
const heading = style(row, { alignItems: 'center', padding: 16, gap: 6 })
const centered = style(column, fill, { alignItems: 'center', gap: 3 })
const title = style(textSize[5], singleLine, { fontSize: 17, fontWeight: '600', color: 'var(--color12)' })
const muted = style(textSize[3], { fontSize: 13, color: 'var(--color10)' })
const body = style(textSize[5], { fontSize: 17, lineHeight: '23px', color: 'var(--color12)' })
const description = style(body, { textAlign: 'center', color: 'var(--color10)' })
const section = style(column, { padding: 18, gap: 12 })
const turn = style(column, { gap: 5, paddingTop: 8 })
const author = style(muted, { fontWeight: '600' })
const bar = style(row, {
  alignItems: 'center', justifyContent: 'center', gap: 10, margin: 12, padding: 8, paddingLeft: 18, paddingRight: 12,
  minHeight: 52, borderRadius: 26, backgroundColor: 'var(--color2)',
})
const input = style(body, fill, { backgroundColor: 'transparent', borderWidth: 0, outlineWidth: 0 })
const action = style(row, { padding: 8, alignItems: 'center', justifyContent: 'center' })

// one chat another person shares, pushed over Home
export function SharedChatScreen() {
  const { device, target } = useParams<{ device: string; target: string }>()
  const insets = useSafeAreaInsets()
  const link = useSharedLinks().find((entry) => entry.member.device === device)
  const chat = link?.chats.find((entry) => entry.target === target)
  const owner = link?.owner ?? 'the owner'
  let content: ReactNode
  if (link && chat && link.status === 'ready') {
    content = <SharedFeed key={chat.generation} chat={chat} member={link.member} owner={owner} />
  } else if (link?.status === 'offline') {
    content = <Notice text={`Can’t reach ${owner}’s Mac right now.`}>
      <Swift.Button label="Try Again" swiftStyle={RETRY_BUTTON} onPress={() => connectLink(link.member.device)} />
    </Notice>
  } else if (link?.status === 'connecting') {
    content = <Notice text="Connecting…" />
  } else {
    content = <Notice text="This chat is no longer shared with you." />
  }
  return (
    <div {...screen} style={{ paddingTop: insets.top }}>
      <div {...heading}>
        <GlassIconButton label="Back" onPress={() => router.back()} size={44}><ChevronLeft size={20} color="color12" /></GlassIconButton>
        <div {...centered}>
          <span {...title}>{chat?.title ?? 'Shared chat'}</span>
          {chat && <span {...muted}>From {owner}, {ACCESS_LEVELS[chat.level].label}</span>}
        </div>
        <div style={{ width: 44 }} />
      </div>
      {content}
    </div>
  )
}

function Notice({ text, children }: { text: string; children?: ReactNode }) {
  return <div {...middle}><Users size={34} color="color10" /><span {...description}>{text}</span>{children}</div>
}

function SharedFeed({ member, chat, owner }: { member: Member; chat: SharedChat; owner: string }) {
  const { messages, question, draft, setDraft, sending, error, closed, submit } = useSharedFeed(member, chat)
  const scroll = useRef<ComponentRef<typeof UI.Scroll>>(null)
  const { height } = useKeyboardValues()
  const { bottom } = useSafeAreaInsets()
  const motion = useMemo(() => ({ paddingBottom: Values.max(bottom, height) }), [bottom, height])
  useEffect(() => {
    if (messages.length) requestAnimationFrame(() => scroll.current?.scrollToEnd({ animated: false }))
  }, [messages.length])
  const send = async () => { if (await submit()) One.Keyboard.dismiss() }
  if (closed) return <Notice text="This chat is unavailable." />
  return <div {...screen} motion={motion}>
    <UI.Scroll ref={scroll} style={{ flex: 1 }}>
      <div {...section}>
        <SharingDivider text={owner + ' shared from here'} />
        {messages.map(message => <div {...turn} key={message.seq}>
          <span {...author}>{sharedAuthor(message.author, chat, owner)}</span>
          {message.author === 'assistant' ? <AssistantMarkdown text={message.text} /> : <span {...body}>{message.text}</span>}
        </div>)}
        {question && <span {...body}>{question.prompt}</span>}
        {error && <span {...muted}>{error}</span>}
      </div>
    </UI.Scroll>
    <div {...bar}>
      {chat.level === 'read' ? <span {...description}>View only</span> : <>
        <input {...input} value={draft} placeholder={question ? 'Answer' : 'Message'} aria-label="Message"
          onChange={event => setDraft(event.currentTarget.value)} onKeyDown={event => { if (event.key === 'Enter') void send() }} />
        <UI.Button {...action} aria-label="Send" disabled={sending || !draft.trim()} onClick={() => void send()}>
          <ArrowUp size={20} color={draft.trim() ? 'color12' : 'color8'} />
        </UI.Button>
      </>}
    </div>
  </div>
}
