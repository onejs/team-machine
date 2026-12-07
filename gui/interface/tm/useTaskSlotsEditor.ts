import { useMemo, useState } from 'react'
import { setTaskSlots, TIME_SENSITIVE_LABEL, updateTask } from '~/features/tasks/taskActions'
import type { SessionRow, CompactTaskRow } from '~/features/tm/zeroSchema'
import { useMachineConfigCatalogGlobals, useMachines } from '~/features/workspace/useWorkspace'
import { laneSlots, placementLabel, SLOT_PLACEMENTS, slotRule, type SeriesInfo } from '~/features/tasks/taskSlots'
import type { CompactTaskExtra } from '~/features/tasks/taskView'
import { useTaskSlotPreviews } from './useTaskSlotPreviews'

export const INHERIT = '__inherit__'
const NEEDS_MAC_LABEL = 'needs-mac'

export type TaskSlotsSheetProps = {
  lane: CompactTaskRow
  tasks: readonly CompactTaskRow[]
  sessions: readonly SessionRow[]
  seatNumber?: number
  open: boolean
  onClose: () => void
  onOpenTask: (id: string) => void
  onOpenSession: (id: string) => void
}

type SeriesDraft = {
  slug: string
  model: string
  effort: string
  placement: string
  timeSensitive: boolean
  needsMac: boolean
}

const draftOf = (series: SeriesInfo): SeriesDraft => ({
  slug: series.slug ?? '',
  model: series.model ?? INHERIT,
  effort: series.effort ?? INHERIT,
  placement: (series.task.extra as CompactTaskExtra | null)?.placement ?? INHERIT,
  timeSensitive: series.timeSensitive,
  needsMac: series.needsMac,
})

