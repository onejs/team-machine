import { One, type Value } from 'one'
import { Values } from 'one/values'

export const dismissKeyboard = One.Keyboard.dismiss
export const dismissMobileKeyboard = One.Keyboard.dismiss
export const refocusMobileKeyboard = One.Keyboard.refocus
export const onMobileKeyboardEvent = One.Keyboard.onEvent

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
