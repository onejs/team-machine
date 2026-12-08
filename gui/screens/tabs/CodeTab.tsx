import { Loader } from '~/interface/Loader'
import { One, useCommand, useGlobalSearchParams, useParams, usePathname, useRouter, type Href } from 'one'
import { inferLanguageFromPath } from 'one/code'
import { useCallback, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useCodeStore, useCodeWorkspace } from '~/interface/tm/workspace/codeStore'
import { useWorkspaceInsets } from '~/interface/tm/workspace/insets'
import type { SectionProps } from '~/interface/tm/workspace/sections'
import { style } from 'one'
import * as UI from 'one/ui'
import { useWorkspaceWide } from '~/interface/tm/useWorkspaceWindow'
import { IS_ANDROID, IS_MACOS, IS_MOBILE, IS_WEB } from '~/features/tm/platform'
import { useWorkspaceRoute } from '~/interface/tm/workspace/useWorkspaceRoute'
import { useSession, useSessions } from '~/features/session/useSession'
import { type ApiChangeSet, type ApiGitCommitSummary, type ApiWorktreeGitOverview } from '~/features/tm/api'
import { cloudConnectionMode, fetchActiveCloudWorktreeJSON } from '~/features/tm/cloud/cloudConnectionRuntime'
import { changeSetToFiles } from '~/features/workspace/changeModel'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { nowMs } from '~/features/tm/now'
import { isLive } from '~/features/tm/sessionView'
import { useTeamMachineConnectionValue, useTeamMachineTreeChanges } from '~/features/tm/store'
import type { ChangedFile, DiffLine } from '~/features/tm/types'
import type { MachineRow, WorktreeRow } from '~/features/tm/zeroSchema'
import { useProjectChangedFiles } from '~/features/workspace/useProjectChangedFiles'
import { useMachines, useProjects, useWorktrees } from '~/features/workspace/useWorkspace'
import { fetchWorkspaceSource, fetchWorkspaceTree, type WorkspaceEntry } from '~/features/workspace/workspaceFiles'
import {
  ArrowLeft,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  FileDiff,
  FileText,
  Folder,
  Image as ImageIcon,
  MessageCircle,
  RefreshCw,
} from '~/interface/icons/lucide'
import {
  CODE_SPLIT_DIFF_MIN_WINDOW_WIDTH,
  diffLinesToPatch,
  resolveCodeDiffLayout,
  splitPatchForNativeDiff,
} from '~/interface/tm/diffPatch'
import { Segmented, Select } from '~/interface/tm/shellParts'
import { SidebarControlBand, SIDEBAR_ROW_INSET, SIDEBAR_ROW_PADDING, SIDEBAR_ROW_RADIUS, SIDEBAR_TEXT_INSET } from '~/interface/tm/sidebarParts'
import { SIDEBAR_SELECTED_BACKGROUND } from '~/interface/tm/workspace/appearance'
import { useShadowScheme } from '~/interface/tm/style'
import { paceSummary, type PaceWindow } from '~/interface/tm/codePace'
import { OverviewCard, OverviewHeadline, OverviewStat, OverviewStats } from '~/interface/tm/OverviewCard'
import { formatByteCount } from '~/interface/tm/overviewModel'
import { clockTime, dayHeading, dayKey, hourLabel } from '~/interface/tm/textUtils'
import {
  codeFolder,
  codeMode,
  codeRepository,
  codeSelection,
  codeSource,
  groupCodeRepositories,
  sourceLabel,
  useCodeFolder,
  useCodeMode,
  useCodeRepository,
  useCodeSelection,
  useCodeSource,
  useCommitDiff,
  useRepoGitOverview,
  useWorkspaceRead,
  type CodeRepository,
  type CodeSelection,
  type DiffState,
  type Read,
} from '~/interface/tm/codeState'
import { clamp, clearingTabBar, column, fill, quietScroll, row, scrollY, singleLine, textSize } from '~/interface/layout'
import { useMountAsScrolled } from '~/interface/useMountAsScrolled'
import { ink } from '~/interface/ink'

const codeSidebar = style(column, {
  flexShrink: 0, height: '100%', minHeight: 0, overflow: 'hidden', backgroundColor: 'var(--color1)',
})
const workspaceCodeSidebar = style(column, fill, {
  minHeight: 0, overflow: 'hidden', backgroundColor: 'transparent',
})
const codeSidebarScroll = style(scrollY, quietScroll, fill, { minHeight: 0 })
const codeCompactToolbar = style(row, {
  paddingLeft: SIDEBAR_TEXT_INSET,
  paddingRight: 12,
  paddingBottom: 6,
  alignItems: 'center',
  gap: 6,
})
const codeCompactTitle = style(textSize[2], fill, singleLine, {
  fontWeight: '600',
  color: ink.label,
})
const embeddedCodeFrame = { borderWidth: 0, borderRadius: 0 } as const
const pressableRow = style(row, {
  marginLeft: SIDEBAR_ROW_INSET,
  marginRight: SIDEBAR_ROW_INSET,
  paddingLeft: SIDEBAR_ROW_PADDING,
  paddingRight: SIDEBAR_ROW_PADDING,
  paddingTop: 5,
  paddingBottom: 5,
  minHeight: 34,
  borderRadius: SIDEBAR_ROW_RADIUS,
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  backgroundColor: {
    default: 'transparent',
    hover: ink.hover,
    active: ink.pressed,
  },
})
const selectedRow = style(pressableRow, {
  backgroundColor: {
    default: SIDEBAR_SELECTED_BACKGROUND,
    hover: SIDEBAR_SELECTED_BACKGROUND,
    active: SIDEBAR_SELECTED_BACKGROUND,
  },
})
const iconButton = style(column, {
  width: 28, height: 28, borderRadius: 7, alignItems: 'center', justifyContent: 'center',
  backgroundColor: {
    default: 'transparent',
    hover: ink.hover,
    active: ink.pressed,
  },
})
const disabledIconButton = style(iconButton, {
  opacity: 0.4, backgroundColor: { default: 'transparent', hover: 'transparent', active: 'transparent' },
})

const codeTab = style(row, fill, {
  minHeight: 0,
  height: '100%',
  alignItems: 'stretch',
  overflow: 'hidden',
  backgroundColor: 'var(--background)',
})

const codeListColumn = style(column, {})

const codeListRow = style(row, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-2)',
  alignItems: 'center',
  gap: 'var(--c-space-2)',
})

const codeListText = style(textSize[7], fill, { fontWeight: '700' })

const CODE_MODES = [{ value: 'commits', label: 'Commits' }, { value: 'files', label: 'Files' }] as const

const modeSelector = style(row, {
  padding: 'var(--c-space-2) var(--c-space-4)',
  gap: 'var(--c-space-2)',
})

const branchSummary = style(textSize[2], singleLine, {
  color: 'var(--color10)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-3)',
})

const codeListContent = style(column, fill, { minHeight: 0 })

const scrolledRows = style(column, { paddingBottom: clearingTabBar(24) })

const commitRowsText = style(textSize[2], {
  color: 'var(--color10)',
  fontFamily: 'var(--f-family-mono)',
})
const selectedCommitRowsText = style(commitRowsText, {
  color: ink.secondary,
})

const codeDetail = style(column, fill, {
  minWidth: 0,
  minHeight: 0,
  height: '100%',
  overflow: 'hidden',
})
const emptyDetailFrame = style(column, fill)

const codeDetailRow = style(row, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  minHeight: 56,
  alignItems: 'center',
  gap: 'var(--c-space-3)',
})

