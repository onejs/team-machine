import * as UI from 'one/ui'
import { VoiceCall } from '../../native/FluidSpeechHost/VoiceCall.swift'
import { stopVoiceMode, updateVoiceMode, voiceModeLabel, type VoiceMode } from '~/features/voice/voiceMode'
import { sfSymbolIcon } from '~/interface/icons/sfSymbolIcon'
import { menuPopup, renderMenuActions, type MenuAction } from './menuActions'
import { composerCornerButton, composerCornerButtonOn } from './mobile/next/composerCornerButton'

const Listening = sfSymbolIcon('mic.fill')
const Speaking = sfSymbolIcon('waveform')
const Muted = sfSymbolIcon('mic.slash.fill')

export const toggleVoiceMute = (voice: VoiceMode) => {
  void VoiceCall.setMuted(!voice.muted)
  updateVoiceMode({ muted: !voice.muted })
}

const voiceModeActions = (voice: VoiceMode): MenuAction[] => [
  { id: 'voice-mute', title: voice.muted ? 'Unmute' : 'Mute', icon: voice.muted ? 'mic' : 'mic.slash', disabled: voice.phase === 'connecting', onSelect: () => toggleVoiceMute(voice) },
  { id: 'voice-stop', title: 'Stop Voice Mode', icon: 'xmark', onSelect: stopVoiceMode },
]

// the microphone in the composer's corner while a chat is being talked to
export function VoiceModeControl({ voice }: { voice: VoiceMode }) {
  const Icon = voice.muted ? Muted : voice.speaking ? Speaking : Listening
  const live = voice.phase !== 'connecting' && !voice.muted
  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger aria-label={`Voice mode, ${voiceModeLabel(voice)}`} data-testid="voice-mode-control">
        <span {...(live ? composerCornerButtonOn : composerCornerButton)} style={{ display: 'flex' }}>
          <Icon size={18} color={live ? 'color1' : 'color10'} />
        </span>
      </UI.Menu.Trigger>
      {menuPopup({ children: renderMenuActions([{ kind: 'section', id: 'voice', title: voiceModeLabel(voice), items: voiceModeActions(voice) }]) })}
    </UI.Menu.Root>
  )
}
