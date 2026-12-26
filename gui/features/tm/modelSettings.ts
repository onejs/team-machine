import { useMemo, useState } from 'react'
import { useMachineConfigCatalogRow } from '~/features/workspace/useWorkspace'
import { effortDisplayLabel } from './effort'
import type { ModelListing, TreeSetting } from './fleetPolicy'
import { TeamMachineClient } from './api'
import { activeCloudBootstrapMachineID, cloudConnectionMode, sendActiveCloudMachineCommand } from './cloud/cloudConnectionRuntime'
import { nextCloudCommandID } from './cloud/commandID'
import { useTeamMachineConnectionValue, useTeamMachineMachineRowsSelector } from './store'
import type { MachineRow } from './zeroSchema'

export type ModelEffort = { id: string; label: string; offered: boolean }
export type ModelSetting = { name: string; provider: string; label: string; enabled: boolean; efforts: readonly ModelEffort[]; startsAt?: string }
export type ModelChange = { enabled: boolean } | { startsAt: string } | { effort: string; offered: boolean }

const selfMachine = (rows: readonly MachineRow[]) => rows.find((row) => row.role === 'self')?.machine_id

function toSetting(name: string, listing: ModelListing): ModelSetting {
  return { name, provider: listing.provider, label: listing.label, enabled: listing.enabled, efforts: (listing.efforts ?? []).map(level => ({ ...level, label: effortDisplayLabel(level.id, level.label) ?? level.label })), startsAt: listing.starts_at }
}

export function useModelSettings() {
  const connection = useTeamMachineConnectionValue()
  const self = useTeamMachineMachineRowsSelector(selfMachine)
  const edge = cloudConnectionMode() === 'edge'
  const machineId = edge ? activeCloudBootstrapMachineID() : self
  const [error, setError] = useState<string>()
  async function save(name: string, change: TreeSetting) {
    setError(undefined)
    try {
      if (edge && machineId) {
        await sendActiveCloudMachineCommand({
          machineID: machineId,
          kind: 'model-setting-save',
          commandID: nextCloudCommandID(machineId, 'model-setting-save'),
          payload: { name, change },
        })
      } else {
        const client = new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin })
        await client.saveTreeSetting('models', name, change)
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Could not save model settings.')
    }
  }
  const { row, result } = useMachineConfigCatalogRow(machineId, undefined)
  const listings = row?.fleet_configuration?.models
  const runners = row?.agent_catalog.runners.runners
  const startModel = Object.entries(listings ?? {}).find(([, model]) => model.new_chat)?.[0]
  const providers = useMemo(() => {
    const groups = new Map<string, ModelSetting[]>()
    for (const [name, listing] of Object.entries(listings ?? {})) {
      groups.set(listing.provider, [...(groups.get(listing.provider) ?? []), toSetting(name, listing)])
    }
    return [...groups].map(([id, models]) => ({
      id,
      label: runners?.find((runner) => runner.id === id)?.presentation.label ?? id,
      models: models.sort((a, b) => a.label.localeCompare(b.label)),
    }))
  }, [listings, runners])
  return {
    providers, startModel, error, save, loading: result?.type !== 'complete',
    setStartModel: (name: string) => save(name, { new_chat: true }),
  }
}

export function useModelSetting(name: string) {
  const { providers, save, error } = useModelSettings()
  const model = providers.flatMap((provider) => provider.models).find((model) => model.name === name)
  return { model, change: (next: ModelChange) => save(name, 'startsAt' in next ? { starts_at: next.startsAt } : next), error }
}
