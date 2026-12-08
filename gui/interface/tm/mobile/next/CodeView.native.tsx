import { PlaceholderLines } from '~/interface/Loader'
import { type Href, One, type ScrollEvent, type SFSymbolName, Stack, style, systemColor, useHeaderHeight, useRouter, useSystemScheme, type VirtualListHandle } from 'one'
import { onTabReselect } from '../tabReselect'
import { inferLanguageFromPath } from 'one/code'
import { createContext, memo, useCallback, useContext, useEffect, useMemo, useRef, useState, type ComponentProps, type ReactNode } from 'react'
import { HostedSymbol } from '../../HostedSymbol.native'
import { useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { column, fill, lines, row, scrollY, singleLine } from '~/interface/layout'
import { useSession } from '~/features/session/useSession'
import { useZeroScrollActivity } from '~/features/tm/zero/scrollUpdates'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { TeamMachineClient, type ApiChangeSet, type ApiWorktreeGitOverview } from '~/features/tm/api'
import { cloudConnectionMode, fetchActiveCloudWorktreeJSON } from '~/features/tm/cloud/cloudConnectionRuntime'
import { changeSetFilesToFiles, changeSetToFiles } from '~/features/workspace/changeModel'
import {
  useTeamMachineBoardMetaRows,
  useTeamMachineCommands,
  useTeamMachineConnectionValue,
  useTeamMachineSessionGitActivity,
  useTeamMachineSessionsSelector,
  type TeamMachineBoardRows,
  type TeamMachineSessions,
} from '~/features/tm/store'
import type { ChangedFile, FileStatus, TeamMachineConnection } from '~/features/tm/types'
import type { WorktreeRow } from '~/features/tm/zeroSchema'
import { patchHasHunks, splitPatchForNativeDiff } from '../../diffPatch'
import { MobileFileDiffEmpty, MobileFileDiffHeader, MobileFileDiffRows } from '../../MobileFileDiff'
import { clockTime, dayHeading, relativeTime } from '../../textUtils'
import { useNowTick } from '../../useNowTick'
import {
  codeMode,
  codeRepository,
  codeSource,
  groupCodeRepositories,
  sourceLabel,
  useCodeMode,
  useCodeRepository,
  useCodeSource,
  useCommitDiff,
  useRepoGitOverview,
} from '../../codeState'
import { NativeChoice } from '~/ui/NativeChoice.ios'
import { NativeFormSheet } from '../../NativeFormSheet.ios'
import { stackedPaceSummary, type PaceSeries, type PaceWindow } from '../../codePace'
import { buildCodeMenuItems } from './codeMenuItems'
import { readStatusRow, useOpenWorkspaceEntry, useWorkspaceTree, WorkspaceEntryLabel } from './CodeBrowser.native'
import { TabStack, type TabHeaderRightItems } from './TabStack.native'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { HeaderKey, headerKeyItem } from '../../HeaderKey.native'
import { barSkinOf } from './ShellTabBar.native'
import { CONTROL_ROW_SYMBOL } from './ControlRow.native'
import { chartAxis, hourLabel, OverviewChart, OverviewStat, OverviewStats, STACK_COLORS } from './OverviewStats.native'
import { useZeroReadState } from '~/features/tm/zero/zeroReadState'
import type { WorkspaceEntry } from '~/features/workspace/workspaceFiles'
import { useHeldValue } from '../useStableMenuActions'
import { InsetListRow } from './InsetListRow.native'
import { batchesChangeSet, createWorktreeDiffLoader, fileSignature, type WorktreeDiffLoader } from './worktreeDiffLoader'

const Swift = iOS
const COMMIT_LIMIT = 30
const DIRTY_PREVIEW_LIMIT = 4
const BRANCH_PREVIEW_LIMIT = 4
const NO_CHANGED_FILES: ChangedFile[] = []

const commitScreen = style(column, fill)

const commitScroll = style(scrollY)

const commitFile = style(column, { paddingTop: 6, paddingBottom: 6 })

// project identity includes its machine; root commit joins copies of the same
// repository without merging unrelated repositories that happen to share a name.
export function CodeView({ active = true, warm = true, sessionId }: { active?: boolean; warm?: boolean; sessionId?: string }) {
  // defer offscreen Code tab queries, pace bins, and first-call Date local-tz
  // formatting past cold launch; once warmed or visited it stays mounted.
  const [ready, setReady] = useState(active || warm)
  if ((active || warm) && !ready) setReady(true)
  if (!ready) return null
  return <CodeViewBody active={active} sessionId={sessionId} />
}

type CodeSessionsSnapshot = {
  rows: TeamMachineBoardRows['sessionRows']
  slugById: Map<string, string>
  ownerByWorktree: Map<string, string>
}

function selectCodeSessions(sessions: TeamMachineSessions): CodeSessionsSnapshot {
  const slugById = new Map<string, string>()
  const bestByWorktree = new Map<string, { slug: string; rank: number }>()
  for (const row of sessions.rows) {
    const slug = row.slug ?? ''
    slugById.set(row.id, slug)
    if (!row.worktree_id) continue
    const rank = row.last_state_change_ms ?? row.started_at_ms ?? 0
    const existing = bestByWorktree.get(row.worktree_id)
    if (!existing || rank > existing.rank) {
      bestByWorktree.set(row.worktree_id, { slug, rank })
    }
  }
  const ownerByWorktree = new Map<string, string>()
  for (const [worktreeId, entry] of bestByWorktree) {
    ownerByWorktree.set(worktreeId, entry.slug)
  }
  return { rows: sessions.rows, slugById, ownerByWorktree }
}

// code only resolves session slugs by id and the latest owner slug per worktree;
// compare by id rather than roster order so last_state_change_ms reorders and
// fleet activity ticks that leave those unchanged never re-render the list.
function sameCodeSessions(a: CodeSessionsSnapshot, b: CodeSessionsSnapshot): boolean {
  if (a.rows === b.rows) return true
  if (a.slugById.size !== b.slugById.size) return false
  if (a.ownerByWorktree.size !== b.ownerByWorktree.size) return false
  for (const [id, slug] of a.slugById) {
    if (b.slugById.get(id) !== slug) return false
  }
  for (const [worktreeId, slug] of a.ownerByWorktree) {
    if (b.ownerByWorktree.get(worktreeId) !== slug) return false
  }
  return true
}

function CodeViewBody({ active = true, sessionId }: { active?: boolean; sessionId?: string }) {
  const [held, setHeld] = useState<TeamMachineBoardRows>()
  const observe = active || !held
  const meta = useTeamMachineBoardMetaRows(observe)
  const sessionRows = useTeamMachineSessionsSelector(selectCodeSessions, sameCodeSessions, observe).rows
  const rows = useMemo(
    () => ({
      projectRows: meta.projectRows,
      worktreeRows: meta.worktreeRows,
      machineRows: meta.machineRows,
      sessionRows,
    }),
    [meta.machineRows, meta.projectRows, meta.worktreeRows, sessionRows],
  )
  if (rows !== held && (active || (!held && rows.projectRows.length > 0))) setHeld(rows)
  const shown = held ?? rows
  return (
    <CodeViewContent
      active={active}
      sessionId={sessionId}
      projectRows={shown.projectRows}
      worktreeRows={shown.worktreeRows}
      machineRows={shown.machineRows}
      sessionRows={shown.sessionRows}
    />
  )
}

const CodeViewContent = memo(function CodeViewContent({
  active = true,
  sessionId,
  projectRows,
  worktreeRows,
  machineRows,
  sessionRows,
}: {
  active?: boolean
  sessionId?: string
  projectRows: TeamMachineBoardRows['projectRows']
  worktreeRows: TeamMachineBoardRows['worktreeRows']
  machineRows: TeamMachineBoardRows['machineRows']
  sessionRows: TeamMachineBoardRows['sessionRows']
}) {
  const scenario = useConformanceScenario()
  const connection = useTeamMachineConnectionValue()
  const projects = { rows: projectRows }
  const worktrees = { rows: worktreeRows }
  const machines = { rows: machineRows }
  const sessions = { rows: sessionRows }
  // the picked repository and copy hold across launches; an unpicked copy
  // defaults to the connected daemon's own machine.
  const repositoryId = useCodeRepository() || undefined
  const sourceId = useCodeSource() || undefined
  const router = useRouter()
  const repositories = useMemo(
    () => groupCodeRepositories(projects.rows, worktrees.rows, machines.rows),
    [projects.rows, worktrees.rows, machines.rows],
  )
  // the chat's sheet opens on the chat's own repository; a pick in its menu
  // holds for this sheet, and the tab keeps the stored pick.
  const liveChatSession = useSession(active ? sessionId : undefined).session
  const chatSession = useHeldValue<typeof liveChatSession>(
    (previous) => (active || !sessionId ? liveChatSession : previous),
    [active, liveChatSession, sessionId],
  )
  const chatProjectId = chatSession?.project_id
  const chatProject = chatProjectId ? projects.rows.find((row) => row.project_id === chatProjectId) : undefined
  const chatRepositoryId = chatProject ? chatProject.root_commit || chatProject.project_id : undefined
  const [sheetRepositoryId, setSheetRepositoryId] = useState<string>()
  const [sheetSourceId, setSheetSourceId] = useState<string>()
  const repository =
    repositories.find((row) => row.id === (sessionId ? (sheetRepositoryId ?? chatRepositoryId) : repositoryId)) ??
    repositories.find((row) => row.id === repositoryId) ??
    repositories[0]
  const selectedSourceId = sessionId ? sheetSourceId : sourceId
  const primary = repository?.copies.find((row) => row.worktree_id === selectedSourceId) ?? repository?.copies[0]
  const dirtyWorktree = sessionId && !sheetRepositoryId && !sheetSourceId
    ? chatSession?.worktree_id
      ? worktrees.rows.find((row) => row.worktree_id === chatSession.worktree_id)
      : chatSession ? primary : undefined
    : undefined
  const machineNames = useMemo(() => new Map(machines.rows.map((row) => [row.machine_id, row.label])), [machines.rows])
  const sessionById = useMemo(() => new Map(sessions.rows.map((row) => [row.id, row])), [sessions.rows])
  const fixture = scenario?.drive?.catalogId === 'X02' ? scenario : null
  const [chatShown, setChatShown] = useState(!!sessionId)
  const mode = useCodeMode()
  // the sheet's one control leads with the chat's own commits.
  const view = sessionId && chatShown ? 'chat' : mode
  const git = useRepoGitOverview({
    repository,
    primary,
    active,
    warm: !sessionId,
    fixtureNowMs: fixture?.nowMs,
    connection,
    limit: COMMIT_LIMIT,
  })
  const overview = git.overview
  const paceRows = git.rows
  const paceSeries = useMemo((): PaceSeries[] => {
    const own = repository && (overview?.pace?.length || overview?.remote)
      ? [{ id: repository.id, name: repository.name, points: overview.pace ?? [] }]
      : []
    if (fixture) return own
    const freshest = new Map<string, NonNullable<typeof paceRows>[number]>()
    for (const row of paceRows ?? []) {
      const seen = freshest.get(row.repo_id)
      if (!seen || row.checked_at_ms > seen.checked_at_ms) freshest.set(row.repo_id, row)
    }
    const series = repositories.flatMap((entry) => {
      const row = freshest.get(entry.id)
      return row ? [{ id: entry.id, name: entry.name, points: row.pace ?? [] }] : []
    })
    return own.length && !series.some((entry) => entry.id === own[0].id) ? [...series, ...own] : series
  }, [fixture, overview?.pace, overview?.remote, paceRows, repositories, repository])
  const chatCommits = useChatCommits(sessionId)
  const inDrawer = Boolean(sessionId)
  const showDirtyChanges = inDrawer && view === 'chat'
  const showRecentBranches = view === 'commits'
  const { refreshSessionGitActivity } = useTeamMachineCommands()
  useEffect(() => {
    if (active && view === 'chat' && sessionId && connection.status === 'live') {
      refreshSessionGitActivity(sessionId, { selfOnly: true })
    }
  }, [active, view, sessionId, connection.status, connection.url, refreshSessionGitActivity])
  const [changesRefresh, setChangesRefresh] = useState(0)
  const [diffSheetState, setDiffSheetState] = useState<{ open: boolean; target?: DiffSheetTarget; visit: number }>({
    open: false,
    visit: 0,
  })
  const openChangesDiff = useCallback((index = 0) => {
    if (!dirtyWorktree) return
    void One.Haptics.selection()
    setDiffSheetState((current) => ({
      open: true,
      target: { kind: 'changes', worktreeId: dirtyWorktree.worktree_id, title: 'Changes', index },
      visit: current.visit + 1,
    }))
  }, [dirtyWorktree])
  const openBranchDiff = useCallback((branch: RecentBranch) => {
    void One.Haptics.selection()
    setDiffSheetState((current) => ({
      open: true,
      target: { kind: 'branch', worktreeId: branch.worktree.worktree_id, title: branch.label },
      visit: current.visit + 1,
    }))
  }, [])
  const closeDiff = useCallback(() => {
    setDiffSheetState((current) => ({ ...current, open: false }))
  }, [])
  const dirtyFiles = useMemo(() => {
    if (!showDirtyChanges || !dirtyWorktree || fixture) return NO_CHANGED_FILES
    return chatCommits?.files.length ? changeSetFilesToFiles(chatCommits.files) : NO_CHANGED_FILES
  }, [chatCommits?.files, dirtyWorktree, fixture, showDirtyChanges])
  const recentBranches = useMemo((): RecentBranch[] => {
    if (!repository) return []
    const projectById = new Map(projects.rows.map((row) => [row.project_id, row]))
    const sessionById = new Map(sessions.rows.map((row) => [row.id, row]))
    const sessionByWorktree = new Map<string, (typeof sessions.rows)[number]>()
    for (const row of sessions.rows) {
      if (!row.worktree_id) continue
      const existing = sessionByWorktree.get(row.worktree_id)
      const rank = row.last_state_change_ms ?? row.started_at_ms ?? 0
      const existingRank = existing ? existing.last_state_change_ms ?? existing.started_at_ms ?? 0 : -1
      if (!existing || rank > existingRank) sessionByWorktree.set(row.worktree_id, row)
    }
    const defaultBranch = overview?.branch?.trim() || 'main'
    const multiMachine = machines.rows.length > 1
    const list: RecentBranch[] = []
    for (const row of worktrees.rows) {
      if (row.worktree_deleted || row.hidden) continue
      const project = projectById.get(row.project_id)
      const repoId = project?.root_commit || row.project_id
      if (repoId !== repository.id) continue
      const branch = row.branch?.trim()
      if (!branch) continue
      if (row.kind === 'primary' && branch === defaultBranch) continue
      const rawOwner = row.last_owner_session_id?.trim()
      const bareOwner = rawOwner ? rawOwner.split('@')[0] : undefined
      const owner =
        (rawOwner ? sessionById.get(rawOwner) : undefined) ??
        (bareOwner ? sessionById.get(bareOwner) : undefined) ??
        sessionByWorktree.get(row.worktree_id)
      const ownerLabel = owner?.slug?.trim() || bareOwner || undefined
      const machineLabel = multiMachine ? machineNames.get(row.machine_id ?? '') : undefined
      list.push({
        worktree: row,
        branch,
        label: displayBranchName(branch),
        subtitle: [ownerLabel, machineLabel].filter(Boolean).join(', ') || undefined,
        lastActiveMs: row.last_active_ms,
      })
    }
    list.sort((a, b) => b.lastActiveMs - a.lastActiveMs || a.branch.localeCompare(b.branch))
    return list
  }, [machineNames, machines.rows.length, overview?.branch, projects.rows, repository, sessions.rows, worktrees.rows])
  const tree = useWorkspaceTree((active || !inDrawer) && view === 'files' ? primary?.project_id : undefined, '')
  const openEntry = useOpenWorkspaceEntry(primary?.project_id, '', sessionId)
  const openCommit = useCallback((sha: string, projectId: string | null | undefined) => {
    void One.Haptics.selection()
    if (!projectId) return
    const href = sessionId && One.platform === 'ios'
      ? `/session/${encodeURIComponent(sessionId)}/commit/${encodeURIComponent(sha)}?projectId=${encodeURIComponent(projectId)}`
      : `/commit/${encodeURIComponent(sha)}?projectId=${encodeURIComponent(projectId)}`
    router.push(href as Href)
  }, [router, sessionId])
  const menuItems = useMemo(() => buildCodeMenuItems({
    repositories,
    repositoryId: repository?.id,
    sources: (repository?.copies ?? []).map((row) => ({ id: row.worktree_id, title: sourceLabel(row, machineNames) })),
    sourceId: selectedSourceId,
    loading: git.loading,
  }), [git.loading, machineNames, repositories, repository, selectedSourceId])

  const refreshCode = useCallback(() => {
    if (view === 'chat' && sessionId) refreshSessionGitActivity(sessionId, { selfOnly: true })
    else git.refresh()
    setChangesRefresh((value) => value + 1)
  }, [git, refreshSessionGitActivity, sessionId, view])

  const pickCodeOption = useCallback((id: string, value: string) => {
    if (id === 'repository') {
      if (sessionId) {
        setSheetRepositoryId(value)
        setSheetSourceId(undefined)
      } else {
        codeRepository.set(value)
        codeSource.set('')
      }
    } else if (id === 'source') {
      if (sessionId) setSheetSourceId(value)
      else codeSource.set(value)
    }
  }, [sessionId])

  const barSkin = barSkinOf(useAppSkinId())
  const headerRightItems = useCallback<TabHeaderRightItems>(() => barSkin ? [headerKeyItem(
    <Swift.Menu
      testID="code-options"
      accessibilityLabel="Code options"
      items={menuItems}
      onAction={(id) => { if (id === 'refresh') refreshCode() }}
      onPickerChange={pickCodeOption}
    >
      <HeaderKey skin={barSkin} symbol="ellipsis" label="Code options" />
    </Swift.Menu>,
  )] : [{
    type: 'menu',
    identifier: 'code-options',
    label: 'Code options',
    'aria-label': 'Code options',
    icon: { type: 'sfSymbol', name: 'ellipsis' },
    menu: {
      items: menuItems.map((item) => item.type === 'action' ? {
        type: 'action',
        label: item.title,
        icon: item.systemImage ? { type: 'sfSymbol', name: item.systemImage } : undefined,
        disabled: item.disabled,
        onClick: refreshCode,
      } : {
        type: 'submenu',
        label: item.title,
        multiselectable: false,
        items: item.children.map((choice) => ({
          type: 'action',
          label: choice.title,
          state: choice.id === item.selection ? 'on' : 'off',
          onClick: () => pickCodeOption(item.id, choice.id),
        })),
      }),
    },
  }], [barSkin, menuItems, pickCodeOption, refreshCode])

  const drawerOptions = inDrawer ? (
    <Swift.Menu
      testID="code-options"
      style={DISC_SIZE}
      accessibilityLabel="Code options"
      items={menuItems}
      onAction={(id) => { if (id === 'refresh') refreshCode() }}
      onPickerChange={pickCodeOption}
    >
      <div {...disc}>
        {git.loading && overview ? (
          <Swift.ProgressView testID="code-fetching" style={DISC_SIZE} swiftStyle={SHEET_FETCHING} />
        ) : (
          <Swift.Image systemName="ellipsis" style={DISC_SIZE} swiftStyle={DISC_SYMBOL} />
        )}
      </div>
    </Swift.Menu>
  ) : null
  const insets = useSafeAreaInsets()
  const horizontalInset = useMemo(
    () => ({ paddingLeft: insets.left + 20, paddingRight: insets.right + 20 }),
    [insets.left, insets.right],
  )
  const items = useMemo((): CodeHistoryItem[] => {
    if (view === 'files') {
      return tree.status === 'ready'
        ? tree.value.map((entry) => ({ kind: 'file', entry }))
        : []
    }
    if (view === 'chat' && chatCommits) {
      return chatCommits.commits.map((row) => ({
        kind: 'commit',
        sha: row.sha,
        shortSha: row.sha.slice(0, 7),
        projectId: row.project_id ?? chatCommits.projectId,
        subject: row.subject,
        when: landedAt(row.committed_at_ms),
      }))
    }
    return (overview?.commits ?? []).map((row) => ({
      kind: 'commit',
      sha: row.sha,
      shortSha: row.short_sha,
      projectId: primary?.project_id,
      subject: row.subject,
      when: landedAt(row.landed_at_ms ?? row.committed_at_ms, fixture?.nowMs),
      author: row.author,
      session: row.sessions?.[0],
    }))
  }, [chatCommits, fixture?.nowMs, overview?.commits, primary?.project_id, tree, view])
  const selectItem = useCallback((item: CodeHistoryItem) => {
    if (item.kind === 'file') openEntry(item.entry)
    else openCommit(item.sha, item.projectId)
  }, [openCommit, openEntry])
  const readError = view === 'chat' ? chatCommits?.error : view === 'commits' ? git.error : undefined
  const emptyRow = view === 'files' && primary ? readStatusRow(tree, 'No files') : (
    <Swift.Text
      text={
        view === 'files' ? 'Repositories appear when a project has a checkout.'
        : view === 'chat' && chatCommits ? (
          readError ?? (connection.status !== 'live' ? 'Connect to load chat commits.'
            : chatCommits.loading ? 'Loading commits…' : 'No commits from this chat')
        )
        : connection.status !== 'live' && !fixture ? 'Connect to load remote history.'
        : git.error ? git.error
        : git.loading ? 'Fetching the remote default branch…'
        : primary ? 'No published commits' : 'Repositories appear when a project has a checkout.'
      }
      swiftStyle={{ fontSize: 15, foregroundStyle: readError ? systemColor.systemRed : systemColor.secondaryLabel }}
    />
  )
  const hasDirty = showDirtyChanges && dirtyFiles.length > 0
  const hasBranches = showRecentBranches && recentBranches.length > 0
  const hasTopSection = hasDirty || hasBranches
  const commitsSectionTitle =
    view === 'files' || items.length === 0
      ? undefined
      : inDrawer && view === 'commits' && repository
        ? hasTopSection
          ? `Commits in ${repository.name}`
          : repository.name
        : hasTopSection
          ? 'Commits'
          : undefined
  const renderCodeItem = useCallback(
    (item: CodeHistoryItem, index: number) => (
      <InsetListRow first={index === 0} last={index === items.length - 1} gap={0} flat={inDrawer} paddingBlock={inDrawer ? 9 : undefined}>
        {item.kind === 'file' ? (
          <WorkspaceEntryLabel entry={item.entry} />
        ) : (
          <CommitRow
            {...item}
            sha={item.shortSha}
            knownSlug={item.session ? sessionById.get(item.session)?.slug : undefined}
          />
        )}
      </InsetListRow>
    ),
    [inDrawer, items.length, sessionById],
  )
  const listContentInset = useMemo(
    () => ({ top: inDrawer ? 8 : insets.top + 8, bottom: insets.bottom + 12 }),
    [inDrawer, insets.bottom, insets.top],
  )
  const listRef = useRef<VirtualListHandle>(null)
  const trackZeroScroll = useZeroScrollActivity(active)
  const onListScroll = useCallback((event: ScrollEvent) => {
    trackZeroScroll(event.phase)
  }, [trackZeroScroll])
  useEffect(() => {
    if (inDrawer) return
    return onTabReselect('code', () => {
      listRef.current?.scrollTo({ y: -listContentInset.top, animated: true })
    })
  }, [inDrawer, listContentInset.top])
  const [shown, setShown] = useState(false)
  const initialRead = useZeroReadState({
    complete: git.ready,
    hasRows: shown,
    awaiting: !inDrawer,
  })
  if (initialRead === 'ready' && !shown) setShown(true)
  const list = inDrawer || shown ? (
    <UI.VirtualList
      ref={listRef}
      data-testid="code-repository-history"
      items={items}
      itemKey={codeHistoryKey}
      onSelectItem={selectItem}
      renderItem={renderCodeItem}
      onScroll={active ? onListScroll : undefined}
      estimatedRowHeight={62}
      // inside the chat drawer the view already sits below the dock bar, so it must not add the window's top safe area.
      contentInset={listContentInset}
      contentStyle={horizontalInset}
      header={(
        <div {...codeHeader}>
          {!inDrawer && paceSeries.length ? (
            <div {...paceWrap}>
              <InsetListRow first last gap={0} paddingBlock={14}>
                <PaceSection active={active} series={paceSeries} sessionById={sessionById} now={fixture?.nowMs} />
              </InsetListRow>
            </div>
          ) : null}
          <div {...(hasTopSection ? (inDrawer ? drawerControlsBeforeDirty : tabControlsBeforeDirty) : (inDrawer ? drawerControls : tabControls))}>
            {inDrawer ? (
              <div {...codeControlsRow}>
                <div {...codeChoiceFill}>
                  <NativeChoice
                    label="View"
                    options={CHAT_CODE_VIEWS}
                    selection={view}
                    onSelect={(value) => {
                      setChatShown(value === 'chat')
                      if (value !== 'chat') codeMode.set(value)
                    }}
                  />
                </div>
                {drawerOptions}
              </div>
            ) : (
              <NativeChoice
                label="View"
                options={CODE_MODES}
                selection={view}
                onSelect={(value) => {
                  setChatShown(value === 'chat')
                  if (value !== 'chat') codeMode.set(value)
                }}
              />
            )}
            {readError && items.length > 0 ? (
              <Swift.Text text={readError} swiftStyle={CODE_ERROR_TEXT} />
            ) : null}
          </div>
          {hasDirty ? (
            <DirtyFiles files={dirtyFiles} plain={inDrawer} onOpen={openChangesDiff} />
          ) : null}
          {hasBranches ? (
            <RecentBranches branches={recentBranches} plain={inDrawer} now={fixture?.nowMs} onOpen={openBranchDiff} />
          ) : null}
          {commitsSectionTitle ? (
            <div {...(inDrawer ? (hasTopSection ? drawerSectionHeading : drawerFirstHeading) : tabSectionHeading)}>
              <div {...codeSectionLabel}>{commitsSectionTitle}</div>
            </div>
          ) : null}
          {items.length === 0 && emptyRow ? (
            inDrawer ? (
              <div {...(hasTopSection ? drawerEmptyAfterDirty : drawerEmpty)}>{emptyRow}</div>
            ) : (
              <InsetListRow first last gap={hasTopSection ? 16 : 0}>{emptyRow}</InsetListRow>
            )
          ) : null}
        </div>
      )}
    />
  ) : initialRead === 'stalled' ? (
    <Swift.ContentUnavailableView title="Code hasn’t synced" systemImage="arrow.clockwise" actions={[]} />
  ) : null
  // in a chat's sheet the row holds the options beside the view, with no bar
  // above them; the tab names the repository in its bar.
  const activeDiff = diffSheetState.target
  const diffSheet = (
    <NativeFormSheet
      open={diffSheetState.open}
      onOpenChange={(next) => {
        if (!next) closeDiff()
      }}
      title={activeDiff?.title ?? 'Changes'}
      size="large"
      dismiss="done"
    >
      {diffSheetState.open && activeDiff ? (
        activeDiff.kind === 'changes' ? (
          <WorktreeDiffList
            key={diffSheetState.visit}
            files={dirtyFiles}
            scope="working_tree"
            initialIndex={Math.min(activeDiff.index, Math.max(0, dirtyFiles.length - 1))}
            worktreeId={activeDiff.worktreeId}
            refreshKey={changesRefresh}
            connection={connection}
            insets={insets}
          />
        ) : (
          <BranchDiffList
            key={diffSheetState.visit}
            worktreeId={activeDiff.worktreeId}
            refreshKey={changesRefresh}
            connection={connection}
            insets={insets}
          />
        )
      ) : null}
    </NativeFormSheet>
  )
  const content = (
    <CodeTabActiveContext.Provider value={active}>
      {list}
      {diffSheet}
    </CodeTabActiveContext.Provider>
  )
  if (sessionId) return content
  return (
    <TabStack title={repository?.name ?? 'Code'} headerRightItems={headerRightItems}>
      {content}
    </TabStack>
  )
})

function splitFilePath(path: string): { name: string; dir?: string } {
  const slash = path.lastIndexOf('/')
  if (slash === -1) return { name: path }
  return { name: path.slice(slash + 1), dir: path.slice(0, slash) }
}

function fileStatusLabel(status: FileStatus): string | undefined {
  switch (status) {
    case 'untracked':
      return 'Untracked'
    case 'added':
      return 'Added'
    case 'deleted':
      return 'Deleted'
    case 'renamed':
      return 'Renamed'
    case 'binary':
      return 'Binary'
    default:
      return undefined
  }
}

function DirtyFileStats({ file }: { file: ChangedFile }) {
  if (file.additions > 0 || file.deletions > 0) {
    return (
      <div {...diffStats}>
        {file.additions > 0 ? <div {...diffAddStat}>{`+${file.additions}`}</div> : null}
        {file.deletions > 0 ? <div {...diffDelStat}>{`−${file.deletions}`}</div> : null}
      </div>
    )
  }
  const label = fileStatusLabel(file.status)
  if (!label) return null
  return <div {...diffStatusStat}>{label}</div>
}

function DirtyFiles({ files, plain, onOpen }: { files: ChangedFile[]; plain: boolean; onOpen: (index: number) => void }) {
  const preview = files.slice(0, DIRTY_PREVIEW_LIMIT)
  const more = files.length > preview.length
  return (
    <div {...column}>
      <div {...(plain ? drawerDirtyHeading : tabDirtyHeading)}>
        <div {...codeSectionLabel}>Changes</div>
      </div>
      {preview.map((file, index) => {
        const { name, dir } = splitFilePath(file.path)
        return (
          <InsetListRow
            key={file.path}
            first={index === 0}
            last={!more && index === preview.length - 1}
            gap={0}
            flat={plain}
            paddingBlock={plain ? 9 : 8}
          >
            <CodeRow testID={`dirty-file-${index}`} symbol="doc.text" trailing={<DirtyFileStats file={file} />} onPress={() => onOpen(index)}>
              <div {...codeRowTitle}>{name}</div>
              {/* swiftui truncates the head, keeping the folder nearest the file. */}
              {dir ? <Swift.Text text={dir} style={DIR_LINE} swiftStyle={DIRTY_FILE_DIR} /> : null}
            </CodeRow>
          </InsetListRow>
        )
      })}
      {more ? (
        <InsetListRow first={false} last gap={0} flat={plain} paddingBlock={plain ? 9 : 8}>
          <CodeRow testID="dirty-files-view-all" chevron="chevron.right" onPress={() => onOpen(0)}>
            <div {...viewAllLabel}>{`View all ${files.length} files`}</div>
          </CodeRow>
        </InsetListRow>
      ) : null}
    </div>
  )
}

type DiffSheetTarget =
  | { kind: 'changes'; worktreeId: string; title: string; index: number }
  | { kind: 'branch'; worktreeId: string; title: string }

type RecentBranch = {
  worktree: WorktreeRow
  branch: string
  label: string
  subtitle?: string
  lastActiveMs: number
}

const BRANCH_UUID_SUFFIX = /-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

function displayBranchName(branch: string): string {
  return branch.replace(BRANCH_UUID_SUFFIX, '')
}

function RecentBranches({
  branches,
  plain,
  now,
  onOpen,
}: {
  branches: RecentBranch[]
  plain: boolean
  now?: number
  onOpen: (branch: RecentBranch) => void
}) {
  const [expanded, setExpanded] = useState(false)
  const visible = expanded ? branches : branches.slice(0, BRANCH_PREVIEW_LIMIT)
  const hasToggle = branches.length > BRANCH_PREVIEW_LIMIT
  const at = now ?? Date.now()
  return (
    <div {...column}>
      <div {...(plain ? drawerDirtyHeading : tabDirtyHeading)}>
        <div {...codeSectionLabel}>Recent branches</div>
      </div>
      {visible.map((branch, index) => {
        const age = branch.lastActiveMs ? relativeTime(branch.lastActiveMs, at) : undefined
        return (
          <InsetListRow
            key={branch.worktree.worktree_id}
            first={index === 0}
            last={!hasToggle && index === visible.length - 1}
            gap={0}
            flat={plain}
            paddingBlock={branch.subtitle ? (plain ? 9 : 8) : 10}
          >
            <CodeRow
              testID={`recent-branch-${index}`}
              symbol="arrow.triangle.branch"
              trailing={age ? <div {...branchAge}>{age}</div> : null}
              chevron="chevron.right"
              onPress={() => onOpen(branch)}
            >
              <div {...codeRowTitle}>{branch.label}</div>
              {branch.subtitle ? <div {...codeRowSubtitle}>{branch.subtitle}</div> : null}
            </CodeRow>
          </InsetListRow>
        )
      })}
      {hasToggle ? (
        <InsetListRow first={false} last gap={0} flat={plain} paddingBlock={plain ? 9 : 10}>
          <CodeRow
            testID="recent-branches-toggle"
            chevron={expanded ? 'chevron.up' : 'chevron.down'}
            onPress={() => {
              void One.Haptics.selection()
              setExpanded((current) => !current)
            }}
          >
            <div {...viewAllLabel}>{expanded ? 'Show fewer' : `View all ${branches.length} branches`}</div>
          </CodeRow>
        </InsetListRow>
      ) : null}
    </div>
  )
}

function BranchDiffList({
  worktreeId,
  refreshKey,
  connection,
  insets,
}: {
  worktreeId: string
  refreshKey: number
  connection: TeamMachineConnection
  insets: { left: number; right: number; bottom: number }
}) {
  const [state, setState] = useState<
    | { status: 'loading' }
    | { status: 'unsupported' }
    | { status: 'error' }
    | { status: 'ready'; files: ChangedFile[] }
  >({ status: 'loading' })
  useEffect(() => {
    const controller = new AbortController()
    setState({ status: 'loading' })
    const query = new URLSearchParams({ scope: 'target', patches: 'false' })
    const request = cloudConnectionMode() === 'edge'
      ? fetchActiveCloudWorktreeJSON<ApiChangeSet>({ worktreeID: worktreeId, path: `/api/worktrees/${encodeURIComponent(worktreeId)}/diff`, query: `?${query}`, signal: controller.signal })
      : new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin }).worktreeDiff(worktreeId, 'target', { signal: controller.signal }, { patches: false })
    request.then((result) => {
      if (!controller.signal.aborted) setState({ status: 'ready', files: changeSetToFiles(result) })
    }, (err) => {
      if (controller.signal.aborted) return
      const message = err instanceof Error ? err.message : String(err ?? '')
      if (/unsupported diff scope|\b400\b/i.test(message)) {
        setState({ status: 'unsupported' })
      } else {
        setState({ status: 'error' })
      }
    })
    return () => controller.abort()
  }, [connection.pin, connection.token, connection.url, refreshKey, worktreeId])

  if (state.status === 'loading') {
    return (
      <div {...diffSheetStatus} style={{ paddingLeft: 20, paddingRight: 20, width: '100%' }}>
        <PlaceholderLines widths={DIFF_PLACEHOLDER_LINES} height={11} gap={10} surfaceHeight={88} />
      </div>
    )
  }
  if (state.status === 'unsupported') {
    return (
      <div {...diffSheetStatus}>
        <span {...worktreeDiffNotice}>Update the daemon to view branch diffs</span>
      </div>
    )
  }
  if (state.status === 'error') {
    return (
      <div {...diffSheetStatus}>
        <span {...worktreeDiffNotice}>Could not load branch diff</span>
      </div>
    )
  }
  if (state.files.length === 0) {
    return (
      <div {...diffSheetStatus}>
        <span {...worktreeDiffNotice}>No changes on this branch</span>
      </div>
    )
  }
  return (
    <WorktreeDiffList
      files={state.files}
      scope="target"
      initialIndex={0}
      worktreeId={worktreeId}
      refreshKey={refreshKey}
      connection={connection}
      insets={insets}
    />
  )
}

