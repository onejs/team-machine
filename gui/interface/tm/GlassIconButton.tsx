import { style } from 'one'
import { Gestures, useGesture } from 'one/gestures'
import { memo, type ReactNode } from 'react'
import { Glass } from '~/ui/Glass'
import { column } from '~/interface/layout'

const glassButtonDisabled = style(column, {
  position: 'relative',
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 999,
  opacity: 0.4,
  userSelect: 'none',
  '--one-hit-slop': 8,
})

const glassButton = style(glassButtonDisabled, {
  opacity: { default: 1, active: 0.55 },
})

// a floating circular control rendered on real liquid glass — the top-corner nav
// buttons (connect, settings, back) that float over scrolling content. Glass is
// the material; the inner pressable owns the touch + a subtle press dim. on ios
// the glass also responds interactively to the press.
export const GlassIconButton = memo(function GlassIconButton({
  label,
  hint,
  onPress,
  onLongPress,
  disabled = false,
  size = 38,
  children,
  testID,
  opacity = 1,
  tint,
}: {
  label?: string
  hint?: string
  onPress?: () => void
  onLongPress?: () => void
  disabled?: boolean
  size?: number
  children: ReactNode
  testID?: string
  // whole-button opacity for state.
  opacity?: number
  // a tinted glass for a button whose meaning is its color (clear red,
  // approve green). a resolved color string.
  tint?: string
}) {
  const longPress = useGesture(
    Gestures.longPress({ enabled: !disabled && !!onLongPress, onStart: () => onLongPress?.() })
  )
  return (
    <Glass radius={999} interactive={!disabled} tintColor={tint} style={{ width: size, height: size, opacity }}>
      <div
        ref={longPress}
        {...(disabled ? glassButtonDisabled : glassButton)}
        style={{ width: size, height: size }}
        data-testid={testID}
        onClick={disabled ? undefined : onPress}
        role="button"
        aria-label={label}
        aria-description={hint}
        aria-disabled={disabled}
      >
        {children}
      </div>
    </Glass>
  )
})
