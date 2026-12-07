import { One, style, systemColor } from 'one'
import * as UI from 'one/ui'
import { memo, useCallback, useMemo, type ReactNode } from 'react'
import { ChevronDown, Eye } from '~/interface/icons/lucide'
import {
  OVERVIEW_ALL_ID,
  overviewFilterIsAll,
  type OverviewAccount,
  type OverviewMachine,
  type OverviewSortMode,
  type OverviewWorkspace,
} from '../overviewModel'
import { WorkspaceMenu, type WorkspaceMenuItem } from '../WorkspaceMenu'
import { Glass } from '~/ui/Glass'
import { ModernFilterIcon } from './ModernFilterIcon'
import type { OverviewModelCompany, OverviewSessionModel } from '../modelLogoData'
import { FixedLeadingScrollRow } from './FixedLeadingScrollRow.native'
import { MachineChip } from './MachineChip'
import { column, row, singleLine, textSize } from '~/interface/layout'

const isIOS = process.env.VXRN_PLATFORM === 'ios'

const followButton = style(column, {
  position: 'relative',
  alignItems: 'center',
  justifyContent: 'center',
  opacity: { default: 1, active: 0.55 },
})
const followButtonSlop = style(followButton, { '--one-hit-slop': 10 })

const filterGlassRow = style(row, { alignItems: 'center' })

const menuRow = style(row, { alignItems: 'center', justifyContent: 'center' })

const filterTrigger = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  opacity: { default: 1, active: 0.55 },
})

const workspaceSelectorIdle = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  gap: 4,
  paddingLeft: 6,
  paddingRight: 6,
  minWidth: 44,
  height: 34,
  maxWidth: 190,
  borderRadius: 999,
  opacity: { default: 0.6, active: 0.4 },
})

const workspaceSelectorActive = style(workspaceSelectorIdle, {
  gap: 6,
  paddingLeft: 8,
  paddingRight: 8,
  minWidth: 0,
  opacity: { default: 1, active: 0.4 },
})

const workspaceDot = style(column, {
  width: 8,
  height: 8,
  borderRadius: 999,
  backgroundColor: 'var(--color9)',
})

const workspaceName = style(textSize[3], singleLine, {
  fontWeight: '800',
  color: 'var(--color12)',
  flexShrink: 1,
})

const workspaceCountText = style(textSize[1], { fontWeight: '700', color: 'var(--color10)' })

const workspaceSelectorRow = style(row, { alignItems: 'center', gap: 4 })

const idleWorkspaceCount = style(textSize[1], {
  fontWeight: '700',
  color: 'var(--color10)',
  fontVariant: 'tabular-nums',
})

const leadingContentRow = style(row, { alignItems: 'center', gap: 8 })

// machine picks form a union, then intersect with the selected workspace.

