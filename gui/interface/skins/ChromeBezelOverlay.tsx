import { One, useSafeAreaCornerRadius } from 'one'
import { Skinned } from 'one/skin'
import type { ComponentProps, ReactNode } from 'react'
import { useShadowScheme } from '~/interface/tm/style'
import { useAppSkinId } from './skinPref'

type SkinnedStyle = ComponentProps<typeof Skinned>['style']

// baked studio angle for static chrome surfaces; only the chat header drives live gyro tilt.
const STATIC_CHROME_TILT = { tiltX: 0.12, tiltY: -0.08 } as const

// full-screen sculpted molten liquid-chrome perimeter bezel wrapping all four
// display edges (top, left, right, and bottom curve) with organic corner barbs.
export function ChromeDisplayBezel() {
  const skinId = useAppSkinId()
  const dark = useShadowScheme() === 'dark'
  const safeCorner = useSafeAreaCornerRadius()
  const cornerRadius =
    One.platform === 'ios' ? safeCorner || 55 : One.platform === 'macos' ? 14 : 4
  if (skinId !== 'chrome') return null
  return (
    <Skinned
      skin="app.bezel"
      state={{
        dark: dark ? 1 : 0,
        dpr: globalThis.devicePixelRatio || 2,
        tiltX: STATIC_CHROME_TILT.tiltX,
        tiltY: STATIC_CHROME_TILT.tiltY,
        cornerRadius,
      }}
      style={{
        position: One.platform === 'web' ? 'fixed' : 'absolute',
        inset: 0,
        zIndex: 999,
        pointerEvents: 'none',
      }}
    />
  )
}

// sculpted molten liquid-chrome floating capsule replacing stock Liquid Glass bars.
export function ChromeDockShell({
  children,
  style,
  testID,
}: {
  children: ReactNode
  style?: SkinnedStyle
  testID?: string
}) {
  const dark = useShadowScheme() === 'dark'
  return (
    <Skinned
      skin="chrome.dock"
      state={{
        dark: dark ? 1 : 0,
        dpr: globalThis.devicePixelRatio || 2,
        tiltX: STATIC_CHROME_TILT.tiltX,
        tiltY: STATIC_CHROME_TILT.tiltY,
      }}
      data-testid={testID}
      style={style}
    >
      {children}
    </Skinned>
  )
}
