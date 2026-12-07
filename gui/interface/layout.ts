import { style } from 'one'
import './layout.css'
import './layout.web.css'

if (process.env.ONE_PLATFORM === 'web' && typeof document !== 'undefined') {
  const root = document.documentElement
  addEventListener('pointerdown', () => root?.setAttribute('data-focus-source', 'pointer'), true)
  addEventListener(
    'keydown',
    (event) => {
      const { key, metaKey, ctrlKey, altKey, target } = event as unknown as KeyboardEvent & { target: Element }
      if (metaKey || ctrlKey || altKey) return
      // arrows in a field move the caret, not focus
      const navigates = key === 'Tab' || (key.startsWith('Arrow') && !target.closest('input, textarea, [contenteditable]'))
      if (navigates) root?.removeAttribute('data-focus-source')
    },
    true,
  )
}

// a flex column that keeps its own size and lets its content shrink
export const column = style({
  display: 'flex',
  flexDirection: 'column',
  boxSizing: 'border-box',
  minHeight: 0,
  minWidth: 0,
  flexShrink: 0,
})

export const row = style(column, { flexDirection: 'row' })

export const text = style({
  display: 'inline',
  boxSizing: 'border-box',
  whiteSpace: 'pre-wrap',
  margin: 0,
})

// takes the free space along its parent's axis
export const fill = style({ flexGrow: 1, flexShrink: 1, flexBasis: 0 })

// covers its nearest positioned ancestor
export const cover = style({ position: 'absolute', top: 0, right: 0, bottom: 0, left: 0 })

// shown only under the touch condition (one.config.ts), or only without it. iOS and
// the Mac know their input, so these matter on the web, where one page serves both
export const touchOnly = style({ display: { default: 'none', touch: 'flex' } })
export const pointerOnly = style({ display: { default: 'flex', touch: 'none' } })
// shown only in a compact (phone width) window, or only outside one
export const compactOnly = style({ display: { default: 'none', compact: 'flex' } })
export const wideOnly = style({ display: { default: 'flex', compact: 'none' } })
// the room a compact window's floating tab bar takes at the bottom, for content
// that scrolls beneath it to end above it
export const tabBarClearance = style({ '--tab-bar-clearance': { default: '0px', compact: '86px' } })
// a scroll's bottom padding that also clears the floating web tab bar inside a tabBarClearance pane
export function clearingTabBar(padding: number) {
  return process.env.ONE_PLATFORM === 'web' ? `calc(${padding}px + var(--tab-bar-clearance, 0px))` : padding
}

// one line, cut with an ellipsis
export const singleLine = style({
  display: 'block',
  maxWidth: '100%',
  overflow: 'hidden',
  textOverflow: 'ellipsis',
  whiteSpace: 'nowrap',
})

// the app's small button: a filled pill that dims when disabled
export const smallButton = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  gap: 'var(--c-space-2)',
  minHeight: 34,
  padding: 'var(--c-space-2) var(--c-space-3)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'transparent',
  borderRadius: 'var(--c-radius-2)',
  userSelect: 'none',
  fontFamily: 'var(--f-family)',
  fontSize: 14,
  lineHeight: '21px',
  fontWeight: '600',
  color: 'var(--color12)',
  backgroundColor: { default: 'var(--color2)', hover: 'var(--color3)', active: 'var(--color4)' },
  opacity: { default: 1, disabled: 0.35 },
})

// a scroll view: takes the free space along its parent's axis and scrolls what overflows.
// content padding goes on an inner element, so it scrolls with the content
export const scrollY = style(column, {
  flexGrow: 1,
  flexShrink: 1,
  overflowX: 'hidden',
  overflowY: 'auto',
})

export const scrollX = style(row, {
  flexGrow: 1,
  flexShrink: 1,
  overflowX: 'auto',
  overflowY: 'hidden',
})

// a scroller that draws no indicator
export const quietScroll = style({ scrollbarWidth: 'none' })

// a line count, cut with an ellipsis; a computed count goes on the element as WebkitLineClamp
export const clamp = style({
  display: '-webkit-box',
  WebkitBoxOrient: 'vertical',
  maxWidth: '100%',
  overflow: 'hidden',
})

export const lines = {
  2: style(clamp, { WebkitLineClamp: 2 }),
  3: style(clamp, { WebkitLineClamp: 3 }),
  4: style(clamp, { WebkitLineClamp: 4 }),
  10: style(clamp, { WebkitLineClamp: 10 }),
}

const sized = style(text, { fontFamily: 'var(--f-family)', color: 'var(--color)' })

