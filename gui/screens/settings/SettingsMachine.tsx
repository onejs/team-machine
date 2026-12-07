import { One, style } from 'one'
import * as UI from 'one/ui'
import { useState, type ReactNode } from 'react'
import { TeamMachineClient } from '~/features/tm/api'
import type { Automation, ModelListing } from '~/features/tm/fleetPolicy'
import { useTeamMachineConnectionValue, useTeamMachineMachineRowsSelector } from '~/features/tm/store'
import type { MachineRow, MachineWithStorage } from '~/features/tm/zeroSchema'
import { useMachineConfigCatalogRow, useMachines } from '~/features/workspace/useWorkspace'
import { column, fill } from '~/interface/layout'
import { IS_MACOS } from '~/features/tm/platform'
import { formatByteCount } from '~/interface/tm/overviewModel'
import { Switch } from '~/interface/tm/shellParts'
import { SettingsScreenChrome } from './SettingsScreenChrome'
import { InfoRow, Row, Section, settingsError, settingsNote, settingsRowDetail, settingsRowTitle } from './SettingsScreenRows'

const metadata = style(settingsRowDetail, { overflowWrap: 'anywhere' })
const details = style(column, fill, { gap: IS_MACOS ? 2 : 4, minWidth: 0, paddingBlock: IS_MACOS ? 2 : 6 })
const switchWrap = style({ flexShrink: 0, marginLeft: 12 })
const selectMachine = (rows: readonly MachineRow[]) => rows.find((row) => row.role === 'self')?.machine_id
const UNITS: [number, string][] = [[86400, 'day'], [3600, 'hour'], [60, 'minute'], [1, 'second']]
const UNIT_SECONDS: Record<string, number> = { d: 86400, h: 3600, m: 60, s: 1 }

// schedules carry `every` as a count and unit ("3600s", "1d")
function cadenceText(every: string) {
  const parsed = every.match(/^(\d+)([dhms])$/)
  if (!parsed) return `Every ${every}`
  const total = Number(parsed[1]) * UNIT_SECONDS[parsed[2]]
  const [size, unit] = UNITS.find(([size]) => total % size === 0) ?? UNITS[3]
  const count = total / size
  return count === 1 ? `Every ${unit}` : `Every ${count} ${unit}s`
}

// schedules name machines by label or by enrollment id; ids this client cannot name are counted
function machinesText(names: string[], labels: Map<string, string>) {
  const shown = names.flatMap((name) => labels.get(name) ?? (/^mc-[a-z0-9]{10,}$/.test(name) ? [] : name))
  const others = names.length - shown.length
  if (!others) return `On ${shown.join(', ')}`
  const rest = `${others} ${others === 1 ? 'other machine' : 'other machines'}`
  return shown.length ? `On ${shown.join(', ')} and ${rest}` : `On ${rest}`
}

function useMachineConfiguration() {
  const machineId = useTeamMachineMachineRowsSelector(selectMachine)
  const { row, result } = useMachineConfigCatalogRow(machineId, undefined)
  return { machineId, row, configuration: row?.fleet_configuration, loading: result?.type !== 'complete' }
}

export function MachineHealthSection() {
  const { configuration } = useMachineConfiguration()
  const checks = configuration?.local_status?.checks
  if (!checks?.length) return null
  return (
    <Section title="Machine health">
      {checks.map((check) => check.name === 'Provider sign-in' ? (
        <Row key={check.name}>
          <div {...details}>
            <span {...settingsRowTitle}>{check.name}</span>
            <span {...settingsRowDetail}>{check.detail}</span>
          </div>
        </Row>
      ) : <InfoRow key={check.name} label={check.name} value={check.detail} />)}
    </Section>
  )
}

// a config tree entry with an on/off switch; the change lands through the context writer
function TreeToggleRow({ folder, name, title, enabled, children }: {
  folder: 'schedules' | 'models'
  name: string
  title: string
  enabled: boolean
  children: ReactNode
}) {
  const connection = useTeamMachineConnectionValue()
  const [pendingEnabled, setPendingEnabled] = useState<boolean | null>(null)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')

  async function setEnabled(next: boolean) {
    setPendingEnabled(next)
    setSaving(true)
    setError('')
    setNotice('')
    try {
      const client = new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin })
      const result = await client.saveTreeEnabled(folder, name, next)
      if (result.publish_required) {
        setPendingEnabled(null)
        setNotice('Saved in context. Publish and deploy to apply.')
      }
    } catch (cause) {
      setPendingEnabled(null)
      setError(cause instanceof Error ? cause.message : 'Could not save')
    } finally {
      setSaving(false)
    }
  }

  if (pendingEnabled !== null && pendingEnabled === enabled && !saving) {
    setPendingEnabled(null)
  }

  const toggle = {
    checked: pendingEnabled ?? enabled,
    disabled: saving || connection.status !== 'live',
    onCheckedChange: (next: boolean) => void setEnabled(next),
  }
  return (
    <Row testID={`settings-${folder}-${name}`}>
      <div {...details}>
        {children}
        {error ? <span {...settingsError} role="alert">{error}</span> : null}
        {notice ? <span {...metadata} role="status">{notice}</span> : null}
      </div>
      <div {...switchWrap}>
        {One.platform === 'ios' ? (
          <UI.Switch.Root aria-label={title} {...toggle}>
            <UI.Switch.Thumb />
          </UI.Switch.Root>
        ) : <Switch label={title} {...toggle} />}
      </div>
    </Row>
  )
}

