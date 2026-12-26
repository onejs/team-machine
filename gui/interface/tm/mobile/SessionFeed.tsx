import { SharingDivider } from '../access/SharingDivider'
import { grantsFor, useAccess } from '~/features/tm/access/access'
import { nowMs } from '~/features/tm/now'
import { IS_MACOS, IS_MOBILE, IS_WEB } from '~/features/tm/platform'
import { LoadingSurface, PlaceholderLines } from '~/interface/Loader'
import { WorkingSpinner } from '../Spinner'
import { useMacListOverscan } from '../useMacListOverscan'
import { RunningElapsed } from '../RunningElapsed'
import { sameSessionMarks } from '../SessionModelChip'
import { SessionMention } from '../MentionText'
import { usePendingHandoff, usePendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { CenteredChatStage, PendingChatState } from './PendingChatState'
import { HandoffDividerRow, PendingHandoffRow } from './PendingHandoffRow'
import { usePredecessorChatRows } from './predecessorChat'
import { One, useSafeAreaInsets, useSystemScheme, style, systemColor, type Value, type VirtualListHandle, type VirtualListMotion, type VirtualListProps } from 'one'
import * as UI from 'one/ui'
import { Values, useValue } from 'one/values'
import { Skinned } from 'one/skin'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { Icons } from '~/interface/icons'
import { AlertCircle, Bell, Bot, Check, ChevronDown, ChevronRight, Code, FileDiff, FileText, GitBranch, Globe, ListChecks, Play, RefreshCw, Reply, Search, Send, Share, Square, Terminal, Timer } from '~/interface/icons/lucide'
import { Component, createContext, memo, startTransition, useCallback, useContext, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ComponentProps, type ReactNode, type RefObject } from 'react'
import type { ActivityItem, ActivityOption, PlanStep, ShareItem } from '~/features/tm/types'
import { sharedMarkdownParts } from '~/features/tm/feed/sharedMarkdown'
import { useSessionThought } from '~/features/tm/sessionThought'
import { useOptionalSessionMentionRowsReader, useOptionalTeamMachineConnectionValue, useSessionMentionRows, useSessionStopsActivity, useSessionStreaming, useTeamMachineCommands, useTeamMachineConnected, useTeamMachineSessionsSelector, type TeamMachineSessions } from '~/features/tm/store'
import { onSessionSend } from '~/features/tm/useTeamMachineActions'
import { useSession } from '~/features/session/useSession'
import { sessionWindow } from '~/features/tm/data/sessionWindow/queries'
import { taskAssignmentsByIds } from '~/features/tm/data/task/queries'
import { useQuery } from '~/features/tm/zeroClient'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useZeroScrollActivity } from '~/features/tm/zero/scrollUpdates'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { getConformanceScenario } from '~/features/tm/conformanceScenario'
import {
  recordFeedRowMeasured,
  recordFeedScrollSample,
  registerConformanceFeedDriver,
  releaseConformanceFeedDriver,
  type ConformanceFeedDriver,
} from '~/features/tm/conformanceFeedDriver'
import { stageBodyBackground } from '~/interface/platform/runtime'
import { sessionDisplaySlug } from '~/interface/tm/workspaceModel'
import { CHAT_ROW_INSET, CHAT_TEXT, MAC_CHAT_CONTENT_INSET, useShadowScheme } from '../style'
import { MOBILE_COMPOSER_LIST_GAP, MOBILE_COMPOSER_RESERVED_HEIGHT } from '../MobileComposer'
import { markChatMilestone } from '~/features/tm/perfProbe'
import { AssistantMarkdown, chatMarkdownPreamble, hasChatMarkdownBlock } from './ChatMarkdown'
import { ChatDateSeparator } from './ChatDateSeparator'
import { ChatUserMessageBody } from './ChatUserMessageBody'
import { JumpToLatest } from './JumpToLatestButton'
import {
  buildSessionChatSegments,
  collapsedUserMessageText,
  DESKTOP_USER_COLLAPSED_LINES,
  editExcerpt,
  eventLineText,
  extractActiveTools,
  formatCommandText,
  isDefinitelyCollapsibleUserMessage,
  USER_COLLAPSED_LINES,
  isEventError,
  isRawTaskId,
  isRowAutoDisclosed,
  isSpawnNotice,
  nextFeedEntry,
  noticeParts,
  rowAnimatesOwnHeight,
  rowDisclosureIds,
  rowsWithLiveReply,
  sameActiveTools,
  streamingChatRow,
  partitionEventGroupItems,
  trailingToolGroup,
  userMessageAccessibilityPreview,
  wrapLongTokensForNative,
  type ActiveToolItem,
  type ChatEventItem,
  type FeedEntry,
  type FileBurstEntry,
  type ChatRow,
  type FleetChip,
  type FleetCommandVerb,
  type ShareReplyRef,
} from './sessionFeedModel'
import { activityGroupLabels, toolChip, type ToolFacet } from '~/features/tm/activityGroup'
import { useSharesByIds } from '~/features/share/useShare'
import { AttachmentGroupView, attachmentGalleryTileSize } from '../AttachmentGroupView'
import { useOpenSharedAttachment } from '../useSharedAttachment'
import { SessionFeedImageGallery } from './SessionFeedImageGallery'
import type { AttachmentGroup } from '../sessionAttachments'
import { FileBurstRail } from './FileBurstRail'
import { openFeedEventDetail } from './feedEventDetail'
import { FeedEventDetailSheet } from './FeedEventDetailSheet'
import { MessageMenu } from './MessageMenu'
import { AssistantMessageActions } from './AssistantMessageActions'
import { useFeedLift, useFeedReserve, useFeedTail } from './sessionFeedMotion'
import { OUTGOING_BUBBLE_MARGIN, OUTGOING_BUBBLE_SPRING, OutgoingBubbleBody, OutgoingPendingNote, OutgoingRow, useLiftWave } from './OutgoingBubble'
import { useLatestRef, useStableCallback } from '../useStableCallback'
import type { ForkChat } from '../useForkChat'
import { useHeldValue } from './useStableMenuActions'
import { useMacDensity } from '../macPrefs'
import { attachmentGroupRenderKey, isUserAttachmentGroup } from '../sessionAttachments'
import { useWorkspaceInsets } from '../workspace/insets'
import { type ChatBoardTarget, RecentSharesRow } from './RecentSharesRow'
import { leadingHang } from './chatLeadingColumn'
import { linkifyMentions } from '../sessionMentions'
import { openSessionMention } from '../openSessionMention'
import { shareFileViewUrl } from '../shareUrls'
import { MobileComposerQuickReplies } from '../MobileComposerQuickReplies'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { clockTime } from '../textUtils'
import { useChatAnchorReveal } from '../chatAnchor'

const ios = process.env.VXRN_PLATFORM === 'ios'
// desktop has the vertical room to show every sent message in full
const DESKTOP = One.platform === 'web' || One.platform === 'macos' || One.platform === 'linux'
const macMessageMeta = style(column, { paddingTop: 4 })

const sessionFeedColumn = style(column, fill, {
  alignItems: 'flex-start',
  paddingLeft: 20,
  paddingRight: 20,
  gap: 18,
  maxWidth: 480,
  width: '100%',
})

const loadingOlderPill = style({
  width: 56,
  height: 6,
  borderRadius: 3,
  overflow: 'hidden',
})

const CONVERSATION_PLACEHOLDER_LINES = ['38%', '84%', '66%'] as const

const sessionFeedNotice = style(column, {
  padding: IS_MACOS ? `4px ${MAC_CHAT_CONTENT_INSET}px` : 'var(--c-space-0-5) var(--c-space-4)',
  minWidth: 0,
})

// the jump-to-latest button floats clear of the composer: a desktop window gives it more air
const JUMP_TO_LATEST_GAP = DESKTOP ? 16 : 6

// leading event glyphs sit in an 18pt column hung onto the chat's leading line, on
// every platform the same distance inside the text's rail
const EVENT_ICON_HANG = leadingHang(18)
// a collapse chevron centres in the same column as every other leading glyph
const EVENT_CHEVRON_SIZE = 15
// an open activity group's line falls under its chevron
const EVENT_CARD_INSET = EVENT_ICON_HANG + 18 / 2 - 1

// every activity line, a header or a call inside an open group, keeps one height
const ACTIVITY_ROW = DESKTOP ? 32 : 30

// every activity row's header: notices, a turn's tool burst, finished work and fleet calls
const activityHeader = style(row, {
  alignItems: 'center',
  gap: 8,
  minWidth: 0,
  minHeight: ACTIVITY_ROW,
  marginLeft: EVENT_ICON_HANG,
})
const pressableActivityHeader = style(activityHeader, { userSelect: 'none', opacity: { default: 1, active: 0.55 } })

// a turn's activity reads in the message font, in the muted tone
const ACTIVITY_INK = { fontSize: CHAT_TEXT.body, lineHeight: `${CHAT_TEXT.bodyLineHeight}px`, color: 'var(--color10)', fontWeight: '400' }

const activityLabel = style(textSize[4], fill, singleLine, {
  fontFamily: 'system-ui',
  ...ACTIVITY_INK,
  flexShrink: 1,
  minWidth: 0,
})

const activityAnnotation = style({ color: 'var(--color8)', fontWeight: '400' })
const activityFailure = style({ color: 'var(--red10)', fontWeight: '400' })

const noticeDetail = style(textSize[2], {
  fontFamily: 'system-ui',
  ...ACTIVITY_INK,
  padding: '4px 0',
})
const noticeSummary = style(noticeDetail, { whiteSpace: 'pre-wrap' })

// matches --c-space-4; a phone's markdown bleeds through it so wide tables reach the edges

const assistantRowColumn = style(column, {
  padding: IS_MACOS ? `4px ${MAC_CHAT_CONTENT_INSET}px` : `var(--c-space-1-5) ${CHAT_ROW_INSET}px`,
  minWidth: 0,
})

const eventGroupRow = style(column, {
  padding: IS_MACOS ? '4px 0' : 'var(--c-space-0-5) 0',
  minWidth: 0,
})

const eventGroupHeader = style(pressableActivityHeader, {
  paddingLeft: IS_MACOS ? MAC_CHAT_CONTENT_INSET : 'var(--c-space-4)',
  paddingRight: IS_MACOS ? MAC_CHAT_CONTENT_INSET : 'var(--c-space-4)',
})

const feedRowColumn = IS_WEB ? style(column, { contain: 'style' }) : column
const workChild = style(column, { paddingLeft: 16, ...(IS_WEB ? { contain: 'style' } : {}) })

const eventGroupCard = style(column, {
  marginTop: 2,
  marginBottom: 6,
  marginLeft: (IS_MACOS ? MAC_CHAT_CONTENT_INSET : 18) + EVENT_CARD_INSET,
  marginRight: IS_MACOS ? MAC_CHAT_CONTENT_INSET : 18,
  paddingLeft: 12,
  borderWidth: 0,
  borderLeftWidth: 1.5,
  borderStyle: 'solid',
  borderLeftColor: 'var(--color4)',
})

// an opened detail shows about six lines, and a tap shows the rest or folds it back
const CLAMPED_DETAIL_CHARS = 280

function ClampedDetail({ text, children }: { text: string; children: (text: string) => ReactNode }) {
  const [full, setFull] = useState(false)
  if (text.length <= CLAMPED_DETAIL_CHARS) return children(text)
  const cut = text.lastIndexOf(' ', CLAMPED_DETAIL_CHARS)
  return (
    <UI.VirtualList.ItemTransition layoutKey={full} anchor="reveal" resize={feedTransition}>
      <div {...column} onClick={() => setFull(!full)}>
        {children(full ? text : `${text.slice(0, cut > 0 ? cut : CLAMPED_DETAIL_CHARS).trimEnd()}…`)}
      </div>
    </UI.VirtualList.ItemTransition>
  )
}

function DisclosureChevron({ expanded }: { expanded: boolean }) {
  return (
    <div {...(expanded ? expandedEventDisclosureChevron : eventDisclosureChevron)}>
      <ChevronRight size={EVENT_CHEVRON_SIZE} color="color8" />
    </div>
  )
}

// the agent's checklist: one line per step in the activity column, the step
// under way in the reading color and finished ones checked off
const planRow = style(column, { padding: IS_MACOS ? '4px 0' : 'var(--c-space-0-5) 0', minWidth: 0 })
const planStep = style(activityHeader, {
  paddingLeft: IS_MACOS ? MAC_CHAT_CONTENT_INSET : 'var(--c-space-4)',
  paddingRight: IS_MACOS ? MAC_CHAT_CONTENT_INSET : 'var(--c-space-4)',
})
const PLAN_INK = { done: 'var(--color8)', active: 'var(--color12)', pending: 'var(--color10)' } as const
const PLAN_ICON = { done: Icons.StepDone, active: Icons.StepActive, pending: Icons.StepPending } as const

// what the agent is thinking about while it works, under everything it has done
const thoughtRow = style(planStep, { paddingTop: 2, paddingBottom: 2 })
const ThoughtLine = memo(function ThoughtLine({ sessionId }: { sessionId: string }) {
  const thought = useSessionThought(sessionId)
  return thought ? (
    <div {...thoughtRow} data-testid="session-thought">
      <span {...activityLabel} style={{ color: 'var(--color8)' }}>{thought}</span>
    </div>
  ) : null
})

const PlanRow = memo(function PlanRow({ steps }: { steps: PlanStep[] }) {
  return (
    <div {...planRow} data-testid="session-plan">
      {steps.map((step, index) => {
        const Glyph = PLAN_ICON[step.status]
        return (
          <div key={`${index}:${step.title}`} {...planStep}>
            <div {...eventIcon}>
              <Glyph size={EVENT_CHEVRON_SIZE} color={step.status === 'active' ? 'color12' : 'color8'} />
            </div>
            <span {...activityLabel} style={{ color: PLAN_INK[step.status] }}>{step.title}</span>
          </div>
        )
      })}
    </div>
  )
})

function DisclosureDetails({ expanded, children }: { expanded: boolean; children: ReactNode }) {
  return <UI.Presence outOfFlow>
    {expanded ? <div key="details" {...eventGroupCard}>{children}</div> : null}
  </UI.Presence>
}

const firstHiddenCallsLabel = style(textSize[2], {
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.label,
  lineHeight: `${CHAT_TEXT.labelLineHeight}px`,
  fontWeight: '400',
  color: 'var(--color8)',
})

const EARLIER_REVEAL_PAGE = 20

const earlierRevealButton = style(row, {
  alignItems: 'center',
  gap: 8,
  minHeight: ACTIVITY_ROW,
  alignSelf: 'flex-start',
  userSelect: 'none',
  opacity: { default: 1, active: 0.55 },
})

const eventItemRow = style(row, {
  alignItems: 'center',
  gap: 8,
  minHeight: ACTIVITY_ROW,
  userSelect: 'none',
  opacity: { default: 1, active: 0.55 },
})

const eventItemText = style(textSize[2], fill, singleLine, {
  fontSize: CHAT_TEXT.label,
  lineHeight: `${CHAT_TEXT.labelLineHeight}px`,
  color: 'var(--color11)',
  fontFamily: 'var(--f-family-mono)',
  minWidth: 0,
})

const eventIcon = style(column, {
  width: 18,
  height: 18,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
  overflow: 'clip',
})

const eventDisclosureChevron = style(eventIcon, {
  transform: 'rotate(0deg)',
})

const expandedEventDisclosureChevron = style(eventIcon, {
  transform: 'rotate(90deg)',
})

const fleetItemText = style(row, fill, { alignItems: 'baseline', gap: 4 })

