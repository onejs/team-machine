import { One, style } from 'one'
import { IS_MACOS, IS_WEB } from '~/features/tm/platform'
import { lines, singleLine } from '~/interface/layout'
import { MentionText } from '../MentionText'
import { CHAT_TEXT } from '../style'
import { DESKTOP_USER_COLLAPSED_LINES, USER_COLLAPSED_LINES, wrapLongTokensForNative } from './sessionFeedModel'

const isIOS = One.platform === 'ios'
const isDesktop = IS_WEB || IS_MACOS || One.platform === 'linux'
const bodyLineHeightRatio = 22 / 17

const iosMessageBody = style({
  display: 'block',
  minWidth: 0,
  maxWidth: '100%',
  overflow: 'hidden',
  whiteSpace: 'pre-wrap',
  // holding the words opens the message's menu, as it does beside them
  userSelect: 'none',
  flexShrink: 1,
})
const defaultMessageBody = style({
  display: 'block',
  minWidth: 0,
  maxWidth: '100%',
  overflow: 'hidden',
  whiteSpace: 'pre-wrap',
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.body,
  lineHeight: `${CHAT_TEXT.bodyLineHeight}px`,
  fontWeight: '400',
  flexShrink: 1,
})
const messageBody = isIOS ? iosMessageBody : defaultMessageBody
const collapsedIosMessageBody = style(iosMessageBody, lines[USER_COLLAPSED_LINES])
const collapsedDefaultMessageBody = style(defaultMessageBody, lines[isDesktop ? DESKTOP_USER_COLLAPSED_LINES : USER_COLLAPSED_LINES])
const collapsedMessageBody = isIOS ? collapsedIosMessageBody : collapsedDefaultMessageBody
const quotePreview = style(defaultMessageBody, singleLine, {
  margin: '0 0 6px',
  paddingLeft: 8,
  borderWidth: 0,
  borderLeftWidth: 2,
  borderStyle: 'solid',
  borderLeftColor: 'var(--color8)',
  opacity: 0.72,
})
const leadingReplyQuote = /^(>[ \t][^\r\n]*(?:\r?\n>(?:[ \t][^\r\n]*)?)*)\r?\n[ \t]*\r?\n(?=\s*\S)/

export type ChatUserMessageBodyProps = {
  text: string
  pending: boolean
  emphasized: boolean
  expanded: boolean
}

export function ChatUserMessageBody({
  text,
  pending,
  emphasized,
  expanded,
}: ChatUserMessageBodyProps) {
  const color = emphasized ? 'var(--white)' : 'var(--color12)'
  const formatSegment = isIOS && expanded ? wrapLongTokensForNative : undefined
  const reply = (IS_WEB || IS_MACOS) ? leadingReplyQuote.exec(text) : null
  const quote = reply?.[1]?.replace(/^>[ \t]?/gm, '').trim()
  const body = reply && quote ? text.slice(reply[0].length) : text
  const message = (
    <span
      {...(expanded ? messageBody : collapsedMessageBody)}
      // on iOS, match AssistantMarkdown's Dynamic Type body scaling (17pt * multiplier, 22/17 line height)
      style={isIOS ? { font: '-apple-system-body', lineHeight: bodyLineHeightRatio, color } : { color }}
    >
      {body.includes('@')
        ? <MentionText text={body} formatSegment={formatSegment} />
        : formatSegment
          ? formatSegment(body)
          : body}
    </span>
  )
  return quote ? <><blockquote {...quotePreview} style={{ color }}>{quote}</blockquote>{message}</> : message
}
