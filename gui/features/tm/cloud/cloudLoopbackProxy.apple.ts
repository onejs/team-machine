import { CloudProxy, type CloudProxyRequest } from '../../../native/CloudProxyHost/CloudProxy.swift'
import type { Site } from '../types'
import { encryptionRandomBytes } from '../encryption/random'
import { decodeBase64, encodeBase64, encodeBase64URL } from '../encryption/encoding'
import {
  machineForActiveCloudSession,
  streamActiveCloudResource,
} from './cloudConnectionRuntime'

type SiteHTTPMethod = 'DELETE' | 'GET' | 'HEAD' | 'OPTIONS' | 'PATCH' | 'POST' | 'PUT'

type Registration = {
  readonly token: string
  readonly site: Site
}

const registrations = new Map<string, Registration>()
let originPromise: Promise<string> | undefined
let listening = false

export async function registerCloudSiteProxy(site: Site, targetURL: string): Promise<{
  readonly url: string
  readonly dispose: () => void
}> {
  const token = encodeBase64URL(encryptionRandomBytes(24))
  registrations.set(token, { token, site })
  try {
    const origin = await loopbackOrigin()
    const base = `/api/sites/${encodeURIComponent(site.id)}/proxy/`
    let suffix = ''
    try {
      const siteURL = new URL(site.url)
      const target = new URL(targetURL)
      if (target.origin === siteURL.origin) {
        suffix = target.pathname.replace(/^\/+/, '')
        if (target.search) suffix += target.search
      }
    } catch {}
    const separator = suffix.includes('?') ? '&' : '?'
    return {
      url: `${origin}${base}${suffix}${separator}agentbus_local=${token}`,
      dispose: () => registrations.delete(token),
    }
  } catch (error) {
    registrations.delete(token)
    throw error
  }
}

async function loopbackOrigin(): Promise<string> {
  if (!listening) {
    listening = true
    CloudProxy.onRequest((request) => {
      void handleRequest(request)
    })
  }
  originPromise ??= CloudProxy.start().then((port) => `http://127.0.0.1:${port}`).catch((error) => {
    originPromise = undefined
    throw error
  })
  return originPromise
}