export const OverviewWorkspaceFilterButton = memo(function OverviewWorkspaceFilterButton({
  workspaces,
  workspaceActive,
  onWorkspaceSelect,
  workspaceTotal,
  machines,
  selectedMachineIds,
  onMachineSelect,
  onClearMachines,
  companies,
  selectedCompany = 'all',
  onCompanySelect,
  models,
  selectedModel = 'all',
  onModelSelect,
  accounts,
  selectedAccount = 'all',
  onAccountSelect,
  sortMode = 'created',
  onSortChange,
  activeOnly,
  onToggleActiveOnly,
  onClearAll,
  following,
  onToggleFollow,
  size = 44,
  bare,
  trigger,
}: {
  workspaces: OverviewWorkspace[]
  workspaceActive: string
  onWorkspaceSelect: (id: string) => void
  workspaceTotal: number
  machines: OverviewMachine[]
  selectedMachineIds: readonly string[]
  onMachineSelect: (id: string) => void
  onClearMachines: () => void
  companies?: OverviewModelCompany[]
  selectedCompany?: string
  onCompanySelect?: (id: string) => void
  models?: OverviewSessionModel[]
  selectedModel?: string
  onModelSelect?: (id: string) => void
  accounts?: OverviewAccount[]
  selectedAccount?: string
  onAccountSelect?: (id: string) => void
  sortMode?: OverviewSortMode
  onSortChange?: (mode: OverviewSortMode) => void
  activeOnly: boolean
  onToggleActiveOnly?: () => void
  onClearAll: () => void
  following: boolean
  onToggleFollow: () => void
  size?: number
  // the shell's toolbar draws the glass and owns search, so the button is the
  // filter menu alone, carrying the chat tour as an item.
  bare?: boolean
  trigger?: ReactNode
}) {
  const activeWorkspace = workspaces.find((ws) => ws.id === workspaceActive)
  const hasFilter =
    !overviewFilterIsAll({ workspaceId: workspaceActive, machineIds: selectedMachineIds }) ||
    activeOnly ||
    (selectedCompany !== 'all' && Boolean(selectedCompany)) ||
    (selectedModel !== 'all' && Boolean(selectedModel)) ||
    (selectedAccount !== 'all' && Boolean(selectedAccount))
  const workspaceLabel = activeWorkspace?.name ?? 'All Workspaces'
  const machineLabel =
    selectedMachineIds.length === 0
      ? 'All machines'
      : machines
          .filter((machine) => selectedMachineIds.includes(machine.machineId))
          .map((machine) => machine.label)
          .join(', ')
  const companyLabel =
    !selectedCompany || selectedCompany === 'all'
      ? 'All providers'
      : selectedCompany
  const modelLabel =
    !selectedModel || selectedModel === 'all'
      ? 'All models'
      : selectedModel
  const accountLabel =
    !selectedAccount || selectedAccount === 'all'
      ? 'All accounts'
      : selectedAccount

  const tourGroup = bare ? (
    <UI.Menu.Group key="tour">
      <UI.Menu.CheckboxItem
        key="tour-chats"
        label="Tour Chats"
        checked={following}
        onCheckedChange={() => onToggleFollow()}
      >
        Tour Chats
        {!isIOS ? (
          <UI.Menu.ItemSubtitle>Shows each visible chat until you pick one</UI.Menu.ItemSubtitle>
        ) : null}
      </UI.Menu.CheckboxItem>
    </UI.Menu.Group>
  ) : null

  const sortingGroup = (
    <UI.Menu.Group key="sorting">
      {!isIOS ? <UI.Menu.GroupLabel>Sorting</UI.Menu.GroupLabel> : null}
      <UI.Menu.RadioGroup
        value={sortMode}
        onValueChange={(val) => {
          void One.Haptics.selection()
          onSortChange?.(val as OverviewSortMode)
        }}
      >
        <UI.Menu.RadioItem key="updated" value="updated" label="Recent Activity">
          Recent Activity
        </UI.Menu.RadioItem>
        <UI.Menu.RadioItem key="created" value="created" label="Workspace Order">
          Workspace Order
        </UI.Menu.RadioItem>
      </UI.Menu.RadioGroup>
    </UI.Menu.Group>
  )

  const menu = (
    <UI.Menu.Root>
      <UI.Menu.Trigger
        {...filterTrigger}
        data-testid="overview-workspace-filter"
        aria-label={`Filter & Sort: ${machineLabel}, ${workspaceLabel}, ${companyLabel}, ${modelLabel}, ${accountLabel}${activeOnly ? ', active only' : ''}`}
        style={{ width: trigger ? undefined : size, minWidth: size, height: size }}
      >
        {trigger ?? <div {...menuRow}>
          <ModernFilterIcon size={20} color={hasFilter ? systemColor.systemBlue : 'color12'} />
        </div>}
      </UI.Menu.Trigger>
        <UI.Menu.Popup data-testid="overview-filter-sort-menu">
          {!isIOS ? [tourGroup, sortingGroup] : null}

          <UI.Menu.Group key="filtering">
            <UI.Menu.GroupLabel>Filtering</UI.Menu.GroupLabel>
            <UI.Menu.CheckboxItem
              key="active-only"
              label="Active Only"
              checked={activeOnly}
              onCheckedChange={() => onToggleActiveOnly?.()}
            >
              Active Only
            </UI.Menu.CheckboxItem>

            {companies && companies.length > 0 ? (
              <UI.Menu.SubmenuRoot key="filter-provider">
                <UI.Menu.SubmenuTrigger label="Provider">
                  Provider
                  {!isIOS ? <UI.Menu.ItemSubtitle>{companyLabel}</UI.Menu.ItemSubtitle> : null}
                </UI.Menu.SubmenuTrigger>
                <UI.Menu.Popup>
                  <UI.Menu.CheckboxItem
                    key="all-providers"
                    label="All Providers"
                    checked={!selectedCompany || selectedCompany === 'all'}
                    onCheckedChange={() => onCompanySelect?.('all')}
                  >
                    All Providers
                  </UI.Menu.CheckboxItem>
                  {companies.map((company) => (
                    <UI.Menu.CheckboxItem
                      key={company.id}
                      label={company.name}
                      checked={selectedCompany === company.id}
                      onCheckedChange={() => onCompanySelect?.(company.id)}
                    >
                      {company.name}
                      <UI.Menu.ItemSubtitle>
                        {company.count === 1 ? '1 session' : `${company.count} sessions`}
                      </UI.Menu.ItemSubtitle>
                    </UI.Menu.CheckboxItem>
                  ))}
                </UI.Menu.Popup>
              </UI.Menu.SubmenuRoot>
            ) : null}

            {models && models.length > 0 ? (
              <UI.Menu.SubmenuRoot key="filter-model">
                <UI.Menu.SubmenuTrigger label="Model">
                  Model
                  {!isIOS ? <UI.Menu.ItemSubtitle>{modelLabel}</UI.Menu.ItemSubtitle> : null}
                </UI.Menu.SubmenuTrigger>
                <UI.Menu.Popup>
                  <UI.Menu.CheckboxItem
                    key="all-models"
                    label="All Models"
                    checked={!selectedModel || selectedModel === 'all'}
                    onCheckedChange={() => onModelSelect?.('all')}
                  >
                    All Models
                  </UI.Menu.CheckboxItem>
                  {models.map((model) => (
                    <UI.Menu.CheckboxItem
                      key={model.id}
                      label={model.name}
                      checked={selectedModel === model.id}
                      onCheckedChange={() => onModelSelect?.(model.id)}
                    >
                      {model.name}
                      <UI.Menu.ItemSubtitle>
                        {model.count === 1 ? '1 session' : `${model.count} sessions`}
                      </UI.Menu.ItemSubtitle>
                    </UI.Menu.CheckboxItem>
                  ))}
                </UI.Menu.Popup>
              </UI.Menu.SubmenuRoot>
            ) : null}

            {accounts && accounts.length > 0 ? (
              <UI.Menu.SubmenuRoot key="filter-account">
                <UI.Menu.SubmenuTrigger label="Account">
                  Account
                  {!isIOS ? <UI.Menu.ItemSubtitle>{accountLabel}</UI.Menu.ItemSubtitle> : null}
                </UI.Menu.SubmenuTrigger>
                <UI.Menu.Popup>
                  <UI.Menu.CheckboxItem
                    key="all-accounts"
                    label="All Accounts"
                    checked={!selectedAccount || selectedAccount === 'all'}
                    onCheckedChange={() => onAccountSelect?.('all')}
                  >
                    All Accounts
                  </UI.Menu.CheckboxItem>
                  {accounts.map((account) => (
                    <UI.Menu.CheckboxItem
                      key={account.id}
                      label={account.name}
                      checked={selectedAccount === account.id}
                      onCheckedChange={() => onAccountSelect?.(account.id)}
                    >
                      {account.name}
                      <UI.Menu.ItemSubtitle>
                        {account.count === 1 ? '1 session' : `${account.count} sessions`}
                      </UI.Menu.ItemSubtitle>
                    </UI.Menu.CheckboxItem>
                  ))}
                </UI.Menu.Popup>
              </UI.Menu.SubmenuRoot>
            ) : null}

            <UI.Menu.SubmenuRoot key="filter-workspace">
              <UI.Menu.SubmenuTrigger label="Workspace">
                Workspace
                {!isIOS ? <UI.Menu.ItemSubtitle>{workspaceLabel}</UI.Menu.ItemSubtitle> : null}
              </UI.Menu.SubmenuTrigger>
              <UI.Menu.Popup>
                <UI.Menu.CheckboxItem
                  key={OVERVIEW_ALL_ID}
                  label="All Workspaces"
                  checked={workspaceActive === OVERVIEW_ALL_ID}
                  onCheckedChange={() => onWorkspaceSelect(OVERVIEW_ALL_ID)}
                >
                  All Workspaces
                  <UI.Menu.ItemSubtitle>{workspaceTotal === 1 ? '1 session' : `${workspaceTotal} sessions`}</UI.Menu.ItemSubtitle>
                </UI.Menu.CheckboxItem>
                {workspaces.map((workspace) => (
                  <UI.Menu.CheckboxItem
                    key={workspace.id}
                    label={workspace.name}
                    checked={workspaceActive === workspace.id}
                    onCheckedChange={() => onWorkspaceSelect(workspace.id)}
                  >
                    {workspace.name}
                    <UI.Menu.ItemSubtitle>{workspace.count === 1 ? '1 session' : `${workspace.count} sessions`}</UI.Menu.ItemSubtitle>
                  </UI.Menu.CheckboxItem>
                ))}
              </UI.Menu.Popup>
            </UI.Menu.SubmenuRoot>

            {machines.length > 0 ? (
              <UI.Menu.SubmenuRoot key="filter-machine">
                <UI.Menu.SubmenuTrigger label="Machine">
                  Machine
                  {!isIOS ? <UI.Menu.ItemSubtitle>{machineLabel}</UI.Menu.ItemSubtitle> : null}
                </UI.Menu.SubmenuTrigger>
                <UI.Menu.Popup>
                  <UI.Menu.CheckboxItem
                    key="all-machines"
                    label="All Machines"
                    checked={selectedMachineIds.length === 0}
                    onCheckedChange={() => onClearMachines()}
                  >
                    All Machines
                  </UI.Menu.CheckboxItem>
                  {machines.map((machine) => (
                    <UI.Menu.CheckboxItem
                      key={machine.machineId}
                      label={machine.label}
                      checked={selectedMachineIds.includes(machine.machineId)}
                      onCheckedChange={() => onMachineSelect(machine.machineId)}
                    >
                      {machine.label}
                      <UI.Menu.ItemSubtitle>{machine.agentCount === 1 ? '1 session' : `${machine.agentCount} sessions`}</UI.Menu.ItemSubtitle>
                    </UI.Menu.CheckboxItem>
                  ))}
                </UI.Menu.Popup>
              </UI.Menu.SubmenuRoot>
            ) : null}

            {hasFilter ? (
              <UI.Menu.Item key="clear-all" label="Clear All Filters" destructive onClick={() => onClearAll()}>
                Clear All Filters
              </UI.Menu.Item>
            ) : null}
          </UI.Menu.Group>
          {isIOS ? [sortingGroup, tourGroup] : null}
        </UI.Menu.Popup>
    </UI.Menu.Root>
  )
  if (bare) return menu

  // one piece of glass holding follow (left) and filter & sort (right).
  return (
    <Glass radius={999} interactive style={{ height: size }}>
      <div {...filterGlassRow} style={{ height: size }}>
        <UI.Button
          {...(size < 44 ? followButton : followButtonSlop)}
          data-testid="overview-follow"
          aria-label="Tour Chats"
          aria-description="Shows each visible chat for eight seconds until you pick one"
          aria-pressed={following}
          style={{ width: size, height: size }}
          onClick={() => {
            void One.Haptics.selection()
            onToggleFollow()
          }}
        >
          {/* off idles at half strength, like the flag button opposite. */}
          <Eye size={20} color={following ? 'blue10' : 'color12'} opacity={following ? 1 : 0.5} />
        </UI.Button>
        {menu}
      </div>
    </Glass>
  )
})

