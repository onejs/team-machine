import { style } from 'one'
import { Check, ChevronRight } from '~/interface/icons/lucide'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { providerDotCssColor } from '~/features/tm/launchWho'

export type LaunchModelColumnsProps = {
  providers: { id: string; label: string; disabled?: boolean }[]
  selectedProviderId: string
  onSelectProvider: (providerId: string) => void
  models: { id: string; label: string }[]
  selectedModelId?: string
  onSelectModel: (modelId: string | undefined) => void
  // the iPhone sheet's second pill row; the web picker leaves effort to its own control
  efforts?: { id: string; label: string }[]
  selectedEffortId?: string
  onSelectEffort?: (effortId: string | undefined) => void
  accounts?: { id: string; label: string; disabled?: boolean }[]
  selectedAccountId?: string
  onSelectAccount?: (accountId: string) => void
}

const grid = style(row, {
  width: '100%',
  alignItems: 'stretch',
  borderRadius: 'var(--c-radius-4)',
  border: '1px solid var(--color4)',
  backgroundColor: 'var(--color2)',
  overflow: 'hidden',
})
const leftColumn = style(column, {
  flex: '0 0 42%',
  minWidth: 0,
  padding: 6,
  gap: 2,
  borderRight: '1px solid var(--color4)',
})
const rightColumn = style(column, {
  flex: '1 1 58%',
  minWidth: 0,
  padding: 6,
  gap: 2,
})
const itemRow = style(row, {
  alignItems: 'center',
  gap: 7,
  minHeight: 32,
  padding: '0 8px',
  borderRadius: 7,
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})
const activeProviderRow = style(itemRow, {
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color4)' },
})
const activeModelRow = style(itemRow, {
  backgroundColor: {
    default: 'color-mix(in srgb, var(--accent9) 14%, transparent)',
    hover: 'color-mix(in srgb, var(--accent9) 18%, transparent)',
  },
})
const dot = style({
  width: 6,
  height: 6,
  borderRadius: 999,
  flexShrink: 0,
})
const itemLabel = style(textSize[2], singleLine, fill, { minWidth: 0, color: 'var(--color11)', fontWeight: '500' })
const activeProviderLabel = style(itemLabel, { color: 'var(--color12)', fontWeight: '600' })
const activeModelLabel = style(itemLabel, { color: 'var(--accent11)', fontWeight: '600' })

export function LaunchModelColumns({
  providers,
  selectedProviderId,
  onSelectProvider,
  models,
  selectedModelId,
  onSelectModel,
}: LaunchModelColumnsProps) {
  const effectiveModels = models.length ? models : [{ id: '', label: 'Default' }]
  return (
    <div {...grid}>
      <div {...leftColumn}>
        {providers.map((provider) => {
          const active = provider.id === selectedProviderId
          return (
            <div
              key={provider.id}
              {...(active ? activeProviderRow : itemRow)}
              role="button"
              aria-label={`Select ${provider.label} provider`}
              aria-pressed={active}
              aria-disabled={provider.disabled}
              style={{ opacity: provider.disabled ? 0.45 : undefined }}
              onClick={provider.disabled ? undefined : () => onSelectProvider(provider.id)}
            >
              <span {...dot} style={{ backgroundColor: providerDotCssColor(provider.id) }} />
              <span {...(active ? activeProviderLabel : itemLabel)}>{provider.label}</span>
              {active ? <ChevronRight size={12} color="color9" /> : null}
            </div>
          )
        })}
      </div>
      <div {...rightColumn}>
        {effectiveModels.map((model) => {
          const disabled = models.length === 0
          const active = !disabled && (selectedModelId ?? '') === model.id
          return (
            <div
              key={model.id || 'default'}
              {...(active ? activeModelRow : itemRow)}
              role="button"
              aria-label={disabled ? 'Model default' : `Select model ${model.label}`}
              aria-pressed={active}
              aria-disabled={disabled}
              style={{ opacity: disabled ? 0.5 : undefined }}
              onClick={disabled ? undefined : () => onSelectModel(model.id || undefined)}
            >
              <span {...(active ? activeModelLabel : itemLabel)}>{model.label}</span>
              {active ? <Check size={13} color="accent10" /> : null}
            </div>
          )
        })}
      </div>
    </div>
  )
}