const fleetItemLabel = style(textSize[4], singleLine, {
  overflow: 'clip',
  fontFamily: 'system-ui',
  ...ACTIVITY_INK,
  flexShrink: 0,
})

const fleetItemTarget = style(fleetItemLabel, activityAnnotation, {
  flexShrink: 1,
  minWidth: 0,
})

const fleetItemMention = style(fleetItemTarget, {
  color: systemColor.systemBlue,
})

const fleetItemMessageWrap = style(column, {
  paddingTop: 2,
  paddingBottom: 2,
  minWidth: 0,
})

const fleetItemMentionButton = style(row, {
  alignItems: 'center',
  flexShrink: 1,
  minWidth: 0,
  opacity: { default: 1, active: 0.55 },
})

const fleetItemErrorLabel = style(fleetItemLabel, { color: 'var(--red10)' })

const attachmentRow = style(column, {
  padding: IS_MACOS ? `var(--c-space-1) ${MAC_CHAT_CONTENT_INSET}px` : DESKTOP ? 'var(--c-space-1) var(--c-space-4)' : 'var(--c-space-1) 0',
})

const bubbleRow = style(row, { gap: 'var(--c-space-2)', alignItems: 'center', maxWidth: '100%' })

const collapseChevron = style(column, {
  width: 16,
  height: 16,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
})

const answeredLabel = style(textSize[1], {
  color: 'var(--white)',
  fontWeight: '600',
})

const failedLabel = style(textSize[1], {
  color: 'var(--white)',
  fontWeight: '600',
})

const queuedLabel = style(textSize[1], {
  color: 'var(--color10)',
})

// keep the clipping wrapper out of UIKit's scroll-edge discovery.
const feedStage = style(column, fill, { overflow: 'clip' })

const previewStage = style(feedStage, { justifyContent: 'flex-end' })

const feedTopSpacer = style(column, { alignItems: 'center', justifyContent: 'flex-end' })
const anchorNotice = style(row, textSize[2], { alignItems: 'center', gap: 8, padding: '6px 12px', color: 'var(--color10)' })
const anchorRetry = style({ color: 'var(--color12)', fontWeight: '600', cursor: 'pointer' })
// the row a search result opened at, marked for a moment
const anchorHighlight = style(column, { borderRadius: 10, backgroundColor: 'var(--yellow3)', transition: 'background-color 600ms' })

const messageBubbleFrame = style(column, {
  // keep positioned message text and its chevron inside the native menu trigger
  ...(One.platform === 'ios' && { position: 'relative', zIndex: 0 }),
  // the person's message reads as a reply, not a full-width card
  maxWidth: DESKTOP ? '70%' : '82%',
  minWidth: 0,
  flexShrink: 1,
  overflow: 'hidden',
})

const userBubble = style(messageBubbleFrame, {
  borderRadius: DESKTOP ? 16 : 'var(--c-radius-6)',
  padding: DESKTOP ? 12 : '8px 13px',
  gap: 'var(--c-space-1)',
})

const pendingUserBubble = style(messageBubbleFrame, {
  borderRadius: 'var(--c-radius-5)',
  padding: 'var(--c-space-1-5) var(--c-space-3)',
})

// the bubble's shape is drawn under it, in room its frame reserves around it
// without moving it. the text inside keeps its own bounds.
const outgoingBubble = style(column, {
  position: 'relative',
  zIndex: 0,
  overflow: 'hidden',
  margin: -OUTGOING_BUBBLE_MARGIN,
  padding: OUTGOING_BUBBLE_MARGIN,
  maxWidth: '88%',
  minWidth: 0,
  flexShrink: 1,
})

const outgoingBubbleContent = style(column, {
  padding: '8px 13px',
  gap: 'var(--c-space-1)',
  minWidth: 0,
  maxWidth: '100%',
})

const outgoingLine = style(row, {
  alignSelf: 'stretch',
  alignItems: 'center',
  justifyContent: 'flex-end',
  gap: 6,
  minWidth: 0,
})

const incomingLine = style(outgoingLine, { justifyContent: 'flex-start' })

const outgoingRetry = style(column, {
  width: 28,
  height: 44,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
  opacity: { default: 1, active: 0.55 },
})

const outgoingNote = style(textSize[1], singleLine, {
  marginTop: 3,
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.detail,
  lineHeight: `${CHAT_TEXT.detailLineHeight}px`,
  color: 'var(--color10)',
  paddingRight: 6,
  maxWidth: '82%',
})

const outgoingFailedNote = style(outgoingNote, { color: 'var(--red10)' })

const userMessageText = style(column, {
  position: 'relative',
  flexShrink: 1,
  maxWidth: '100%',
  overflow: 'hidden',
})

// the person's message is a translucent plate, so it reads the same on the web
// stage and over the Mac window material
const quietBubble = DESKTOP
  ? { backgroundColor: 'light-dark(rgba(26, 26, 26, 0.06), rgba(235, 235, 235, 0.08))' }
  : { border: '0.5px solid var(--color5)' }
// mail from another agent or the daemon arrives, so it is outlined instead
const incomingBubble = {
  border: IS_WEB
    ? '1px solid light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.09))'
    : '0.5px solid light-dark(rgba(0, 0, 0, 0.14), rgba(255, 255, 255, 0.14))',
}

const userMessageMeasurer = style({
  display: 'block',
  position: 'absolute',
  top: 0,
  left: 0,
  right: 0,
  maxWidth: '100%',
  overflow: 'hidden',
  whiteSpace: 'pre-wrap',
  fontFamily: 'system-ui',
  fontSize: 17,
  lineHeight: '22px',
  fontWeight: '400',
  opacity: 0,
  pointerEvents: 'none',
  userSelect: 'none',
})

const userRowRow = style(column, {
  alignItems: 'flex-end',
  padding: IS_MACOS ? '12px 24px' : DESKTOP ? '12px var(--c-space-4)' : 'var(--c-space-1-5) var(--c-space-4)',
})

const incomingRowRow = style(userRowRow, { alignItems: 'flex-start' })

const taskCardHeader = style(row, {
  alignItems: 'center',
  gap: 6,
  paddingBottom: 6,
  marginBottom: 2,
  borderBottomWidth: 'var(--hairline)',
  borderBottomStyle: 'solid',
  borderBottomColor: 'var(--color4)',
  minWidth: 0,
})

const taskCardTitleButton = style(row, {
  flex: 1,
  alignItems: 'center',
  gap: 6,
  minWidth: 0,
  opacity: { default: 1, active: 0.55 },
})

const taskCardChevron = style({ flexShrink: 0, marginLeft: 'auto' })

const taskCardTitle = style(textSize[4], {
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.body,
  lineHeight: `${CHAT_TEXT.bodyLineHeight}px`,
  fontWeight: '500',
  color: 'var(--color12)',
  flex: 1,
  minWidth: 0,
})

function ChatTaskCardHeader({ title, onPress }: { title: string; onPress?: () => void }) {
  const inner = (
    <>
      <span {...taskCardTitle}>{title}</span>
      {onPress ? (
        <div {...taskCardChevron}>
          <ChevronRight size={13} color="color8" />
        </div>
      ) : null}
    </>
  )
  return (
    <div {...taskCardHeader}>
      {onPress ? (
        <UI.Button
          {...taskCardTitleButton}
          nativeButton={false}
          render={<div />}
          role="link"
          aria-label={`Open task ${title}`}
          onClick={(event) => {
            event.stopPropagation()
            onPress()
          }}
        >
          {inner}
        </UI.Button>
      ) : (
        <div {...taskCardTitleButton}>{inner}</div>
      )}
    </div>
  )
}

const senderLabelText = style(textSize[1], singleLine, {
  marginBottom: 3,
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.detail,
  lineHeight: `${CHAT_TEXT.detailLineHeight}px`,
  color: 'var(--color9)',
  fontWeight: '400',
  paddingRight: 6,
})

const answerQuestion = style(textSize[2], {
  color: 'var(--color10)',
  fontSize: CHAT_TEXT.label,
  lineHeight: `${CHAT_TEXT.labelLineHeight}px`,
  marginBottom: 4,
})

const senderAgentLink = style(textSize[2], singleLine, {
  marginBottom: 3,
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.detail,
  lineHeight: `${CHAT_TEXT.detailLineHeight}px`,
  color: systemColor.systemBlue,
  fontWeight: '400',
  paddingTop: 4,
  paddingBottom: 2,
  paddingRight: 16,
  '--one-hit-slop': 10,
  opacity: { default: 1, active: 0.55 },
})

const shareReplyRow = style(row, {
  alignItems: 'center',
  justifyContent: 'flex-end',
  gap: 5,
  maxWidth: '88%',
  paddingTop: 4,
  paddingBottom: 3,
  paddingLeft: 10,
  marginBottom: 4,
  opacity: { default: 1, active: 0.55 },
})

const shareReplyText = style(textSize[1], singleLine, {
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.detail,
  lineHeight: `${CHAT_TEXT.detailLineHeight}px`,
  color: systemColor.secondaryLabel,
  fontWeight: '400',
  minWidth: 0,
})

const shareReplyLinkText = style(shareReplyText, {
  color: systemColor.systemBlue,
})

const questionRow = style(column, {
  padding: 'var(--c-space-2) var(--c-space-4)',
  gap: 'var(--c-space-2-5)',
})

const questionPrompt = style(textSize[4], {
  userSelect: 'text',
  color: 'var(--color12)',
  fontSize: CHAT_TEXT.body,
  lineHeight: `${CHAT_TEXT.bodyLineHeight}px`,
  fontWeight: '600',
  minWidth: 0,
})

const questionOptions = style(column, { gap: 'var(--c-space-2)' })

const questionOption = style(column, {
  borderRadius: 'var(--c-radius-5)',
  padding: 'var(--c-space-2-5) var(--c-space-3-5)',
  gap: 2,
  backgroundColor: { default: 'var(--color2)', active: 'var(--color3)' },
})

const questionOptionLabel = style(textSize[3], {
  userSelect: 'text',
  fontSize: CHAT_TEXT.body,
  lineHeight: `${CHAT_TEXT.bodyLineHeight}px`,
  fontWeight: '600',
  color: 'var(--color12)',
})

const answerStatusLabel = style(textSize[2], {
  userSelect: 'text',
  fontWeight: '600',
})

const questionOptionDescription = style(textSize[2], {
  userSelect: 'text',
  color: 'var(--color10)',
  fontSize: CHAT_TEXT.label,
  lineHeight: `${CHAT_TEXT.labelLineHeight}px`,
})

// MOBILE_COMPOSER_LIST_GAP is the docking geometry every surface shares (it also
// positions the terminal frame). The composer controls (quick actions, voice, etc.)
// overhang the split divider seam by ~53px. CHAT_COMPOSER_BREATHING_ROOM provides
// the clearance above the composer controls (~18px), ensuring the newest row/footer
// maintains an exact ~18px air off the controls with or without share items.
const CHAT_COMPOSER_BREATHING_ROOM = 27
const SESSION_FEED_INITIAL_ROWS = 18
const MOBILE_SESSION_FEED_INITIAL_ROWS = 15
const MAC_SESSION_FEED_INITIAL_ROWS = 8
const MAC_SESSION_FEED_ESTIMATED_ROW_HEIGHT = 96
const MAC_SESSION_FEED_OVERSCAN = 1.0
const MAC_SESSION_FEED_PREFETCH_LOOKAHEAD = 10
const SESSION_FEED_MEASUREMENT = IS_MACOS
  ? ({ estimatedRowHeight: MAC_SESSION_FEED_ESTIMATED_ROW_HEIGHT } as const)
  : ({ measurement: 'exact' } as const)
const SESSION_FEED_INITIAL_BACKFILL_PAGES = 3
const feedContentStyle = { flexGrow: 1, justifyContent: 'flex-end' } as const
const SOFT_TOP_EDGE = { top: 'soft' } as const
const HARD_TOP_EDGE = { top: 'hard' } as const
// the stage behind paints the ground, so a dynamic system color resolves there
// and the list's edge effect follows an appearance change
const listStyle = { flex: 1, backgroundColor: 'transparent' } as const
const EMPTY_SHARE_ITEMS: ShareItem[] = []

const feedTransition = { layout: Values.spring(1, OUTGOING_BUBBLE_SPRING) }
// false while an opening chat is still landing the rows written before it opened
const FeedMotionLive = createContext(true)

// a resize that data or the open's disclosure rule can cause moves, and anchors the
// reader to its row, only once the chat is live; until then the list keeps its end
function FeedItemTransition({ anchor, ...props }: Omit<ComponentProps<typeof UI.VirtualList.ItemTransition>, 'resize'>) {
  const live = useContext(FeedMotionLive)
  return <UI.VirtualList.ItemTransition {...props} anchor={live ? anchor : undefined} resize={live ? feedTransition : undefined} />
}
const feedMotion: VirtualListMotion = {
  append: feedTransition,
  insert: feedTransition,
  move: feedTransition,
  remove: feedTransition,
  resize: null,
}
const stillMotion: VirtualListMotion = { append: null, insert: null, move: null, remove: null, resize: null }
const tailThreshold = { threshold: '5%' }
type FeedScrollEvent = Parameters<NonNullable<VirtualListProps<ChatRow>['onScroll']>>[0]

function TranscriptList({ reserve, restingReserve, topInset, footer, prefetchLookahead, ...props }: VirtualListProps<ChatRow> & {
  reserve: Value<number>
  restingReserve: number
  topInset: number
}) {
  const { bottom, spacer } = useFeedTail(reserve, restingReserve)
  const overscan = useMacListOverscan(MAC_SESSION_FEED_OVERSCAN)
  const contentInset = useMemo(() => ({ top: topInset, bottom }), [bottom, topInset])
  const listFooter = useMemo(() => (spacer ? <>{footer}{spacer}</> : footer), [footer, spacer])
  return (
    <UI.VirtualList
      {...props}
      overscan={IS_MACOS ? overscan : undefined}
      prefetchLookahead={IS_MACOS ? (overscan ? prefetchLookahead : 0) : prefetchLookahead}
      contentInset={contentInset}
      footer={listFooter}
    />
  )
}

type FeedRowFlagsSnapshot = {
  liveKey: string | undefined
  spinningGroup: string | undefined
  toggledRowIds: ReadonlySet<string>
  entry: FeedEntry | undefined
  earlierReveals: ReadonlyMap<string, number>
  revealingEarlier: ReadonlySet<string>
  highlightId: string | undefined
  shares: ReadonlyMap<string, ShareItem> | undefined
}

// publish per-row live/spinning/disclosure/earlier/share/highlight state through
// an external store so renderItem stays referentially stable (never invalidating
// ExactList's measured row cache) and only affected rows re-render.
class FeedRowFlagsStore {
  current: FeedRowFlagsSnapshot
  private published: FeedRowFlagsSnapshot
  private listeners = new Set<() => void>()

  constructor(initial: FeedRowFlagsSnapshot) {
    this.current = initial
    this.published = initial
  }

  // staged during the feed's render, so a row mounting in the same commit reads
  // its final disclosure: it subscribes only after paint, too late to correct it
  stage(next: FeedRowFlagsSnapshot) {
    if (
      this.current.liveKey === next.liveKey &&
      this.current.spinningGroup === next.spinningGroup &&
      this.current.toggledRowIds === next.toggledRowIds &&
      this.current.entry === next.entry &&
      this.current.earlierReveals === next.earlierReveals &&
      this.current.revealingEarlier === next.revealingEarlier &&
      this.current.highlightId === next.highlightId &&
      this.current.shares === next.shares
    ) return
    this.current = next
  }

  publish() {
    if (this.published === this.current) return
    this.published = this.current
    for (const listener of [...this.listeners]) listener()
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }
}