type DiffVirtualListHandle = {
  scrollToIndex(options: { index: number; animated?: boolean; viewPosition?: number; viewOffset?: number }): void
}

export function WorktreeDiffList({
  files,
  scope,
  initialIndex,
  worktreeId,
  refreshKey,
  connection,
  insets,
}: {
  files: ChangedFile[]
  scope: 'working_tree' | 'target'
  initialIndex: number
  worktreeId: string
  refreshKey: number
  connection: TeamMachineConnection
  insets: { left: number; right: number; bottom: number }
}) {
  const listRef = useRef<DiffVirtualListHandle | null>(null)
  const batched = batchesChangeSet(files)
  // a manual refresh starts a new loader, so every row asks again.
  const loader = useMemo(
    () => createWorktreeDiffLoader({ connection, worktreeId, scope, batched }),
    [batched, connection, refreshKey, scope, worktreeId],
  )
  useEffect(() => () => loader.dispose(), [loader])
  const layoutReady = useRef({ viewport: false, content: false, jumped: initialIndex === 0 })
  const tryJump = useCallback(() => {
    if (layoutReady.current.jumped || !layoutReady.current.viewport || !layoutReady.current.content) return
    if (initialIndex <= 0 || initialIndex >= files.length) {
      layoutReady.current.jumped = true
      return
    }
    layoutReady.current.jumped = true
    requestAnimationFrame(() => {
      try {
        listRef.current?.scrollToIndex({ index: initialIndex, animated: false, viewPosition: 0 })
      } catch {}
    })
  }, [files.length, initialIndex])

  return (
    <UI.VirtualList
      ref={listRef as ComponentProps<typeof UI.VirtualList<ChangedFile>>['ref']}
      data-testid="worktree-diff-list"
      items={files}
      itemKey={(file) => file.path}
      initialIndex={initialIndex}
      estimatedRowHeight={180}
      contentInset={{ bottom: 24 + insets.bottom }}
      onViewportLayout={(size) => {
        if (size.height > 0) {
          layoutReady.current.viewport = true
          tryJump()
        }
      }}
      onContentLayout={(size) => {
        if (size.height > 0) {
          layoutReady.current.content = true
          tryJump()
        }
      }}
      renderItem={(file, index) => (
        <WorktreeFileDiff
          key={`${worktreeId}:${scope}:${file.path}:${refreshKey}`}
          file={file}
          first={index === 0}
          loader={loader}
          insets={insets}
        />
      )}
    />
  )
}

