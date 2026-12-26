import { style, useGlobalSearchParams, useIsFocused, useRouter, useScreen } from 'one'
import * as UI from 'one/ui'
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { startPendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { effortOptionsForAgent, modelOptionsForAgent } from '~/features/tm/spawnModel'
import { useTeamMachineCommands, useTeamMachineConnected, useTeamMachineConnection, useTeamMachineOnboardingSyncLoaded, useTeamMachineOverviewRowData } from '~/features/tm/store'
import { connectionScopeWarning } from '~/features/tm/connectionProfile'
import { ArrowLeft, ChevronDown, Folder, GitBranch, Monitor } from '~/interface/icons/lucide'
import { column, fill, row, textSize } from '~/interface/layout'
import { ComposerFrame, composerColumn } from '../../Composer'
import { ComposerSurface } from '../../ComposerChrome'
import { toolbarPill, toolbarStaticPill, toolbarValue } from '../../composerToolbar'
import { LaunchSignIn } from '../../LaunchSignIn'
import { LaunchWhoPicker } from '../../LaunchWhoPicker'
import { useNewChatProjectPref } from '../../mobile/launchRecipePref'
import { checkoutChoices, checkoutSelection, chooseCheckout, shortRef } from '~/features/launch/launchCheckout'
import { useLaunchForm, type LaunchSheetRequest } from '~/screens/launch/LaunchSheetHost'
import { machineLaunchNotice } from '~/features/launch/machinePicker'
import { MachineAdmissionNotice } from '../../mobile/MachineStatusIndicators'
import { useSpawnMenuItemsForRows } from '../../mobile/useSpawnMenuItems'
import { confirmSessionSpeed } from '../../SessionSpeedMark'
import { COMPOSER_GLYPH, COMPOSER_GLYPH_STROKE, NEW_CHAT_INSET } from '../../style'
import { useComposer } from '../../useComposer'
import { WorkspaceMenu, type WorkspaceMenuItem } from '../../WorkspaceMenu'
import { FolderBrowser } from '../../FolderBrowser'
import { displayFolderPath, useMachineHome } from '../../folderBrowserState'
import { SidebarControls } from '../SidebarControls'
import { useWorkspaceSectionLink } from '../WorkspaceRoutes'
import { WorkspaceContent } from '../WorkspaceSurface'
import { chatHref, NEW_CHAT_DRAFT } from './chatUrl'
import { completeOnboarding, folderLabel, HOME_FOLDER, isOnboardingReady, ONBOARDING_COPY, readyProviderIds, useOnboarding, type OnboardingStepId } from '~/features/onboarding/onboardingModel'
import { useSelfLocalStatus } from '~/features/onboarding/useSelfLocalStatus'
import { usePendingLocalDaemonStartup } from '~/features/tm/localDaemonStartup'
import { AgentsStep, DaemonStartupStep, FolderStep, PhoneStep } from '~/screens/onboarding/OnboardingSteps'

const pane = style(column, fill, { position: 'relative', minHeight: 0, overflowY: 'auto', alignItems: 'center', justifyContent: 'center' })
const corner = style(row, { position: 'absolute', left: 16, top: 0, height: 52, alignItems: 'center', gap: 'var(--c-space-2)' })
const stack = style(composerColumn, { alignSelf: undefined, gap: 'var(--c-space-3)', marginTop: '-12vh' })
const admission = style(column, {
  paddingInline: NEW_CHAT_INSET,
  paddingBottom: 'var(--c-space-2)',
})

const noop = () => {}

// a new chat is an empty chat: the composer, centered, with the launch choices in
// its controls. sending launches the chat on the last project and model used.
export function NewChatPane() {
  const router = useRouter()
  const focused = useIsFocused()
  const { chooseFolder } = useGlobalSearchParams<{ chooseFolder?: string }>()
  const { collapsed, columnVisibility, toggleSidebar } = useScreen().split!
  const selectSection = useWorkspaceSectionLink()
  const rows = useTeamMachineOverviewRowData()
  const { connection } = useTeamMachineConnection()
  const commands = useTeamMachineCommands()
  const { machine: selfMachine, localStatus } = useSelfLocalStatus()
  const { spawnTargets, newChatMenuItems } = useSpawnMenuItemsForRows(rows)
  const lastProject = useNewChatProjectPref()
  const target = spawnTargets.find((candidate) => candidate.treeId && candidate.groupKey === lastProject)
    ?? spawnTargets.find((candidate) => candidate.treeId)
    ?? null
  const request = useMemo<LaunchSheetRequest>(() => ({
    mode: 'new', target, checkout: true, folder: chooseFolder === '1' ? '' : undefined,
  }), [target, chooseFolder])
  const form = useLaunchForm({
    open: true,
    requestKey: chooseFolder === '1' ? 1 : 0,
    request,
    targets: spawnTargets,
    workspaces: newChatMenuItems,
    onOpenChange: noop,
    onOpenLaunched: async (row, launch, _retry, checkout) => {
      void router.replace(chatHref(await startPendingSessionLaunch(row, launch, checkout)), { scroll: false })
    },
  })
  const composer = useComposer({
    draftId: NEW_CHAT_DRAFT,
    connected: connection.status === 'live',
    connectionStatus: connection.status,
    onSubmit: (_draft, text) => {
      const refused = form.onCreate(text)
      if (refused) throw new Error(refused)
      completeOnboarding()
    },
    onTranscribeVoice: commands.transcribeVoice,
  })
  const providers = form.launchTargets
    .filter((option) => option.kind === 'agent' && !option.customAgent)
    .map((option) => ({ id: option.agent, label: option.label, models: modelOptionsForAgent(form.catalog, option.agent) }))
  const machines = form.machines
  const project = form.workspaces.find((item) => item.id === form.workspaceId)
  const machine = machines.find((item) => item.id === form.selectedMachineId)
  // a chosen folder runs on this machine, so the browser lists its folders
  const selfMachineId = machines.find((item) => item.isSelf)?.id
  const home = useMachineHome(selfMachineId)
  const launchBlocked = form.machineNotice?.status === 'deny'
  const error = composer.error || form.error || form.profilesError || (form.createTree ? form.checkout.basesError : undefined)
  const { checkout } = form
  const checkoutChoice = checkoutSelection(form)
  const [editingFolder, setEditingFolder] = useState(chooseFolder === '1')
  useEffect(() => {
    if (!focused || typeof window === 'undefined') return
    const onKeyDown = (raw: Event) => {
      const event = raw as KeyboardEvent
      if (event.key !== 'Escape' || event.metaKey || event.ctrlKey || event.altKey || event.isComposing) return
      // an open menu, select or popover takes this Escape to close itself
      if (document.querySelector('[role="dialog"], [role="menu"]:popover-open, .tm-menu:popover-open, [data-testid$="-popover"]:popover-open, dialog[open]')) return
      const inComposer = typeof document !== 'undefined' && document.activeElement === composer.inputRef.current
      if (inComposer && composer.draft.trim()) return
      event.preventDefault()
      if (router.canGoBack()) router.back()
      else void router.replace('/', { scroll: false })
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [composer.draft, composer.inputRef, focused, router])
  const syncConnected = useTeamMachineConnected()
  const onboardingSyncLoaded = useTeamMachineOnboardingSyncLoaded()
  const startup = usePendingLocalDaemonStartup(connection.url)
  const onboardingReady = isOnboardingReady({
    connectionStatus: connection.status,
    syncConnected,
    scopeWarning: connection.scopeWarning,
    loaded: onboardingSyncLoaded,
    hasParticipantScope: () => Boolean(connectionScopeWarning(connection.url)),
    isEmpty: rows.sessionRows.length === 0 && form.workspaces.length === 0,
  })
  const onboarding = useOnboarding({
    ...onboardingReady,
    sessions: rows.sessionRows,
    workspaces: form.workspaces.length,
  })
  const [onboardingStep, setOnboardingStep] = useState<OnboardingStepId>('agents')
  const step = onboarding ? onboardingStep : 'start'
  useEffect(() => {
    if (!focused || step !== 'start') return
    composer.inputRef.current?.focus()
    const frame = requestAnimationFrame(() => composer.inputRef.current?.focus())
    return () => cancelAnimationFrame(frame)
  }, [composer.inputRef, focused, step])
  const recentFolders = localStatus?.recent_folders ?? []
  const projectItems = useMemo<WorkspaceMenuItem[]>(() => {
    const existingPaths = new Set(rows.worktreeRows.map((item) => item.path).filter(Boolean))
    const recentItems: WorkspaceMenuItem[] = recentFolders
      .filter((path) => !existingPaths.has(path))
      .map((path) => ({ id: `folder:${path}`, title: folderLabel(path), subtitle: displayFolderPath(path, home), checked: checkout.folder === path }))
    return [
      ...form.workspaces.map((item) => ({ ...item, checked: checkout.folder === undefined && item.id === form.workspaceId })),
      ...recentItems,
      { id: 'folder:add', title: 'Add a Folder…' },
      { id: 'folder:none', title: 'Start Without a Project', checked: checkout.folder === '~' },
    ]
  }, [checkout.folder, form.workspaceId, form.workspaces, home, recentFolders, rows.worktreeRows])
  const projectLabel = checkout.folder !== undefined
    ? (checkout.folder.trim() ? folderLabel(checkout.folder) : 'Choose folder')
    : (project?.title ?? 'Choose folder')
  const providerRefusal = useMemo(() => {
    const matching = form.catalog?.runners.runners.filter(
      (runner) => runner.available && runner.presentation.provider === form.agent,
    ) ?? []
    if (!matching.length || matching.some((runner) => !runner.agent_refusal)) return undefined
    return matching[0]?.agent_refusal?.trim() || undefined
  }, [form.catalog, form.agent])

  function handleProjectSelect(id: string) {
    if (id === 'folder:add') {
      setEditingFolder(true)
      return
    }
    if (id === 'folder:none') {
      setEditingFolder(false)
      checkout.useFolder('~')
      return
    }
    if (id.startsWith('folder:')) {
      setEditingFolder(false)
      checkout.useFolder(id.slice('folder:'.length))
      return
    }
    setEditingFolder(false)
    form.onWorkspaceSelect(id)
  }

  return (
    <WorkspaceContent clearTabBar>
      <div {...pane} data-testid="new-chat-pane">
      <div {...corner}>
        {IS_NON_MAC_DESKTOP && !collapsed && columnVisibility === 'detailOnly' ? (
          <SidebarControls tab="chats" toggle={toggleSidebar} onSelect={selectSection} />
        ) : null}
        {IS_NON_MAC_DESKTOP && collapsed ? (
          <UI.Button aria-label="Back to chats" onClick={() => router.navigate('/', { scroll: false })}>
            <ArrowLeft size={20} />
          </UI.Button>
        ) : null}
      </div>
      <div {...stack}>
        {step === 'agents' && startup ? (
          <DaemonStartupStep startup={startup} />
        ) : step === 'agents' ? (
          <AgentsStep
            machine={selfMachine}
            providers={localStatus?.providers ?? []}
            onContinue={() => setOnboardingStep('folder')}
          />
        ) : step === 'folder' ? (
          <FolderStep
            folder={checkout.folder ?? HOME_FOLDER}
            home={home}
            recentFolders={recentFolders}
            onSelect={(path) => checkout.useFolder(path)}
            onChoose={() => setEditingFolder(true)}
            onContinue={() => {
              if (checkout.folder === undefined) checkout.useFolder(HOME_FOLDER)
              // the first chat runs on a provider that is signed in, not the last one picked
              const ready = readyProviderIds(localStatus?.providers ?? [])
              const launchable = ready.find((id) => providers.some((provider) => provider.id === id))
              if (launchable && !ready.includes(form.agent)) form.onAgentChange(launchable)
              setOnboardingStep('phone')
            }}
          />
        ) : step === 'phone' ? (
          <PhoneStep onContinue={() => setOnboardingStep('start')} />
        ) : (
        <>
        {onboarding ? <span {...startTitle}>{ONBOARDING_COPY.start.title}</span> : null}
        <ComposerSurface>
          <ComposerFrame
            composer={{ ...composer, placeholder: connection.status === 'live' ? '' : composer.placeholder }}
            minLines={3}
            error={error}
            send={launchBlocked ? { ...composer.send, available: false, enabled: false } : composer.send}
            leading={
              <>
                <ChoiceChip
                  icon={<Folder size={COMPOSER_GLYPH} strokeWidth={COMPOSER_GLYPH_STROKE} color="color10" />}
                  label={projectLabel}
                  title="Project"
                  items={projectItems}
                  onSelect={handleProjectSelect}
                />
                {project || checkout.folder !== undefined ? (
                  <ChoiceChip
                    icon={<GitBranch size={COMPOSER_GLYPH} strokeWidth={COMPOSER_GLYPH_STROKE} color="color10" />}
                    label={checkoutChoice === 'current' ? 'This checkout' : checkoutChoice === 'new' ? 'New worktree'
                      : checkoutChoice === 'folder' ? 'Folder' : checkout.tree?.branch || 'Existing worktree'}
                    title="Checkout"
                    items={checkoutChoices(form).map((item) => ({ ...item, checked: item.id === checkoutChoice }))}
                    onSelect={(id) => {
                      setEditingFolder(id === 'folder')
                      if (id !== 'folder') chooseCheckout(form, id)
                    }}
                  />
                ) : null}
                {form.createTree ? (
                  <ChoiceChip label={`From ${shortRef(checkout.base)}`} title="Base branch" showSingle
                    items={checkout.bases.map((ref) => ({ id: ref, title: shortRef(ref), checked: ref === checkout.base }))}
                    onSelect={checkout.onBaseChange} />
                ) : null}
                {machines.length > 1 || form.machineNotice ? (
                  <ChoiceChip
                    icon={<Monitor size={COMPOSER_GLYPH} strokeWidth={COMPOSER_GLYPH_STROKE} color="color10" />}
                    label={machine?.label ?? 'Machine'}
                    title="Machine"
                    items={machines.map((item) => {
                      const notice = machineLaunchNotice(item)
                      return {
                        id: item.id,
                        title: item.label,
                        checked: item.id === form.selectedMachineId,
                        disabled: item.disabled,
                        subtitle: notice?.reason,
                        subtitleWarning: notice?.status === 'warn',
                      }
                    })}
                    onSelect={(id) => form.onMachineChange(id)}
                    showSingle={!!form.machineNotice}
                  />
                ) : null}
              </>
            }
            model={
              <LaunchWhoPicker
                chip
                providers={providers}
                provider={form.agent}
                model={form.model}
                efforts={effortOptionsForAgent(form.catalog, form.agent, form.model)}
                effort={form.effort}
                speeds={form.speedOptions}
                speed={form.serviceTier}
                approvals={form.approvalOptions}
                approval={form.approval}
                onApproval={form.onApprovalChange}
                onModel={(provider, model) => form.onModelChange(model, provider === form.agent ? undefined : provider)}
                onEffort={(effort) => form.onEffortChange(effort)}
                onSpeed={(speed) => {
                  if (speed !== form.serviceTier) confirmSessionSpeed(speed, () => form.onSpeedChange(speed))
                }}
              />
            }
            below={form.machineNotice ? (
              <div {...admission}><MachineAdmissionNotice notice={form.machineNotice} /></div>
            ) : providerRefusal ? (
              <div {...admission}>
                <span {...providerHint}>{providerRefusal}</span>
                <LaunchSignIn error={providerRefusal} provider={form.agent} />
              </div>
            ) : null}
          />
        </ComposerSurface>
        </>
        )}
      </div>
      {editingFolder && selfMachineId ? (
        <FolderBrowser
          machineId={selfMachineId}
          initialPath={checkout.folder?.trim() || checkout.defaultTree?.path}
          onChoose={(path) => {
            setEditingFolder(false)
            checkout.useFolder(path)
            composer.inputRef.current?.focus()
          }}
          onCancel={() => setEditingFolder(false)}
        />
      ) : null}
      </div>
    </WorkspaceContent>
  )
}

const providerHint = style(textSize[2], { color: 'var(--orange10)' })
const startTitle = style(textSize[6], { fontWeight: '600', color: 'var(--color12)', paddingInline: NEW_CHAT_INSET })

function ChoiceChip({ icon, label, title, items, onSelect, showSingle }: {
  icon?: ReactNode
  label: string
  title: string
  items: WorkspaceMenuItem[]
  onSelect: (id: string) => void
  showSingle?: boolean
}) {
  const many = items.length > 1 || (items.length === 1 && !!showSingle)
  return (
    <WorkspaceMenu items={items} title={title} triggerLabel={`${title}: ${label}`} onSelect={onSelect} showSingle={showSingle} fixed>
      <div {...(many ? toolbarPill : toolbarStaticPill)} style={{ flexShrink: 0 }}>
        {icon}
        <span {...toolbarValue}>{label}</span>
        {many ? <ChevronDown size={12} color="color10" /> : null}
      </div>
    </WorkspaceMenu>
  )
}