const codeDetailColumn = style(column, fill, {
  minWidth: 0,
  paddingTop: 'var(--c-space-2)',
  paddingBottom: 'var(--c-space-2)',
})

const codeDetailText = style(textSize[5], singleLine, { fontWeight: '600' })

const codeDetailSubtitle = style(textSize[2], singleLine, { color: 'var(--color10)' })

const emptyDetailColumn = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  gap: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
})

const emptyDetailText = style(textSize[5], { fontWeight: '600' })

const emptyDetailHint = style(textSize[3], { color: 'var(--color10)', textAlign: 'center' })

const commitBodyColumn = style(column, {})

const fileChangeHeaderRow = style(row, {
  padding: 'var(--c-space-3) var(--c-space-4)',
  alignItems: 'center',
  gap: 'var(--c-space-2)',
})

const fileChangeHeaderColumn = style(column, fill, { minWidth: 0, gap: 'var(--c-space-1)' })

const fileChangeHeaderText = style(textSize[2], singleLine, { fontFamily: 'var(--f-family-mono)', fontWeight: '700' })

const emptyDiffColumn = style(column, {
  padding: 'var(--c-space-4)',
  gap: 'var(--c-space-1)',
  alignItems: 'center',
})

const emptyDiffText = style(textSize[3], {
  fontWeight: '700',
  color: 'var(--color11)',
  textAlign: 'center',
})

const emptyDiffHint = style(textSize[2], { color: 'var(--color10)', textAlign: 'center' })

const pickerRowFrame = style(row, {
  paddingLeft: SIDEBAR_TEXT_INSET,
  paddingRight: IS_MACOS ? 10 : 12,
  minHeight: 30,
  alignItems: 'center',
  gap: 'var(--c-space-2)',
})
const pickerLabel = style(textSize[2], { color: 'var(--color10)', width: 76, flexShrink: 0 })

const pressRowLabel = style(textSize[3], clamp, { fontWeight: '500' })
const singleLinePressRowLabel = style(textSize[3], singleLine, { fontWeight: '500' })

const pressRowColumn = style(column, fill, { minWidth: 0 })

const sectionLabelText = style(textSize[2], {
  fontWeight: '700',
  color: 'var(--color10)',
  paddingLeft: SIDEBAR_TEXT_INSET,
  paddingRight: SIDEBAR_TEXT_INSET,
  paddingTop: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-1)',
})

const statusLineText = style(textSize[3], {
  paddingTop: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-3)',
  paddingLeft: SIDEBAR_TEXT_INSET,
  paddingRight: SIDEBAR_TEXT_INSET,
})

const deltaRow = style(row, { gap: 'var(--c-space-2)', flexShrink: 0 })

const additionCount = style(textSize[2], { fontWeight: '700', color: 'var(--green10)' })

const deletionCount = style(textSize[2], { fontWeight: '700', color: 'var(--red10)' })

const paceCardBox = style(column, {
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  paddingTop: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-2)',
})
const paceHeaderRow = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 'var(--c-space-2)' })
const PACE_WINDOWS = [{ value: 'hour', label: '1h' }, { value: 'day', label: '24h' }] as const
const paceSectionDivider = style(column, {
  paddingTop: 'var(--c-space-2)', gap: 'var(--c-space-2)',
})
const paceQualityHeading = style(textSize[1], singleLine, { fontWeight: '600', color: 'var(--color10)' })
const paceAgentsToggle = style(row, {
  alignItems: 'center', justifyContent: 'space-between',
  paddingTop: 2, paddingBottom: 2, borderRadius: 'var(--c-radius-2)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})
const paceAgentRow = style(column, {
  gap: 4, paddingTop: 3, paddingBottom: 3, borderRadius: 'var(--c-radius-2)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})
const paceAgentHeader = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 'var(--c-space-2)' })
const paceAgentName = style(textSize[2], fill, singleLine, { color: 'var(--color12)', fontWeight: '500' })
const paceAgentCount = style(textSize[1], { color: 'var(--color10)', fontVariant: 'tabular-nums', flexShrink: 0 })
const paceAgentTrack = style(row, { height: 4, borderRadius: 2, backgroundColor: 'var(--color4)', overflow: 'hidden' })
const paceAgentFill = style(column, { height: '100%', borderRadius: 2, backgroundColor: 'var(--accent9)' })

// the chats tab uses the same width: the list sits beside the detail, and
// narrower than this the two take turns.
const WIDE_WIDTH = 768
const LIST_WIDTH = 360
const COMMIT_LIMIT = 30

const NO_MACHINES: MachineRow[] = []
const NO_WORKTREES: WorktreeRow[] = []

type Selection = CodeSelection
type CodeMode = 'files' | 'commits'
type Tone = 'muted' | 'danger'

// the last read of a folder, file, or commit stays up on a revisit while the next read replaces it.

function branchLine(overview: ApiWorktreeGitOverview) {
  const head = overview.head ? overview.head.slice(0, 7) : ''
  const ahead = overview.ahead ? `${overview.ahead} ahead` : ''
  const behind = overview.behind ? `${overview.behind} behind` : ''
  const changed = overview.dirty?.total ? `${overview.dirty.total} changed` : ''
  const delta = [overview.additions ? `+${overview.additions}` : '', overview.deletions ? `-${overview.deletions}` : '']
    .filter(Boolean)
    .join(' ')
  return [overview.branch, head, overview.upstream || '', ahead, behind, changed, delta].filter(Boolean).join(', ')
}

function commitStamp(row: ApiGitCommitSummary) {
  return row.landed_at_ms ?? row.committed_at_ms
}

function commitGroups(commits: readonly ApiGitCommitSummary[]) {
  const ordered = commits.slice().sort((a, b) => commitStamp(b) - commitStamp(a))
  const groups: { key: string; label: string; rows: ApiGitCommitSummary[] }[] = []
  for (const row of ordered) {
    const key = dayKey(commitStamp(row))
    const last = groups[groups.length - 1]
    if (last?.key === key) last.rows.push(row)
    else groups.push({ key, label: dayHeading(commitStamp(row)), rows: [row] })
  }
  return groups
}

function sortedEntries(entries: readonly WorkspaceEntry[]) {
  return entries.slice().sort((a, b) => Number(b.dir) - Number(a.dir) || a.name.localeCompare(b.name))
}

function joinPath(folder: string, name: string) {
  return folder ? `${folder}/${name}` : name
}

function parentPath(path: string) {
  const index = path.lastIndexOf('/')
  return index === -1 ? '' : path.slice(0, index)
}

function baseName(path: string) {
  const index = path.lastIndexOf('/')
  return index === -1 ? path : path.slice(index + 1)
}

const IMAGE_EXT = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'heic'])
const isImageName = (name: string) => IMAGE_EXT.has(name.split('.').pop()?.toLowerCase() ?? '')

type CodePaneRoute = {
  folder?: string
  selection: Selection
  projectId?: string
}

function codeTabHref(projectId: string | undefined, folder: string, selection: Selection = null): Href {
  if (!folder && !selection) return '/code'
  return {
    pathname: '/code',
    params: {
      projectId,
      folder: folder || undefined,
      sha: selection?.kind === 'commit' ? selection.sha : undefined,
      path: selection && selection.kind !== 'commit' ? selection.path : undefined,
      change: selection?.kind === 'change' ? '1' : undefined,
    },
  }
}

