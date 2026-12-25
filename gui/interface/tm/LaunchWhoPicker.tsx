import { style } from 'one'
import type { ReactNode } from 'react'
import { ChevronDown } from '~/interface/icons/lucide'
import { row } from '~/interface/layout'
import { effortDisplayLabel } from '~/features/tm/effort'
import { modelFullLabel } from '~/features/tm/spawnModel'
import { ComposerRecipePopUps } from './ComposerRecipePopUps'
import { IS_MACOS } from '~/features/tm/platform'
import { harnessBrand } from './modelLogoData'
import { HarnessLogo } from './modelLogos'
import { ModelChipLabel } from './ComposerModelChip'
import { RecipeMenu, type RecipeMenuOption } from './RecipeMenu'
import { SessionSpeedMark } from './SessionSpeedMark'

export type LaunchWhoProvider = {
  id: string
  label: string
  disabled?: boolean
  models: readonly RecipeMenuOption[]
}

// a model is named by its provider and id together: two providers can offer the same id
const modelKey = (provider: string, model: string) => `${provider}/${model}`

const macRow = style(row, { minHeight: 38, paddingInline: 12, paddingBlock: 6, alignItems: 'center' })

// the new chat's model row: the composer's model picker, offering every
// provider's models at once. the chip is the composer's own model chip; the Mac's
// form row uses native pop-ups.
export function LaunchWhoPicker({
  providers,
  provider,
  model,
  efforts,
  effort,
  speeds,
  speed,
  approvals,
  approval,
  onModel,
  onEffort,
  onSpeed,
  onApproval,
  chip = false,
}: {
  providers: readonly LaunchWhoProvider[]
  provider: string
  model?: string
  efforts: readonly RecipeMenuOption[]
  effort?: string
  speeds: readonly RecipeMenuOption[]
  speed: string
  approvals: readonly RecipeMenuOption[]
  approval?: string
  onModel: (provider: string, model: string | undefined) => void
  onEffort: (effort: string | undefined) => void
  onSpeed: (speed: string) => void
  onApproval: (approval: string) => void
  // drawn as the composer's model chip rather than a form row
  chip?: boolean
}) {
  const groups = providers.map((item) => ({
    label: item.label,
    options: (item.models.length ? item.models : [{ id: '', label: 'Default' }]).map((option) => ({
      id: modelKey(item.id, option.id),
      label: option.label,
      disabled: item.disabled,
    })),
  }))
  const selected = modelKey(provider, model ?? '')
  const pickModel = (key: string) => {
    const split = key.indexOf('/')
    const next = key.slice(split + 1)
    onModel(key.slice(0, split), next || undefined)
  }
  const providerLabel = providers.find((item) => item.id === provider)?.label ?? provider
  const modelName = groups.flatMap((group) => group.options).find((option) => option.id === selected)?.label
    ?? (model ? modelFullLabel(model) : providerLabel)
  const effortName = effortDisplayLabel(effort)

  if (IS_MACOS && !chip) {
    return (
      <div {...macRow}>
        <ComposerRecipePopUps
          models={groups.flatMap((group) => group.options)}
          efforts={efforts}
          speeds={speeds}
          model={selected}
          effort={effort}
          speed={speed}
          approvals={approvals}
          approval={approval}
          onApproval={onApproval}
          modelName={modelName}
          effortName={effortName}
          disabled={false}
          onModel={pickModel}
          onEffort={(id) => onEffort(id || undefined)}
          onSpeed={onSpeed}
        />
      </div>
    )
  }

  const menu = (trigger: ReactNode, triggerClassName: string, side?: 'top') => (
    <RecipeMenu
      triggerClassName={triggerClassName}
      triggerLabel="Model"
      side={side}
      trigger={trigger}
      modelGroups={groups}
      model={selected}
      onModel={pickModel}
      efforts={efforts}
      effort={effort}
      onEffort={(id) => onEffort(id || undefined)}
      speeds={speeds}
      speed={speed}
      onSpeed={onSpeed}
      settings={[{ key: 'mode', label: 'Mode', options: approvals, value: approval, onChange: onApproval }]}
    />
  )
  if (chip) {
    return menu(
      <ModelChipLabel harness={provider} model={modelName} effort={effortName} speed={speed} hasChoice plain
        mode={approval === approvals[0]?.id ? undefined : approvals.find((option) => option.id === approval)?.label} />,
      'tm-menu-trigger',
      'top',
    )
  }

  return (
    <div className="tm-form-row">
      <span className="tm-form-label">Model</span>
      <div className="tm-form-control">
        {menu(
          <>
            <HarnessLogo harness={provider} size={14} color={harnessBrand(provider)?.bare ?? 'color10'} />
            <span className="tm-select-value">
              {modelName}
              {effortName ? <span className="tm-select-detail"> {effortName}</span> : null}
            </span>
            {speed === 'fast' || speed === 'ultrafast' ? <SessionSpeedMark speed={speed} size={12} /> : null}
            <ChevronDown size={13} color="color10" />
          </>,
          'tm-select',
        )}
      </div>
    </div>
  )
}
