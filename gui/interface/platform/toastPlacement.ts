import { One, style, useSafeAreaInsets } from 'one'
import { column } from '~/interface/layout'

// iPhone stacks toasts top center below the status bar, where a swipe
// dismisses them; pointer platforms stack top right with a close button.
export const TOUCH_DISMISS = One.platform === 'ios'

export function useToastViewportStyle() {
  const top = useSafeAreaInsets().top + 16
  return TOUCH_DISMISS ? style(iosToastViewport, { top }) : pointerToastViewport
}

const pointerToastViewport = style({
  position: 'fixed',
  top: 16,
  right: 16,
  width: 360,
  zIndex: 100000,
})

const iosToastViewport = style(column, {
  position: 'absolute',
  left: 16,
  right: 16,
  alignItems: 'center',
})
