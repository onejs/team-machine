import { Skinned } from 'one/skin'
import { CHAT_ROW_INSET } from '../../style'
import { IS_MACOS } from '~/features/tm/platform'
import { useAppSkinId, useDeviceTiltValues, useIsHardwareSkin } from '~/interface/skins/skinPref'
import { chatHeaderGlassSpacing, type ChatHeaderGlassProps } from './chatHeaderGlassContract'
import { useIsFocused, useSystemScheme } from 'one'
import { SkinnedGlass } from '~/interface/SkinnedGlass'
import { WorkspaceGlass } from '~/ui/WorkspaceGlass'
import './chat-header-glass.css'

export function ChatHeaderGlass({ children, radius, centered }: ChatHeaderGlassProps) {
  const dark = useSystemScheme() === 'dark'
  const hardwareSkin = useIsHardwareSkin()
  const retro = useAppSkinId() === 'retro'
  const isFocused = useIsFocused()
  const tilt = useDeviceTiltValues(hardwareSkin && isFocused)
  if (retro) {
    return (
      <Skinned skin="retro.conversation.identity" className="chat-header-glass" style={{ alignSelf: 'stretch', alignItems: 'flex-start', paddingBlock: 6, paddingInline: CHAT_ROW_INSET }}>
        {children}
      </Skinned>
    )
  }
  if (IS_MACOS && !hardwareSkin) {
    return (
      <WorkspaceGlass radius={radius} interactive>
        <div
          className="chat-header-glass"
          style={{
            borderRadius: radius,
            maxWidth: 280,
            ...(centered ? { paddingLeft: 14, paddingRight: 14, paddingTop: 5, paddingBottom: 5 } : chatHeaderGlassSpacing.compact),
          }}
        >
          {children}
        </div>
      </WorkspaceGlass>
    )
  }
  return (
    <Skinned
      skin="chat.header.frame"
      className="chat-header-glass"
      style={{
        borderRadius: radius,
        maxWidth: 260,
        ...(centered ? chatHeaderGlassSpacing.centered : chatHeaderGlassSpacing.compact),
      }}
    >
      <SkinnedGlass
        radius={radius}
        interactive
        skin="chat.header.glass"
        skinState={{ dark: dark ? 1 : 0, tiltX: tilt.tiltX, tiltY: tilt.tiltY, dpr: globalThis.devicePixelRatio || 3 }}
      />
      {children}
    </Skinned>
  )
}
