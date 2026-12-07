import { ChromeDockShell } from '~/interface/skins/ChromeBezelOverlay'
import { useAppSkinId } from '~/interface/skins/skinPref'
import type { WorkspaceGlassButtonProps, WorkspaceGlassProps } from '~/interface/tm/workspace/glassTypes'

export function WorkspaceGlass({ style, children }: WorkspaceGlassProps) {
  if (useAppSkinId() === 'chrome') {
    return <ChromeDockShell style={style}>{children}</ChromeDockShell>
  }
  return children
}

export function WorkspaceGlassButton({ children }: WorkspaceGlassButtonProps) {
  return children
}
