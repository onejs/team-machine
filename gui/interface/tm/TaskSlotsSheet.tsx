import { style } from 'one'
import * as UI from 'one/ui'
import { useState } from 'react'
import { ChevronDown, ChevronRight } from '~/interface/icons/lucide'
import { compactEffortLabel } from '~/features/tm/launchWho'
import { column, row, smallButton, textSize } from '~/interface/layout'
import { Dialog } from '~/ui/Dialog'
import { EFFORT_LEVELS, placementLabel } from '~/features/tasks/taskSlots'
import { Segmented, Select, Switch } from './shellParts'
import { INHERIT, useTaskSlotsEditor, type TaskSlotsSheetProps } from './useTaskSlotsEditor'
import { sessionDisplayTitle } from './workspaceModel'

const form = style(column, { gap: 14 })
const card = style(column, {
  gap: 8,
  padding: '10px 12px',
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: 'var(--color2)',
})
const tightGroup = style(column, { gap: 'var(--c-space-1-5)' })
const spread = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 'var(--c-space-2)' })
const heading = style(textSize[2], { fontWeight: '600', color: 'var(--color10)' })
const rowLabel = style(textSize[3], { color: 'var(--color12)', fontWeight: '500' })
const caption = style(textSize[2], { color: 'var(--color9)' })
const errorCaption = style(textSize[2], { color: 'var(--red10)' })
const selectWrap = style(row, { minWidth: 140, maxWidth: 220, flexShrink: 0, alignItems: 'center', justifyContent: 'flex-end' })
const input = style({
  minHeight: 32,
  padding: '0 8px',
  font: 'inherit',
  color: 'var(--color12)',
  backgroundColor: 'var(--color4)',
  borderWidth: 0,
  borderRadius: 6,
})
const stepperBox = style(row, {
  alignItems: 'center',
  borderRadius: 8,
  backgroundColor: 'var(--color4)',
  overflow: 'hidden',
})
const stepperBtn = style(row, {
  width: 30,
  height: 28,
  alignItems: 'center',
  justifyContent: 'center',
  fontSize: 15,
  fontWeight: '600',
  color: 'var(--color12)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})
const disclosureBtn = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 8,
  minHeight: 32,
})

