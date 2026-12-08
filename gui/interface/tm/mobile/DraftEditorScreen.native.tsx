import { One, useNavigation, useRouter, style } from 'one'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Alert } from '~/interface/platform/alert'
import { useSafeAreaInsets } from 'one'
import { Values, useKeyboardValues } from 'one/values'
import { ArrowUpIcon } from '~/interface/icons/phosphor/ArrowUpIcon'
import { CheckIcon } from '~/interface/icons/phosphor/CheckIcon'
import { TrashIcon } from '~/interface/icons/phosphor/TrashIcon'
import { getComposerDraft, stashComposerDraft } from '../composerDrafts'
import {
  deleteLibraryDraft,
  getLibraryDraft,
  updateLibraryDraftBody,
  useDraftLibraryHydrated,
} from '../draftLibrary'
import { GlassIconButton } from '../GlassIconButton'
import { navigateBack } from './navBack'
import { column, fill } from '~/interface/layout'
import { useLatestRef } from '../useStableCallback'

const mobileDraftEditor = style(column, fill, { backgroundColor: 'var(--color1)' })

const draftEditorContent = style(column, fill)

const draftEditorInput = style(fill, {
  display: 'block',
  boxSizing: 'border-box',
  width: '100%',
  margin: 0,
  paddingLeft: 22,
  paddingRight: 22,
  border: 0,
  backgroundColor: 'transparent',
  fontSize: 18,
  lineHeight: '27px',
  fontWeight: '400',
  color: 'var(--color12)',
  caretColor: 'var(--color12)',
  '--tm-field-placeholder': 'var(--color8)',
})

const draftEditorBar = style(column, { position: 'absolute', left: 0, right: 0, bottom: 0 })

const draftEditorActions = style(column, {
  flexDirection: 'row',
  alignItems: 'center',
  justifyContent: 'space-between',
  paddingLeft: 30,
  paddingRight: 30,
})

// The full-screen writing surface for a saved draft. Deliberately chrome-free: no
// header, no labels — the text runs edge to edge under the status bar and the only
// controls are three glass buttons floating above the keyboard. Trash · save ·
// hand back to the composer.
//
// The body autosaves into the draft library on every keystroke, so a swipe-back
// loses nothing and "save" is purely "close".

const ICON_ROW_HEIGHT = 56
const BAR_KEYBOARD_PAD = 8
const ACTION_SIZE = 46

// what the editor does to the draft + the composer when it goes away. `save` is
// the default because swiping back is a save, not a discard.
type CloseMode = 'save' | 'trash' | 'send'

