import { One, type SFSymbolName, style, systemColor, useSafeAreaInsets, useSystemScheme, type Value } from 'one'
import * as UI from 'one/ui'
import { Gestures, useGesture } from 'one/gestures'
import { Values, useValue } from 'one/values'
import { iOS } from 'one/ios'
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { IS_MOBILE } from '~/features/tm/platform'
import { ChevronRight, Ellipsis, X } from '~/interface/icons/lucide'
import { column, quietScroll, row, scrollY, singleLine } from '~/interface/layout'
import { useAgentCatalog } from '~/features/tm/useAgentCatalog'
import { useTaskAssignments } from '~/features/tasks/useTasks'
import { modelDisplayLabel } from '~/features/tm/spawnModel'
import { sessionServiceTier } from '~/features/tm/sessionSpeed'
import { isLive, sessionStatus } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { Glass } from '~/ui/Glass'
import { formatStatusDuration, sessionAccountName } from '../../overviewModel'
import { sessionDisplaySlug } from '../../workspaceModel'
import { useNowTick } from '../../useNowTick'
import { renderSessionMenuGroups, type SessionMenuContent } from '../SessionTitleMenu'

export type InfoCardOrigin = { x: number; y: number; width: number; height: number }
// a card the capsule is pulling open: drag is the finger's travel down, and
// release arrives when the finger lifts.
export type InfoCardPull = { drag: Value<number>; release?: { translation: number; velocity: number } }

const Swift = iOS
const CARD_INSET = 10
const CARD_RADIUS = 28
const CAPSULE_RADIUS = 14
const PAD = 20
const HEADER_TOP = 16
const BOTTOM_PAD = 20
const LABEL_COLUMN = 96
const OPEN_SPRING = { damping: 26, stiffness: 260, mass: 0.9 }
const CLOSE_SPRING = { damping: 32, stiffness: 320, mass: 0.9 }
const SKILLS_SHOWN = 6
// a release carries the finger on by this much of its speed, then flips the
// card to the other side once that has gone this far toward it. the header
// sits near the top of the screen, so going home takes a shorter push.
const PROJECTION_S = 0.2
const OPEN_DISTANCE = 120
const HOME_DISTANCE = 64
// past fully open the card gives a little against the finger, like a sheet.
const STRETCH = 0.15

// how open the card is with its bottom edge under the finger: drag plus where
// the drag started, over the height the card grows by.
function followFinger(drag: Value<number>, start: number, travel: number) {
  const { add, divide, max, min, multiply, subtract } = Values
  const reach = divide(add(drag, start), travel)
  return max(min(reach, add(1, multiply(subtract(reach, 1), STRETCH))), 0)
}