export const OverviewFilterBar = memo(function OverviewFilterBar({
  workspaces,
  workspaceActive,
  onWorkspaceSelect,
  workspaceTotal,
  machines,
  selectedMachineIds,
  onMachineSelect,
  leading,
  trailing,
}: {
  workspaces: OverviewWorkspace[]
  workspaceActive: string
  onWorkspaceSelect: (id: string) => void
  workspaceTotal: number
  machines: OverviewMachine[]
  selectedMachineIds: readonly string[]
  onMachineSelect: (id: string) => void
  leading?: ReactNode
  trailing?: ReactNode
}) {
  const showWorkspace = workspaces.length > 1
  const showMachines = machines.length > 0

  const menuItems = useMemo<WorkspaceMenuItem[]>(
    () => [
      { id: OVERVIEW_ALL_ID, title: 'All Workspaces', subtitle: `${workspaceTotal} sessions` },
      ...workspaces.map((ws) => ({
        id: ws.id,
        title: ws.name,
        subtitle: ws.count === 1 ? '1 session' : `${ws.count} sessions`,
      })),
    ],
    [workspaces, workspaceTotal]
  )

  const activeWorkspace =
    workspaceActive === OVERVIEW_ALL_ID
      ? undefined
      : workspaces.find((ws) => ws.id === workspaceActive)
  const workspaceLabel = activeWorkspace?.name ?? 'All'
  const workspaceCount = activeWorkspace?.count ?? workspaceTotal
  // with no workspace selected the selector collapses to the bare filter glyph,
  // dimmed, carrying the session count side by side without overlapping. selecting a
  // workspace is the only state that earns full weight: dot, name, and chevron.
  const workspaceSelector = showWorkspace ? (
    <WorkspaceMenu items={menuItems} title="Workspace" onSelect={onWorkspaceSelect}>
      <div
        {...(activeWorkspace ? workspaceSelectorActive : workspaceSelectorIdle)}
        // one element, not a container plus a loose count, so the selector has a
        // frame of its own to hit-test and announce.
        role="button"
        aria-label={`Workspace filter: ${workspaceLabel}`}
      >
        {activeWorkspace ? (
          <>
            <div {...workspaceDot} data-theme={activeWorkspace.themeName} />
            <span {...workspaceName}>
              {workspaceLabel}
            </span>
            <span {...workspaceCountText}>
              {workspaceCount}
            </span>
            <ChevronDown size={13} color="color10" />
          </>
        ) : (
          <div {...workspaceSelectorRow}>
            <ModernFilterIcon size={14} color="color11" />
            <span {...idleWorkspaceCount}>
              {workspaceCount}
            </span>
          </div>
        )}
      </div>
    </WorkspaceMenu>
  ) : undefined

  const leadingContent =
    leading || workspaceSelector ? (
      <div {...leadingContentRow}>
        {leading}
        {workspaceSelector}
      </div>
    ) : undefined

  return (
    <FixedLeadingScrollRow leading={leadingContent} trailing={trailing}>
      {showMachines
        ? machines.map((machine) => (
            <MachineFilterChip
              key={machine.machineId}
              machine={machine}
              selected={selectedMachineIds.includes(machine.machineId)}
              onSelect={onMachineSelect}
            />
          ))
        : null}
    </FixedLeadingScrollRow>
  )
})

const MachineFilterChip = memo(function MachineFilterChip({
  machine,
  selected,
  onSelect,
}: {
  machine: OverviewMachine
  selected: boolean
  onSelect: (id: string) => void
}) {
  const handlePress = useCallback(() => onSelect(machine.machineId), [machine.machineId, onSelect])
  return (
    <MachineChip
      machine={machine}
      selected={selected}
      onPress={handlePress}
      testId={`overview-machine-filter:${machine.machineId}`}
      description="Toggles this machine in the overview filter"
    />
  )
})
