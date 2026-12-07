export type ComposerRecipeOption = { id: string; label: string }

export type ComposerRecipePopUpsProps = {
  models: readonly ComposerRecipeOption[]
  efforts: readonly ComposerRecipeOption[]
  speeds: readonly ComposerRecipeOption[]
  model?: string | null
  effort?: string | null
  speed: string
  modelName: string
  effortName?: string
  disabled: boolean
  onModel: (id: string) => void
  onEffort: (id: string) => void
  onSpeed: (id: string) => void
}