// the root portal host passes no touches through to its children, so the card opts back in.
const backdrop = style({ position: 'absolute', top: 0, left: 0, right: 0, bottom: 0, backgroundColor: '#000', pointerEvents: 'auto', appRegion: 'no-drag' })
const clip = style(column, { position: 'absolute', overflow: 'hidden', pointerEvents: 'auto', appRegion: 'no-drag' })
const fillLayer = style({ position: 'absolute', top: 0, left: 0 })
const inner = style(column, { position: 'absolute', top: 0, left: 0 })
const header = style(column, { paddingLeft: PAD, paddingRight: PAD - 6, paddingTop: HEADER_TOP, paddingBottom: 12, gap: 3 })
const headerTop = style(row, { alignItems: 'flex-start', gap: 12 })
const headerText = style(column, { flexGrow: 1, flexShrink: 1, minWidth: 0 })
const headerButtons = style(row, { gap: 8, flexShrink: 0 })
const roundButton = style(row, { width: 30, height: 30, borderRadius: 15, alignItems: 'center', justifyContent: 'center', opacity: { active: '0.55' } })
const titleText = style(singleLine, { fontSize: 17, lineHeight: '22px', fontWeight: '600' })
const branchText = style(singleLine, { fontSize: 13, lineHeight: '18px', fontFamily: 'ui-monospace, Menlo, monospace' })
const chipLine = style(row, { alignItems: 'center', height: 18, marginTop: 3 })
const body = style(scrollY, quietScroll)
const bodyColumn = style(column, { paddingBottom: BOTTOM_PAD })
const section = style(column, { paddingTop: 14, gap: 2 })
const sectionTitle = style({ fontSize: 15, lineHeight: '20px', fontWeight: '600', paddingLeft: PAD, paddingRight: PAD, paddingBottom: 4 })
const separator = style({ height: 'var(--hairline)', marginLeft: PAD, marginRight: 0 })
const block = style(column, { paddingLeft: PAD, paddingRight: PAD, paddingTop: 4, paddingBottom: 4, gap: 1 })
const pressBlock = style(block, { opacity: { active: '0.55' } })
const primary = style({ fontSize: 15, lineHeight: '20px' })
const secondary = style({ fontSize: 15, lineHeight: '20px' })
const tertiary = style({ fontSize: 13, lineHeight: '18px' })
const headline = style({ fontSize: 17, lineHeight: '22px' })
const kvRow = style(row, { paddingLeft: PAD, paddingRight: PAD, minHeight: 28, alignItems: 'flex-start', paddingTop: 4, paddingBottom: 4 })
const pressKvRow = style(kvRow, { opacity: { active: '0.55' } })
const kvLabel = style(singleLine, { width: LABEL_COLUMN, flexShrink: 0, fontSize: 15, lineHeight: '20px' })
const kvStack = style(column, { flexGrow: 1, flexShrink: 1, minWidth: 0, gap: 1 })
const kvValue = style({ flexGrow: 1, flexShrink: 1, minWidth: 0, fontSize: 15, lineHeight: '20px' })
const linkRow = style(row, { paddingLeft: PAD, paddingRight: PAD - 4, paddingTop: 6, paddingBottom: 6, minHeight: 44, alignItems: 'center', gap: 10, opacity: { active: '0.55' } })
const linkText = style(column, { flexGrow: 1, flexShrink: 1, minWidth: 0 })
const statusDot = style({ width: 7, height: 7, borderRadius: 4, flexShrink: 0 })

const clamp = (lines: number) => ({ display: '-webkit-box', WebkitBoxOrient: 'vertical', WebkitLineClamp: lines, overflow: 'hidden' }) as const

const STATUS_LABEL: Record<string, string> = { working: 'Working', waiting: 'Waiting for you', idle: 'Idle', done: 'Ended' }
const TASK_STATUS_LABEL: Record<string, string> = { open: 'Open', in_progress: 'In progress', blocked: 'Blocked', done: 'Done', canceled: 'Canceled' }
const RESTART_LABEL: Record<string, string> = { off: 'Off', same_group: 'Same group', same_model: 'Same model' }

function title(text: string) {
  return text ? text[0]!.toUpperCase() + text.slice(1) : text
}

function shortId(id: string) {
  return id.replace(/^global:/, '')
}

function homePath(path: string) {
  return path.replace(/^\/Users\/[^/]+/, '~').replace(/^\/home\/[^/]+/, '~')
}

function throttleLabel(ms: number) {
  if (!ms) return 'Immediate'
  const minutes = Math.round(ms / 60_000)
  return minutes >= 1 ? `Every ${minutes}m` : `Every ${Math.round(ms / 1000)}s`
}

function statusColor(status: string) {
  if (status === 'working') return systemColor.systemGreen
  if (status === 'waiting') return systemColor.systemYellow
  return systemColor.systemGray
}