export function TaskSlotsSheet({ open, onOpenTask, onOpenSession, ...props }: TaskSlotsSheetProps) {
  const { onClose, seatNumber } = props
  const {
    rule, slots, preview, previewRows, previewError, groupOptions, roleOptions, targetOptions, workflowOptions, modelOptions,
    placementOptions, enabled, setEnabled, workers, setWorkers, slotSubtitle, onlineMachineCount, permissionsSummary,
    group: modelGroup, setGroup, effort, setEffort, placement, setPlacement,
    target, setTarget, permissions, setPermissions, workflow, setWorkflow, ceiling, setCeiling,
    setSelectedId, selected, draft, patchDraft, machineRows, leadMachine, canSave, save,
  } = useTaskSlotsEditor(props)
  const [machinesOpen, setMachinesOpen] = useState(false)
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const headingTitle = seatNumber ? `Slot ${seatNumber}` : 'Lane slots'
  const inheritEffortLabel = `Inherit (${compactEffortLabel(effort)})`

  return (
    <Dialog
      open={open}
      onOpenChange={(isOpen) => { if (!isOpen) onClose() }}
      title={headingTitle}
      subtitle={slotSubtitle}
      primary={{ label: 'Save', onPress: save, disabled: !canSave }}
    >
      <div {...form}>
        {selected && draft ? (
          <div {...tightGroup}>
            <span {...heading}>This slot</span>
            <div {...card}>
              {(slots?.series.length ?? 0) > 1 ? (
                <SelectRow
                  label="Series"
                  options={(slots?.series ?? []).map((series) => ({ value: series.task.id, label: series.task.title }))}
                  value={selected.task.id}
                  onChange={setSelectedId}
                />
              ) : (
                <DetailRow label="Series" value={selected.task.title} />
              )}
              <SelectRow label="Who" options={modelOptions} value={draft.model} onChange={(model) => patchDraft({ model })} />
              <SelectRow
                label="Effort"
                options={[{ value: INHERIT, label: inheritEffortLabel }, ...EFFORT_LEVELS]}
                value={draft.effort}
                onChange={(value) => patchDraft({ effort: value })}
              />
            </div>
          </div>
        ) : null}

        <div {...tightGroup}>
          <span {...heading}>Lane staffing</span>
          <div {...card}>
            <Toggle label="Enabled" checked={enabled} onChange={setEnabled} />
            {enabled ? (
              <>
                <div {...spread}>
                  <span {...rowLabel}>Workers</span>
                  <div {...row} style={{ alignItems: 'center', gap: 10 }}>
                    <span {...caption} style={{ fontVariantNumeric: 'tabular-nums' }}>{workers}</span>
                    <div {...stepperBox}>
                      <UI.Button {...stepperBtn} aria-label="Decrease workers" onClick={() => setWorkers(Math.max(1, workers - 1))}>−</UI.Button>
                      <UI.Button {...stepperBtn} aria-label="Increase workers" onClick={() => setWorkers(Math.min(16, workers + 1))}>+</UI.Button>
                    </div>
                  </div>
                </div>
                {groupOptions.length ? (
                  <SelectRow label="Default" options={groupOptions} value={modelGroup} onChange={setGroup} />
                ) : null}
                <Segmented
                  options={EFFORT_LEVELS}
                  value={effort}
                  onChange={setEffort}
                  stretch
                  accessibilityLabel="Effort"
                />
                <SelectRow label="Placement" options={placementOptions} value={placement} onChange={setPlacement} />
              </>
            ) : null}
          </div>
        </div>

        <div {...card}>
          <div
            {...disclosureBtn}
            role="button"
            tabIndex={0}
            aria-expanded={machinesOpen}
            onClick={() => setMachinesOpen((v) => !v)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault()
                setMachinesOpen((v) => !v)
              }
            }}
          >
            <span {...rowLabel}>Machines & scheduler</span>
            <div {...row} style={{ alignItems: 'center', gap: 4 }}>
              <span {...caption}>{onlineMachineCount} online</span>
              {machinesOpen ? <ChevronDown size={14} color="color9" /> : <ChevronRight size={14} color="color9" />}
            </div>
          </div>
          {machinesOpen ? (
            <div {...tightGroup}>
              {enabled ? <SelectRow label="Shell" options={targetOptions} value={target} onChange={setTarget} /> : null}
              {machineRows.map((machine) => (
                <DetailRow
                  key={machine.machine_id}
                  label={`${machine.label}${machine.machine_id === leadMachine?.machine_id ? ' (lead)' : ''}`}
                  value={!machine.online ? 'Offline' : machine.cpu_idle_percent == null ? 'Online' : `${Math.round(machine.cpu_idle_percent)}% idle`}
                />
              ))}
              {rule && rule.limit > 0 ? (
                <>
                  {previewRows.map((item) => (
                    <DetailRow key={item.id} label={item.title} value={item.detail} />
                  ))}
                  {previewError ? <span {...errorCaption}>{previewError}</span> : null}
                  {!preview ? <span {...caption}>Waiting for the scheduler</span> : null}
                  {preview && !previewRows.length && !previewError ? <span {...caption}>No series ready to start</span> : null}
                </>
              ) : null}
            </div>
          ) : null}

          <div
            {...disclosureBtn}
            role="button"
            tabIndex={0}
            aria-expanded={advancedOpen}
            onClick={() => setAdvancedOpen((v) => !v)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault()
                setAdvancedOpen((v) => !v)
              }
            }}
          >
            <span {...rowLabel}>Permissions & workflow</span>
            <div {...row} style={{ alignItems: 'center', gap: 4 }}>
              <span {...caption}>{permissionsSummary}</span>
              {advancedOpen ? <ChevronDown size={14} color="color9" /> : <ChevronRight size={14} color="color9" />}
            </div>
          </div>
          {advancedOpen ? (
            <div {...tightGroup}>
              {enabled ? (
                <>
                  <SelectRow label="Permissions" options={roleOptions} value={permissions} onChange={setPermissions} />
                  <SelectRow label="Workflow" options={workflowOptions} value={workflow} onChange={setWorkflow} />
                  <input {...input} aria-label="Workflow ceiling" placeholder="Workflow ceiling" value={ceiling} onChange={(event) => setCeiling(event.currentTarget.value)} />
                </>
              ) : null}
              {selected && draft ? (
                <>
                  <UI.Button {...smallButton} onClick={() => onOpenTask(selected.task.id)}>Open task: {selected.task.title}</UI.Button>
                  {selected.worker ? (
                    <UI.Button {...smallButton} onClick={() => onOpenSession(selected.worker!.id)}>Open worker: {sessionDisplayTitle(selected.worker)}</UI.Button>
                  ) : null}
                  {selected.blockers.map((blocker) => (
                    <UI.Button {...smallButton} key={blocker.id} onClick={() => onOpenTask(blocker.id)}>
                      Blocked on {blocker.title ?? blocker.id}
                    </UI.Button>
                  ))}
                  <input {...input} aria-label="Worker name" placeholder="Worker name" value={draft.slug} onChange={(event) => patchDraft({ slug: event.currentTarget.value })} />
                  <SelectRow
                    label="Series placement"
                    options={[{ value: INHERIT, label: `Inherit (${placementLabel(placement)})` }, ...placementOptions]}
                    value={draft.placement}
                    onChange={(value) => patchDraft({ placement: value })}
                  />
                  <Toggle label="Time sensitive" checked={draft.timeSensitive} onChange={(timeSensitive) => patchDraft({ timeSensitive })} />
                  <Toggle label="Needs Mac" checked={draft.needsMac} onChange={(needsMac) => patchDraft({ needsMac })} />
                </>
              ) : null}
            </div>
          ) : null}
        </div>
      </div>
    </Dialog>
  )
}

function SelectRow({
  label,
  options,
  value,
  onChange,
}: {
  label: string
  options: { value: string; label: string }[]
  value: string
  onChange: (value: string) => void
}) {
  return (
    <div {...spread}>
      <span {...rowLabel}>{label}</span>
      <div {...selectWrap}>
        <Select label={label} options={options} value={value} onChange={onChange} />
      </div>
    </div>
  )
}

function DetailRow({ label, value }: { label: string; value: string }) {
  return (
    <div {...spread}>
      <span {...rowLabel}>{label}</span>
      <span {...caption}>{value}</span>
    </div>
  )
}

function Toggle({ label, checked, onChange }: { label: string; checked: boolean; onChange: (checked: boolean) => void }) {
  return (
    <div {...spread}>
      <span {...rowLabel}>{label}</span>
      <Switch label={label} checked={checked} onCheckedChange={onChange} />
    </div>
  )
}
