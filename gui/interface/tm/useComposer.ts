import { useEffect, useInsertionEffect, useRef, useState } from 'react'
import type { JSX } from 'one/jsx'
import { IS_LINUX, IS_MACOS } from '~/features/tm/platform'
import { sessionControls, sessionStatus } from '~/features/tm/sessionView'
import type { ConnectionStatus } from '~/features/tm/types'
import { newLocalMessageId } from '~/features/session/sendModel'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { pickAttachmentPaths } from '../platform/filePicker'
import { sendComposerMessage, stageComposerAttachment } from './composerAttachmentQueue'
import { useComposerFileDrop } from './ComposerDesktopActions'
import { getComposerDraft, isPreviewUriStashed, settleComposerSend, stashComposerDraft, useComposerDraft } from './composerDrafts'
import { settleComposerFocus, useComposerFocusRequest } from './composerFocus'
import { readChosenFiles } from './composerFiles'
import {
  appendVoiceDictationNote,
  attachmentKey,
  assignAttachmentMarkers,
  canSubmitComposer,
  composerKeyIntent,
  extractInsertedImagePaths,
  imagePath,
  pathToFileUri,
  removeAttachmentMarker,
  slashCommandMatches,
  textFromSubmitEvent,
  type Attachment,
} from './composerModel'
import { rememberRecentMessage, updateLibraryDraftBody } from './draftLibrary'
import type { MenuAction } from './menuActions'
import { useSendLaterMinutes } from './mobile/sendLaterPref'
import { sendDeliveryChoices, type SendDelivery } from './sendDeliveries'
import { mobileComposerControlAvailable, mobileComposerMode, mobileComposerPlaceholder, type MobileComposerMode } from './mobileComposerModel'
import { DEFAULT_STT_ENGINE } from './sttTypes'
import { useComposerVoice } from './useComposerVoice'
import { useLatestRef, useStableCallback } from './useStableCallback'
import { sessionDisplaySlug } from './workspaceModel'
import type { VoiceAudio, VoicePhase } from './voiceCaptureTypes'

declare global {
  function __peachCall(op: 'linuxPromptAttachmentPath'): Promise<string>
}


export type ComposerProps = {
  session?: SessionRow
  // holds the draft before its session exists: the desktop new chat
  draftId?: string
  connected: boolean
  connectionStatus: ConnectionStatus
  // urgent interrupts the turn in progress; a turn_end hold waits for it to end
  onSubmit: (sessionId: string, text: string, options?: SendDelivery & { messageId?: string }) => Promise<void> | void
  onInterrupt?: () => Promise<void>
  onTranscribeVoice: (audio: VoiceAudio) => Promise<string>
  // set only for a session that has ended
  onResume?: () => Promise<void>
}