function useCodePaneState(wide: boolean, sharedMode: boolean, active = true, route?: CodePaneRoute) {
  const scenario = useConformanceScenario()
  const fixture = scenario?.drive?.catalogId === 'X02' ? scenario : null
  const connection = useTeamMachineConnectionValue()
  const projects = useProjects()
  const worktrees = useWorktrees()
  const machines = useMachines()
  const sessionRows = useSessions().rows
  const treeChanges = useTeamMachineTreeChanges()
  const repositoryId = useCodeRepository()
  const sourceId = useCodeSource()
  const mode: CodeMode = useCodeMode() === 'commits' ? 'commits' : 'files'
  const sharedFolder = useCodeFolder()
  const sharedSelection = useCodeSelection()
  const [localFolder, setLocalFolder] = useState('')
  const [localSelection, setLocalSelection] = useState<Selection>(null)
  const folder = route?.folder ?? (sharedMode ? sharedFolder : localFolder)
  const rawSelection = route ? route.selection : sharedMode ? sharedSelection : localSelection
  const setFolder = (next: string) => {
    if (sharedMode) codeFolder.set(next)
    else setLocalFolder(next)
  }
  const setSelection = (next: Selection) => {
    if (sharedMode) codeSelection.set(next)
    else setLocalSelection(next)
  }
  const repositories = groupCodeRepositories(projects.rows, worktrees.rows, machines.rows)
  const routedRepository = route?.projectId && repositories.find((row) => row.copies.some((copy) => copy.project_id === route.projectId))
  const repository = routedRepository || repositories.find((row) => row.id === repositoryId) || repositories[0]
  const primary = repository?.copies.find((row) => route?.projectId
    ? row.project_id === route.projectId
    : row.worktree_id === sourceId) ?? repository?.copies[0]
  const names = new Map(machines.rows.map((row) => [row.machine_id, row.label]))
  const git = useRepoGitOverview({
    repository,
    primary,
    active,
    fixtureNowMs: fixture?.nowMs,
    connection,
    limit: COMMIT_LIMIT,
  })
  const overview = git.overview
  const stableWorktrees = useMemo(() => primary ? [primary] : NO_WORKTREES, [primary])
  const selectedWorktrees = IS_MOBILE && primary ? [primary] : stableWorktrees
  const [refreshKey, setRefreshKey] = useState(0)
  // empty machine list: the daemon resolves the checkout, including one on another machine.
  const changes = useProjectChangedFiles({
    projectId: primary?.project_id,
    enabled: active && mode === 'commits' && !!primary && connection.status === 'live' && !fixture,
    worktrees: selectedWorktrees,
    machines: NO_MACHINES,
    connection,
    changedFilesByTree: treeChanges.changedFilesByTree,
    changedFilesLoadedByTree: treeChanges.changedFilesLoadedByTree,
    refreshKey,
  })
  let chatId: string | undefined
  if (primary) {
    const matches = sessionRows.filter((row) => row.worktree_id === primary.worktree_id && row.kind !== 'summarizer')
    matches.sort(
      (a, b) => Number(isLive(b)) - Number(isLive(a)) || (b.last_state_change_ms ?? 0) - (a.last_state_change_ms ?? 0),
    )
    chatId = matches[0]?.id || primary.last_owner_session_id || undefined
  }
  const defaultCommit = wide && mode === 'commits' && !rawSelection && overview?.commits?.[0]
    ? { kind: 'commit' as const, sha: overview.commits[0].sha }
    : null
  const selection = rawSelection ?? defaultCommit
  const chooseMode = (next: CodeMode) => {
    if (next !== mode) {
      codeMode.set(next)
      setSelection(null)
    }
  }
  const pickRepository = (id: string) => {
    codeRepository.set(id)
    codeSource.set('')
    setFolder('')
    setSelection(null)
  }
  const pickSource = (id: string) => {
    codeSource.set(id)
    setFolder('')
    setSelection(null)
  }
  const refresh = () => {
    if (git.loading || !repository) return
    git.refresh()
    setRefreshKey((value) => value + 1)
  }
  const change = selection?.kind === 'change' ? changes.changedFiles.find((file) => file.path === selection.path) : undefined

  return {
    wide, mode, folder, repository, repositories, primary, names, overview,
    synced: worktrees.result.type === 'complete',
    connected: connection.status === 'live',
    fixture: !!fixture,
    gitLoading: git.loading,
    gitError: git.error,
    changedFiles: changes.changedFiles,
    changesLoaded: primary ? changes.loadedByTree[primary.worktree_id] : undefined,
    chatId, selection, change, projectId: route?.projectId ?? primary?.project_id,
    refresh, chooseMode, pickRepository, pickSource, setFolder, setSelection,
  }
}

export type CodeWorkspace = ReturnType<typeof useCodePaneState>

function ActiveCodeWorkspaceState({ wide, routed }: { wide: boolean; routed: boolean }) {
  const store = useCodeStore()
  const pathname = usePathname()
  const { projectId, path, sha, change } = useGlobalSearchParams<{ projectId?: string; path?: string; sha?: string; change?: string }>()
  const selection: Selection = pathname.startsWith('/commit/') && sha
    ? { kind: 'commit', sha }
    : pathname === '/code/file' && path
      ? { kind: change === '1' ? 'change' : 'file', path }
      : null
  const folder = pathname === '/code/folder' ? path : selection?.kind === 'file' ? parentPath(selection.path) : undefined
  const state = useCodePaneState(wide, true, true, routed ? { folder, selection, projectId } : undefined)
  useLayoutEffect(() => { store.set(state) }, [state, store])
  return null
}

export function CodeWorkspaceState({ active, wide = true, routed = false }: { active: boolean; wide?: boolean; routed?: boolean }) {
  const store = useCodeStore()
  useLayoutEffect(() => () => store.set(undefined), [store])
  return active ? <ActiveCodeWorkspaceState wide={wide} routed={routed} /> : null
}

export function CodeSidebar({ onOpenSession, routed }: SectionProps) {
  const workspace = useCodeWorkspace()
  return workspace && <CodeBrowser workspace={workspace} workspaceSidebar onOpenSession={onOpenSession} routed={routed} />
}

export function CodeDetail({ onOpenSession, routed }: SectionProps) {
  const workspace = useCodeWorkspace()
  return workspace && <CodeSelectedItem workspace={workspace} inWorkspace onOpenSession={onOpenSession} routed={routed} />
}

export function CodeTab(props: SectionProps) {
  return props.routed ? <RoutedCodeTab {...props} /> : <StandaloneCodeTab {...props} />
}

function StandaloneCodeTab({ onOpenSession }: SectionProps) {
  const wide = useWorkspaceWide(WIDE_WIDTH)
  const router = useRouter()
  const params = useParams()
  const projectId = typeof params.projectId === 'string' ? params.projectId : undefined
  const folder = typeof params.folder === 'string' ? params.folder : ''
  const selection: Selection = typeof params.sha === 'string'
    ? { kind: 'commit', sha: params.sha }
    : typeof params.path === 'string'
      ? { kind: params.change === '1' ? 'change' : 'file', path: params.path }
      : null
  const inAndroidStack = IS_ANDROID && !wide
  const workspace = useCodePaneState(wide, false, true, inAndroidStack ? { projectId, folder, selection } : undefined)
  return (
    <div {...codeTab} data-testid="code-tab">
      {wide || !workspace.selection ? <CodeBrowser workspace={workspace} onOpenSession={onOpenSession} /> : null}
      {wide || workspace.selection ? (
        <CodeSelectedItem
          workspace={workspace}
          onOpenSession={onOpenSession}
          onBack={inAndroidStack ? () => void router.navigate(codeTabHref(projectId, folder)) : undefined}
        />
      ) : null}
    </div>
  )
}

