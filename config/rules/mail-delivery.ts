import { defineRule } from 'team-machine'
export type MailDeliveryState = {
  now_ms: number
  recipient: {
    id: string
    slug: string | null
    agent: string | null
    model: string | null
    effort: string | null
    state: string
    parent_id: string | null
    human_launched: boolean
    chat_throttle_ms: number | null
    throttle_interval_ms: number | null
    configured_inbox: { interval_ms: number; release: 'interval' | 'next_wake' } | null
    any_turn_seen: boolean
    queued: number
    active_child_models: string[]
  }
  sender: {
    origin: 'agent' | 'direct'
    source: string | null
    id: string | null
    slug: string | null
    agent: string | null
    model: string | null
    effort: string | null
    is_ancestor: boolean
    is_coordinator: boolean
    in_reply_window: boolean
  }
}

export type MailDeliveryRequest = {
  operation: 'mail_delivery'
  priority: 'regular' | 'priority' | 'urgent'
  automated: boolean
  body_prefix: string
}

export function decideMailDelivery(state: MailDeliveryState, request: MailDeliveryRequest) {
  const { recipient, sender } = state
  if (
    request.priority === 'priority' ||
    request.priority === 'urgent' ||
    sender.origin === 'direct' ||
    sender.is_ancestor ||
    sender.is_coordinator
  ) {
    return {
      action: 'immediate' as const,
      reason: 'Direct, priority, urgent, or parent mail delivers immediately',
    }
  }
  if (sender.in_reply_window && !request.automated) {
    return { action: 'immediate' as const, reason: 'Reply arrived inside the active reply window' }
  }
  const interval = recipient.chat_throttle_ms ?? recipient.throttle_interval_ms ?? recipient.configured_inbox?.interval_ms ?? null
  if (recipient.configured_inbox?.release === 'next_wake' && recipient.chat_throttle_ms === null) {
    return { action: 'next_wake' as const, interval_ms: interval, reason: 'Configured inbox holds mail until next wake' }
  }
  if (interval && interval > 0) {
    return { action: 'throttle' as const, interval_ms: interval, reason: 'Throttling inbound agent mail' }
  }
  return { action: 'immediate' as const, reason: 'No mail throttle is active' }
}

export default defineRule<'mail-delivery'>((ctx, request) =>
  decideMailDelivery(ctx.state as MailDeliveryState, request as MailDeliveryRequest),
)
