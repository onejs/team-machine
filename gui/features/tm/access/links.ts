import { One } from 'one'
import { useSyncExternalStore } from 'react'
import { join, RequestRefused, subscribeMember, type Catalog, type Member, type SharedChat } from './member'

// another person's Team Machine that shares chats with this device
export type SharedLink = {
  member: Member
  status: 'connecting' | 'pending' | 'ready' | 'offline' | 'ended'
  owner?: string
  chats: readonly SharedChat[]
}
// an invitation being opened: joining, waiting for the owner to match its number, or failed
export type OpenInvite = { url: string; device?: string; failed?: 'used' | 'unreachable' }

const stored = 'tm.access.member'
const secure = { keychainAccessible: 'whenUnlockedThisDeviceOnly', keychainService: 'dev.tamagui.agentbus.access' } as const

let links: readonly SharedLink[] = []
let invite: OpenInvite | null = null
let loading: Promise<void> | undefined
const streams = new Map<string, () => void>()
const listeners = new Set<() => void>()
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
const changed = () => listeners.forEach((listener) => listener())

export const useSharedLinks = () => useSyncExternalStore(subscribe, () => links)
export const useOpenInvite = () => useSyncExternalStore(subscribe, () => invite)
export const sharedLink = (device: string) => links.find((link) => link.member.device === device)

function update(device: string, next: Partial<SharedLink>) {
  links = links.map((link) => (link.member.device === device ? { ...link, ...next } : link))
  // the owner matched the number, so the invitation has done its job
  if (invite?.device === device && next.status === 'ready') invite = null
  changed()
}

const save = () => links.length
  ? One.SecureStore.setItem(stored, JSON.stringify(links.map((link) => link.member)), secure)
  : One.SecureStore.deleteItem(stored, secure)

function receive(device: string, catalog: Catalog) {
  if ('pending' in catalog) return update(device, { status: 'pending' })
  if ('ended' in catalog) return update(device, { status: 'ended', chats: [] })
  // a chat shared on its own and through its project keeps the level that allows more
  const chats = new Map<string, SharedChat>()
  for (const chat of catalog.grants) {
    if (!chats.has(chat.target) || chat.level === 'write') chats.set(chat.target, chat)
  }
  update(device, { status: 'ready', owner: catalog.owner, chats: [...chats.values()] })
}

export function connectLink(device: string) {
  const link = sharedLink(device)
  if (!link || link.status === 'ended') return
  streams.get(device)?.()
  if (link.status === 'offline') update(device, { status: 'connecting' })
  streams.set(device, subscribeMember<Catalog>(link.member, null,
    (catalog) => receive(device, catalog),
    () => update(device, { status: 'offline' })))
}

async function readLinks() {
  const value = await One.SecureStore.getItem(stored, secure)
  if (!value) return
  // 1.0.12 kept a single membership
  const saved: Member | Member[] = JSON.parse(value)
  links = [saved].flat().map((member) => ({ member, status: 'connecting', chats: [] }))
  changed()
}

const loadSharedLinks = () => loading ??= readLinks().catch((error) => {
  loading = undefined
  throw error
})

// iOS drops the streams while the app is in the background, and keeps the saved links unreadable while the phone is locked.
// a Mac that slept or changed networks comes back active with its streams closed
export function startSharedLinks() {
  const connect = () => void loadSharedLinks().then(
    () => links.forEach((link) => connectLink(link.member.device)),
    (error) => console.warn('shared links could not be read', error),
  )
  connect()
  return One.AppState.subscribe((state) => {
    if (state === 'active') connect()
  })
}

export async function openInvite(url: string) {
  const opening: OpenInvite = { url }
  invite = opening
  changed()
  try {
    await loadSharedLinks()
    const member = await join(url, links.map((link) => link.member))
    if (!sharedLink(member.device)) {
      links = [...links, { member, status: 'connecting', chats: [] }]
      await save()
    }
    if (invite === opening) invite = sharedLink(member.device)?.status === 'ready' ? null : { url, device: member.device }
    changed()
    connectLink(member.device)
  } catch (error) {
    if (invite !== opening) return
    invite = { url, failed: error instanceof RequestRefused && error.final ? 'used' : 'unreachable' }
    changed()
  }
}

export function closeInvite() {
  invite = null
  changed()
}

export function leaveLink(device: string) {
  streams.get(device)?.()
  streams.delete(device)
  links = links.filter((link) => link.member.device !== device)
  if (invite?.device === device) invite = null
  changed()
  return save()
}