export const AgentInfoCard = memo(function AgentInfoCard({
  origin,
  bounds,
  progress,
  pull,
  session,
  sessions,
  branchLabel,
  machineLabel,
  chip,
  menu,
  diffFileCount,
  onOpenDiff,
  onOpenSession,
  onDismissed,
}: {
  origin: InfoCardOrigin
  // the chat column the card floats over, in window coordinates like origin;
  // bottom is the room the board's dock takes under it.
  bounds: { left: number; width: number; height: number; bottom: number }
  // 0 is the header capsule, 1 the open card; the header fades its capsule on it.
  progress: Value<number>
  pull?: InfoCardPull
  session: SessionRow
  sessions: readonly SessionRow[]
  branchLabel: string
  machineLabel?: string
  chip: ReactNode
  menu: SessionMenuContent
  diffFileCount: number
  onOpenDiff: () => void
  onOpenSession: (id: string) => void
  // called once the card has sprung back into the capsule.
  onDismissed: () => void
}) {
  const insets = useSafeAreaInsets()
  const dark = useSystemScheme() === 'dark'
  const cardWidth = IS_MOBILE ? bounds.width - CARD_INSET * 2 : Math.min(bounds.width - CARD_INSET * 2, 440)
  const cardLeft = IS_MOBILE ? bounds.left + CARD_INSET : bounds.left + Math.round((bounds.width - cardWidth) / 2)
  const cardTop = origin.y
  const maxHeight = bounds.height - cardTop - Math.max(bounds.bottom, insets.bottom) - 12
  const headerRef = useRef<HTMLDivElement>(null)
  const contentRef = useRef<HTMLDivElement>(null)
  const [measured, setMeasured] = useState<{ header: number; content: number } | null>(null)
  useLayoutEffect(() => {
    const headerHeight = headerRef.current?.getBoundingClientRect().height ?? 0
    const contentHeight = contentRef.current?.getBoundingClientRect().height ?? 0
    setMeasured({ header: headerHeight, content: contentHeight })
  }, [])
  const cardHeight = measured ? Math.min(maxHeight, Math.ceil(measured.header + measured.content)) : maxHeight

  const travel = Math.max(1, cardHeight - origin.height)

  const closing = useRef(false)
  const close = (velocity = 0) => {
    if (closing.current) return
    closing.current = true
    void progress.setSource(Values.spring(0, { ...CLOSE_SPRING, velocity })).then((finished) => {
      if (finished) onDismissed()
    })
  }
  const closeRef = useRef(close)
  closeRef.current = close
  // a released drag springs on with the finger's speed, from the capsule (0) or
  // the open card (1).
  const settle = (from: 0 | 1, translation: number, velocity: number) => {
    if (closing.current) return
    const toward = (from === 0 ? 1 : -1) * (translation + velocity * PROJECTION_S)
    const flips = toward > Math.min(travel / 2, from === 0 ? OPEN_DISTANCE : HOME_DISTANCE)
    if (flips === (from === 0)) void progress.setSource(Values.spring(1, { ...OPEN_SPRING, velocity: velocity / travel }))
    else close(velocity / travel)
  }
  const settleRef = useRef(settle)
  settleRef.current = settle
  const pullDrag = pull?.drag
  const release = pull?.release
  useEffect(() => {
    if (!measured) return
    if (!pullDrag) void progress.setSource(Values.spring(1, OPEN_SPRING))
    else if (!release) void progress.setSource(followFinger(pullDrag, 0, travel))
    else settleRef.current(0, release.translation, release.velocity)
  }, [measured, progress, pullDrag, release, travel])

  // the header is the open card's handle: pushing it up sends the card home.
  const headerDrag = useValue(0)
  const headerPan = useMemo(
    () =>
      Gestures.pan({
        activeOffsetY: [-8, 8],
        failOffsetX: [-14, 14],
        outputs: { translationY: headerDrag },
        onStart: ({ translation }) => {
          if (closing.current) return
          headerDrag.set(translation.y)
          void progress.setSource(followFinger(headerDrag, travel, travel))
        },
        onEnd: ({ translation, velocity }, success) => {
          settleRef.current(1, translation.y, success ? velocity.y : 0)
        },
      }),
    [headerDrag, progress, travel],
  )
  const headerGesture = useGesture(headerPan)
  const headerNode = useCallback((node: HTMLDivElement | null) => {
    headerRef.current = node
    return headerGesture(node)
  }, [headerGesture])

  const motion = useMemo(() => {
    const { add, clamp: clampValue, multiply, subtract } = Values
    const rest = subtract(1, progress)
    // start wider than the compact header capsule so the drawer opens confidently
    // without squeezing from a narrow pill.
    const startWidth = Math.min(cardWidth, Math.max(origin.width, Math.round(cardWidth * 0.72)))
    const startLeft = Math.max(cardLeft, Math.min(cardLeft + cardWidth - startWidth, origin.x + (origin.width - startWidth) / 2))
    return {
      backdrop: { opacity: multiply(clampValue(progress, 0, 1), dark ? 0.36 : 0.18) },
      clip: {
        x: multiply(rest, startLeft - cardLeft),
        y: multiply(rest, origin.y - cardTop),
        width: add(startWidth, multiply(progress, cardWidth - startWidth)),
        height: add(origin.height, multiply(progress, cardHeight - origin.height)),
        borderRadius: add(CAPSULE_RADIUS, multiply(progress, CARD_RADIUS - CAPSULE_RADIUS)),
      },
      fill: { opacity: clampValue(multiply(progress, 3.2), 0, 1) },
      content: {
        opacity: clampValue(multiply(subtract(progress, 0.25), 2.2), 0, 1),
        y: multiply(rest, -8),
      },
    }
  }, [cardHeight, cardLeft, cardTop, cardWidth, dark, origin, progress])

  const now = useNowTick(30_000)
  const { catalog } = useAgentCatalog(session.machine_id ?? undefined, session.project_id ?? undefined)
  const agent = catalog.agents.find((entry) => entry.id === session.agent || entry.name === session.agent)
  const role = catalog.roles?.find((entry) => entry.id === session.permissions)
  const tasks = useTaskAssignments().rows.filter(
    (task) => task.claimed_by === session.id || task.sessions.includes(session.id),
  )
  const children = sessions
    .filter((row) => row.parent_id === session.id)
    .sort((a, b) => Number(isLive(b)) - Number(isLive(a)) || (b.last_state_change_ms ?? 0) - (a.last_state_change_ms ?? 0))
    .slice(0, 8)
  const parents = menu.parents ?? []
  const status = sessionStatus(session)
  const speed = sessionServiceTier(session)
  const account = sessionAccountName(session)
  const model = session.model?.trim()
  const started = Number(session.started_at_ms || 0)
  const uptime = started ? formatStatusDuration(started, isLive(session) ? now : Number(session.exited_at_ms || now)) : ''
  const controls = session.chat_controls
  const skills = session.skills ?? []
  const [allSkills, setAllSkills] = useState(false)
  const [copied, setCopied] = useState('')
  useEffect(() => {
    if (!copied) return
    const timer = setTimeout(() => setCopied(''), 1200)
    return () => clearTimeout(timer)
  }, [copied])
  const copy = (key: string, text: string) => {
    void One.Clipboard.setString(text)
    void One.Haptics.impact('soft')
    setCopied(key)
  }
  const open = (id: string) => {
    void One.Haptics.selection()
    closeRef.current()
    onOpenSession(id)
  }

  const label = { color: systemColor.label }
  const muted = { color: systemColor.secondaryLabel }
  const faint = { color: systemColor.tertiaryLabel }
  const rule = { backgroundColor: systemColor.separator }
  const symbol = (name: SFSymbolName, size: number, color: string = systemColor.secondaryLabel) => {
    if (!IS_MOBILE) {
      const Icon = name === 'xmark' ? X : name === 'ellipsis' ? Ellipsis : ChevronRight
      return <Icon size={size} color={color as never} />
    }
    return (
      <Swift.Image
        systemName={name}
        style={{ width: size + 4, height: size + 4, flexShrink: 0 }}
        swiftStyle={{ fontSize: size, fontWeight: 'semibold', foregroundStyle: color, frameWithWidthAndHeightAndAlignment: { width: size + 4, height: size + 4, alignment: 'center' } }}
      />
    )
  }
  const valueRow = (key: string, name: string, value: string | undefined | null) =>
    value ? (
      <div {...kvRow} key={key}>
        <span {...kvLabel} style={muted}>{name}</span>
        <span {...kvValue} style={label}>{value}</span>
      </div>
    ) : null
  const copyRow = (key: string, name: string, value: string | undefined | null, shown = value) =>
    value ? (
      <div {...pressKvRow} key={key} role="button" aria-label={`Copy ${name}`} onClick={() => copy(key, value)}>
        <span {...kvLabel} style={muted}>{name}</span>
        <span {...kvValue} style={{ ...(copied === key ? { color: systemColor.systemBlue } : label), ...clamp(2) }}>
          {copied === key ? 'Copied' : shown}
        </span>
      </div>
    ) : null
  const sessionLink = (row: { id: string; title: string; detail?: string; status: string }) => (
    <div {...linkRow} key={row.id} role="button" aria-label={`Open ${row.title}`} data-testid={`agent-info-open:${row.id}`} onClick={() => open(row.id)}>
      <div {...statusDot} style={{ backgroundColor: statusColor(row.status) }} />
      <div {...linkText}>
        <span {...primary} {...singleLine} style={label}>{row.title}</span>
        {row.detail ? <span {...tertiary} {...singleLine} style={muted}>{row.detail}</span> : null}
      </div>
      {symbol('chevron.right', 12, systemColor.tertiaryLabel)}
    </div>
  )
  const sectionHead = (title: string) => (
    <>
      <div {...separator} style={rule} />
      <div {...section}>
        <span {...sectionTitle} style={label}>{title}</span>
      </div>
    </>
  )

  const describedRow = (key: string, name: string, value: string | undefined, description?: string | null) =>
    value ? (
      <div {...kvRow} key={key}>
        <span {...kvLabel} style={muted}>{name}</span>
        <div {...kvStack}>
          <span {...primary} style={label}>{value}</span>
          {description ? <span {...tertiary} style={muted}>{description}</span> : null}
        </div>
      </div>
    ) : null
  const identity = [
    describedRow('agent', 'Agent', agent ? agent.presentation.label || agent.name : session.agent ? shortId(session.agent) : undefined, agent?.description),
    describedRow('role', 'Role', session.permissions ? title(shortId(session.permissions)) : undefined, role?.description),
    describedRow('workflow', 'Workflow', session.workflow?.title),
  ].filter(Boolean)

  const summary = session.latest_summary_headline || session.latest_summary_body ? (
    <>
      {sectionHead('Latest update')}
      <div {...block}>
        {session.latest_summary_headline ? <span {...headline} style={label}>{session.latest_summary_headline}</span> : null}
        {session.latest_summary_body ? (
          <span {...secondary} style={{ ...muted, ...clamp(8), marginTop: 2 }}>{session.latest_summary_body}</span>
        ) : null}
        {session.latest_summary_waiting_on ? (
          <span {...tertiary} style={{ ...muted, marginTop: 4 }}>{`Waiting on ${session.latest_summary_waiting_on}`}</span>
        ) : null}
      </div>
    </>
  ) : null

  const runtime = [
    valueRow('state', 'State', `${session.paused ? 'Paused' : STATUS_LABEL[status] ?? status}${uptime ? `, ${isLive(session) ? 'up' : 'ran'} ${uptime}` : ''}`),
    valueRow('model', 'Model', model ? `${modelDisplayLabel(model)}${model !== modelDisplayLabel(model) ? ` (${model})` : ''}` : undefined),
    valueRow('effort', 'Effort', session.effort ? title(session.effort) : undefined),
    valueRow('speed', 'Speed', speed ? title(speed) : undefined),
    valueRow('harness', 'Harness', [title(session.harness), session.runner && session.runner !== session.harness ? shortId(session.runner) : ''].filter(Boolean).join(', ')),
    valueRow('account', 'Account', account ? `${account}${session.launch_account?.provider ? `, ${title(session.launch_account.provider)}` : ''}` : undefined),
    valueRow('machine', 'Machine', [machineLabel, session.execution_target ? `runs on ${session.execution_target}` : ''].filter(Boolean).join(', ')),
    controls ? valueRow('mail', 'Mail', controls.next_wake ? 'Next wake' : throttleLabel(controls.throttle_ms)) : null,
    controls ? valueRow('restart', 'Restart', RESTART_LABEL[controls.restart_policy ?? 'off'] ?? controls.restart_policy) : null,
  ]

  const location = [
    copyRow('branch', 'Branch', branchLabel),
    copyRow('cwd', 'Directory', session.cwd, homePath(session.cwd)),
    diffFileCount > 0 ? (
      <div {...linkRow} key="diff" role="button" data-testid="agent-info-open-diff" onClick={() => { closeRef.current(); onOpenDiff() }}>
        <div {...linkText}>
          <span {...primary} style={{ color: systemColor.systemBlue }}>{`Open diff (${diffFileCount} ${diffFileCount === 1 ? 'file' : 'files'})`}</span>
        </div>
        {symbol('chevron.right', 12, systemColor.tertiaryLabel)}
      </div>
    ) : null,
  ]

  const hierarchy = [
    ...parents.map((parent, index) => {
      const row = sessions.find((candidate) => candidate.id === parent.id)
      return sessionLink({ id: parent.id, title: parent.title, detail: index === 0 ? 'Parent' : 'Ancestor', status: row ? sessionStatus(row) : 'done' })
    }),
    ...children.map((child) => sessionLink({
      id: child.id,
      title: sessionDisplaySlug(child),
      detail: [isLive(child) ? 'Child' : 'Ended child', child.model ? modelDisplayLabel(child.model) : ''].filter(Boolean).join(', '),
      status: sessionStatus(child),
    })),
  ]

  const taskRows = tasks.slice(0, 8).map((task) => (
    <div {...block} key={task.id}>
      <span {...primary} style={{ ...label, ...clamp(2) }}>{task.title}</span>
      <span {...tertiary} style={muted}>
        {[TASK_STATUS_LABEL[task.status] ?? task.status, task.claimed_by === session.id ? 'claimed' : 'assigned'].join(', ')}
      </span>
    </div>
  ))

  const shownSkills = allSkills ? skills : skills.slice(0, SKILLS_SHOWN)

  return (
    <>
      <div {...backdrop} motion={motion.backdrop} data-testid="agent-info-backdrop" onClick={() => closeRef.current()} />
      <div
        {...clip}
        motion={motion.clip}
        data-testid="agent-info-card"
        style={{ left: cardLeft, top: cardTop, width: cardWidth, height: cardHeight }}
      >
        <div
          {...fillLayer}
          motion={motion.fill}
          style={{ width: cardWidth, height: cardHeight }}
        >
          <Glass
            radius={CARD_RADIUS}
            tintColor={dark ? 'rgba(20, 20, 24, 0.42)' : 'rgba(255, 255, 255, 0.45)'}
            style={{ position: 'absolute', top: 0, left: 0, width: cardWidth, height: cardHeight }}
          />
        </div>
        <div {...inner} motion={motion.content} style={{ width: cardWidth, height: cardHeight }}>
          <div {...header} ref={headerNode}>
            <div {...headerTop}>
              <div {...headerText}>
                <span {...titleText} style={label}>{menu.title}</span>
                {branchLabel ? <span {...branchText} style={muted}>{branchLabel}</span> : null}
              </div>
              <div {...headerButtons}>
                <UI.Menu.Root>
                  <UI.Menu.Trigger aria-label="Session actions" data-testid="agent-info-menu">
                    <div {...roundButton} style={{ backgroundColor: systemColor.tertiarySystemFill }}>
                      {symbol('ellipsis', 15, systemColor.label)}
                    </div>
                  </UI.Menu.Trigger>
                  <UI.Menu.Popup>{renderSessionMenuGroups(menu)}</UI.Menu.Popup>
                </UI.Menu.Root>
                <div
                  {...roundButton}
                  role="button"
                  aria-label="Close"
                  data-testid="agent-info-close"
                  style={{ backgroundColor: systemColor.tertiarySystemFill }}
                  onClick={() => closeRef.current()}
                >
                  {symbol('xmark', 13, systemColor.secondaryLabel)}
                </div>
              </div>
            </div>
            <div {...chipLine}>{chip}</div>
          </div>
          <div {...body} style={{ height: Math.max(0, cardHeight - (measured?.header ?? 0)) }}>
            <div {...bodyColumn} ref={contentRef}>
                      {identity.length ? sectionHead('Agent') : null}
              {identity}
              {summary}
              {sectionHead('Runtime')}
              {runtime}
              {location.some(Boolean) ? sectionHead('Location') : null}
              {location}
              {hierarchy.length ? sectionHead('Sessions') : null}
              {hierarchy}
              {taskRows.length ? sectionHead('Tasks') : null}
              {taskRows}
              {skills.length ? sectionHead(`Skills (${skills.length})`) : null}
              {shownSkills.map((skill) => (
                <div {...block} key={skill.name}>
                  <span {...primary} style={label}>{skill.name}</span>
                  {skill.description ? <span {...tertiary} style={{ ...muted, ...clamp(2) }}>{skill.description}</span> : null}
                </div>
              ))}
              {skills.length > SKILLS_SHOWN ? (
                <div {...linkRow} role="button" onClick={() => setAllSkills((shown) => !shown)}>
                  <span {...primary} style={{ color: systemColor.systemBlue }}>
                    {allSkills ? 'Show fewer' : `Show all ${skills.length}`}
                  </span>
                </div>
              ) : null}
            </div>
          </div>
        </div>
      </div>
    </>
  )
})
