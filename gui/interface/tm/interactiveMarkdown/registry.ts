import { isLoaderJSXEnvelope, One, type JSXEnvelope } from 'one'
import { renderMarkdownBlock } from 'one/markdown'
import {
  ensureShareMarkdownClientsRegistered,
  SHARE_MARKDOWN_COMPONENTS,
} from './allowlist'
import { sha256Hex } from './digest'

export { ensureShareMarkdownClientsRegistered, SHARE_MARKDOWN_COMPONENTS }

const ENVELOPE_CACHE_PREFIX = 'tm:share-mdx-envelope:v1:'
const memoryEnvelopeCache = new Map<string, JSXEnvelope>()
const stringProps = [
  'prompt', 'label', 'detail', 'badge', 'size',
  'yes', 'no', 'reason', 'filedBy', 'lane', 'note', 'caption',
  'title', 'unit', 'type', 'color', 'direction', 'status',
  'from', 'to', 'delta', 'tone', 'file', 'language', 'before', 'after', 'patch', 'name',
]
const requiredProps: Readonly<Record<string, string>> = {
  SingleChoice: 'id',
  YesNo: 'id',
  MultiSelect: 'id',
  MultiSelectGrid: 'id',
  Option: 'value',
  Task: 'id',
  Session: 'id',
  Machine: 'id',
  Image: 'shareId',
  Bar: 'label',
  Series: 'name',
  Node: 'id',
  Edge: 'from',
  Metric: 'label',
}

// nested elements ride inside props (children) as envelopes, so every prop value is checked too.
function validateValue(value: unknown): void {
  if (value === null || typeof value !== 'object') return
  if (isLoaderJSXEnvelope(value)) validateNode(value.__oneJSX)
  else if (Array.isArray(value)) value.forEach(validateValue)
  else Object.values(value).forEach(validateValue)
}

function validateNode(node: JSXEnvelope['__oneJSX']): void {
  if (!Array.isArray(node)) return
  switch (node[0]) {
    case 'f':
      node.slice(1).forEach((child) => validateNode(child as JSXEnvelope['__oneJSX']))
      return
    case 'h':
      validateValue(node[2])
      node.slice(3).forEach((child) => validateNode(child as JSXEnvelope['__oneJSX']))
      return
    case 'c': {
      const [, clientId, props, fallback] = node
      const name = clientId.slice('tm-share#'.length)
      if (!clientId.startsWith('tm-share#') || !Object.hasOwn(SHARE_MARKDOWN_COMPONENTS, name)) {
        throw new Error('Unknown Markdown component')
      }
      const key = requiredProps[name]
      if (key && (typeof props[key] !== 'string' || !props[key].trim())) {
        throw new Error(`<${name}> requires ${key}`)
      }
      for (const key of stringProps) {
        if (Object.hasOwn(props, key) && typeof props[key] !== 'string') {
          throw new Error(`<${name}> requires a string for ${key}`)
        }
      }
      if (name === 'Bar') {
        if (typeof props.value !== 'number' || !Number.isFinite(props.value)) {
          throw new Error('<Bar> requires a finite number for value')
        }
      } else if (Object.hasOwn(props, 'value') && typeof props.value !== 'string') {
        throw new Error(`<${name}> requires a string for value`)
      }
      if (name === 'Edge' && (typeof props.to !== 'string' || !props.to.trim())) {
        throw new Error('<Edge> requires to')
      }
      validateValue(props)
      if (fallback !== undefined) validateNode(fallback)
      return
    }
    case 's':
      throw new Error('Unknown Markdown component')
  }
}

async function readCachedEnvelope(key: string): Promise<JSXEnvelope | null> {
  try {
    let raw: string | null | undefined = null
    if (One.platform === 'web' && typeof localStorage !== 'undefined') {
      raw = localStorage.getItem(key)
    } else if (One.Storage?.getItem) {
      raw = await One.Storage.getItem(key)
    }
    if (!raw) return null
    const parsed: unknown = JSON.parse(raw)
    if (isLoaderJSXEnvelope(parsed)) return parsed
  } catch {
    // corrupt cache entries fall through to fresh render
  }
  return null
}

async function writeCachedEnvelope(key: string, envelope: JSXEnvelope): Promise<void> {
  try {
    const serialized = JSON.stringify(envelope)
    if (One.platform === 'web' && typeof localStorage !== 'undefined') {
      localStorage.setItem(key, serialized)
    } else if (One.Storage?.setItem) {
      await One.Storage.setItem(key, serialized)
    }
  } catch {
    // ignore storage quota errors
  }
}

export async function renderShareMarkdownBlockLocal(source: string): Promise<JSXEnvelope> {
  ensureShareMarkdownClientsRegistered()
  const envelope = await renderMarkdownBlock(source, { components: SHARE_MARKDOWN_COMPONENTS })
  validateNode(envelope.__oneJSX)
  return envelope
}

export type ShareEnvelopeStore = {
  read(blockHash: string): Promise<JSXEnvelope | null>
  write(blockHash: string, envelope: JSXEnvelope): Promise<void>
}

export function createShareMarkdownBlockRenderer(options?: {
  shareId?: string
  shareDigest?: string
  envelopeStore?: ShareEnvelopeStore
}) {
  const shareId = options?.shareId ?? 'inline'
  const shareDigest = (options?.shareDigest ?? 'live').slice(0, 12)
  const envelopeStore = options?.envelopeStore

  return async function renderShareBlock(source: string): Promise<JSXEnvelope> {
    ensureShareMarkdownClientsRegistered()
    const blockHash = sha256Hex(source).slice(0, 16)
    const key = `${ENVELOPE_CACHE_PREFIX}${shareId}:${shareDigest}:${blockHash}`
    const memory = memoryEnvelopeCache.get(key)
    if (memory) return memory
    const cached = (await envelopeStore?.read(blockHash)) ?? (await readCachedEnvelope(key))
    if (cached) validateNode(cached.__oneJSX)
    const envelope = cached ?? await renderShareMarkdownBlockLocal(source)
    memoryEnvelopeCache.set(key, envelope)
    if (memoryEnvelopeCache.size > 256) {
      const oldest = memoryEnvelopeCache.keys().next().value
      if (oldest) memoryEnvelopeCache.delete(oldest)
    }
    if (!cached) {
      void writeCachedEnvelope(key, envelope)
      void envelopeStore?.write(blockHash, envelope)
    }
    return envelope
  }
}
