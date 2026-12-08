import { Stack, style, useSafeAreaInsets } from 'one'
import { Android } from 'one/android'
import { column, quietScroll, scrollY } from '~/interface/layout'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import type { SettingsChromeProps, SettingsPaneProps } from './SettingsPresentationTypes'

export const isMacSettings = false
export const settingsGround = 'var(--color2)'

const scroll = style(scrollY, quietScroll)
const content = style(column, {
  width: '100%',
  maxWidth: 720,
  alignSelf: 'center',
  paddingInline: 'var(--c-space-4)',
  gap: 'var(--c-space-5)',
})

export function SettingsPane({ children }: SettingsPaneProps) {
  return children
}

// the stack toolbar carries the title, back and refresh and covers the status bar, as the
// passwords screen's does
export function SettingsScreenChrome({ children, detailTitle, refresh, refreshing }: SettingsChromeProps) {
  usePipHidden(true)
  const insets = useSafeAreaInsets()
  return (
    <>
      <Stack.Screen
        options={{
          headerShown: true,
          title: detailTitle ?? 'Settings',
          // the bar sits on the same tinted page as the setting groups
          headerStyle: { backgroundColor: Android.Color.dynamic.surfaceContainer },
          unstable_headerRightItems: refresh
            ? () => [
                {
                  type: 'button',
                  identifier: 'settings-refresh-connection-info',
                  label: 'Refresh',
                  'aria-label': 'Refresh connection info',
                  disabled: refreshing,
                  onClick: refresh,
                },
              ]
            : () => [],
        }}
      />
      <div {...scroll}>
        <div {...content} style={{ paddingTop: 8, paddingBottom: insets.bottom + 40 }}>
          {children}
        </div>
      </div>
    </>
  )
}
