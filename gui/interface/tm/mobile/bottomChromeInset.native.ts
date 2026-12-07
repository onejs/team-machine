import { useContext } from 'react'
import { useSafeAreaInsets } from 'one'
import { ShellBottomInset } from './next/shellListMargin'

// where bottom-docked chrome (the overview's control row, the resting composer)
// starts: the device safe area, or the shell's tab bar where the system keeps
// it at the bottom of the page (a phone, the Duo open upright).
export function useBottomChromeInset() {
  return Math.max(useSafeAreaInsets().bottom, useContext(ShellBottomInset))
}
