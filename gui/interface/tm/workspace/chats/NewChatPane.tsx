import { style, useGlobalSearchParams, useIsFocused, useRouter, useSplit } from 'one'
import * as UI from 'one/ui'
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { startPendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { IS_MACOS, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { effortOptionsForAgent, modelOptionsForAgent } from '~/features/tm/spawnModel'
import { useTeamMachineCommands, useTeamMachineConnection, useTeamMachineOverviewRowData } from '~/features/tm/store'
import { ArrowLeft, ChevronDown, Folder, GitBranch, Monitor } from '~/interface/icons/lucide'
import { column, fill, row, textSize } from '~/interface/layout'
import { ComposerSendButton, ComposerSurface, ComposerVoiceButton } from '../../ComposerChrome'
import {
  composerActions,
  composerError,
  composerField,
  composerSendActions,
  composerSpacer,
  ComposerTextArea,
} from '../../composerParts'
import { toolbarPill, toolbarStaticPill, toolbarValue } from '../../composerToolbar'
import { commandShortcut } from '../../desktopCommands'
import { LaunchWhoPicker } from '../../LaunchWhoPicker'
import { useNewChatProjectPref } from '../../mobile/launchRecipePref'
import { checkoutChoices, checkoutSelection, chooseCheckout, shortRef } from '~/features/launch/launchCheckout'
import { useLaunchForm, type LaunchSheetRequest } from '~/screens/launch/LaunchSheetHost'
import { machineLaunchNotice } from '~/features/launch/machinePicker'
import { MachineAdmissionNotice } from '../../mobile/MachineStatusIndicators'
import { useSpawnMenuItemsForRows } from '../../mobile/useSpawnMenuItems'
import { confirmSessionSpeed } from '../../SessionSpeedMark'
import { COMPOSER_CONTROL, COMPOSER_CONTROL_GAP, COMPOSER_GLYPH, COMPOSER_GLYPH_STROKE, COMPOSER_LINE_HEIGHT, COMPOSER_PILL_HEIGHT, COMPOSER_TEXT_INSET, CONVERSATION_GUTTER, CONVERSATION_MAX_WIDTH } from '../../style'
import { useComposer } from '../../useComposer'
import { WorkspaceMenu, type WorkspaceMenuItem } from '../../WorkspaceMenu'
import { SidebarControls } from '../SidebarControls'
import { useWorkspaceSectionLink } from '../WorkspaceRoutes'
import { WorkspaceContent } from '../WorkspaceSurface'
import { chatHref, NEW_CHAT_DRAFT } from './chatUrl'
import { folderBasename, useSelfLocalStatus, WelcomeSection } from './WelcomeSection'

const pane = style(column, fill, { position: 'relative', minHeight: 0, alignItems: 'center', justifyContent: 'center' })
const corner = style(row, { position: 'absolute', left: 16, top: 0, height: 52, alignItems: 'center', gap: 'var(--c-space-2)' })
const stack = style(column, {
  width: '100%', maxWidth: CONVERSATION_MAX_WIDTH + CONVERSATION_GUTTER * 2, gap: 'var(--c-space-3)', marginTop: '-12vh',
})
const heading = style(textSize[7], { fontWeight: '600', textAlign: 'center' })
const hint = style(textSize[2], { color: 'var(--color9)', textAlign: 'center' })
const admission = style(column, {
  paddingInline: COMPOSER_TEXT_INSET,
  paddingBottom: 'var(--c-space-2)',
})
// a folder path sits on its own line above the toolbar, in the toolbar's own pill geometry
const checkoutFields = style(composerActions, { minHeight: COMPOSER_CONTROL, paddingBottom: COMPOSER_CONTROL_GAP })
const checkoutInput = style(toolbarValue, {
  flexGrow: 1, flexShrink: 1, minWidth: 140, maxWidth: 320, height: COMPOSER_PILL_HEIGHT,
  paddingInline: 10, borderRadius: COMPOSER_PILL_HEIGHT / 2, borderWidth: 0, outline: 'none', fontFamily: 'inherit',
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.07))',
})

const noop = () => {}