const DIFF_CHUNK_STEP = 3

function countChunkDiffLines(chunks: readonly string[]): number {
  let total = 0
  for (const chunk of chunks) {
    for (const line of chunk.split('\n')) {
      if (line.startsWith('+') || line.startsWith('-') || line.startsWith(' ')) total++
    }
  }
  return total
}

function WorktreeFileDiff({ file, first, loader, insets }: {
  file: ChangedFile
  first: boolean
  loader: WorktreeDiffLoader
  insets: { left: number; right: number }
}) {
  const scheme = useSystemScheme()
  const [loaded, setLoaded] = useState<ChangedFile | null>(() => (file.patch !== undefined ? file : loader.cached(file) ?? null))
  const [error, setError] = useState(false)
  const [visibleChunks, setVisibleChunks] = useState(DIFF_CHUNK_STEP)
  // the change list is rebuilt on every sync, so reload only when this file's own counts move.
  const [target, setTarget] = useState(file)
  if (fileSignature(target) !== fileSignature(file)) setTarget(file)
  useEffect(() => {
    setVisibleChunks(DIFF_CHUNK_STEP)
    setError(false)
    // an older daemon that ignores patches=false already included this file's patch on the list response.
    if (target.patch !== undefined) {
      setLoaded(target)
      return
    }
    // paint the last patch at once, then replace it with this visit's answer.
    const cached = loader.cached(target)
    setLoaded(cached ?? null)
    const controller = new AbortController()
    loader.load(target, controller.signal).then((next) => {
      if (controller.signal.aborted) return
      if (next) setLoaded(next)
      else setError(true)
    }, () => {
      if (!controller.signal.aborted && !cached) setError(true)
    })
    return () => controller.abort()
  }, [loader, target])

  const current = loaded ?? file
  const { name, dir } = splitFilePath(current.path)
  const status = fileStatusLabel(current.status)
  const subtitle = [dir, status].filter(Boolean).join(', ')
  const isBinary = useMemo(
    () =>
      Boolean(
        loaded &&
          (loaded.status === 'binary' ||
            (loaded.patch &&
              !patchHasHunks(loaded.patch) &&
              /^(?:GIT binary patch|Binary files .*\bdiffer)$/m.test(loaded.patch))),
      ),
    [loaded],
  )
  // require real unified hunks before passing to the text diff renderer so binary
  // patches never turn into synthetic context rows, and split large patches into
  // <=160-row chunks so UI.Diff never mounts a nested 520pt VirtualList.
  const diffChunks = useMemo(() => {
    if (!loaded || isBinary || !loaded.patch || !patchHasHunks(loaded.patch)) return null
    return splitPatchForNativeDiff(loaded.patch)
  }, [isBinary, loaded])
  const renderedChunks = useMemo(
    () => (diffChunks ? diffChunks.slice(0, visibleChunks) : null),
    [diffChunks, visibleChunks],
  )
  const hiddenLineCount = useMemo(
    () => (diffChunks && diffChunks.length > visibleChunks ? countChunkDiffLines(diffChunks.slice(visibleChunks)) : 0),
    [diffChunks, visibleChunks],
  )
  const language = useMemo(() => inferLanguageFromPath(current.path), [current.path])

  return (
    <div
      {...(first ? worktreeFileFirst : worktreeFile)}
      style={{ paddingLeft: insets.left + 16, paddingRight: insets.right + 16 }}
    >
      <div {...worktreeFileHeader}>
        <div {...worktreeFileIdentity}>
          <span {...worktreeFileName}>{name}</span>
          {subtitle ? <span {...worktreeFileSubtitle}>{subtitle}</span> : null}
        </div>
        {current.additions > 0 || current.deletions > 0 ? (
          <div {...worktreeFileStats}>
            {current.additions > 0 ? <span {...worktreeAddCount}>+{current.additions}</span> : null}
            {current.deletions > 0 ? <span {...worktreeDelCount}>−{current.deletions}</span> : null}
          </div>
        ) : null}
      </div>
      {error ? (
        <div {...worktreeDiffPlaceholder}>
          <span {...worktreeDiffNotice}>Could not load diff</span>
        </div>
      ) : loaded ? (
        renderedChunks ? (
          <div {...worktreeDiffCard}>
            {renderedChunks.map((chunk, index) => (
              <UI.Diff
                key={`${current.path}:chunk:${index}`}
                patch={chunk}
                language={language}
                layout="stacked"
                theme={scheme}
                showLineNumbers={false}
                style={WORKTREE_DIFF_CHUNK}
              />
            ))}
            {hiddenLineCount > 0 ? (
              <div {...worktreeDiffMore}>
                <CodeRow
                  chevron="chevron.down"
                  onPress={() => {
                    void One.Haptics.selection()
                    setVisibleChunks((count) => count + DIFF_CHUNK_STEP)
                  }}
                >
                  <div {...viewAllLabel}>
                    {`Show more (${hiddenLineCount.toLocaleString()} more ${hiddenLineCount === 1 ? 'line' : 'lines'})`}
                  </div>
                </CodeRow>
              </div>
            ) : null}
          </div>
        ) : (
          <div {...worktreeDiffPlaceholder}>
            <span {...worktreeDiffNotice}>{isBinary ? 'Binary file' : 'No text changes'}</span>
          </div>
        )
      ) : (
        <div {...worktreeDiffLoading}>
          <PlaceholderLines widths={WORKTREE_CARD_PLACEHOLDER_LINES} height={8} gap={7} radius={4} />
        </div>
      )}
    </div>
  )
}

