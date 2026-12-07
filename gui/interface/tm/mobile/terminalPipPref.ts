import { uiState } from '../uiState'

const terminalPip = uiState('terminalPip', false, (stored): stored is boolean => typeof stored === 'boolean')

export const setTerminalPipEnabled = terminalPip.set
export const useTerminalPipEnabled = terminalPip.use
