import { One } from 'one'
import { memo, startTransition, type ComponentProps, useCallback, useEffect, useImperativeHandle, useMemo, useState, type Ref } from 'react'
import { useSession } from '~/features/session/useSession'
import { useTasksByStatus } from '~/features/tasks/useTasks'
import { TeamMachineClient, type ApiHandoffFidelity, type ApiLaunchSpec, type ApiSpawnRequest } from '~/features/tm/api'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { encodeWhoFallbacks, maxCompactAt, newFallbackId, suggestedNextFallback, type WhoFallbackEntry } from '~/features/tm/launchWho'
import { randomID } from '~/features/tm/encryption/random'
import { chooseHandoff } from '~/interface/tm/handoffChoice'
import { startQuickHandoff, type PendingCheckout, type RunPendingLaunch } from '~/features/tm/pendingSessionLaunch'
import { pendingLaunchSessionRow, spawnDraftSeedForSession, useSpawnDraft, type SpawnDraft } from '~/features/tm/spawnDraft'
import { nextChildSlug } from '~/features/tm/spawnModel'
import { useTeamMachineCommands, useTeamMachineConnection, useTeamMachineOverviewRowData } from '~/features/tm/store'
import { useAgentCatalog } from '~/features/tm/useAgentCatalog'
import { createPendingWorktreeLaunch } from '~/features/tm/useTeamMachineActions'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { sessionModel } from '~/interface/tm/modelLogoData'
import { NewSessionDialog } from '~/interface/tm/NewSessionDialog'
import type { WorkspaceMenuItem } from '~/interface/tm/WorkspaceMenu'
import type { LaunchCheckout } from '~/features/launch/launchCheckout'
import { autoLaunchMachineId, defaultLaunchMachineId, machineLaunchNotice, machinePickerOptions } from '~/features/launch/machinePicker'
import { showFeedback } from '~/interface/platform/toastFeedback'
import { suggestedBranchName, type HandoffMode, type SiblingSheetMode, type SpawnTarget } from '~/interface/tm/mobile/overview/constants'
import { getLaunchRecipesPref, writeLaunchRecipePref, writeNewChatProjectPref } from '~/interface/tm/mobile/launchRecipePref'
import { useLatestRef, useStableCallback } from '~/interface/tm/useStableCallback'
import { useStableValue } from '~/interface/tm/mobile/useStableMenuActions'
import { useLaunchFields } from './useLaunchFields'
import { launchMicNote, useLaunchMic } from './useLaunchMic'
import { useLaunchWho } from './useLaunchWho'

const MAX_PICKER_TASKS = 80

export type LaunchSheetPortalHandle = {
  open: (request: LaunchSheetRequest) => void
  isOpen: () => boolean
}

// every choice the sheet held at submit, so a failed launch reopens it unchanged
export type LaunchFormSnapshot = {
  workspaceId?: string
  machineId?: string
  context: 'fresh' | ApiHandoffFidelity
  mode: HandoffMode
  name: string
  task?: string
  effortLevel?: string
  fallbacks: WhoFallbackEntry[]
  useSourceShell: boolean
  draft: SpawnDraft
  checkoutTreeId?: string
  checkoutBase?: string
  folder?: string
}

export type LaunchSheetRequest = {
  restore?: LaunchFormSnapshot
  mode: 'new' | SiblingSheetMode
  sourceSessionId?: string
  target?: SpawnTarget | null
  handoffMode?: HandoffMode
  prompt?: string
  title?: string
  checkout?: boolean
  // a new chat in this folder; empty asks for one
  folder?: string
  // the provider the sheet opens on
  agent?: string
}

type LaunchSheetProps = {
  open: boolean
  requestKey: number | LaunchSheetRequest
  request: LaunchSheetRequest
  workspaces: WorkspaceMenuItem[]
  targets: SpawnTarget[]
  onOpenChange: (open: boolean) => void
  onOpenLaunched: (row: SessionRow, launch: RunPendingLaunch, retry: LaunchSheetRequest, checkout?: PendingCheckout) => void
  onStopSource?: (commands: ReturnType<typeof useTeamMachineCommands>, id: string, rows: readonly SessionRow[]) => void
}

