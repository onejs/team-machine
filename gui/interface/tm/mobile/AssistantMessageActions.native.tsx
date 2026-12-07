import { One, style } from 'one'
import * as UI from 'one/ui'
import { Copy, Share as ShareIcon, Square, Volume2 } from '~/interface/icons/lucide'
import { memo, useCallback, useRef, useState, type ReactNode } from 'react'
import { shareContent } from '~/interface/platform/shareContent'
import { Alert } from '~/interface/platform/alert'
import { markdownToPlainText } from '../markdownText'
import { clockTime } from '../textUtils'
import { column, row, textSize } from '~/interface/layout'
import { leadingHang } from './chatLeadingColumn'

const ACTION_BUTTON_WIDTH = 30

const assistantMessageActionsRow = style(row, {
  height: 32,
  marginBottom: -6,
  marginLeft: leadingHang(ACTION_BUTTON_WIDTH),
  gap: 2,
  alignItems: 'center',
})

const assistantMessageActionsText = style(textSize[1], { color: 'var(--color8)', marginLeft: 10 })

const messageActionButtonBox = style(column, {
  width: ACTION_BUTTON_WIDTH,
  height: 32,
  alignItems: 'center',
  justifyContent: 'center',
  opacity: { active: '0.45' },
})

let readAloudRun = 0

export const AssistantMessageActions = memo(function AssistantMessageActions({
  messageId,
  text,
  tsMs,
}: {
  messageId: string
  text: string
  tsMs: number
}) {
  const cachedTextRef = useRef<{ source: string; value: string } | null>(null)
  const speakingRef = useRef(false)
  const [speaking, setSpeaking] = useState(false)

  const getMessageText = useCallback(() => {
    const cached = cachedTextRef.current
    if (cached?.source === text) return cached.value
    const value = markdownToPlainText(text)
    cachedTextRef.current = { source: text, value }
    return value
  }, [text])

  const copyMessage = useCallback(() => {
    void One.Clipboard.setString(getMessageText()).then(() => {
      void One.Haptics.impact('soft')
    })
  }, [getMessageText])

  const shareMessage = useCallback(() => {
    void One.Haptics.selection()
    void shareContent({ message: getMessageText() }).catch((error) => {
      Alert.alert('Share failed', error instanceof Error ? error.message : String(error))
    })
  }, [getMessageText])

  const toggleReadAloud = useCallback(() => {
    void One.Haptics.selection()
    readAloudRun += 1
    const run = readAloudRun
    if (speakingRef.current) {
      speakingRef.current = false
      setSpeaking(false)
      void One.SpeechSynthesis.stop()
      return
    }
    const message = getMessageText()
    if (!message) return
    void One.SpeechSynthesis.stop().then(() => {
      if (run !== readAloudRun) return
      One.SpeechSynthesis.speak(message, {
        useApplicationAudioSession: false,
        onStart: () => {
          if (run !== readAloudRun) return
          speakingRef.current = true
          setSpeaking(true)
        },
        onDone: () => {
          speakingRef.current = false
          setSpeaking(false)
        },
        onStopped: () => {
          speakingRef.current = false
          setSpeaking(false)
        },
        onError: (error) => {
          speakingRef.current = false
          setSpeaking(false)
          Alert.alert('Read aloud failed', error.message)
        },
      })
    })
  }, [getMessageText])

  return (
    // the icons sit closer to their message than to the next one, so the row
    // reads as part of the message rather than as a separator. ml centers the
    // first glyph on the chat's leading line (chatLeadingColumn).
    // 32 tall with no top margin puts the glyph in the same place a 26pt row at
    // mt 3 did, because centring a 13pt icon in 32 already spends 9.5 above it.
    // the extra height is touch area, not visual space: RN clips hitSlop to the
    // parent, so the row's own height IS the vertical target. the negative
    // bottom margin gives back most of the 9.5 BELOW the glyph as layout while
    // keeping all 32pt of it tappable, which is what made the gap before an
    // activity row read as twice the gap before one that follows your own
    // message.
    <div {...assistantMessageActionsRow} data-testid={`assistant-actions:${messageId}`}>
      <MessageActionButton
        testID={`assistant-copy:${messageId}`}
        label="Copy message"
        onPress={copyMessage}
      >
        <Copy size={12} color="color9" />
      </MessageActionButton>
      <MessageActionButton
        testID={`assistant-read-aloud:${messageId}`}
        label={speaking ? 'Stop reading message' : 'Read message aloud'}
        onPress={toggleReadAloud}
      >
        {speaking ? <Square size={10} color="color9" /> : <Volume2 size={15} color="color9" />}
      </MessageActionButton>
      <MessageActionButton
        testID={`assistant-share:${messageId}`}
        label="Share message"
        onPress={shareMessage}
      >
        <ShareIcon size={13} color="color9" />
      </MessageActionButton>
      <span {...assistantMessageActionsText}>
        {clockTime(tsMs)}
      </span>
    </div>
  )
})

const MessageActionButton = memo(function MessageActionButton({
  testID,
  label,
  onPress,
  children,
}: {
  testID: string
  label: string
  onPress: () => void
  children: ReactNode
}) {
  return (
    <UI.Button
      {...messageActionButtonBox}
      data-testid={testID}
      aria-label={label}
      onClick={onPress}
    >
      {children}
    </UI.Button>
  )
})