export function DraftEditorScreen({
  draftId,
  sessionId,
}: {
  draftId: string
  // the composer this draft hands back to. '' is the overview's new-chat composer.
  sessionId: string
}) {
  const router = useRouter()
  const navigation = useNavigation()
  const insets = useSafeAreaInsets()
  const keyboardHeight = useKeyboardValues().height
  // Latch the draft into state instead of reading the library every render: the
  // delete this screen performs on its way out would otherwise read as "the draft
  // vanished" and pop a second card off the stack.
  const hydrated = useDraftLibraryHydrated()
  const [initial, setInitial] = useState(() => getLibraryDraft(draftId))
  const [body, setBody] = useState(() => initial?.body ?? '')
  const bodyRef = useLatestRef(body)

  // finalize runs exactly once per screen, from whichever came first: an icon tap
  // or the back gesture.
  const finalizedRef = useRef(false)

  // Adopt the draft late, or pop if it genuinely is not there. The library loads
  // from sqlite asynchronously, so before hydration an empty library means "not
  // read yet", NOT "deleted" — deciding on it would bounce a cold deep-link
  // straight back out. One-shot: in dev StrictMode runs this twice, and a second
  // navigateBack would pop the card underneath us.
  const poppedRef = useRef(false)
  useEffect(() => {
    if (initial || poppedRef.current) return
    const found = getLibraryDraft(draftId)
    if (found) {
      setInitial(found)
      setBody(found.body)
      return
    }
    if (!hydrated) return
    poppedRef.current = true
    // this pop never reaches `beforeRemove`'s finalize, and a composer left bound
    // to an id with no draft behind it shows a dead "Draft N" chip — so unbind it
    // here rather than leaving that for a listener that is not attached yet.
    finalizedRef.current = true
    const composer = getComposerDraft(sessionId)
    if (composer.libraryDraftId === draftId) {
      stashComposerDraft(sessionId, {
        draft: composer.draft,
        attachments: composer.attachments,
        dictatedViaVoice: false,
      })
    }
    navigateBack(router)
  }, [draftId, hydrated, initial, router, sessionId])

  // Every keystroke goes to the library AND, when the composer is holding this
  // same draft, to the composer buffer. Both are persisted, so syncing the composer
  // only at close left a window where a force-quit stranded its older text on disk;
  // relaunching then showed the stale copy, and editing it wrote that back over the
  // newer body. Keeping them in step per keystroke removes the window rather than
  // reconciling it afterwards. The composer is unmounted while this screen is up,
  // so this is a map write with no listeners, not a re-render.
  const writeThrough = useCallback(
    (text: string) => {
      updateLibraryDraftBody(draftId, text)
      const composer = getComposerDraft(sessionId)
      if (composer.libraryDraftId !== draftId) return
      stashComposerDraft(sessionId, {
        draft: text,
        attachments: composer.attachments,
        dictatedViaVoice: false,
        libraryDraftId: draftId,
      })
    },
    [draftId, sessionId]
  )

  const finalize = useCallback(
    (mode: CloseMode) => {
      if (finalizedRef.current) return
      finalizedRef.current = true
      const text = bodyRef.current
      const composer = getComposerDraft(sessionId)
      // an empty draft is nothing to keep — closing on one removes it so the
      // library never fills with untouched "Draft N" rows.
      const discard = mode === 'trash' || !text.trim()
      if (discard) {
        deleteLibraryDraft(draftId)
      } else {
        updateLibraryDraftBody(draftId, text)
      }
      if (mode === 'send') {
        // hand the text to the composer bound as this draft, so its send button
        // is the one that actually sends (and clears the draft from the library).
        // its staged attachments are carried through untouched — this screen only
        // ever owned the text.
        stashComposerDraft(sessionId, {
          draft: text,
          attachments: composer.attachments,
          dictatedViaVoice: false,
          libraryDraftId: draftId,
        })
        return
      }
      // the composer is only touched otherwise when it is already holding this
      // exact draft (it was handed back earlier and reopened from its chip) —
      // then it has to follow the edit rather than show stale text.
      if (composer.libraryDraftId !== draftId) return
      stashComposerDraft(sessionId, {
        draft: discard ? '' : text,
        attachments: composer.attachments,
        dictatedViaVoice: false,
        libraryDraftId: discard ? undefined : draftId,
      })
    },
    [bodyRef, draftId, sessionId]
  )

  // A swipe-back is a save, and it has to run the same close logic an icon tap does.
  // It hangs off the navigator's `beforeRemove` event and NOT an unmount cleanup:
  // in dev React StrictMode simulates an unmount right after mount, which fired
  // finalize on a still-empty body — it deleted the freshly created draft and
  // latched finalizedRef, so the real save later did nothing and the draft was
  // silently gone (reproduced on the simulator). `beforeRemove` fires only on an
  // actual pop, gesture or otherwise, so it cannot be faked by an effect replay.
  useEffect(() => {
    const unsubscribe = navigation.addListener('beforeRemove', () => finalize('save'))
    return unsubscribe
  }, [finalize, navigation])

  const close = useCallback(
    (mode: CloseMode) => {
      finalize(mode)
      navigateBack(router)
    },
    [finalize, router]
  )

  const onTrash = useCallback(() => {
    void One.Haptics.impact('soft')
    if (!bodyRef.current.trim()) {
      close('trash')
      return
    }
    Alert.alert('Delete draft?', undefined, [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Delete', style: 'destructive', onPress: () => close('trash') },
    ])
  }, [bodyRef, close])

  const onSave = useCallback(() => {
    void One.Haptics.selection()
    close('save')
  }, [close])

  const onSend = useCallback(() => {
    void One.Haptics.impact('soft')
    close('send')
  }, [close])

  // the writing area shrinks to sit on top of the keyboard so the caret is never
  // underneath it; the icon bar rides the same frame.
  const keyboardMotion = useMemo(() => {
    const { add, greaterThan, max, multiply, subtract } = Values
    const height = max(0, keyboardHeight)
    const restingPad = Math.max(insets.bottom, BAR_KEYBOARD_PAD)
    return {
      content: { paddingBottom: height },
      bar: {
        y: subtract(0, height),
        // the home-indicator inset is only needed while the keyboard is down; once it
        // is up the keyboard already owns that space.
        paddingBottom: add(restingPad, multiply(greaterThan(height, 0), BAR_KEYBOARD_PAD - restingPad)),
      },
    }
  }, [keyboardHeight, insets.bottom])

  const sendable = !!body.trim()

  return (
    <div {...mobileDraftEditor} data-testid="mobile-draft-editor">
      <div {...draftEditorContent} motion={keyboardMotion.content}>
        <textarea
          {...draftEditorInput}
          className={`${draftEditorInput.className} tm-field`}
          data-testid="mobile-draft-editor-input"
          aria-label="Draft"
          value={body}
          onChange={(event) => {
            const text = event.currentTarget.value
            setBody(text)
            writeThrough(text)
          }}
          autoFocus
          placeholder="Write…"
          style={{
            paddingTop: insets.top + 16,
            paddingBottom: ICON_ROW_HEIGHT + Math.max(insets.bottom, BAR_KEYBOARD_PAD) + 24,
          }}
        />
      </div>

      <div {...draftEditorBar} motion={keyboardMotion.bar}>
        <div {...draftEditorActions} style={{ height: ICON_ROW_HEIGHT }}>
          <GlassIconButton label="Delete draft" onPress={onTrash} size={ACTION_SIZE}>
            <TrashIcon size={22} color="red10" />
          </GlassIconButton>
          <GlassIconButton label="Save draft" onPress={onSave} size={ACTION_SIZE}>
            <CheckIcon size={24} color="color11" />
          </GlassIconButton>
          <GlassIconButton
            label="Put draft in the composer"
            onPress={onSend}
            disabled={!sendable}
            size={ACTION_SIZE}
          >
            <ArrowUpIcon size={23} color={sendable ? 'color12' : 'color7'} />
          </GlassIconButton>
        </div>
      </div>
    </div>
  )
}

