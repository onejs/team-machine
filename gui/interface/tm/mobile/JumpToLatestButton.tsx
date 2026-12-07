import '../../../theme/one-ui.css'
import './jump-to-latest-button.css'
import { memo } from 'react'
import { useSystemScheme } from 'one'
import { Skinned } from 'one/skin'
import { IS_WEB } from '~/features/tm/platform'
import { ChevronDown } from '~/interface/icons/lucide'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { WorkspaceGlassButton } from '~/ui/WorkspaceGlass'
import { COMPOSER_PILL_BORDER, composerFill, hairline, useShadowScheme } from '../style'
import { jumpToLatestButton } from './jumpToLatestButtonContract'
import { JumpToLatestFrame } from './sessionFeedMotion'

export const JUMP_TO_LATEST_DISTANCE = 72

export const JumpToLatest = memo(function JumpToLatest({
  visible,
  bottom,
  onPress,
  id = jumpToLatestButton.id,
  label = jumpToLatestButton.label,
}: {
  visible: boolean
  bottom: number
  onPress: () => void
  id?: string
  label?: string
}) {
  const hardware = useAppSkinId() === 'hardware'
  const dark = useSystemScheme() === 'dark'
  return (
    <JumpToLatestFrame visible={visible} bottom={bottom}>
      {hardware ? (
        <Skinned skin="composer.keywell" style={{ borderRadius: 9, padding: 2 }}>
          <HardwareKeycap
            data-testid={id}
            aria-label={label}
            onClick={onPress}
            style={{ width: 38, height: 34, borderRadius: 7 }}
          >
            <ChevronDown size={17} color={dark ? '#e4e4e2' : '#2a2a2a'} strokeWidth={2.2} />
          </HardwareKeycap>
        </Skinned>
      ) : (
        <WorkspaceGlassButton testID={id} label={label} systemImage="chevron.down" onPress={onPress}>
          <JumpToLatestButton id={id} label={label} onPress={onPress} />
        </WorkspaceGlassButton>
      )}
    </JumpToLatestFrame>
  )
})

function JumpToLatestButton({ id, label, onPress }: {
  id: string
  label: string
  onPress: () => void
}) {
  const scheme = useShadowScheme()
  const surface = IS_WEB ? {
    background: scheme === 'light' ? composerFill(scheme) : 'var(--color4)',
    color: 'var(--color12)',
    border: `${COMPOSER_PILL_BORDER}px solid ${hairline(scheme, scheme === 'dark' ? 0.16 : 0.12)}`,
    boxShadow: scheme === 'dark'
      ? '0 4px 14px rgba(0, 0, 0, 0.52), 0 0 0 0.5px rgba(255, 255, 255, 0.08)'
      : '0 2px 10px rgba(15, 18, 28, 0.14), 0 0 0 0.5px rgba(0, 0, 0, 0.08)',
    boxSizing: 'border-box' as const,
  } : undefined
  return (
    <button
      type="button"
      id={id}
      aria-label={label}
      className="session-feed-jump-button"
      onClick={onPress}
    >
      <span className="session-feed-jump-icon" aria-hidden="true" style={surface}>
        <svg width={16} height={16} viewBox="0 0 24 24">
          <path
            d="m6 9 6 6 6-6"
            fill="none"
            stroke="currentColor"
            strokeWidth={2}
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      </span>
    </button>
  )
}
