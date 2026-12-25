import { One } from 'one'
import { useStableCallback } from './useStableCallback'
import { createContext, memo, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef } from 'react'
import { style } from 'one'
import { useGesture } from 'one/gestures'
import { Values } from 'one/values'
import { Portal } from '~/interface/platform/overlayPortals'
import { recordPacedDiagnosticEvent } from '~/features/tm/diagnostics'
import { useTeamMachineCommands } from '~/features/tm/store'
import { deliverReply } from './replyDelivery'
import { PipContentBar, PipControlBand } from './PipControlBand.native'
import { DONE_MESSAGE, STOP_HERE_MESSAGE, YOU_DO_IT_MESSAGE } from './composerReactions'
import { PipReplyComposer } from './PipReplyComposer.native'
import { useSharedMobileComposerEngagement } from './SharedMobileComposer'
import { openMobileChat } from './mobile/openMobileChat'
import { useSession } from '~/features/session/useSession'
import { measurePipMarker } from './PipNativeEffects'
import { CLOSE_MS, useFloatingPipRow } from './useFloatingPipRow'
import { pipPullProgress } from './pipMotion'
import { FloatingPipCard } from './FloatingPipCard.native'
import {
  PULL_DETACH_DISTANCE,
  deckActionsCompact,
  pipDeckHost,
  DECK_COMPOSER_CARD_INSET,
  DECK_COMPOSER_SIDE_INSET,
  deckExpandedFrame,
  sharedItemReply,
  type CardSide,
  type FloatingPipStackPosition,
  type PipDeckActions,
} from './floatingPipStack'
import {
  type Insets,
  type Screen,
} from './floatingCardGeometry'

// a screen hid the deck (usePipHidden): the shared reply composer the band places hides with it.
export const PipDeckHiddenContext = createContext(false)