type CodeHistoryItem = { kind: 'file'; entry: WorkspaceEntry } | {
  kind: 'commit'
  sha: string
  shortSha: string
  subject: string
  when: string
  projectId?: string | null
  author?: string | null
  session?: string
}
const codeHistoryKey = (item: CodeHistoryItem) => item.kind === 'file' ? `file:${item.entry.name}` : `commit:${item.sha}`
const codeHeader = style(column)
const paceWrap = style(column, { marginBottom: 14 })
const tabControls = style(column, { gap: 8, marginBottom: 12 })
const tabControlsBeforeDirty = style(column, { gap: 8, marginBottom: 18 })
const drawerControls = style(column, { gap: 8, marginBottom: 10 })
const drawerControlsBeforeDirty = style(column, { gap: 8, marginBottom: 16 })
const tabDirtyHeading = style({ paddingInline: 16, paddingBottom: 6 })
const drawerDirtyHeading = style({ paddingBottom: 4 })
const tabSectionHeading = style({ paddingTop: 18, paddingInline: 16, paddingBottom: 6 })
const drawerSectionHeading = style({ paddingTop: 18, paddingBottom: 4 })
const drawerFirstHeading = style({ paddingTop: 2, paddingBottom: 4 })
const drawerEmpty = style({ paddingTop: 6, paddingBottom: 8 })
const drawerEmptyAfterDirty = style({ paddingTop: 16, paddingBottom: 8 })
const CODE_ERROR_TEXT = { fontSize: 13, foregroundStyle: systemColor.systemRed } as const
const DIR_LINE = { alignSelf: 'stretch', height: 16 } as const
const DIRTY_FILE_DIR = {
  fontSize: 13,
  lineLimitWithOptionalInt: 1,
  truncationMode: 'head',
  foregroundStyle: systemColor.secondaryLabel,
  frameWithMinWidthAndIdealWidthAndMaxWidthAndMinHeightAndIdealHeightAndMaxHeightAndAlignment: {
    minWidth: 0,
    idealWidth: null,
    maxWidth: Infinity,
    minHeight: null,
    idealHeight: null,
    maxHeight: null,
    alignment: 'leading',
  },
} as const

