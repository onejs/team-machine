import { Keyboard, Mic, MicOff, Volume2 } from './lucide'

// the same icons where Apple's symbols don't exist
const icons = { keyboard: Keyboard, mic: Mic, 'mic.fill': Mic, 'mic.slash.fill': MicOff, waveform: Volume2 }

export const sfSymbolIcon = (systemName: keyof typeof icons) => icons[systemName]
