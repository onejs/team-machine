import { AppKitGlass, AppKitGlassButton } from '@tm/mac-glass'
import { ChromeDockShell } from '~/interface/skins/ChromeBezelOverlay'
import { useAppSkinId } from '~/interface/skins/skinPref'
import type { WorkspaceGlassButtonProps, WorkspaceGlassProps } from '~/interface/tm/workspace/glassTypes'

export function WorkspaceGlass({ radius, interactive = true, style, children }: WorkspaceGlassProps) {
  if (useAppSkinId() === 'chrome') {
    return <ChromeDockShell style={style}>{children}</ChromeDockShell>
  }
  return (
    <AppKitGlass radius={radius} interactive={interactive} style={style}>
      {children}
    </AppKitGlass>
  )
}

export function WorkspaceGlassButton({ label, onPress, systemImage, testID, size = 32, children }: WorkspaceGlassButtonProps) {
  if (useAppSkinId() === 'chrome' && children) {
    return (
      <ChromeDockShell testID={testID} style={{ width: size, height: size, display: 'flex', alignItems: 'center', justifyContent: 'center' }}>
        {children}
      </ChromeDockShell>
    )
  }
  return <AppKitGlassButton label={label} onPress={onPress} systemImage={systemImage} testID={testID} style={{ width: size, height: size }} />
}
