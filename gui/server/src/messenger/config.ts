import { readFile, stat } from 'node:fs/promises'

export type TelegramAccountConfig = {
  allowedChatIds: string[]
  allowedUserIds: string[]
  botToken: string
  id: string
  platform: 'telegram'
  session: string
  userName: string
}

export type SlackAccountConfig = {
  id: string
  platform: 'slack'
  session: string
  botToken: string
  appToken: string
  teamId: string
  owner?: string
  allowChannelPosts: boolean
  // channel id to configured agent; other channels reach `session`
  channelAgents: Record<string, string>
}

export type MessengerAccountConfig = TelegramAccountConfig | SlackAccountConfig

export type MessengerConfig = {
  accounts: MessengerAccountConfig[]
  version: 1
}

export async function loadMessengerConfig(path: string): Promise<MessengerConfig | null> {
  let raw: string
  try {
    raw = await readFile(path, 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return null
    throw error
  }
  const mode = (await stat(path)).mode & 0o777
  if (mode & 0o077) throw new Error(`messenger config ${path} must have mode 0600`)
  return parseMessengerConfig(JSON.parse(raw))
}

export function parseMessengerConfig(value: unknown): MessengerConfig {
  if (!isRecord(value) || value.version !== 1 || !Array.isArray(value.accounts)) {
    throw new Error('messenger config must contain version 1 and an accounts array')
  }
  const ids = new Set<string>()
  const botTokens = new Set<string>()
  const userNames = new Set<string>()
  const accounts = value.accounts.map((raw, index) => {
    if (!isRecord(raw) || (raw.platform !== 'telegram' && raw.platform !== 'slack')) {
      throw new Error(`messenger account ${index} must use platform telegram or slack`)
    }
    if (raw.platform === 'slack') {
      const account: SlackAccountConfig = {
        id: requiredString(raw.id, 'Slack id'),
        platform: 'slack',
        session: requiredString(raw.session, 'Slack agent binding'),
        botToken: requiredString(raw.botToken, 'Slack bot token'),
        appToken: requiredString(raw.appToken, 'Slack app token'),
        teamId: requiredString(raw.teamId, 'Slack installing workspace'),
        allowChannelPosts: raw.allowChannelPosts === true,
        channelAgents: channelAgents(raw.channelAgents),
      }
      const keys = ['id', 'platform', 'session', 'botToken', 'appToken', 'teamId', 'owner', 'allowChannelPosts', 'channelAgents']
      if (Object.keys(raw).some((key) => !keys.includes(key))) throw new Error('unknown Slack account field')
      if (typeof raw.allowChannelPosts !== 'boolean') throw new Error('Slack allowChannelPosts must be boolean')
      if (!/^[a-z0-9][a-z0-9_-]*$/.test(account.id) || ids.has(account.id)) throw new Error('invalid or duplicate Slack id')
      if (raw.owner !== undefined) {
        if (typeof raw.owner !== 'string' || !/^[UW][A-Z0-9]+$/.test(raw.owner)) throw new Error('invalid Slack owner member ID')
        if (account.allowChannelPosts || Object.keys(account.channelAgents).length) throw new Error('Slack owner account needs a private DM')
        account.owner = raw.owner
      }
      if (!account.botToken.startsWith('xoxb-') || !account.appToken.startsWith('xapp-')) throw new Error('invalid Slack token type')
      if (!/^T[A-Z0-9]+$/.test(account.teamId)) throw new Error('invalid Slack workspace')
      if (botTokens.has(account.botToken) || botTokens.has(account.appToken)) throw new Error('each messenger account needs distinct tokens')
      ids.add(account.id)
      botTokens.add(account.botToken)
      botTokens.add(account.appToken)
      return account
    }
    const account: TelegramAccountConfig = {
      allowedChatIds: stringArray(raw.allowedChatIds, `account ${index} allowedChatIds`),
      allowedUserIds: stringArray(raw.allowedUserIds, `account ${index} allowedUserIds`),
      botToken: requiredString(raw.botToken, `account ${index} botToken`),
      id: requiredString(raw.id, `account ${index} id`),
      platform: 'telegram',
      session: requiredString(raw.session, `account ${index} session`),
      userName: requiredString(raw.userName, `account ${index} userName`).replace(/^@/, ''),
    }
    const expectedKeys = new Set([
      'allowedChatIds',
      'allowedUserIds',
      'botToken',
      'id',
      'platform',
      'session',
      'userName',
    ])
    for (const key of Object.keys(raw)) {
      if (!expectedKeys.has(key)) throw new Error(`unknown messenger account field ${key}`)
    }
    if (!/^[a-z0-9][a-z0-9_-]*$/.test(account.id)) {
      throw new Error(`messenger account ${index} has an invalid id`)
    }
    if (ids.has(account.id)) throw new Error(`duplicate messenger account id ${account.id}`)
    ids.add(account.id)
    if (botTokens.has(account.botToken)) throw new Error('each messenger account needs a distinct bot token')
    botTokens.add(account.botToken)
    const normalizedUserName = account.userName.toLowerCase()
    if (userNames.has(normalizedUserName)) {
      throw new Error(`duplicate Telegram bot username ${account.userName}`)
    }
    userNames.add(normalizedUserName)
    if (!/^\d+:[A-Za-z0-9_-]+$/.test(account.botToken)) {
      throw new Error(`messenger account ${account.id} has an invalid Telegram bot token`)
    }
    if (!/^[A-Za-z0-9_]+$/.test(account.userName)) {
      throw new Error(`messenger account ${account.id} has an invalid Telegram username`)
    }
    if (account.allowedUserIds.length === 0 || !account.allowedUserIds.every((id) => /^\d+$/.test(id))) {
      throw new Error(`messenger account ${account.id} needs numeric allowedUserIds`)
    }
    if (account.allowedChatIds.length === 0 || !account.allowedChatIds.every((id) => /^-?\d+$/.test(id))) {
      throw new Error(`messenger account ${account.id} needs numeric allowedChatIds`)
    }
    return account
  })
  for (const key of Object.keys(value)) {
    if (key !== 'version' && key !== 'accounts') throw new Error(`unknown messenger config field ${key}`)
  }
  return { version: 1, accounts }
}

export function privateOwner(account: MessengerAccountConfig) {
  if (account.platform === 'slack') return account.owner
  const [chat] = account.allowedChatIds
  if (account.allowedChatIds.length === 1 && account.allowedUserIds.length === 1 && chat === account.allowedUserIds[0]) return chat
}

// the agent a message in `channelId` reaches: its channel's own agent, else the
// account's binding. the daemon resolves the same way (src/commands/messenger.rs).
export function slackChannelAgent(account: SlackAccountConfig, channelId: string | undefined) {
  return (channelId && account.channelAgents[channelId]) || account.session
}

function channelAgents(value: unknown): Record<string, string> {
  if (value === undefined) return {}
  if (!isRecord(value)) throw new Error('Slack channelAgents must map channel ids to agents')
  const out: Record<string, string> = {}
  for (const [channel, agent] of Object.entries(value)) {
    if (!/^[CG][A-Z0-9]+$/.test(channel)) throw new Error('Slack channelAgents has an invalid channel id')
    if (typeof agent !== 'string' || !/^(global|project):[a-z0-9][a-z0-9_-]*$/.test(agent)) {
      throw new Error('Slack channelAgents requires configured agents')
    }
    out[channel] = agent
  }
  return out
}

function requiredString(value: unknown, label: string) {
  if (typeof value !== 'string' || !value.trim()) throw new Error(`${label} must be a non-empty string`)
  return value.trim()
}

function stringArray(value: unknown, label: string) {
  if (!Array.isArray(value) || !value.every((item) => typeof item === 'string')) {
    throw new Error(`${label} must be an array of strings`)
  }
  return [...new Set(value.map((item) => item.trim()).filter(Boolean))]
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
