import { Stack, useHeaderHeight, useIsFocused, style } from 'one'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { ShareFileViewer } from '~/interface/tm/ShareFileViewer'
import { useShareFileViewerRoute } from '~/interface/tm/useShareFileViewerRoute'
import { column, fill } from '~/interface/layout'

const shareFileScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const shareFileContent = style(column, fill)

// a shared file, pushed under a native navigation bar titled with its name.
export default function ShareFileViewerNativeRoute() {
  const { item, viewUrl, initialContent, onBack, shareId } = useShareFileViewerRoute()
  const isFocused = useIsFocused()
  usePipHidden(isFocused && !!shareId)
  // the bar is translucent and the viewer runs beneath it, so the text starts below it.
  const headerHeight = useHeaderHeight()

  if (!item) return null

  return (
    <div {...shareFileScreen} data-testid="share-file-screen">
      <Stack.Screen options={{ title: item.title }} />
      <div {...shareFileContent} data-testid="share-file-content">
        <ShareFileViewer {...{ item, viewUrl, initialContent, onBack }} showHeader={false} contentTopInset={headerHeight} />
      </div>
    </div>
  )
}
