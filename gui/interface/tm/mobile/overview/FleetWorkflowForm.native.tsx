import { iOS } from 'one/ios'
import { useState } from 'react'
import type { ApiJsonValue, ApiWorkflow } from '~/features/tm/api'
import { useTeamMachineCommands } from '~/features/tm/store'
import { useWorkflowCatalog } from '~/features/tm/useWorkflowCatalog'
import { isLive } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useMachineConfigCatalogRow, useMachines, useProjects } from '~/features/workspace/useWorkspace'
import { NativeChoice, NativeSection, NativeTextField } from '~/ui/NativeChoice.ios'
import { sessionDisplayTitle } from '../../workspaceModel'
import { RowButton } from '../next/RowButton.native'
import { FleetLoopsSection } from './FleetLoopsSection.native'

const Swift = iOS

function record(value: ApiJsonValue | undefined): Record<string, ApiJsonValue> {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, ApiJsonValue>
    : {}
}

export function FleetWorkflowForm({
  sessions,
  preferredSessionId,
}: {
  sessions: readonly SessionRow[]
  preferredSessionId?: string
}) {
  const sources = sessions.filter((session) => session.machine_id && session.live !== false && isLive(session))
  const [sourceId, setSourceId] = useState(preferredSessionId)
  const source = sources.find((session) => session.id === sourceId) ?? sources[0]
  const { rows: projects } = useProjects()
  const { rows: machines } = useMachines()
  const machineId = source?.machine_id ?? machines.find((machine) => machine.role === 'self')?.machine_id
  const projectId = source?.project_id && projects.some((project) => project.project_id === source.project_id)
    ? source.project_id
    : undefined
  const catalog = useWorkflowCatalog(!!machineId, machineId, projectId)
  const configuration = useMachineConfigCatalogRow(machineId, undefined)
  const [workflowId, setWorkflowId] = useState<string>()
  const workflow = catalog.catalog.workflows.find((item) => item.id === workflowId)
  const scheduled = configuration.row?.fleet_configuration?.scheduled_commands?.filter((command) => command.in_scope) ?? []

  return (
    <>
      <NativeSection>
        {source ? <NativeChoice
          menu
          label="Run from"
          options={sources.map((session) => ({ value: session.id, label: sessionDisplayTitle(session) }))}
          selection={source.id}
          onSelect={(id) => {
            setWorkflowId(undefined)
            setSourceId(id)
          }}
        /> : <Swift.Text text="No live sessions" />}
      </NativeSection>
      <NativeSection>
        {workflow ? (
          <RowButton label="All workflows" symbol="list.bullet" onPress={() => setWorkflowId(undefined)} />
        ) : catalog.catalog.workflows.map((item) => (
          <RowButton
            key={item.id}
            label={item.title}
            subtitle={item.description || workflowTiming(item)}
            symbol="flowchart"
            disabled={!source}
            onPress={() => setWorkflowId(item.id)}
          />
        ))}
        {!catalog.catalog.workflows.length ? (
          <Swift.Text text={catalog.loading ? 'Loading workflows…' : catalog.error || 'No workflows configured'} />
        ) : null}
      </NativeSection>
      {workflow && source ? (
        <WorkflowInputs
          key={`${source.id}:${workflow.id}:${workflow.definition_revision}`}
          workflow={workflow}
          sourceId={source.id}
        />
      ) : null}
      {!workflow && scheduled.length ? (
        <NativeSection title="Scheduled commands">
          {scheduled.map((command) => (
            <Swift.LabeledContent
              key={command.id}
              label={command.id}
              value={`${every(command.every_secs)}, ${command.recipient}`}
            />
          ))}
        </NativeSection>
      ) : null}
      {workflow ? null : <FleetLoopsSection />}
    </>
  )
}

function every(seconds: number) {
  if (seconds % 3600 === 0) return `Every ${seconds / 3600} hr`
  if (seconds % 60 === 0) return `Every ${seconds / 60} min`
  return `Every ${seconds} sec`
}

function workflowTiming(workflow: ApiWorkflow) {
  const trigger = workflow.trigger
  if (!trigger) return undefined
  const timing = trigger.interval_seconds ? every(trigger.interval_seconds) : trigger.schedule
  return [timing, trigger.scope].filter(Boolean).join(', ')
}

function WorkflowInputs({ workflow, sourceId }: { workflow: ApiWorkflow; sourceId: string }) {
  const { startWorkflow } = useTeamMachineCommands()
  const [args, setArgs] = useState<Record<string, string>>({})
  const [composerText, setComposerText] = useState('')
  const [starting, setStarting] = useState(false)
  const [status, setStatus] = useState('')
  const schema = record(workflow.arguments)
  const required = Array.isArray(schema.required)
    ? schema.required.filter((name): name is string => typeof name === 'string')
    : []
  const fields = Object.entries(record(schema.properties))
  const canRun = !starting && required.every((name) => Object.hasOwn(args, name) && args[name].trim())
  const run = async () => {
    if (!canRun) return
    setStarting(true)
    setStatus('')
    const body = {
      workflow_id: workflow.id,
      definition_revision: workflow.definition_revision,
      composer_text: workflow.composer_text && composerText.trim() ? composerText : undefined,
      args: Object.fromEntries(Object.entries(args).filter(([, value]) => value.trim())),
    }
    try {
      await startWorkflow(sourceId, body)
      setStatus('Workflow started')
    } catch (error) {
      setStatus(error instanceof Error ? error.message : 'Could not start workflow')
    }
    setStarting(false)
  }

  return (
    <NativeSection title={workflow.title} footer={status}>
      {fields.map(([name, spec]) => {
        const property = record(spec)
        const title = typeof property.title === 'string' ? property.title : name
        const label = required.includes(name) ? title : `${title} (optional)`
        const select = (value: string) => setArgs((previous) => ({ ...previous, [name]: value }))
        return Array.isArray(property.enum) ? (
          <NativeChoice
            key={name}
            label={label}
            options={property.enum.flatMap((value) => typeof value === 'string' ? [{ value, label: value }] : [])}
            selection={args[name]}
            onSelect={select}
            menu
          />
        ) : <NativeTextField key={name} prompt={label} text={args[name] ?? ''} onChange={select} />
      })}
      {workflow.composer_text ? (
        <NativeTextField prompt="Message (optional)" text={composerText} onChange={setComposerText} />
      ) : null}
      <Swift.Button
        label={starting ? 'Starting…' : 'Run workflow'}
        systemImage="play.fill"
        swiftStyle={{ disabled: !canRun }}
        onPress={() => void run()}
      />
    </NativeSection>
  )
}