function RoutedCodeTab({ onOpenSession }: SectionProps) {
  const workspace = useCodeWorkspace()
  if (!workspace) return null
  return (
    <div {...codeTab} data-testid="code-tab">
      {workspace.selection
        ? <CodeSelectedItem workspace={workspace} onOpenSession={onOpenSession} routed />
        : <CodeBrowser workspace={workspace} onOpenSession={onOpenSession} routed />}
    </div>
  )
}

function CodeBrowser({ workspace, workspaceSidebar = false, onOpenSession, routed }: SectionProps & {
  workspace: CodeWorkspace
  workspaceSidebar?: boolean
}) {
  const openWorkspaceRoute = useWorkspaceRoute()
  const router = useRouter()
  const { top } = useWorkspaceInsets()
  const {
    wide, mode, folder, repository, repositories, primary, names, overview, synced, connected,
    fixture, gitLoading, gitError, changedFiles, changesLoaded, chatId, selection,
    refresh, chooseMode, pickRepository, pickSource, setFolder, setSelection,
  } = workspace
  const inAndroidStack = IS_ANDROID && !wide && !routed && !workspaceSidebar
  return (
    <CodeList
      wide={wide}
      inWorkspaceSidebar={workspaceSidebar}
      topInset={top}
      mode={mode}
      folder={folder}
      repository={repository}
      repositories={repositories}
      primary={primary}
      names={names}
      overview={overview}
      synced={synced}
      connected={connected}
      fixture={fixture}
      gitLoading={gitLoading}
      gitError={gitError}
      changedFiles={changedFiles}
      changesLoaded={changesLoaded}
      chatId={chatId}
      selection={selection}
      onOpenSession={onOpenSession}
      onRefresh={refresh}
      onChooseMode={(next) => {
        chooseMode(next)
        if (routed && next !== mode && selection) void router.replace('/code')
      }}
      onPickRepository={(id) => {
        pickRepository(id)
        if (routed) void router.replace('/code')
        if (inAndroidStack && folder) void router.navigate('/code')
      }}
      onPickSource={(id) => {
        pickSource(id)
        if (routed) void router.replace('/code')
        if (inAndroidStack && folder) void router.navigate('/code')
      }}
      onFolder={(path) => {
        if (inAndroidStack && primary) {
          const href = codeTabHref(primary.project_id, path)
          if (folder && path === parentPath(folder)) void router.navigate(href)
          else void router.push(href)
          return
        }
        if (routed && primary) {
          void router.push(path ? { pathname: '/code/folder', params: { projectId: primary.project_id, path } } : '/code')
          return
        }
        if (!workspaceSidebar && primary && path &&
          openWorkspaceRoute({ pathname: '/code/folder', params: { projectId: primary.project_id, path, repoName: repository?.name ?? '' } })) return
        setFolder(path)
      }}
      onSelect={(next) => {
        if (inAndroidStack && primary && next) {
          void router.push(codeTabHref(primary.project_id, folder, next))
          return
        }
        if (routed && primary && next) {
          const projectId = primary.project_id
          void router.push(next.kind === 'commit'
            ? { pathname: '/commit/[sha]', params: { projectId, sha: next.sha } }
            : { pathname: '/code/file', params: { projectId, path: next.path, change: next.kind === 'change' ? '1' : undefined } })
          return
        }
        if (!workspaceSidebar && primary && (next?.kind === 'file' || next?.kind === 'commit')) {
          const params = { projectId: primary.project_id, repoName: repository?.name ?? '' }
          if (openWorkspaceRoute(next.kind === 'file'
            ? { pathname: '/code/file', params: { ...params, path: next.path } }
            : { pathname: '/commit/[sha]', params: { ...params, sha: next.sha } })) return
        }
        setSelection(next)
      }}
    />
  )
}

function CodeSelectedItem({ workspace, inWorkspace = false, onOpenSession, routed, onBack }: SectionProps & {
  workspace: CodeWorkspace
  inWorkspace?: boolean
  onBack?: () => void
}) {
  const { top } = useWorkspaceInsets()
  const router = useRouter()
  const { wide, mode, selection, projectId, primary, repository, change, chatId, setSelection } = workspace
  return (
    <CodeSelectionDetail
      mode={mode}
      selection={selection}
      projectId={projectId}
      worktreeId={primary?.worktree_id}
      repoName={repository?.name}
      change={change}
      chatId={wide ? undefined : chatId}
      onOpenSession={onOpenSession}
      onBack={onBack ?? (wide ? undefined : () => {
        if (routed) void router.navigate('/code')
        else setSelection(null)
      })}
      topInset={inWorkspace || !wide ? top : 0}
    />
  )
}

