import { uiState } from './uiState'

// whether saved feed items appear in their own floating PiP deck.
// on by default so hitting Save shows the card in the floating PiP unless the
// user toggles it off in the Saved drawer.
export const savedPipEnabled = uiState<boolean>(
  'pipDeck.savedEnabled',
  true,
  (stored): stored is boolean => typeof stored === 'boolean',
)

export function useSavedPipEnabled(): boolean {
  return savedPipEnabled.use()
}
