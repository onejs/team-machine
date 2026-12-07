export const REPO_THEME_NAMES = [
  'blue',
  'green',
  'orange',
  'teal',
  'pink',
  'yellow',
  'red',
  'purple',
] as const

export type RepoThemeName = (typeof REPO_THEME_NAMES)[number]

// color assignment belongs to the daemon. this helper only maps the replicated
// slot to presentation tokens and uses slot zero while a project row hydrates.
function projectColorIndex(colorSlot?: number): number {
  if (
    typeof colorSlot !== 'number' ||
    !Number.isInteger(colorSlot) ||
    colorSlot < 0 ||
    colorSlot >= REPO_THEME_NAMES.length
  ) {
    return 0
  }
  return colorSlot
}

export function repoThemeName(colorSlot?: number): RepoThemeName {
  return REPO_THEME_NAMES[projectColorIndex(colorSlot)]
}

// overview sections merge the same workspace across machines. their accent has
// to belong to that merged identity too; choosing whichever session happens to
// lead the section makes deleting or reordering one chat recolor the whole group.
export function overviewWorkspaceThemeName(workspaceGroupKey: string): RepoThemeName {
  let hash = 0x811c9dc5
  for (let index = 0; index < workspaceGroupKey.length; index += 1) {
    hash ^= workspaceGroupKey.charCodeAt(index)
    hash = Math.imul(hash, 0x01000193)
  }
  return REPO_THEME_NAMES[(hash >>> 0) % REPO_THEME_NAMES.length]
}