// the composer's state and actions; Composer.tsx and Composer.macos.tsx draw it
export function useComposer({
  session,
  draftId,
  connected,
  connectionStatus,
  onSubmit,
  onInterrupt,
  onTranscribeVoice,
  onResume,
}: ComposerProps) {
  const sessionId = session?.id ?? draftId ?? ''
  const { draft, attachments } = useComposerDraft(sessionId)
  const fileUploads = useRef(new Map<Promise<boolean>, string>())
  const waitingToSend = useRef<string | null>(null)
  const [retrySend, setRetrySend] = useState<{ sessionId: string; text: string; id: string; delivery?: SendDelivery }>()
  const [ephemeral, setEphemeral] = useState({
    sessionId,
    attachmentOpen: false,
    attachmentPath: '',
    stopping: false,
    resuming: false,
    controlError: '',
  })
  const activeEphemeral = ephemeral.sessionId === sessionId
    ? ephemeral
    : { sessionId, attachmentOpen: false, attachmentPath: '', stopping: false, resuming: false, controlError: '' }
  const { attachmentOpen, attachmentPath, stopping, resuming, controlError } = activeEphemeral
  const setAttachmentOpen = useStableCallback((open: boolean) =>
    setEphemeral((prev) => ({ ...(prev.sessionId === sessionIdRef.current ? prev : { sessionId: sessionIdRef.current, attachmentOpen: false, attachmentPath: '', stopping: false, resuming: false, controlError: '' }), attachmentOpen: open })),
  )
  const setAttachmentPath = useStableCallback((path: string) =>
    setEphemeral((prev) => ({ ...(prev.sessionId === sessionIdRef.current ? prev : { sessionId: sessionIdRef.current, attachmentOpen: false, attachmentPath: '', stopping: false, resuming: false, controlError: '' }), attachmentPath: path })),
  )
  const setStopping = useStableCallback((next: boolean) =>
    setEphemeral((prev) => ({ ...(prev.sessionId === sessionIdRef.current ? prev : { sessionId: sessionIdRef.current, attachmentOpen: false, attachmentPath: '', stopping: false, resuming: false, controlError: '' }), stopping: next })),
  )
  const setResuming = useStableCallback((next: boolean) =>
    setEphemeral((prev) => ({ ...(prev.sessionId === sessionIdRef.current ? prev : { sessionId: sessionIdRef.current, attachmentOpen: false, attachmentPath: '', stopping: false, resuming: false, controlError: '' }), resuming: next })),
  )
  const setControlError = useStableCallback((next: string) =>
    setEphemeral((prev) => ({ ...(prev.sessionId === sessionIdRef.current ? prev : { sessionId: sessionIdRef.current, attachmentOpen: false, attachmentPath: '', stopping: false, resuming: false, controlError: '' }), controlError: next })),
  )
  const inputRef = useRef<HTMLTextAreaElement | null>(null)
  const fileInputRef = useRef<HTMLInputElement | null>(null)
  // previews restored with a draft are revoked on unmount once sent or removed
  const [restoredPreviewUris] = useState(
    () => new Set(attachments.flatMap((a) => (a.previewUri ? [a.previewUri] : [])))
  )
  const previewUrisRef = useRef(restoredPreviewUris)
  const pendingPreviewUris = useRef(new Set<string>())
  const draftRef = useRef(draft)
  const sessionIdRef = useRef(sessionId)
  useInsertionEffect(() => {
    sessionIdRef.current = sessionId
    draftRef.current = draft
  }, [draft, sessionId])
  // the store is the draft's one copy; voice reads it live across its awaits
  const [liveDraft] = useState(() => ({
    get current() { return getComposerDraft(sessionIdRef.current).draft },
  }))
  const [liveDictated] = useState(() => ({
    get current() { return !!getComposerDraft(sessionIdRef.current).dictatedViaVoice },
  }))
  const [liveAttachments] = useState(() => ({
    get current() { return getComposerDraft(sessionIdRef.current).attachments },
  }))
  const voicePressStart = useRef(0)
  const commandMatches = slashCommandMatches(draft, session?.agent_commands)
  const [commandRow, setCommandRow] = useState(0)
  const selectedCommand = Math.min(commandRow, commandMatches.length - 1)
  function completeCommand(name: string) {
    updateDraft(`/${name} `)
    setCommandRow(0)
    inputRef.current?.focus()
  }

  const controls = session ? sessionControls(session) : undefined
  const mode = mobileComposerMode(session, draft.trim())
  const textControlAvailable = mobileComposerControlAvailable(session, mode)
  // an empty draft leaves send at full strength and a press does nothing; only a
  // closed channel dims it. demo data presents an open channel that never sends.
  const sendAvailable = (connected || connectionStatus === 'fixture') && textControlAvailable
  const canSend = connected && sendAvailable && (!!draft.trim() || attachments.length > 0)
  const activeTurn = !!session && (sessionStatus(session) === 'working' || session.awaiting_answer)
  const showStop = connected && !!onInterrupt && !!controls?.stop && activeTurn
  const generating = showStop && !stopping
  const sendLaterDelay = useSendLaterMinutes()
  const error = controlError
  const sendStatus = sendStateLabel(connected, textControlAvailable, mode)
  const submitStateRef = useLatestRef({ connected, textControlAvailable })

  const submitRef = useRef<(eventOrText?: unknown, delivery?: SendDelivery) => void>(() => {})

  function submit(eventOrText?: unknown, delivery?: SendDelivery) {
    const submittedText = textFromSubmitEvent(eventOrText)
    const uploads = [...fileUploads.current].filter(([, target]) => target === sessionId).map(([upload]) => upload)
    if (uploads.length) {
      if (waitingToSend.current === sessionId) return
      waitingToSend.current = sessionId
      void Promise.all(uploads).then((uploaded) => {
        if (waitingToSend.current === sessionId) waitingToSend.current = null
        if (sessionIdRef.current === sessionId && uploaded.every(Boolean)) submitRef.current(submittedText, delivery)
      })
      return
    }
    const previous = getComposerDraft(sessionId)
    const text = submittedText ?? previous.draft
    const state = submitStateRef.current
    if (
      !canSubmitComposer({
        text,
        attachments: previous.attachments,
        connected: state.connected,
        disabled: false,
        sending: false,
        textControlAvailable: state.textControlAvailable,
      })
    ) return

    const payloadText = previous.dictatedViaVoice ? appendVoiceDictationNote(text) : text
    const previews = previous.attachments.flatMap((attachment) => attachment.previewUri ? [attachment.previewUri] : [])
    for (const uri of previews) pendingPreviewUris.current.add(uri)
    const sent = { ...previous, draft: text }
    rememberRecentMessage(text, { sessionSlug: session && sessionDisplaySlug(session) })
    stashComposerDraft(sessionId, { draft: '', attachments: [] })
    const cleared = getComposerDraft(sessionId)
    setControlError('')
    let attempt: typeof retrySend
    setRetrySend(undefined)
    void sendComposerMessage(
      sessionId, payloadText, previous.attachments, previous.attachments,
      (target, payload) => {
        attempt = retrySend?.sessionId === target && retrySend.text === payload && !delivery
          ? retrySend
          : { sessionId: target, text: payload, id: newLocalMessageId(target), delivery }
        return onSubmit(target, payload, { ...attempt.delivery, messageId: attempt.id })
      }
    ).then(() => settleComposerSend(sessionId, sent, cleared, true)).catch((err: unknown) => {
      settleComposerSend(sessionId, sent, cleared, false)
      if (sessionIdRef.current === sessionId) {
        const reason = err instanceof Error ? err.message : String(err)
        if (attempt && getComposerDraft(sessionId).draft === sent.draft) setRetrySend(attempt)
        setControlError(attempt ? `Acceptance unconfirmed. ${reason}` : reason)
      }
    }).finally(() => {
      for (const uri of previews) {
        pendingPreviewUris.current.delete(uri)
        if (!isPreviewUriStashed(uri)) revokePreviewUri(uri, previewUrisRef.current)
      }
    })
  }

  function writeDraft(text: string, dictatedViaVoice?: boolean) {
    const current = getComposerDraft(sessionId)
    stashComposerDraft(sessionId, { ...current, draft: text, dictatedViaVoice: dictatedViaVoice ?? current.dictatedViaVoice })
    if (current.libraryDraftId) updateLibraryDraftBody(current.libraryDraftId, text)
  }

  function updateDraft(text: string) {
    if (retrySend?.sessionId === sessionId) setRetrySend(undefined)
    if (IS_MACOS || IS_LINUX) {
      const current = getComposerDraft(sessionId)
      const dropped = extractInsertedImagePaths(current.draft, text)
      if (dropped) {
        writeDraft(dropped.draft)
        addNativePaths(dropped.paths, { strippedDraft: dropped.draft, restoreDraft: text })
        return
      }
    }
    writeDraft(text)
    voice.notifyVoiceManualEdit(text)
  }

  function addAttachments(incoming: Attachment[]) {
    const current = getComposerDraft(sessionId).attachments
    const seen = new Set(current.map((item) => attachmentKey(item)))
    const deduped = incoming.filter((item) => {
      const key = attachmentKey(item)
      if (seen.has(key)) return false
      seen.add(key)
      return true
    })
    if (!deduped.length) return []
    const next = assignAttachmentMarkers([...current, ...deduped])
    const markerText = next.slice(current.length).map((attachment) => attachment.marker).join('\n')
    insertDraftText(markerText, next)
  }

  function addAttachment() {
    const path = attachmentPath.trim()
    if (!path) return
    addAttachments([{ kind: imagePath(path) ? 'image' : 'file', path }])
    setAttachmentPath('')
    setAttachmentOpen(false)
    focusComposerInput()
  }

  function removeAttachment(removed: Attachment) {
    const current = getComposerDraft(sessionId)
    const next = current.attachments.filter((item) => item !== removed)
    stashComposerDraft(sessionId, {
      ...current,
      draft: removeAttachmentMarker(current.draft, removed.marker),
      attachments: next,
    })
    if (removed.previewUri && !isPreviewUriStashed(removed.previewUri)) {
      revokePreviewUri(removed.previewUri, previewUrisRef.current)
    }
  }

  const addFileAttachments = useStableCallback((files: File[]) => {
    if (!files.length || !session) return
    const upload = Promise.allSettled(files.map(async (file) => {
      const uri = URL.createObjectURL(file)
      try {
        const uploaded = await stageComposerAttachment({
          sessionId, uri, blob: file, name: file.name, type: file.type,
        })
        previewUrisRef.current.add(uri)
        return uploaded
      } catch (error) {
        URL.revokeObjectURL(uri)
        throw error
      }
    })).then((results) => {
      const next = results.flatMap((result) => result.status === 'fulfilled' ? [result.value] : [])
      if (next.length) addAttachments(next)
      const failed = results.find((result) => result.status === 'rejected')
      if (sessionIdRef.current === sessionId) {
        if (failed) setControlError(String(failed.reason))
        focusComposerInput()
      }
      return !failed
    })
    fileUploads.current.set(upload, sessionId)
    void upload.then(() => fileUploads.current.delete(upload))
  })

  function pickFiles() {
    fileInputRef.current?.click()
  }

  const addNativePaths = useStableCallback((
    paths: string[],
    fallback?: { strippedDraft: string; restoreDraft: string },
  ) => {
    const clean = paths.map((path) => path.trim()).filter(Boolean)
    if (!clean.length) return
    setAttachmentOpen(false)
    if (!session) {
      addAttachments(clean.map((path) => ({ kind: imagePath(path) ? 'image' : 'file', path })))
      focusComposerInput()
      return
    }
    const upload = Promise.allSettled(clean.map((path) => {
      const uri = pathToFileUri(path)
      const name = path.split(/[\\/]/).pop() || 'attachment'
      return stageComposerAttachment({ sessionId, uri, name })
    })).then((results) => {
      const next = results.flatMap((result) => result.status === 'fulfilled' ? [result.value] : [])
      if (next.length) addAttachments(next)
      const failed = results.find((result) => result.status === 'rejected')
      if (!next.length && failed && fallback) {
        const current = getComposerDraft(sessionId)
        if (current.draft === fallback.strippedDraft) {
          stashComposerDraft(sessionId, { ...current, draft: fallback.restoreDraft })
        }
      }
      if (sessionIdRef.current === sessionId) {
        if (failed) setControlError(String(failed.reason))
        focusComposerInput()
      }
      return !failed
    })
    fileUploads.current.set(upload, sessionId)
    void upload.then(() => fileUploads.current.delete(upload))
  })

  useComposerFileDrop(inputRef, addNativePaths, true)

  async function promptNativePath() {
    const path = (await __peachCall('linuxPromptAttachmentPath')).trim()
    if (path) addNativePaths([path])
  }

  async function pickNativeFiles() {
    setControlError('')
    try {
      const paths = await pickAttachmentPaths()
      if (!paths.length) return
      addNativePaths(paths)
    } catch (err) {
      setControlError(err instanceof Error ? err.message : String(err))
    }
  }

  const onFileInputChange: JSX.IntrinsicElements['input']['onChange'] = ({ currentTarget: input }) => {
    addFileAttachments(readChosenFiles(input))
    input.value = ''
    setAttachmentOpen(false)
    focusComposerInput()
  }

  function insertDraftText(inserted: string, attachments: Attachment[]) {
    const current = getComposerDraft(sessionId)
    const selection = inputSelection()
    const start = selection?.start ?? current.draft.length
    const end = selection?.end ?? start
    const before = current.draft.slice(0, start)
    const after = current.draft.slice(end)
    const prefix = before && !/[\s([{]$/.test(before) ? ' ' : ''
    const suffix = after && !/^[\s)\]}.,;:!?]/.test(after) ? ' ' : ''
    const next = `${before}${prefix}${inserted}${suffix}${after}`
    stashComposerDraft(sessionId, { ...current, draft: next, attachments })
    setTimeout(() => {
      const node = inputRef.current
      if (!node || sessionIdRef.current !== sessionId) return
      const cursor = before.length + prefix.length + inserted.length
      node.setSelectionRange(cursor, cursor)
    }, 0)
  }

  function inputSelection() {
    const node = inputRef.current
    if (!node) return undefined
    return { start: node.selectionStart, end: node.selectionEnd }
  }

  const onDraftKeyPress: JSX.IntrinsicElements['textarea']['onKeyDown'] = (event) => {
    const { key, shiftKey, metaKey, ctrlKey } = event
    const isComposing = event.nativeEvent.isComposing
    if (commandMatches.length && !isComposing && !shiftKey && !metaKey && !ctrlKey) {
      if (key === 'ArrowUp' || key === 'ArrowDown') {
        event.preventDefault()
        const step = key === 'ArrowUp' ? -1 : 1
        setCommandRow((selectedCommand + step + commandMatches.length) % commandMatches.length)
        return
      }
      if (key === 'Tab' || key === 'Enter') {
        event.preventDefault()
        completeCommand(commandMatches[selectedCommand]!.name)
        return
      }
      if (key === 'Escape') {
        event.preventDefault()
        updateDraft('')
        return
      }
    }
    if (key === 'Escape' && generating) {
      event.preventDefault()
      void stopSession()
      return
    }
    const intent = composerKeyIntent({
      key,
      shiftKey,
      metaKey,
      ctrlKey,
      isComposing,
      web: true,
      desktop: IS_MACOS,
    })
    if (intent === 'blur') {
      event.preventDefault()
      scheduleComposerBlur()
      return
    }
    if (intent !== 'submit') return
    event.preventDefault()
    void submit()
  }

  function scheduleComposerBlur() {
    setTimeout(blurComposerInput, 0)
  }

  function blurComposerInput() {
    inputRef.current?.blur()
  }

  function focusComposerInput() {
    inputRef.current?.focus()
  }

  useComposerFocusRequest((targetId) => {
    if (targetId !== sessionIdRef.current) return
    settleComposerFocus(targetId)
    inputRef.current?.focus()
    requestAnimationFrame(() => {
      if (sessionIdRef.current === targetId) inputRef.current?.focus()
    })
  }, sessionId)

  async function stopSession() {
    if (!generating || !onInterrupt) return
    setStopping(true)
    setControlError('')
    try {
      await onInterrupt()
    } catch (err) {
      setControlError(err instanceof Error ? err.message : String(err))
    }
    setStopping(false)
  }

  async function resumeSession() {
    if (!onResume || resuming) return
    setResuming(true)
    setControlError('')
    try {
      await onResume()
    } catch (err) {
      setControlError(err instanceof Error ? err.message : String(err))
    }
    setResuming(false)
  }

  const voice = useComposerVoice({
    sessionId,
    hasSendTarget: !!sessionId,
    canOpenVoiceBase: connected && !!sessionId,
    refuseVoiceStart: () => false,
    sttEngine: DEFAULT_STT_ENGINE,
    customDictionary: [],
    draftRef: liveDraft,
    draftDictatedViaVoiceRef: liveDictated,
    attachmentsRef: liveAttachments,
    sessionIdRef,
    inputRef,
    updateDraft: writeDraft,
    submitText: async (text) => submit(text),
    setControlError,
    transcribe: onTranscribeVoice,
  })
  const voicePhase: VoicePhase = voice.voicePhase

  useEffect(() => {
    if (!connected || !controlError.toLowerCase().includes('connect daemon')) return
    setControlError('')
  }, [connected, controlError])

  useInsertionEffect(() => {
    submitRef.current = submit
  })

  useEffect(() => {
    return () => {
      // a stashed attachment still shows its preview after remount.
      previewUrisRef.current.forEach((uri) => {
        if (!pendingPreviewUris.current.has(uri) && !isPreviewUriStashed(uri)) {
          revokePreviewUri(uri, previewUrisRef.current)
        }
      })
    }
  }, [])

  return {
    sessionId,
    draft,
    draftRef,
    attachments,
    inputRef,
    fileInputRef,
    error,
    retry: error && canSend && retrySend?.sessionId === sessionId ? () => submit() : undefined,
    placeholder: mobileComposerPlaceholder({ connectionStatus, hasSendTarget: !!sessionId, session, textControlAvailable, mode }),
    // the session takes no input on this channel, so the field reads as inert
    inert: connected && !textControlAvailable,
    updateDraft,
    onDraftKeyDown: onDraftKeyPress,
    commands: { matches: commandMatches, selected: selectedCommand, complete: completeCommand },
    stop: showStop ? {
      available: true,
      enabled: generating,
      stop: true,
      label: stopping ? 'Stopping turn' : 'Stop turn',
      press: () => void stopSession(),
    } satisfies ComposerButton : undefined,
    send: {
      available: sendAvailable,
      enabled: canSend,
      label: `${sendStatus} message`,
      press: () => void submit(),
      // holding or right-clicking send picks when it lands
      deliveries: session && session.exited_at_ms == null && sendAvailable
        ? sendDeliveryChoices(sendLaterDelay).map(({ id, title, delivery }): MenuAction => ({
            id,
            title,
            disabled: !canSend,
            onSelect: () => submit(undefined, delivery()),
          }))
        : undefined,
    } satisfies ComposerButton,
    resume: onResume ? () => void resumeSession() : undefined,
    voice: {
      phase: voicePhase,
      recording: voice.voiceRecording,
      busy: voice.voiceBusy,
      visuallyActive: voice.voiceVisuallyActive,
      transcribing: voicePhase === 'stopping',
      disabled: voice.voiceButtonDisabled,
      label: voiceAriaLabel(connected, voice.voiceAvailable, voicePhase),
      pressIn: voice.handleVoicePressIn,
      pressOut: voice.handleVoicePressOut,
      // a bare pointer reports no duration, so its release measures the hold
      pointerDown: () => {
        voicePressStart.current = Date.now()
        voice.handleVoicePressIn()
      },
      pointerUp: () => voice.handleVoicePressOut(Date.now() - voicePressStart.current),
      toggle: voice.handleVoiceAccessibilityPress,
      cancel: () => void voice.cancelVoice(),
    },
    attachment: {
      open: attachmentOpen,
      setOpen: setAttachmentOpen,
      path: attachmentPath,
      setPath: setAttachmentPath,
      add: addAttachment,
      remove: removeAttachment,
      pickFiles,
      addFiles: addFileAttachments,
      pickNativeFiles: () => void pickNativeFiles(),
      promptNativePath: () => void promptNativePath(),
      onFileInputChange,
    },
    setControlError,
  }
}
export type ComposerButton = {
  available: boolean
  enabled: boolean
  stop?: boolean
  label: string
  press: () => void
  deliveries?: MenuAction[]
}

export type ComposerModel = ReturnType<typeof useComposer>

function revokePreviewUri(uri: string, tracked: Set<string>) {
  tracked.delete(uri)
  if (typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
    URL.revokeObjectURL(uri)
  }
}

function voiceAriaLabel(connected: boolean, recorderAvailable: boolean, phase: VoicePhase) {
  if (phase === 'recording') return 'Stop voice recording'
  if (phase === 'stopping') return 'Transcribing'
  if (!connected) return 'Voice unavailable'
  if (!recorderAvailable) return 'Voice recording unavailable'
  return 'Hold to push-to-talk, tap to toggle recording'
}

function sendStateLabel(connected: boolean, controlAvailable: boolean, mode: MobileComposerMode) {
  if (!connected) return 'Offline'
  if (!controlAvailable) return 'Unavailable'
  return mode
}
