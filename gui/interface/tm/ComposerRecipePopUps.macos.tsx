import { style, systemColor } from 'one'
import { macOS } from 'one/macos'
import { memo } from 'react'
import { row, singleLine, text } from '~/interface/layout'
import type { ComposerRecipeOption, ComposerRecipePopUpsProps } from './composerRecipePopUpsTypes'

// the composer's model and effort are AppKit pop-up buttons side by side, as Mac
// chat apps put them in the input card. a single option has nothing to choose,
// so it reads as plain secondary text.
const POPUP_HEIGHT = 24
const popUps = style(row, { alignItems: 'center', gap: 6 })
const recipeLabel = style(text, singleLine, {
  fontSize: 12,
  color: systemColor.secondaryLabel,
})

function RecipePopUp({
  label,
  options,
  selected,
  fallback,
  disabled,
  onSelect,
}: {
  label: string
  options: readonly ComposerRecipeOption[]
  selected?: string | null
  fallback?: string
  disabled: boolean
  onSelect: (id: string) => void
}) {
  if (options.length <= 1) {
    if (!fallback) return null
    return (
      <span {...recipeLabel}>{fallback}</span>
    )
  }
  return (
    <macOS.PopUpButton
      accessibilityLabel={label}
      style={{ height: POPUP_HEIGHT }}
      labels={options.map((option) => option.label)}
      selectedIndex={options.findIndex((option) => option.id === selected)}
      disabled={disabled}
      onChange={({ selectedIndex }) => {
        const option = options[selectedIndex]
        if (option && option.id !== selected) onSelect(option.id)
      }}
    />
  )
}

export const ComposerRecipePopUps = memo(function ComposerRecipePopUps({
  models,
  efforts,
  speeds,
  model,
  effort,
  speed,
  approvals,
  approval,
  modelName,
  effortName,
  disabled,
  onModel,
  onEffort,
  onSpeed,
  onApproval,
}: ComposerRecipePopUpsProps) {
  return (
    <div {...popUps} data-testid="composer-model-chip">
      <RecipePopUp label="Model" options={models} selected={model} fallback={modelName} disabled={disabled} onSelect={onModel} />
      <RecipePopUp label="Effort" options={efforts} selected={effort} fallback={effortName} disabled={disabled} onSelect={onEffort} />
      <RecipePopUp label="Speed" options={speeds} selected={speed} disabled={disabled} onSelect={onSpeed} />
      <RecipePopUp label="Mode" options={approvals} selected={approval} disabled={disabled} onSelect={onApproval} />
    </div>
  )
})