function CodeList({
  wide,
  inWorkspaceSidebar = false,
  topInset = 0,
  mode,
  folder,
  repository,
  repositories,
  primary,
  names,
  overview,
  synced,
  connected,
  fixture,
  gitLoading,
  gitError,
  changedFiles,
  changesLoaded,
  chatId,
  selection,
  onOpenSession,
  onRefresh,
  onChooseMode,
  onPickRepository,
  onPickSource,
  onFolder,
  onSelect,
}: {
  wide: boolean
  inWorkspaceSidebar?: boolean
  topInset?: number
  mode: CodeMode
  folder: string
  repository: CodeRepository | undefined
  repositories: CodeRepository[]
  primary: WorktreeRow | undefined
  names: Map<string, string>
  overview: ApiWorktreeGitOverview | undefined
  synced: boolean
  connected: boolean
  fixture: boolean
  gitLoading: boolean
  gitError: string | null
  changedFiles: readonly ChangedFile[]
  changesLoaded: boolean | undefined
  chatId: string | undefined
  selection: Selection | null
  onOpenSession: (sessionId: string) => void
  onRefresh: () => void
  onChooseMode: (mode: CodeMode) => void
  onPickRepository: (id: string) => void
  onPickSource: (id: string) => void
  onFolder: (folder: string) => void
  onSelect: (selection: Selection) => void
}) {
  const line = overview ? branchLine(overview) : ''
  const canRefresh = !!repository && !gitLoading
  const sidebarElRef = useRef<HTMLDivElement | null>(null)
  const { active: codeActive } = useWorkspaceInsets()
  const commitSelections = useMemo<NonNullable<Selection>[]>(
    () => mode === 'commits'
      ? [
          ...changedFiles.map((file): NonNullable<Selection> => ({ kind: 'change', path: file.path })),
          ...(overview?.commits ?? []).map((commit): NonNullable<Selection> => ({ kind: 'commit', sha: commit.sha })),
        ]
      : [],
    [changedFiles, mode, overview?.commits],
  )
  const stepCommitSelection = useCallback((offset: number) => {
    if (!commitSelections.length) return
    const currentIndex = commitSelections.findIndex((item) =>
      selection?.kind === 'change' && item.kind === 'change'
        ? item.path === selection.path
        : selection?.kind === 'commit' && item.kind === 'commit'
          ? item.sha === selection.sha
          : false,
    )
    const nextIndex = currentIndex < 0
      ? (offset >= 0 ? 0 : commitSelections.length - 1)
      : Math.max(0, Math.min(commitSelections.length - 1, currentIndex + offset))
    const next = commitSelections[nextIndex]
    if (next) onSelect(next)
  }, [commitSelections, onSelect, selection])
  const stepCodeRow = useCallback((offset: number, focusRow = false) => {
    if (typeof sidebarElRef.current?.querySelectorAll !== 'function') {
      stepCommitSelection(offset)
      return
    }
    const rows = Array.from(sidebarElRef.current.querySelectorAll('[data-code-row]')) as HTMLElement[]
    if (!rows.length) {
      stepCommitSelection(offset)
      return
    }
    const selectedIndex = rows.findIndex((btn) => btn.getAttribute('aria-pressed') === 'true')
    const activeEl = document.activeElement instanceof HTMLElement ? document.activeElement : null
    const focusedIndex = activeEl ? rows.indexOf(activeEl) : -1
    const base = focusedIndex >= 0 ? focusedIndex : selectedIndex
    const nextIndex = base < 0
      ? (offset >= 0 ? 0 : rows.length - 1)
      : Math.max(0, Math.min(rows.length - 1, base + offset))
    const next = rows[nextIndex]
    if (!next) return
    next.scrollIntoView?.({ block: 'nearest' })
    next.click()
    if (focusRow) next.focus?.()
  }, [stepCommitSelection])
  useCommand('chat.previous', () => stepCodeRow(-1), { enabled: inWorkspaceSidebar && codeActive })
  useCommand('chat.next', () => stepCodeRow(1), { enabled: inWorkspaceSidebar && codeActive })
  const handleCodeListKeyDown = useCallback((event: React.KeyboardEvent<HTMLDivElement>) => {
    const target = event.target instanceof HTMLElement ? event.target : null
    if (target?.matches('input, textarea, select, [contenteditable="true"]')) return
    if (target?.closest('[role="radiogroup"]')) return
    const { key } = event
    if (key === 'ArrowDown') {
      event.preventDefault()
      stepCodeRow(1, true)
    } else if (key === 'ArrowUp') {
      event.preventDefault()
      stepCodeRow(-1, true)
    } else if (key === 'Home') {
      event.preventDefault()
      stepCodeRow(-10_000, true)
    } else if (key === 'End') {
      event.preventDefault()
      stepCodeRow(10_000, true)
    }
  }, [stepCodeRow])
  const listControls = (
    <div {...codeListColumn} style={inWorkspaceSidebar && topInset ? { paddingTop: topInset } : undefined}>
        {inWorkspaceSidebar ? (
          <SidebarControlBand>
            <Segmented
              accessibilityLabel="Code view"
              options={CODE_MODES}
              value={mode}
              onChange={(value) => onChooseMode(value as CodeMode)}
              stretch
            />
          </SidebarControlBand>
        ) : (
          <div {...codeListRow}>
            <span {...codeListText}>
              Code
            </span>
            {chatId ? (
              <IconButton label="Open chat" testID="code-open-chat" onPress={() => onOpenSession(chatId)}>
                <MessageCircle size={16} color="color11" />
              </IconButton>
            ) : null}
            <IconButton
              label={gitLoading ? 'Checking remote' : 'Refresh'}
              testID="code-refresh"
              disabled={!canRefresh}
              onPress={onRefresh}
            >
              {gitLoading && overview ? <Loader size={16} /> : <RefreshCw size={16} color="color11" />}
            </IconButton>
          </div>
        )}
        <div {...pickerRowFrame}>
          <span {...pickerLabel}>Repository</span>
          <Select
            testID="code-repository"
            label="Repository"
            options={repositories.length
              ? repositories.map((row) => ({ value: row.id, label: row.name }))
              : [{ value: '', label: synced ? 'No repository' : 'Loading…' }]}
            value={repository?.id ?? ''}
            disabled={repositories.length <= 1}
            onChange={onPickRepository}
          />
        </div>
        {repository && primary ? (
          <div {...pickerRowFrame}>
            <span {...pickerLabel}>Machine</span>
            <Select
              testID="code-source"
              label="Machine"
              options={repository.copies.map((row) => ({ value: row.worktree_id, label: sourceLabel(row, names) }))}
              value={primary.worktree_id}
              disabled={repository.copies.length <= 1}
              onChange={onPickSource}
            />
          </div>
        ) : null}
        {inWorkspaceSidebar ? (
          <div {...codeCompactToolbar}>
            <span {...codeCompactTitle}>{mode === 'commits' && line ? line : (primary?.branch ?? '')}</span>
            {chatId ? (
              <IconButton label="Open chat" testID="code-open-chat" onPress={() => onOpenSession(chatId)}>
                <MessageCircle size={14} color="color11" />
              </IconButton>
            ) : null}
            <IconButton
              label={gitLoading ? 'Checking remote' : 'Refresh'}
              testID="code-refresh"
              disabled={!canRefresh}
              onPress={onRefresh}
            >
              {gitLoading && overview ? <Loader size={14} /> : <RefreshCw size={14} color="color11" />}
            </IconButton>
          </div>
        ) : (
          <>
            <div {...modeSelector}>
              <Segmented options={CODE_MODES} value={mode} onChange={(value) => onChooseMode(value as CodeMode)} />
            </div>
            {mode === 'commits' && line ? (
              <span {...branchSummary}>
                {line}
              </span>
            ) : null}
          </>
        )}
      </div>
  )
  return (
    <div
      {...(inWorkspaceSidebar ? workspaceCodeSidebar : codeSidebar)}
      ref={sidebarElRef}
      data-testid="code-list"
      onKeyDown={handleCodeListKeyDown}
      style={
        inWorkspaceSidebar
          ? undefined
          : {
              width: wide ? LIST_WIDTH : '100%',
              flex: wide ? undefined : 1,
              paddingTop: topInset || undefined,
            }
      }
    >
      {inWorkspaceSidebar ? null : listControls}
      <div {...codeListContent}>
        <div {...codeSidebarScroll}>
          {inWorkspaceSidebar ? listControls : null}
          <div {...scrolledRows}>
          {!inWorkspaceSidebar && (overview?.pace?.length || overview?.remote) ? (
            <PaceCard points={overview.pace ?? []} onOpenSession={onOpenSession} />
          ) : null}
          {mode === 'files' ? (
            <FileRows
              folder={folder}
              repositoryName={repository?.name}
              projectId={primary?.project_id}
              synced={synced}
              selectedPath={selection?.kind === 'file' ? selection.path : undefined}
              onFolder={onFolder}
              onSelect={onSelect}
            />
          ) : (
            <CommitRows
              hasPrimary={!!primary}
              synced={synced}
              connected={connected}
              fixture={fixture}
              loading={gitLoading}
              error={gitError}
              overview={overview}
              changedFiles={changedFiles}
              changesLoaded={changesLoaded}
              selection={selection}
              onSelect={onSelect}
            />
          )}
          </div>
        </div>
      </div>
    </div>
  )
}

