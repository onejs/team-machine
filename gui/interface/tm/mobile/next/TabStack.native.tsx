import { Stack, type StackScreenOptions } from 'one'
import { useMemo, type ReactNode } from 'react'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { headerKeyItems } from '../../HeaderKey.native'
import { barSkinOf } from './ShellTabBar.native'

export type TabHeaderRightItems = NonNullable<StackScreenOptions['unstable_headerRightItems']>

export function TabStack({ title, headerRightItems, children }: {
  title: string
  headerRightItems?: TabHeaderRightItems
  children: ReactNode
}) {
  const barSkin = barSkinOf(useAppSkinId())
  const options = useMemo<StackScreenOptions>(() => ({
    headerShown: true,
    title,
    headerTransparent: true,
    headerShadowVisible: false,
    scrollEdgeEffects: { top: 'soft', bottom: 'soft' },
    unstable_headerRightItems: barSkin && headerRightItems ? headerKeyItems(barSkin, headerRightItems) : headerRightItems,
  }), [barSkin, title, headerRightItems])
  return (
    <>
      <Stack.Screen options={options} />
      {children}
    </>
  )
}