export const FloatingDeckBand = memo(function FloatingDeckBand({
  screen,
  dockInsets,
  beside,
  pos,
  stackKey,
  stackCount,
  actions,
  onPage,
  onArchive,
  onClearAll,
  onRestoreLast,
  cardId,
}: {
  screen: Screen
  dockInsets: Insets
  beside?: CardSide
  pos: FloatingPipStackPosition
  stackKey: number
  stackCount: number
  actions: PipDeckActions
  onPage: (direction: 1 | -1) => void
  onArchive: (id: string, durable: boolean) => void
  onClearAll?: () => void
  onRestoreLast?: () => void
  cardId: string
}) {
  const commands = useTeamMachineCommands()
  const ef = useMemo(() => deckExpandedFrame(screen, dockInsets, beside), [screen, dockInsets, beside])
  const closeCard = useCallback(() => onArchive(cardId, false), [onArchive, cardId])
  // sideways throws page the deck; the X runs the drop. no downward throw.
  const { rowPan, archive: close } = useFloatingPipRow({
    enabled: true,
    stackKey,
    pos,
    screen,
    cardWidth: ef.w,
    stackCount,
    onPage,
    onArchive: closeCard,
  })
  // Rapid Clear taps each clear one card. A Clear plays a drop before the deck
  // removes the card, and while that drop is in flight the row swallows a
  // second one — so every other fast tap died. Taps during the flight queue
  // here instead, and the commit that presents the next card drains one tap:
  // each card still plays its own drop, and no tap is lost. A swallowed start
  // keeps its tap queued rather than wedging the queue: the next tap or commit
  // retries it.
  const pendingClears = useRef<{ started: number; voiceActive: boolean; sinceVoiceMs: number | null; dictationMs: number | null }[]>([])
  const finishMeasurement = useRef<(() => void) | null>(null)
  useLayoutEffect(() => () => {
    finishMeasurement.current?.()
    finishMeasurement.current = null
  }, [stackKey])
  const clearBusy = useRef(false)
  const voiceChangedAt = useRef(0)
  const lastDictationMs = useRef<number | null>(null)
  const pumpClears = useStableCallback(() => {
    const tap = pendingClears.current[0]
    if (clearBusy.current || !tap) return
    const { started, voiceActive, sinceVoiceMs, dictationMs } = tap
    let tapToArchiveMs: number | null = null
    const archiveCard = () => {
      tapToArchiveMs = Math.round(performance.now() - started)
      onArchive(cardId, true)
    }
    const zoomed = !!actions.zoomBack?.(archiveCard)
    if (!zoomed && !close(archiveCard)) return
    const marker = zoomed ? null : measurePipMarker(CLOSE_MS).catch(() => null)
    const removal = new Promise<number | null>((resolve) => {
      finishMeasurement.current = () => resolve(tapToArchiveMs === null ? null : Math.round(performance.now() - started))
    })
    pendingClears.current.shift()
    clearBusy.current = true
    // the close runs off the main thread, so its record says whether the main thread kept pace.
    recordPacedDiagnosticEvent('share.pip_close', 700, async () => ({
      presentationMarker: await marker,
      tapToRemovalCommitMs: await removal,
      zoomed,
      stackCount,
      voiceActive,
      sinceVoiceMs,
      dictationMs,
      tapToArchiveMs,
    }))
  })
  const archive = useStableCallback(() => {
    const started = performance.now()
    const voiceActive = lastEngagement.current.voiceActive
    const sinceVoiceMs = voiceChangedAt.current ? Math.round(started - voiceChangedAt.current) : null
    const dictationMs = voiceActive ? sinceVoiceMs : lastDictationMs.current
    pendingClears.current.push({ started, voiceActive, sinceVoiceMs, dictationMs })
    pumpClears()
  })
  // the commit that presents the next card also hands the row's single-flight
  // guard to that card, so it is the frame that clears the queue's busy flag
  // and starts the next queued drop with live closures.
  useEffect(() => {
    clearBusy.current = false
    pumpClears()
  }, [stackKey, pumpClears])

  // replies go to the session that shared the presented card. a card nobody
  // shared (a site the user opened) has no session, so it gets no composer. a
  // card that routes its own replies (an agent card answering a question) takes
  // replies and reactions through that route instead.
  const { chatSessionId, reply, getPlaybackTime, subject, copyText } = actions
  // the playhead when the current comment BEGAN (first dictation or keystroke),
  // not when it was sent: the video keeps playing while the user talks, so a
  // send-time sample trails the scene he meant by the whole dictation.
  const engagement = useSharedMobileComposerEngagement()
  const begunPlayback = useRef<{ sessionId: string; seconds: number | undefined; voice: boolean } | null>(null)
  const lastEngagement = useRef({ engaged: false, hasContent: false, voiceActive: false })
  useEffect(() => {
    const previous = lastEngagement.current
    if (engagement.voiceActive !== previous.voiceActive) {
      const now = performance.now()
      if (previous.voiceActive) lastDictationMs.current = Math.round(now - voiceChangedAt.current)
      voiceChangedAt.current = now
    }
    lastEngagement.current = {
      engaged: engagement.engaged,
      hasContent: engagement.hasContent,
      voiceActive: engagement.voiceActive,
    }
    if (!engagement.engaged) {
      begunPlayback.current = null
      return
    }
    if (!chatSessionId || engagement.sessionId !== chatSessionId) return
    // clearing the draft abandons the comment in progress, so the next
    // content starts a new begin. idle voice only: an empty interim
    // flickering mid-dictation must not drop the dictation-start sample.
    if (!engagement.hasContent && previous.hasContent && !engagement.voiceActive) {
      begunPlayback.current = null
    }
    // a comment begins on focus, on fresh content after a send (back-to-back
    // comments never disengage), or on a new dictation over a kept draft. a
    // transcript landing mid-dictation is content arriving on an already-begun
    // comment, not a new begin, so it keeps the dictation-start sample.
    const voiceBegan = engagement.voiceActive && !previous.voiceActive
    const kept = begunPlayback.current
    const keptVoiceBegin = kept?.sessionId === chatSessionId && kept.voice
    const began =
      (engagement.engaged && !previous.engaged) ||
      voiceBegan ||
      ((engagement.hasContent && !previous.hasContent) && !keptVoiceBegin)
    if (!began) return
    begunPlayback.current = { sessionId: chatSessionId, seconds: getPlaybackTime?.(), voice: voiceBegan }
  }, [chatSessionId, engagement, getPlaybackTime])
  const sendReply = useCallback(
    (text: string) => {
      if (reply) return reply(text)
      if (chatSessionId) {
        const begun = begunPlayback.current
        const seconds = begun?.sessionId === chatSessionId ? begun.seconds : getPlaybackTime?.()
        const payload = sharedItemReply(subject, text, seconds)
        const sent = deliverReply(commands, chatSessionId, payload)
        // the begin sample lives with its draft: a failed send keeps the
        // draft, so the retry is the same comment and keeps its begin. clear
        // only once delivery succeeds, and only the sample this send used.
        void Promise.resolve(sent).then(
          () => {
            if (begunPlayback.current === begun) begunPlayback.current = null
          },
          () => {},
        )
        return sent
      }
    },
    [chatSessionId, commands, reply, subject, getPlaybackTime]
  )
  const approve = useCallback(() => {
    if (!actions.approvalMessage) return
    if (reply) void Promise.resolve(reply(actions.approvalMessage)).catch(() => {})
    else if (chatSessionId) void commands.sendMessageToSession(chatSessionId, actions.approvalMessage)
  }, [actions, chatSessionId, commands, reply])
  const reject = useCallback(() => {
    if (!actions.rejectionMessage) return
    if (reply) void Promise.resolve(reply(actions.rejectionMessage)).catch(() => {})
    else if (chatSessionId) void commands.sendMessageToSession(chatSessionId, actions.rejectionMessage)
  }, [actions, chatSessionId, commands, reply])
  const done = useCallback(() => {
    void Promise.resolve(sendReply(DONE_MESSAGE)).catch(() => {})
  }, [sendReply])
  const youDoIt = useCallback(() => {
    void Promise.resolve(sendReply(YOU_DO_IT_MESSAGE)).catch(() => {})
  }, [sendReply])
  const stopHere = useCallback(() => {
    void Promise.resolve(sendReply(STOP_HERE_MESSAGE)).catch(() => {})
  }, [sendReply])
  // the chat is a full-screen route: dock first, or the expanded card covers the
  // conversation you just opened.
  const openChat = useCallback(() => {
    if (!chatSessionId) return
    actions.minimize()
    void openMobileChat(chatSessionId)
  }, [actions, chatSessionId])
  // a card that routes its own replies (a question from a sessionless watcher
  // thread) can be replied to even with no chat session.
  const canReply = !!reply || !!chatSessionId
  const deckHidden = useContext(PipDeckHiddenContext)
  const { session: chatSession } = useSession(reply || deckHidden ? undefined : chatSessionId)
  const copy = useCallback(() => {
    if (copyText === undefined) return
    void One.Clipboard.setString(copyText)
    void One.Haptics.impact('soft')
  }, [copyText])

  const { archiveKey, archiveProgress, frontMorph, pullY } = pos
  const effectiveMorph = useMemo(() => {
    const { add, clamp, max, multiply, subtract } = Values
    const engagedPull = max(subtract(pullY, PULL_DETACH_DISTANCE), 0)
    return clamp(add(frontMorph, multiply(pipPullProgress(engagedPull), 0.7)), 0, 1)
  }, [frontMorph, pullY])
  const bandMotion = useMemo(() => {
    const { derive, multiply, subtract } = Values
    const archivesLast = derive(() => Number(stackCount === 1 && archiveKey.get() === stackKey))
    const leaving = subtract(1, multiply(archivesLast, archiveProgress))
    return { opacity: multiply(subtract(1, effectiveMorph), leaving) }
  }, [archiveKey, archiveProgress, effectiveMorph, stackCount, stackKey])
  const bandRef = useGesture(rowPan)
  const { onOpen, openLabel, onDownload, onSave, saved, browser } = actions
  const barActions = useMemo(() => deckActionsCompact(screen) ? undefined : (
    <PipControlBand bar onCopy={copyText === undefined ? undefined : copy} onOpen={onOpen} openLabel={openLabel} onDownload={onDownload} onSave={onSave} saved={saved} browser={browser} />
  ), [browser, copy, copyText, onDownload, onOpen, onSave, openLabel, saved, screen])
  const actionsHost = pipDeckHost(stackKey, 'actions')

  return (
    <>
      <Portal hostName={actionsHost} name={actionsHost}>
        <div
          ref={bandRef}
          className="tm-pip-deck-band"
          style={{ pointerEvents: 'auto' }}
          motion={bandMotion}
        >
          <PipControlBand
            compact={deckActionsCompact(screen)}
            onArchive={archive}
            archiveLabel={actions.archiveLabel}
            onMinimize={actions.minimize}
            onRestoreLast={onRestoreLast}
            onCopy={copyText === undefined ? undefined : copy}
            onOpen={actions.onOpen}
            openLabel={actions.openLabel}
            onDownload={actions.onDownload}
            onSave={actions.onSave}
            saved={actions.saved}
            onOpenChat={chatSessionId ? openChat : undefined}
            onClearAll={onClearAll}
            browser={actions.browser}
          />
        </div>
      </Portal>
      {canReply && !deckHidden ? (
        <PipReplyComposer
          host={pipDeckHost(stackKey, 'reply')}
          active
          hidden={false}
          morphProgress={effectiveMorph}
          // inside the card, at the bottom of its content (see DECK_COMPOSER_CARD_INSET).
          lift={screen.h - (ef.y + ef.h) + DECK_COMPOSER_CARD_INSET}
          sideInset={beside ? DECK_COMPOSER_CARD_INSET : DECK_COMPOSER_SIDE_INSET}
          frameLeftInset={beside ? ef.x : dockInsets.left}
          frameRightInset={beside ? screen.w - ef.x - ef.w : dockInsets.right}
          sessionId={actions.replyOnly ? cardId : chatSessionId}
          session={reply ? undefined : chatSession}
          replyReady={actions.replyReady}
          restActions={barActions}
          onSend={sendReply}
          onApprove={actions.approvalMessage ? approve : undefined}
          onReject={actions.rejectionMessage ? reject : undefined}
          onDone={actions.replyOnly ? undefined : done}
          onYouDoIt={actions.replyOnly ? undefined : youDoIt}
          onStopHere={actions.replyOnly ? undefined : stopHere}
        />
      ) : deckHidden || !barActions ? null : (
        <Portal hostName={pipDeckHost(stackKey, 'reply')} name={pipDeckHost(stackKey, 'reply')}>
          <div className="tm-pip-deck-band" style={{ pointerEvents: 'box-none' as never }} motion={bandMotion}><PipContentBar>{barActions}</PipContentBar></div>
        </Portal>
      )}
    </>
  )
})