function rowFlagsBitmask(row: ChatRow, snapshot: FeedRowFlagsSnapshot): number {
  const earlier = row.type === 'eventGroup' ? snapshot.earlierReveals.get(row.id) ?? 0 : 0
  return (
    (row.id === snapshot.liveKey ? 1 : 0) |
    (row.id === snapshot.spinningGroup ? 2 : 0) |
    (isRowDisclosed(row, snapshot.toggledRowIds, snapshot.entry) ? 4 : 0) |
    (snapshot.revealingEarlier.has(row.id) ? 8 : 0) |
    (row.id === snapshot.highlightId ? 16 : 0) |
    (earlier << 5)
  )
}

class RowBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false }
  static getDerivedStateFromError() {
    return { failed: true }
  }
  render() {
    return this.state.failed ? null : this.props.children
  }
}

const SessionFeedBody = memo(function SessionFeedBody({
  latestActivityRef,
  displayedActivity,
  liveSlot,
  itemKey,
  awaiting,
  sessionLive,
  sessionWorking,
  sessionId,
  onAnswer,
  onFork,
  topInset,
  composerHeight,
  composerOccupiedHeight,
  composerClearance = CHAT_COMPOSER_BREATHING_ROOM,
  keyboardDockedComposerHeight,
  keyboardRestingLift,
  followComposerGrowth = true,
  keyboardGap = 8,
  loaded = true,
  preview = false,
  hasMore,
  loadingOlder = false,
  onLoadOlder,
  scrollViewRef,
  conformanceDriver = true,
  quickReplies,
  onPickQuickReply,
  onOpenBoard,
  tail,
  onScrollY,
  groundColor,
  contentMaxWidth,
  topEdge = 'soft',
  active = true,
}: {
  latestActivityRef: RefObject<ActivityItem[]>
  displayedActivity: ActivityItem[]
  liveSlot?: LiveAssistantRow
  itemKey: (row: ChatRow) => string
  awaiting: boolean
  sessionLive: boolean
  sessionWorking: boolean
  quickReplies?: string[]
  onPickQuickReply?: (reply: string) => void
  onOpenBoard?: (target: ChatBoardTarget) => void
  // the last thing in the chat, under its rows: a closed session's resume.
  tail?: ReactNode
  // use the pane ground so the feed blends with its surrounding surface.
  groundColor?: string
  contentMaxWidth?: number
  // the edge the bars over the feed draw. a split view's detail column takes the
  // system's hard edge: its title row floats over the chat, and a soft fade
  // there leaves the title on bare text
  topEdge?: 'soft' | 'hard'
  sessionId: string
  onAnswer: (option: { label: string; index: number }) => void
  // carry on from before one of the person's messages, in a new chat
  onFork?: ForkChat
  topInset: number
  composerHeight: number
  // card plus hanging chrome. extra above the reserved card grows the footer
  // so shares stay above a taller composer without a second translate.
  composerOccupiedHeight?: number
  // legacy split controls need extra clearance; a measured glass composer
  // already includes all of its controls in composerHeight.
  composerClearance?: number
  // overview split: the resting reserve reaches from the screen bottom to the
  // seam. once focused, release that distance while the composer docks above
  // the keyboard. other surfaces omit this and keep one reserve.
  keyboardDockedComposerHeight?: number
  keyboardRestingLift?: number
  // a composer floating over the feed covers more of it as it grows, so the feed
  // rides up with it. a composer that pushes the pane edge instead passes false.
  followComposerGrowth?: boolean
  keyboardGap?: number
  // chat scrollback: older rows remain in Zero beyond the current window.
  // scrolling to the top calls onLoadOlder, which grows the window a page.
  hasMore?: boolean
  loadingOlder?: boolean
  onLoadOlder?: () => void
  scrollViewRef?: RefObject<unknown>
  // the overview keeps a few chats mounted. only the visible one owns the
  // conformance scroll driver, so a hidden chat cannot steal it on attach.
  conformanceDriver?: boolean
  // false when kept warm offscreen in the overview chat pager.
  active?: boolean
  // false while the session's Zero conversation is still doing its first sync.
  // a long session windows to the latest small page, but that initial pull still
  // takes a beat over the WS — show a spinner instead of a blank stage (the
  // empty state is for a loaded-but-empty session, not a pending first sync.
  loaded?: boolean
  // the floating pip renders a bounded tail of the newest rows instead of the
  // full list, because a transformed native scroll container keeps stale offsets.
  preview?: boolean
  onScrollY?: (y: number) => void
}) {
  const safeAreaInsets = useSafeAreaInsets()
  const feedTopPadding = topInset + safeAreaInsets.top + 24

  const shadowScheme = useShadowScheme()
  const density = useMacDensity()
  const compactMac = IS_MACOS && density === 'compact'
  const stageBg = groundColor ?? stageBodyBackground(shadowScheme)
  const readMentionRows = useOptionalSessionMentionRowsReader()
  const connection = useOptionalTeamMachineConnectionValue()
  const prefetchItem = useStableCallback((row: ChatRow) => {
    if (row.type === 'assistant' && row.text) {
      const mentionRows = row.text.includes('@') ? readMentionRows() : null
      const source = mentionRows ? linkifyMentions(row.text, mentionRows) : row.text
      if (!source.includes('tm-share://')) return { markdown: chatMarkdownPreamble(source) }
      return { markdown: sharedMarkdownParts(source).flatMap((part) =>
        part.type === 'text' ? [chatMarkdownPreamble(part.text)] : []
      ) }
    }
    if (
      row.type === 'attachment' && row.group.type === 'gallery' &&
      connection && cloudConnectionMode() !== 'edge'
    ) {
      return {
        images: row.group.items
          .map((item) => shareFileViewUrl(connection, item))
          .filter((url): url is string => !!url),
        imageSize: attachmentGalleryTileSize(row.group.items.length),
      }
    }
  })
  const access = useAccess()
  const chat = useMemo(
    // a phone keeps every call in line; desktop folds each finished turn
    () => buildSessionChatSegments(
      displayedActivity, awaiting, sessionLive,
      DESKTOP ? { lastTurnRunning: sessionLive && sessionWorking && !awaiting } : undefined,
      {
        omitLeadingDaySeparator: hasMore,
        sharing: grantsFor(access, sessionId).map(grant => ({
          ...grant, name: access.people.find(row => row.id === grant.person)?.name,
        })),
      },
    ),
    [access, awaiting, displayedActivity, hasMore, sessionId, sessionLive, sessionWorking]
  )
  const [toggledRowIds, setToggledRowIds] = useState(() => new Set<string>())
  // how many extra calls each open burst has revealed past its tail, and which
  // bursts are mid-reveal. above the list, keyed by row, so both survive the
  // row leaving the mounted range.
  const [earlierReveals, setEarlierReveals] = useState<ReadonlyMap<string, number>>(() => new Map())
  const [revealingEarlier, setRevealingEarlier] = useState<ReadonlySet<string>>(() => new Set())
  const revealingEarlierRef = useRef<Set<string>>(new Set())
  const liveKey = liveSlot?.id
  const predecessorRows = usePredecessorChatRows(sessionId, !hasMore, displayedActivity[0]?.tsMs)
  const listRows = useMemo(() => {
    const own = chat.timelineRows.filter((row) => !row.workId || toggledRowIds.has(row.workId))
    return rowsWithLiveReply(withPredecessorRows(predecessorRows, own), chat.pendingRows, liveSlot)
  }, [chat, liveSlot, predecessorRows, toggledRowIds])
  const rows = useStableChatRows(listRows)
  const trailingGroup = useMemo(() => trailingToolGroup(chat.timelineRows), [chat.timelineRows])
  // history stays collapsed. a tool group opens by default only when it is the
  // chat's last row or arrives while it is open, and once open it stays open
  // until the person closes it. rows written before the open are history even
  // when they sync in after a stale local window painted, so until a row newer
  // than the open lands, the last group is re-decided rather than kept.
  const [entry, setEntry] = useState<FeedEntry>()
  const nextEntry = nextFeedEntry({
    entry,
    sessionId,
    timelineRows: chat.timelineRows,
    pendingRows: chat.pendingRows,
    trailingGroup,
    liveSlotTsMs: liveSlot?.tsMs,
    loaded,
    now: nowMs(),
  })
  if (nextEntry !== entry) setEntry(nextEntry)
  // an open paints its settled layout: rows written before it, whether a stale
  // local window catching up or rows that arrived while away, land without
  // motion. the first row written since, or the person's own toggle, turns it on.
  const [touchedSession, setTouchedSession] = useState<string>()
  const motionLive = touchedSession === sessionId || (entry?.sessionId === sessionId && entry.live)
  const stopsActivity = useSessionStopsActivity(sessionId, trailingGroup?.seq, trailingGroup?.tsMs)
  // a tool group stops spinning as soon as its turn ends, before the state catches up
  const toolsRunning = sessionWorking && !stopsActivity
  const spinningGroup = toolsRunning ? trailingGroup?.id : undefined
  const shareItems = useHeldValue<ShareItem[]>((prev) => {
    const next: ShareItem[] = []
    for (const item of displayedActivity) {
      if (item.share) next.push(item.share)
    }
    if (next.length === 0) return EMPTY_SHARE_ITEMS
    if (prev && prev.length === next.length && prev.every((item, i) => item === next[i])) return prev
    return next
  }, [displayedActivity])
  const shareMap = useMemo(() => {
    if (shareItems.length === 0) return undefined
    const map = new Map<string, ShareItem>()
    for (const item of shareItems) map.set(item.id, item)
    return map
  }, [shareItems])
  const listRef = useRef<VirtualListHandle | null>(null)
  const conformanceDriverRef = useRef<ConformanceFeedDriver | null>(null)
  const occupiedExtra = Math.max(
    0,
    (composerOccupiedHeight ?? 0) - MOBILE_COMPOSER_RESERVED_HEIGHT
  )
  const composerReserve =
    composerHeight + MOBILE_COMPOSER_LIST_GAP + composerClearance + occupiedExtra
  const feedLift = useFeedLift({ followComposerGrowth, composerHeight, keyboardDockedComposerHeight, keyboardGap, keyboardRestingLift })
  const composerReserveHeight = useFeedReserve(composerReserve, composerClearance)
  // the keyboard lifts the feed's end by growing its tail, not by moving the list
  const reserveHeight = useMemo(
    () => Values.max(0, Values.subtract(composerReserveHeight, feedLift)),
    [composerReserveHeight, feedLift],
  )
  // the focused chat passes fresh inline callbacks on every tick. stabilize
  // them once here so row props (and memo) never see the churn.
  const stableOnAnswer = useStableCallback(onAnswer)
  // a failed or still-waiting send of the person's own carries Send Now /
  // Resend and Cancel / Delete on its long-press menu.
  const commands = useTeamMachineCommands()
  const stableOnResendMessage = useStableCallback((messageId: string, text: string) => {
    commands.resendMessage(sessionId, messageId, text)
  })
  const stableOnDeleteMessage = useStableCallback((messageId: string) => {
    commands.discardMessage(sessionId, messageId)
  })
  const stableOnForkMessage = useStableCallback((...args: Parameters<ForkChat>) => onFork?.(...args))
  const phone = One.platform === 'ios'
  const feedViewportHeightRef = useRef(0)
  const toggleRowDisclosure = useStableCallback((row: ChatRow) => {
    setTouchedSession(sessionId)
    setToggledRowIds((current) => {
      const next = new Set(current)
      const ids = rowDisclosureIds(row)
      const toggled = ids.some((id) => next.has(id))
      for (const id of ids) {
        if (toggled) next.delete(id)
        else next.add(id)
      }
      return next
    })
  })
  const revealEarlier = useStableCallback((row: ChatRow) => {
    if (revealingEarlierRef.current.has(row.id)) return
    setTouchedSession(sessionId)
    revealingEarlierRef.current.add(row.id)
    setRevealingEarlier(new Set(revealingEarlierRef.current))
    setTimeout(() => {
      startTransition(() => {
        revealingEarlierRef.current.delete(row.id)
        setRevealingEarlier(new Set(revealingEarlierRef.current))
        setEarlierReveals((current) => new Map(current).set(row.id, (current.get(row.id) ?? 0) + EARLIER_REVEAL_PAGE))
      })
    }, 320)
  })
  const atBottom = useValue(true)
  const draggingRef = useRef(false)
  const momentumRef = useRef(false)
  const feedContentHeightRef = useRef(0)
  const initialBackfillPagesRef = useRef(SESSION_FEED_INITIAL_BACKFILL_PAGES)
  const canRequestOlderRef = useRef(false)
  const olderRequestActivityCountRef = useRef<number | null>(null)
  const measuredRangeCount = useRef(SESSION_FEED_INITIAL_ROWS)
  const previousSampleRows = useRef(rows)
  const measuring = Boolean(getConformanceScenario())

  const requestOlder = useStableCallback((fillViewport = false) => {
    if (!active || !hasMore || loadingOlder || !onLoadOlder) return
    const latestActivity = latestActivityRef.current
    if (olderRequestActivityCountRef.current === latestActivity.length) return
    if (fillViewport) {
      if (!loaded || preview || displayedActivity !== latestActivity || initialBackfillPagesRef.current === 0) return
      const contentHeight = feedContentHeightRef.current
      const viewportHeight = feedViewportHeightRef.current
      const bottomInset = One.platform === 'ios' ? 0 : reserveHeight.get()
      if (contentHeight <= 0 || viewportHeight <= 0 || contentHeight + bottomInset + feedTopPadding > viewportHeight + 1) return
      initialBackfillPagesRef.current--
    } else if (!canRequestOlderRef.current) {
      return
    }
    canRequestOlderRef.current = false
    olderRequestActivityCountRef.current = latestActivity.length
    onLoadOlder()
  })

  useEffect(() => {
    if (!active || !loaded || preview || !hasMore || loadingOlder || initialBackfillPagesRef.current === 0) return
    // a short list can lay out at the same height after another page arrives.
    const frame = requestAnimationFrame(() => requestOlder(true))
    return () => cancelAnimationFrame(frame)
  }, [active, displayedActivity, hasMore, loaded, loadingOlder, preview, requestOlder])

  const onScrollBeginDrag = useCallback(() => {
    initialBackfillPagesRef.current = 0
    canRequestOlderRef.current = true
    olderRequestActivityCountRef.current = null
    draggingRef.current = true
    momentumRef.current = false
  }, [])
  const onScrollEndDrag = useCallback((velocityY = 0) => {
    draggingRef.current = false
    momentumRef.current = Math.abs(velocityY) > 0
  }, [])
  const onMomentumScrollEnd = useCallback(() => {
    momentumRef.current = false
    draggingRef.current = false
  }, [])
  // keep transport wakes running while scrolling an active transcript so remote
  // messages and receipts still arrive before release; non-transcript views
  // remain deferred until the scroll settles.
  const trackZeroScroll = useZeroScrollActivity(active)
  const updateFeedPosition = (y: number, followingEnd: boolean) => {
    atBottom.set(followingEnd)
    if (y > 128) canRequestOlderRef.current = true
    if (y <= 96 && !followingEnd) requestOlder()
  }
  const onFeedScroll = useStableCallback(({ phase, offset, velocity, content, viewport, followingEnd }: FeedScrollEvent) => {
    trackZeroScroll(phase)
    const y = offset.y + feedTopPadding
    feedViewportHeightRef.current = viewport.height
    switch (phase) {
      case 'drag-start':
        onScrollBeginDrag()
        return
      case 'drag-end':
        updateFeedPosition(y, followingEnd)
        onScrollEndDrag(velocity.y)
        return
      case 'momentum-start':
        momentumRef.current = true
        return
      case 'momentum-end':
        updateFeedPosition(y, followingEnd)
        onMomentumScrollEnd()
        return
      case 'scroll-to-top':
        // the status bar ride emits no drag or momentum.
        initialBackfillPagesRef.current = 0
        updateFeedPosition(y, followingEnd)
        canRequestOlderRef.current = true
        olderRequestActivityCountRef.current = null
        requestOlder()
        return
      case 'scroll':
        break
      default:
        return
    }
    onScrollY?.(y)
    updateFeedPosition(y, followingEnd)
    if (measuring) {
      const rebuilt = previousSampleRows.current !== rows
      previousSampleRows.current = rows
      recordFeedScrollSample({
        y,
        contentHeight: content.height,
        viewport: viewport.height,
        mounted: Math.min(measuredRangeCount.current, rows.length),
        total: rows.length,
        reserve: composerReserve,
        drag: draggingRef.current,
        mom: momentumRef.current,
        rebuilt,
      })
    }
  })
  const jumpToLatest = useStableCallback(() => {
    if (!listRef.current) return
    onMomentumScrollEnd()
    canRequestOlderRef.current = false
    atBottom.set(true)
    listRef.current.scrollToEnd({ animated: true })
  })
  // sending a message while scrolled up jumps to the bottom just like tapping the scroll-to-bottom button.
  useEffect(() => onSessionSend((sentSessionId) => {
    if (sentSessionId !== sessionId) return
    if (!atBottom.get()) jumpToLatest()
  }), [atBottom, jumpToLatest, sessionId])
  const recordViewportHeight = useCallback(({ height }: { height: number }) => {
    feedViewportHeightRef.current = height
    requestOlder(true)
  }, [requestOlder])
  const recordContentHeight = useStableCallback(({ height }: { height: number }) => {
    feedContentHeightRef.current = height
    requestOlder(true)
  })
  const onListRange = useStableCallback(({ first, end }: { first: number; end: number }) => {
    measuredRangeCount.current = end - first
  })
  const recordRowFrame = useStableCallback((index: number, { height }: { height: number }) => {
    const row = rows[index]
    if (!row || height <= 0) return
    recordFeedRowMeasured(row.id, height, row.type)
  })

  const attachScrollView = useCallback((node: VirtualListHandle | null) => {
    const previous = listRef.current
    listRef.current = node
    if (scrollViewRef) {
      if (node) scrollViewRef.current = node
      else if (scrollViewRef.current === previous) scrollViewRef.current = null
    }
    // the pip preview renders a second feed; only the full visible feed drives scroll.
    if (!getConformanceScenario() || preview) return
    if (!node || !conformanceDriver) {
      if (conformanceDriverRef.current) {
        releaseConformanceFeedDriver(conformanceDriverRef.current)
        conformanceDriverRef.current = null
      }
      return
    }
    const next: ConformanceFeedDriver = {
      scrollTo: (y: number, animated: boolean) => listRef.current?.scrollTo({ y, animated }),
      beginDrag: () => onScrollBeginDrag(),
      endDrag: () => onScrollEndDrag(),
      endMomentum: () => onMomentumScrollEnd(),
    }
    conformanceDriverRef.current = next
    registerConformanceFeedDriver(next)
  }, [conformanceDriver, onMomentumScrollEnd, onScrollBeginDrag, onScrollEndDrag, preview, scrollViewRef])

  // first-sync spinner: while Zero is still pulling an existing session's window
  // from the server and we have nothing to show yet, a spinner beats the blank stage.
  // pending launches show their own ready-to-compose state until Zero arrives.
  const pendingLaunch = usePendingSessionLaunch(sessionId)
  const pendingHandoff = usePendingHandoff(sessionId)
  const anchor = useChatAnchorReveal({
    sessionId: preview || !active ? '' : sessionId,
    rows,
    loaded,
    hasMore: !!hasMore,
    loadingOlder: !!loadingOlder,
    onLoadOlder,
    listRef,
  })
  const highlightId = anchor.highlightId
  const [rowFlagsStore] = useState(
    () => new FeedRowFlagsStore({
      liveKey,
      spinningGroup,
      toggledRowIds,
      entry,
      earlierReveals,
      revealingEarlier,
      highlightId,
      shares: shareMap,
    }),
  )
  const initialRowCount = phone || IS_MOBILE
    ? MOBILE_SESSION_FEED_INITIAL_ROWS
    : IS_MACOS
      ? MAC_SESSION_FEED_INITIAL_ROWS
      : SESSION_FEED_INITIAL_ROWS
  rowFlagsStore.stage({
    liveKey,
    spinningGroup,
    toggledRowIds,
    entry,
    earlierReveals,
    revealingEarlier,
    highlightId,
    shares: shareMap,
  })
  useLayoutEffect(
    () => rowFlagsStore.publish(),
    [earlierReveals, entry, highlightId, liveKey, revealingEarlier, rowFlagsStore, shareMap, spinningGroup, toggledRowIds],
  )

  const renderItem = useCallback((row: ChatRow) => (
    <TranscriptRow
      row={row}
      compactMac={compactMac}
      rowFlagsStore={rowFlagsStore}
      sessionId={sessionId}
      onToggleDisclosure={toggleRowDisclosure}
      onRevealEarlier={revealEarlier}
      onAnswer={stableOnAnswer}
      onResendMessage={stableOnResendMessage}
      onDeleteMessage={stableOnDeleteMessage}
      onForkMessage={onFork ? stableOnForkMessage : undefined}
    />
  ), [compactMac, onFork, revealEarlier, rowFlagsStore, sessionId, stableOnAnswer, stableOnDeleteMessage, stableOnForkMessage, stableOnResendMessage, toggleRowDisclosure])
  const listContentStyle = useMemo(() => contentMaxWidth
    ? { ...feedContentStyle, width: '100%', maxWidth: contentMaxWidth, alignSelf: 'center' }
    : feedContentStyle, [contentMaxWidth])
  const anchorState = anchor.state
  const retryAnchor = anchor.retry
  const listHeader = useMemo(() => (
    <div {...feedTopSpacer}>
      {anchorState === 'unavailable' ? (
        <div {...anchorNotice} role="status">
          <span>That message is older than this chat can load</span>
          <span {...anchorRetry} role="button" onClick={retryAnchor}>Retry</span>
        </div>
      ) : null}
      {loadingOlder ? (
        <div {...loadingOlderPill} role="progressbar" aria-label="Loading earlier messages">
          <LoadingSurface style={{ width: '100%', height: '100%' }} />
        </div>
      ) : null}
    </div>
  ), [anchorState, loadingOlder, retryAnchor])
  const rawActiveTools = useMemo(() => extractActiveTools(rows, toolsRunning), [rows, toolsRunning])
  const activeTools = useHeldValue<readonly ActiveToolItem[]>(
    (previous) => (previous && sameActiveTools(previous, rawActiveTools) ? previous : rawActiveTools),
    [rawActiveTools],
  )
  const { wide: workspaceWide } = useWorkspaceInsets()
  const showFeedSharesFooter = IS_MOBILE || !workspaceWide
  const listFooter = useMemo(() => (
    <div {...column}>
      <RowsRenderedMark sessionId={sessionId} />
      {pendingHandoff ? <PendingHandoffRow handoff={pendingHandoff} /> : null}
      {quickReplies?.length && onPickQuickReply ? (
        <MobileComposerQuickReplies replies={quickReplies} onPick={onPickQuickReply} />
      ) : null}
      {tail}
      {sessionWorking && sessionId ? <ThoughtLine sessionId={sessionId} /> : null}
      {showFeedSharesFooter ? (
        <RecentSharesRow items={shareItems} sessionId={sessionId} working={sessionWorking} activeTools={activeTools} onOpenBoard={onOpenBoard} />
      ) : null}
    </div>
  ), [activeTools, onOpenBoard, onPickQuickReply, pendingHandoff, quickReplies, sessionId, shareItems, showFeedSharesFooter, tail, sessionWorking])

  if (pendingLaunch && (!pendingLaunch.projected || ((IS_WEB || IS_MACOS) && !loaded)) && rows.length === 0) {
    return (
      <PendingChatState
        launch={pendingLaunch}
        topInset={feedTopPadding}
        bottomInset={composerReserve}
        bottomReserve={reserveHeight}
        ground={stageBg}
      />
    )
  }
  const isPendingPlaceholder = sessionId.startsWith('pending-session-')
  if (!loaded && displayedActivity.length === 0 && !isPendingPlaceholder) {
    return active ? (
      <ConversationLoading
        ground={stageBg}
        topPadding={feedTopPadding}
        bottomInset={composerReserve}
        bottomReserve={reserveHeight}
        maxWidth={contentMaxWidth}
      />
    ) : null
  }

  if (preview) {
    return (
      <SessionFeedImageGallery rows={rows}>
        <div {...previewStage} style={{ backgroundColor: stageBg }}>
          <PreviewTailRows rows={rows} liveKey={liveKey} itemKey={itemKey} spinningGroup={spinningGroup} onAnswer={stableOnAnswer} compactMac={compactMac} />
        </div>
      </SessionFeedImageGallery>
    )
  }

  return (
    <FeedMotionLive.Provider value={motionLive}>
      <SessionFeedImageGallery rows={rows}>
        <div {...feedStage} style={{ backgroundColor: stageBg }}>
          <FeedEventDetailSheet />
          {/* the bars over the feed fade it softly, like Messages, unless the
              caller asks for the hard edge a split view's detail column draws. */}
          <TranscriptList
            key={sessionId}
            reserve={reserveHeight}
            restingReserve={composerReserve}
            topInset={feedTopPadding}
            data-testid="session-feed"
            data-one-id="session-feed"
            ref={attachScrollView}
            items={rows}
            itemKey={itemKey}
            renderItem={renderItem}
            {...SESSION_FEED_MEASUREMENT}
            initialRowCount={initialRowCount}
            prefetchItem={IS_MOBILE || IS_MACOS ? prefetchItem : undefined}
            prefetchLookahead={IS_MACOS ? MAC_SESSION_FEED_PREFETCH_LOOKAHEAD : undefined}
            followEnd={tailThreshold}
            motion={active && loaded ? motionLive ? feedMotion : stillMotion : undefined}
            onRange={measuring ? onListRange : undefined}
            onRowFrame={measuring ? recordRowFrame : undefined}
            onScroll={onFeedScroll}
            scrollEventThrottle={IS_MACOS && !measuring ? 32 : phone && !measuring ? 48 : undefined}
            onViewportLayout={recordViewportHeight}
            onContentLayout={recordContentHeight}
            keyboardDismissMode="interactive"
            edgeEffects={topEdge === 'hard' ? HARD_TOP_EDGE : SOFT_TOP_EDGE}
            showsScrollIndicator={false}
            style={listStyle}
            contentStyle={listContentStyle}
            header={listHeader}
            footer={listFooter}
          />
          <JumpToLatest
            atBottom={atBottom}
            bottom={composerHeight + occupiedExtra + JUMP_TO_LATEST_GAP}
            onPress={jumpToLatest}
          />
        </div>
      </SessionFeedImageGallery>
    </FeedMotionLive.Provider>
  )
})