// a row in the code lists: a leading symbol, its lines, trailing figures and
// a disclosure chevron, pressable as one.
function CodeRow({ testID, symbol, trailing, chevron, onPress, children }: {
  testID?: string
  symbol?: SFSymbolName
  trailing?: ReactNode
  chevron?: SFSymbolName
  onPress: () => void
  children: ReactNode
}) {
  return (
    <button type="button" data-testid={testID} {...(symbol ? codeRow : codeRowCompact)} onClick={onPress}>
      {symbol ? <HostedSymbol name={symbol} size={17} color={systemColor.secondaryLabel} alignment="leading" box={22} /> : null}
      <div {...codeRowLines}>{children}</div>
      {trailing}
      {chevron ? <HostedSymbol name={chevron} size={13} weight="semibold" color={systemColor.tertiaryLabel} /> : null}
    </button>
  )
}

const codeRowCompact = style(row, {
  alignItems: 'center',
  gap: 8,
  width: '100%',
  padding: 0,
  borderWidth: 0,
  backgroundColor: 'transparent',
  textAlign: 'left',
  fontFamily: 'var(--f-family)',
  opacity: { default: 1, active: 0.6 },
})
const codeRow = style(codeRowCompact, { gap: 12 })
const codeRowLines = style(column, fill, { gap: 2 })
const codeRowTitle = style(singleLine, { fontSize: 17, lineHeight: '22px', color: systemColor.label })
const codeRowSubtitle = style(singleLine, { fontSize: 13, lineHeight: '16px', color: systemColor.secondaryLabel })
const codeSectionLabel = style({ fontFamily: 'var(--f-family)', fontSize: 13, lineHeight: '16px', fontWeight: 500, color: systemColor.secondaryLabel })
const viewAllLabel = style({ fontSize: 15, lineHeight: '20px', fontWeight: 500, color: systemColor.systemBlue })
const figure = style(singleLine, { flexShrink: 0, fontFamily: 'var(--f-family)', fontSize: 13, lineHeight: '16px', fontVariant: 'tabular-nums' })
const branchAge = style(figure, { color: systemColor.tertiaryLabel })
const diffStats = style(row, { flexShrink: 0, gap: 6 })
const diffAddStat = style(figure, { color: systemColor.systemGreen })
const diffDelStat = style(figure, { color: systemColor.systemRed })
const diffStatusStat = style(figure, { color: systemColor.secondaryLabel })
const WORKTREE_DIFF_CHUNK = { borderWidth: 0, borderRadius: 0 } as const
const worktreeDiffCard = style(column, {
  borderRadius: 12,
  overflow: 'hidden',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: systemColor.separator,
})
const worktreeDiffMore = style(column, {
  paddingTop: 10,
  paddingBottom: 10,
  paddingLeft: 14,
  paddingRight: 14,
  borderWidth: 0,
  borderTopWidth: 1,
  borderStyle: 'solid',
  borderTopColor: systemColor.separator,
  backgroundColor: systemColor.secondarySystemBackground,
})
const diffSheetStatus = style(column, fill, { alignItems: 'center', justifyContent: 'center', paddingInline: 24 })
const worktreeFile = style(column, { paddingTop: 18, paddingBottom: 4, gap: 8 })
const worktreeFileFirst = style(column, { paddingTop: 8, paddingBottom: 4, gap: 8 })
const worktreeFileHeader = style(row, { alignItems: 'center', gap: 12 })
const worktreeFileIdentity = style(column, fill, { minWidth: 0, gap: 2 })
const worktreeFileName = style(singleLine, { fontSize: 15, lineHeight: '20px', fontWeight: '600', color: systemColor.label })
const worktreeFileSubtitle = style(singleLine, { fontSize: 13, lineHeight: '18px', color: systemColor.secondaryLabel })
const worktreeFileStats = style(row, { alignItems: 'center', gap: 6, flexShrink: 0 })
const worktreeAddCount = style({ fontSize: 13, lineHeight: '18px', fontWeight: '600', color: systemColor.systemGreen, fontVariant: 'tabular-nums' })
const worktreeDelCount = style({ fontSize: 13, lineHeight: '18px', fontWeight: '600', color: systemColor.systemRed, fontVariant: 'tabular-nums' })
const worktreeDiffPlaceholder = style(column, {
  paddingTop: 14,
  paddingBottom: 14,
  paddingLeft: 14,
  paddingRight: 14,
  borderRadius: 12,
  backgroundColor: systemColor.secondarySystemBackground,
})
const worktreeDiffLoading = style(column, {
  paddingTop: 14,
  paddingBottom: 14,
  paddingLeft: 14,
  paddingRight: 14,
  borderRadius: 12,
  backgroundColor: systemColor.secondarySystemBackground,
})
const DIFF_PLACEHOLDER_LINES = ['44%', '88%', '68%'] as const
const WORKTREE_CARD_PLACEHOLDER_LINES = ['64%', '88%', '52%'] as const
const worktreeDiffNotice = style({ fontSize: 13, lineHeight: '18px', color: systemColor.secondaryLabel })

