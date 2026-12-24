import { style, systemColor, type SFSymbolName } from 'one'
import * as UI from 'one/ui'
import { HostedSymbol } from '~/interface/tm/HostedSymbol.native'
import { ChromeDockShell } from '~/interface/skins/ChromeBezelOverlay'
import { useAppSkinId } from '~/interface/skins/skinPref'
import type { WorkspaceGlassButtonProps, WorkspaceGlassProps } from '~/interface/tm/workspace/glassTypes'
import { Glass } from './Glass'

export function WorkspaceGlass({ style, children }: WorkspaceGlassProps) {
  if (useAppSkinId() === 'chrome') {
    return <ChromeDockShell style={style}>{children}</ChromeDockShell>
  }
  return children
}

// one piece of system glass with the symbol on it, the iPhone's floating control
export function WorkspaceGlassButton({ label, onPress, systemImage, testID, size = 32, symbolSize = size / 2, children }: WorkspaceGlassButtonProps) {
  if (useAppSkinId() === 'chrome') return children
  return (
    <UI.Button {...slop} data-testid={testID} aria-label={label} onClick={onPress}>
      <Glass radius={size / 2} interactive style={{ width: size, height: size }}>
        <div {...center}>
          <HostedSymbol name={systemImage as SFSymbolName} size={symbolSize} color={systemColor.label} box={size} />
        </div>
      </Glass>
    </UI.Button>
  )
}

const slop = style({ display: 'flex', alignItems: 'center', justifyContent: 'center', width: 44, height: 44, margin: -6 })
const center = style({ display: 'flex', flexGrow: 1, alignItems: 'center', justifyContent: 'center' })