type StreamingReply = NonNullable<ReturnType<typeof useSessionStreaming>>
type LiveAssistantRow = Extract<ChatRow, { type: 'assistant' }>
type LiveReplyStore = {
  subscribe: (listener: () => void) => () => void
  getRow: () => LiveAssistantRow | undefined
}
const noopSubscribe = () => () => {}
const noopLiveRow = (): LiveAssistantRow | undefined => undefined
const LiveReplyStoreContext = createContext<LiveReplyStore | undefined>(undefined)

function PreviewTailRows({
  rows,
  liveKey,
  itemKey,
  spinningGroup,
  onAnswer,
  compactMac,
}: {
  rows: ChatRow[]
  liveKey?: string
  itemKey: (row: ChatRow) => string
  spinningGroup?: string
  onAnswer: (option: { label: string; index: number }) => void
  compactMac: boolean
}) {
  const liveRow = useLiveStreamingRow(Boolean(liveKey))
  const tailRows = rows.slice(-3)
  return tailRows.map((item) => (
    <div {...column} key={itemKey(item)}>
      {item.id === liveKey
        ? liveRow && renderChatRow(liveRow, onAnswer, { compactMac, streaming: true })
        : renderChatRow(item, onAnswer, { compactMac, keepSpinning: item.id === spinningGroup })}
    </div>
  ))
}

function useLiveStreamingRow(enabled: boolean): LiveAssistantRow | undefined {
  const store = useContext(LiveReplyStoreContext)
  return useSyncExternalStore(
    enabled && store ? store.subscribe : noopSubscribe,
    enabled && store ? store.getRow : noopLiveRow,
    noopLiveRow,
  )
}

type DraftCell = { slot: LiveAssistantRow; reply: StreamingReply; afterSeq: number; finalized?: boolean }
type ReplyHandoff = {
  activity: ActivityItem[]
  stream?: StreamingReply
  draft?: DraftCell
  nextKey: number
  aliases: ReadonlyMap<number, string>
}

function useReplyHandoff(activity: ActivityItem[], stream: StreamingReply | undefined) {
  const [state, setState] = useState<ReplyHandoff>(() => ({ activity, nextKey: 0, aliases: new Map() }))
  const { draft } = state
  useEffect(() => {
    if (stream || !draft || draft.finalized) return
    // the draft close and the persisted reply are delivered by separate tailers.
    const timer = setTimeout(() => {
      setState((current) => current.draft === draft ? { ...current, draft: undefined } : current)
    }, 650)
    return () => clearTimeout(timer)
  }, [draft, stream])

  const needsActivityScan = Boolean(draft && !draft.finalized && state.activity !== activity)
  const streamChanged = state.stream !== stream
  if (needsActivityScan || streamChanged) {
    let { aliases, draft: nextDraft, nextKey } = state
    if (needsActivityScan && nextDraft && !nextDraft.finalized) {
      const text = nextDraft.reply.text.trim()
      const { afterSeq, reply: { turnId } } = nextDraft
      const matches = activity.filter((item) => {
        if (item.kind !== 'assistant' || item.streaming || (item.seq ?? 0) <= afterSeq ||
            (turnId && item.turnId && item.turnId !== turnId)) return false
        const body = item.body?.trim()
        return body === text || (text.length >= 32 && body?.startsWith(text))
      })
      const match = matches.length === 1 ? matches[0] : undefined
      if (match?.seq !== undefined) {
        aliases = new Map(aliases).set(match.seq, nextDraft.slot.id)
        nextDraft = { ...nextDraft, finalized: true }
      }
    }
    if (stream && streamChanged) {
      nextDraft = nextDraft && state.stream && nextDraft.reply.turnId === stream.turnId &&
        stream.text.startsWith(nextDraft.reply.text) ? { ...nextDraft, reply: stream } : {
        slot: { type: 'assistant', id: `assistant:draft:${nextKey++}`, tsMs: stream.tsMs, text: '' },
        reply: stream,
        afterSeq: activity.reduce((last, item) => Math.max(last, item.seq ?? 0), 0),
      }
    }
    setState({ activity, stream, draft: nextDraft, nextKey, aliases })
  }
  return { draft: draft?.finalized ? undefined : draft, aliases: state.aliases }
}

type SessionFeedProps = Omit<
  ComponentProps<typeof SessionFeedBody>,
  'displayedActivity' | 'latestActivityRef' | 'liveSlot' | 'itemKey'
> & { activity: ActivityItem[] }

