import { LoadingSurface } from '~/interface/Loader'
import {
  Ellipsis,
  FileText,
  Forward,
  MessageCircleQuestion,
  Play,
  Reply,
  VolumeX,
  Volume2,
} from '~/interface/icons/lucide'
import { One, Stack, useRouter, type Href, style } from 'one'
import { useCallback, useEffect, useMemo } from 'react'
import { useHeaderHeight, useSafeAreaInsets, useSystemScheme } from 'one'
import * as UI from 'one/ui'
import '../one-ui-menu.css'
import { appThemes } from '~/theme/themes'
import { useSharesByIds } from '~/features/share/useShare'
import { sharedMarkdownIds } from '~/features/tm/feed/sharedMarkdown'
import { finalReplyMessageId } from '~/features/tm/feed/model'
import { useSites } from '~/features/site/useSite'
import { useSessions } from '~/features/session/useSession'
import { answerInboxItem, markInboxRead, muteInboxThread } from '~/features/tm/inbox/inboxActions'
import {
  filterInboxProject,
  groupIntoThreads,
  type InboxGroupBy,
  type InboxProjectFilter,
} from '~/features/tm/inbox/inboxModel'
import { useInboxItems } from '~/features/tm/inbox/useInbox'
import {
  useTeamMachineCommands,
  useTeamMachineConnectionValue,
} from '~/features/tm/store'
import { sessionControls } from '~/features/tm/sessionView'
import type { ShareItem } from '~/features/tm/types'
import {
  useMachines,
  useProjects,
  useWorktrees,
} from '~/features/workspace/useWorkspace'
import type { InboxItemRow } from '~/features/tm/zeroSchema'
import { Glass } from '~/ui/Glass'
import { AttachmentGallery, AttachmentGroupView } from '../AttachmentGroupView'
import { useFloatingPip } from '../FloatingPip'
import { GlassIconButton } from '../GlassIconButton'
import { shareFromInboxItem } from '../inboxFeedModel'
import {
  buildAttachmentFeedGroups,
  type AttachmentGroup,
} from '../sessionAttachments'
import { shareIsImage, shareIsText, shareIsVideo, shareMimeType } from '../shareMedia'
import { useShareFileResource } from '../shareFileResource'
import { shareItemViewUrl } from '../shareUrls'
import { useOpenSharedAttachment } from '../useSharedAttachment'
import { VideoPreview } from '~/interface/tm/VideoPreview'
import { AssistantMarkdown } from './ChatMarkdown'
import { MentionText } from '../MentionText'
import { useInboxAnswer } from './InboxThreadRow'
import { relativeTime } from '../textUtils'
import { sessionDisplaySlug } from '../workspaceModel'
import { rankedWorkspaceProjectOptions } from './workspacePickerModel'
import { queueMobileNewChatRequest } from './mobileNewChatRequest'
import { openMobileChat } from './openMobileChat'
import { answerDisplayText } from '~/features/tm/secrets/sealSecret'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const mobileInboxThreadScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const replyBar = style(column, {
  isolation: 'isolate',
  pointerEvents: 'none',
  position: 'absolute',
  left: 0,
  right: 0,
  bottom: 0,
  paddingLeft: 16,
  paddingRight: 16,
  paddingTop: 28,
})

const inboxThreadScreenRow = style(row, { pointerEvents: 'auto', justifyContent: 'flex-end', gap: 10 })

const inboxThreadScreenBox = style(column, { pointerEvents: 'none', width: 46, height: 46 })

const forwardGlassCenter = style(column, fill, { alignItems: 'center', justifyContent: 'center' })

const forwardTrigger = style(row, {
  width: 46,
  height: 46,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  opacity: { default: 1, active: 0.55 },
})

const itemMenuTrigger = style(row, {
  width: 28,
  height: 28,
  marginLeft: 2,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  opacity: { default: 1, active: 0.5 },
})

const inboxItemAnswerButton = style(column, { opacity: { default: 1, active: 0.6 } })

const inboxItemAnswerSettled = style(column, { opacity: 0.45 })

const inboxItemCardColumn = style(column, {
  padding: '12px 16px',
  gap: 8,
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
  borderWidth: 0,
  borderBottomWidth: 'var(--hairline)',
})

