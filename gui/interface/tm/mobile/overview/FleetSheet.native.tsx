import { iOS } from 'one/ios'
import { useState } from 'react'
import { isLive } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useMachineConfigCatalogGlobals, useMachineConfigCatalogRow, useMachines, useProjects } from '~/features/workspace/useWorkspace'
import { NativeChoice, NativeForm, NativeSection } from '~/ui/NativeChoice.ios'
import { NativeFormSheet } from '../../NativeFormSheet.ios'
import type { LaneSlots } from '~/features/tasks/taskSlots'
import { RowButton } from '../next/RowButton.native'
import { FleetPoliciesSheet } from './FleetPoliciesSheet.native'
import { FleetWorkflowForm } from './FleetWorkflowForm.native'
import { FLEET_PANELS, type FleetPanel } from './fleetMenu'

const Swift = iOS

export function FleetSheet({
  panel,
  lanes,
  sessions,
  preferredSessionId,
  preferredMachineId,
  onClose,
  onOpenSession,
}: {
  panel: FleetPanel
  lanes: readonly LaneSlots[]
  sessions: readonly SessionRow[]
  preferredSessionId?: string
  preferredMachineId?: string
  onClose: () => void
  onOpenSession: (id: string) => void
}) {
  if (panel === 'fleet-policies') return <FleetPoliciesSheet onClose={onClose} />

  return (
    <NativeFormSheet
      open
      onOpenChange={(open) => { if (!open) onClose() }}
      title={FLEET_PANELS.find((item) => item.id === panel)?.title ?? 'Fleet'}
      closeLabel="Done"
    >
      <NativeForm>
        {panel === 'fleet-slots' ? (
          lanes.length ? lanes.map(({ lane, paused, allSeats }) => (
            <NativeSection key={lane.id} title={lane.title}>
              {paused ? <Swift.Text text="Paused" /> : null}
              {allSeats.map(({ number, series, detail }) => {
                const title = series ? `Slot ${number}: ${series.task.title}` : `Slot ${number}`
                const workerId = series?.worker?.id
                return workerId ? (
                  <RowButton
                    key={number}
                    label={title}
                    subtitle={detail}
                    symbol="bubble.left"
                    onPress={() => {
                      onClose()
                      onOpenSession(workerId)
                    }}
                  />
                ) : <InfoRow key={number} title={title} detail={detail} />
              })}
            </NativeSection>
          )) : <NativeSection><Swift.Text text="No staffed lanes" /></NativeSection>
        ) : null}
        {panel === 'fleet-workflows' ? (
          <FleetWorkflowForm sessions={sessions} preferredSessionId={preferredSessionId} />
        ) : null}
        {panel === 'fleet-profiles' ? <FleetProfiles preferredMachineId={preferredMachineId} /> : null}
        {panel === 'fleet-machines' ? <FleetMachines sessions={sessions} preferredMachineId={preferredMachineId} /> : null}
      </NativeForm>
    </NativeFormSheet>
  )
}

function FleetProfiles({ preferredMachineId }: { preferredMachineId?: string }) {
  const machines = useMachines()
  const projects = useProjects()
  const [machineId, setMachineId] = useState(preferredMachineId)
  const [projectId, setProjectId] = useState<string>()
  const machine = machines.rows.find((row) => row.machine_id === machineId) ?? machines.rows[0]
  const machineProjects = projects.rows.filter((row) => row.machine_id === machine?.machine_id)
  const project = machineProjects.find((row) => row.project_id === projectId)
  const catalog = useMachineConfigCatalogRow(machine?.machine_id, project?.project_id)
  const agents = catalog.row?.agent_catalog
  const profiles = agents?.runners.runners ?? []
  const groups = agents?.groups ?? []
  const loading = machines.result?.type !== 'complete' || (!!machine && catalog.result?.type !== 'complete')
  const byId = new Map(profiles.map((profile) => [profile.id, profile.presentation.label || profile.id]))

  return (
    <>
      {machine ? (
        <NativeSection>
          <NativeChoice
            label="Machine"
            options={machines.rows.map((row) => ({ value: row.machine_id, label: row.label }))}
            selection={machine.machine_id}
            onSelect={(next) => {
              setMachineId(next)
              setProjectId(undefined)
            }}
            menu
          />
          {machineProjects.length ? (
            <NativeChoice
              label="Project"
              options={[
                { value: '', label: 'Global' },
                ...machineProjects.map((row) => ({ value: row.project_id, label: row.name })),
              ]}
              selection={project?.project_id ?? ''}
              onSelect={(next) => setProjectId(next || undefined)}
              menu
            />
          ) : null}
        </NativeSection>
      ) : null}
      {agents ? (
        <>
          {groups.length ? (
            <NativeSection title="Runner groups">
              {groups.map((group) => (
                <InfoRow
                  key={group.id}
                  title={group.id}
                  detail={group.tiers.map((tier) => tier.map((id) => byId.get(id) ?? id).join(', ')).join(' → ')}
                />
              ))}
            </NativeSection>
          ) : null}
          <NativeSection title="Profiles">
            {profiles.map((profile) => (
              <InfoRow
                key={profile.id}
                title={profile.presentation.label || profile.id}
                detail={profile.available
                  ? profile.id
                  : profile.unavailable_reason || 'Unavailable'}
              />
            ))}
            {!profiles.length ? <Swift.Text text="No profiles configured" /> : null}
          </NativeSection>
          {agents.effort_levels?.length ? (
            <NativeSection title="Effort levels">
              {agents.effort_levels.map((level) => <Swift.Text key={level} text={level} />)}
            </NativeSection>
          ) : null}
          {agents.agents.length ? (
            <NativeSection title="Agents">
              {agents.agents.map((agent) => (
                <InfoRow
                  key={agent.id}
                  title={agent.presentation.label}
                  detail={[agent.permissions, agent.runtime.running ? 'Running' : agent.lifecycle.activation].filter(Boolean).join(', ')}
                />
              ))}
            </NativeSection>
          ) : null}
          {agents.roles?.length ? (
            <NativeSection title="Roles">
              {agents.roles.map((role) => <InfoRow key={role.id} title={role.id} detail={role.description ?? undefined} />)}
            </NativeSection>
          ) : null}
        </>
      ) : <NativeSection><Swift.Text text={loading ? 'Loading profiles…' : 'Profiles unavailable'} /></NativeSection>}
    </>
  )
}