// how fast the default branch moves: commits per five minutes over the
// last hour, or per hour over the last day.
// the agents with the most commits open under it on request.
function PaceSection({
  active,
  series,
  sessionById,
  now,
}: {
  active: boolean
  series: readonly PaceSeries[]
  sessionById: ReadonlyMap<string, { slug?: string | null }>
  now?: number
}) {
  const [window, setWindow] = useState<PaceWindow>('day')
  const [agentsShown, setAgentsShown] = useState(false)
  const tick = useNowTick(60_000, active)
  const at = now ?? tick
  const pace = useMemo(() => stackedPaceSummary(series, window, at), [series, window, at])
  const stacked = series.length > 1
  const landed = pace.series.filter((entry) => entry.commits > 0).sort((a, b) => b.commits - a.commits)
  return (
    <div {...paceSection}>
      <OverviewChart
        caption="Commits in"
        range={{ options: PACE_WINDOWS, selection: window, onSelect: (value) => setWindow(value as PaceWindow) }}
        count={pace.commits}
        unit={pace.commits === 1 ? 'commit' : 'commits'}
        bins={pace.bins}
        stacks={stacked ? pace.series.map((entry) => ({ color: entry.index, bins: entry.bins })) : undefined}
        axis={chartAxis(pace.start, at, window === 'day')}
      />
      {stacked && landed.length ? (
        <div {...paceLegend}>
          {landed.map((entry) => (
            <div key={entry.id} {...paceLegendRow}>
              <div
                {...paceLegendDot}
                style={{ backgroundColor: systemColor[STACK_COLORS[entry.index % STACK_COLORS.length].system] }}
              />
              <div {...paceLegendName}>{entry.name}</div>
              <div {...paceLegendCount}>{`${entry.commits} ${entry.commits === 1 ? 'commit' : 'commits'}`}</div>
            </div>
          ))}
        </div>
      ) : null}
      <OverviewStats>
        <OverviewStat value={String(pace.sessions)} label={pace.sessions === 1 ? 'Agent' : 'Agents'} />
        <OverviewStat value={rate(pace.perHour)} label="Per hour" />
        <OverviewStat
          value={pace.busiest ? (window === 'day' ? hourLabel(pace.busiest.at) : clockTime(pace.busiest.at)) : '–'}
          label={window === 'day' ? 'Busiest hour' : 'Busiest'}
        />
      </OverviewStats>
      {pace.agents.length ? (
        <Swift.DisclosureGroup label="Most active" isExpanded={agentsShown} onIsExpandedChange={setAgentsShown}>
          {pace.agents.slice(0, 5).map((agent) => (
            <PaceAgentRow
              key={agent.session}
              session={agent.session}
              commits={agent.commits}
              total={pace.agents[0].commits}
              active={active && agentsShown}
              knownSlug={sessionById.get(agent.session)?.slug}
            />
          ))}
        </Swift.DisclosureGroup>
      ) : null}
    </div>
  )
}