const inboxItemCardRow = style(row, { alignItems: 'center', gap: 6 })

const inboxItemCardText = style(textSize[1], {
  color: 'var(--color9)',
  fontWeight: '700',
  textTransform: 'uppercase',
})

const inboxItemCardCounter = style(textSize[1], { color: 'var(--color9)', fontVariant: 'tabular-nums' })

const inboxItemCardBox = style(column, fill)

const inboxItemCardMeta = style(textSize[1], { color: 'var(--color9)' })

const inboxItemCardTitle = style(textSize[5], {
  fontWeight: '700',
  color: 'var(--color12)',
  letterSpacing: -0.3,
})

const inboxItemCardBody = style(column, { minWidth: 0, width: '100%' })

const inboxItemAnswerChoices = style(row, {
  alignItems: 'center',
  gap: 6,
  flexWrap: 'wrap',
  marginTop: 2,
})

const inboxItemAnswerLabel = style(textSize[3], { fontWeight: '700', color: 'var(--color12)' })

const inboxItemFailedAnswerLabel = style(inboxItemAnswerLabel, { color: 'var(--red10)' })

const inboxItemAnswerChip = style(row, {
  alignItems: 'center',
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  height: 32,
  borderRadius: 999,
  backgroundColor: 'var(--color4)',
  gap: 6,
})

const inboxItemSelectedAnswerChip = style(inboxItemAnswerChip, { backgroundColor: 'var(--color6)' })

const inboxItemFailedAnswerChip = style(inboxItemSelectedAnswerChip, {
  borderWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderColor: 'var(--red8)',
})

const inboxItemAnswered = style(row, { alignItems: 'center', gap: 6, marginTop: 2 })

const inboxItemAnsweredText = style(textSize[3], { color: 'var(--color11)' })

const inboxItemAttachmentsColumn = style(column, { gap: 'var(--c-space-2)', width: '100%' })

const inboxSharedFilePreviewColumn = style(column, {
  width: '100%',
  borderRadius: 'var(--c-radius-5)',
  overflow: 'hidden',
  backgroundColor: 'var(--color2)',
  borderColor: 'var(--color5)',
  borderStyle: 'solid',
  borderWidth: 'var(--hairline)',
})

const inboxSharedFilePreviewRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  padding: 'var(--c-space-2-5) var(--c-space-3)',
  borderColor: 'var(--color4)',
  backgroundColor: { active: 'var(--color3)' },
  borderStyle: 'solid',
  borderWidth: 0,
  borderBottomWidth: 'var(--hairline)',
  userSelect: 'none',
})

const inboxSharedFilePreviewText = style(textSize[3], fill, singleLine, { minWidth: 0, color: 'var(--color12)', fontWeight: '700' })

const inboxSharedFilePreviewLoading = style(column, {
  height: 120,
})

const inboxSharedFilePreviewError = style(column, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  padding: 'var(--c-space-5) var(--c-space-4)',
})

const inboxSharedFilePreviewErrorText = style(textSize[2], { color: 'var(--red10)', textAlign: 'center' })

const inboxSharedFilePreviewRetry = style(textSize[2], { color: 'var(--accent10)', fontWeight: '700', userSelect: 'none' })

const inboxSharedFilePreviewBox = style(column, { height: 220, backgroundColor: '#000' })

const inboxSharedFilePreviewBody = style(column, { minWidth: 0, width: '100%', padding: 'var(--c-space-3)' })

const inboxSharedFilePreviewMono = style(textSize[2], {
  lineHeight: '19px',
  color: 'var(--color11)',
  fontFamily: 'var(--f-family-mono)',
})

const inboxSharedFilePreviewEmpty = style(column, {
  height: 80,
  alignItems: 'center',
  justifyContent: 'center',
})

const inboxSharedFilePreviewEmptyText = style(textSize[2], { color: 'var(--color9)' })

// One thread, as a stack of item cards rather than chat bubbles. An inbox item
// is a document with a header, not an utterance in a conversation, and drawing
// it as a bubble would make a deploy note look like small talk.

