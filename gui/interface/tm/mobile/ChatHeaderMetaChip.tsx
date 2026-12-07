import { memo, useCallback, useMemo } from 'react'
import { useTeamMachineConnected, useTeamMachineMachineRowsSelector } from '~/features/tm/store'
import type { MachineRow, SessionRow } from '~/features/tm/zeroSchema'
import { compactMachineLabels, sessionMetaCard } from '../overviewModel'
import { SessionRowMeta } from '../SessionRowMeta'

const EMPTY_MACHINE_MAP: ReadonlyMap<string, MachineRow> = new Map()
const EMPTY_MACHINE_LABELS: Readonly<Record<string, string>> = {}

// the info chip in a chat's header capsule: where the session runs and on what
export const ChatHeaderMetaChip = memo(function ChatHeaderMetaChip({
  session,
  title,
  bare,
}: {
  session: SessionRow
  title: string
  bare?: boolean
}) {
  const machineId = session.machine_id
  const selectMachine = useCallback(
    (rows: readonly MachineRow[]) =>
      machineId ? rows.find((candidate) => candidate.machine_id === machineId) : undefined,
    [machineId],
  )
  const selectMachineShortLabel = useCallback(
    (rows: readonly MachineRow[]) =>
      machineId ? compactMachineLabels(rows)[machineId] : undefined,
    [machineId],
  )
  const machine = useTeamMachineMachineRowsSelector(selectMachine)
  const machineShortLabel = useTeamMachineMachineRowsSelector(selectMachineShortLabel)
  const headerMeta = useMemo(
    () =>
      sessionMetaCard(
        session,
        title,
        machine ? new Map([[machine.machine_id, machine]]) : EMPTY_MACHINE_MAP,
        machineId && machineShortLabel ? { [machineId]: machineShortLabel } : EMPTY_MACHINE_LABELS,
      ),
    [machine, machineId, machineShortLabel, session, title],
  )
  const connected = useTeamMachineConnected()
  return <SessionRowMeta card={headerMeta} showMachineStatus offline={!connected} bare={bare} />
})
