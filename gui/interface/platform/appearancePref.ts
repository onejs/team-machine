import { uiState } from '../tm/uiState'

export const APPEARANCE_OPTIONS = ['system', 'light', 'dark'] as const
export type AppearancePreference = typeof APPEARANCE_OPTIONS[number]

const appearance = uiState<AppearancePreference>(
  'appearance',
  'system',
  (value): value is AppearancePreference => APPEARANCE_OPTIONS.some((option) => option === value),
)

export const useAppearancePreference = appearance.use
export const setAppearancePreference = appearance.set
