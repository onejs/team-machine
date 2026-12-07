import { IS_MOBILE, IS_WEB } from '~/features/tm/platform'

// rows take their look from the touch style condition (one.config.ts); the list
// virtualizes by row height, so it reads the same device fact once, as a number
export const OVERVIEW_TOUCH_ROWS = IS_MOBILE || (IS_WEB && typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches)

// a desktop session row is a 13 point title over an 11 point line, as a Mac source list
// draws two lines; a touch screen keeps a full tap target
export const OVERVIEW_ROW_HEIGHT = OVERVIEW_TOUCH_ROWS ? 44 : 38
export const RETRO_ROW_HEIGHT = 76
// a pointer sidebar draws a child as one short line of title, open tasks and mark
export const POINTER_CHILD_ROW_HEIGHT = 28
export const OVERVIEW_CHILD_ROW_HEIGHT = OVERVIEW_TOUCH_ROWS ? 40 : POINTER_CHILD_ROW_HEIGHT
// a nested agent: one dense, touchable line of title, open tasks and chip
export const OVERVIEW_NESTED_ROW_HEIGHT = OVERVIEW_TOUCH_ROWS ? 36 : POINTER_CHILD_ROW_HEIGHT
export const OVERVIEW_GROUP_SEPARATOR_HEIGHT = 32
// extra breathing room between project groups in the mobile chats list
export const OVERVIEW_GROUP_GAP = IS_MOBILE ? 15 : 0
// the folder name sits low in its row, with this much more air above it
// a lane's next open seat: one quiet 30pt line under its lead
export const OVERVIEW_SLOT_ROW_HEIGHT = 30

// a source list row is inset 10pt to match macOS NSTableView's rounded selection pill,
// the sidebar tab strip, and the search bar; chevrons sit strictly inside that inset
export const POINTER_ROW_INSET = 10
export const DESKTOP_OUTLINE_INDENT = 10
export const DISCLOSURE_COLUMN = 12
export const DISCLOSURE_LEAD = 2
export const CHILD_TITLE_GAP = 4
export const DESKTOP_ROW_TITLE_INSET = POINTER_ROW_INSET + DISCLOSURE_LEAD + DISCLOSURE_COLUMN

export function pointerOutlineGutter(depth: number) {
  return Math.min(depth, 4) * DESKTOP_OUTLINE_INDENT + DISCLOSURE_LEAD + DISCLOSURE_COLUMN - CHILD_TITLE_GAP
}

export function pointerDisclosureLeft(depth: number) {
  return depth ? pointerOutlineGutter(depth) + CHILD_TITLE_GAP - DISCLOSURE_COLUMN : DISCLOSURE_LEAD
}
