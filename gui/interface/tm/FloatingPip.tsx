import { memo, type ReactNode } from 'react'
import type { Site, ChangedFile, ShareItem } from '~/features/tm/types'
import type { PipOrigin, SessionPipDescriptor } from './floatingPipStack'
import type { PipCloseReason } from './mobile/sessionCloseReason'
import type { ShareStageRequest } from './shareStage'
import type { FeedEntry } from '~/features/tm/feed/model'
import type { Rect } from './floatingCardGeometry'

export type { SessionPipDescriptor }
export type FloatingPipPresentation = 'expanded' | 'minimized'

type FloatingPipOpenOptions = {
  origin?: PipOrigin
  presentation?: FloatingPipPresentation
}

export type FloatingPipApi = {
  openSite: (site: Site, options?: FloatingPipOpenOptions & { proxyUrl?: string }) => void
  openFile: (file: ChangedFile, options?: { projectName?: string; origin?: PipOrigin }) => void
  openShare: (item: ShareItem, options?: FloatingPipOpenOptions) => void
  openFeedEntry: (entry: FeedEntry, options?: FloatingPipOpenOptions) => void
  openCloseReason: (reason: PipCloseReason) => void
  openTask: (taskId: string) => void
  openFeed: (cards: readonly FeedEntry[], options?: { presentation?: FloatingPipPresentation }) => void
  openSaved: (entryKey?: string) => boolean
  openScreen: (host: string, options?: FloatingPipOpenOptions) => void
  closeFront: () => void
  hidePip: (targetDeck?: 'all' | 'session' | 'share' | 'saved') => void
  registerSessionPip: (descriptor: SessionPipDescriptor | null) => void
  // Web has no PiP at all: the Share section opens a share in its own stage, so
  // nothing ever needs to hand one over.
  registerShareStage: (open: ((request: ShareStageRequest) => void) | null) => void
}

const NOOP: FloatingPipApi = {
  openSite: () => {},
  openFile: () => {},
  openShare: () => {},
  openFeedEntry: () => {},
  openCloseReason: () => {},
  openTask: () => {},
  openFeed: () => {},
  openSaved: () => false,
  openScreen: () => {},
  closeFront: () => {},
  hidePip: () => {},
  registerSessionPip: () => {},
  registerShareStage: () => {},
}

export const FloatingPipProvider = memo(function FloatingPipProvider({ children }: { children: ReactNode }) {
  return <>{children}</>
})

export function useFloatingPip(): FloatingPipApi {
  return NOOP
}

export function usePipBottomAvoidance(_height: number, _active: boolean, _options?: { includeSafeArea?: boolean; ridesKeyboard?: boolean }) {}
export function usePipTopAvoidance(_height: number, _active: boolean, _left?: number, _right?: number) {}
export function usePipLeftAvoidance(_width: number, _active: boolean) {}
export function usePipSheetAvoidance(_height: number, _active: boolean) {}
export function usePipRailAvoidance(_buttons: number, _active: boolean) {}
export function usePipHidden(_active: boolean) {}
export function usePipRegionAvoidance(_rect: Rect, _active: boolean) {}
