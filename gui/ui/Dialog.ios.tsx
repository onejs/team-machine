import { style, systemColor } from 'one'
import { iOS } from 'one/ios'
import { row } from '~/interface/layout'
import { Dialog as SheetDialog } from './Dialog.native'
import type { DialogProps } from '~/interface/tm/dialogTypes'
import { NativeFormSheet } from '~/interface/tm/NativeFormSheet.ios'

const Swift = iOS

const TITLE_MENU_HEIGHT = 36
const titleLabel = style(row, { width: '100%', height: TITLE_MENU_HEIGHT, alignItems: 'center', justifyContent: 'center', gap: 5 })

// iOS leaf of Dialog. a dialog that opts into nativeSheet presents as a
// real SwiftUI sheet whose body is itself native (a SwiftUI Form). every other
// dialog keeps the shared sheet from the .native leaf.
export type { DialogAction, DialogProps } from '~/interface/tm/dialogTypes'

export function Dialog(props: DialogProps) {
  const { nativeSheet, primary } = props
  if (!nativeSheet || !primary) return <SheetDialog {...props} />
  const { open, onOpenChange, children, closeLabel, title } = props
  const { titleMenu, compact } = nativeSheet
  const confirm = { label: primary.label, disabled: !!primary.disabled, onPress: primary.onPress }
  return (
    <NativeFormSheet
      open={open}
      onOpenChange={onOpenChange}
      title={title}
      size={compact ? 'compact' : undefined}
      closeLabel={closeLabel}
      confirm={confirm}
      principal={
        titleMenu ? (
          <Swift.Slot width={240} height={TITLE_MENU_HEIGHT}>
            <Swift.Menu
              accessibilityLabel={title}
              items={titleMenu.options.map((option) => ({
                type: 'action',
                id: option.value,
                title: option.label,
                systemImage: option.value === titleMenu.selection ? 'checkmark' : undefined,
              }))}
              onAction={titleMenu.onSelect}
              style={{ width: '100%', height: TITLE_MENU_HEIGHT }}
            >
              <div {...titleLabel}>
                <Swift.Text
                  text={title}
                  style={{ minWidth: 0, flexShrink: 1 }}
                  swiftStyle={{
                    fontSize: 17,
                    fontWeight: 'semibold',
                    lineLimitWithOptionalInt: 1,
                    truncationMode: 'tail',
                    foregroundStyle: systemColor.label,
                  }}
                />
                <Swift.Image systemName="chevron.down.circle.fill" style={{ width: 18, height: 18, flexShrink: 0 }} />
              </div>
            </Swift.Menu>
          </Swift.Slot>
        ) : undefined
      }
    >
      {children}
    </NativeFormSheet>
  )
}
