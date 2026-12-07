import { memo, type ReactNode } from 'react'
import type { PipDeckActions } from './floatingPipStack'
import { PIP_BAND_ROW_HEIGHT } from './floatingCardGeometry'

// web stub: the unified PiP deck (and its bottom control band) is native-only.
export { PIP_BAND_ROW_HEIGHT }
export function usePipContentBottomInset() {
  return 40
}
export const PIP_COMPACT_BAND_HEIGHT = 36

export function PipBandButton(_props: {
  onPress?: () => void
  label: string
  compact?: boolean
  disabled?: boolean
  live?: boolean
  children: ReactNode
}) {
  return null
}

export type PipBandTitle = { title: string; subtitle: string }

export const PipControlBand = memo(function PipControlBand(_props: {
  compact?: boolean
  onArchive?: () => void
  archiveLabel?: string
  onMinimize?: () => void
  minimizeLabel?: string
  onRestoreLast?: () => void
  onCopy?: () => void
  onOpen?: () => void
  openLabel?: string
  onDownload?: () => void
  onSave?: () => void
  saved?: boolean
  onOpenChat?: () => void
  onClearAll?: () => void
  browser?: PipDeckActions['browser']
}) {
  return null
})

export const PipSessionBand = memo(function PipSessionBand(_props: {
  onClose: () => void
  closeLabel: string
  onArchive?: () => void
  archiveLabel?: string
  onMinimize?: () => void
  minimizeLabel?: string
  onRestoreLast?: () => void
  iconColor?: string
  onStartVoice?: () => void
  live?: boolean
}) {
  return null
})

export const PipTitleChip = memo(function PipTitleChip(_props: {
  title?: string | PipBandTitle
  agent?: string
  compact?: boolean
  tint?: 'light' | 'dark' | 'default'
}) {
  return null
})

export const PipCompactBand = memo(function PipCompactBand(_props: {
  onClose: () => void
  onCloseAll?: () => void
  closeLabel: string
  onArchive?: () => void
  archiveLabel?: string
  onPrevious?: () => void
  previousLabel?: string
  iconColor?: string
  live?: boolean
  tint?: 'light' | 'dark' | 'default'
}) {
  return null
})
