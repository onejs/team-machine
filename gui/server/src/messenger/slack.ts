import { SlackSocket, slackApi, type SlackEnvelope } from './slack-transport'

import { slackChannelAgent, type SlackAccountConfig } from './config'
import { parseAnswerButton, type AnswerButton } from './protocol'
import { MessengerStateStore, type MessengerRoute } from './state'

export type SlackIdentity = { userId: string; botId: string }
export type { SlackEnvelope } from './slack-transport'

export function slackRoute(account: SlackAccountConfig, self: SlackIdentity, body: unknown): Omit<MessengerRoute, 'status'> | null {
  if (!record(body) || !record(body.event) || !Array.isArray(body.authorizations)) return null
  const authorized = body.authorizations.some((authorization) =>
    record(authorization) && authorization.team_id === account.teamId &&
    authorization.user_id === self.userId && authorization.is_bot === true,
  )
  if (!authorized) return null
  const event = body.event
  if (event.type !== 'message' || typeof event.channel !== 'string') return null
  if (account.owner) {
    if (event.channel_type !== 'im' || !/^D[A-Z0-9]+$/.test(event.channel) || event.user !== account.owner || event.bot_id) return null
  } else if (!/^[CG][A-Z0-9]+$/.test(event.channel)) return null
  if (event.subtype !== undefined && event.subtype !== 'bot_message' && event.subtype !== 'file_share') return null
  if (event.user === self.userId || event.bot_id === self.botId) return null
  const authorTeamId = typeof event.user_team === 'string' ? event.user_team :
    record(event.bot_profile) && typeof event.bot_profile.team_id === 'string' ? event.bot_profile.team_id :
      typeof event.team_id === 'string' ? event.team_id :
        typeof event.source_team === 'string' ? event.source_team :
          typeof event.team === 'string' ? event.team :
            body.is_ext_shared_channel !== true && typeof body.team_id === 'string' ? body.team_id : undefined
  if (!authorTeamId || !/^T[A-Z0-9]+$/.test(authorTeamId)) return null
  if (account.owner && authorTeamId !== account.teamId) return null
  const authorId = typeof event.user === 'string' ? event.user : typeof event.bot_id === 'string' ? event.bot_id : undefined
  if (!authorId || !/^[UWB][A-Z0-9]+$/.test(authorId) || typeof event.text !== 'string' || !event.text.trim() || event.text.length > 30_000) return null
  if (!slackTimestamp(event.ts)) return null
  const threadId = event.thread_ts ?? event.ts
  if (!slackTimestamp(threadId)) return null
  return {
    accountId: account.id,
    platform: 'slack',
    sessionReference: slackChannelAgent(account, event.channel),
    authorTeamId,
    authorId,
    channelId: event.channel,
    clientMessageId: `messenger:slack:${account.id}:${event.channel}:${event.ts}`,
    createdAtMs: Date.now(),
    messageId: event.ts,
    threadId,
    inboundText: event.text,
  }
}

function slackAnswerRoute(account: SlackAccountConfig, body: unknown): Omit<MessengerRoute, 'status'> | null {
  if (!account.owner || !record(body) || body.type !== 'block_actions' ||
    !record(body.team) || body.team.id !== account.teamId ||
    !record(body.user) || body.user.id !== account.owner ||
    !record(body.channel) || typeof body.channel.id !== 'string' || !/^D[A-Z0-9]+$/.test(body.channel.id) ||
    !record(body.container) || body.container.type !== 'message' || body.container.channel_id !== body.channel.id ||
    !Array.isArray(body.actions) || body.actions.length !== 1) return null
  const action: unknown = body.actions[0]
  if (!record(action) || action.type !== 'button' ||
    typeof action.action_id !== 'string' || !/^answer-\d+$/.test(action.action_id) ||
    !slackTimestamp(action.action_ts) || !slackTimestamp(body.container.message_ts)) return null
  const answer = parseAnswerButton(action.value)
  if (!answer) return null
  return {
    accountId: account.id,
    platform: 'slack',
    sessionReference: account.session,
    authorTeamId: account.teamId,
    authorId: account.owner,
    channelId: body.channel.id,
    clientMessageId: `messenger:slack:${account.id}:${body.channel.id}:${action.action_ts}`,
    createdAtMs: Date.now(),
    messageId: action.action_ts,
    threadId: body.container.message_ts,
    inboundText: answer,
  }
}

