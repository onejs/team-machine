import { memo } from 'react'

export type OnboardingStep = 'welcome' | 'connect' | 'support'

export type OnboardingViewProps = {
  initialStep?: OnboardingStep
  onScanQr: () => void
  onManualConnect: () => void
  onExploreDemo: () => void
  onReady?: () => void
}

// web and desktop render the control room directly; this stub satisfies platform module resolution.
export const OnboardingView = memo(function OnboardingView(_props: OnboardingViewProps) {
  return null
})
