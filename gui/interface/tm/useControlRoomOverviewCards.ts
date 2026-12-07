import { useMemo } from "react";
import type { MachineRow, ProjectRow, SessionRow, TaskAssignmentRow, WorktreeRow } from "~/features/tm/zeroSchema";
import { partitionOverviewCards } from "./overviewGridNativeModel";
import { buildOverview, type OverviewAgentPresentations, type OverviewCard as OverviewCardModel } from "./overviewModel";

const EMPTY_OVERVIEW_CARDS: OverviewCardModel[] = [];

export function useControlRoomOverviewCards({
  active,
  sessionRows,
  projectRows,
  worktreeRows,
  machineRows,
  tasks,
  viewedAtBySession,
  agents,
}: {
  active: boolean;
  sessionRows: readonly SessionRow[];
  projectRows: readonly ProjectRow[];
  worktreeRows: readonly WorktreeRow[];
  machineRows: readonly MachineRow[];
  tasks: readonly TaskAssignmentRow[];
  // device-local per-session view cursors (useSessionViewCursors). an absent
  // cursor means first sight, so `{}` keeps every card unbolded — the same
  // store mobile passes, resolved per platform (Keychain / localStorage).
  viewedAtBySession?: Readonly<Record<string, number>>;
  agents: OverviewAgentPresentations;
}) {
  const built = useMemo(
    () =>
      active
      ? buildOverview(
          sessionRows,
          projectRows,
          worktreeRows,
          machineRows,
          "created",
          tasks,
          viewedAtBySession ?? {},
          "all",
          agents,
        )
      : EMPTY_OVERVIEW_CARDS,
    [
      active,
      agents,
      machineRows,
      projectRows,
      sessionRows,
      tasks,
      viewedAtBySession,
      worktreeRows,
    ],
  );
  const partitioned = useMemo(() => partitionOverviewCards(built), [built]);
  return { cards: partitioned.active, recentlyClosedCards: partitioned.recentlyClosed };
}
