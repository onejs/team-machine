import { ChevronDown } from '~/interface/icons/lucide'
import { memo, useCallback, useMemo } from 'react'
import type {
  InboxFilter,
  InboxFilterCounts,
  InboxGroupBy,
  InboxProjectFilter,
} from '~/features/tm/inbox/inboxModel'
import { repoThemeName } from '../repoTheme'
import { Glass } from '~/ui/Glass'
import { WorkspaceMenu, type WorkspaceMenuItem } from '../WorkspaceMenu'
import { FixedLeadingScrollRow } from './FixedLeadingScrollRow.native'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, row, singleLine, textSize } from '~/interface/layout'

const groupSelectorRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1-5)',
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  height: 34,
  borderRadius: 999,
  maxWidth: 190,
  opacity: { active: '0.72' },
})

const groupSelectorText = style(textSize[3], singleLine, {
  fontWeight: '800',
  color: 'var(--color12)',
  flexShrink: 1,
})

const projectSelectorRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1-5)',
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  height: 34,
  borderRadius: 999,
  maxWidth: 170,
  opacity: { active: '0.72' },
})

const projectSelectorBox = style(column, {
  width: 8,
  height: 8,
  borderRadius: 999,
  backgroundColor: 'var(--color9)',
})

const filterChip = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1)',
  paddingLeft: 'var(--c-space-2)',
  paddingRight: 'var(--c-space-2)',
  height: 28,
  borderRadius: 999,
  backgroundColor: 'color-mix(in srgb, var(--color1) 30%, transparent)',
  opacity: { default: 0.68, active: 0.5 },
})
const selectedFilterChip = style(filterChip, { opacity: { default: 1, active: 0.5 } })

const filterChipText = style(textSize[2], {
  fontWeight: '500',
  color: 'var(--color11)',
  letterSpacing: -0.3,
})

const filterChipCount = style(textSize[1], {
  fontWeight: '400',
  color: 'var(--color11)',
  opacity: 0.5,
  letterSpacing: -0.2,
  fontVariant: 'tabular-nums',
})

// The inbox filter lane, structurally identical to OverviewFilterBar: the
// scrolling chip row owns the full width and a Liquid Glass pill floats above
// its left edge, so chips fade under it as they scroll. Same component family,
// same metrics, so moving between the two tabs feels continuous rather than
// like arriving in a different app.
//
// The leading pill is group-by; the chips are filters. Grouping changes what a
// row IS, filtering changes which rows exist, so they are deliberately not the
// same control.

const GROUP_BY_ITEMS: WorkspaceMenuItem[] = [
  { id: 'agent', title: 'By Agent', subtitle: 'One thread per agent' },
  { id: 'project', title: 'By Project', subtitle: 'One thread per lane' },
  { id: 'kind', title: 'By Kind', subtitle: 'Questions, alerts, updates, shares' },
]

const GROUP_BY_LABEL: Record<InboxGroupBy, string> = {
  agent: 'Agent',
  project: 'Project',
  kind: 'Kind',
}

const FILTERS: { id: InboxFilter; label: string }[] = [
  { id: 'unread', label: 'Unread' },
  { id: 'question', label: 'Questions' },
  { id: 'alert', label: 'Alerts' },
  { id: 'update', label: 'Updates' },
  { id: 'share', label: 'Shares' },
]

export const InboxFilterBar = memo(function InboxFilterBar({
  groupBy,
  onGroupByChange,
  filter,
  onFilterChange,
  counts,
  projects,
  projectFilter,
  onProjectFilterChange,
}: {
  groupBy: InboxGroupBy
  onGroupByChange: (groupBy: InboxGroupBy) => void
  filter: InboxFilter
  onFilterChange: (filter: InboxFilter) => void
  counts: InboxFilterCounts
  projects: { id: InboxProjectFilter; name: string; count: number; colorSlot?: number }[]
  projectFilter: InboxProjectFilter
  onProjectFilterChange: (project: InboxProjectFilter) => void
}) {
  const handleGroupBy = useCallback(
    (id: string) => onGroupByChange(id as InboxGroupBy),
    [onGroupByChange]
  )
  const handleProjectFilter = useCallback(
    (id: string) => onProjectFilterChange(id as InboxProjectFilter),
    [onProjectFilterChange]
  )

  // Chips for kinds nobody has sent are noise, so they are not drawn. Unread
  // always draws: "0 unread" is the state the user most wants confirmed.
  const visible = useMemo(
    () => FILTERS.filter((entry) => entry.id === 'unread' || counts[entry.id] > 0),
    [counts]
  )
  const projectMenuItems = useMemo<WorkspaceMenuItem[]>(
    () =>
      projects.map((project) => ({
        id: project.id,
        title: project.name,
        subtitle: `${project.count} item${project.count === 1 ? '' : 's'}`,
      })),
    [projects]
  )
  const selectedProject =
    projects.find((project) => project.id === projectFilter) ?? projects[0]

  const groupSelector = (
    <WorkspaceMenu items={GROUP_BY_ITEMS} title="Group by" onSelect={handleGroupBy}>
      <Glass radius={999} variant="regular" interactive>
        <div
          {...groupSelectorRow}
          role="button"
          aria-label={`Group inbox by ${GROUP_BY_LABEL[groupBy]}`}
        >
          <span {...groupSelectorText}>
            {GROUP_BY_LABEL[groupBy]}
          </span>
          <ChevronDown size={13} color="color10" />
        </div>
      </Glass>
    </WorkspaceMenu>
  )
  const projectSelector = selectedProject ? (
    <WorkspaceMenu
      items={projectMenuItems}
      title="Project"
      onSelect={handleProjectFilter}
    >
      <Glass radius={999} variant="regular" interactive>
        <div
          {...projectSelectorRow}
          role="button"
          aria-label={`Project filter: ${selectedProject.name}`}
        >
          {selectedProject.colorSlot == null ? null : (
            <div {...projectSelectorBox} data-theme={repoThemeName(selectedProject.colorSlot)} />
          )}
          <span {...groupSelectorText}>
            {selectedProject.name}
          </span>
          <ChevronDown size={13} color="color10" />
        </div>
      </Glass>
    </WorkspaceMenu>
  ) : undefined

  return (
    <FixedLeadingScrollRow leading={groupSelector} trailing={projectSelector}>
      {visible.map((entry) => (
        <FilterChip
          key={entry.id}
          id={entry.id}
          label={entry.label}
          count={counts[entry.id]}
          selected={filter === entry.id}
          onSelect={onFilterChange}
        />
      ))}
    </FixedLeadingScrollRow>
  )
})

const FilterChip = memo(function FilterChip({
  id,
  label,
  count,
  selected,
  onSelect,
}: {
  id: InboxFilter
  label: string
  count: number
  selected: boolean
  onSelect: (filter: InboxFilter) => void
}) {
  // Tapping the active chip clears it. Without that the only way back to All is
  // a chip that would have to exist just to undo the others.
  const handlePress = useCallback(
    () => onSelect(selected ? 'all' : id),
    [id, onSelect, selected]
  )
  return (
    <UI.Button
      {...(selected ? selectedFilterChip : filterChip)}
      data-testid={`inbox-filter:${id}`}
      onClick={handlePress}
      aria-label={`${label} filter, ${count} item${count === 1 ? '' : 's'}`}
      aria-selected={selected}
    >
      <span {...filterChipText}>
        {label}
      </span>
      <span {...filterChipCount}>
        {count}
      </span>
    </UI.Button>
  )
})
