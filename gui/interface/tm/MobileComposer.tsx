import { memo, type ReactNode } from 'react'
import type { ConnectionStatus } from '~/features/tm/types'
import type { SessionRow } from '~/features/tm/zeroSchema'
import type { WorkspaceMenuItem } from './WorkspaceMenu'
import type { ComposerReactions } from './composerReactions'

export const MOBILE_COMPOSER_RESERVED_HEIGHT = 0
export const MOBILE_COMPOSER_LIST_GAP = 0

export type MobileVoiceRequest = {
  token: number
  sessionId: string
  action: 'focus' | 'start' | 'stop-submit' | 'stop-keep' | 'stop-cancel'
  ptt?: boolean
  restoreSelectedId?: string
  restoreFocusSessionId?: string
}

export type MobileComposerSendMenuItem = WorkspaceMenuItem & {
  children?: MobileComposerSendMenuItem[]
  childrenTitle?: string
  payload?: 'required' | 'optional'
}

export type MobileComposerSendMenu = {
  label?: string
  items: MobileComposerSendMenuItem[]
  newSession?: {
    title: string
    items: MobileComposerSendMenuItem[]
  }
}

export type MobileComposerWorkflowMenuItem = {
  id: string
  title: string
  subtitle?: string
  disabled?: boolean
}

export type MobileComposerWorkflowMenu = {
  items: MobileComposerWorkflowMenuItem[]
}

export type MobileComposerProps = {
  session?: SessionRow
  sessionId?: string
  connected: boolean
  connectionStatus: ConnectionStatus
  submissionUnavailableReason?: string
  // when set, the composer renders a single idle line (quiet target + one-line
  // input + send) while it is unfocused and empty, and expands to the full
  // two-row layout on focus or as soon as there is content. only the overview
  // opts in; the session screen always shows the full composer.
  idleSingleLine?: boolean
  floatingTargetContent?: ReactNode
  floatingCenterContent?: ReactNode
  // sits in the input row, left of send. overview uses this for the more menu.
  sendLeadingContent?: ReactNode
  // external selections (e.g. interactive share choices) are ready to send on tap.
  externalPayloadReady?: boolean
  maxInputLines?: number
  // a flat light-gray field for compact surfaces, sharing the same input logic.
  appearance?: 'default' | 'glass'
  reactions?: ComposerReactions
  sideInset?: number
  restingLift: number
  keyboardGap?: number
  focused?: boolean
  autoFocusOnMount?: boolean
  onInputFocusChange?: (focused: boolean) => void
  suggestedReplies?: string[]
  onHeightChange?: (height: number) => void
  onRestingLayout?: () => void
  onOccupiedHeightChange?: (height: number) => void
  onEngagementChange?: (engagement: MobileComposerEngagement) => void
  onCollapsedChange?: (collapsed: boolean) => void
  onSubmit: (sessionId: string, text: string) => Promise<void> | void
  onCreateSession?: () => void
  sendMenu?: MobileComposerSendMenu
  onSendMenuSelect?: (id: string, sessionId: string, text: string) => Promise<void> | void
  workflowMenu?: MobileComposerWorkflowMenu
  onWorkflowSelect?: (id: string, sessionId: string, text: string) => Promise<void> | void
  onSwipeSend?: () => void
  onSwipeBack?: () => void
  onSwipeForward?: () => void
  swipeBackWithContent?: boolean
  annotateVoice?: boolean
  hideVoiceCancel?: boolean
  voiceOwnerKey?: string
  voiceRequest?: MobileVoiceRequest
  voiceRequests?: readonly MobileVoiceRequest[]
  onVoiceRequestComplete?: (request: MobileVoiceRequest) => void
}

export type MobileComposerEngagement = {
  sessionId: string
  hasDraft: boolean
  hasContent: boolean
  voiceActive: boolean
  engaged: boolean
  quickReplies: string[]
  pickQuickReply?: (text: string) => void
}

export const MobileComposer = memo(function MobileComposer(_props: MobileComposerProps) {
  return null
})