function SessionFeedStream({ activity: latestActivity, loadingOlder, ...rest }: SessionFeedProps) {
  const latestActivityRef = useLatestRef(latestActivity)
  const page = useMemo(() => ({ activity: latestActivity, loadingOlder }), [latestActivity, loadingOlder])
  const { activity, loadingOlder: displayedLoading } = useDeferredValue(page)
  const stream = useSessionStreaming(rest.sessionId)
  const { draft, aliases } = useReplyHandoff(activity, stream?.text.trim() ? stream : undefined)
  const eventGroupKeyAliases = useRef(new Map<string, string>())
  const itemKey = useCallback((row: ChatRow) => {
    if (row.id.startsWith('predecessor:')) return row.id
    if (row.type === 'assistant' && row.seq !== undefined) {
      return aliases.get(row.seq) ?? row.id
    }
    if (row.type === 'eventGroup' && row.disclosureIds) {
      for (const candidate of row.disclosureIds) {
        const pinned = eventGroupKeyAliases.current.get(candidate)
        if (pinned) return pinned
      }
      eventGroupKeyAliases.current.set(row.id, row.id)
    }
    return row.id
  }, [aliases])
  const reply = draft?.reply
  const liveRow = useMemo(() => reply?.text.trim() ? streamingChatRow(reply) : undefined, [reply])
  const [liveStore] = useState(() => {
    let row = liveRow
    let published = liveRow
    const listeners = new Set<() => void>()
    return {
      subscribe(listener: () => void) {
        listeners.add(listener)
        return () => {
          listeners.delete(listener)
        }
      },
      getRow: () => row,
      // staged during render so a newly mounted live row paints its first chunk on frame 1
      // instead of committing an empty zero-height slot before layout effects publish.
      stage(next: LiveAssistantRow | undefined) {
        row = next
      },
      publish() {
        if (published === row) return
        published = row
        for (const listener of [...listeners]) listener()
      },
    }
  })
  liveStore.stage(liveRow)
  useLayoutEffect(() => {
    liveStore.publish()
  }, [liveRow, liveStore])
  return (
    <LiveReplyStoreContext.Provider value={liveStore}>
      <SessionFeedBody
        {...rest}
        latestActivityRef={latestActivityRef}
        displayedActivity={activity}
        loadingOlder={displayedLoading}
        liveSlot={draft?.slot}
        itemKey={itemKey}
      />
    </LiveReplyStoreContext.Provider>
  )
}

function ConversationLoading({
  ground,
  topPadding,
  bottomInset,
  bottomReserve,
  maxWidth,
}: {
  ground?: string
  topPadding: number
  bottomInset: number
  bottomReserve: Value<number>
  maxWidth?: number
}) {
  return (
    <CenteredChatStage
      topInset={topPadding}
      bottomInset={bottomInset}
      bottomReserve={bottomReserve}
      ground={ground}
      testId="session-feed-loading"
    >
      <PlaceholderLines widths={CONVERSATION_PLACEHOLDER_LINES} height={12} gap={10} surfaceHeight={84} style={maxWidth ? { maxWidth, marginInline: -6 } : { maxWidth: 320 }} />
    </CenteredChatStage>
  )
}

const emptyOpeningActivity: ActivityItem[] = []

function OpeningSessionFeed(props: SessionFeedProps) {
  const { loaded = true } = props
  const [revealed, setRevealed] = useState(loaded)
  if (loaded && !revealed) setRevealed(true)
  if (revealed) return <SessionFeedStream key="ready" {...props} loaded />
  return <SessionFeedStream {...props} activity={emptyOpeningActivity} loaded={false} />
}

export const SessionFeed = memo(function SessionFeed({
  animateOpening,
  ...props
}: SessionFeedProps & { animateOpening?: boolean }) {
  if (animateOpening) return <OpeningSessionFeed key={props.sessionId} {...props} />
  return <SessionFeedStream key={props.sessionId} {...props} />
})

// keep unchanged rows and the list that owns them stable through feed updates.
function useStableChatRows(rows: ChatRow[]): ChatRow[] {
  return useHeldValue<{ rows: ChatRow[]; byId: Map<string, ChatRow> }>((cache) => {
    const previous = cache?.rows ?? rows
    let next = previous.length === rows.length ? undefined : new Array<ChatRow>(rows.length)
    for (let index = 0; index < rows.length; index++) {
      const row = rows[index]!
      const old = cache?.byId.get(row.id)
      const stableRow = old && (old === row || sameChatRow(old, row)) ? old : row
      if (!next && stableRow !== previous[index]) next = previous.slice(0, index)
      if (next) next[index] = stableRow
    }
    if (!next && cache) return cache
    const stableRows = next ?? rows
    const byId = new Map<string, ChatRow>()
    for (const row of stableRows) byId.set(row.id, row)
    return { rows: stableRows, byId }
  }, [rows]).rows
}

function sameChatRow(prev: ChatRow, next: ChatRow): boolean {
  if (prev.type !== next.type || prev.id !== next.id) return false
  if (prev.daySeparator !== next.daySeparator || (prev.workId ?? null) !== (next.workId ?? null)) return false
  if (prev.tsMs !== next.tsMs || (prev.seq ?? null) !== (next.seq ?? null)) return false
  switch (prev.type) {
    case 'assistant':
      return next.type === 'assistant' && prev.text === next.text
    case 'user':
      return next.type === 'user'
        && prev.text === next.text
        && prev.rawText === next.rawText
        && prev.question === next.question
        && (prev.status ?? null) === (next.status ?? null)
        && (prev.statusDetail ?? null) === (next.statusDetail ?? null)
        && prev.task?.id === next.task?.id
        && prev.task?.title === next.task?.title
        && sameSender(prev.sender, next.sender)
    case 'handoff':
      return next.type === 'handoff'
        && prev.from.label === next.from.label && prev.from.harness === next.from.harness
        && prev.to.label === next.to.label && prev.to.harness === next.to.harness
    case 'plan':
      return next.type === 'plan'
        && prev.steps.length === next.steps.length
        && prev.steps.every((step, index) => step.title === next.steps[index]!.title && step.status === next.steps[index]!.status)
    case 'question':
      return next.type === 'question'
        && prev.answerable === next.answerable
        && (prev.answerStatus ?? null) === (next.answerStatus ?? null)
        && sameQuestionItem(prev.item, next.item)
    case 'eventGroup': {
      if (next.type !== 'eventGroup') return false
      if (
        prev.summary !== next.summary
        || prev.failure !== next.failure
        || prev.totalCount !== next.totalCount
        || prev.hiddenCount !== next.hiddenCount
        || prev.anyError !== next.anyError
        || prev.anyRunning !== next.anyRunning
      ) return false
      if ((prev.disclosureIds?.join('\0') ?? prev.id) !== (next.disclosureIds?.join('\0') ?? next.id)) return false
      if (prev.items.length !== next.items.length || prev.allItems.length !== next.allItems.length) return false
      return prev.allItems.every((item, index) => {
        const other = next.allItems[index]
        return other !== undefined
          && item.id === other.id
          && item.kind === other.kind
          && item.title === other.title
          && (item.body ?? '') === (other.body ?? '')
          && (item.status ?? '') === (other.status ?? '')
          && (item.statusDetail ?? '') === (other.statusDetail ?? '')
      })
    }
    case 'notice':
      return next.type === 'notice' && prev.text === next.text && prev.detail === next.detail
    case 'work':
      return next.type === 'work' && prev.label === next.label && prev.summary === next.summary
    case 'attachment':
      return next.type === 'attachment'
        && attachmentGroupRenderKey(prev.group) === attachmentGroupRenderKey(next.group)
    case 'fleet':
      return next.type === 'fleet'
        && prev.chips.length === next.chips.length
        && prev.chips.every((chip, index) => {
          const other = next.chips[index]
          return other !== undefined
            && chip.id === other.id
            && chip.label === other.label
            && chip.verb === other.verb
            && chip.target === other.target
            && chip.modelHint === other.modelHint
            && chip.command === other.command
            && chip.running === other.running
            && chip.error === other.error
        })
  }
}

function sameSender(a: ActivityItem['sender'], b: ActivityItem['sender']): boolean {
  if (a === b) return true
  if (!a || !b || a.kind !== b.kind) return false
  if (a.kind === 'principal' && b.kind === 'principal') {
    return a.actor_kind === b.actor_kind && a.id === b.id && (a.label ?? null) === (b.label ?? null)
  }
  if (a.kind === 'system' && b.kind === 'system') return a.component === b.component
  if (a.kind === 'external' && b.kind === 'external') {
    return a.source === b.source && (a.signal ?? null) === (b.signal ?? null)
  }
  return false
}

function sameQuestionItem(a: ActivityItem, b: ActivityItem): boolean {
  if (a === b) return true
  if (a.id !== b.id || (a.title ?? '') !== (b.title ?? '') || (a.body ?? '') !== (b.body ?? '')) return false
  const aOptions = a.options ?? []
  const bOptions = b.options ?? []
  if (aOptions.length !== bOptions.length || aOptions.some((option, index) => option !== bOptions[index])) return false
  const aDetails = a.optionDetails ?? []
  const bDetails = b.optionDetails ?? []
  if (aDetails.length !== bDetails.length) return false
  return aDetails.every((option, index) => {
    const other = bDetails[index]
    return other !== undefined
      && option.label === other.label
      && (option.description ?? '') === (other.description ?? '')
  })
}

const TranscriptRow = memo(function TranscriptRow({
  row,
  compactMac,
  rowFlagsStore,
  sessionId,
  onToggleDisclosure,
  onRevealEarlier,
  onAnswer,
  onResendMessage,
  onDeleteMessage,
  onForkMessage,
}: {
  row: ChatRow
  compactMac: boolean
  rowFlagsStore: FeedRowFlagsStore
  sessionId?: string
  onToggleDisclosure: (row: ChatRow) => void
  onRevealEarlier: (row: ChatRow) => void
  onAnswer: (option: { label: string; index: number }) => void
  onResendMessage?: (messageId: string, text: string) => void
  onDeleteMessage?: (messageId: string) => void
  onForkMessage?: ForkChat
}) {
  const readFlags = useCallback(
    () => rowFlagsBitmask(row, rowFlagsStore.current),
    [row, rowFlagsStore],
  )
  const flags = useSyncExternalStore(rowFlagsStore.subscribe, readFlags, readFlags)
  const isLive = (flags & 1) !== 0
  const keepSpinning = (flags & 2) !== 0
  const disclosed = (flags & 4) !== 0
  const revealingEarlier = (flags & 8) !== 0
  const highlighted = (flags & 16) !== 0
  const earlierRevealed = flags >>> 5
  const needsShares = row.type === 'assistant' && (isLive || row.text.includes('tm-share://'))
  const readShares = useCallback(
    () => (needsShares ? rowFlagsStore.current.shares : undefined),
    [needsShares, rowFlagsStore],
  )
  const shares = useSyncExternalStore(rowFlagsStore.subscribe, readShares, readShares)
  const liveRow = useLiveStreamingRow(isLive)
  const activeRow = isLive ? liveRow : row
  const toggleDisclosure = useCallback(() => onToggleDisclosure(row), [onToggleDisclosure, row])
  const revealEarlierRow = useCallback(() => onRevealEarlier(row), [onRevealEarlier, row])
  if (!activeRow) return null
  const content = renderChatRow(activeRow, onAnswer, {
    compactMac,
    sessionId,
    shares,
    onResend: onResendMessage,
    onDelete: onDeleteMessage,
    onFork: onForkMessage,
    showAssistantActions: !isLive,
    disclosed,
    keepSpinning,
    onToggleDisclosure: toggleDisclosure,
    earlierRevealed,
    revealingEarlier,
    onRevealEarlier: revealEarlierRow,
    streaming: isLive,
  })
  let rendered: ReactNode
  switch (activeRow.type) {
    case 'assistant':
      // finishing keeps the row mounted and springs its last block and action bar in
      rendered = (
        <UI.VirtualList.ItemTransition layoutKey={`${isLive}:${activeRow.text}`} resize={feedTransition}>
          {content}
        </UI.VirtualList.ItemTransition>
      )
      break
    case 'eventGroup':
    case 'notice':
    case 'work':
      rendered = (
        <FeedItemTransition layoutKey={disclosed ? earlierRevealed + 1 : 0} anchor="reveal">
          {content}
        </FeedItemTransition>
      )
      break
    default:
      rendered = content
  }
  return highlighted ? <div {...anchorHighlight}>{rendered}</div> : rendered
})

// renders after every row subtree above it, so its mark ends the JS render of the open commit
function RowsRenderedMark({ sessionId }: { sessionId: string | undefined }) {
  if (sessionId) markChatMilestone(sessionId, 'rowsRendered')
  return null
}

// the runs a respawn took over from read above this run's history; the day
// label is not repeated across the handoff seam.
function withPredecessorRows(predecessors: readonly ChatRow[], own: ChatRow[]): ChatRow[] {
  if (predecessors.length === 0) return own
  const [first, ...rest] = own
  const lastDay = [...predecessors].reverse().find((row) => row.daySeparator != null)?.daySeparator
  const sameDay = first?.daySeparator != null && lastDay != null &&
    new Date(first.daySeparator).toDateString() === new Date(lastDay).toDateString()
  return [...predecessors, ...(first ? [sameDay ? { ...first, daySeparator: undefined } : first, ...rest] : [])]
}

function isRowDisclosed(row: ChatRow, toggledRowIds: ReadonlySet<string>, entry: FeedEntry | undefined): boolean {
  const ids = rowDisclosureIds(row)
  const toggled = ids.some((id) => toggledRowIds.has(id))
  if (!entry || !isRowAutoDisclosed(row)) return toggled
  if (
    !ids.some((id) => entry.opened.has(id)) &&
    row.tsMs > entry.after
  ) {
    for (const id of ids) entry.opened.add(id)
  }
  return ids.some((id) => entry.opened.has(id)) !== toggled
}