function FileRows({
  folder,
  repositoryName,
  projectId,
  synced,
  selectedPath,
  onFolder,
  onSelect,
  onBack,
}: {
  folder: string
  repositoryName: string | undefined
  projectId: string | undefined
  synced: boolean
  selectedPath: string | undefined
  onFolder: (folder: string) => void
  onSelect: (selection: Selection) => void
  onBack?: () => void
}) {
  const tree = useWorkspaceRead(projectId ? `tree:${projectId}:${folder}` : undefined, (client) =>
    projectId ? fetchWorkspaceTree(client, projectId, folder) : Promise.resolve<WorkspaceEntry[]>([]),
  )
  const parent = parentPath(folder)
  const up = folder ? (
    <PressRow
      label={parent ? baseName(parent) : repositoryName || 'Files'}
      detail="Up"
      icon={<ArrowLeft size={16} color="color11" />}
      onPress={onBack ?? (() => onFolder(parent))}
    />
  ) : null
  if (!projectId) return <StatusLine text={synced ? 'Repositories appear when a project has a checkout.' : 'Loading…'} />
  if (tree.status === 'loading') {
    return (
      <>
        {up}
        <StatusLine text="Loading…" />
      </>
    )
  }
  if (tree.status === 'error') {
    return (
      <>
        {up}
        <StatusLine text={tree.message} tone="danger" />
      </>
    )
  }
  const entries = sortedEntries(tree.value)
  return (
    <>
      {up}
      {entries.length === 0 ? <StatusLine text={folder ? 'Empty folder' : 'No files'} /> : null}
      {entries.map((entry) => {
        const path = joinPath(folder, entry.name)
        return (
          <PressRow
            key={entry.name}
            label={entry.name}
            detail={entry.dir ? undefined : formatByteCount(entry.size) || undefined}
            icon={entry.dir ? <Folder size={16} color="color11" /> : isImageName(entry.name) ? <ImageIcon size={16} color="color11" /> : <FileText size={16} color="color11" />}
            trailing={entry.dir ? <ChevronRight size={16} color="color10" /> : undefined}
            selected={!entry.dir && selectedPath === path}
            onPress={() => (entry.dir ? onFolder(path) : onSelect({ kind: 'file', path }))}
          />
        )
      })}
    </>
  )
}

export function CodeFolder({ projectId, path, repoName, onFolder, onFile, onBack }: {
  projectId: string
  path: string
  repoName?: string
  onFolder: (path: string) => void
  onFile: (path: string) => void
  onBack: () => void
}) {
  return (
    <div {...codeDetail}>
      <div {...codeDetailRow}>
        <IconButton label="Back" onPress={onBack}><ArrowLeft size={18} color="color11" /></IconButton>
        <span {...codeDetailText}>{path}</span>
      </div>
      <div {...scrollY}>
        <FileRows folder={path} repositoryName={repoName} projectId={projectId} synced
          selectedPath={undefined} onBack={onBack} onFolder={onFolder}
          onSelect={(selection) => { if (selection?.kind === 'file') onFile(selection.path) }} />
      </div>
    </div>
  )
}

function CommitRows({
  hasPrimary,
  synced,
  connected,
  fixture,
  loading,
  error,
  overview,
  changedFiles,
  changesLoaded,
  selection,
  onSelect,
}: {
  hasPrimary: boolean
  synced: boolean
  connected: boolean
  fixture: boolean
  loading: boolean
  error: string | null
  overview: ApiWorktreeGitOverview | undefined
  changedFiles: readonly ChangedFile[]
  changesLoaded: boolean | undefined
  selection: Selection | null
  onSelect: (selection: Selection) => void
}) {
  const commits = overview?.commits ?? []
  const groups = commitGroups(commits)
  const status = commitStatus({ hasPrimary, synced, connected, fixture, loading, error, count: commits.length })
  const showChanges = connected && !fixture && hasPrimary && (!changesLoaded || changedFiles.length > 0)
  return (
    <>
      {showChanges ? (
        <>
          <SectionLabel>{changesLoaded ? `${changedFiles.length} changed ${changedFiles.length === 1 ? 'file' : 'files'}` : 'Changes'}</SectionLabel>
          {!changesLoaded && (
            changesLoaded === false && !IS_MOBILE
              ? <StatusLine text="Could not load changes" tone="danger" />
              : <StatusLine text="Loading changes…" />
          )}
          {changedFiles.map((file) => {
            const folder = parentPath(file.path)
            return (
              <PressRow
                key={`${file.path}:${file.status}`}
                label={baseName(file.path) || file.path}
                detail={folder ? `${file.status}, ${folder}` : file.status}
                lines={1}
                icon={<FileDiff size={16} color="color11" />}
                trailing={<Delta additions={file.additions} deletions={file.deletions} />}
                selected={selection?.kind === 'change' && selection.path === file.path}
                onPress={() => onSelect({ kind: 'change', path: file.path })}
              />
            )
          })}
        </>
      ) : null}
      {status ? <StatusLine text={status.text} tone={status.tone} /> : null}
      {groups.length ? <SectionLabel>Published commits</SectionLabel> : null}
      {groups.map((group) => (
        <div {...column} key={group.key}>
          <SectionLabel>{group.label}</SectionLabel>
          {group.rows.map((row) => {
            const selected = selection?.kind === 'commit' && selection.sha === row.sha
            return (
              <PressRow
                key={row.sha}
                label={row.subject}
                detail={[row.author, clockTime(commitStamp(row))].filter(Boolean).join(', ')}
                lines={2}
                trailing={
                  <span {...(selected ? selectedCommitRowsText : commitRowsText)}>
                    {row.short_sha}
                  </span>
                }
                selected={selected}
                onPress={() => onSelect({ kind: 'commit', sha: row.sha })}
              />
            )
          })}
        </div>
      ))}
    </>
  )
}

function commitStatus({
  hasPrimary,
  synced,
  connected,
  fixture,
  loading,
  error,
  count,
}: {
  hasPrimary: boolean
  synced: boolean
  connected: boolean
  fixture: boolean
  loading: boolean
  error: string | null
  count: number
}): { text: string; tone: Tone } | null {
  if (count > 0) return error ? { text: error, tone: 'danger' } : null
  if (!hasPrimary) return { text: synced ? 'Repositories appear when a project has a checkout.' : 'Loading…', tone: 'muted' }
  if (!connected && !fixture) return { text: 'Connect to load remote history.', tone: 'muted' }
  if (error) return { text: error, tone: 'danger' }
  if (loading) return { text: 'Fetching the remote default branch…', tone: 'muted' }
  return { text: 'No published commits', tone: 'muted' }
}

export function CodeSelectionDetail({
  mode,
  selection,
  projectId,
  worktreeId,
  repoName,
  change,
  chatId,
  onOpenSession,
  onBack,
  topInset = 0,
}: {
  mode: CodeMode
  selection: Selection | null
  projectId: string | undefined
  worktreeId?: string
  repoName?: string
  change?: ChangedFile
  chatId?: string
  onOpenSession: (sessionId: string) => void
  onBack?: () => void
  topInset?: number
}) {
  const filePath = selection?.kind === 'file' ? selection.path : undefined
  const sha = selection?.kind === 'commit' ? selection.sha : undefined
  const source = useWorkspaceRead(filePath && projectId ? `file:${projectId}:${filePath}` : undefined, (client) =>
    filePath && projectId ? fetchWorkspaceSource(client, projectId, filePath) : Promise.resolve(''),
  )
  const diff = useCommitDiff(sha, projectId, IS_WEB)
  const files = diff.status === 'ready' ? diff.diff.files : []
  const title = detailTitle(selection, diff)
  const subtitle = detailSubtitle(selection, diff, change, repoName)
  const header = (
    <div {...codeDetailRow}>
      {onBack ? (
        <IconButton label="Back" testID="code-back" onPress={onBack}>
          <ArrowLeft size={18} color="color11" />
        </IconButton>
      ) : null}
      <div {...codeDetailColumn}>
        <span {...codeDetailText}>{title}</span>
        {subtitle ? <span {...codeDetailSubtitle}>{subtitle}</span> : null}
      </div>
      {chatId ? (
        <IconButton label="Open chat" onPress={() => onOpenSession(chatId)}>
          <MessageCircle size={16} color="color11" />
        </IconButton>
      ) : null}
    </div>
  )
  return (
    <div {...codeDetail} data-testid="code-detail">
      {!selection ? (
        <div {...emptyDetailFrame} style={topInset > 0 ? { paddingTop: topInset } : undefined}>
          <EmptyDetail mode={mode} />
        </div>
      ) : selection.kind === 'file' ? (
        <FileBody
          path={filePath ?? ''}
          source={source}
          topInset={topInset}
          header={header}
        />
      ) : selection.kind === 'commit' ? (
        <CommitBody
          sha={sha ?? ''}
          diff={diff}
          files={files}
          repoName={repoName}
          topInset={topInset}
          header={header}
        />
      ) : (
        <ChangeBody
          change={change}
          worktreeId={worktreeId}
          topInset={topInset}
          header={header}
        />
      )}
    </div>
  )
}

