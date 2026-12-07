import { X as XIcon } from '~/interface/icons/lucide'
import { style, useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { Sheet } from '~/interface/Sheet'
import { column, fill, row, singleLine, smallButton, textSize } from '~/interface/layout'
import type { DialogAction, DialogProps } from '~/interface/tm/dialogTypes'

export type { DialogAction, DialogProps } from '~/interface/tm/dialogTypes'

const sheetColumn = style(column, { position: 'relative' })
const sheetBody = style(column, {
  gap: 'var(--c-space-3)',
  paddingInline: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-5)',
})
const headerColumn = style(column, { gap: 'var(--c-space-1-5)' })
const headerRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2-5)', minHeight: 28 })
const headerTitle = style(textSize[6], fill, singleLine, { minWidth: 0, color: 'var(--color12)', fontWeight: '600' })
const closeButton = style(row, {
  width: 30,
  height: 30,
  borderRadius: 'var(--c-radius-10)',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'var(--color3)', active: 'var(--color4)' },
})
const headerSubtitle = style(textSize[3], { color: 'var(--color10)', fontWeight: '500', lineHeight: '20px' })
const footerRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })
const footerSpacer = style(fill)
const primaryButton = style(smallButton, {
  color: 'var(--color1)',
  backgroundColor: { default: 'var(--color12)', active: 'var(--color11)' },
})
const destructiveButton = style(smallButton, { color: 'white', backgroundColor: 'var(--red9)' })

// the bottom sheet Android and iOS present for a dialog; iOS dialogs that opt
// into nativeSheet present as SwiftUI sheets instead (Dialog.ios.tsx).
export function Dialog({ open, onOpenChange, title, subtitle, icon, children, primary, secondary, leading, closeLabel = 'Close' }: DialogProps) {
  const insets = useSafeAreaInsets()
  return (
    <Sheet open={open} onOpenChange={onOpenChange} contentPadding={false} showsVerticalScrollIndicator={false}>
      <div {...sheetColumn}>
        <div {...sheetBody} style={{ paddingBottom: (insets.bottom || 12) + 8 }}>
          <div {...headerColumn}>
            <div {...headerRow}>
              {icon}
              <span {...headerTitle}>{title}</span>
              <UI.Button {...closeButton} aria-label={closeLabel} onClick={() => onOpenChange(false)}>
                <XIcon size={16} color="color10" />
              </UI.Button>
            </div>
            {subtitle ? <span {...headerSubtitle}>{subtitle}</span> : null}
          </div>
          {children}
          {primary || secondary || leading ? (
            <div {...footerRow}>
              {leading ? <SheetButton action={leading} /> : null}
              <div {...footerSpacer} />
              {secondary ? <SheetButton action={secondary} /> : null}
              {primary ? <SheetButton action={primary} primary /> : null}
            </div>
          ) : null}
        </div>
      </div>
    </Sheet>
  )
}

function SheetButton({ action, primary }: { action: DialogAction; primary?: boolean }) {
  return (
    <UI.Button
      {...(action.destructive ? destructiveButton : primary ? primaryButton : smallButton)}
      disabled={action.disabled}
      onClick={action.onPress}
    >
      {action.label}
    </UI.Button>
  )
}
