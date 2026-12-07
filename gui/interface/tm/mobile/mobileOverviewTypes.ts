import type { RepoThemeName } from '../repoTheme'

export type MobileOverviewCardGlyph =
  | 'file'
  | 'folder'
  | 'git'
  | 'image'
  | 'session'
  | 'task'
  | 'url'

export type MobileOverviewCardItem = {
  type: 'card'
  id: string
  title: string
  subtitle?: string
  summary?: string
  detail?: string
  badge?: string
  glyph: MobileOverviewCardGlyph
  statusColor?: string
  accentTheme?: RepoThemeName
  accessibilityLabel: string
}

export type MobileOverviewSectionItem = {
  type: 'section'
  id: string
  title: string
}

export type MobileOverviewListItem = MobileOverviewCardItem | MobileOverviewSectionItem
