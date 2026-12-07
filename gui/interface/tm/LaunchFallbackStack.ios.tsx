import { One, systemColor } from 'one'
import { iOS } from 'one/ios'
import { Fragment, useState } from 'react'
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
import { LaunchModelColumns } from './LaunchModelColumns.ios'
import { NativeChoice } from '~/ui/NativeChoice.ios'

const Swift = iOS

export type LaunchFallbackStackProps = {
  catalog: ApiAgentCatalog
  entries: readonly WhoFallbackEntry[]
  onChange: (next: WhoFallbackEntry[]) => void
  onAdd: () => void
}

const BADGE_PRIMARY_BG = 'rgba(0, 122, 255, 0.14)'
const BADGE_MUTED_BG = 'rgba(120, 120, 128, 0.14)'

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
      updateEntry(entry.id, {
        id: entry.id,
        kind: 'group',
        groupId: groups[0]?.id ?? 'md',
        effort: 'standard',
      })
      return
    }
    const providerId = providers[0]?.id ?? 'claude'
    const firstModel = launchModels(catalog, providerId)[0]?.id
    const firstEffort = effortOptionsForAgent(catalog, providerId, firstModel)[0]?.id
    updateEntry(entry.id, {
      id: entry.id,
      kind: 'model',
      providerId,
      modelId: firstModel,
      effort: firstEffort,
    })
  }

  const kindOptions = [
    ...(groups.length ? [{ value: 'group', label: 'Group' }] : []),
    { value: 'model', label: 'Model' },
  ]

  return (
    <>
      {entries.map((entry, index) => {
        const display = describeWhoFallback(entry, catalog)
        const editing = editingId === entry.id
        const isFirst = index === 0
        const isLast = index === entries.length - 1
        const entryModels = entry.kind === 'model' ? launchModels(catalog, entry.providerId) : []
        const entryEfforts = entry.kind === 'model'
          ? effortOptionsForAgent(catalog, entry.providerId, entry.modelId).map((opt) => ({
              value: opt.id,
              label: compactEffortLabel(opt.id, opt.label),
            }))
          : []

        return (
          <Fragment key={entry.id}>
            <Swift.SwipeActions>
              <Swift.Button
                onPress={() => {
                  void One.Haptics.selection()
                  setEditingId(editing ? null : entry.id)
                }}
                swiftStyle={{ buttonStyle: 'plain' }}
              >
                <Swift.HStack alignment="center" spacing={10}>
                  <Swift.Text
                    text={String(index + 1)}
                    swiftStyle={{
                      fontSize: 12,
                      fontWeight: 'semibold',
                      foregroundStyle: isFirst ? systemColor.systemBlue : systemColor.secondaryLabel,
                      paddingLeading: 7,
                      paddingTrailing: 7,
                      paddingTop: 3,
                      paddingBottom: 3,
                      background: isFirst ? BADGE_PRIMARY_BG : BADGE_MUTED_BG,
                      cornerRadius: 11,
                    }}
                  />
                  <Swift.VStack alignment="leading" spacing={2}>
                    <Swift.HStack alignment="center" spacing={6}>
                      <Swift.Text
                        text={display.title}
                        swiftStyle={{
                          fontSize: 16,
                          fontWeight: 'semibold',
                          foregroundStyle: systemColor.label,
                          lineLimitWithOptionalInt: 1,
                        }}
                      />
                      <Swift.Text
                        text={display.kindLabel}
                        swiftStyle={{
                          fontSize: 11,
                          fontWeight: 'medium',
                          foregroundStyle: systemColor.secondaryLabel,
                          paddingLeading: 6,
                          paddingTrailing: 6,
                          paddingTop: 2,
                          paddingBottom: 2,
                          background: BADGE_MUTED_BG,
                          cornerRadius: 5,
                        }}
                      />
                    </Swift.HStack>
                    {display.subtitle ? (
                      <Swift.Text
                        text={display.subtitle}
                        swiftStyle={{
                          fontSize: 12,
                          foregroundStyle: systemColor.secondaryLabel,
                          lineLimitWithOptionalInt: 1,
                        }}
                      />
                    ) : null}
                  </Swift.VStack>
                  <Swift.Spacer minLength={6} />
                  {display.effortLabel ? (
                    <Swift.Text
                      text={display.effortLabel}
                      swiftStyle={{
                        fontSize: 14,
                        fontWeight: 'medium',
                        foregroundStyle: systemColor.systemBlue,
                      }}
                    />
                  ) : null}
                  <Swift.Image
                    systemName={editing ? 'chevron.up' : 'line.3.horizontal'}
                    swiftStyle={{
                      fontSize: 13,
                      foregroundStyle: systemColor.tertiaryLabel,
                    }}
                  />
                </Swift.HStack>
              </Swift.Button>
              <Swift.SwipeActions.Actions edge="trailing" allowsFullSwipe>
                <Swift.Button
                  label="Remove"
                  systemImage="trash"
                  buttonRole="destructive"
                  onPress={() => removeEntry(entry.id)}
                />
              </Swift.SwipeActions.Actions>
            </Swift.SwipeActions>

            {editing ? (
              <>
                {kindOptions.length > 1 ? (
                  <NativeChoice
                    options={kindOptions}
                    selection={entry.kind}
                    onSelect={(value) => switchKind(entry, value as WhoMode)}
                    segmented
                  />
                ) : null}
                {entry.kind === 'group' ? (
                  <>
                    <NativeChoice
                      label="Size"
                      options={groups.map((g) => ({ value: g.id, label: g.label }))}
                      selection={entry.groupId}
                      onSelect={(groupId) => updateEntry(entry.id, { ...entry, groupId })}
                      segmented={groups.length <= 4}
                    />
                    {groupMembersPreview(catalog, entry.groupId) ? (
                      <Swift.Text
                        text={groupMembersPreview(catalog, entry.groupId)!}
                        swiftStyle={{ fontSize: 12, foregroundStyle: systemColor.secondaryLabel }}
                      />
                    ) : null}
                    <NativeChoice
                      options={effortChoices}
                      selection={entry.effort ?? 'standard'}
                      onSelect={(effort) => updateEntry(entry.id, { ...entry, effort })}
                      segmented
                    />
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
                      <NativeChoice
                        options={entryEfforts}
                        selection={entry.effort ?? entryEfforts[0]?.value}
                        onSelect={(effort) => updateEntry(entry.id, { ...entry, effort })}
                        segmented
                      />
                    ) : null}
                  </>
                ) : null}
                <Swift.HStack alignment="center" spacing={16}>
                  <Swift.Button
                    label="Move up"
                    systemImage="arrow.up"
                    swiftStyle={{ disabled: isFirst, fontSize: 13 }}
                    onPress={() => onChange(moveFallback(entries, index, -1))}
                  />
                  <Swift.Button
                    label="Move down"
                    systemImage="arrow.down"
                    swiftStyle={{ disabled: isLast, fontSize: 13 }}
                    onPress={() => onChange(moveFallback(entries, index, 1))}
                  />
                  <Swift.Spacer />
                  <Swift.Button
                    label="Remove"
                    buttonRole="destructive"
                    swiftStyle={{ fontSize: 13 }}
                    onPress={() => removeEntry(entry.id)}
                  />
                </Swift.HStack>
              </>
            ) : null}
          </Fragment>
        )
      })}
      <Swift.Button
        onPress={() => {
          void One.Haptics.selection()
          onAdd()
        }}
      >
        <Swift.HStack alignment="center" spacing={6}>
          <Swift.Image
            systemName="plus"
            swiftStyle={{ fontSize: 14, fontWeight: 'semibold', foregroundStyle: systemColor.systemBlue }}
          />
          <Swift.Text
            text="Add fallback"
            swiftStyle={{ fontSize: 15, fontWeight: 'medium', foregroundStyle: systemColor.systemBlue }}
          />
        </Swift.HStack>
      </Swift.Button>
    </>
  )
}
