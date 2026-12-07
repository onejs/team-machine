// the chat's leading glyphs (a message's copy action, an
// activity row's chevron, the status row's grid) share one center line.
export const CHAT_PROSE_INSET = 18 // var(--c-space-4), the feed rows' side padding
export const CHAT_STATUS_GLYPH_SIZE = 10.5
export const CHAT_LEADING_CENTER = 7

// the left margin that centers a box of `width`, placed at the prose edge, on
// the shared line
export function leadingHang(width: number) {
  return CHAT_LEADING_CENTER - width / 2
}