export const LaunchSheetPortal = memo(function LaunchSheetPortal({
  ref,
  workspaces,
  targets,
  onOpenLaunched,
  onStopSource,
}: {
  ref?: Ref<LaunchSheetPortalHandle>
  workspaces: WorkspaceMenuItem[]
  targets: SpawnTarget[]
  onOpenLaunched: LaunchSheetProps['onOpenLaunched']
  onStopSource?: (commands: ReturnType<typeof useTeamMachineCommands>, id: string, rows: readonly SessionRow[]) => void
}) {
  const [open, setOpen] = useState(false)
  const [request, setRequest] = useState<LaunchSheetRequest>()
  const openRef = useLatestRef(open)

  useImperativeHandle(
    ref,
    () => ({
      open(next: LaunchSheetRequest) {
        startTransition(() => {
          setRequest(next)
          setOpen(true)
        })
      },
      isOpen() {
        return openRef.current
      },
    }),
    [openRef],
  )

  if (!request) return null
  return (
    <LaunchSheetHost
      open={open}
      requestKey={request}
      request={request}
      workspaces={workspaces}
      targets={targets}
      onOpenChange={setOpen}
      onOpenLaunched={onOpenLaunched}
      onStopSource={onStopSource}
    />
  )
})

export const LaunchSheetHost = memo(function LaunchSheetHost(props: LaunchSheetProps) {
  const [mounted, setMounted] = useState(props.open)
  if (props.open && !mounted) setMounted(true)
  const onClosed = useCallback(() => setMounted(false), [])
  if (!mounted) return null
  return <LaunchSheetContent {...props} onClosed={onClosed} />
})

const LaunchSheetContent = memo(function LaunchSheetContent({ onClosed, ...props }: LaunchSheetProps & { onClosed: () => void }) {
  return <NewSessionDialog open={props.open} onOpenChange={props.onOpenChange} onClosed={onClosed} {...useLaunchForm(props)} />
})

type LaunchFormFields = Omit<ComponentProps<typeof NewSessionDialog>, 'open' | 'onOpenChange' | 'onClosed'>