const paceSection = style(column, { gap: 10, width: '100%' })
const paceLegend = style(column, { gap: 6, width: '100%' })
const paceLegendRow = style(row, { alignItems: 'center', gap: 8, width: '100%' })
const paceLegendDot = style({ width: 9, height: 9, borderRadius: 4.5, flexShrink: 0 })
const paceLegendName = style(singleLine, fill, { fontSize: 17, lineHeight: '20.33px', color: systemColor.label })
const paceLegendCount = style(singleLine, {
  flexShrink: 0,
  fontSize: 15,
  lineHeight: '18px',
  fontVariantNumeric: 'tabular-nums',
  color: systemColor.secondaryLabel,
})
const codeControlsRow = style(row, { alignItems: 'center', gap: 10 })
const codeChoiceFill = style(fill, { minWidth: 0 })

const rate = (value: number) => (value >= 10 ? String(Math.round(value)) : value.toFixed(1))

function PaceAgentRow({
  session,
  commits,
  total,
  active,
  knownSlug,
}: {
  session: string
  commits: number
  total: number
  active: boolean
  knownSlug?: string | null
}) {
  const row = useSession(active && !knownSlug ? session : undefined).session
  return (
    <Swift.VStack alignment="leading" spacing={6}>
      <Swift.HStack>
        <Swift.Text text={knownSlug ?? row?.slug ?? session} swiftStyle={{ lineLimitWithOptionalInt: 1 }} />
        <Swift.Spacer />
        <Swift.Text text={`${commits} ${commits === 1 ? 'commit' : 'commits'}`} swiftStyle={PACE_AGENT_COUNT} />
      </Swift.HStack>
      <Swift.ProgressView value={commits} total={total} />
    </Swift.VStack>
  )
}