export async function acceptSlackEnvelope(
  envelope: SlackEnvelope,
  account: SlackAccountConfig,
  self: SlackIdentity,
  state: MessengerStateStore,
  deliver: (route: MessengerRoute) => Promise<void>,
  resolveReply?: (text: string) => Promise<string | undefined>,
) {
  const route = envelope.type === 'events_api' ? slackRoute(account, self, envelope.body) :
    envelope.type === 'interactive' ? slackAnswerRoute(account, envelope.body) : null
  if (!route) {
    await envelope.ack()
    return
  }
  if (envelope.type === 'events_api' && account.owner && !state.state.routes[route.clientMessageId]) {
    route.inboundText = await resolveReply?.(route.inboundText) ?? route.inboundText
  }
  await state.beginInbound(route)
  await envelope.ack()
  const stored = state.state.routes[route.clientMessageId]
  if (stored?.status === 'pending') await deliver(stored)
}

export async function startSlack(
  account: SlackAccountConfig,
  state: MessengerStateStore,
  deliver: (route: MessengerRoute) => Promise<void>,
  resolveReply: (text: string) => Promise<string | undefined>,
) {
  const identity = await slackApi(account.botToken, 'auth.test')
  if (identity.team_id !== account.teamId || !identity.user_id || !identity.bot_id) {
    throw new Error('Slack token does not match the configured installation')
  }
  const self = { userId: identity.user_id as string, botId: identity.bot_id as string }
  const socket = new SlackSocket(account.appToken, (envelope) =>
    acceptSlackEnvelope(envelope, account, self, state, deliver, resolveReply).catch(() => {
      console.error(`[team-machine messenger] Slack ${account.id}: inbound not accepted; inspect local queue and binding`)
    }), () => console.error(`[team-machine messenger] Slack ${account.id}: transport error`))
  try {
    await socket.start()
  } catch {
    await socket.disconnect()
    throw new Error('Slack Socket Mode connection failed')
  }
  let ownerChannel: string | undefined
  const privateChannel = async () => {
    if (ownerChannel) return ownerChannel
    if (!account.owner) throw new Error('Slack account needs a private chat')
    const result = await slackApi(account.botToken, 'conversations.open', { users: account.owner })
    const id = result.channel?.id
    if (!id || !/^D[A-Z0-9]+$/.test(id)) throw new Error('Slack did not open a private DM')
    ownerChannel = id
    return id
  }
  return {
    socket,
    async postPrivate(text: string, file?: { name: string; bytes: ArrayBuffer }, thread?: string, buttons: AnswerButton[] = []) {
      const channel = await privateChannel()
      if (file) {
        const upload = await slackApi(account.botToken, 'files.getUploadURLExternal', { filename: file.name, length: file.bytes.byteLength })
        if (typeof upload.upload_url !== 'string' || typeof upload.file_id !== 'string') throw new Error('Slack upload URL missing')
        const response = await fetch(upload.upload_url, { method: 'POST', body: file.bytes, redirect: 'error', signal: AbortSignal.timeout(30_000) })
        if (!response.ok) throw new Error(`Slack file upload failed (HTTP ${response.status})`)
        await slackApi(account.botToken, 'files.completeUploadExternal', { files: [{ id: upload.file_id }], channel_id: channel, initial_comment: text })
      } else {
        let blocks: object[] | undefined;
        if (buttons.length > 0) {
          blocks = []
          const characters = Array.from(text)
          for (let start = 0; start < characters.length; start += 3000) {
            blocks.push({ type: 'section', text: { type: 'plain_text', text: characters.slice(start, start + 3000).join('') } })
          }
          for (let start = 0; start < buttons.length; start += 25) {
            blocks.push({ type: 'actions', elements: buttons.slice(start, start + 25).map((button, index) => ({
              type: 'button',
              action_id: `answer-${start + index}`,
              text: { type: 'plain_text', text: Array.from(button.label).slice(0, 75).join('') },
              value: button.value,
            })) })
          }
        }
        await slackApi(account.botToken, 'chat.postMessage', { channel, text, blocks, thread_ts: thread, mrkdwn: false, unfurl_links: false, unfurl_media: false });
      }
    },
  }
}

function slackTimestamp(value: unknown): value is string {
  return typeof value === 'string' && value.length <= 32 && /^\d+\.\d+$/.test(value)
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
