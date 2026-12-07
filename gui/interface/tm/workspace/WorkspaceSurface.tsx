import { style } from 'one'
import { Skinned } from 'one/skin'
import type { ReactNode } from 'react'
import { IS_MACOS } from '~/features/tm/platform'
import { column, fill, tabBarClearance } from '~/interface/layout'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { useAppSkinGround } from '~/interface/skins/skinPref'
import { useMacWindowTranslucency } from '../macPrefs'
import { useShadowScheme } from '../style'
import { BROWSER_BACKGROUND, SIDEBAR_BACKGROUND } from './appearance'

const pane = style(column, fill, { position: 'relative', minWidth: 0, minHeight: 0 })
const clippedPane = style(pane, { overflow: 'hidden' })
const clearedPane = style(pane, tabBarClearance)
const clearedClippedPane = style(clippedPane, tabBarClearance)
const groundPane = style(clippedPane, { userSelect: 'none' })
const clearedGroundPane = style(clearedClippedPane, { userSelect: 'none' })
const layer = style(column, fill, { position: 'relative', minHeight: 0, zIndex: 1 })

function useSkinGround() {
  const scheme = useShadowScheme()
  return { ground: useAppSkinGround(scheme), dark: scheme === 'dark' }
}

function SkinGround({ dark }: { dark: boolean }) {
  return <Skinned skin="app.ground" state={{ dark }} style={overlayAbsoluteFill} />
}

// the window's ground: the sidebar's list sits straight on it, as glass on the Mac
export function WorkspaceGround({ id, clearTabBar = false, children }: {
  id?: string
  clearTabBar?: boolean
  children: ReactNode
}) {
  const { ground, dark } = useSkinGround()
  const translucent = useMacWindowTranslucency()
  const macSkinned = IS_MACOS && ground !== null
  const backgroundColor = macSkinned ? ground : ground || (IS_MACOS && translucent) ? 'transparent' : SIDEBAR_BACKGROUND
  return (
    <div {...(clearTabBar ? clearedGroundPane : groundPane)} id={id} style={{ backgroundColor }}>
      {macSkinned && <SkinGround dark={dark} />}
      <div {...layer}>{children}</div>
    </div>
  )
}

// a section's detail: opaque surface flush to the top, right and bottom edges
export function WorkspaceContent({ clearTabBar = false, children }: {
  clearTabBar?: boolean
  children: ReactNode
}) {
  const { ground, dark } = useSkinGround()
  const macSkinned = IS_MACOS && ground !== null
  const outer = clearTabBar ? clearedClippedPane : clippedPane
  if (ground !== null) {
    return (
      <div {...outer} style={{ backgroundColor: macSkinned ? ground : 'transparent' }}>
        {macSkinned && <SkinGround dark={dark} />}
        <div {...layer}>{children}</div>
      </div>
    )
  }
  return <div {...outer} style={{ backgroundColor: BROWSER_BACKGROUND }}>{children}</div>
}
