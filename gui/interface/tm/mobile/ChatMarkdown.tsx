import { One } from 'one'
import { Markdown, type MarkdownProps as OneMarkdownProps } from 'one/markdown'
import { memo, useCallback, useMemo, useState, type MouseEvent, type ReactNode } from 'react'
import { useTeamMachineCommands } from '~/features/tm/store'
import type { ShareItem } from '~/features/tm/types'
import { Linking } from '~/interface/platform/linking'
import { ShareFormProvider } from '../interactiveMarkdown/ShareFormContext'
import { ShareSubmitFooter } from '../interactiveMarkdown/ShareSubmitFooter'
import { sha256Hex } from '../interactiveMarkdown/digest'
import type { ShareAnswerData } from '../interactiveMarkdown/types'
import { useMentionMarkdown } from '../MentionText'
import { openMentionLink } from '../openMentionLink'
import { chatMarkdownClass } from './chatMarkdownClass'
import { SharedAttachmentMarkdown } from './SharedAttachmentMarkdown'
import { useAppSkinId } from '~/interface/skins/skinPref'

type MarkdownProps = { text: string; streaming?: boolean }

const chatBlock = /(?:^|\n) {0,3}<(?:[A-Z][\w.-]*(?=[\s/>]|$)|$)/
export function hasChatMarkdownBlock(text: string): boolean {
  return chatBlock.test(text)
}

export function chatMarkdownPreamble(text: string): string {
  const match = chatBlock.exec(text)
  return match ? text.slice(0, match.index + Number(match[0].startsWith('\n'))) : text
}

const pickerBlock = /(?:^|\n) {0,3}<(?:SingleChoice|YesNo|MultiSelect|MultiSelectGrid)(?=[\s/>]|$)/
const renderChatBlock: NonNullable<OneMarkdownProps['renderBlock']> = async (source) => {
  const { renderShareMarkdownBlockLocal } = await import('../interactiveMarkdown/registry')
  try {
    return await renderShareMarkdownBlockLocal(source)
  } catch {
    return {
      __oneJSX: ['h', 'pre', { style: { whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' } }, ['h', 'code', {}, source]],
    }
  }
}

type AssistantMarkdownProps = MarkdownProps & {
  allowBlocks?: boolean
  compact?: boolean
  messageId?: string
  sessionId?: string
  shares?: ReadonlyMap<string, ShareItem>
  onLinkPress?: (url: string) => void
  // the container's side padding: the text keeps it while wide tables scroll through it to the edges
  bleed?: number
}

export const AssistantMarkdown = memo(function AssistantMarkdown({
  text, streaming, allowBlocks, compact = false, messageId, sessionId, shares, onLinkPress, bleed,
}: AssistantMarkdownProps) {
  const [startedStreaming] = useState(!!streaming)
  const source = useMentionMarkdown(text)
  const hasBlocks = !!allowBlocks && hasChatMarkdownBlock(text)
  const renderBlock = hasBlocks ? renderChatBlock : undefined
  const renderText = useCallback((text: string, streaming?: boolean) => (
    <MarkdownText {...{ text, streaming, compact, renderBlock, onLinkPress, bleed }} stopBubbleTap={hasBlocks} />
  ), [bleed, compact, hasBlocks, onLinkPress, renderBlock])
  const markdown = <SharedAttachmentMarkdown {...{ source, renderText, streaming, shares }} appendable={startedStreaming} />
  if (allowBlocks && sessionId && messageId) {
    const digest = !streaming && pickerBlock.test(text) ? sha256Hex(text) : undefined
    if (!startedStreaming && !digest) return markdown
    return (
      <ChatDecisionForm key={startedStreaming ? undefined : `${sessionId}:${messageId}:${digest}`} {...{ sessionId, messageId, digest }}>
        {markdown}
      </ChatDecisionForm>
    )
  }
  return markdown
})

function stopRowTap(event: MouseEvent) {
  event.stopPropagation()
}

function ChatDecisionForm({
  sessionId,
  messageId,
  digest,
  children,
}: {
  sessionId: string
  messageId: string
  digest?: string
  children: ReactNode
}) {
  const commands = useTeamMachineCommands()
  const shareId = `chat:${sessionId}:${messageId}`
  const storageKey = digest ? `tm:chat-decisions:v1:${shareId}:${digest}` : undefined
  const [receipt, setReceipt] = useState<{ storageKey: string; data: ShareAnswerData }>()
  const storedReceipt = useMemo(() => {
    if (!storageKey) return
    try {
      const raw = One.platform === 'web' ? localStorage.getItem(storageKey) : One.Storage.getItem(storageKey)
      const saved = raw ? JSON.parse(raw) : null
      if (saved?.version === 1 && saved.shareDigest === digest && saved.answers &&
          typeof saved.answers === 'object' && !Array.isArray(saved.answers)) {
        return saved as ShareAnswerData
      }
    } catch {
      return undefined
    }
  }, [digest, storageKey])
  const submit = useCallback(async ({ text, answerData }: { text: string; answerData: ShareAnswerData }) => {
    if (!storageKey) return false
    const data = JSON.stringify({ messageId, ...answerData })
    await commands.sendMessageToSession(sessionId, `${text}\n\n\`\`\`json\n${data}\n\`\`\``, undefined, { confirmDelivery: true })
    setReceipt({ storageKey, data: answerData })
    try {
      const saved = JSON.stringify(answerData)
      if (One.platform === 'web') localStorage.setItem(storageKey, saved)
      else One.Storage.setItem(storageKey, saved)
    } catch {
      // a successful send remains settled in the mounted form.
    }
    return true
  }, [commands, messageId, sessionId, storageKey])
  const submittedData = receipt && receipt.storageKey === storageKey ? receipt.data : storedReceipt

  return (
    <ShareFormProvider
      shareId={shareId}
      shareDigest={digest ?? ''}
      submittedData={submittedData}
      onSubmit={digest ? submit : undefined}
    >
      {children}
      {digest && <div onClick={stopRowTap}>
        <ShareSubmitFooter inline />
      </div>}
    </ShareFormProvider>
  )
}

function openLink(url: string) {
  if (!openMentionLink(url)) void Linking.open(url).catch(console.error)
}

const MarkdownText = memo(function MarkdownText({ text, streaming = false, compact = false, renderBlock, onLinkPress, bleed, stopBubbleTap }: MarkdownProps & {
  compact?: boolean
  renderBlock?: OneMarkdownProps['renderBlock']
  onLinkPress?: (url: string) => void
  bleed?: number
  stopBubbleTap: boolean
}) {
  const className = chatMarkdownClass(compact, useAppSkinId() === 'retro')
  const handleLinkPress = useCallback((url: string) => {
    onLinkPress?.(url)
    openLink(url)
  }, [onLinkPress])
  return (
    <div
      style={bleed ? { minWidth: 0, marginLeft: -bleed, marginRight: -bleed } : { minWidth: 0, width: '100%' }}
      onClick={stopBubbleTap ? stopRowTap : undefined}
    >
      <Markdown
        source={text}
        streaming={streaming}
        className={className}
        onLinkPress={handleLinkPress}
        renderBlock={renderBlock}
        inset={bleed ? { left: bleed, right: bleed } : undefined}
      />
    </div>
  )
})
