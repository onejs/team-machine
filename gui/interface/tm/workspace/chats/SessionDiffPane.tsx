import { style, useRouter } from 'one'
import * as UI from 'one/ui'
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useSession } from '~/features/session/useSession'
import { TeamMachineClient, TeamMachineHttpError, type ApiReviewAction, type ApiReviewReceipt } from '~/features/tm/api'
import { randomID } from '~/features/tm/encryption/random'
import { useTeamMachineCommands, useTeamMachineConnectionValue, useTeamMachineSessionGitActivity, useTeamMachineSessionsReader } from '~/features/tm/store'
import { writeCheckoutReview } from '~/features/tm/useTeamMachineActions'
import { changeSetFilesToFiles } from '~/features/workspace/changeModel'
import { ChevronDown, ChevronRight, MessageSquare, RefreshCw } from '~/interface/icons/lucide'
import { column, fill, row, scrollY, singleLine, textSize } from '~/interface/layout'
import { openExternalUrl } from '~/interface/platform/siteActions'
import { Delta, DiffLines } from '~/screens/tabs/CodeTab'
import { toolbarPill, toolbarValue } from '../../composerToolbar'
import { ActionButton } from '../../shellParts'
import { getComposerDraft, stashComposerDraft } from '../../composerDrafts'
import { requestComposerFocus } from '../../composerFocus'
import { WorkspaceMenu, type WorkspaceMenuItem } from '../../WorkspaceMenu'
import { chatHref } from './chatUrl'

const INSET = 16
const ROW = 32
const quietFill = {
  default: 'transparent',
  hover: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.07))',
  active: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.12))',
}
const root = style(column, fill, { minHeight: 0, minWidth: 0 })
const identity = style(row, { alignItems: 'center', gap: 8, minWidth: 0, marginLeft: -8 })
const line = style(row, { alignItems: 'center', gap: 8, minHeight: ROW, paddingInline: INSET, minWidth: 0, flexShrink: 0 })
const fileHeader = style(line, {
  userSelect: 'none',
  backgroundColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.025), rgba(255, 255, 255, 0.03))',
    hover: 'light-dark(rgba(0, 0, 0, 0.05), rgba(255, 255, 255, 0.06))',
  },
})
const linkRow = style(line, { userSelect: 'none', backgroundColor: quietFill })
const sectionHeader = style(line, {})
const fileBody = style(column, { minWidth: 0 })
const fileName = style(row, { gap: 6, alignItems: 'baseline', minWidth: 0, flexGrow: 1, flexShrink: 1 })
const label = style(textSize[3], singleLine, { color: 'var(--color12)', fontWeight: '500', flexShrink: 0, maxWidth: '70%' })
const sectionTitle = style(textSize[2], { fontWeight: '600', color: 'var(--color11)' })
const muted = style(textSize[2], { color: 'var(--color10)', overflowWrap: 'anywhere' })
const mutedLine = style(textSize[2], singleLine, { color: 'var(--color10)', flexShrink: 1, minWidth: 0 })
const errorText = style(muted, { color: 'var(--red10)', whiteSpace: 'pre-wrap' })
const quietButton = style(row, {
  height: 28, gap: 6, paddingInline: 10, borderRadius: 14, flexShrink: 0, alignItems: 'center',
  userSelect: 'none', backgroundColor: quietFill, color: 'var(--color11)', fontSize: 13, fontWeight: '500',
})
const iconButton = style(quietButton, { width: 28, paddingInline: 0, justifyContent: 'center' })
const footer = style(line, { minHeight: 44, paddingInline: INSET - 4 })
const commitField = style(textSize[3], {
  flexGrow: 1, minWidth: 0, height: 28, paddingInline: 10, borderRadius: 6, outline: 'none', fontFamily: 'inherit',
  borderWidth: 0,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))', color: 'var(--color12)',
})
// files open until this many diff lines are on screen; the rest start collapsed
const OPEN_LINE_BUDGET = 1500

const scopes = [
  { id: 'working_tree', title: 'Uncommitted' },
  { id: 'branch', title: 'Whole Branch' },
  { id: 'turn', title: 'One Turn' },
] as const
type Scope = typeof scopes[number]['id']

