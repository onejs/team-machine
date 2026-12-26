import { useSafeAreaInsets, useWindowSize } from 'one'

export { useFoldable } from './foldable'

// the Duo's cover display is portrait with its status bar in a column down the
// right edge. it never shows the phone's split layout, so chats open full screen from the plain list.
export function useCoverDisplay() {
  const { width, height } = useWindowSize()
  const sideInset = useSafeAreaInsets().right
  return width <= height && sideInset > 0
}
