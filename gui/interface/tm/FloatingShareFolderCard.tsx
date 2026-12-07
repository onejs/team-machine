import { memo, type ReactNode } from 'react'
import type { ShareItem } from '~/features/tm/types'
import type { FloatingPipStackProps } from './floatingPipStack'

// web stub: the floating shared-folder card is native-only (see
// FloatingShareFolderCard.native.tsx).
export type FloatingShareFolderCardProps = {
  item: ShareItem
  caption?: ReactNode
  cardId: string
  onOpenChild: (child: ShareItem, parentCardId: string) => void
} & FloatingPipStackProps

export const FloatingShareFolderCard = memo(function FloatingShareFolderCard(
  _props: FloatingShareFolderCardProps,
) {
  return null
})
