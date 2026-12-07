import { uiState } from '../uiState'

export type LaunchRecipes = Record<string, { model?: string; effort?: string }>

// the model and effort last picked for each provider, and the project of the
// last new chat, so the next launch sheet opens on them
const recipes = uiState<LaunchRecipes>(
  'launchRecipes',
  {},
  (stored): stored is LaunchRecipes =>
    !!stored && typeof stored === 'object' && Object.values(stored).every((entry) => !!entry && typeof entry === 'object'),
)

const lastProject = uiState<string | null>(
  'newChatProject',
  null,
  (stored): stored is string | null => stored === null || typeof stored === 'string',
)

export function getLaunchRecipesPref(): LaunchRecipes {
  return recipes.get()
}

export function writeLaunchRecipePref(provider: string, patch: { model?: string; effort?: string }) {
  const current = recipes.get()
  recipes.set({ ...current, [provider]: { ...current[provider], ...patch } })
}

export function useNewChatProjectPref(): string | null {
  return lastProject.use()
}

export function writeNewChatProjectPref(groupKey: string) {
  if (lastProject.get() !== groupKey) lastProject.set(groupKey)
}