export default function InboxThreadScreen({
  threadKey,
  groupBy,
  projectFilter,
}: {
  threadKey: string
  groupBy: InboxGroupBy
  projectFilter: InboxProjectFilter
}) {
  const { rows } = useInboxItems()
  const sessions = useSessions()
  const projects = useProjects()
  const worktrees = useWorktrees()
  const machines = useMachines()
  const commands = useTeamMachineCommands()
  const connection = useTeamMachineConnectionValue()
  const { sites } = useSites()
  const pip = useFloatingPip()
  const headerHeight = useHeaderHeight()
  const insets = useSafeAreaInsets()
  const headerTint = appThemes[useSystemScheme() === 'dark' ? 'dark' : 'light'].color12
  const router = useRouter()

  // Group exactly the way the list did rather than filtering on thread_key:
  // under "by project" or "by kind" the key is a project identity or a kind,
  // and a thread_key filter would find nothing. One grouping implementation,
  // so the detail can never disagree with the row that opened it.
  const projectNames = useMemo(() => {
    const names = new Map<string, string>()
    for (const project of projects.rows) names.set(project.project_id, project.name)
    return names
  }, [projects.rows])
  const scopedRows = useMemo(
    () => filterInboxProject(rows, projectFilter, projectNames),
    [projectFilter, projectNames, rows]
  )
  const thread = useMemo(
    () =>
      groupIntoThreads(scopedRows, groupBy, projectNames).find(
        (candidate) => candidate.threadKey === threadKey
      ),
    [groupBy, projectNames, scopedRows, threadKey]
  )
  const items = useMemo(() => [...(thread?.items ?? [])].reverse(), [thread])
  const attachmentIds = useMemo(() => {
    const ids = new Set<string>()
    for (const item of items) {
      if (item.payload?.share_id) ids.add(item.payload.share_id)
      for (const image of item.payload?.images ?? []) ids.add(image.share_id)
      for (const id of sharedMarkdownIds(item.body)) ids.add(id)
    }
    return [...ids]
  }, [items])
  const { items: shares } = useSharesByIds(attachmentIds)
  const sharesById = useMemo(
    () => new Map(shares.map((share) => [share.id, share])),
    [shares]
  )
  const itemAttachments = useMemo(() => {
    const groupsByItem = new Map<string, AttachmentGroup[]>()
    for (const item of items) {
      const inlineIds = new Set(sharedMarkdownIds(item.body))
      const ids = new Set([
        item.payload?.share_id,
        ...(item.payload?.images ?? []).map((image) => image.share_id),
      ])
      const attachments: ShareItem[] = []
      for (const id of ids) {
        if (!id || inlineIds.has(id)) continue
        const share = sharesById.get(id)
        if (share) attachments.push(share)
      }
      groupsByItem.set(item.item_id, buildAttachmentFeedGroups(attachments))
    }
    return { groupsByItem, galleryItems: shares.filter(shareIsImage) }
  }, [items, shares, sharesById])

  // rows carry machine_id; `alder-32` is what a person calls it.
  const machineLabels = useMemo(() => {
    const labels = new Map<string, string>()
    for (const machine of machines.rows) labels.set(machine.machine_id, machine.label)
    return labels
  }, [machines.rows])

  const activeSessions = useMemo(
    () =>
      sessions.rows
        .filter((session) => sessionControls(session).send)
        .sort(
          (a, b) =>
            Number(b.last_state_change_ms || b.started_at_ms || 0) -
              Number(a.last_state_change_ms || a.started_at_ms || 0) ||
            sessionDisplaySlug(a).localeCompare(sessionDisplaySlug(b))
        ),
    [sessions.rows]
  )
  const newChatProjects = useMemo(
    () =>
      rankedWorkspaceProjectOptions(
        projects.rows,
        worktrees.rows,
        machines.rows,
        sessions.rows
      ),
    [machines.rows, projects.rows, sessions.rows, worktrees.rows]
  )

  const title = thread?.title ?? threadKey
  const muted = thread?.muted ?? false
  // items are newest-first here. session_id is stamped by the inbox write path
  // from the posting session, so the newest attributed item is the thread's
  // current source chat even for a custom thread_key that spans agent restarts.
  const replyItem = items.find((item) => !!item.session_id)
  // Mute is per thread_key on the daemon. Under "by project" or "by kind" this
  // key is a project identity or a kind, and muting one would write a thread
  // nothing posts to, so the control only exists where it means something.
  const canMute = groupBy === 'agent'
  const forwardPrompt = useMemo(() => {
    const prefix = `Forwarded inbox thread: ${title}\n\n`
    const blocks = (thread?.items ?? []).map((item) => {
      const attachments = [
        item.payload?.share_id,
        ...(item.payload?.images ?? []).map((image) => image.share_id),
      ].filter((id): id is string => !!id)
      return [
        `### ${item.title}`,
        `Kind: ${item.kind}`,
        item.body,
        item.answer ? `Answered: ${answerDisplayText(item.answer)}` : undefined,
        attachments.length ? `Attachments: ${attachments.join(', ')}` : undefined,
      ]
        .filter((line): line is string => !!line)
        .join('\n\n')
    })
    const kept: string[] = []
    let remaining = 24_000 - prefix.length
    let omitted = 0
    for (let index = blocks.length - 1; index >= 0; index -= 1) {
      const block = blocks[index]
      if (!block) continue
      const cost = block.length + (kept.length ? 2 : 0)
      if (cost > remaining) {
        omitted = index + 1
        break
      }
      kept.unshift(block)
      remaining -= cost
    }
    return `${prefix}${omitted ? `[${omitted} earlier item${omitted === 1 ? '' : 's'} omitted]\n\n` : ''}${kept.join('\n\n')}`
  }, [thread?.items, title])
  const threadProjectName = useMemo(() => {
    let resolved: string | undefined
    for (const item of thread?.items ?? []) {
      const name = item.project_id ? projectNames.get(item.project_id) : undefined
      if (!name) continue
      if (resolved && resolved !== name) return undefined
      resolved = name
    }
    return resolved
  }, [projectNames, thread?.items])
  const threadNewChatProject = threadProjectName
    ? newChatProjects.find((option) => option.project.name === threadProjectName)
    : undefined

  const forwardToSession = useCallback(
    (sessionId: string) => {
      One.Haptics.selection()
      commands.sendMessageToSession(sessionId, forwardPrompt)
      void openMobileChat(sessionId)
    },
    [commands, forwardPrompt]
  )
  const replySessionId = replyItem?.session_id
  const replyToThread = useCallback(() => {
    if (!replySessionId) return
    One.Haptics.selection()
    void openMobileChat(replySessionId)
  }, [replySessionId])
  const forwardToNewChat = useCallback(
    (projectId: string) => {
      One.Haptics.selection()
      queueMobileNewChatRequest({ projectId, prompt: forwardPrompt })
      router.replace('/' as Href)
    },
    [forwardPrompt, router]
  )

  // Opening the thread IS reading it. Marking each item as it scrolls into view
  // would be more precise and much worse: the user would have to scroll to the
  // bottom to clear a badge they have already dealt with.
  const unreadIds = useMemo(
    () => items.filter((item) => item.read_at_ms == null).map((item) => item.item_id),
    [items]
  )
  useEffect(() => {
    if (unreadIds.length > 0) markInboxRead(unreadIds, true)
    // only on entering the thread with a given set of unread ids
  }, [unreadIds])

  const toggleMute = useCallback(
    () => muteInboxThread(threadKey, !muted),
    [muted, threadKey]
  )
  const headerRight = useCallback(
    () =>
      canMute ? (
        <GlassIconButton
          label={muted ? 'Unmute this thread' : 'Mute this thread'}
          onPress={toggleMute}
          size={34}
        >
          {muted ? (
            <Volume2 size={17} color="color11" />
          ) : (
            <VolumeX size={17} color="color11" />
          )}
        </GlassIconButton>
      ) : null,
    [canMute, muted, toggleMute]
  )
  const openItemInPip = useCallback(
    (item: ShareItem) => pip.openShare(item),
    [pip]
  )
  const renderItem = useCallback(
    (item: InboxItemRow) => (
      <InboxItemCard
        item={item}
        machineLabel={item.machine_id ? machineLabels.get(item.machine_id) : undefined}
        sharesById={sharesById}
        attachmentGroups={itemAttachments.groupsByItem.get(item.item_id) ?? []}
        onOpenInPip={openItemInPip}
      />
    ),
    [itemAttachments.groupsByItem, machineLabels, openItemInPip, sharesById]
  )

  return (
    <>
      <Stack.Screen
        options={{
          title,
          headerTintColor: headerTint,
          headerTitleStyle: { fontWeight: '700' },
          headerRight,
        }}
      />
      <div {...mobileInboxThreadScreen} data-testid="mobile-inbox-thread-screen">
        <AttachmentGallery items={itemAttachments.galleryItems}>
          <UI.VirtualList
            data-testid="inbox-thread-content"
            items={items}
            itemKey={inboxItemKey}
            estimatedRowHeight={260}
            showsScrollIndicator={false}
            contentStyle={{
              paddingTop: headerHeight,
              paddingBottom: Math.max(insets.bottom, 12) + 76,
            }}
            renderItem={renderItem}
          />
        </AttachmentGallery>
        <div {...replyBar} style={{ paddingBottom: Math.max(insets.bottom, 12) }}>
          <div {...inboxThreadScreenRow}>
            <div {...column} data-testid="inbox-reply-thread">
              <GlassIconButton
                label="Reply to source chat"
                hint="Opens the chat that sent this thread"
                onPress={replyToThread}
                disabled={!replyItem?.session_id}
                size={46}
              >
                <Reply size={20} color="color11" />
              </GlassIconButton>
            </div>
            <UI.Menu.Root>
              <UI.Menu.Trigger {...forwardTrigger} data-testid="inbox-forward-thread" aria-label="Forward thread">
                <div {...inboxThreadScreenBox}>
                  <Glass radius={999} variant="regular" style={FORWARD_GLASS}>
                    <div {...forwardGlassCenter}>
                      <Forward size={20} color="color11" />
                    </div>
                  </Glass>
                </div>
              </UI.Menu.Trigger>
              <UI.Menu.Popup className="tm-menu">
                <UI.Menu.SubmenuRoot>
                  <UI.Menu.SubmenuTrigger
                    className="tm-menu-item"
                    label="Existing Chat"
                    disabled={activeSessions.length === 0}
                  >
                    Existing Chat
                  </UI.Menu.SubmenuTrigger>
                  <UI.Menu.Popup className="tm-menu tm-menu-scroll">
                    {activeSessions.map((session) => (
                      <UI.Menu.Item
                        key={session.id}
                        className="tm-menu-item"
                        label={sessionDisplaySlug(session)}
                        onClick={() => forwardToSession(session.id)}
                      >
                        {sessionDisplaySlug(session)}
                        <UI.Menu.ItemSubtitle className="tm-menu-subtitle">
                          {[
                            session.project_id
                              ? projectNames.get(session.project_id)
                              : undefined,
                            session.machine_id
                              ? machineLabels.get(session.machine_id)
                              : undefined,
                          ]
                            .filter(Boolean)
                            .join(', ') || 'Active session'}
                        </UI.Menu.ItemSubtitle>
                      </UI.Menu.Item>
                    ))}
                  </UI.Menu.Popup>
                </UI.Menu.SubmenuRoot>
                {threadNewChatProject ? (
                  <UI.Menu.Item
                    key="new-chat"
                    className="tm-menu-item"
                    label="New Chat"
                    onClick={() => forwardToNewChat(threadNewChatProject.project.project_id)}
                  >
                    New Chat
                    <UI.Menu.ItemSubtitle className="tm-menu-subtitle">{threadNewChatProject.project.name}</UI.Menu.ItemSubtitle>
                  </UI.Menu.Item>
                ) : (
                  <UI.Menu.SubmenuRoot>
                    <UI.Menu.SubmenuTrigger
                      className="tm-menu-item"
                      label="New Chat"
                      disabled={newChatProjects.length === 0}
                    >
                      New Chat
                    </UI.Menu.SubmenuTrigger>
                    <UI.Menu.Popup className="tm-menu tm-menu-scroll">
                      <UI.Menu.Group>
                        {newChatProjects.map((option) => (
                          <UI.Menu.Item
                            key={option.project.project_id}
                            className="tm-menu-item"
                            label={option.project.name}
                            onClick={() => forwardToNewChat(option.project.project_id)}
                          >
                            {option.project.name}
                          </UI.Menu.Item>
                        ))}
                      </UI.Menu.Group>
                    </UI.Menu.Popup>
                  </UI.Menu.SubmenuRoot>
                )}
              </UI.Menu.Popup>
            </UI.Menu.Root>
          </div>
        </div>
      </div>
    </>
  )
}