export function renderChatRow(
  item: ChatRow,
  onAnswer: (option: { label: string; index: number }) => void,
  messageActions: {
    compactMac: boolean
    sessionId?: string
    shares?: ReadonlyMap<string, ShareItem>
    onResend?: (messageId: string, text: string) => void
    onDelete?: (messageId: string) => void
    onFork?: ForkChat
    showAssistantActions?: boolean
    disclosed?: boolean
    keepSpinning?: boolean
    onToggleDisclosure?: () => void
    earlierRevealed?: number
    revealingEarlier?: boolean
    onRevealEarlier?: () => void
    streaming?: boolean
  }
) {
  // the chat's opening time and who started it are one line, not a label above a notice
  const startLine = item.type === 'notice' && item.daySeparator !== undefined && isSpawnNotice(item.text)
  return (
    <div {...(item.workId && (IS_WEB || IS_MACOS) ? workChild : feedRowColumn)} data-testid={`session-feed-row:${item.id}`}>
      {startLine ? (
        <ChatStartSeparator sessionId={messageActions.sessionId} timestamp={item.daySeparator!} />
      ) : item.daySeparator !== undefined ? <ChatDateSeparator timestamp={item.daySeparator} /> : null}
      <RowBoundary>
        {item.type === 'user' ? (
          <UserRow
            item={item}
            onResend={messageActions.onResend}
            onDelete={messageActions.onDelete}
            onFork={messageActions.onFork}
            expanded={messageActions.disclosed === true}
            onToggleExpanded={messageActions.onToggleDisclosure}
          />
        ) : item.type === 'assistant' ? (
          <AssistantRow
            id={item.id}
            sessionId={messageActions.sessionId}
            shares={messageActions.shares}
            text={item.text}
            tsMs={item.tsMs}
            compactMac={messageActions.compactMac}
            showActions={messageActions.showAssistantActions === true}
            revealed={messageActions.disclosed === true}
            onToggleRevealed={messageActions.onToggleDisclosure}
            streaming={messageActions.streaming === true}
          />
        ) : item.type === 'question' ? (
          <QuestionRow
            item={item.item}
            answerable={item.answerable}
            answerStatus={item.answerStatus}
            onAnswer={onAnswer}
          />
        ) : item.type === 'plan' ? (
          <PlanRow steps={item.steps} />
        ) : item.type === 'handoff' ? (
          <HandoffDividerRow from={item.from} to={item.to} tsMs={item.tsMs} />
        ) : item.type === 'notice' ? (
          item.sharing ? <SharingDivider text={item.text} /> : startLine ? null : isSpawnNotice(item.text) ? (
            <SpawnNoticeRow
              sessionId={messageActions.sessionId}
              text={item.text}
              tsMs={item.tsMs}
              expanded={messageActions.disclosed === true}
              onToggleExpanded={messageActions.onToggleDisclosure}
            />
          ) : <NoticeRow
            text={item.text}
            tsMs={item.tsMs}
            detail={item.detail}
            goal={item.goal}
            expanded={messageActions.disclosed === true}
            onToggleExpanded={messageActions.onToggleDisclosure}
          />
        ) : item.type === 'eventGroup' ? (
          <FeedItemTransition layoutKey={item.totalCount}>
            <EventGroupRow
              row={item}
              sessionId={messageActions.sessionId}
              keepSpinning={messageActions.keepSpinning === true}
              expanded={messageActions.disclosed === true}
              onToggleExpanded={messageActions.onToggleDisclosure}
              earlierRevealed={messageActions.earlierRevealed ?? 0}
              revealingEarlier={messageActions.revealingEarlier === true}
              onRevealEarlier={messageActions.onRevealEarlier}
            />
          </FeedItemTransition>
        ) : item.type === 'work' ? (
          <WorkRow
            row={item}
            expanded={messageActions.disclosed === true}
            onToggleExpanded={messageActions.onToggleDisclosure}
          />
        ) : item.type === 'fleet' ? (
          <FleetRow
            row={item}
            sessionId={messageActions.sessionId}
            disclosed={messageActions.disclosed === true}
            onToggleRowDisclosure={messageActions.onToggleDisclosure}
          />
        ) : item.type === 'attachment' ? (
          <AttachmentRow group={item.group} />
        ) : null}
      </RowBoundary>
    </div>
  )
}

// a chat with a parent was started by that agent; one without was started by a person.
function useChatStarter(sessionId?: string) {
  const { session } = useSession(sessionId)
  const parentId = session?.parent_id?.trim() || undefined
  const { session: parent } = useSession(parentId)
  return !session ? undefined : !parentId ? 'you' : parent ? sessionDisplaySlug(parent) : undefined
}

function SpawnNoticeRow({ sessionId, ...props }: {
  sessionId?: string
  text: string
  tsMs: number
  expanded?: boolean
  onToggleExpanded?: () => void
}) {
  return <NoticeRow {...props} starter={useChatStarter(sessionId)} />
}

function ChatStartSeparator({ sessionId, timestamp }: { sessionId?: string; timestamp: number }) {
  return <ChatDateSeparator timestamp={timestamp} starter={useChatStarter(sessionId)} />
}

const NoticeRow = memo(function NoticeRow({
  text,
  tsMs,
  starter,
  detail: eventDetail,
  goal,
  expanded,
  onToggleExpanded,
}: {
  text: string
  tsMs: number
  starter?: string
  detail?: string
  goal?: 'met' | 'open'
  expanded?: boolean
  onToggleExpanded?: () => void
}) {
  const time = clockTime(tsMs)
  const { label, meta, detail } = eventDetail === undefined
    ? noticeParts(text, time, starter)
    : { label: text, meta: goal ? !expanded && eventDetail : time, detail: eventDetail }
  const spokenLabel = meta ? `${label} ${meta}` : label
  const expandable = !!detail && !!onToggleExpanded
  const Header = expandable && eventDetail !== undefined ? UI.Button : 'div'
  const GoalGlyph = PLAN_ICON[goal === 'met' ? 'done' : 'active']
  const isEnded = /^(?:session )?ended\b/i.test(label)
  const isResumed = /^resumed\b/i.test(label)
  return (
    <div {...sessionFeedNotice} data-testid="session-feed-notice">
      <Header
        {...(expandable ? pressableActivityHeader : activityHeader)}
        role={expandable ? 'button' : undefined}
        aria-label={expandable ? `${expanded ? 'Collapse' : 'Expand'} event: ${spokenLabel}` : spokenLabel}
        aria-expanded={expandable ? !!expanded : undefined}
        onClick={expandable ? onToggleExpanded : undefined}
      >
        {expandable && !goal ? (
          <DisclosureChevron expanded={!!expanded} />
        ) : (
          <div {...eventIcon}>
            {goal ? (
              <GoalGlyph size={EVENT_CHEVRON_SIZE} color="color8" />
            ) : isEnded ? (
              <Square size={10.5} color="color8" />
            ) : isResumed ? (
              <Play size={10.5} color="color8" />
            ) : (
              <Bell size={11.5} color="color8" />
            )}
          </div>
        )}
        <span {...activityLabel}>
          {label}{meta ? <span {...activityAnnotation}>{` ${meta}`}</span> : null}
        </span>
      </Header>
      {expandable ? (
        <DisclosureDetails expanded={!!expanded}>
          <MessageMenu text={eventDetail ?? text}>
            <ClampedDetail text={detail ?? ''}>
              {(shown) => (
                <span className={eventDetail === undefined ? noticeDetail.className : `${noticeSummary.className} tm-wrap-long-tokens`}>
                  {shown}
                </span>
              )}
            </ClampedDetail>
          </MessageMenu>
        </DisclosureDetails>
      ) : null}
    </div>
  )
})

const AssistantRow = memo(function AssistantRow({
  id,
  sessionId,
  shares,
  text,
  tsMs,
  compactMac,
  showActions,
  revealed,
  onToggleRevealed,
  streaming = false,
}: {
  id: string
  sessionId?: string
  shares?: ReadonlyMap<string, ShareItem>
  text: string
  tsMs: number
  compactMac: boolean
  showActions: boolean
  revealed: boolean
  onToggleRevealed?: () => void
  streaming?: boolean
}) {
  const actions = showActions && (revealed || text.length >= 240 || (text.match(/[.!?](\s|$)/g)?.length ?? 0) >= 3 || hasChatMarkdownBlock(text))
    ? <AssistantMessageActions messageId={id} text={text} tsMs={tsMs} />
    : null
  const markdown = <AssistantMarkdown text={text} streaming={streaming} compact={compactMac} allowBlocks messageId={id} sessionId={sessionId} shares={shares} bleed={IS_MOBILE ? CHAT_ROW_INSET : undefined} />

  return (
    <div {...assistantRowColumn} onClick={onToggleRevealed}>
      {markdown}
      {IS_MACOS && actions ? <div {...macMessageMeta}>{actions}</div> : actions}
    </div>
  )
})

// a burst of tool calls reads as one sentence ("Ran 4 commands, edited 2
// files"). open, it shows the latest calls with an earlier count above them;
// tap the header to toggle, tap a call for its full command.
const EventGroupRow = memo(function EventGroupRow({
  row,
  sessionId,
  expanded,
  keepSpinning,
  onToggleExpanded,
  earlierRevealed,
  revealingEarlier,
  onRevealEarlier,
}: {
  row: Extract<ChatRow, { type: 'eventGroup' }>
  sessionId?: string
  expanded: boolean
  keepSpinning: boolean
  onToggleExpanded?: () => void
  earlierRevealed: number
  revealingEarlier: boolean
  onRevealEarlier?: () => void
}) {
  const spinning = DESKTOP && (expanded ? row.anyRunning : keepSpinning)
  const { summary, failure } = (IS_WEB || IS_MACOS) && spinning ? activityGroupLabels(row.summaryCounts, true) : row
  // open, the running call's own row carries the clock
  const clockSince = keepSpinning && !expanded && isRunningEvent(row.latest) ? row.latest.tsMs : undefined
  // file cards come from the full burst in first-seen order so later commands
  // never hide or shuffle them; non-file calls keep the tail preview window.
  const {
    fileEntries,
    overflowFiles,
    nonFileItems,
    remainingNonFile: remaining,
    canRevealNonFile,
  } = useMemo(() => partitionEventGroupItems(row, earlierRevealed), [row, earlierRevealed])
  const canReveal = canRevealNonFile && !!onRevealEarlier
  const openFile = useCallback(({ item, path, diff }: FileBurstEntry) => {
    const chip = toolChip(item)
    openFeedEventDetail({
      kind: 'file',
      title: chip.label || item.title,
      command: path,
      filePath: path,
      fileReadOnly: chip.facet === 'read',
      fileDiff: diff,
      sessionId,
    })
  }, [sessionId])
  return (
    <div {...eventGroupRow}>
      <UI.Button
        {...eventGroupHeader}
        aria-label={[summary, failure].filter(Boolean).join('. ')}
        aria-expanded={expanded}
        onClick={onToggleExpanded}
      >
        {spinning ? (
          <div {...eventIcon} aria-label="In progress">
            <WorkingSpinner />
          </div>
        ) : (
          <DisclosureChevron expanded={!!expanded} />
        )}
        <span {...activityLabel} aria-hidden="true">
          {summary}
          {failure ? <span {...activityFailure}>{` ${failure}`}</span> : null}
        </span>
        {clockSince ? <RunningElapsed since={clockSince} /> : null}
      </UI.Button>
      {fileEntries.length > 0 || remaining > 0 || nonFileItems.length > 0 ? (
        <DisclosureDetails expanded={expanded}>
          {fileEntries.length > 0 ? (
            <FileBurstRail
              entries={fileEntries}
              overflowFiles={overflowFiles}
              sessionId={sessionId}
              onOpen={openFile}
            />
          ) : null}
          {remaining > 0 ? (
            canReveal ? (
              <UI.Button
                {...earlierRevealButton}
                aria-label={revealingEarlier ? 'Loading earlier calls' : `Show ${Math.min(EARLIER_REVEAL_PAGE, remaining)} earlier calls, ${remaining} total earlier`}
                aria-disabled={revealingEarlier || undefined}
                onClick={revealingEarlier ? undefined : onRevealEarlier}
              >
                <div {...eventDisclosureChevron} style={{ transform: 'rotate(-90deg)', opacity: revealingEarlier ? 0.35 : 1 }}>
                  <ChevronRight size={15} color="color8" />
                </div>
                <span {...firstHiddenCallsLabel} aria-hidden="true">
                  {revealingEarlier ? 'Loading…' : `${remaining} earlier`}
                </span>
              </UI.Button>
            ) : (
              <span {...firstHiddenCallsLabel}>
                {remaining} earlier
              </span>
            )
          ) : null}
          {nonFileItems.map((item) => (
            <EventItemRow key={item.id} item={item} sessionId={sessionId} live={keepSpinning} />
          ))}
        </DisclosureDetails>
      ) : null}
    </div>
  )
})

// a finished turn reads as how long it took; open, its calls and the
// sentences between them follow as their own rows
const WorkRow = memo(function WorkRow({
  row,
  expanded,
  onToggleExpanded,
}: {
  row: Extract<ChatRow, { type: 'work' }>
  expanded: boolean
  onToggleExpanded?: () => void
}) {
  return (
    <div {...eventGroupRow}>
      <UI.Button
        {...eventGroupHeader}
        aria-label={expanded && row.summary ? `${row.label}. ${row.summary}` : row.label}
        aria-expanded={expanded}
        onClick={onToggleExpanded}
      >
        <DisclosureChevron expanded={!!expanded} />
        <span {...activityLabel} aria-hidden="true">
          {row.label}{expanded && row.summary ? <span {...activityAnnotation}>{` ${row.summary}`}</span> : null}
        </span>
      </UI.Button>
    </div>
  )
})

const TASK_CMD_ID_RE = /\btm\s+task\s+(?:update|show|link|slots|create)\b[^\n]*?\b(t-[a-z0-9]{4,}-[a-z0-9]{2,})\b/

function openEventItemDetail(item: ChatEventItem, sessionId?: string) {
  const chip = toolChip(item)
  const commandText = formatCommandText(item)
  const excerpt = editExcerpt(item)
  const command = commandText ?? excerpt ?? [item.title, item.body].filter(Boolean).join(' ')
  const taskId = TASK_CMD_ID_RE.exec(command)?.[1]
  openFeedEventDetail({
    kind: taskId ? 'task' : 'command',
    title: chip.label || item.title || 'Tool',
    command,
    status: chip.status,
    statusDetail: item.statusDetail,
    sessionId,
    callId: item.callId,
    taskId,
  })
}

const EventItemRow = memo(function EventItemRow({
  item,
  sessionId,
  live,
}: {
  item: ChatEventItem
  sessionId?: string
  // the session is still working this burst, so a running call is really running
  live: boolean
}) {
  const text = eventLineText(item)
  const chip = toolChip(item)
  const running = isRunningEvent(item)
  return (
    <UI.Button {...eventItemRow} aria-label={text} onClick={() => openEventItemDetail(item, sessionId)}>
      <EventIcon facet={chip.facet} running={running} error={isEventError(item)} size={12} />
      <span {...eventItemText} aria-hidden="true">
        {text}
      </span>
      {live && running && item.tsMs ? <RunningElapsed since={item.tsMs} /> : null}
    </UI.Button>
  )
})

const FLEET_VERB_ICONS: Record<FleetCommandVerb, typeof Send> = {
  send: Send,
  run: Bot,
  share: Share,
  handoff: RefreshCw,
  respawn: RefreshCw,
  stop: Square,
  finish: Check,
  ask: Send,
  alert: Bell,
  update: RefreshCw,
  task: ListChecks,
  wait: Timer,
  git: GitBranch,
  helper: Bot,
}

function shortFleetModel(raw: string | null | undefined): string | undefined {
  const clean = raw?.trim()
  if (!clean) return undefined
  if (/sol/i.test(clean)) return 'sol'
  if (/opus/i.test(clean)) return 'opus'
  if (/sonnet/i.test(clean)) return 'sonnet'
  if (/haiku/i.test(clean)) return 'haiku'
  if (/neon|gemini/i.test(clean)) return 'neon'
  if (/spark/i.test(clean)) return 'spark'
  if (/fable/i.test(clean)) return 'fable'
  if (/astra/i.test(clean)) return 'astra'
  return clean.length > 16 ? `${clean.slice(0, 15)}…` : clean
}

type FleetChipDisplay = {
  prefix: string
  subject?: string
  targetSessionId?: string
  meta?: string
  // a started agent wears the same account and model marks as its info chip
  marks?: SessionRow
  fullLabel: string
}

function sameFleetChipDisplays(prev: readonly FleetChipDisplay[], next: readonly FleetChipDisplay[]): boolean {
  if (prev.length !== next.length) return false
  for (let i = 0; i < prev.length; i++) {
    const a = prev[i]!
    const b = next[i]!
    if (
      a.prefix !== b.prefix ||
      a.subject !== b.subject ||
      a.targetSessionId !== b.targetSessionId ||
      a.meta !== b.meta ||
      a.fullLabel !== b.fullLabel ||
      !sameSessionMarks(a.marks, b.marks)
    ) return false
  }
  return true
}

const fleetSessionsIndexCache = new WeakMap<readonly SessionRow[], Map<string, SessionRow>>()
const fleetMentionsIndexCache = new WeakMap<
  readonly { id: string; slug?: string | null }[],
  Map<string, { id: string; slug?: string | null }>
>()
const FLEET_REFERENCE_QUERY = { ttl: '1m' } as const
const DISABLED_FLEET_REFERENCE_QUERY = { ...FLEET_REFERENCE_QUERY, enabled: false }