function AutomationRow({ name, automation, machineLabels }: { name: string; automation: Automation; machineLabels: Map<string, string> }) {
  const cadence = automation.always ? 'Runs continuously' : automation.every ? cadenceText(automation.every) : automation.cron
  return (
    <TreeToggleRow folder="schedules" name={name} title={automation.title} enabled={automation.enabled}>
      <span {...settingsRowTitle}>{automation.title}</span>
      <span {...settingsRowDetail}>{automation.description}</span>
      <span {...metadata}>{[cadence, automation.model_runs].filter(Boolean).join(', ')}</span>
      {automation.machines?.length ? <span {...metadata}>{machinesText(automation.machines, machineLabels)}</span> : null}
    </TreeToggleRow>
  )
}

export function AutomationsSettings() {
  const { configuration, loading } = useMachineConfiguration()
  const machines = useMachines()
  const machineLabels = new Map(machines.rows.map((row) => [row.machine_id, row.label]))
  const automations = Object.entries(configuration?.automations ?? {}).sort(([, a], [, b]) => a.title.localeCompare(b.title))
  return (
    <SettingsScreenChrome detailTitle="Automations">
      <Section>
        {automations.length
          ? automations.map(([name, automation]) => <AutomationRow key={name} name={name} automation={automation} machineLabels={machineLabels} />)
          : <Row><span {...settingsNote}>{loading ? 'Loading automations…' : 'Automations unavailable on this machine.'}</span></Row>}
      </Section>
    </SettingsScreenChrome>
  )
}

// every model the tree defines, by provider; a model switched off leaves pickers and sizes
export function ModelsSettings() {
  const { row, configuration, loading } = useMachineConfiguration()
  const providers = new Map<string, [string, ModelListing][]>()
  for (const entry of Object.entries(configuration?.models ?? {})) {
    providers.set(entry[1].provider, [...(providers.get(entry[1].provider) ?? []), entry])
  }
  const providerLabel = (id: string) => row?.agent_catalog.runners.runners.find((runner) => runner.id === id)?.presentation.label ?? id
  return (
    <SettingsScreenChrome detailTitle="Models">
      {providers.size ? [...providers].map(([provider, models]) => (
        <Section key={provider} title={providerLabel(provider)}>
          {models.sort(([, a], [, b]) => a.label.localeCompare(b.label)).map(([name, model]) => (
            <TreeToggleRow key={name} folder="models" name={name} title={model.label} enabled={model.enabled}>
              <span {...settingsRowTitle}>{model.label}</span>
            </TreeToggleRow>
          ))}
        </Section>
      )) : (
        <Section>
          <Row><span {...settingsNote}>{loading ? 'Loading models…' : 'Models unavailable on this machine.'}</span></Row>
        </Section>
      )}
    </SettingsScreenChrome>
  )
}

export function StorageSettings() {
  const { machineId, configuration, loading } = useMachineConfiguration()
  const machines = useMachines()
  const machine: MachineWithStorage | undefined = machines.rows.find((row) => row.machine_id === machineId)
  const volumes = machine?.storage?.volumes ?? []
  const storage = configuration?.local_status?.storage

  return (
    <SettingsScreenChrome detailTitle="Storage">
      <Section title="Volumes">
        {volumes.length
          ? volumes.map((volume) => (
              <InfoRow key={volume.filesystem_id} label={volume.mount_path} value={`${formatByteCount(volume.total_bytes - volume.free_bytes)} used, ${formatByteCount(volume.free_bytes)} free`} />
            ))
          : <InfoRow label="Available space" value={formatByteCount(machine?.disk_free_bytes) || 'Unavailable'} />}
      </Section>
      {storage ? (
        <>
          <Section title="Retired worktrees">
            <InfoRow label="Awaiting cleanup" value={String(storage.retired_count)} />
            {storage.recent_retired.map((item) => <RetirementRow key={item.entry} item={item} />)}
          </Section>
          <Section title="Recoveries">
            <InfoRow label="Retained worktrees" value={String(storage.recovery_count)} />
            {storage.recent_recoveries.map((item) => <RetirementRow key={item.entry} item={item} />)}
          </Section>
        </>
      ) : <Section><Row><span {...settingsNote}>{loading ? 'Loading storage…' : 'Worktree storage unavailable.'}</span></Row></Section>}
    </SettingsScreenChrome>
  )
}

function RetirementRow({ item }: { item: { path: string; entry: string; retired_at_ms: number } }) {
  return (
    <Row>
      <div {...details}>
        <span {...settingsRowTitle}>{item.path.split('/').pop() || item.path}</span>
        <span {...metadata}>{new Date(item.retired_at_ms).toLocaleString()}</span>
      </div>
    </Row>
  )
}
