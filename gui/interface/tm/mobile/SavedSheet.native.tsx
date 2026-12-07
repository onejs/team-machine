import { One, type SFSymbolName } from 'one'
import { memo, useCallback, useMemo } from 'react'
import { NativeFormSheet } from '../NativeFormSheet.ios'
import { savedPipEnabled, useSavedPipEnabled } from '../savedPipState'
import { FeedList } from './next/FeedList.native'
import { openFocusedChat } from './next/openFocusedChat'

// everything saved from the feed, newest first; a card opens in the pip and a
// swipe unsaves it. the leading bar icon toggles the Saved floating PiP deck.
export const SavedSheet = memo(function SavedSheet({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const savedPipOn = useSavedPipEnabled()
  const close = useCallback(() => onOpenChange(false), [onOpenChange])
  const openChat = useCallback((sessionId: string) => {
    close()
    openFocusedChat(sessionId)
  }, [close])
  const toggleSavedPip = useCallback(() => {
    void One.Haptics.selection()
    savedPipEnabled.set(!savedPipOn)
  }, [savedPipOn])
  const leading = useMemo(() => ({
    testID: 'saved-pip-toggle',
    label: savedPipOn ? 'Hide Floating PiP' : 'Show Floating PiP',
    systemImage: (savedPipOn ? 'pip.fill' : 'pip') as SFSymbolName,
    active: savedPipOn,
    onPress: toggleSavedPip,
  }), [savedPipOn, toggleSavedPip])
  return (
    <NativeFormSheet
      open={open}
      onOpenChange={onOpenChange}
      title="Saved"
      size="large"
      dismiss="done"
      closeTestID="saved-sheet-done"
      leading={leading}
    >
      <FeedList active={open} filter="saved" onOpenChat={openChat} onOpened={close} />
    </NativeFormSheet>
  )
})