function detailTitle(selection: Selection | null, diff: DiffState) {
  if (!selection) return 'Code'
  if (selection.kind === 'file' || selection.kind === 'change') return baseName(selection.path)
  return diff.status === 'ready' ? diff.diff.subject : selection.sha.slice(0, 7)
}

function detailSubtitle(
  selection: Selection | null,
  diff: DiffState,
  change: ChangedFile | undefined,
  repoName: string | undefined,
) {
  if (selection?.kind === 'file') return selection.path
  if (selection?.kind === 'commit') {
    if (diff.status !== 'ready') return diff.status === 'loading' || diff.status === 'idle' ? 'Loading…' : ''
    const count = diff.diff.files.length
    return [diff.diff.sha.slice(0, 7), repoName, count === 1 ? '1 file' : `${count} files`].filter(Boolean).join(', ')
  }
  if (selection?.kind === 'change' && change) {
    const counts = [change.additions ? `+${change.additions}` : '', change.deletions ? `-${change.deletions}` : '']
      .filter(Boolean)
      .join(' ')
    const fullPath = change.path !== baseName(change.path) ? change.path : ''
    return [fullPath, repoName, change.status, counts].filter(Boolean).join(', ')
  }
  return ''
}

function EmptyDetail({ mode }: { mode: CodeMode }) {
  return (
    <div {...emptyDetailColumn}>
      <span {...emptyDetailText}>
        {mode === 'files' ? 'No file open' : 'No commit open'}
      </span>
      <span {...emptyDetailHint}>
        {mode === 'files' ? 'Pick a file from the list.' : 'Pick a commit to see what changed.'}
      </span>
    </div>
  )
}

function FileBody({ path, source, topInset = 0, header }: { path: string; source: Read<string>; topInset?: number; header?: ReactNode }) {
  const scheme = useShadowScheme()
  if (source.status === 'loading') return <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>{header}<StatusLine text="Loading…" /></div>
  if (source.status === 'error') return <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>{header}<StatusLine text={source.message} tone="danger" /></div>
  return (
    <div {...scrollY} data-testid="code-file">
      <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>
        {header}
        <UI.Code
          code={source.value}
          language={inferLanguageFromPath(path)}
          showLineNumbers
          theme={scheme}
          style={embeddedCodeFrame}
        />
      </div>
    </div>
  )
}

const COMMIT_LINES_PER_MOUNT = 400

function CommitBody({
  sha,
  diff,
  files,
  repoName,
  topInset = 0,
  header,
}: {
  sha: string
  diff: DiffState
  files: ChangedFile[]
  repoName: string | undefined
  topInset?: number
  header?: ReactNode
}) {
  // a large commit's files mount as the reader reaches them
  const shown = useMountAsScrolled(sha, files.length, COMMIT_LINES_PER_MOUNT, (index) => 4 + files[index]!.additions + files[index]!.deletions)
  if (diff.status === 'loading' || diff.status === 'idle') return <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>{header}<StatusLine text="Loading…" /></div>
  if (diff.status === 'error') return <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>{header}<StatusLine text={diff.message} tone="danger" /></div>
  return (
    <div {...scrollY} data-testid="code-commit" onScroll={shown.onScroll}>
      <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>
        {header}
        <div {...scrolledRows}>
          {files.length === 0 ? <EmptyDiff /> : null}
          {files.slice(0, shown.count).map((file, index) => (
            // the header's rule already separates the first file
            <div {...(index ? commitBodyColumn : column)} key={file.path}>
              <FileChangeHeader file={file} repoName={repoName} />
              {IS_WEB || file.diff.length ? (
                <DiffLines lines={file.diff} prefix={`${sha}:${file.path}:`} path={file.path} patch={file.patch} />
              ) : (
                <EmptyDiff />
              )}
            </div>
          ))}
        </div>
      </div>
    </div>
  )
}

function ChangeBody({ change, worktreeId, topInset = 0, header }: { change: ChangedFile | undefined; worktreeId?: string; topInset?: number; header?: ReactNode }) {
  const needsPatch = Boolean(change && !change.diff.length && !change.patch && worktreeId && change.status !== 'binary')
  const loadedChange = useWorkspaceRead<ChangedFile | null>(
    needsPatch ? `change:${worktreeId}:${change!.path}:${change!.status}:${change!.additions}:${change!.deletions}` : undefined,
    async (client) => {
      const diff = cloudConnectionMode() === 'edge'
        ? await fetchActiveCloudWorktreeJSON<ApiChangeSet>({
            worktreeID: worktreeId!,
            path: `/api/worktrees/${encodeURIComponent(worktreeId!)}/diff`,
            query: `?scope=working_tree&path=${encodeURIComponent(change!.path)}`,
          })
        : await client.worktreeDiff(worktreeId!, 'working_tree', undefined, { path: change!.path })
      return changeSetToFiles(diff)[0] ?? null
    },
  )
  if (!change) return <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>{header}<StatusLine text="That change is no longer in the working tree." /></div>
  if (needsPatch && loadedChange.status === 'loading') {
    return <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>{header}<StatusLine text="Loading…" /></div>
  }
  const effective = (needsPatch && loadedChange.status === 'ready' && loadedChange.value) || change
  return (
    <div {...scrollY} data-testid="code-change">
      <div style={topInset > 0 ? { paddingTop: topInset } : undefined}>
        {header}
        <div {...scrolledRows}>
          {effective.diff.length || effective.patch ? (
            <DiffLines lines={effective.diff} prefix={`${effective.path}:`} path={effective.path} patch={effective.patch} />
          ) : (
            <EmptyDiff reason={effective.status === 'binary' ? 'binary' : undefined} />
          )}
        </div>
      </div>
    </div>
  )
}

export function FileChangeHeader({ file, repoName, inset = true }: {
  file: ChangedFile
  repoName: string | undefined
  inset?: boolean
}) {
  return (
    <div {...fileChangeHeaderRow} style={inset ? undefined : { padding: 0 }}>
      <div {...fileChangeHeaderColumn}>
        <span {...fileChangeHeaderText}>
          {file.path}
        </span>
        <span {...codeDetailSubtitle}>
          {[repoName, file.status].filter(Boolean).join(', ')}
        </span>
      </div>
      <Delta additions={file.additions} deletions={file.deletions} />
    </div>
  )
}