const PACE_WINDOWS = [
  { value: 'hour', label: 'the last hour' },
  { value: 'day', label: '24 hours' },
]
const PACE_AGENT_COUNT = { font: 'subheadline', monospacedDigit: true, foregroundStyle: systemColor.secondaryLabel } as const

// a commit reads by when it landed on the branch, as a clock time under its
// day: "Today 14:05", "Yesterday 09:12", "Oct 28 16:40".
const landedAt = (ms: number, now?: number) => `${dayHeading(ms, now)} ${clockTime(ms)}`

const CodeTabActiveContext = createContext(true)

function UnknownCommitAgent({
  scope,
  session,
  author,
}: {
  scope?: string
  session: string
  author?: string | null
}) {
  const active = useContext(CodeTabActiveContext)
  const row = useSession(active ? session : undefined).session
  const by = row?.slug ?? session ?? author
  return <div {...commitBy}>{[scope, by].filter(Boolean).join(', ')}</div>
}

const CommitRow = memo(function CommitRow({
  subject,
  when,
  session,
  author,
  sha,
  knownSlug,
}: {
  subject: string
  when: string
  session?: string
  author?: string | null
  sha: string
  knownSlug?: string | null
}) {
  const kind = commitKind(subject)
  const by = knownSlug ?? author
  return (
    <div {...commitRow}>
      <HostedSymbol name={kind.symbol} size={17} color={kind.color} alignment="leading" box={22} />
      <div {...codeRowLines}>
        <div {...commitTitle}>{kind.title}</div>
        <div {...commitMeta}>
          {session && !knownSlug ? (
            <UnknownCommitAgent scope={kind.scope} session={session} author={author} />
          ) : (
            <div {...commitBy}>{[kind.scope, by].filter(Boolean).join(', ')}</div>
          )}
          <div {...branchAge}>{when}</div>
          <div {...commitSha}>{sha.slice(0, 7)}</div>
        </div>
      </div>
    </div>
  )
})

const commitRow = style(row, { alignItems: 'flex-start', gap: 12 })
const commitTitle = style(lines[2], { fontFamily: 'var(--f-family)', fontSize: 17, lineHeight: '22px', color: systemColor.label })
const commitMeta = style(row, { alignItems: 'center', gap: 6 })
const commitBy = style(singleLine, fill, { fontFamily: 'var(--f-family)', fontSize: 13, lineHeight: '16px', color: systemColor.secondaryLabel })
const commitSha = style(singleLine, { flexShrink: 0, fontFamily: 'ui-monospace, Menlo, monospace', fontSize: 13, lineHeight: '16px', color: systemColor.tertiaryLabel })

// a conventional subject, "fix(gui): keep the bar", reads as its sentence under
// a symbol for its kind, with the scope beside its author.
function commitKind(subject: string) {
  const match = /^(\w+)(?:\(([^)]*)\))?!?:\s*(.+)$/.exec(subject)
  const kind = COMMIT_KINDS[match?.[1]?.toLowerCase() ?? ''] ?? COMMIT_KINDS.other
  const title = match ? match[3].charAt(0).toUpperCase() + match[3].slice(1) : subject
  return { ...kind, title, scope: match?.[2] }
}

const COMMIT_KINDS: Record<string, { symbol: SFSymbolName; color: (typeof systemColor)[keyof typeof systemColor] }> = {
  feat: { symbol: 'sparkles', color: systemColor.systemGreen },
  fix: { symbol: 'wrench.adjustable', color: systemColor.systemOrange },
  perf: { symbol: 'bolt.fill', color: systemColor.systemYellow },
  refactor: { symbol: 'arrow.triangle.2.circlepath', color: systemColor.systemPurple },
  docs: { symbol: 'doc.text', color: systemColor.systemTeal },
  test: { symbol: 'checkmark.seal', color: systemColor.systemIndigo },
  revert: { symbol: 'arrow.uturn.backward', color: systemColor.systemRed },
  other: { symbol: 'circle.fill', color: systemColor.systemGray3 },
}

// the commits the attribution system links to the open chat, newest landing
// first. the code view loads them when it opens.
export function useChatCommits(sessionId: string | undefined) {
  const state = useTeamMachineSessionGitActivity(sessionId)
  const session = useSession(sessionId).session
  return useMemo(() => {
    if (!sessionId) return undefined
    const commits = (state?.activity?.commits ?? [])
      .filter((commit) => commit.links.some((link) => link.session_id === sessionId))
    const files =
      (state?.activity?.sessions.find((row) => row.session_id === sessionId) ?? state?.activity?.sessions[0])?.files ??
      []
    return {
      commits,
      files,
      loading: !state?.activity && state?.status !== 'error',
      error: state?.status === 'error' ? state.message : undefined,
      projectId: session?.project_id,
    }
  }, [session?.project_id, sessionId, state])
}

const CODE_MODES = [
  { value: 'commits', label: 'Commits' },
  { value: 'files', label: 'Files' },
]
const CHAT_CODE_VIEWS = [{ value: 'chat', label: 'This chat' }, ...CODE_MODES]

// one commit's patch, pushed from the list under a native navigation bar
// titled with its short sha; the subject heads the patch.
export function CommitScreen({ sha, projectId }: { sha: string; projectId: string }) {
  const insets = useSafeAreaInsets()
  const top = useHeaderHeight()
  const state = useCommitDiff(sha, projectId)
  const files = state.status === 'ready' ? state.diff.files : []

  return (
    <div {...commitScreen} data-testid="commit-screen">
      <Stack.Screen options={{ title: sha.slice(0, 7) }} />
      {state.status === 'loading' || state.status === 'idle' ? (
        <div {...commitStatus} style={{ marginTop: top + 20, paddingLeft: 20, paddingRight: 20, width: '100%' }}>
          <PlaceholderLines widths={DIFF_PLACEHOLDER_LINES} height={11} gap={10} surfaceHeight={92} />
        </div>
      ) : state.status === 'error' ? (
        <span {...commitError} style={{ marginTop: top + 40 }}>
          {state.message}
        </span>
      ) : (
        <div {...commitScroll}>
          <div {...column} style={{ paddingTop: top, paddingBottom: 24 + insets.bottom }}>
            <span {...commitSubject}>{state.diff.subject}</span>
            {files.length === 0 ? <MobileFileDiffEmpty /> : null}
            {files.map((file) => (
              <div {...commitFile} key={file.path}>
                <MobileFileDiffHeader file={file} projectName={state.diff.repo_root.split('/').pop()} />
                {file.diff.length ? (
                  <MobileFileDiffRows lines={file.diff} filePath={file.path} patch={file.patch} lineKeyPrefix={`${sha}:${file.path}:`} />
                ) : (
                  <MobileFileDiffEmpty />
                )}
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  )
}

// the bordered button's disc beside the sheet's picker, drawn under the
// native menu's label.
const DISC_SYMBOL = { ...CONTROL_ROW_SYMBOL, frameWithWidthAndHeightAndAlignment: { width: 34, height: 34, alignment: 'center' } } as const
const SHEET_FETCHING = { controlSize: 'small', padding: 9 } as const

const commitSubject = style({ display: 'block', fontSize: 17, fontWeight: '600', color: systemColor.label, paddingLeft: 16, paddingRight: 16, paddingTop: 12, paddingBottom: 6 })
const commitStatus = style(column, { alignItems: 'center' })
const commitError = style({ display: 'block', textAlign: 'center', color: systemColor.systemRed, paddingLeft: 16, paddingRight: 16 })
const DISC_SIZE = { width: 34, height: 34 }
const disc = style({ width: 34, height: 34, borderRadius: 17, backgroundColor: systemColor.tertiarySystemFill })
