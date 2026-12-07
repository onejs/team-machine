import { useMemo } from "react";

import { useTeamMachineOverviewRowData } from "~/features/tm/store";
import type { MachineRow, SessionRow, WorktreeRow } from "~/features/tm/zeroSchema";

export function useControlRoomRows() {
  const rows = useTeamMachineOverviewRowData();
  const sessionById = useMemo(() => {
    const byId = new Map<string, SessionRow>();
    for (const session of rows.sessionRows) byId.set(session.id, session);
    return byId;
  }, [rows.sessionRows]);
  const worktreeById = useMemo(() => {
    const byId = new Map<string, WorktreeRow>();
    for (const worktree of rows.worktreeRows) byId.set(worktree.worktree_id, worktree);
    return byId;
  }, [rows.worktreeRows]);
  const { machineById, selfMachine } = useMemo(() => {
    const byId = new Map<string, MachineRow>();
    let ownMachine: MachineRow | undefined;
    for (const machine of rows.machineRows) {
      byId.set(machine.machine_id, machine);
      if (machine.role === "self") ownMachine = machine;
    }
    return { machineById: byId, selfMachine: ownMachine };
  }, [rows.machineRows]);
  const self = selfMachine?.machine_id ?? "local";

  return {
    rows,
    sessionById,
    worktreeById,
    machineById,
    self,
    selfMachine,
  };
}