const inboxItemKey = (item: InboxItemRow) => item.item_id

function InboxItemCard({
  item,
  machineLabel,
  sharesById,
  attachmentGroups,
  onOpenInPip,
}: {
  item: InboxItemRow
  machineLabel?: string
  sharesById: ReadonlyMap<string, ShareItem>
  attachmentGroups: AttachmentGroup[]
  onOpenInPip: (item: ShareItem) => void
}) {
  const options = item.payload?.options ?? []
  const unanswered = item.kind === 'question' && item.answered_at_ms == null
  const pipShareId = item.payload?.share_id ?? sharedMarkdownIds(item.body)[0] ?? item.payload?.images?.[0]?.share_id
  const foundShare = pipShareId ? sharesById.get(pipShareId) : undefined
  const pipShare = item.payload?.share_id
    ? shareFromInboxItem(item, sharesById)
    : foundShare

  // Reply goes to the chat rather than opening a composer here. The inbox never
  // grows one: the agent's session already has the composer, the history, and
  // everything else a reply needs.
  const openReply = useCallback(() => {
    if (!item.session_id) return
    void openMobileChat(item.session_id)
  }, [item.session_id])

  // the pills own their sending/failed UI through the shared answer hook, so
  // a tap reads at once and a failed send offers a retry instead of silence.
  const answerOption = useCallback(
    (id: string, optionIndex: number) => answerInboxItem({ id, optionIndex }),
    []
  )
  const { selection, press } = useInboxAnswer(item.item_id, answerOption)
  const answerSettled = selection?.phase === 'sent'

  return (
    <div {...inboxItemCardColumn}>
      <div {...inboxItemCardRow}>
        <span {...inboxItemCardText}>
          {item.kind}
        </span>
        {item.repeat_count > 0 ? (
          <span {...inboxItemCardCounter}>
            {`x${item.repeat_count + 1}`}
          </span>
        ) : null}
        <div {...inboxItemCardBox} />
        {machineLabel ? (
          <span {...inboxItemCardMeta}>
            {machineLabel}
          </span>
        ) : null}
        <span {...inboxItemCardCounter}>
          {relativeTime(Math.max(item.last_repeat_ms, item.created_at_ms))}
        </span>
        <UI.Menu.Root>
          <UI.Menu.Trigger
            {...itemMenuTrigger}
            data-testid={`inbox-item-menu:${item.item_id}`}
            aria-label={`Actions for ${item.title}`}
          >
            <Ellipsis size={17} color="color9" />
          </UI.Menu.Trigger>
          <UI.Menu.Popup className="tm-menu">
            <UI.Menu.Item
              key="open-pip"
              className="tm-menu-item"
              label="Open in PiP"
              disabled={!pipShare}
              onClick={() => pipShare && onOpenInPip(pipShare)}
            >
              Open in PiP
            </UI.Menu.Item>
            <UI.Menu.Item
              key="reply"
              className="tm-menu-item"
              label="Reply"
              disabled={!item.session_id}
              onClick={() => openReply()}
            >
              Reply
            </UI.Menu.Item>
          </UI.Menu.Popup>
        </UI.Menu.Root>
      </div>

      <span {...inboxItemCardTitle}>
        {item.title.includes('@') ? <MentionText text={item.title} /> : item.title}
      </span>

      {/* An update body is markdown, so it renders through the same
          AssistantMarkdown the session feed uses — same wrapper shape too
          (minW={0} on a full-width parent), since StreamdownText measures
          against its container and draws nothing when that container has no
          resolved width. */}
      {item.body ? (
        <div {...inboxItemCardBody}>
          <AssistantMarkdown
            text={item.body}
            shares={sharesById}
            allowBlocks={item.kind === 'update' && item.payload?.auto_open === true}
            sessionId={item.session_id ?? undefined}
            messageId={finalReplyMessageId(item)}
          />
        </div>
      ) : null}

      <InboxItemAttachments groups={attachmentGroups} />

      {unanswered && options.length > 0 ? (
        <div {...inboxItemAnswerChoices}>
          {options.map((option, index) => {
            const selected = selection?.index === index
            const failed = selected && selection?.phase === 'failed'
            const chip = failed
              ? inboxItemFailedAnswerChip
              : selected
                ? inboxItemSelectedAnswerChip
                : inboxItemAnswerChip
            return (
              <UI.Button
                {...(answerSettled && !selected ? inboxItemAnswerSettled : inboxItemAnswerButton)}
                key={`${index}:${option.label}`}
                data-testid={`inbox-thread-answer:${item.item_id}:${index}`}
                aria-label={
                  failed
                    ? `Answer failed, tap to retry: ${option.label}`
                    : selected
                        ? `Answer sent: ${option.label}`
                        : `Answer ${option.label}`
                }
                disabled={answerSettled && !selected}
                onClick={() => press(index)}
              >
                <div {...chip}>
                  <span {...(failed ? inboxItemFailedAnswerLabel : inboxItemAnswerLabel)}>
                    {option.label}
                  </span>
                </div>
              </UI.Button>
            )
          })}
        </div>
      ) : null}

      {item.answer ? (
        <div {...inboxItemAnswered}>
          <MessageCircleQuestion size={13} color="color9" />
          <span {...inboxItemAnsweredText}>
            {`You answered: ${answerDisplayText(item.answer)}`}
          </span>
        </div>
      ) : null}

    </div>
  )
}