export function DiffLines({
  lines,
  path,
  patch,
  unavailable,
  layout = 'auto',
}: {
  lines: DiffLine[]
  prefix: string
  path?: string
  patch?: string
  unavailable?: 'binary' | 'large'
  layout?: 'auto' | 'split' | 'stacked'
}) {
  const scheme = useShadowScheme()
  const wideForSplit = useWorkspaceWide(CODE_SPLIT_DIFF_MIN_WINDOW_WIDTH)
  const resolvedLayout = resolveCodeDiffLayout(layout, wideForSplit)
  const resolvedPatch = diffLinesToPatch(lines, patch)
  const diffChunks = resolvedPatch
    ? One.platform === 'web' ? [resolvedPatch] : splitPatchForNativeDiff(resolvedPatch)
    : null
  const language = path ? inferLanguageFromPath(path) : undefined
  if (unavailable || !diffChunks) return <EmptyDiff reason={unavailable} />
  return (
    <>
      {diffChunks.map((chunk, index) => (
        <UI.Diff
          key={index}
          patch={chunk}
          language={language}
          layout={resolvedLayout}
          showLineNumbers
          theme={scheme}
          style={embeddedCodeFrame}
        />
      ))}
    </>
  )
}

function EmptyDiff({ reason }: { reason?: 'binary' | 'large' } = {}) {
  return (
    <div {...emptyDiffColumn}>
      <span {...emptyDiffText}>
        {reason === 'binary' ? 'Binary file' : reason === 'large' ? 'Diff too large to display' : 'No text diff'}
      </span>
      {reason ? null : <span {...emptyDiffHint}>This file has no inline patch content.</span>}
    </div>
  )
}

const selectedPressRowLabel = style(pressRowLabel, {
  color: ink.label,
})
const selectedSingleLinePressRowLabel = style(singleLinePressRowLabel, {
  color: ink.label,
})
const selectedCodeDetailSubtitle = style(codeDetailSubtitle, {
  color: ink.secondary,
})

function PressRow({
  label,
  detail,
  icon,
  trailing,
  selected = false,
  onPress,
  lines = 1,
}: {
  label: string
  detail?: string
  icon?: ReactNode
  trailing?: ReactNode
  selected?: boolean
  onPress: () => void
  lines?: number
}) {
  return (
    <UI.Button
      {...(selected ? selectedRow : pressableRow)}
      data-code-row=""
      aria-label={detail ? `${label}, ${detail}` : label}
      aria-pressed={selected}
      onClick={onPress}
    >
      {icon}
      <div {...pressRowColumn}>
        <span
          {...(lines === 1
            ? (selected ? selectedSingleLinePressRowLabel : singleLinePressRowLabel)
            : (selected ? selectedPressRowLabel : pressRowLabel))}
          style={lines === 1 ? undefined : { WebkitLineClamp: lines }}
        >
          {label}
        </span>
        {detail ? (
          <span {...(selected ? selectedCodeDetailSubtitle : codeDetailSubtitle)}>
            {detail}
          </span>
        ) : null}
      </div>
      {trailing}
    </UI.Button>
  )
}

function IconButton({
  label,
  onPress,
  disabled,
  children,
  testID,
}: {
  label: string
  onPress: () => void
  disabled?: boolean
  children: ReactNode
  testID?: string
}) {
  return (
    <UI.Button
      {...(disabled ? disabledIconButton : iconButton)}
      aria-label={label}
      disabled={disabled}
      data-testid={testID}
      onClick={disabled ? undefined : onPress}
    >
      {children}
    </UI.Button>
  )
}

function SectionLabel({ children }: { children: string }) {
  return (
    <span {...sectionLabelText}>
      {children}
    </span>
  )
}

function StatusLine({ text, tone = 'muted' }: { text: string; tone?: Tone }) {
  return (
    <span
      {...statusLineText}
      style={{ color: tone === 'danger' ? 'var(--red10)' : 'var(--color10)' }}
    >
      {text}
    </span>
  )
}

export function Delta({ additions, deletions }: { additions: number; deletions: number }) {
  if (!additions && !deletions) return null
  return (
    <div {...deltaRow}>
      {additions > 0 ? (
        <span {...additionCount}>
          +{additions}
        </span>
      ) : null}
      {deletions > 0 ? (
        <span {...deletionCount}>
          -{deletions}
        </span>
      ) : null}
    </div>
  )
}

// how fast the default branch moves over the chosen window, paired with top agents.
function PaceCard({
  points,
  onOpenSession,
}: {
  points: readonly NonNullable<ApiWorktreeGitOverview['pace']>[number][]
  onOpenSession: (sessionId: string) => void
}) {
  const [window, setWindow] = useState<PaceWindow>('day')
  const [agentsShown, setAgentsShown] = useState(false)
  const now = nowMs()
  const pace = paceSummary(points, window, now)
  return (
    <div {...paceCardBox} data-testid="code-overview-card">
      <OverviewCard>
        <div {...paceHeaderRow}>
          <span {...paceQualityHeading}>
            {window === 'day' ? 'Commits in 24 hours' : 'Commits in the last hour'}
          </span>
          <Segmented
            accessibilityLabel="Pace window"
            options={PACE_WINDOWS}
            value={window}
            onChange={(value) => setWindow(value as PaceWindow)}
          />
        </div>
        <OverviewHeadline caption="" count={pace.commits} unit={pace.commits === 1 ? 'commit' : 'commits'} bins={pace.bins} />
        <OverviewStats>
          <OverviewStat value={String(pace.sessions)} label={pace.sessions === 1 ? 'Agent' : 'Agents'} />
          <OverviewStat value={pace.perHour >= 10 ? String(Math.round(pace.perHour)) : pace.perHour.toFixed(1)} label="Per hour" />
          <OverviewStat
            value={pace.busiest ? (window === 'day' ? hourLabel(pace.busiest.at) : clockTime(pace.busiest.at)) : '–'}
            label={window === 'day' ? 'Busiest hour' : 'Busiest'}
          />
        </OverviewStats>
        {pace.agents.length ? (
          <div {...paceSectionDivider}>
            <UI.Button
              {...paceAgentsToggle}
              aria-expanded={agentsShown}
              onClick={() => setAgentsShown((open) => !open)}
            >
              <span {...paceQualityHeading}>Most active</span>
              {agentsShown ? <ChevronUp size={14} color="color10" /> : <ChevronDown size={14} color="color10" />}
            </UI.Button>
            {agentsShown ? (
              <div {...column} style={{ gap: 6 }}>
                {pace.agents.slice(0, 5).map((agent) => (
                  <PaceAgentRow
                    key={agent.session}
                    session={agent.session}
                    commits={agent.commits}
                    total={pace.agents[0].commits}
                    onOpen={() => onOpenSession(agent.session)}
                  />
                ))}
              </div>
            ) : null}
          </div>
        ) : null}
      </OverviewCard>
    </div>
  )
}

function PaceAgentRow({
  session,
  commits,
  total,
  onOpen,
}: {
  session: string
  commits: number
  total: number
  onOpen: () => void
}) {
  const row = useSession(session).session
  const pct = total > 0 ? Math.max(4, Math.round((commits / total) * 100)) : 0
  return (
    <UI.Button
      {...paceAgentRow}
      aria-label={`${row?.slug ?? session}, ${commits} ${commits === 1 ? 'commit' : 'commits'}`}
      onClick={onOpen}
    >
      <div {...paceAgentHeader}>
        <span {...paceAgentName}>{row?.slug ?? session}</span>
        <span {...paceAgentCount}>{`${commits} ${commits === 1 ? 'commit' : 'commits'}`}</span>
      </div>
      <div {...paceAgentTrack}>
        <div {...paceAgentFill} style={{ width: `${pct}%` }} />
      </div>
    </UI.Button>
  )
}
