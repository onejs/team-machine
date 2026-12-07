import { style } from 'one'
import { ArrowDown, ArrowUp, Plus, X } from '~/interface/icons/lucide'
import { useState } from 'react'
import type { ApiAgentCatalog } from '~/features/tm/api'
import { launchGroups, launchModels, launchProviders } from '~/features/tm/catalogProfiles'
import {
  compactEffortLabel,
  describeWhoFallback,
  groupMembersPreview,
  moveFallback,
  orderedEffortLevels,
  type WhoFallbackEntry,
  type WhoMode,
} from '~/features/tm/launchWho'
import { effortOptionsForAgent } from '~/features/tm/spawnModel'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { LaunchModelColumns } from './LaunchModelColumns'

export type LaunchFallbackStackProps = {
  catalog: ApiAgentCatalog
  entries: readonly WhoFallbackEntry[]
  onChange: (next: WhoFallbackEntry[]) => void
  onAdd: () => void
}

const stackCard = style(column, {
  borderRadius: 'var(--c-radius-4)',
  border: '1px solid var(--color4)',
  backgroundColor: 'var(--color2)',
  overflow: 'hidden',
})
const stackRow = style(row, {
  alignItems: 'center',
  gap: 10,
  minHeight: 42,
  padding: '6px 10px',
  borderBottom: '1px solid var(--color4)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})
const numBadge = style(row, {
  width: 22,
  height: 22,
  borderRadius: 11,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
  fontSize: 12,
  fontWeight: '600',
  backgroundColor: 'var(--color4)',
  color: 'var(--color10)',
})
const firstNumBadge = style(numBadge, {
  backgroundColor: 'color-mix(in srgb, var(--accent9) 16%, transparent)',
  color: 'var(--accent11)',
})
const kindBadge = style(textSize[1], {
  fontSize: 11,
  fontWeight: '500',
  padding: '1px 6px',
  borderRadius: 5,
  backgroundColor: 'var(--color4)',
  color: 'var(--color10)',
})
const rowTitle = style(textSize[3], singleLine, { fontWeight: '600', color: 'var(--color12)' })
const rowSub = style(textSize[1], singleLine, { color: 'var(--color9)' })
const effortPill = style(textSize[2], singleLine, { color: 'var(--accent10)', fontWeight: '600' })
const editorBox = style(column, {
  gap: 8,
  padding: 10,
  backgroundColor: 'var(--color1)',
  borderBottom: '1px solid var(--color4)',
})
const iconBtn = style(row, {
  width: 26,
  height: 26,
  borderRadius: 6,
  alignItems: 'center',
  justifyContent: 'center',
  color: 'var(--color10)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
  opacity: { disabled: 0.35 },
})
const addBtn = style(row, {
  alignItems: 'center',
  gap: 6,
  minHeight: 38,
  padding: '0 12px',
  color: 'var(--accent10)',
  fontSize: 14,
  fontWeight: '600',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})
const segTrack = style(row, {
  width: '100%',
  height: 30,
  borderRadius: 8,
  border: '1px solid var(--color4)',
  backgroundColor: 'var(--color2)',
  overflow: 'hidden',
})
const segItem = style(row, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  fontSize: 12,
  fontWeight: '600',
  color: 'var(--color10)',
})
const segItemActive = style(segItem, {
  backgroundColor: 'var(--color1)',
  color: 'var(--color12)',
})

export function LaunchFallbackStack({
  catalog,
  entries,
  onChange,
  onAdd,
}: LaunchFallbackStackProps) {
  const [editingId, setEditingId] = useState<string | null>(null)
  const providers = launchProviders(catalog)
  const groups = launchGroups(catalog)
  const effortChoices = orderedEffortLevels(catalog.effort_levels)

  const updateEntry = (id: string, nextEntry: WhoFallbackEntry) => {
    onChange(entries.map((entry) => (entry.id === id ? nextEntry : entry)))
  }

  const removeEntry = (id: string) => {
    if (editingId === id) setEditingId(null)
    onChange(entries.filter((entry) => entry.id !== id))
  }

  const switchKind = (entry: WhoFallbackEntry, nextKind: WhoMode) => {
    if (entry.kind === nextKind) return
    if (nextKind === 'group') {
      updateEntry(entry.id, { id: entry.id, kind: 'group', groupId: groups[0]?.id ?? 'md', effort: 'standard' })
      return
    }
    const providerId = providers[0]?.id ?? 'claude'
    const firstModel = launchModels(catalog, providerId)[0]?.id
    const firstEffort = effortOptionsForAgent(catalog, providerId, firstModel)[0]?.id
    updateEntry(entry.id, { id: entry.id, kind: 'model', providerId, modelId: firstModel, effort: firstEffort })
  }

  const kindOptions: { value: WhoMode; label: string }[] = [
    ...(groups.length ? [{ value: 'group' as const, label: 'Group' }] : []),
    { value: 'model' as const, label: 'Model' },
  ]

  return (
    <div {...stackCard}>
      {entries.map((entry, index) => {
        const display = describeWhoFallback(entry, catalog)
        const editing = editingId === entry.id
        const entryModels = entry.kind === 'model' ? launchModels(catalog, entry.providerId) : []
        const entryEfforts = entry.kind === 'model'
          ? effortOptionsForAgent(catalog, entry.providerId, entry.modelId).map((opt) => ({
              value: opt.id,
              label: compactEffortLabel(opt.id, opt.label),
            }))
          : []
        return (
          <div key={entry.id} {...column}>
            <div {...stackRow} onClick={() => setEditingId(editing ? null : entry.id)}>
              <span {...(index === 0 ? firstNumBadge : numBadge)}>{index + 1}</span>
              <div {...column} style={{ flex: 1, minWidth: 0, gap: 1 }}>
                <div {...row} style={{ alignItems: 'center', gap: 6 }}>
                  <span {...rowTitle}>{display.title}</span>
                  <span {...kindBadge}>{display.kindLabel}</span>
                </div>
                {display.subtitle ? <span {...rowSub}>{display.subtitle}</span> : null}
              </div>
              {display.effortLabel ? <span {...effortPill}>{display.effortLabel}</span> : null}
              <div
                {...iconBtn}
                role="button"
                aria-label="Move fallback up"
                aria-disabled={index === 0}
                data-disabled={index === 0 || undefined}
                onClick={(event) => {
                  event.stopPropagation()
                  if (index > 0) onChange(moveFallback(entries, index, -1))
                }}
              >
                <ArrowUp size={13} />
              </div>
              <div
                {...iconBtn}
                role="button"
                aria-label="Move fallback down"
                aria-disabled={index === entries.length - 1}
                data-disabled={index === entries.length - 1 || undefined}
                onClick={(event) => {
                  event.stopPropagation()
                  if (index < entries.length - 1) onChange(moveFallback(entries, index, 1))
                }}
              >
                <ArrowDown size={13} />
              </div>
              <div
                {...iconBtn}
                role="button"
                aria-label={`Remove ${display.title}`}
                onClick={(event) => {
                  event.stopPropagation()
                  removeEntry(entry.id)
                }}
              >
                <X size={13} />
              </div>
            </div>
            {editing ? (
              <div {...editorBox}>
                {kindOptions.length > 1 ? (
                  <div {...segTrack}>
                    {kindOptions.map((opt) => (
                      <div
                        key={opt.value}
                        {...(entry.kind === opt.value ? segItemActive : segItem)}
                        role="button"
                        onClick={() => switchKind(entry, opt.value)}
                      >
                        {opt.label}
                      </div>
                    ))}
                  </div>
                ) : null}
                {entry.kind === 'group' ? (
                  <>
                    <div {...segTrack}>
                      {groups.map((g) => (
                        <div
                          key={g.id}
                          {...(entry.groupId === g.id ? segItemActive : segItem)}
                          role="button"
                          onClick={() => updateEntry(entry.id, { ...entry, groupId: g.id })}
                        >
                          {g.label}
                        </div>
                      ))}
                    </div>
                    {groupMembersPreview(catalog, entry.groupId) ? (
                      <span {...rowSub}>{groupMembersPreview(catalog, entry.groupId)}</span>
                    ) : null}
                    <div {...segTrack}>
                      {effortChoices.map((eff) => (
                        <div
                          key={eff.value}
                          {...((entry.effort ?? 'standard') === eff.value ? segItemActive : segItem)}
                          role="button"
                          onClick={() => updateEntry(entry.id, { ...entry, effort: eff.value })}
                        >
                          {eff.label}
                        </div>
                      ))}
                    </div>
                  </>
                ) : null}
                {entry.kind === 'model' ? (
                  <>
                    <LaunchModelColumns
                      providers={providers}
                      selectedProviderId={entry.providerId}
                      onSelectProvider={(providerId) => {
                        const nextModel = launchModels(catalog, providerId)[0]?.id
                        const nextEfforts = effortOptionsForAgent(catalog, providerId, nextModel)
                        const nextEffort = nextEfforts.some((e) => e.id === entry.effort)
                          ? entry.effort
                          : nextEfforts[0]?.id
                        updateEntry(entry.id, { ...entry, providerId, modelId: nextModel, effort: nextEffort })
                      }}
                      models={entryModels}
                      selectedModelId={entry.modelId}
                      onSelectModel={(modelId) => {
                        const nextEfforts = effortOptionsForAgent(catalog, entry.providerId, modelId)
                        const nextEffort = nextEfforts.some((e) => e.id === entry.effort)
                          ? entry.effort
                          : nextEfforts[0]?.id
                        updateEntry(entry.id, { ...entry, modelId, effort: nextEffort })
                      }}
                    />
                    {entryEfforts.length > 1 ? (
                      <div {...segTrack}>
                        {entryEfforts.map((eff) => (
                          <div
                            key={eff.value}
                            {...((entry.effort ?? entryEfforts[0]?.value) === eff.value ? segItemActive : segItem)}
                            role="button"
                            onClick={() => updateEntry(entry.id, { ...entry, effort: eff.value })}
                          >
                            {eff.label}
                          </div>
                        ))}
                      </div>
                    ) : null}
                  </>
                ) : null}
              </div>
            ) : null}
          </div>
        )
      })}
      <div {...addBtn} role="button" aria-label="Add fallback" onClick={onAdd}>
        <Plus size={14} />
        <span>Add fallback</span>
      </div>
    </div>
  )
}