export function useTaskSlotsEditor({
  lane,
  tasks,
  sessions,
  seatNumber,
  onClose,
}: Pick<TaskSlotsSheetProps, 'lane' | 'tasks' | 'sessions' | 'seatNumber' | 'onClose'>) {
  const rule = slotRule(lane)
  const candidatePreview = useTaskSlotPreviews(sessions, !!rule?.limit).get(lane.id)
  const preview = (candidatePreview?.rule_updated_at ?? undefined) === rule?.updated_at ? candidatePreview : undefined
  const slots = useMemo(() => laneSlots(lane, tasks, sessions, preview), [lane, tasks, sessions, preview])
  const catalogs = useMachineConfigCatalogGlobals()
  const machines = useMachines()
  const catalog = useMemo(() => {
    const rows = catalogs.rows
    return (
      rows.find((row) => row.project_id === lane.project && row.agent_catalog.groups?.length) ??
      rows.find((row) => row.agent_catalog.groups?.length) ??
      rows[0]
    )
  }, [catalogs.rows, lane.project])
  const agentCatalog = catalog?.agent_catalog
  const groupOptions = useMemo(
    () => (agentCatalog?.groups ?? []).map((group) => ({ value: group.id, label: group.id })),
    [agentCatalog]
  )
  const roleOptions = useMemo(
    () => [
      { value: INHERIT, label: 'Group default' },
      ...(agentCatalog?.roles ?? []).map((role) => ({ value: role.id, label: role.id })),
    ],
    [agentCatalog]
  )
  const targetOptions = useMemo(
    () => [
      { value: INHERIT, label: agentCatalog?.execution_local_label ?? 'Local' },
      ...(agentCatalog?.execution_targets ?? []).map((target) => ({ value: target.id, label: target.label })),
    ],
    [agentCatalog]
  )
  const workflowOptions = useMemo(
    () => [
      { value: INHERIT, label: 'Fleet default' },
      ...(catalog?.workflow_catalog.workflows ?? []).map((workflow) => ({
        value: workflow.id,
        label: workflow.title || workflow.id,
      })),
    ],
    [catalog]
  )
  const taskTitle = (id: string) => tasks.find((task) => task.id === id)?.title ?? id
  const previewRows = preview ? [
    ...preview.in_flight.map((id) => ({ id, title: taskTitle(id), detail: 'Starting' })),
    ...preview.ready.map((entry) => ({
      id: entry.task,
      title: taskTitle(entry.task),
      detail: entry.decision === 'hold'
        ? ['Hold', entry.reason].filter(Boolean).join(', ')
        : [
            'Launch',
            entry.execution_target === 'local'
              ? targetOptions[0].label
              : targetOptions.find((target) => target.value === entry.execution_target)?.label ?? entry.execution_target,
            placementLabel(entry.placement),
            entry.preferred_model,
            entry.effort_level,
            entry.reason,
          ].filter(Boolean).join(', '),
    })),
  ] : []
  const lastError = preview?.last_launch_error
  const previewError = lastError
    ? [lastError.series ? taskTitle(lastError.series) : null, lastError.message].filter(Boolean).join(', ')
    : undefined
  const [enabled, setEnabled] = useState(!!rule && rule.limit > 0)
  const [workers, setWorkers] = useState(Math.max(1, rule?.limit ?? 1))
  const limit = enabled ? workers : 0
  const workerOptions = useMemo(
    () => Array.from({ length: Math.max(8, workers) }, (_, index) => ({ value: String(index + 1), label: String(index + 1) })),
    [workers]
  )
  const [group, setGroup] = useState(rule?.group ?? '')
  const [effort, setEffort] = useState(rule?.effort || 'standard')
  const [placement, setPlacement] = useState(rule?.placement ?? 'fleet')
  const [target, setTarget] = useState(rule?.execution_target ?? INHERIT)
  const [permissions, setPermissions] = useState(rule?.permissions ?? INHERIT)
  const [workflow, setWorkflow] = useState(rule?.workflow ?? INHERIT)
  const [ceiling, setCeiling] = useState(rule?.max ? String(rule.max) : '')
  const defaultGroupLabel = group || rule?.group || 'md'
  const modelOptions = useMemo(
    () => [
      { value: INHERIT, label: `Inherit (${defaultGroupLabel})` },
      ...(agentCatalog?.runners.runners ?? []).map((runner) => ({
        value: runner.id,
        label: runner.presentation.label || runner.id,
      })),
    ],
    [agentCatalog, defaultGroupLabel]
  )
  const placementOptions = useMemo(
    () => [
      ...SLOT_PLACEMENTS,
      ...machines.rows
        .filter((machine) => !SLOT_PLACEMENTS.some((option) => option.value === machine.label))
        .map((machine) => ({ value: machine.label, label: machine.label })),
    ],
    [machines.rows]
  )
  const onlineMachineCount = useMemo(
    () => machines.rows.filter((machine) => machine.online).length,
    [machines.rows]
  )
  const slotSubtitle = useMemo(() => {
    const leadName = rule?.lead || lane.title
    const occupied = slots?.occupied ?? 0
    const activeCount = enabled ? `${occupied} of ${workers} active` : 'paused'
    return `${leadName}, ${activeCount}`
  }, [enabled, lane.title, rule?.lead, slots?.occupied, workers])
  const permissionsSummary = useMemo(() => {
    const parts: string[] = []
    if (permissions !== INHERIT) parts.push(permissions)
    if (workflow !== INHERIT) {
      parts.push(workflowOptions.find((item) => item.value === workflow)?.label ?? workflow)
    }
    return parts.length ? parts.join(', ') : 'Default'
  }, [permissions, workflow, workflowOptions])
  const seatSeries = seatNumber
    ? slots?.allSeats.find((seat) => seat.number === seatNumber)?.series
    : undefined
  const [selectedId, setSelectedId] = useState<string | undefined>(
    seatSeries?.task.id ?? slots?.series[0]?.task.id
  )
  const [drafts, setDrafts] = useState<Record<string, SeriesDraft>>({})
  const selected = slots?.series.find((series) => series.task.id === selectedId) ?? slots?.series[0]
  const draft = selected ? (drafts[selected.task.id] ?? draftOf(selected)) : undefined
  const patchDraft = (patch: Partial<SeriesDraft>) => {
    if (!selected || !draft) return
    setDrafts((current) => ({ ...current, [selected.task.id]: { ...draft, ...patch } }))
  }
  const leadMachine = slots?.leadSession?.machine_id
    ? machines.rows.find((machine) => machine.machine_id === slots.leadSession?.machine_id)
    : undefined
  const machineRows = useMemo(() => {
    const rows = [...machines.rows].sort((a, b) => {
      if (a.machine_id === leadMachine?.machine_id) return -1
      if (b.machine_id === leadMachine?.machine_id) return 1
      return Number(b.online) - Number(a.online) || (b.cpu_idle_percent ?? 0) - (a.cpu_idle_percent ?? 0)
    })
    return rows.slice(0, 6)
  }, [leadMachine?.machine_id, machines.rows])
  // the scheduler only ever starts workers; pausing leaves running ones alone.
  const staffingNote = enabled
    ? `Team Machine starts up to ${workers} worker${workers === 1 ? '' : 's'} at a time on this lane's ready series.`
    : rule
      ? 'Paused. No new workers start, and any already running finish their series.'
      : `Off. Turn it on to have Team Machine start workers on this lane's ready series.`
  const runningLabel = enabled && preview ? `${preview.occupied} of ${preview.limit}` : undefined
  const leadLabel = rule
    ? `${rule.lead}${leadMachine ? ` on ${leadMachine.label}` : ''}${slots?.leadSession ? '' : ' (offline)'}`
    : undefined
  const parsedCeiling = ceiling.trim() ? Number(ceiling) : undefined
  const validCeiling = parsedCeiling === undefined || (Number.isSafeInteger(parsedCeiling) && parsedCeiling >= limit)
  const canSave = limit === 0 ? !!rule : !!(group || rule?.group) && !!effort && validCeiling
  const save = () => {
    if (!canSave) return
    setTaskSlots({
      id: lane.id,
      limit,
      group: group || rule?.group || '',
      effort,
      permissions: permissions === INHERIT ? '' : permissions,
      execution_target: target === INHERIT ? '' : target,
      placement,
      workflow: workflow === INHERIT ? '' : workflow,
      max: limit > 0 ? parsedCeiling : undefined,
    })
    for (const series of slots?.series ?? []) {
      const next = drafts[series.task.id]
      if (!next) continue
      const was = draftOf(series)
      const labels: string[] = []
      const remove: string[] = []
      if (next.model !== was.model) {
        if (was.model !== INHERIT) remove.push(`model:${was.model}`)
        if (next.model !== INHERIT) labels.push(`model:${next.model}`)
      }
      if (next.effort !== was.effort) {
        if (was.effort !== INHERIT) remove.push(`effort:${was.effort}`)
        if (next.effort !== INHERIT) labels.push(`effort:${next.effort}`)
      }
      if (next.timeSensitive !== was.timeSensitive)
        (next.timeSensitive ? labels : remove).push(TIME_SENSITIVE_LABEL)
      if (next.needsMac !== was.needsMac) (next.needsMac ? labels : remove).push(NEEDS_MAC_LABEL)
      const slug = next.slug.trim()
      updateTask({
        id: series.task.id,
        ...(labels.length ? { labels } : null),
        ...(remove.length ? { remove_labels: remove } : null),
        ...(next.placement !== was.placement
          ? { placement: next.placement === INHERIT ? 'inherit' : next.placement }
          : null),
        ...(slug !== (series.slug ?? '')
          ? {
              ...(series.slug ? { unassign: [series.slug] } : null),
              ...(slug ? { assignees: [slug] } : null),
            }
          : null),
      })
    }
    onClose()
  }
  return {
    agentCatalog, rule, slots, preview, previewRows, previewError, groupOptions, roleOptions, targetOptions, workflowOptions, modelOptions,
    placementOptions, enabled, setEnabled, workers, setWorkers, workerOptions, staffingNote, runningLabel, leadLabel, slotSubtitle,
    onlineMachineCount, permissionsSummary, group, setGroup, effort, setEffort, placement, setPlacement,
    target, setTarget, permissions, setPermissions, workflow, setWorkflow, ceiling, setCeiling,
    setSelectedId, selected, draft, patchDraft, leadMachine, machineRows, canSave, save,
  }
}