type PaneHeader = (identity?: ReactNode) => ReactNode

export function SessionDiffPane({ sessionId, header }: { sessionId?: string; header: PaneHeader }) {
  return sessionId
    ? <Review key={sessionId} sessionId={sessionId} header={header} />
    : <div {...root}>{header()}<div {...line}><span {...muted}>Select a chat to review its changes.</span></div></div>
}

function Review({ sessionId, header }: { sessionId: string; header: PaneHeader }) {
  const router = useRouter()
  const readSessions = useTeamMachineSessionsReader()
  const { session } = useSession(sessionId)
  const treeId = session?.worktree_id ?? undefined
  const { status, url, token, pin } = useTeamMachineConnectionValue()
  const client = useMemo(() => new TeamMachineClient({ baseUrl: url, token, pin }), [url, token, pin])
  const { refreshSessionGitActivity } = useTeamMachineCommands()
  const attribution = useTeamMachineSessionGitActivity(sessionId)
  const [scope, setScope] = useState<Scope>('working_tree')
  const [turnChoice, setTurnChoice] = useState<string>()
  const [toggled, setToggled] = useState<string[]>([])
  const [composing, setComposing] = useState(false)
  const [message, setMessage] = useState('')
  const [version, setVersion] = useState(0)
  const [busy, setBusy] = useState<ApiReviewAction['action']>()
  const [failure, setFailure] = useState<string>()
  const [receipt, setReceipt] = useState<ApiReviewReceipt>()
  const inFlight = useRef(false)
  const retry = useRef<{ id: string; action: ApiReviewAction } | undefined>(undefined)
  const connected = status === 'live'

  const refresh = () => {
    setVersion((n) => n + 1)
    refreshSessionGitActivity(sessionId)
  }
  useEffect(() => {
    if (connected) refreshSessionGitActivity(sessionId)
  }, [connected, sessionId, client, refreshSessionGitActivity])

  const checkout = useReviewRead(useCallback(
    (signal) => connected && treeId ? client.worktreeReview(treeId, { forge: true, signal }) : undefined,
    [client, treeId, connected],
  ), version)
  const turns = useReviewRead(useCallback(
    (signal) => connected && scope === 'turn' ? client.reviewTurns(sessionId, signal) : undefined,
    [client, sessionId, connected, scope],
  ), version)
  const turnOptions = (turns.data ?? []).filter((turn) => turn.turn_id).reverse().map((turn, index) => ({
    id: turn.turn_id!,
    title: turn.started_ms ? new Date(turn.started_ms).toLocaleString() : `Turn ${index + 1}`,
  }))
  const turnId = turnOptions.find((turn) => turn.id === turnChoice)?.id ?? turnOptions[0]?.id

  const changes = useReviewRead(useCallback((signal: AbortSignal) => {
    if (!connected) return
    if (scope === 'turn') return turnId ? client.reviewTurnDiff(sessionId, turnId, signal) : undefined
    return treeId ? client.worktreeDiff(treeId, scope, { signal }, { patches: true }) : undefined
  }, [client, treeId, connected, scope, turnId, sessionId]), version)
  const rawFiles = changes.data?.files ?? []
  const files = changeSetFilesToFiles(rawFiles)
  let budget = OPEN_LINE_BUDGET
  const openByDefault = new Set(files.filter((file) => (budget -= file.diff.length) >= 0).map((file) => file.path))
  const isOpen = (path: string) => openByDefault.has(path) !== toggled.includes(path)
  const git = checkout.data

  const act = async (action: ApiReviewAction) => {
    if (!treeId || inFlight.current) return
    if (retry.current && JSON.stringify(retry.current.action) !== JSON.stringify(action)) {
      setFailure('Check the receipt for the earlier action before starting another.')
      return
    }
    const attempt = retry.current ?? { id: randomID(), action }
    retry.current = attempt
    inFlight.current = true
    setBusy(action.action)
    setFailure(undefined)
    try {
      const next = await writeCheckoutReview(client, treeId, action, attempt.id)
      setReceipt(next)
      if (next.state !== 'running') retry.current = undefined
      if (next.state === 'succeeded' && next.action === 'commit') {
        setComposing(false)
        setMessage('')
      }
      refresh()
    } catch (err) {
      if (err instanceof TeamMachineHttpError && err.status >= 400 && err.status < 500) retry.current = undefined
      setFailure(err instanceof Error ? err.message : String(err))
    } finally {
      inFlight.current = false
      setBusy(undefined)
    }
  }

  const askAgent = (context: string) => {
    const draft = getComposerDraft(sessionId)
    stashComposerDraft(sessionId, {
      ...draft,
      draft: [draft.draft, context].filter((text) => text.trim()).join('\n\n'),
    })
    requestComposerFocus(sessionId)
  }
  const pr = git?.pull_request
  const failedChecks = pr?.statusCheckRollup.filter((check) =>
    /^(failure|error|timed_out|cancelled|action_required|startup_failure|stale)$/i.test(check.conclusion || check.state || ''),
  ) ?? []
  const prUrl = httpsUrl(pr?.url) ?? httpsUrl(git?.compare_url)
  const receipts = new Map((git?.receipts ?? []).map((item) => [item.action, item]))
  if (receipt && (receipts.get(receipt.action)?.updated_at_ms ?? 0) <= receipt.updated_at_ms) receipts.set(receipt.action, receipt)
  const commits = attribution?.activity?.commits
  const contributions = attribution?.activity?.sessions.filter((item) => item.session_id !== sessionId && item.files.length)
  const names = contributions?.length ? new Map(readSessions().map((row) => [row.id, row.title || row.slug || row.id])) : undefined

  const baseName = scope === 'branch' && changes.data?.base
    ? git?.base?.replace(/^refs\/(heads|remotes)\//, '').replace(/^[a-f0-9]{40,64}$/, (sha) => sha.slice(0, 10)) ?? changes.data.base.slice(0, 10)
    : undefined
  const canCommit = !!git && scope === 'working_tree' && files.length > 0
  const branchLine = [
    git ? git.branch || 'Detached HEAD' : undefined,
    git?.unpushed ? `${git.unpushed} unpushed` : undefined,
    baseName ? `compared with ${baseName}` : undefined,
  ].filter(Boolean).join(', ')
  const notice = failure
    ? <span {...errorText} role="alert">{failure}</span>
    : receipts.size === 0 ? undefined : [...receipts.values()].map((item) => (
      <span key={item.action} {...(item.state === 'failed' ? errorText : muted)} role="status">
        {item.state === 'succeeded'
          ? `${item.action === 'commit' ? 'Committed' : 'Pushed'} ${item.sha?.slice(0, 10) ?? ''}`
          : item.state === 'failed' ? item.detail || `${item.action} failed`
          : `${item.action === 'commit' ? 'Commit' : 'Push'} receipt is pending.`}
      </span>
    ))
  const empty = changes.error || turns.error || checkout.error || (!connected ? 'Connect to review changes.'
    : files.length ? undefined
    : scope === 'turn' && turns.data && !turnId ? 'No recorded turns.'
    : scope !== 'turn' && !treeId && session ? 'This chat has no Git checkout.'
    : changes.data ? 'No changes in this scope.' : 'Loading changes…')

  return (
    <div {...root} data-testid="session-review">
      {header(
        <div {...identity}>
          <ReviewPicker label={scopes.find((item) => item.id === scope)!.title} items={[...scopes]} onSelect={(id) => {
            setScope(id as Scope)
            setToggled([])
          }} />
          {scope === 'turn' && turnOptions.length ? (
            <ReviewPicker label={turnOptions.find((item) => item.id === turnId)!.title} items={turnOptions}
              onSelect={(id) => { setTurnChoice(id); setToggled([]) }} />
          ) : null}
          <UI.Button {...iconButton} aria-label="Refresh review" disabled={!connected} onClick={refresh}><RefreshCw size={13} color="color11" /></UI.Button>
        </div>,
      )}
      <div {...scrollY} style={{ flex: 1 }}>
        {pr && failedChecks.length ? (
          <>
            <div {...sectionHeader}><span {...sectionTitle}>#{pr.number} {pr.title}</span></div>
            {failedChecks.map((check, index) => {
              const name = check.name ?? check.context ?? 'Check'
              const result = check.conclusion ?? check.state ?? 'failed'
              const link = httpsUrl(check.detailsUrl ?? check.targetUrl)
              return (
                <div key={`${name}:${index}`} {...line}>
                  <span {...errorText} style={{ flex: 1 }}>{name} ({result.toLowerCase().replaceAll('_', ' ')})</span>
                  {link ? <UI.Button {...quietButton} onClick={() => void openExternalUrl(link)}>Open check</UI.Button> : null}
                  <UI.Button {...quietButton} style={{ marginRight: -10 }} onClick={() => askAgent(
                    `Can you investigate the ${name} check on PR #${pr.number}? It reported ${result}.${link ? `\n${link}` : ''}`,
                  )}><MessageSquare size={13} color="color11" />Ask agent</UI.Button>
                </div>
              )
            })}
          </>
        ) : null}
        {empty ? <div {...line}><span {...(changes.error || turns.error || checkout.error ? errorText : muted)}>{empty}</span></div> : null}
        {files.map((file, index) => {
          const open = isOpen(file.path)
          const slash = file.path.lastIndexOf('/')
          const raw = rawFiles[index]
          const unavailable = raw?.patch_too_large ? 'Diff too large to show' : raw?.status === 'binary' ? 'Binary file' : !file.patch ? 'No text changes' : undefined
          const hunks = file.patch?.split(/(?=^@@ )/m).filter((part) => part.startsWith('@@ ')) ?? []
          const askHunk = (hunk: string) => askAgent(`What should we do about this change in ${file.path}?\n\n\`\`\`diff\n${hunk.trimEnd().slice(0, 16_000)}\n\`\`\``)
          return (
            <div key={file.path} {...column}>
              <div {...fileHeader} role="button" tabIndex={0} aria-expanded={open} aria-label={file.path}
                onClick={() => setToggled((paths) => paths.includes(file.path) ? paths.filter((item) => item !== file.path) : [...paths, file.path])}
                onKeyDown={(event) => {
                  if (event.target !== event.currentTarget) return
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault()
                    setToggled((paths) => paths.includes(file.path) ? paths.filter((item) => item !== file.path) : [...paths, file.path])
                  }
                }}>
                {open ? <ChevronDown size={13} color="color10" /> : <ChevronRight size={13} color="color10" />}
                <div {...fileName}>
                  <span {...label}>{file.path.slice(slash + 1)}</span>
                  {slash > 0 ? <span {...mutedLine}>{file.path.slice(0, slash)}</span> : null}
                </div>
                <Delta additions={file.additions} deletions={file.deletions} />
                {hunks.length > 1 ? (
                  <div onClick={(event) => event.stopPropagation()} style={{ marginRight: -6 }}>
                    <WorkspaceMenu title="Ask agent about" showSingle onSelect={(id) => askHunk(hunks[Number(id)]!)}
                      items={hunks.map((hunk, item) => ({ id: String(item), title: hunk.split('\n', 1)[0]! }))}>
                      <div {...iconButton} aria-label={`Ask agent about ${file.path}`}><MessageSquare size={13} color="color11" /></div>
                    </WorkspaceMenu>
                  </div>
                ) : hunks.length ? (
                  <UI.Button {...iconButton} style={{ marginRight: -6 }} aria-label={`Ask agent about ${file.path}`}
                    onClick={(event) => { event.stopPropagation(); askHunk(hunks[0]!) }}><MessageSquare size={13} color="color11" /></UI.Button>
                ) : null}
              </div>
              {open ? (
                <div {...fileBody}>
                  {unavailable
                    ? <div {...line}><span {...muted}>{unavailable}</span></div>
                    : <DiffLines lines={file.diff} prefix={file.path} path={file.path} patch={file.patch} layout="stacked" />}
                </div>
              ) : null}
            </div>
          )
        })}

        {contributions?.length ? (
          <>
            <div {...sectionHeader}><span {...sectionTitle}>Changes from other chats</span></div>
            {contributions.map((item) => (
              <div key={item.session_id} {...linkRow} role="button" tabIndex={0}
                onClick={() => router.navigate(chatHref(item.session_id), { scroll: false })}
                onKeyDown={(event) => {
                  if (event.target !== event.currentTarget) return
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault()
                    router.navigate(chatHref(item.session_id), { scroll: false })
                  }
                }}>
                <div {...fileName}><span {...label}>{names?.get(item.session_id) ?? item.session_id}</span></div>
                <span {...mutedLine} style={{ flexShrink: 0 }}>{item.files.length} {item.files.length === 1 ? 'file' : 'files'}</span>
              </div>
            ))}
          </>
        ) : null}
        {commits?.length ? (
          <>
            <div {...sectionHeader}><span {...sectionTitle}>Attributed commits</span></div>
            {commits.map((commit) => (
              <div key={`${commit.project_id ?? ''}:${commit.sha}`} {...line}>
                <div {...fileName}><span {...label}>{commit.subject}</span></div>
                <span {...mutedLine} style={{ flexShrink: 0, fontFamily: 'var(--f-mono)' }}>{commit.sha.slice(0, 7)}</span>
              </div>
            ))}
          </>
        ) : null}
      </div>
      {git ? (
        <div {...footer}>
          {composing ? (
            <form style={{ display: 'contents' }} onSubmit={(event) => {
              event.preventDefault()
              if (message.trim() && !busy) void act({ action: 'commit', head: git.head, branch: git.branch, paths: files.map((file) => file.path), message, session_id: sessionId })
            }}>
              <input {...commitField} autoFocus aria-label="Commit message" placeholder={`Commit ${files.length} ${files.length === 1 ? 'file' : 'files'}`}
                value={message} onChange={(event) => setMessage(event.currentTarget.value)}
                onKeyDown={(event) => { if (event.key === 'Escape') setComposing(false) }} />
              <UI.Button {...quietButton} onClick={() => setComposing(false)}>Cancel</UI.Button>
              <ActionButton primary label={busy === 'commit' ? 'Committing…' : 'Commit'} disabled={!message.trim() || !!busy}
                onPress={() => void act({ action: 'commit', head: git.head, branch: git.branch, paths: files.map((file) => file.path), message, session_id: sessionId })} />
            </form>
          ) : (
            <>
              <div {...column} style={{ flex: 1, minWidth: 0, paddingLeft: 4 }}>
                {notice || <span {...mutedLine}>{branchLine}</span>}
              </div>
              {retry.current && !busy ? <UI.Button {...quietButton} onClick={() => retry.current && void act(retry.current.action)}>Check receipt</UI.Button> : null}
              {prUrl ? <ActionButton label={pr ? `PR #${pr.number}` : 'Open PR'} onPress={() => void openExternalUrl(prUrl)} /> : null}
              {git.remote ? <ActionButton label={busy === 'push' ? 'Pushing…' : 'Push'} disabled={!git.head || !git.branch || !git.unpushed || !!busy}
                onPress={() => git.head && git.branch && void act({ action: 'push', head: git.head, branch: git.branch })} /> : null}
              {canCommit ? <ActionButton primary label="Commit" onPress={() => setComposing(true)} /> : null}
            </>
          )}
        </div>
      ) : null}
    </div>
  )
}

function ReviewPicker({ label: text, items, onSelect }: { label: string; items: WorkspaceMenuItem[]; onSelect: (id: string) => void }) {
  return (
    <WorkspaceMenu items={items} onSelect={onSelect} showSingle>
      <div {...toolbarPill}>
        <span {...toolbarValue} style={{ color: 'var(--color12)' }}>{text}</span><ChevronDown size={12} color="color10" />
      </div>
    </WorkspaceMenu>
  )
}

function useReviewRead<T>(load: (signal: AbortSignal) => Promise<T> | undefined, version: number): { data?: T; error?: string } {
  const [result, setResult] = useState<{ load: typeof load; data?: T; error?: string }>()
  useEffect(() => {
    const controller = new AbortController()
    load(controller.signal)?.then((data) => {
      if (!controller.signal.aborted) setResult({ load, data })
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) setResult({ load, error: error instanceof Error ? error.message : String(error) })
    })
    return () => controller.abort()
  }, [load, version])
  return result?.load === load ? result : {}
}

function httpsUrl(value?: string | null) {
  if (!value) return
  try {
    const url = new URL(value)
    if (url.protocol === 'https:') return url.toString()
  } catch {}
}
