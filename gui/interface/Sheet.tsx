import { One, style } from 'one'
import * as UI from 'one/ui'
import { useEffect, useState, type ReactNode } from 'react'
import { column } from '~/interface/layout'
import './sheet.css'

// the app's bottom sheet on One UI's sheet: on iOS the system presents it with
// its detents, grabber and swipe to dismiss above every bar; on web it is the
// kit dialog sized to its content and drawn as glass by sheet.css.

const SNAP_POINTS = [0.5, 1]

const sheetContent = style(column)

const paddedSheetContent = style(column, {
  paddingInline: 20,
  paddingTop: 24,
  gap: 12,
})

export type SheetProps = {
  open?: boolean
  onOpenChange?: (open: boolean) => void
  children: ReactNode
  showHandle?: boolean
  showsVerticalScrollIndicator?: boolean
  contentPadding?: boolean
  inset?: boolean
}

export function Sheet({
  open,
  onOpenChange,
  children,
  showHandle = true,
  showsVerticalScrollIndicator = true,
  contentPadding = true,
  inset = false,
}: SheetProps) {
  // native sheets start with a zero-size frame until SwiftUI presents them, so
  // keeping a closed sheet unmounted avoids painting its content at (0, 0).
  const isNative = One.platform !== 'web'
  const [mounted, setMounted] = useState(Boolean(open))
  if (open && !mounted) setMounted(true)

  useEffect(() => {
    if (!isNative || open || !mounted) return
    const timer = setTimeout(() => setMounted(false), 600)
    return () => clearTimeout(timer)
  }, [isNative, mounted, open])

  if (isNative && !mounted) return null

  return (
    <UI.Sheet.Root
      open={!!open}
      onOpenChange={(next: boolean) => onOpenChange?.(next)}
      onOpenChangeComplete={isNative ? (next: boolean) => { if (!next) setMounted(false) } : undefined}
      snapPoints={One.platform === 'web' ? undefined : SNAP_POINTS}
    >
      <UI.Sheet.Viewport
        className="tm-sheet"
        nativeSheet={{
          presentationDragIndicator: showHandle ? 'visible' : 'hidden',
          presentationContentInteraction: 'scrolls',
        }}
      >
        <UI.Sheet.Backdrop className="tm-sheet-backdrop" />
        <UI.Sheet.Popup
          className="tm-sheet-popup"
          data-handle={showHandle ? '' : undefined}
          data-inset={inset ? '' : undefined}
          scrollbarWidth={showsVerticalScrollIndicator ? undefined : 'none'}
        >
          <div {...(contentPadding ? paddedSheetContent : sheetContent)}>{children}</div>
        </UI.Sheet.Popup>
      </UI.Sheet.Viewport>
    </UI.Sheet.Root>
  )
}
