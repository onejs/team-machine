import { OVERVIEW_CHILD_ROW_HEIGHT, OVERVIEW_GROUP_GAP, OVERVIEW_GROUP_SEPARATOR_HEIGHT, OVERVIEW_NESTED_ROW_HEIGHT, OVERVIEW_ROW_HEIGHT, OVERVIEW_SLOT_ROW_HEIGHT } from './overviewRowMetrics'

export const LIST_X = 0
// the list's bottom pad. the top has none: the machines row centers its own chips.
export const LIST_Y = 8
// title line + one summary line. the preview dropped from two lines to one, so
// the row lost that line's height with it rather than keeping the dead space.
export const ROW_HEIGHT = OVERVIEW_ROW_HEIGHT
// with task integrated into the second summary row, both plain and task rows share
// the same compact row height.
export const ROW_WITH_TASK_HEIGHT = ROW_HEIGHT
export const CHILD_ROW_HEIGHT = OVERVIEW_CHILD_ROW_HEIGHT
export const NESTED_ROW_HEIGHT = OVERVIEW_NESTED_ROW_HEIGHT
// a daemon group: one quiet folder line over its sessions, a full tap target tall.
export const WORKFLOW_ROW_HEIGHT = 34
export const SLOT_ROW_HEIGHT = OVERVIEW_SLOT_ROW_HEIGHT
// compact workspace separator chip (dense info chip dimensions: 18px pill with vertical breathing room).
// the workspace bar sits low in it: more air above, from the rows it ends.
export const GROUP_SEPARATOR_HEIGHT = OVERVIEW_GROUP_SEPARATOR_HEIGHT
export const GROUP_GAP = OVERVIEW_GROUP_GAP