function getFleetSessionsIndex(sessions: readonly SessionRow[]): Map<string, SessionRow> {
  let index = fleetSessionsIndexCache.get(sessions)
  if (!index) {
    index = new Map<string, SessionRow>()
    for (const candidate of sessions) {
      index.set(candidate.id, candidate)
      if (candidate.slug && !index.has(candidate.slug)) index.set(candidate.slug, candidate)
    }
    fleetSessionsIndexCache.set(sessions, index)
  }
  return index
}

function getFleetMentionsIndex(
  mentionRows: readonly { id: string; slug?: string | null }[] | null | undefined,
): Map<string, { id: string; slug?: string | null }> | null {
  if (!mentionRows) return null
  let index = fleetMentionsIndexCache.get(mentionRows)
  if (!index) {
    index = new Map<string, { id: string; slug?: string | null }>()
    for (const candidate of mentionRows) {
      index.set(candidate.id, candidate)
      if (candidate.slug && !index.has(candidate.slug)) index.set(candidate.slug, candidate)
    }
    fleetMentionsIndexCache.set(mentionRows, index)
  }
  return index
}

function resolveFleetRowDisplays(
  chips: readonly FleetChip[],
  sessionId: string | undefined,
  sessions: readonly SessionRow[],
  mentionRows: readonly { id: string; slug?: string | null }[] | null | undefined,
): FleetChipDisplay[] {
  const sessionByKey = getFleetSessionsIndex(sessions)
  const mentionByKey = getFleetMentionsIndex(mentionRows)
  return chips.map((chip) => {
    const verbPrefix = (verb: FleetCommandVerb | undefined): string | undefined => {
      switch (verb) {
        case 'send': return 'Messaged'
        case 'run': return 'Started'
        case 'share': return chip.target ? 'Shared' : undefined
        case 'handoff': return 'Handed off to'
        case 'respawn': return 'Respawned'
        case 'stop': return 'Stopped'
        case 'ask': return 'Asked'
        case 'task': return chip.target ? chip.label.replace(` ${chip.target}`, '') : undefined
        case 'wait': return chip.target ? 'Waiting on' : undefined
        case 'git': return chip.target ? chip.label.replace(` ${chip.target}`, '') : undefined
        case 'helper': return chip.running ? 'Helper working:' : chip.error ? 'Helper failed:' : 'Helper finished:'
        default: return undefined
      }
    }
    const prefix = verbPrefix(chip.verb)
    if (!prefix) return { prefix: chip.label, fullLabel: chip.label }

    let resolved: { session?: SessionRow; slug?: string; targetId?: string } | undefined
    if (chip.target && chip.verb !== 'helper') {
      const clean = chip.target.replace(/^@/, '')
      const session = sessionByKey.get(clean)
      const mentionRow = mentionByKey?.get(clean)
      resolved = {
        session,
        slug: session?.slug?.trim() || mentionRow?.slug?.trim() || undefined,
        targetId: session?.id ?? mentionRow?.id,
      }
    }
    // a launch without --slug finds its child by start time, nearest first; a launch
    // that named its slug is that slug even before the child's row arrives
    let matchedChild: SessionRow | undefined
    if (chip.verb === 'run' && !chip.target && sessionId && chip.item.tsMs) {
      let bestDistance = Infinity
      for (const candidate of sessions) {
        if (candidate.parent_id !== sessionId || candidate.kind === 'summarizer' || !candidate.started_at_ms) continue
        const delta = candidate.started_at_ms - chip.item.tsMs
        if (delta < -5_000 || delta > 25_000 || Math.abs(delta) >= bestDistance) continue
        bestDistance = Math.abs(delta)
        matchedChild = candidate
      }
      if (matchedChild) {
        resolved = { session: matchedChild, slug: matchedChild.slug?.trim() || undefined, targetId: matchedChild.id }
      }
    }

    const targetSessionId = (chip.verb !== 'share' && chip.verb !== 'task' && chip.verb !== 'git')
      ? resolved?.targetId
      : undefined
    const rawSubject = resolved?.slug ?? chip.target ?? matchedChild?.id
    // raw task ids (t-xxxx-xxxx) are opaque noise; omit until Zero resolves the task title.
    const safeSubject = rawSubject && isRawTaskId(rawSubject) ? undefined : rawSubject
    const subject = safeSubject && targetSessionId ? `@${safeSubject.replace(/^@/, '')}` : safeSubject
    const meta = shortFleetModel(resolved?.session?.model ?? chip.modelHint)
    if (!subject) {
      const cleanLabel = chip.target && isRawTaskId(chip.target)
        ? chip.label.replace(` ${chip.target}`, chip.verb === 'wait' ? ' task' : chip.label.startsWith('Marked ') ? ' task' : '')
        : chip.label
      const fallback = meta ? `${cleanLabel} ${meta}` : cleanLabel
      return { prefix: fallback, fullLabel: fallback }
    }
    const fullLabel = [prefix, subject, meta].filter(Boolean).join(' ')
    const marks = targetSessionId ? resolved?.session : undefined
    return { prefix, subject, targetSessionId, meta, marks, fullLabel }
  })
}

// fleet commands share the same quiet inline rhythm as tool-group rows:
// tapping @slug jumps to that chat; tapping anywhere else expands the message inline.
// stabilize resolved display strings before rendering so unrelated fleet heartbeats
// bail out without reconciling the row subtree.
const FleetRow = memo(function FleetRow({
  row,
  sessionId,
  disclosed,
  onToggleRowDisclosure,
}: {
  row: Extract<ChatRow, { type: 'fleet' }>
  sessionId?: string
  disclosed: boolean
  onToggleRowDisclosure?: () => void
}) {
  const mentionRows = useSessionMentionRows()
  const selectDisplays = useCallback(
    ({ rows: sessions }: TeamMachineSessions) =>
      resolveFleetRowDisplays(row.chips, sessionId, sessions, mentionRows),
    [mentionRows, row.chips, sessionId],
  )
  const displays = useTeamMachineSessionsSelector(selectDisplays, sameFleetChipDisplays)
  const recipients = useMemo(() => ({
    ids: (IS_WEB || IS_MACOS) ? [...new Set(row.chips.flatMap((chip, index) => {
        const target = chip.target?.replace(/^@/, '').split('@', 1)[0]
        return chip.verb === 'send' && target && !displays[index]?.targetSessionId ? [target] : []
      }))] : [],
  }), [displays, row.chips])
  const [historicalRecipients] = useQuery(sessionWindow, recipients, recipients.ids.length ? FLEET_REFERENCE_QUERY : DISABLED_FLEET_REFERENCE_QUERY)
  const taskRefs = useMemo(() => ({
    ids: [...new Set(row.chips.flatMap((chip) => chip.taskId ? [chip.taskId] : []))],
  }), [row.chips])
  const [tasks] = useQuery(taskAssignmentsByIds, taskRefs, taskRefs.ids.length ? FLEET_REFERENCE_QUERY : DISABLED_FLEET_REFERENCE_QUERY)
  const resolved = useMemo(() => {
    if (!historicalRecipients.length && !tasks.length) return displays
    const historical = getFleetSessionsIndex(historicalRecipients)
    const taskTitles = new Map(tasks.map((task) => [task.id, task.title.trim()]))
    return displays.map((display, index) => {
      const chip = row.chips[index]
      const taskTitle = chip?.taskId ? taskTitles.get(chip.taskId) : undefined
      if (taskTitle && (!display.subject || chip?.target === chip?.taskId)) {
        const prefix = chip?.verb === 'wait'
          ? 'Waiting on'
          : chip?.verb === 'task'
            ? (chip.target ? chip.label.replace(` ${chip.target}`, '') : display.prefix)
            : display.prefix
        return {
          ...display,
          prefix,
          subject: taskTitle,
          fullLabel: [prefix, taskTitle, display.meta].filter(Boolean).join(' '),
        }
      }
      const target = chip?.target?.replace(/^@/, '').split('@', 1)[0]
      const recipient = target && !display.targetSessionId ? historical.get(target) : undefined
      if (!recipient) return display
      const subject = `@${recipient.slug?.trim() || recipient.id}`
      const meta = shortFleetModel(recipient.model)
      return {
        ...display,
        subject,
        targetSessionId: recipient.id,
        meta,
        marks: recipient,
        fullLabel: [display.prefix, subject, meta].filter(Boolean).join(' '),
      }
    })
  }, [displays, historicalRecipients, row.chips, tasks])
  return (
    <FleetRowContent
      chips={row.chips}
      displays={resolved}
      sessionId={sessionId}
      disclosed={disclosed}
      onToggleRowDisclosure={onToggleRowDisclosure}
    />
  )
})

const FleetRowContent = memo(function FleetRowContent({
  chips,
  displays,
  sessionId,
  disclosed,
  onToggleRowDisclosure,
}: {
  chips: readonly FleetChip[]
  displays: readonly FleetChipDisplay[]
  sessionId?: string
  disclosed: boolean
  onToggleRowDisclosure?: () => void
}) {
  const [localOverrides, setLocalOverrides] = useState<Record<string, boolean>>({})
  const singleExpandable = chips.filter((chip) => Boolean(chip.message)).length === 1
  return (
    <div {...eventGroupRow}>
      {chips.map((chip, index) => {
        const display = displays[index] ?? { prefix: chip.label, fullLabel: chip.label }
        const Icon = chip.error ? AlertCircle : (chip.verb ? FLEET_VERB_ICONS[chip.verb] : Bot)
        const targetId = display.targetSessionId
        const subjectLabel = display.subject
        const messageBody = chip.message
        const canExpand = Boolean(messageBody)
        const expanded = canExpand && (singleExpandable ? disclosed : (disclosed !== Boolean(localOverrides[chip.id])))
        const openDetail = () => {
          openFeedEventDetail({
            kind: chip.verb === 'helper' ? 'helper' : chip.taskId ? 'task' : messageBody ? 'message' : 'command',
            title: display.fullLabel,
            command: chip.command,
            body: messageBody,
            recipient: chip.verb === 'helper' ? undefined : subjectLabel,
            recipientSessionId: targetId,
            model: display.meta,
            status: chip.item.status,
            statusDetail: chip.item.statusDetail,
            sessionId,
            callId: chip.item.callId,
            taskId: chip.taskId,
          })
        }
        const toggleRow = () => {
          if (canExpand) {
            if (singleExpandable && onToggleRowDisclosure) {
              onToggleRowDisclosure()
              return
            }
            setLocalOverrides((current) => ({ ...current, [chip.id]: !current[chip.id] }))
            return
          }
          if (targetId) {
            openSessionMention(targetId)
            return
          }
          openDetail()
        }
        const subject = subjectLabel && (targetId ? (
          <SessionMention
            id={targetId}
            label={subjectLabel}
            marks={display.marks}
            labelStyle={chip.error ? fleetItemErrorLabel : fleetItemMention}
          />
        ) : chip.taskId ? (
          <UI.Button
            {...fleetItemMentionButton}
            nativeButton={false}
            render={<span />}
            role="link"
            aria-label={`Open task ${subjectLabel}`}
            onClick={(event) => {
              event.stopPropagation()
              openDetail()
            }}
          >
            <span {...(chip.error ? fleetItemErrorLabel : fleetItemMention)} aria-hidden="true">
              {subjectLabel}
            </span>
          </UI.Button>
        ) : (
          <span {...(chip.error ? fleetItemErrorLabel : fleetItemTarget)} aria-hidden="true">
            {subjectLabel}
          </span>
        ))
        return (
          <FeedItemTransition key={chip.id} layoutKey={expanded} anchor="reveal">
            <div {...column}>
              <UI.Button
                {...eventGroupHeader}
                nativeButton={false}
                render={<div />}
                role="button"
                aria-label={display.fullLabel}
                aria-expanded={canExpand ? expanded : undefined}
                onClick={toggleRow}
              >
                <div {...eventIcon} aria-label={chip.running ? 'In progress' : undefined}>
                  <Icon size={13} color={chip.error ? 'red10' : chip.running ? 'color11' : 'color8'} />
                </div>
                <div {...fleetItemText}>
                  <span {...(chip.error ? fleetItemErrorLabel : fleetItemLabel)} aria-hidden="true">
                    {display.prefix}
                  </span>
                  {subject}
                  {display.marks ? null : display.meta ? <span {...fleetItemTarget} aria-hidden="true">{display.meta}</span> : null}
                </div>
              </UI.Button>
              {messageBody ? (
                <DisclosureDetails expanded={expanded}>
                  <div {...fleetItemMessageWrap}>
                    <MessageMenu text={messageBody}>
                      <ClampedDetail text={messageBody}>
                        {(shown) => <AssistantMarkdown text={shown} sessionId={sessionId} />}
                      </ClampedDetail>
                    </MessageMenu>
                  </div>
                </DisclosureDetails>
              ) : null}
            </div>
          </FeedItemTransition>
        )
      })}
    </div>
  )
})

const AttachmentRow = memo(function AttachmentRow({ group }: { group: AttachmentGroup }) {
  return (
    <div {...attachmentRow}>
      <AttachmentGroupView
        group={group}
        fullBleed={!DESKTOP}
        align={isUserAttachmentGroup(group) ? 'end' : 'start'}
      />
    </div>
  )
})

const FACET_ICONS = {
  run: Terminal,
  edit: FileDiff,
  read: FileText,
  search: Search,
  fetch: Globe,
  todo: ListChecks,
  task: Bot,
  wait: Timer,
  notice: Bell,
  other: Code,
} as const

const EventIcon = memo(function EventIcon({
  facet,
  running,
  error,
  size = 16,
  color = 'color9',
}: {
  facet: ToolFacet
  running: boolean
  error: boolean
  size?: number
  color?: 'color8' | 'color9'
}) {
  const Icon = error ? AlertCircle : FACET_ICONS[facet]
  return (
    <div {...eventIcon} aria-label={running ? 'In progress' : undefined}>
      <Icon size={size} color={error ? 'red10' : running ? 'color11' : color} />
    </div>
  )
})

function isRunningEvent(item: ChatEventItem) {
  return /^(running|pending|started|in_progress)$/i.test(item.status ?? '')
}

const AgentSenderLink = memo(function AgentSenderLink({
  agentId,
  fallbackLabel,
}: {
  agentId: string
  fallbackLabel: string
}) {
  const desktop = IS_WEB || IS_MACOS
  const sessionId = desktop ? agentId.split('@', 1)[0]! : agentId
  const fallback = fallbackLabel.replace(/^@/, '')
  const knownLabel = fallback !== agentId && fallback !== sessionId ? fallback : undefined
  const mentionRows = useSessionMentionRows()
  const slug = useMemo(() => {
    for (const row of mentionRows ?? []) {
      if (row.id === sessionId && row.slug) return row.slug
    }
    return undefined
  }, [sessionId, mentionRows])
  const { session } = useSession(desktop && !slug && !knownLabel ? sessionId : undefined)
  const resolvedLabel = session ? sessionDisplaySlug(session) : undefined
  const name = (slug || knownLabel || resolvedLabel)?.replace(/^@/, '')
  const label = desktop ? name ? `@${name}` : 'Agent' : `@${(slug || fallback).replace(/^@/, '')}`
  return (
    <UI.Button
      {...senderAgentLink}
      nativeButton={false}
      render={<span />}
      role="link"
      aria-label={`Open ${label}`}
      onClick={() => openSessionMention(sessionId)}
    >
      {label}
    </UI.Button>
  )
})

