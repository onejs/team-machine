import type { Href } from 'one'

const CHAT_PATH = /^\/session\/([^/]+)(?:\/|$)/

export const chatHref = (id: string) => `/session/${encodeURIComponent(id)}` as Href

export function chatIdFromPath(pathname: string): string {
  const match = CHAT_PATH.exec(pathname)
  return match ? decodeURIComponent(match[1]!) : ''
}

// a chat on another person's Team Machine, reached through the link with that person
const SHARED_PATH = /^\/shared\/([^/]+)\/([^/]+)/
export const sharedChatKey = (device: string, target: string) => `${device}/${target}`
export const sharedChatHref = (device: string, target: string) =>
  `/shared/${encodeURIComponent(device)}/${encodeURIComponent(target)}` as Href
export function sharedChatFromPath(pathname: string) {
  const match = SHARED_PATH.exec(pathname)
  return match ? { device: decodeURIComponent(match[1]!), target: decodeURIComponent(match[2]!) } : undefined
}

export const NEW_CHAT_HREF = '/new' as Href
export const NEW_CHAT_DRAFT = 'new-chat'
export const CHOOSE_CHAT_FOLDER_HREF = '/new?chooseFolder=1' as Href
