import { systemColor } from 'one'
import { iOS } from 'one/ios'
import { useState } from 'react'
import { compactEffortLabel } from '~/features/tm/launchWho'
import { NativeChoice, NativeDisclosure, NativeForm, NativeSection, NativeToggle } from '~/ui/NativeChoice.ios'
import { NativeFormSheet } from '../../NativeFormSheet.ios'
import { EFFORT_LEVELS, placementLabel } from '~/features/tasks/taskSlots'
import { INHERIT, useTaskSlotsEditor, type TaskSlotsSheetProps } from '../../useTaskSlotsEditor'
import { sessionDisplayTitle } from '../../workspaceModel'
import { RowButton } from './RowButton.native'

const Swift = iOS

export function SlotsSheet({
  lane,
  tasks,
  sessions,
  seatNumber,
  open,
  onClose,
  onOpenTask,
  onOpenSession,
}: TaskSlotsSheetProps) {
  const {
    rule, slots, preview, previewRows, previewError, groupOptions, roleOptions, targetOptions, workflowOptions, modelOptions,
    placementOptions, enabled, setEnabled, workers, setWorkers, staffingNote, slotSubtitle, onlineMachineCount,
    permissionsSummary, group, setGroup, effort, setEffort, placement, setPlacement,
    target, setTarget, permissions, setPermissions, workflow, setWorkflow, ceiling, setCeiling,
    setSelectedId, selected, draft, patchDraft, leadMachine, machineRows, canSave, save,
  } = useTaskSlotsEditor({ lane, tasks, sessions, seatNumber, onClose })
  const [machinesOpen, setMachinesOpen] = useState(false)
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const maxWorkers = Math.max(16, rule?.limit ?? 1, workers)
  const clampedWorkers = Math.max(1, Math.min(maxWorkers, Math.round(workers)))
  const heading = seatNumber ? `Slot ${seatNumber}` : 'Lane slots'
  const inheritEffortLabel = `Inherit (${compactEffortLabel(effort)})`

  return (
    <NativeFormSheet
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose()
      }}
      title={heading}
      confirm={{ label: 'Save', disabled: !canSave, onPress: save }}
    >
      <NativeForm>
        {selected && draft ? (
          <NativeSection title="This slot" footer={slotSubtitle}>
            {(slots?.series.length ?? 0) > 1 ? (
              <NativeChoice
                label="Series"
                options={(slots?.series ?? []).map((series) => ({ value: series.task.id, label: series.task.title }))}
                selection={selected.task.id}
                onSelect={setSelectedId}
                menu
              />
            ) : (
              <Swift.LabeledContent label="Series" value={selected.task.title} />
            )}
            <NativeChoice
              label="Who"
              options={modelOptions}
              selection={draft.model}
              onSelect={(model) => patchDraft({ model })}
              menu
            />
            <NativeChoice
              label="Effort"
              options={[{ value: INHERIT, label: inheritEffortLabel }, ...EFFORT_LEVELS]}
              selection={draft.effort}
              onSelect={(value) => patchDraft({ effort: value })}
              menu
            />
          </NativeSection>
        ) : null}

        <NativeSection title="Lane staffing" footer={selected ? undefined : slotSubtitle || staffingNote}>
          <NativeToggle label="Enabled" isOn={enabled} onChange={setEnabled} />
          {enabled ? (
            <>
              <Swift.HStack alignment="center" spacing={10}>
                <Swift.Text
                  text="Workers"
                  swiftStyle={{ fontSize: 17, foregroundStyle: systemColor.label }}
                />
                <Swift.Spacer />
                <Swift.Text
                  text={String(clampedWorkers)}
                  swiftStyle={{ fontSize: 17, foregroundStyle: systemColor.secondaryLabel }}
                />
                <Swift.Stepper
                  label=""
                  value={clampedWorkers}
                  in={[1, maxWorkers]}
                  step={1}
                  onValueChange={(next: number) => setWorkers(Math.max(1, Math.min(maxWorkers, Math.round(next))))}
                />
              </Swift.HStack>
              {groupOptions.length ? (
                <NativeChoice
                  label="Default"
                  options={groupOptions}
                  selection={group || undefined}
                  onSelect={setGroup}
                  menu
                />
              ) : null}
              <NativeChoice
                options={EFFORT_LEVELS}
                selection={effort}
                onSelect={setEffort}
                segmented
              />
              <NativeChoice
                label="Placement"
                options={placementOptions}
                selection={placement}
                onSelect={setPlacement}
                menu
              />
            </>
          ) : null}
        </NativeSection>

        <NativeSection>
          <NativeDisclosure
            label="Machines & scheduler"
            summary={`${onlineMachineCount} online`}
            isExpanded={machinesOpen}
            onExpandedChange={setMachinesOpen}
          >
            {enabled ? (
              <NativeChoice label="Shell" options={targetOptions} selection={target} onSelect={setTarget} menu />
            ) : null}
            {machineRows.map((machine) => (
              <Swift.LabeledContent
                key={machine.machine_id}
                label={`${machine.label}${machine.machine_id === leadMachine?.machine_id ? ' (lead)' : ''}`}
                value={
                  machine.online
                    ? [
                        machine.load_1m != null
                          ? `load ${machine.load_1m.toFixed(1)}${machine.cores ? `/${machine.cores}` : ''}`
                          : '',
                        machine.cpu_idle_percent != null ? `${Math.round(machine.cpu_idle_percent)}% idle` : '',
                        machine.live_sessions != null ? `${machine.live_sessions} sessions` : '',
                      ]
                        .filter(Boolean)
                        .join(', ') || 'Online'
                    : 'Offline'
                }
              />
            ))}
            {rule && rule.limit > 0 ? (
              <>
                {previewRows.map((row) => (
                  <Swift.LabeledContent key={row.id} label={row.title} value={row.detail} />
                ))}
                {previewError ? (
                  <Swift.Label label={previewError} systemImage="exclamationmark.circle" />
                ) : null}
                {!preview ? <Swift.Text text="Waiting for the scheduler" /> : null}
                {preview && !previewRows.length && !previewError ? <Swift.Text text="No series ready to start" /> : null}
              </>
            ) : null}
          </NativeDisclosure>

          <NativeDisclosure
            label="Permissions & workflow"
            summary={permissionsSummary}
            isExpanded={advancedOpen}
            onExpandedChange={setAdvancedOpen}
          >
            {enabled ? (
              <>
                <NativeChoice label="Permissions" options={roleOptions} selection={permissions} onSelect={setPermissions} menu />
                <NativeChoice label="Workflow" options={workflowOptions} selection={workflow} onSelect={setWorkflow} menu />
                <Swift.TextField text={ceiling} onTextChange={setCeiling} prompt="Workflow ceiling (optional)" />
              </>
            ) : null}
            {selected && draft ? (
              <>
                <RowButton
                  label={selected.task.title}
                  subtitle="Open task"
                  symbol="checklist"
                  chevron={false}
                  onPress={() => onOpenTask(selected.task.id)}
                />
                {selected.worker ? (
                  <RowButton
                    label={sessionDisplayTitle(selected.worker)}
                    subtitle="Open worker chat"
                    symbol="person.crop.circle"
                    chevron={false}
                    onPress={() => onOpenSession(selected.worker!.id)}
                  />
                ) : null}
                {selected.blockers.map((blocker) => (
                  <RowButton
                    key={blocker.id}
                    label={blocker.title ?? blocker.id}
                    subtitle={`Blocker is ${blocker.status ?? 'unknown'}`}
                    symbol="exclamationmark.octagon"
                    chevron={false}
                    onPress={() => onOpenTask(blocker.id)}
                  />
                ))}
                <Swift.TextField
                  text={draft.slug}
                  onTextChange={(slug: string) => patchDraft({ slug })}
                  prompt="Worker name"
                />
                <NativeChoice
                  label="Series placement"
                  options={[{ value: INHERIT, label: `Inherit (${placementLabel(placement)})` }, ...placementOptions]}
                  selection={draft.placement}
                  onSelect={(value) => patchDraft({ placement: value })}
                  menu
                />
                <NativeToggle label="Time sensitive" isOn={draft.timeSensitive} onChange={(timeSensitive) => patchDraft({ timeSensitive })} />
                <NativeToggle label="Needs Mac" isOn={draft.needsMac} onChange={(needsMac) => patchDraft({ needsMac })} />
              </>
            ) : null}
          </NativeDisclosure>
        </NativeSection>
      </NativeForm>
    </NativeFormSheet>
  )
}
