import { style } from 'one'
import { macOS } from 'one/macos'
import { Skinned } from 'one/skin'
import type { ReactNode } from 'react'
import { column } from '~/interface/layout'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { useTerminalToggle } from '~/features/session/mainSurfacePref'
import { WorkspaceGlass } from '~/ui/WorkspaceGlass'
import { composerCard, SkinnedComposerSend, useComposerSkinState } from './composerParts'
import { useMacFileDropHover } from './ComposerDesktopActions.macos'
import { COMPOSER_RADIUS, macComposerInset } from './style'
import type { ComposerButton, ComposerModel } from './useComposer'
import { useWorkspaceChat } from './workspace/chats/state'

const pane = style(column)
const card = style(composerCard, { position: 'relative', borderRadius: COMPOSER_RADIUS, borderWidth: 0, backgroundColor: 'transparent', overflow: 'visible' })
const accessoryEdge = style({
  position: 'absolute',
  inset: -0.5,
  borderRadius: COMPOSER_RADIUS + 0.5,
  borderWidth: 0.5,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.17), rgba(255, 255, 255, 0.14))',
  pointerEvents: 'none',
})
const dropRing = style({
  position: 'absolute',
  inset: -1.5,
  borderRadius: COMPOSER_RADIUS + 1.5,
  borderWidth: 1.5,
  borderStyle: 'solid',
  borderColor: 'var(--accent8)',
  pointerEvents: 'none',
})

// the glass outlives a chat switch; only the contents inside it remount per chat
export function ComposerSurface({ children }: { children: ReactNode }) {
  const { composerHeight } = useWorkspaceChat()
  const { skinId, skinned, shaderState } = useComposerSkinState()
  const dropping = useMacFileDropHover()
  const paddingInline = macComposerInset(composerHeight !== undefined)
  if (skinned) {
    return (
      <div {...pane} style={{ paddingInline }} data-testid="composer-pane">
        <Skinned
          skin="composer.glass"
          state={shaderState}
          {...(skinId === 'chrome' ? card : undefined)}
          style={skinId === 'chrome' ? { padding: 6 } : { padding: 3, position: 'relative' }}
          data-testid="composer-card"
        >
          {children}
          {dropping && <div {...dropRing} />}
        </Skinned>
      </div>
    )
  }
  return (
    <div {...pane} style={{ paddingInline }} data-testid="composer-pane">
      <div {...card} data-testid="composer-card">
        <WorkspaceGlass radius={COMPOSER_RADIUS}>{children}</WorkspaceGlass>
        {composerHeight !== undefined && <div {...accessoryEdge} />}
        {dropping && <div {...dropRing} />}
      </div>
    </div>
  )
}

export function useComposerFiles(_addFiles: (files: File[]) => void) {}

export function ComposerTerminalButton({ session }: { session: SessionRow }) {
  const terminal = useTerminalToggle(session)
  if (!terminal) return null
  const { shown } = terminal
  return (
    <macOS.Button
      testID="chat-terminal-toggle"
      accessibilityLabel={shown ? 'Show chat' : 'Show terminal'}
      title=""
      style={{ width: 28, height: 28 }}
      bordered={false}
      systemImage={shown ? 'terminal.fill' : 'terminal'}
      onPress={terminal.toggle}
    />
  )
}

export function ComposerVoiceButton({ voice }: { voice: ComposerModel['voice'] }) {
  return (
    <macOS.Button
      testID="composer-voice"
      accessibilityLabel={voice.label}
      title=""
      style={{ width: 28, height: 28 }}
      bordered={false}
      systemImage={voice.recording ? 'mic.fill' : 'mic'}
      disabled={voice.disabled || voice.transcribing}
      // an appkit button reports the click, not the press
      onPress={voice.toggle}
    />
  )
}

export function ComposerSendButton({ action }: { action: ComposerButton }) {
  const skinId = useAppSkinId()
  const systemImage = action.stop ? 'stop.fill' : 'arrow.up'
  if (skinId !== 'system') {
    return (
      <SkinnedComposerSend action={action} skinId={skinId} height={28}>
        {skinId === 'retro' && !action.stop ? <span>Reply</span> : <macOS.Image
          systemName={systemImage}
          size={13}
          tintColor={skinId === 'chrome' && action.available ? '#0d1a06' : action.available ? '#ffffff' : undefined}
        />}
      </SkinnedComposerSend>
    )
  }
  return (
    <macOS.Button
      testID={action.stop ? 'composer-stop' : 'composer-send'}
      accessibilityLabel={action.label}
      title=""
      style={{ width: 28, height: 28 }}
      bordered
      prominent={!action.stop}
      systemImage={systemImage}
      disabled={action.stop ? !action.enabled : !action.available}
      onPress={action.press}
    />
  )
}