// a new chat is an empty chat: the composer, centered, with the launch choices in
// its controls. sending launches the chat on the last project and model used.
export function NewChatPane() {
  const router = useRouter()
  const focused = useIsFocused()
  const { chooseFolder, welcome } = useGlobalSearchParams<{ chooseFolder?: string; welcome?: string }>()
  const { collapsed, columnVisibility, toggleSidebar } = useSplit()
  const selectSection = useWorkspaceSectionLink()
  const rows = useTeamMachineOverviewRowData()
  const { connection } = useTeamMachineConnection()
  const commands = useTeamMachineCommands()
  const { localStatus } = useSelfLocalStatus()
  const { spawnTargets, newChatMenuItems } = useSpawnMenuItemsForRows(rows)
  const lastProject = useNewChatProjectPref()
  const target = spawnTargets.find((candidate) => candidate.treeId && candidate.groupKey === lastProject)
    ?? spawnTargets.find((candidate) => candidate.treeId)
    ?? null
  const request = useMemo<LaunchSheetRequest>(() => ({
    mode: 'new', target, checkout: true, chooseFolder: chooseFolder === '1',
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
    },
    onTranscribeVoice: commands.transcribeVoice,
  })
  useEffect(() => {
    if (!focused) return
    composer.inputRef.current?.focus()
    const frame = requestAnimationFrame(() => composer.inputRef.current?.focus())
    return () => cancelAnimationFrame(frame)
  }, [composer.inputRef, focused])

  const providers = form.launchTargets
    .filter((option) => option.kind === 'agent' && !option.customAgent)
    .map((option) => ({ id: option.agent, label: option.label, models: modelOptionsForAgent(form.catalog, option.agent) }))
  const machines = form.machines
  const project = form.workspaces.find((item) => item.id === form.workspaceId)
  const machine = machines.find((item) => item.id === form.selectedMachineId)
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
      if (document.querySelector(':popover-open, dialog[open]')) return
      if (editingFolder) {
        event.preventDefault()
        setEditingFolder(false)
        return
      }
      const inComposer = typeof document !== 'undefined' && document.activeElement === composer.inputRef.current
      if (inComposer && composer.draft.trim()) return
      event.preventDefault()
      if (router.canGoBack()) router.back()
      else void router.replace('/', { scroll: false })
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [composer.draft, composer.inputRef, editingFolder, focused, router])
  const showWelcome = welcome === '1' || (form.workspaces.length === 0 && rows.sessionRows.length === 0)
  const recentFolders = localStatus?.recent_folders ?? []
  const projectItems = useMemo<WorkspaceMenuItem[]>(() => {
    const existingPaths = new Set(rows.worktreeRows.map((item) => item.path).filter(Boolean))
    const recentItems: WorkspaceMenuItem[] = recentFolders
      .filter((path) => !existingPaths.has(path))
      .map((path) => ({ id: `folder:${path}`, title: folderBasename(path), subtitle: path }))
    return [
      ...form.workspaces,
      ...recentItems,
      { id: 'folder:add', title: 'Add a Folder…' },
      { id: 'folder:none', title: 'Start Without a Project' },
    ]
  }, [form.workspaces, recentFolders, rows.worktreeRows])
  const projectLabel = checkout.folder !== undefined
    ? (checkout.folder.trim() ? folderBasename(checkout.folder) : 'Choose folder')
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
      checkout.useFolder('')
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
      <div {...stack} style={showWelcome ? { marginTop: 0 } : undefined}>
        {showWelcome ? (
          <WelcomeSection
            selectedFolder={checkout.folder}
            onSelectFolder={(path) => {
              setEditingFolder(false)
              checkout.useFolder(path)
              composer.inputRef.current?.focus()
            }}
            onAddFolder={() => {
              setEditingFolder(true)
              checkout.useFolder('')
            }}
          />
        ) : (
          <h1 {...heading}>What should it work on?</h1>
        )}
        <ComposerSurface>
          <div {...composerField}>
            <ComposerTextArea
              composer={{ ...composer, placeholder: connection.status === 'live' ? 'Describe the task' : composer.placeholder }}
              style={{ minHeight: COMPOSER_LINE_HEIGHT * 3 }}
            />
          </div>
          {checkout.folder !== undefined && checkout.folder !== '~' && (editingFolder || !checkout.folder.trim()) ? (
            <div {...checkoutFields}>
              <input {...checkoutInput} aria-label="Folder path" placeholder="/path/to/folder"
                value={checkout.folder} onChange={(event) => checkout.onFolderChange(event.currentTarget.value)} />
            </div>
          ) : null}
          <div {...composerActions}>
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
                items={checkoutChoices(form)}
                onSelect={(id) => {
                  setEditingFolder(id === 'folder')
                  chooseCheckout(form, id)
                }}
              />
            ) : null}
            {form.createTree ? (
              <ChoiceChip label={`From ${shortRef(checkout.base)}`} title="Base branch" showSingle
                items={checkout.bases.map((ref) => ({ id: ref, title: shortRef(ref) }))}
                onSelect={checkout.onBaseChange} />
            ) : null}
            <LaunchWhoPicker
              chip
              providers={providers}
              provider={form.agent}
              model={form.model}
              efforts={effortOptionsForAgent(form.catalog, form.agent, form.model)}
              effort={form.effort}
              speeds={form.speedOptions}
              speed={form.serviceTier}
              onModel={(provider, model) => form.onModelChange(model, provider === form.agent ? undefined : provider)}
              onEffort={(effort) => form.onEffortChange(effort)}
              onSpeed={(speed) => {
                if (speed !== form.serviceTier) confirmSessionSpeed(speed, () => form.onSpeedChange(speed))
              }}
            />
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
                    disabled: item.disabled,
                    subtitle: notice?.reason,
                    subtitleWarning: notice?.status === 'warn',
                  }
                })}
                onSelect={(id) => form.onMachineChange(id)}
                showSingle={!!form.machineNotice}
              />
            ) : null}
            <div {...composerSpacer} />
            {error ? <span {...composerError}>{error}</span> : null}
            <div {...composerSendActions}>
              <ComposerVoiceButton voice={composer.voice} />
              <ComposerSendButton action={launchBlocked ? { ...composer.send, available: false, enabled: false } : composer.send} />
            </div>
          </div>
          {form.machineNotice ? (
            <div {...admission}><MachineAdmissionNotice notice={form.machineNotice} /></div>
          ) : providerRefusal ? (
            <div {...admission}><span {...providerHint}>{providerRefusal}</span></div>
          ) : null}
        </ComposerSurface>
        {IS_MACOS ? null : <span {...hint}>{commandShortcut('workspace.palette')} for commands and shortcuts</span>}
      </div>
      </div>
    </WorkspaceContent>
  )
}

const providerHint = style(textSize[2], { color: 'var(--orange10)' })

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
    <WorkspaceMenu items={items} title={title} onSelect={onSelect} showSingle={showSingle}>
      <div {...(many ? toolbarPill : toolbarStaticPill)} aria-label={`${title}: ${label}`}>
        {icon}
        <span {...toolbarValue}>{label}</span>
        {many ? <ChevronDown size={12} color="color10" /> : null}
      </div>
    </WorkspaceMenu>
  )
}