const ShareReplyBadge = memo(function ShareReplyBadge({ replyTo }: { replyTo: ShareReplyRef }) {
  const ids = useMemo(() => (replyTo.shareId ? [replyTo.shareId] : []), [replyTo.shareId])
  const { items } = useSharesByIds(ids)
  const share = items[0]
  const openAttachment = useOpenSharedAttachment()
  if (share) {
    return (
      <UI.Button
        {...shareReplyRow}
        nativeButton={false}
        render={<div />}
        role="button"
        aria-label={`Replied to ${replyTo.label}`}
        onClick={() => openAttachment(share)}
      >
        <Reply size={12} color="color10" />
        <span {...shareReplyLinkText}>{replyTo.label}</span>
      </UI.Button>
    )
  }
  return (
    <div {...shareReplyRow}>
      <Reply size={12} color="color10" />
      <span {...shareReplyText}>{replyTo.label}</span>
    </div>
  )
})

const SHORT_ASCII_USER_MESSAGE_MAX = 55
const ASCII_SINGLE_LINE_RE = /^[\x20-\x7e]*$/

function isDefinitelyShortUserMessage(text: string, maxLines: number): boolean {
  if (maxLines > USER_COLLAPSED_LINES) {
    // on desktop (10-line cap), <= 240 chars with <= 4 line breaks cannot wrap past 10 lines
    const newlines = text.split('\n').length - 1
    return newlines <= 4 && text.length <= maxLines * 24
  }
  return text.length <= 28 || (text.length <= SHORT_ASCII_USER_MESSAGE_MAX && ASCII_SINGLE_LINE_RE.test(text))
}

const UserRow = memo(function UserRow({
  item,
  onResend,
  onDelete,
  onFork,
  expanded,
  onToggleExpanded,
}: {
  item: Extract<ChatRow, { type: 'user' }>
  onResend?: (messageId: string, text: string) => void
  onDelete?: (messageId: string) => void
  onFork?: ForkChat
  expanded: boolean
  onToggleExpanded?: () => void
}) {
  const { id, text, rawText, sender, question, replyTo, status, statusDetail, task } = item
  const skinned = useAppSkinId() !== 'system'
  const darkScheme = useSystemScheme() === 'dark'
  const drawnBubble = rowAnimatesOwnHeight(item, skinned)
  const collapsedLines = DESKTOP ? DESKTOP_USER_COLLAPSED_LINES : USER_COLLAPSED_LINES
  const definitelyCollapsible = isDefinitelyCollapsibleUserMessage(text, collapsedLines)
  const definitelySingleLine = !definitelyCollapsible && isDefinitelyShortUserMessage(text, collapsedLines)
  const [measured, setMeasured] = useState<{ id: string; text: string; overflows: boolean }>()
  const overflows = measured?.id === id && measured.text === text ? measured.overflows : undefined
  const needsMeasurement = !definitelyCollapsible && !definitelySingleLine && overflows === undefined
  const collapsible = definitelyCollapsible || overflows === true
  const incoming = !!sender
  // a sent message paints clamped until measured, so a long one never shrinks
  // after its first frame. desktop paints an incoming one as markdown at once
  // rather than flashing the plain-text preview.
  const showPreview = !expanded && (collapsible || (needsMeasurement && !(DESKTOP && incoming)))
  const sending = status === 'sending'
  const connected = useTeamMachineConnected()
  const reconnecting = sending && !connected
  const queued = status === 'queued'
  const pending = sending || queued
  const failed = status === 'failed'
  const answered = status === 'answered'
  // a settled sent message is a quiet surface, not a filled one: $color3 sits just
  // off the app background in both schemes and carries ordinary $color12 text.
  // $red9/$green9 stay for the two states that are genuinely reporting something,
  // and they are fixed hues, so their foreground keeps white.
  const bubbleBg = failed ? 'red9' : pending ? 'color4' : answered ? 'green9' : undefined
  const textColor = failed || answered ? 'white' : 'color12'
  const hasFailedActions = failed && id.startsWith('local:') && !!onResend && !!onDelete
  // a sending or queued app send can always be nudged now or cleared via long-press.
  // a control submission never queues there.
  const hasPendingActions =
    (sending || queued) && id.startsWith('local:') && !id.startsWith('local:control:') && !!onResend && !!onDelete
  const hasRowActions = hasFailedActions || hasPendingActions
  const canFork = !!onFork && !sender && !pending && !failed && item.seq !== undefined
  // keep attachment metadata available after the upload settles.
  const labelText = useMemo(() => userMessageAccessibilityPreview(text), [text])
  const previewText = useMemo(() => showPreview ? collapsedUserMessageText(text, collapsedLines) : text, [collapsedLines, showPreview, text])
  const pendingAccessibilityLabel = sending
    ? `${reconnecting ? 'Waiting to reconnect' : 'Sending to Team Machine'}: ${labelText}`
    : queued
      ? `Sent to Team Machine, waiting for agent: ${labelText}`
      : undefined
  const senderAccessibility = sender
    ? sender.kind === 'principal'
      ? sender.label || sender.id
      : sender.kind === 'system' ? sender.component : sender.source
    : undefined
  const liftWave = useLiftWave()
  const playLift = liftWave.play
  const toggleExpanded = useCallback(() => {
    if (!collapsible) return
    const selectedText = (globalThis as { getSelection?: () => { toString(): string } | null }).getSelection?.()?.toString()
    if (DESKTOP && selectedText) return
    if (drawnBubble) playLift()
    onToggleExpanded?.()
  }, [collapsible, drawnBubble, onToggleExpanded, playLift])
  const measurer = useRef<HTMLSpanElement>(null)
  const measureLineHeight = DESKTOP ? CHAT_TEXT.bodyLineHeight : 22
  useLayoutEffect(() => {
    if (!needsMeasurement) return
    const element = measurer.current
    if (!element) return
    const observer = new ResizeObserver(([entry]) => {
      if (!entry?.contentRect.height || entry.contentRect.width < 80) return
      setMeasured({ id, text, overflows: entry.contentRect.height > measureLineHeight * (collapsedLines + 0.5) })
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [collapsedLines, id, measureLineHeight, needsMeasurement, text])
  // one quiet line under the bubble says where a send stands, from its first
  // frame until it lands; a settled send carries no note at all.
  const pendingNote = failed
    ? statusDetail ?? 'Accepted by Team Machine. Delivery failed.'
    : sending
      ? statusDetail ?? (reconnecting ? 'Waiting to reconnect…' : 'Waiting for acceptance…')
      : queued
        ? statusDetail ? `Accepted and queued. ${statusDetail}` : 'Accepted and queued'
        : undefined
  const label = senderAccessibility
    ? `${senderAccessibility}: ${labelText}`
    : collapsible
    ? `${expanded ? 'Collapse' : 'Expand'} message: ${labelText}`
    : hasFailedActions
      ? `Failed message: ${labelText}`
      : pendingAccessibilityLabel
  const description = collapsible
    ? `${expanded ? 'Tap to collapse.' : 'Tap to expand.'} Long press ${canFork ? 'for Copy, Rewind, and Fork' : 'to Copy'}.`
    : hasFailedActions
      ? 'Long press for Copy, Resend, and Delete'
      : hasPendingActions
        ? 'Long press for Copy, Send Now, and Cancel Send'
        : canFork ? 'Long press for Copy, Rewind, and Fork' : 'Long press to Copy'
  // a message from another agent is prose, not a sent bubble: render it with
  // the same markdown as an assistant turn. the collapsed preview stays plain
  // text so the row keeps its measured clamp.
  const messageText = (preview: boolean) => (
    <div {...userMessageText}>
      {incoming && !preview ? (
        <AssistantMarkdown text={text} allowBlocks messageId={id} />
      ) : (
        <ChatUserMessageBody
          text={preview ? previewText : text}
          pending={pending}
          emphasized={drawnBubble ? !incoming && !pending : failed || answered}
          expanded={!preview}
        />
      )}
      {needsMeasurement ? (
        <span
          ref={measurer}
          {...userMessageMeasurer}
          style={
            One.platform === 'ios'
              ? { font: '-apple-system-body', lineHeight: 22 / 17 }
              : { fontFamily: 'system-ui', fontSize: DESKTOP ? CHAT_TEXT.body : 17, lineHeight: `${measureLineHeight}px` }
          }
        >
          {One.platform === 'ios' ? wrapLongTokensForNative(text) : text}
        </span>
      ) : null}
    </div>
  )
  const chevronColor = drawnBubble ? (incoming || pending ? 'color10' : 'white') : textColor
  const chevron = collapsible ? (
    <div {...collapseChevron}>
      {expanded
        ? <ChevronDown size={14} color={chevronColor} />
        : <ChevronRight size={14} color={chevronColor} />}
    </div>
  ) : null
  // a launch that assigns a task opens as that task's card: its title above the
  // brief, the title opening the task
  const taskHeader = task ? (
    <ChatTaskCardHeader
      title={task.title}
      onPress={() => openFeedEventDetail({ kind: 'task', title: task.title, command: '', taskId: task.id })}
    />
  ) : null
  const answeredNote = answered ? (
    <span {...answeredLabel}>
      answered
    </span>
  ) : null
  // a phone draws its own bubble: the same blue from the first frame of a
  // send through delivery, with only a quiet note under it while it waits
  // and a retry beside it when it fails.
  const bubble = !drawnBubble ? (
    <Skinned
      skin="chat.user-bubble"
      state={{
        pending,
        failed,
        answered,
        dark: darkScheme ? 1 : 0,
        dpr: globalThis.devicePixelRatio || 3,
      }}
      className={DESKTOP ? `${userBubble.className} tm-wrap-long-tokens` : (pending ? pendingUserBubble : userBubble).className}
      data-testid={`message-menu:${id}`}
      role="button"
      aria-label={label}
      aria-description={question ? `${question}\n${description}` : description}
      aria-expanded={collapsible ? expanded : undefined}
      style={bubbleBg ? { backgroundColor: `var(--${bubbleBg})` } : skinned ? undefined : incoming ? incomingBubble : quietBubble}
      onClick={collapsible ? toggleExpanded : undefined}
    >
      {question ? <span {...answerQuestion}>{question}</span> : null}
      {taskHeader}
      <div {...bubbleRow}>
        {messageText(showPreview)}
        {chevron}
        {queued ? <Check size={15} color="color10" /> : null}
      </div>
      {answeredNote}
      {failed ? (
        <span {...failedLabel}>
          failed{statusDetail ? ` (${statusDetail})` : ''}
        </span>
      ) : null}
      {queued || reconnecting ? (
        <span {...queuedLabel}>
          {reconnecting ? pendingNote : statusDetail ? `Queued: ${statusDetail}` : 'Queued, not delivered yet'}
        </span>
      ) : null}
    </Skinned>
  ) : (
    <div
      {...outgoingBubble}
      data-testid={`message-menu:${id}`}
      role="button"
      aria-label={label}
      aria-description={description}
      aria-expanded={collapsible ? expanded : undefined}
      ref={liftWave.frame}
      motion={liftWave.motion}
      onClick={collapsible ? toggleExpanded : undefined}
    >
      <OutgoingBubbleBody
        tone={incoming ? 'neutral' : answered ? 'green' : 'blue'}
        pending={!incoming && pending}
        lift={liftWave.lift}
        wave={liftWave.wave}
        expanded={expanded}
        collapsible={collapsible}
        clip={liftWave.clip}
        disclosureHeight={liftWave.disclosureHeight}
      >
        {(bodyExpanded) => (
          <div {...outgoingBubbleContent}>
            {taskHeader}
            <div {...bubbleRow}>
              {messageText(showPreview && !bodyExpanded)}
              {chevron}
            </div>
            {answeredNote}
          </div>
        )}
      </OutgoingBubbleBody>
    </div>
  )
  const senderAgentId =
    sender?.kind === 'principal' && sender.actor_kind === 'agent_session'
      ? sender.id
      : undefined
  const menu = (
    <MessageMenu
      text={senderAgentId ? rawText ?? text : text}
      queued={hasPendingActions}
      onResend={hasRowActions ? () => onResend?.(id, rawText ?? text) : undefined}
      onDelete={hasRowActions ? () => onDelete?.(id) : undefined}
      onFork={canFork ? (rewind) => onFork?.(item.seq!, rawText ?? text, rewind) : undefined}
    >
      {bubble}
    </MessageMenu>
  )
  const rowContent = (
    <div {...(incoming ? incomingRowRow : userRowRow)}>
      {sender ? (
        senderAgentId ? (
          <AgentSenderLink agentId={senderAgentId} fallbackLabel={senderAccessibility ?? senderAgentId} />
        ) : senderAccessibility ? (
          <span {...senderLabelText} aria-hidden={true}>
            {senderAccessibility}
          </span>
        ) : null
      ) : replyTo ? (
        <ShareReplyBadge replyTo={replyTo} />
      ) : null}
      {!drawnBubble ? menu : (
        <div {...(!DESKTOP && incoming ? incomingLine : outgoingLine)}>
          {menu}
          {hasFailedActions ? (
            <UI.Button
              {...outgoingRetry}
              aria-label={`Resend: ${labelText}`}
              onClick={() => onResend?.(id, rawText ?? text)}
            >
              <AlertCircle size={20} color="red10" />
            </UI.Button>
          ) : null}
        </div>
      )}
      <OutgoingPendingNote note={pendingNote}>
        {(noteText) => (
          <span {...(failed ? outgoingFailedNote : outgoingNote)}>
            {noteText}
          </span>
        )}
      </OutgoingPendingNote>
    </div>
  )
  return <UI.VirtualList.ItemTransition layoutKey={expanded} anchor="reveal" resize={drawnBubble ? null : feedTransition}>
    {drawnBubble ? <OutgoingRow>{rowContent}</OutgoingRow> : rowContent}
  </UI.VirtualList.ItemTransition>
})

const QuestionRow = memo(function QuestionRow({
  item,
  answerable,
  answerStatus,
  onAnswer,
}: {
  item: ActivityItem
  answerable: boolean
  answerStatus?: string
  onAnswer: (option: { label: string; index: number }) => void
}) {
  const prompt = item.body?.trim() || item.title
  const options: ActivityOption[] = item.optionDetails?.length
    ? item.optionDetails
    : (item.options ?? []).map((label) => ({ label }))
  return (
    <div
      {...questionRow}
      data-testid={answerable && !answerStatus ? 'session-question-unanswered' : undefined}
    >
      <span {...questionPrompt}>
        {prompt}
      </span>
      {answerStatus ? (
        <span {...answerStatusLabel} style={{ color: `var(--${questionAnswerStatusColor(answerStatus)})` }}>
          {questionAnswerStatusLabel(answerStatus)}
        </span>
      ) : null}
      {answerable && !answerStatus && options.length ? (
        <div {...questionOptions}>
          {options.map((option, index) => (
            <UI.Button
              {...questionOption}
              key={`${option.label}:${index}`}
              aria-label={`Answer: ${option.label}`}
              aria-description={option.description}
              onClick={() => onAnswer({ label: option.label, index })}
            >
              <span {...questionOptionLabel}>
                {option.label}
              </span>
              {option.description ? (
                <span {...questionOptionDescription}>
                  {option.description}
                </span>
              ) : null}
            </UI.Button>
          ))}
        </div>
      ) : null}
    </div>
  )
})

function questionAnswerStatusLabel(status: string) {
  if (status === 'queued') return 'Answer queued'
  if (status === 'sending') return 'Sending answer'
  if (status === 'failed') return 'Answer needs retry'
  if (status === 'answered' || status === 'sent') return 'Answer sent'
  return 'Answer submitted'
}

function questionAnswerStatusColor(status: string) {
  if (status === 'failed') return 'red10'
  if (status === 'queued' || status === 'sending') return 'color10'
  return 'green10'
}