const InboxItemAttachments = function InboxItemAttachments({
  groups,
}: {
  groups: AttachmentGroup[]
}) {
  if (groups.length === 0) return null
  return (
    <div {...inboxItemAttachmentsColumn}>
      {groups.map((group) =>
        group.type === 'file' &&
        group.item.kind === 'file' &&
        (shareIsText(group.item) || shareIsVideo(group.item)) ? (
          <InboxSharedFilePreview key={group.id} item={group.item} />
        ) : (
          <AttachmentGroupView key={group.id} group={group} />
        )
      )}
    </div>
  )
}

function InboxSharedFilePreview({ item }: { item: ShareItem }) {
  const connection = useTeamMachineConnectionValue()
  const openAttachment = useOpenSharedAttachment()
  const mimeType = shareMimeType(item)
  const resource = useShareFileResource({
    item,
    viewUrl: shareItemViewUrl(connection, item),
  })
  const video = shareIsVideo(item)

  return (
    <div {...inboxSharedFilePreviewColumn}>
      <UI.Button
        {...inboxSharedFilePreviewRow}
        onClick={() => openAttachment(item)}
        aria-label={`Open ${item.title}`}
      >
        {video ? <Play size={15} color="color10" /> : <FileText size={15} color="color10" />}
        <span {...inboxSharedFilePreviewText}>
          {item.title}
        </span>
        <span {...inboxItemCardMeta}>
          Open
        </span>
      </UI.Button>

      {resource.loading ? (
        <div {...inboxSharedFilePreviewLoading} role="progressbar" aria-label="Loading">
          <LoadingSurface style={{ width: '100%', height: '100%' }} />
        </div>
      ) : resource.error ? (
        <div {...inboxSharedFilePreviewError}>
          <span {...inboxSharedFilePreviewErrorText}>
            {resource.error}
          </span>
          <span {...inboxSharedFilePreviewRetry} onClick={resource.retry} role="button">
            Retry
          </span>
        </div>
      ) : video && resource.uri ? (
        <div {...inboxSharedFilePreviewBox}>
          <VideoPreview
            key={resource.uri}
            uri={resource.uri}
            mimeType={mimeType}
            onError={resource.reportPlaybackError}
            onReady={resource.reportPlaybackReady}
          />
        </div>
      ) : resource.content ? (
        <div {...inboxSharedFilePreviewBody}>
          {mimeType.includes('markdown') ? (
            <AssistantMarkdown text={resource.content} />
          ) : (
            <span {...inboxSharedFilePreviewMono}>
              {resource.content}
            </span>
          )}
        </div>
      ) : (
        <div {...inboxSharedFilePreviewEmpty}>
          <span {...inboxSharedFilePreviewEmptyText}>
            Empty file
          </span>
        </div>
      )}
    </div>
  )
}

const FORWARD_GLASS = { width: 46, height: 46 }
