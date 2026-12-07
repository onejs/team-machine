import type { ConnectSheetMode } from '../ConnectSheet'

// layout, gesture, and menu constants for the mobile overview, plus the pure
// helpers that go with them. they live here so the screen file holds the
// component rather than a page of values you scroll past to reach it.

// the list, chat and space around their native hosts share the flat ground
// chosen for the duo (gui/conformance/duo/README.md).
export const OVERVIEW_PANE_GROUND = { dark: '#000000', light: '#ffffff' } as const

export const CONNECT_MODES: { mode: ConnectSheetMode; title: string; subtitle: string }[] = [
  { mode: 'scan', title: 'Scan QR Code', subtitle: 'Run tm app connect' },
  { mode: 'manual', title: 'Enter Manually', subtitle: 'Daemon URL + token' },
]

export type SiblingSheetMode = 'new-chat' | 'handoff' | 'child'

// how a handoff lands: replace retires the source and continues in place
// with its children, tasks, waits and mailbox; additional spawns a sibling
// beside it and leaves the source alone.
export type HandoffMode = 'replace' | 'additional'

export type SpawnTarget = {
  groupKey: string
  groupLabel: string
  projectId?: string
  projectName?: string
  treeId?: string
  treeName?: string
}

export function suggestedBranchName(label: string) {
  const slug =
    label
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '')
      .slice(0, 32) || 'chat'
  return `agent/${slug}-${Date.now().toString(36)}`
}

// the daemon suffixes a slug another agent already holds, so a task title can name every launch.
export function taskSlug(title: string) {
  return title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+/, '')
    .slice(0, 40)
    .replace(/-+$/, '')
}

