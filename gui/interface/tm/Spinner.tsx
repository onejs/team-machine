import { createContext, memo } from 'react'
import { style, systemColor } from 'one'

// pause the working animation while its screen is covered.
const WorkingMotionContext = createContext(true)
export const WorkingMotion = WorkingMotionContext.Provider

const workingBar = style({
  flexShrink: 0,
  backgroundColor: 'var(--color11)',
})
const idleBar = style(workingBar, { opacity: 0.32 })
const offlineBar = style(workingBar, { backgroundColor: systemColor.systemRed })

export const WorkingSpinner = memo(function WorkingSpinner({
  height = 10,
  width = Math.round(height * 0.3),
  active = true,
  offline = false,
}: {
  height?: number
  width?: number
  active?: boolean
  // the app has lost its sync: what the bar showed may be stale
  offline?: boolean
}) {
  return (
    <div
      {...(offline ? offlineBar : active ? workingBar : idleBar)}
      aria-label={offline ? 'not connected' : active ? 'working' : 'inactive'}
      style={{ width, height, borderRadius: width }}
    />
  )
})
