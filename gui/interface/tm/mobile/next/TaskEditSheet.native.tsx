import { iOS } from 'one/ios'
import { useEffect, useMemo, useRef, useState } from 'react'
import { createTask, TIME_SENSITIVE_LABEL, updateTask } from '~/features/tasks/taskActions'
import { useTasks } from '~/features/tasks/useTasks'
import { useTeamMachineBoardRowData } from '~/features/tm/store'
import type { CompactTaskRow, TaskRow } from '~/features/tm/zeroSchema'
import { isFinishedTask, TASK_PRIORITIES, TASK_STATUSES } from '~/features/tasks/taskView'
import { NativeChoice, NativeForm, NativeSection, NativeTextField, NativeToggle } from '~/ui/NativeChoice.ios'
import { NativeFormSheet } from '../../NativeFormSheet.ios'
import { rankedWorkspaceProjectOptions } from '../workspacePickerModel'
import { RowButton } from './RowButton.native'

const Swift = iOS

// a native sheet that edits a task, or with no task creates one (under a
// parent when given). the caller keys it by opening, so each one starts from
// the task as it is, and a save writes only the fields that changed.
export function TaskEditSheet({
  task,
  parent,
  open,
  onClose,
}: {
  task?: TaskRow
  parent?: CompactTaskRow
  open: boolean
  onClose: () => void
}) {
  const [initial] = useState(task)
  const [title, setTitle] = useState(task?.title ?? '')
  const [status, setStatus] = useState(task?.status ?? 'open')
  const [priority, setPriority] = useState(String(task?.priority ?? 0))
  const [timeSensitive, setTimeSensitive] = useState(task?.labels.includes(TIME_SENSITIVE_LABEL) ?? false)
  const [body, setBody] = useState(task?.body ?? '')
  const [labels, setLabels] = useState(() => task?.labels
    .filter((label) => label !== TIME_SENSITIVE_LABEL)
    .map((label) => /[",]/.test(label) ? `"${label.replaceAll('"', '""')}"` : label)
    .join(', ') ?? '')
  const [blockers, setBlockers] = useState<readonly string[]>(task?.blocked_by ?? [])
  const [query, setQuery] = useState('')
  const { rows: taskRows } = useTasks(open && !!task)
  const taskId = task?.id
  const candidates = useMemo(() => {
    const term = query.trim().toLowerCase()
    if (!taskId || !term) return []
    return taskRows.filter((candidate) => candidate.id !== taskId && !blockers.includes(candidate.id) && (
      candidate.id === term || (!isFinishedTask(candidate.status) && candidate.title.toLowerCase().includes(term))
    )).slice(0, 12)
  }, [blockers, query, taskId, taskRows])
  // a long ledger syncs as a preview, so its notes stay read-only here
  const notesEditable = ![initial, task].some(
    (row) => (row?.extra as { body_truncated?: boolean } | null | undefined)?.body_truncated,
  )
  const projectOptions = useCreateProjectOptions(open && !task && !parent)
  const [pickedProject, setProject] = useState<string>()
  const project = pickedProject ?? projectOptions[0]?.value
  const [saving, setSaving] = useState(false)
  const pending = useRef(false)
  useEffect(() => () => { pending.current = false }, [open])
  const finishSave = (accepted: boolean) => {
    if (!pending.current) return
    pending.current = false
    setSaving(false)
    if (accepted) onClose()
  }
  const save = async () => {
    if (pending.current) return
    pending.current = true
    setSaving(true)
    const trimmed = title.trim()
    const selectedLabels = new Set(Array.from(
      `,${labels}`.matchAll(/,\s*(?:"((?:[^"]|"")*)"\s*(?=,|$)|([^,]*))/g),
      ([, quoted, plain]) => quoted?.replaceAll('""', '"') ?? plain.trim(),
    ).filter(Boolean))
    if (timeSensitive) selectedLabels.add(TIME_SENSITIVE_LABEL)
    else selectedLabels.delete(TIME_SENSITIVE_LABEL)
    if (!initial) {
      const saved = await createTask({
        title: trimmed,
        body: body.trim() || undefined,
        status,
        priority: Number(priority),
        labels: [...selectedLabels],
        project: parent?.project ?? project,
        parent_id: parent?.id,
      })
      finishSave(saved)
      return
    }
    const addedLabels = [...selectedLabels].filter((label) => !initial.labels.includes(label))
    const removedLabels = initial.labels.filter((label) => !selectedLabels.has(label))
    const originalBlockers = initial.blocked_by ?? []
    const addedBlockers = blockers.filter((id) => !originalBlockers.includes(id))
    const removedBlockers = originalBlockers.filter((id) => !blockers.includes(id))
    const changes = {
      ...(trimmed !== initial.title ? { title: trimmed } : null),
      ...(status !== initial.status ? { status } : null),
      ...(Number(priority) !== (initial.priority ?? 0) ? { priority: Number(priority) } : null),
      ...(notesEditable && body !== initial.body ? { body } : null),
      ...(addedLabels.length ? { labels: addedLabels } : null),
      ...(removedLabels.length ? { remove_labels: removedLabels } : null),
      ...(addedBlockers.length ? { blocked_by: addedBlockers } : null),
      ...(removedBlockers.length ? { remove_blockers: removedBlockers } : null),
    }
    const saved = !Object.keys(changes).length || await updateTask({ id: initial.id, ...changes })
    finishSave(saved)
  }
  const heading = task ? 'Edit Task' : parent ? 'New Subtask' : 'New Task'
  return (
    <NativeFormSheet
      open={open}
      onOpenChange={(next) => {
        if (!next) {
          pending.current = false
          onClose()
        }
      }}
      title={heading}
      confirm={{ label: task ? 'Save' : 'Add', disabled: saving || !title.trim(), onPress: save }}
    >
      <NativeForm disabled={saving}>
        <NativeSection title="Title">
          <Swift.TextField
            text={title}
            onTextChange={setTitle}
            prompt="Title"
            axis="vertical"
            swiftStyle={{ lineLimitWithClosedRange: { limit: { lower: 1, upper: 4 } } }}
          />
        </NativeSection>
        <NativeSection footer={parent ? `Part of ${parent.title}` : undefined}>
          {projectOptions.length > 1 ? (
            <NativeChoice label="Project" options={projectOptions} selection={project} onSelect={setProject} />
          ) : null}
          <NativeChoice label="Status" options={TASK_STATUSES} selection={status} onSelect={setStatus} />
          <NativeChoice label="Priority" options={TASK_PRIORITIES} selection={priority} onSelect={setPriority} />
          <NativeToggle label="Time sensitive" isOn={timeSensitive} onChange={setTimeSensitive} />
        </NativeSection>
        {notesEditable ? <NativeSection title="Notes">
          <Swift.TextField
            text={body}
            onTextChange={setBody}
            prompt="Notes"
            axis="vertical"
            swiftStyle={{ lineLimitWithClosedRange: { limit: { lower: 3, upper: 12 } } }}
          />
        </NativeSection> : null}
        <NativeSection title="Labels">
          <NativeTextField prompt="Comma-separated labels" text={labels} onChange={setLabels} />
        </NativeSection>
        {task ? (
          <NativeSection title="Prerequisites">
            {blockers.map((id) => (
              <Swift.Button
                key={id}
                label={`Remove ${taskRows.find((candidate) => candidate.id === id)?.title ?? id}`}
                systemImage="minus.circle"
                buttonRole="destructive"
                onPress={() => setBlockers((current) => current.filter((candidate) => candidate !== id))}
              />
            ))}
            <NativeTextField prompt="Find a task by title or ID" text={query} onChange={setQuery} />
            {candidates.map((candidate) => (
              <RowButton
                key={candidate.id}
                label={candidate.title}
                subtitle={candidate.id}
                symbol="plus.circle"
                chevron={false}
                onPress={() => {
                  setBlockers((current) => [...current, candidate.id])
                  setQuery('')
                }}
              />
            ))}
          </NativeSection>
        ) : null}
      </NativeForm>
    </NativeFormSheet>
  )
}

// a new top-level task files under a project, most used first.
function useCreateProjectOptions(enabled: boolean) {
  const { projectRows, worktreeRows, machineRows, sessionRows } = useTeamMachineBoardRowData(enabled)
  return useMemo(
    () =>
      enabled
        ? rankedWorkspaceProjectOptions(projectRows, worktreeRows, machineRows, sessionRows).map((option) => ({
            value: option.project.project_id,
            label: option.project.name,
          }))
        : [],
    [enabled, machineRows, projectRows, sessionRows, worktreeRows],
  )
}