function FleetMachines({ sessions, preferredMachineId }: {
  sessions: readonly SessionRow[]
  preferredMachineId?: string
}) {
  const machines = useMachines()
  const catalogs = useMachineConfigCatalogGlobals()
  const [contextMachineId, setContextMachineId] = useState(preferredMachineId)
  const contextCatalogs = catalogs.rows.filter((row) => row.fleet_configuration?.context)
  const contextCatalog = contextCatalogs.find((row) => row.machine_id === contextMachineId) ?? contextCatalogs[0]
  const context = contextCatalog?.fleet_configuration?.context
  const machineLabels = new Map(machines.rows.map((machine) => [machine.machine_id, machine.label]))
  const pools = new Map<string, { label: string; online: boolean }[]>()
  const poolByMachine = new Map<string, string>()
  const targets = new Map<string, string>()
  for (const { machine_id, fleet_configuration, agent_catalog } of catalogs.rows) {
    for (const name of fleet_configuration?.machine_pools ?? []) {
      if (!pools.has(name)) pools.set(name, [])
    }
    const pool = fleet_configuration?.machine_pool
    if (pool) poolByMachine.set(machine_id, pool)
    for (const target of agent_catalog.execution_targets ?? []) targets.set(target.id, target.label)
  }
  const activity = new Map<string, number>()
  for (const session of sessions) {
    if (session.execution_target && session.live !== false && isLive(session)) {
      activity.set(session.execution_target, (activity.get(session.execution_target) ?? 0) + 1)
    }
  }
  for (const machine of machines.rows) {
    const pool = poolByMachine.get(machine.machine_id)
    if (!pool) continue
    if (!pools.has(pool)) pools.set(pool, [])
    pools.get(pool)?.push(machine)
  }

  return (
    <>
      <NativeSection title="Machines">
        {machines.rows.map((machine) => (
          <InfoRow
            key={machine.machine_id}
            title={machine.label}
            detail={[
              machine.online ? 'Online' : 'Offline',
              poolByMachine.get(machine.machine_id),
              machine.online && machine.cpu_idle_percent != null ? `${Math.round(machine.cpu_idle_percent)}% idle` : undefined,
              machine.online && machine.live_sessions != null ? sessionCount(machine.live_sessions) : undefined,
            ].filter(Boolean).join(', ')}
          />
        ))}
        {!machines.rows.length ? (
          <Swift.Text text={machines.result?.type === 'complete' ? 'No machines' : 'Loading machines…'} />
        ) : null}
      </NativeSection>
      {pools.size ? (
        <NativeSection title="Pools">
          {[...pools].sort(([a], [b]) => a.localeCompare(b)).map(([name, members]) => (
            <InfoRow key={name} title={name} detail={`${members.filter((member) => member.online).length} of ${members.length} online`} />
          ))}
        </NativeSection>
      ) : null}
      {targets.size ? (
        <NativeSection title="Execution targets">
          {[...targets].sort(([a], [b]) => a.localeCompare(b)).map(([id, label]) => (
            <InfoRow key={id} title={label} detail={sessionCount(activity.get(id) ?? 0)} />
          ))}
        </NativeSection>
      ) : null}
      {context && contextCatalog ? (
        <NativeSection title="Managed files">
          {contextCatalogs.length > 1 ? (
            <NativeChoice
              label="Machine"
              menu
              options={contextCatalogs.map(({ machine_id }) => ({ value: machine_id, label: machineLabels.get(machine_id) ?? machine_id }))}
              selection={contextCatalog.machine_id}
              onSelect={setContextMachineId}
            />
          ) : null}
          <Swift.LabeledContent label="Context revision" value={context.applied?.slice(0, 12) ?? context.state} />
          {context.selected_sets.length ? <InfoRow title="Sets" detail={context.selected_sets.join(', ')} /> : null}
          {context.paths.map((path) => <Swift.Text key={path} text={path} />)}
        </NativeSection>
      ) : null}
    </>
  )
}

function sessionCount(count: number) {
  return `${count} live ${count === 1 ? 'session' : 'sessions'}`
}

function InfoRow({ title, detail }: { title: string; detail?: string }) {
  return (
    <Swift.VStack alignment="leading" spacing={3}>
      <Swift.Text text={title} />
      {detail ? <Swift.Text text={detail} swiftStyle={{ font: 'subheadline', foregroundColor: 'secondary' }} /> : null}
    </Swift.VStack>
  )
}
