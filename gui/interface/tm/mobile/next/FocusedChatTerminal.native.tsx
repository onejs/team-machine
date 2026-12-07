import { style, useKeyboardValues } from 'one'
import { Values } from 'one/values'
import { useMemo, type ComponentProps } from 'react'
import { column } from '~/interface/layout'
import { TerminalScreen } from '../TerminalScreen'
import { mobileComposerKeyboardLift } from '../keyboardControl'

const terminalFrame = style(column, { position: 'absolute' })

export function FocusedChatTerminal({
  top,
  left = 0,
  right = 0,
  restingLift,
  composerOccupiedHeight,
  ...terminal
}: Omit<ComponentProps<typeof TerminalScreen>, 'nativeKeyboardAvoidance'> & {
  top: number
  left?: number
  right?: number
  restingLift: number
  composerOccupiedHeight: number
}) {
  const { height, visible } = useKeyboardValues()
  const restingBottom = composerOccupiedHeight + restingLift
  const motion = useMemo(
    () => ({
      bottom: Values.add(restingBottom, mobileComposerKeyboardLift(restingLift, height, visible)),
    }),
    [height, restingBottom, restingLift, visible],
  )

  return (
    <div {...terminalFrame} style={{ top, left, right, bottom: restingBottom }} motion={motion}>
      <TerminalScreen {...terminal} nativeKeyboardAvoidance={false} />
    </div>
  )
}
