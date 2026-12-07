import type {
  InboxFilter,
  InboxFilterCounts,
  InboxGroupBy,
  InboxProjectFilter,
} from '~/features/tm/inbox/inboxModel'

// native-only surface (Liquid Glass + the native group-by menu, over a
// FixedLeadingScrollRow that has no web build). the base module exists so
// tsc/web can resolve the import; the real UI is in InboxFilterBar.native.tsx.
// same arrangement OverviewFilterBar already uses.
export function InboxFilterBar(_: {
  groupBy: InboxGroupBy
  onGroupByChange: (groupBy: InboxGroupBy) => void
  filter: InboxFilter
  onFilterChange: (filter: InboxFilter) => void
  counts: InboxFilterCounts
  projects: { id: InboxProjectFilter; name: string; count: number; colorSlot?: number }[]
  projectFilter: InboxProjectFilter
  onProjectFilterChange: (project: InboxProjectFilter) => void
}) {
  return null
}