// the launch form's state and its create action: the launch sheet draws it as a
// dialog, the desktop new chat inline in its composer
export function useLaunchForm({
  open,
  requestKey,
  request,
  workspaces,
  targets,
  onOpenChange,
  onOpenLaunched,
  onStopSource,
}: LaunchSheetProps) {
  const commands = useTeamMachineCommands()
  const { projectRows, worktreeRows, machineRows, sessionRows } = useTeamMachineOverviewRowData()
  const sessionRowsRef = useLatestRef(sessionRows)
  // defer the open-tasks query past the sheet presentation frame so SwiftUI's
  // task picker never mounts hundreds of menu items during the slide-up animation.
  const [tasksReady, setTasksReady] = useState(false)
  useEffect(() => {
    if (!open) {
      setTasksReady(false)
      return
    }
    const raf = requestAnimationFrame(() => {
      startTransition(() => setTasksReady(true))
    })
    return () => cancelAnimationFrame(raf)
  }, [open])
  const { rows: taskRows } = useTasksByStatus(tasksReady ? 'open' : undefined)
  const source = useSession(request.sourceSessionId).session
  const sourceWorkspace = source
    ? projectRows.find((project) => project.project_id === source.project_id)?.name ?? source.cwd
    : undefined
  const defaultContext = request.mode === 'handoff' ? 'summary' : 'fresh'
  const defaultMode = request.mode === 'handoff' ? request.handoffMode ?? 'replace' : 'additional'
  const [applied, setApplied] = useState(requestKey)
  const restore = request.restore
  const [workspaceId, setWorkspaceId] = useState(restore?.workspaceId)
  const [machineId, setMachineId] = useState(restore?.machineId)
  const [autoMachineId, setAutoMachineId] = useState<string>()
  const [context, setContext] = useState(restore?.context ?? defaultContext)
  const [mode, setMode] = useState(restore?.mode ?? defaultMode)
  const [name, setName] = useState(restore?.name ?? '')
  const [task, setTask] = useState(restore?.task)
  const [effortLevel, setEffortLevel] = useState(restore?.effortLevel)
  const [fallbacks, setFallbacks] = useState(restore?.fallbacks ?? [])
  const [useSourceShell, setUseSourceShell] = useState(restore?.useSourceShell ?? true)
  const [checkoutTreeId, setCheckoutTreeId] = useState(restore?.checkoutTreeId)
  const [checkoutBase, setCheckoutBase] = useState(restore?.checkoutBase)
  const initialFolder = restore?.folder ?? request.folder
  const [chosenFolder, setFolder] = useState(initialFolder)
  // with no workspace to start in, a new chat starts in this machine's home folder
  const folder = chosenFolder ?? (request.mode === 'new' && workspaces.length === 0 && !source ? '~' : undefined)
  if (applied !== requestKey) {
    setApplied(requestKey)
    setWorkspaceId(restore?.workspaceId)
    setMachineId(restore?.machineId)
    setAutoMachineId(undefined)
    setContext(restore?.context ?? defaultContext)
    setMode(restore?.mode ?? defaultMode)
    setName(restore?.name ?? '')
    setTask(restore?.task)
    setEffortLevel(restore?.effortLevel)
    setFallbacks(restore?.fallbacks ?? [])
    setUseSourceShell(restore?.useSourceShell ?? true)
    setCheckoutTreeId(restore?.checkoutTreeId)
    setCheckoutBase(restore?.checkoutBase)
    setFolder(initialFolder)
  }

  const sourceWorkspaceId = 'source-workspace'
  const inFolder = folder !== undefined
  const workspaceSource = inFolder ? undefined : source
  const selectedWorkspaceId = inFolder ? undefined
    : workspaceId ?? request.target?.groupKey ?? (source ? sourceWorkspaceId : undefined)
  const baseTarget = inFolder || workspaceId === sourceWorkspaceId ? undefined
    : (workspaceId ? targets.find((candidate) => candidate.groupKey === workspaceId) : request.target) ?? undefined
  const baseProjectId = baseTarget?.projectId ?? workspaceSource?.project_id ?? undefined
  const baseTreeId = baseTarget?.treeId ?? (!baseTarget ? workspaceSource?.worktree_id ?? undefined : undefined)
  const selfMachineId = machineRows.find((row) => row.role === 'self')?.machine_id
  const baseMachineId = worktreeRows.find((row) => row.worktree_id === baseTreeId)?.machine_id
    ?? projectRows.find((row) => row.project_id === baseProjectId)?.machine_id
    ?? workspaceSource?.machine_id
    ?? selfMachineId
  const currentMachineId = inFolder ? selfMachineId
    : machineId ?? workspaceSource?.machine_id ?? (request.checkout && !baseProjectId ? baseMachineId : undefined)
  const machineOptions = useStableValue(useMemo(
    () => machinePickerOptions(baseProjectId, projectRows, worktreeRows, machineRows, sessionRows, currentMachineId),
    [baseProjectId, projectRows, worktreeRows, machineRows, sessionRows, currentMachineId],
  ))
  // a new chat in a project's main checkout can start on any machine; a named worktree or a source chat stays put.
  const baseTree = worktreeRows.find((row) => row.worktree_id === baseTreeId)
  const placed = request.mode === 'new' && !!baseTarget && baseTree?.kind === 'primary' && !checkoutTreeId
  const autoId = placed
    ? autoLaunchMachineId(machineOptions, baseMachineId, autoMachineId)
    : defaultLaunchMachineId(machineOptions, baseMachineId)
  if (placed && autoId !== autoMachineId) setAutoMachineId(autoId)
  const selectedMachineId = inFolder ? selfMachineId : machineId ?? autoId
  const selectedMachine = machineOptions.find((machine) => machine.id === selectedMachineId)
  const noticeMachine = selectedMachine ?? (!selectedMachineId
    ? machineOptions.find((machine) => machine.id === baseMachineId)
    : undefined)
  const notice = machineLaunchNotice(noticeMachine) ?? (machineId && !selectedMachine
    ? { status: 'deny' as const, reason: 'Machine is unavailable' }
    : undefined)
  const machineNotice = notice && { ...notice, label: noticeMachine?.label }
  const remappedMachine = !!selectedMachineId && selectedMachineId !== baseMachineId
  const projectId = remappedMachine ? selectedMachine?.projectId : baseProjectId
  const defaultTreeId = remappedMachine ? selectedMachine?.treeId : baseTreeId
  const treeId = folder !== undefined ? undefined : checkoutTreeId ?? defaultTreeId
  const workspaceName = baseTarget?.projectName ?? baseTarget?.groupLabel ?? sourceWorkspace
  const tree = worktreeRows.find((row) => row.worktree_id === treeId)
  const defaultTree = request.checkout ? worktreeRows.find((row) => row.worktree_id === defaultTreeId) : undefined
  const onSourceWorkspace = !baseTarget && !remappedMachine && !!workspaceSource
  const cwd = folder?.trim() ?? (onSourceWorkspace ? workspaceSource.cwd : tree?.path)
  const sourcePrimary = source?.worktree_id && targets.find((target) => target.treeId === source.worktree_id)
  const workspaceOptions = sourceWorkspace && !sourcePrimary
    ? [{
        id: sourceWorkspaceId,
        title: [sourceWorkspace, worktreeRows.find((row) => row.worktree_id === source?.worktree_id)?.branch].filter(Boolean).join(', '),
      }, ...workspaces]
    : workspaces
  const catalogProjectId = projectRows.some((row) => row.project_id === projectId) ? projectId : undefined
  const catalog = useAgentCatalog(selectedMachineId, catalogProjectId)
  const seed = useMemo(
    () => request.mode === 'child' || request.mode === 'handoff' ? spawnDraftSeedForSession(source)
      : request.agent ? { provider: request.agent } : undefined,
    [request.mode, request.agent, source],
  )
  const spawn = useSpawnDraft(catalog.catalog, open, seed, getLaunchRecipesPref(), restore?.draft)
  const sourceShell = seed && onSourceWorkspace && useSourceShell
    ? spawn.executionTargets.find((target) => target.id === source?.execution_target)?.id
    : undefined
  const who = fallbacks.length > 1 ? encodeWhoFallbacks(fallbacks, catalog.catalog) : []
  const fallbackEffortLevel = fallbacks.length > 1 && fallbacks[0]?.kind === 'group'
    ? fallbacks[0].effort
    : undefined
  const executionTarget = spawn.executionTarget ?? sourceShell
  const treesAnywhere = !!request.checkout && cloudConnectionMode() === 'edge'
  const canCreateTree = !!projectId && !!selectedMachine && !selectedMachine.disabled
    && (selectedMachine.isSelf || treesAnywhere || (machineId === undefined && baseMachineId === selfMachineId))
  const checkoutTrees = request.checkout ? worktreeRows.filter((row) => row.project_id === projectId
    && row.machine_id === selectedMachineId && !row.worktree_deleted && !row.hidden
    && row.kind !== 'plain' && row.worktree_id !== defaultTreeId) : []
  const taskOptions = useMemo(() => {
    const matching = taskRows.filter(
      (row) => row.status === 'open' && !row.claimed_by && (!row.project || row.project === projectId || row.project === workspaceName),
    )
    const limited = matching.length > MAX_PICKER_TASKS ? matching.slice(0, MAX_PICKER_TASKS) : matching
    if (task && !limited.some((row) => row.id === task)) {
      const selectedRow = matching.find((row) => row.id === task)
      if (selectedRow) limited.push(selectedRow)
    }
    return limited.map((row) => ({ id: row.id, label: row.title }))
  }, [projectId, task, taskRows, workspaceName])
  const runnerCompaction = spawn.runner?.compaction
  const configuredCompactAt = spawn.runner?.compact_at ?? runnerCompaction?.compact_at
  const modelCompactAt = spawn.runner?.options.model?.values.find((choice) => choice.value === spawn.profile.model)?.compact_at
  const compactAt = configuredCompactAt == null ? modelCompactAt
    : modelCompactAt == null ? configuredCompactAt : Math.min(configuredCompactAt, modelCompactAt)
  const compactLimit = maxCompactAt(spawn.runner)
  const compactWindow = compactAt == null || compactLimit == null ? undefined
    : { max_compact_at: compactLimit, compact_at: compactAt }

  // returns why the launch was refused, so an inline composer keeps its draft
  const create = useStableCallback((message?: string): string | undefined => {
    const refuse = (reason: string) => {
      spawn.setError(reason)
      return reason
    }
    const prompt = message || request.prompt
    if (spawn.spawning) return 'Starting…'
    if (machineNotice?.status === 'deny') return refuse(machineNotice.reason)
    if (request.sourceSessionId && !source) {
      return refuse('The source chat is unavailable.')
    }
    if (catalog.error || catalog.loading) {
      return refuse(catalog.error || 'Loading launch catalog…')
    }
    const replacing = mode === 'replace' && !!source
    const parentId = request.mode === 'child' ? source?.id
      : request.mode === 'new' ? undefined : source?.parent_id ?? undefined
    const sourceSlug = source?.slug || source?.id
    const typedName = replacing ? '' : name.trim()
    const slug = !typedName && request.mode === 'child' && sourceSlug && !replacing
      ? nextChildSlug(sourceSlug, sessionRowsRef.current.flatMap((row) => row.slug ? [row.slug] : []))
      : !typedName && context !== 'fresh' && sourceSlug && !replacing
        ? sourceSlug.endsWith('-handoff') ? `${sourceSlug}-2` : `${sourceSlug}-handoff`
        : undefined
    const baseIntent: ApiLaunchSpec | undefined = who.length ? {
      who,
      accountStrategy: 'round_robin',
      ...(spawn.agentProfile ? { agent: spawn.agentProfile } : null),
    } : replacing ? spawn.replacementIntent : spawn.intent
    if (!baseIntent) {
      return refuse('Choose who will run this chat.')
    }
    const branch = spawn.branch.trim()
    if (spawn.createTree && (!canCreateTree || !branch)) {
      return refuse(!branch ? 'Enter a branch name.' : 'New worktrees are unavailable here.')
    }
    if (folder !== undefined && (!selectedMachine?.isSelf || (cwd !== '~' && !cwd?.startsWith('/')))) {
      return refuse('Choose a folder on this machine.')
    }
    if (!onSourceWorkspace && !treeId && !spawn.createTree && folder === undefined) {
      return refuse('Choose a workspace.')
    }

    const { group, runner, options, ...launchChoices } = baseIntent
    const runnerOptions = { ...options }
    const effectiveEffortLevel = who.length ? fallbackEffortLevel : effortLevel
    if (effectiveEffortLevel) delete runnerOptions.effort
    const chosen = launchChoices.who ?? (group ? [`group:${group}`] : runner ? [`model:${runner}`] : undefined)
    const intent: ApiSpawnRequest = {
      ...launchChoices,
      who: chosen,
      options: runnerOptions,
      slug,
      chatName: !slug && !replacing ? typedName || request.title?.trim() : undefined,
      task,
      effortLevel: effectiveEffortLevel,
      executionTarget: replacing && !spawn.executionTarget && sourceShell ? undefined : executionTarget ?? 'local',
      parentId,
      compactAt: spawn.compactAt,
    }
    const createTree = spawn.createTree && projectId
      ? { projectId, branch, path: spawn.path, base: checkoutBase }
      : undefined
    const moved = replacing && selectedMachineId && selectedMachineId !== source.machine_id ? selectedMachineId : undefined
    const title = typedName || request.title || (context !== 'fresh' && source ? `Handoff from ${source.slug || source.id}` : 'New chat')
    const promptOverride = context === 'fresh' ? prompt || undefined : undefined
    const placeholder = pendingLaunchSessionRow(spawn, {
      title, machineId: selectedMachineId, projectId, treeId: createTree ? undefined : treeId,
      cwd: createTree?.path || (createTree ? undefined : cwd), parentId,
    })
    const plan = !replacing && (createTree || treeId)
      ? { treeId, createTree, intent, promptOverride, prepare: request.checkout }
      : undefined
    const inTree = plan && createPendingWorktreeLaunch({ commands, ...plan })
    const replacement = async (requestId: string) => {
      const tree = createTree
        ? await commands.createLaunchWorktree({ ...createTree, requestId: `${requestId}-worktree` })
        : undefined
      return { ...intent, requestId, cwd: tree?.path ?? (moved || cwd !== source?.cwd ? cwd : undefined), inPlace: true }
    }
    const launch: RunPendingLaunch = async (requestId, progress) => {
      const choices = { ...intent, requestId }
      if (replacing) {
        const destination = await replacement(requestId)
        if (context === 'fresh') {
          return (await commands.respawnSession(source, {
            ...destination,
            resume: false,
            targetMachine: moved,
            promptOverride: prompt,
          })).new_id
        }
        return (await commands.handoffReplaceSession(source, destination, context, prompt ?? '', moved)).sessionId
      }

      const handoffPrompt = source && context !== 'fresh'
        ? await commands.fetchHandoffPrompt(source, context, prompt)
        : undefined
      const initialPrompt = handoffPrompt ?? promptOverride ?? ''
      const sessionId = inTree
        ? await inTree(progress, request.checkout ? requestId : undefined)
        : folder !== undefined
          ? await commands.spawnSiblingSession(placeholder, choices, initialPrompt)
        : request.mode === 'child'
          ? await commands.spawnChildSession(source!, { ...choices, promptOverride: initialPrompt || undefined })
          : await commands.spawnSiblingSession(source!, choices, initialPrompt)
      if (handoffPrompt && source) {
        if (inTree) await commands.sendMessageToSession(sessionId, handoffPrompt)
        const sourceSlug = source.slug || source.id
        if (onStopSource) showFeedback(`Close ${sourceSlug}?`, {
          durationMs: 6000,
          action: { label: 'Close', onPress: () => onStopSource(commands, source.id, sessionRowsRef.current) },
        })
      }
      return sessionId
    }
    if (request.mode === 'new' && selectedWorkspaceId) writeNewChatProjectPref(selectedWorkspaceId)
    if (replacing) {
      const fromLabel = sessionModel(source)
      const toLabel = spawn.profile.model ? sessionModel({ model: spawn.profile.model }) : spawn.runner?.presentation.label
      const now = () => startQuickHandoff(source.id, launch, {
        fromLabel: fromLabel === 'Other' ? undefined : fromLabel,
        toLabel: toLabel === 'Other' ? undefined : toLabel,
        fromHarness: source.harness ?? undefined,
        toHarness: spawn.runner?.adapter,
      })
      if (context === 'fresh') {
        onOpenChange(false)
        now()
        return
      }
      const effort = effectiveEffortLevel ?? runnerOptions.effort
      chooseHandoff(source, commands, {
        now,
        held: async () => ({
          ...await replacement(randomID()),
          resume: false,
          handoff: prompt || undefined,
          targetMachine: moved,
          atTurnEnd: context,
        }),
        flags: [
          // a runner alone starts its default model, so name the one that was picked
          chosen?.length && `--who ${(runner && !group && !launchChoices.who ? [`model:${runnerOptions.model ?? spawn.profile.model ?? runner}`] : chosen).join(',')}`,
          effort && `${effectiveEffortLevel ? '--effort-level' : '--effort'} ${effort}`,
          intent.account && `--account ${intent.account}`,
          moved && `--machine ${moved}`,
        ].filter(Boolean).join(' '),
        note: prompt,
      }, () => onOpenChange(false))
    } else {
      onOpenChange(false)
      onOpenLaunched(placeholder, launch, {
        ...request,
        prompt,
        restore: { workspaceId, machineId, context, mode, name, task, effortLevel, fallbacks, useSourceShell, draft: spawn.draft, checkoutTreeId, checkoutBase, folder },
      }, request.checkout ? {
        machine: selectedMachine?.label,
        branch: createTree ? branch : tree?.branch ?? undefined,
        base: createTree ? checkoutBase ?? 'HEAD' : undefined,
        prompt: promptOverride ?? '',
        plan,
        stage: createTree ? 'creating' : 'starting',
      } : undefined)
    }
  })

  // a new worktree branches from a ref of the checkout it starts from
  const { connection } = useTeamMachineConnection()
  const refsTreeId = request.checkout && spawn.createTree ? defaultTree?.worktree_id : undefined
  const [refs, setRefs] = useState<{ id: string; refs: string[]; error?: string }>()
  useEffect(() => {
    if (!refsTreeId || connection.status !== 'live') return
    const controller = new AbortController()
    new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin })
      .worktreeReview(refsTreeId, { signal: controller.signal })
      .then((review) => {
        if (!controller.signal.aborted) setRefs({ id: refsTreeId, refs: review.refs })
      })
      .catch((err: unknown) => {
        if (!controller.signal.aborted) setRefs({ id: refsTreeId, refs: [], error: err instanceof Error ? err.message : String(err) })
      })
    return () => controller.abort()
  }, [refsTreeId, connection.status, connection.url, connection.token, connection.pin])
  const base = checkoutBase ?? 'HEAD'
  const shownRefs = refs?.id === refsTreeId ? refs : undefined

  const isNewChat = request.mode === 'new' || request.mode === 'new-chat'
  const hasSource = !isNewChat && !!source
  const isChild = request.mode === 'child'
  const resetCheckout = () => {
    setCheckoutTreeId(undefined)
    setCheckoutBase(undefined)
    setFolder(undefined)
    spawn.setCreateTree(false)
  }
  const checkout: LaunchCheckout = {
    tree,
    defaultTree,
    trees: checkoutTrees,
    base,
    bases: [...new Set([base, 'HEAD', ...(shownRefs?.refs ?? [])])],
    basesError: shownRefs?.error,
    folder,
    useCurrent: resetCheckout,
    useExisting: (id: string) => {
      resetCheckout()
      setCheckoutTreeId(id)
    },
    useFolder: (path: string) => {
      resetCheckout()
      setFolder(path)
    },
    onBaseChange: setCheckoutBase,
  }
  const onMachineChange = (id: string | undefined) => {
    const machine = machineOptions.find((item) => item.id === id)
    if (id && (!machine || machine.disabled)) return
    void One.Haptics.selection()
    setMachineId(id)
    spawn.setError('')
    if (request.checkout) resetCheckout()
    else if (machine && !machine.isSelf) spawn.setCreateTree(false)
  }
  const onCreateTreeChange = (next: boolean) => {
    // only this machine can make the worktree, so Auto settles on it
    if (next && !selectedMachine?.isSelf && !treesAnywhere) setMachineId(selfMachineId)
    spawn.setCreateTree(next)
    if (next && !spawn.branch.trim()) spawn.setBranch(suggestedBranchName(workspaceName || 'chat'))
  }
  const inFallbackMode = fallbacks.length > 1
  const { agent, model, effort } = spawn.profile
  const whoState = useLaunchWho({
    open,
    resetKey: selectedMachineId ?? 'default',
    agent,
    targets: spawn.launchTargets,
    selectedId: spawn.selectedLaunchTargetId,
    preset: hasSource || !!request.agent,
    inFallbackMode,
    onTarget: spawn.setLaunchTarget,
  })
  const { choices, choose } = useLaunchFields({
    who: whoState,
    catalog: catalog.catalog,
    agent,
    model,
    effort,
    effortLevel,
    harness: spawn.profile.harness,
    serviceTier: spawn.profile.serviceTier,
    speedOptions: spawn.speedOptions,
    approval: spawn.profile.approval,
    approvalOptions: spawn.approvalOptions,
    compactAt: spawn.compactAt,
    compactWindow,
    inFallbackMode,
    profiles: spawn.profiles,
    profileId: spawn.agentProfile,
    workspaces: workspaceOptions,
    workspaceId: selectedWorkspaceId === sourceWorkspaceId && sourcePrimary ? sourcePrimary.groupKey : selectedWorkspaceId,
    offerNoProject: !isChild && context === 'fresh',
    machines: machineOptions,
    machineId: selectedMachineId,
    autoMachine: machineId === undefined,
    shellLabel: spawn.executionLocalLabel,
    shells: spawn.executionTargets,
    shellId: executionTarget,
    checkout,
    createTree: spawn.createTree,
    canCreateTree,
    task,
    tasks: taskOptions,
    onWorkspace: (id) => {
      setWorkspaceId(id)
      setMachineId(undefined)
      setTask(undefined)
      resetCheckout()
    },
    onMachine: onMachineChange,
    onShell: (id) => {
      // a shell binds its whole tree, so a remote shell gets a tree of its own
      if (id && canCreateTree) onCreateTreeChange(true)
      setUseSourceShell(false)
      spawn.setExecutionTarget(id)
    },
    onProfile: spawn.setAgentProfile,
    onModel: (next, provider) => {
      if (provider !== agent) spawn.setAgent(provider)
      spawn.patchProfile({ agent: provider, model: next })
      writeLaunchRecipePref(provider, { model: next })
    },
    onEffort: (next) => {
      spawn.patchProfile({ effort: next })
      writeLaunchRecipePref(agent, { effort: next })
    },
    onEffortLevel: setEffortLevel,
    onHarness: (harness) => spawn.patchProfile({ harness }),
    onSpeed: (serviceTier) => spawn.patchProfile({ serviceTier }),
    onApproval: (approval) => spawn.patchProfile({ approval }),
    onCompactAt: spawn.setCompactAt,
    onCreateTree: onCreateTreeChange,
    onTask: setTask,
  })
  const mic = useLaunchMic({ enabled: open && !!catalog.catalog.decision_model, choices, choose, loading: catalog.loading })
  return {
    catalog: catalog.catalog,
    choices,
    choose,
    mic,
    micNote: launchMicNote(mic, choices),
    whoMode: whoState.mode,
    onWhoModeChange: whoState.setMode,
    onProviderChange: whoState.pickProvider,
    profilesError: catalog.error || (catalog.loading ? 'Loading launch catalog…' : undefined),
    machines: machineOptions,
    machineNotice,
    selectedMachineId,
    autoMachine: machineId === undefined,
    onMachineChange,
    createTree: spawn.createTree,
    canCreateTree,
    branch: spawn.branch,
    path: spawn.path,
    onCreateTreeChange,
    onBranchChange: spawn.setBranch,
    onPathChange: spawn.setPath,
    handoffMode: mode,
    onHandoffModeChange: setMode,
    launchContext: context,
    onLaunchContextChange: setContext,
    hasSource,
    sourceSlug: !isNewChat ? (source?.slug || source?.id) : undefined,
    child: isChild,
    name,
    onNameChange: mode === 'replace' && !!source ? undefined : setName,
    fallbacks,
    onAddFallback: () => {
      if (inFallbackMode) return setFallbacks([...fallbacks, suggestedNextFallback(fallbacks, catalog.catalog)])
      const first: WhoFallbackEntry = whoState.mode === 'group' && whoState.group
        ? { id: newFallbackId(), kind: 'group', groupId: whoState.group.agent, effort: effortLevel ?? 'standard' }
        : { id: newFallbackId(), kind: 'model', providerId: agent || whoState.providers[0]?.agent || 'claude', modelId: model, effort }
      setFallbacks([first, suggestedNextFallback([first], catalog.catalog)])
    },
    onFallbacksChange: (next) => {
      if (next.length > 1) return setFallbacks(next)
      // the last entry left becomes the plain choice again
      const [only] = next
      if (only?.kind === 'group') {
        whoState.pickGroup(only.groupId)
        setEffortLevel(only.effort)
      } else if (only) {
        whoState.leaveGroup()
        whoState.routeSmart()
        if (only.providerId !== agent) spawn.setAgent(only.providerId)
        spawn.patchProfile({ agent: only.providerId, model: only.modelId, effort: only.effort })
        writeLaunchRecipePref(only.providerId, { model: only.modelId, ...(only.effort ? { effort: only.effort } : null) })
      }
      setFallbacks([])
    },
    creating: spawn.spawning,
    error: spawn.error,
    onCreate: create,
    checkout,
  } satisfies LaunchFormFields
}
