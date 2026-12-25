import { useCallback, useSyncExternalStore } from 'react'
import { One, type Value, useKeyboardValues } from 'one'
import { Values } from 'one/values'

export const dismissKeyboard = One.Keyboard.dismiss
export const dismissMobileKeyboard = One.Keyboard.dismiss
export const refocusMobileKeyboard = One.Keyboard.refocus
export const onMobileKeyboardEvent = One.Keyboard.onEvent

// whether the keyboard is on screen, from its first point up to its last point down
export function useKeyboardOpen() {
  const { visible } = useKeyboardValues()
  return useSyncExternalStore(
    useCallback((listener: () => void) => visible.subscribe(listener), [visible]),
    () => visible.get() > 0,
  )
}

export const MOBILE_COMPOSER_KEYBOARD_GAP = 8

export function mobileComposerKeyboardLift(
  restingLift: number | Value<number>,
  keyboardHeight: Value<number>,
  keyboardVisible: Value<number>,
  keyboardGap = MOBILE_COMPOSER_KEYBOARD_GAP,
) {
  const { add, max, multiply, subtract } = Values
  return multiply(max(0, subtract(add(keyboardHeight, keyboardGap), restingLift)), keyboardVisible)
}