// text at each step of the type scale
export const textSize = {
  1: style(sized, {
    fontSize: 'var(--f-size-1)',
    lineHeight: 'var(--f-lineHeight-1)',
    fontWeight: 'var(--f-weight-1)',
    letterSpacing: 'var(--f-letterSpacing-1)',
  }),
  2: style(sized, {
    fontSize: 'var(--f-size-2)',
    lineHeight: 'var(--f-lineHeight-2)',
    fontWeight: 'var(--f-weight-2)',
    letterSpacing: 'var(--f-letterSpacing-2)',
  }),
  3: style(sized, {
    fontSize: 'var(--f-size-3)',
    lineHeight: 'var(--f-lineHeight-3)',
    fontWeight: 'var(--f-weight-3)',
    letterSpacing: 'var(--f-letterSpacing-3)',
  }),
  4: style(sized, {
    fontSize: 'var(--f-size-4)',
    lineHeight: 'var(--f-lineHeight-4)',
    fontWeight: 'var(--f-weight-4)',
    letterSpacing: 'var(--f-letterSpacing-4)',
  }),
  5: style(sized, {
    fontSize: 'var(--f-size-5)',
    lineHeight: 'var(--f-lineHeight-5)',
    fontWeight: 'var(--f-weight-5)',
    letterSpacing: 'var(--f-letterSpacing-5)',
  }),
  6: style(sized, {
    fontSize: 'var(--f-size-6)',
    lineHeight: 'var(--f-lineHeight-6)',
    fontWeight: 'var(--f-weight-6)',
    letterSpacing: 'var(--f-letterSpacing-6)',
  }),
  7: style(sized, {
    fontSize: 'var(--f-size-7)',
    lineHeight: 'var(--f-lineHeight-7)',
    fontWeight: 'var(--f-weight-7)',
    letterSpacing: 'var(--f-letterSpacing-7)',
  }),
  8: style(sized, {
    fontSize: 'var(--f-size-8)',
    lineHeight: 'var(--f-lineHeight-8)',
    fontWeight: 'var(--f-weight-8)',
    letterSpacing: 'var(--f-letterSpacing-8)',
  }),
  9: style(sized, {
    fontSize: 'var(--f-size-9)',
    lineHeight: 'var(--f-lineHeight-9)',
    fontWeight: 'var(--f-weight-9)',
    letterSpacing: 'var(--f-letterSpacing-9)',
  }),
  10: style(sized, {
    fontSize: 'var(--f-size-10)',
    lineHeight: 'var(--f-lineHeight-10)',
    fontWeight: 'var(--f-weight-10)',
    letterSpacing: 'var(--f-letterSpacing-10)',
  }),
  11: style(sized, {
    fontSize: 'var(--f-size-11)',
    lineHeight: 'var(--f-lineHeight-11)',
    fontWeight: 'var(--f-weight-11)',
    letterSpacing: 'var(--f-letterSpacing-11)',
  }),
  12: style(sized, {
    fontSize: 'var(--f-size-12)',
    lineHeight: 'var(--f-lineHeight-12)',
    fontWeight: 'var(--f-weight-12)',
    letterSpacing: 'var(--f-letterSpacing-12)',
  }),
  13: style(sized, {
    fontSize: 'var(--f-size-13)',
    lineHeight: 'var(--f-lineHeight-13)',
    fontWeight: 'var(--f-weight-13)',
    letterSpacing: 'var(--f-letterSpacing-13)',
  }),
  14: style(sized, {
    fontSize: 'var(--f-size-14)',
    lineHeight: 'var(--f-lineHeight-14)',
    fontWeight: 'var(--f-weight-14)',
    letterSpacing: 'var(--f-letterSpacing-14)',
  }),
  15: style(sized, {
    fontSize: 'var(--f-size-15)',
    lineHeight: 'var(--f-lineHeight-15)',
    fontWeight: 'var(--f-weight-15)',
    letterSpacing: 'var(--f-letterSpacing-15)',
  }),
  16: style(sized, {
    fontSize: 'var(--f-size-16)',
    lineHeight: 'var(--f-lineHeight-16)',
    fontWeight: 'var(--f-weight-16)',
    letterSpacing: 'var(--f-letterSpacing-16)',
  }),
  true: style(sized, {
    fontSize: 'var(--f-size-true)',
    lineHeight: 'var(--f-lineHeight-true)',
    fontWeight: 'var(--f-weight-true)',
    letterSpacing: 'var(--f-letterSpacing-true)',
  }),
}
