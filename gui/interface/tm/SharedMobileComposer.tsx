import { type Value } from 'one'
import { useValue } from 'one/values'
import { memo, type ReactNode } from 'react'
import type { MobileComposerEngagement, MobileComposerProps } from './MobileComposer'

export type SharedMobileComposerSurface = Omit<MobileComposerProps, 'onHeightChange' | 'onEngagementChange' | 'onCollapsedChange' | 'focused'> & {
  active: boolean
  hidden?: boolean
  priority?: number
  overlay?: boolean
  placed?: boolean
  voiceActive?: boolean
  frameLeftInset?: number
  frameRightInset?: number
  morphProgress?: Value<number>
}

export const SharedMobileComposerProvider = memo(function SharedMobileComposerProvider({
  children,
}: {
  children: ReactNode
}) {
  return <>{children}</>
})

export function useSharedMobileComposerSurface(_id: string, _surface: SharedMobileComposerSurface) {}

export function useSharedMobileComposerDockMetrics(): {
  composerHeight: Value<number>
  composerRestingLift: number
  composerTopOverhang: number
  composerFrameLeftInset: number
  composerFrameRightInset: number
} {
  return {
    composerHeight: useValue(0),
    composerRestingLift: 0,
    composerTopOverhang: 0,
    composerFrameLeftInset: 0,
    composerFrameRightInset: 0,
  }
}

export function useSharedMobileComposerOccupiedHeight() {
  return 0
}

export function usePipReplyOccupiedHeight() {
  return 0
}

export function useSharedMobileComposerAnimationMetrics(): {
  composerGrowth?: Value<number>
  composerCollapseProgress?: Value<number>
} {
  return { composerGrowth: undefined, composerCollapseProgress: undefined }
}

export function useSharedMobileComposerEngagement(): MobileComposerEngagement {
  return {
    sessionId: '',
    hasDraft: false,
    hasContent: false,
    voiceActive: false,
    engaged: false,
    quickReplies: [],
  }
}

export function useReportPipOverlayModal(_active: boolean) {}

export function usePipOverlayModal() {
  return false
}