async function handleRequest(request: CloudProxyRequest) {
  let began = false
  try {
    const target = new URL(request.target, 'http://127.0.0.1')
    const token =
      target.searchParams.get('agentbus_local') ??
      cookieValue(request.headers.cookie, 'agentbus_local')
    const registration = token ? registrations.get(token) : undefined
    if (!registration) throw new Error('cloud site proxy request is not registered')
    const pathPrefix = `/api/sites/${encodeURIComponent(registration.site.id)}/proxy`
    if (
      target.pathname !== pathPrefix &&
      target.pathname !== `${pathPrefix}/` &&
      !target.pathname.startsWith(`${pathPrefix}/`)
    ) {
      throw new Error('cloud site proxy request escaped its registered site')
    }
    if (!siteHTTPMethod(request.method)) {
      throw new Error('cloud site proxy received an unsupported method')
    }
    if (target.searchParams.has('agentbus_local')) {
      if (request.method !== 'GET' && request.method !== 'HEAD') {
        throw new Error('cloud site registration request must be a read')
      }
      target.searchParams.delete('agentbus_local')
      const cleanQuery = target.searchParams.toString()
      await CloudProxy.beginResponse(request.requestId, 302, {
        location: `${target.pathname}${cleanQuery ? `?${cleanQuery}` : ''}`,
        'x-team-machine-local-cookie': `agentbus_local=${registration.token}; Path=${pathPrefix}; HttpOnly; SameSite=Strict`,
        'cache-control': 'no-store',
      }, request.method !== 'HEAD')
      began = true
      await CloudProxy.endResponse(request.requestId)
      return
    }
    target.searchParams.delete('agentbus_local')
    const query = target.searchParams.toString()
    const body = decodeBase64(request.bodyBase64)
    if (
      (request.method === 'GET' || request.method === 'HEAD') &&
      body.byteLength !== 0
    ) {
      throw new Error('cloud site read carried a body')
    }
    const site = registration.site
    const machineID =
      site.machineId ??
      (site.sessionId ? await machineForActiveCloudSession(site.sessionId) : undefined)
    if (!machineID) throw new Error('cloud site has no owning machine')
    await streamActiveCloudResource({
      machineID,
      resourceKind: 'site',
      resourceID: site.id,
      method: 'POST',
      path: `/api/cloud/sites/${encodeURIComponent(site.id)}/proxy`,
      body: siteProxyEnvelope({
        method: request.method,
        path: target.pathname,
        query: query ? `?${query}` : '',
        headers: browserHeaders(request.headers),
        body,
      }),
      contentType: 'application/octet-stream',
      async onPrelude(prelude) {
        await CloudProxy.beginResponse(request.requestId, prelude.status, {
          ...prelude.headers,
          'x-team-machine-local-cookie': `agentbus_local=${registration.token}; Path=${pathPrefix}; HttpOnly; SameSite=Strict`,
          'cache-control': 'no-store',
        }, request.method !== 'HEAD' && prelude.status !== 204 && prelude.status !== 304)
        began = true
      },
      async onChunk(chunk) {
        await CloudProxy.writeResponse(request.requestId, encodeBase64(chunk))
      },
    })
    await CloudProxy.endResponse(request.requestId)
  } catch (error) {
    if (began) {
      await CloudProxy.abortResponse(request.requestId).catch(() => {})
      return
    }
    await CloudProxy
      .failResponse(
        request.requestId,
        error instanceof Error ? error.message : 'Cloud site unavailable',
      )
      .catch(() => {})
  }
}

function browserHeaders(
  headers: Readonly<Record<string, string>>,
): Readonly<Record<string, string>> {
  const selected: Record<string, string> = {}
  for (const name of [
    'accept',
    'accept-language',
    'authorization',
    'content-type',
    'cookie',
    'if-modified-since',
    'if-none-match',
    'origin',
    'range',
    'referer',
    'user-agent',
  ]) {
    const value = headers[name]
    if (!value) continue
    selected[name] =
      name === 'cookie'
        ? value
            .split(';')
            .map((part) => part.trim())
            .filter((part) => !part.startsWith('agentbus_local='))
            .join('; ')
        : value
  }
  return selected
}

function siteProxyEnvelope(options: {
  readonly method: SiteHTTPMethod
  readonly path: string
  readonly query: string
  readonly headers: Readonly<Record<string, string>>
  readonly body: Uint8Array
}): Uint8Array {
  const metadata = new TextEncoder().encode(
    JSON.stringify({
      version: 1,
      method: options.method,
      path: options.path,
      query: options.query,
      headers: options.headers,
    }),
  )
  if (metadata.byteLength > 64 * 1024) {
    throw new Error('cloud site request metadata is too large')
  }
  const envelope = new Uint8Array(4 + metadata.byteLength + options.body.byteLength)
  new DataView(envelope.buffer).setUint32(0, metadata.byteLength, false)
  envelope.set(metadata, 4)
  envelope.set(options.body, 4 + metadata.byteLength)
  return envelope
}

function siteHTTPMethod(value: string): value is SiteHTTPMethod {
  return (
    value === 'DELETE' ||
    value === 'GET' ||
    value === 'HEAD' ||
    value === 'OPTIONS' ||
    value === 'PATCH' ||
    value === 'POST' ||
    value === 'PUT'
  )
}

function cookieValue(raw: string | undefined, name: string): string | undefined {
  if (!raw) return undefined
  for (const part of raw.split(';')) {
    const separator = part.indexOf('=')
    if (separator < 0 || part.slice(0, separator).trim() !== name) continue
    return part.slice(separator + 1).trim()
  }
  return undefined
}
