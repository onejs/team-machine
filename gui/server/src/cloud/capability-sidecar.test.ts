import { expect, test } from 'bun:test'
import { x25519 } from '@noble/curves/ed25519.js'
import { sha256 } from '@noble/hashes/sha2.js'
import { connect } from 'node:net'

import type { CapabilityAuthorization } from '../../../features/tm/cloud/capabilityMiddleware'
import { CapabilityAuthorizer, CapabilityGrantMemo } from '../../../features/tm/cloud/capabilityMiddleware'
import { capabilityWebSocketProtocols } from '../../../features/tm/cloud/capabilityCarrier'
import { requestContextV1, socketUpStreamID } from '../../../features/tm/cloud/capabilityContext'
import { CapabilityRecordReader, encodeRecord } from '../../../features/tm/cloud/capabilityRecords'
import {
  CAPABILITY_REQUEST_STREAM_HEADER,
  encodeStreamDescriptorHeader,
} from '../../../features/tm/cloud/capabilityDataPlane'
import { CapabilityReplayGuard, deviceSharedSecret } from '../../../features/tm/cloud/capabilityGrant'
import { verifyPinnedMachineKey } from '../../../features/tm/cloud/capabilityRoute'
import { CapabilityStreamGuard, openCapabilityStream } from '../../../features/tm/cloud/streamFraming'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { startCapabilitySidecar } from './capability-sidecar'

const NOW = 1_800_000_000_000

function authorization(body: Uint8Array, contentType = ''): CapabilityAuthorization {
  const grant = {
    version: 1 as const,
    suite: 'HMAC-SHA256-X25519-HKDF-SHA256' as const,
    network_id: 'network-1',
    epoch: 1,
    grant_id: 'grant-1',
    machine_id: 'machine-1',
    session_id: 'session-1',
    scope: { methods: ['POST'] as const, path_prefix: '/api/sessions/session-1' },
    device_key_fingerprint: encodeBase64URL(new Uint8Array(32).fill(3)),
    issued_at_ms: NOW,
    expires_at_ms: NOW + 60_000,
    nonce: encodeBase64URL(new Uint8Array(16).fill(1)),
    mac: encodeBase64URL(new Uint8Array(32).fill(2)),
  }
  return {
    grant,
    proof: {
      version: 1,
      grant_id: grant.grant_id,
      method: 'POST',
      path: '/api/sessions/session-1/diff',
      query: '',
      content_type: contentType,
      body_length: body.byteLength,
      body_hash: 'body-hash',
      issued_at_ms: NOW,
      nonce: 'proof-nonce',
      proof: 'proof',
    },
    deviceKeyFingerprint: grant.device_key_fingerprint,
    sessionID: grant.session_id,
    body: body.slice(),
  }
}

function socketAuthorization(): CapabilityAuthorization {
  const value = authorization(new Uint8Array())
  return {
    ...value,
    grant: {
      ...value.grant,
      scope: { methods: ['WS'], path_prefix: '/api/sessions/session-1' },
    },
    proof: {
      ...value.proof,
      method: 'WS',
      path: '/api/sessions/session-1/terminal',
      content_type: '',
      body_length: 0,
    },
  }
}

const MOCK_SOCKET_PROTOCOLS = [
  'agentbus.v1',
  'agentbus-capability.a',
  'agentbus-proof.b',
] as const

test('the production sidecar refuses before the loopback daemon', async () => {
  let daemonCalls = 0
  const sidecar = startCapabilitySidecar({
    port: 0,
    authority: {
      authorize() {
        throw new Error('missing capability')
      },
      sharedSecret: () => undefined,
    },
    daemonOrigin: 'http://127.0.0.1:7777',
    daemonHeaders: {},
    fetch: (async () => {
      daemonCalls += 1
      return new Response('should not run')
    }) as unknown as typeof fetch,
    now: () => NOW,
  })
  try {
    const response = await fetch(`http://127.0.0.1:${sidecar.port}/api/sessions/session-1/diff`)
    expect(response.status).toBe(403)
    expect(await response.text()).toBe('forbidden')
    expect(response.headers.get('content-length')).toBe('9')
    expect(response.headers.get('connection')).toBe('close')
    expect(daemonCalls).toBe(0)
  } finally {
    sidecar.stop()
  }
})

test('the production sidecar forwards only the verified body and content type', async () => {
  let loopback: Request | undefined
  const expectedBody = new TextEncoder().encode('{"scope":"diff"}')
  const contentType = 'application/json; charset=utf-8'
  const grant = authorization(expectedBody, contentType).grant
  const requestStream = openCapabilityStream({
    grant,
    streamID: 'http-request:AAAAAAAAAAAAAAAA',
    direction: 'device-to-machine',
    sharedSecret: new Uint8Array(32).fill(7),
    randomBytes: (length) => new Uint8Array(length).fill(4),
  })
  const wireBody = encodeRecord(requestStream.encoder.encode(expectedBody, { final: true }))
  const sidecar = startCapabilitySidecar({
    port: 0,
    authority: {
      authorize(options) {
        return authorization(options.body, options.contentType)
      },
      sharedSecret: () => new Uint8Array(32).fill(7),
    },
    daemonOrigin: 'http://127.0.0.1:7777',
    daemonHeaders: {
      authorization: 'Bearer daemon',
      'x-team-machine-cloud-writer': 'writer-secret',
    },
    fetch: (async (request: RequestInfo | URL) => {
      loopback = request as Request
      return new Response('ok', { headers: { 'content-type': 'text/plain', 'content-length': '2' } })
    }) as typeof fetch,
    randomBytes: (length) => new Uint8Array(length).fill(3),
    now: () => NOW,
  })
  try {
    const response = await fetch(
      `http://127.0.0.1:${sidecar.port}/api/sessions/session-1/diff`,
      {
        method: 'POST',
        headers: {
          'content-type': contentType,
          [CAPABILITY_REQUEST_STREAM_HEADER]:
            encodeStreamDescriptorHeader(requestStream.descriptor),
        },
        body: new Uint8Array(wireBody).buffer,
      },
    )
    await response.arrayBuffer()
    expect(loopback?.headers.get('content-type')).toBe(contentType)
    expect(loopback?.headers.get('authorization')).toBe('Bearer daemon')
    expect(loopback?.headers.get('x-team-machine-cloud-writer')).toBe('writer-secret')
    expect(loopback?.headers.get('x-team-machine-authorized-device')).toBe(
      authorization(expectedBody).deviceKeyFingerprint,
    )
    expect(new Uint8Array(await loopback!.arrayBuffer())).toEqual(expectedBody)
  } finally {
    sidecar.stop()
  }
})

test('a refused websocket upgrade releases its authorized context', async () => {
  const refusals: string[] = []
  const sidecar = startCapabilitySidecar({
    port: 0,
    authority: {
      authorize: () => socketAuthorization(),
      sharedSecret: () => new Uint8Array(32).fill(7),
    },
    daemonOrigin: 'http://127.0.0.1:7777',
    daemonHeaders: {},
    now: () => NOW,
    onRefused: (error) => refusals.push(String(error)),
  })
  try {
    const sidecarPort = sidecar.port
    if (!sidecarPort) throw new Error('capability sidecar did not bind a port')
    for (let index = 0; index < 3; index += 1) {
      const response = await new Promise<string>((resolve, reject) => {
        const socket = connect(sidecarPort, '127.0.0.1')
        let received = ''
        socket.setEncoding('utf8')
        socket.on('connect', () => {
          socket.write([
            'GET /api/sessions/session-1/terminal HTTP/1.1',
            `Host: 127.0.0.1:${sidecarPort}`,
            'Upgrade: websocket',
            'Connection: Upgrade',
            `Sec-WebSocket-Protocol: ${MOCK_SOCKET_PROTOCOLS.join(', ')}`,
            '',
            '',
          ].join('\r\n'))
        })
        socket.on('data', (chunk) => {
          received += chunk
          if (received.includes('\r\n\r\n')) {
            socket.destroy()
            resolve(received)
          }
        })
        socket.on('end', () => resolve(received))
        socket.on('error', reject)
      })
      expect(response).toContain('403 Forbidden')
    }
    expect(refusals).toEqual([
      'Error: websocket upgrade was refused',
      'Error: websocket upgrade was refused',
      'Error: websocket upgrade was refused',
    ])
  } finally {
    sidecar.stop()
  }
})

test('a loopback websocket constructor failure closes and releases every context', async () => {
  const refusals: string[] = []
  class ThrowingLoopbackWebSocket {
    constructor() {
      throw new Error('loopback socket failed')
    }
  }
  const sidecar = startCapabilitySidecar({
    port: 0,
    authority: {
      authorize: () => socketAuthorization(),
      sharedSecret: () => new Uint8Array(32).fill(7),
    },
    daemonOrigin: 'http://127.0.0.1:7777',
    daemonHeaders: {},
    now: () => NOW,
    onRefused: (error) => refusals.push(String(error)),
    webSocket: ThrowingLoopbackWebSocket as unknown as Parameters<
      typeof startCapabilitySidecar
    >[0]['webSocket'],
  })
  try {
    for (let index = 0; index < 3; index += 1) {
      const client = new WebSocket(
        `ws://127.0.0.1:${sidecar.port}/api/sessions/session-1/terminal`,
        [...MOCK_SOCKET_PROTOCOLS],
      )
      const closed = await new Promise<{ code: number; reason: string }>((resolve, reject) => {
        const timeout = setTimeout(() => reject(new Error('setup failure did not close')), 1_000)
        client.onclose = (event) => {
          clearTimeout(timeout)
          resolve({ code: event.code, reason: event.reason })
        }
      })
      expect(refusals).toEqual([])
      expect(closed).toEqual({ code: 1011, reason: 'capability stream setup failed' })
    }
  } finally {
    sidecar.stop()
  }
})

test('a quiet attach survives its idle window while a dead one is still reaped', async () => {
  // reap sockets that stop exchanging traffic.
  const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => index + 1)
  const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => index + 33)
  const machinePublicKey = x25519.getPublicKey(machinePrivateKey)
  const devicePublicKey = x25519.getPublicKey(devicePrivateKey)
  const deviceFingerprint = encodeBase64URL(sha256(devicePublicKey))
  let randomCounter = 0
  const randomBytes = (length: number) => {
    randomCounter += 1
    return Uint8Array.from({ length }, (_, index) => (index * 17 + randomCounter * 29) & 0xff)
  }
  const IDLE_MS = 400
  const authorizer = new CapabilityAuthorizer({
    machineID: 'machine-1',
    networkID: 'network-1',
    epoch: 1,
    grantSecret: new Uint8Array(32).fill(7),
    machinePrivateKey,
    lookupDevice: (fingerprint) => (fingerprint === deviceFingerprint ? devicePublicKey : undefined),
    now: () => NOW,
    randomBytes,
    replayStore: new CapabilityReplayGuard(),
    grantLedger: new CapabilityGrantMemo(),
  })
  // a lifetime far past the idle window, so anything that closes this socket is
  // the idle path and not grant expiry.
  const grant = authorizer.mint({
    commandID: 'command-idle',
    grantID: 'grant-idle',
    deviceKeyFingerprint: deviceFingerprint,
    sessionID: 'session-1',
    scope: { methods: ['WS'], path_prefix: '/api/sessions/session-1' },
    lifetimeMs: 60_000,
  })
  const machineKey = verifyPinnedMachineKey({
    route: {
      version: 1,
      session_id: 'session-1',
      machine_id: 'machine-1',
      state: 'running',
      tunnel_origin: 'https://machine-1.example.com',
      tailscale_origins: [],
      machine_public_key: encodeBase64URL(machinePublicKey),
      encryption_key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
      online: true,
      lease_expires_at_ms: NOW + 600_000,
    },
    pinned: {
      version: 1,
      machine_id: 'machine-1',
      public_key: encodeBase64URL(machinePublicKey),
      key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
    },
  })
  const path = '/api/sessions/session-1/terminal'
  const offer = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey,
    path,
    issuedAtMs: NOW,
    randomBytes,
  })
  const sharedSecret = deviceSharedSecret({ devicePrivateKey, machineKey })
  const context = requestContextV1({ grant, proof: offer.proof, carrier: 'ws:agentbus.v1' })
  const deviceStream = openCapabilityStream({
    grant,
    streamID: socketUpStreamID(context),
    direction: 'device-to-machine',
    sharedSecret,
    randomBytes,
  })

  class SilentUpstream {
    readyState = 1
    binaryType = 'blob'
    onopen: ((event: Event) => void) | null = null
    onmessage: ((event: MessageEvent) => void) | null = null
    onclose: ((event: CloseEvent) => void) | null = null
    onerror: ((event: Event) => void) | null = null
    constructor(
      readonly url: string,
      readonly options: { headers: Readonly<Record<string, string>> },
    ) {
      queueMicrotask(() => this.onopen?.(new Event('open')))
    }
    send() {}
    close() {
      this.readyState = 3
    }
  }

  const sidecar = startCapabilitySidecar({
    port: 0,
    authority: {
      authorize: (options) => authorizer.authorize(options),
      sharedSecret: (fingerprint) =>
        fingerprint === deviceFingerprint
          ? x25519.getSharedSecret(machinePrivateKey, devicePublicKey)
          : undefined,
    },
    daemonOrigin: 'http://127.0.0.1:7777',
    daemonHeaders: { authorization: 'Bearer daemon' },
    randomBytes,
    now: () => NOW,
    idleTimeoutMs: IDLE_MS,
    webSocket: SilentUpstream as unknown as Parameters<typeof startCapabilitySidecar>[0]['webSocket'],
  })
  const client = new WebSocket(`ws://127.0.0.1:${sidecar.port}${path}`, [...offer.protocols])
  client.binaryType = 'arraybuffer'
  try {
    await new Promise<void>((resolve, reject) => {
      client.onopen = () => resolve()
      client.onerror = () => reject(new Error('device websocket failed to open'))
    })
    client.send(JSON.stringify(deviceStream.descriptor))

    // now say NOTHING, from either side, for several full idle windows. before
    // the heartbeat this closed at IDLE_MS with 1008 'idle timeout expired'.
    const closed = await new Promise<{ code: number; reason: string } | null>((resolve) => {
      const settle = setTimeout(() => resolve(null), IDLE_MS * 4)
      client.onclose = (event) => {
        clearTimeout(settle)
        resolve({ code: event.code, reason: event.reason })
      }
    })
    expect(closed).toBeNull()
    expect(client.readyState).toBe(WebSocket.OPEN)
  } finally {
    client.close()
    sidecar.stop()
  }
})

test('the production websocket accepts encrypted device bytes before loopback opens', async () => {
  const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => index + 1)
  const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => index + 33)
  const machinePublicKey = x25519.getPublicKey(machinePrivateKey)
  const devicePublicKey = x25519.getPublicKey(devicePrivateKey)
  const deviceFingerprint = encodeBase64URL(sha256(devicePublicKey))
  let randomCounter = 0
  const randomBytes = (length: number) => {
    randomCounter += 1
    return Uint8Array.from(
      { length },
      (_, index) => (index * 17 + randomCounter * 29) & 0xff,
    )
  }
  const authorizer = new CapabilityAuthorizer({
    machineID: 'machine-1',
    networkID: 'network-1',
    epoch: 1,
    grantSecret: new Uint8Array(32).fill(7),
    machinePrivateKey,
    lookupDevice: (fingerprint) =>
      fingerprint === deviceFingerprint ? devicePublicKey : undefined,
    now: () => NOW,
    randomBytes,
    replayStore: new CapabilityReplayGuard(),
    grantLedger: new CapabilityGrantMemo(),
  })
  const grant = authorizer.mint({
    commandID: 'command-1',
    grantID: 'grant-1',
    deviceKeyFingerprint: deviceFingerprint,
    sessionID: 'session-1',
    scope: { methods: ['WS'], path_prefix: '/api/sessions/session-1' },
    lifetimeMs: 500,
  })
  const machineKey = verifyPinnedMachineKey({
    route: {
      version: 1,
      session_id: 'session-1',
      machine_id: 'machine-1',
      state: 'running',
      tunnel_origin: 'https://machine-1.example.com',
      tailscale_origins: [],
      machine_public_key: encodeBase64URL(machinePublicKey),
      encryption_key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
      online: true,
      lease_expires_at_ms: NOW + 60_000,
    },
    pinned: {
      version: 1,
      machine_id: 'machine-1',
      public_key: encodeBase64URL(machinePublicKey),
      key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
    },
  })
  const path = '/api/sessions/session-1/terminal'
  const offer = capabilityWebSocketProtocols({
    grant,
    devicePrivateKey,
    machineKey,
    path,
    issuedAtMs: NOW,
    randomBytes,
  })
  const sharedSecret = deviceSharedSecret({ devicePrivateKey, machineKey })
  const context = requestContextV1({ grant, proof: offer.proof, carrier: 'ws:agentbus.v1' })
  const deviceStream = openCapabilityStream({
    grant,
    streamID: socketUpStreamID(context),
    direction: 'device-to-machine',
    sharedSecret,
    randomBytes,
  })

  const upstreams: DeferredLoopbackWebSocket[] = []
  class DeferredLoopbackWebSocket {
    readyState = 0
    binaryType = 'blob'
    onopen: ((event: Event) => void) | null = null
    onmessage: ((event: MessageEvent) => void) | null = null
    onclose: ((event: CloseEvent) => void) | null = null
    onerror: ((event: Event) => void) | null = null
    readonly sent: Array<string | Uint8Array> = []

    constructor(
      readonly url: string,
      readonly options: { headers: Readonly<Record<string, string>> },
    ) {
      upstreams.push(this)
    }

    send(value: string | ArrayBufferView | ArrayBuffer) {
      if (typeof value === 'string') {
        this.sent.push(value)
        return
      }
      this.sent.push(new Uint8Array(value instanceof ArrayBuffer ? value : value.buffer.slice(
        value.byteOffset,
        value.byteOffset + value.byteLength,
      )))
    }

    close() {
      this.readyState = 3
    }

    open() {
      this.readyState = 1
      this.onopen?.(new Event('open'))
    }

    emit(value: string) {
      this.onmessage?.(new MessageEvent('message', { data: value }))
    }

    finish() {
      this.readyState = 3
      this.onclose?.(new CloseEvent('close', { code: 1000 }))
    }
  }

  const sidecar = startCapabilitySidecar({
    port: 0,
    authority: {
      authorize: (options) => authorizer.authorize(options),
      sharedSecret: (fingerprint) =>
        fingerprint === deviceFingerprint
          ? x25519.getSharedSecret(machinePrivateKey, devicePublicKey)
          : undefined,
    },
    daemonOrigin: 'http://127.0.0.1:7777',
    daemonHeaders: {
      authorization: 'Bearer daemon',
      'x-team-machine-cloud-writer': 'writer-secret',
    },
    randomBytes,
    now: () => NOW,
    webSocket: DeferredLoopbackWebSocket as unknown as Parameters<
      typeof startCapabilitySidecar
    >[0]['webSocket'],
  })
  const client = new WebSocket(
    `ws://127.0.0.1:${sidecar.port}${path}`,
    [...offer.protocols],
  )
  let partialClient: WebSocket | undefined
  client.binaryType = 'arraybuffer'
  try {
    const descriptorPromise = new Promise<string>((resolve, reject) => {
      client.onmessage = (event) =>
        typeof event.data === 'string'
          ? resolve(event.data)
          : reject(new Error('sidecar descriptor was not text'))
    })
    await new Promise<void>((resolve, reject) => {
      client.onopen = () => resolve()
      client.onerror = () => reject(new Error('device websocket failed to open'))
    })
    client.send(JSON.stringify(deviceStream.descriptor))
    const firstInput = JSON.stringify({
      op: 'term.input',
      session: 'session-1',
      stream_id: 'term:test-stream',
      input_seq: 1,
      bytes_b64: 'bHMgLWxhDQ==',
    })
    const typed = new TextEncoder().encode(firstInput)
    client.send(encodeRecord(deviceStream.encoder.encode(typed, { final: false })))
    const attach = JSON.stringify({
      op: 'term.attach',
      session: 'session-1',
      viewport: { cols: 80, rows: 24 },
      authoritative: true,
      history: true,
      focus: true,
    })
    client.send(
      encodeRecord(
        deviceStream.encoder.encode(new TextEncoder().encode(attach), { final: false }),
      ),
    )
    const resize = JSON.stringify({
      op: 'term.resize',
      session: 'session-1',
      viewport: { cols: 80, rows: 24 },
    })
    client.send(
      encodeRecord(
        deviceStream.encoder.encode(new TextEncoder().encode(resize), { final: false }),
      ),
    )
    // scrollback paging has to survive the proxy: the mobile terminal pages one
    // bounded history chunk on attach, and while this op was missing from the
    // allowlist the phone's terminal went permanently blank on the cloud path.
    const history = JSON.stringify({
      op: 'term.history',
      session: 'session-1',
      until_offset: 4096,
      max_bytes: 32 * 1024,
    })
    client.send(
      encodeRecord(
        deviceStream.encoder.encode(new TextEncoder().encode(history), { final: false }),
      ),
    )
    // a frame this proxy will not forward must be refused on its own, WITHOUT
    // taking the live terminal down. Closing the socket over one unknown op is
    // what escalated a missing feature into a blank screen and a reconnect loop.
    const refusedOp = JSON.stringify({ op: 'term.not-a-real-op', session: 'session-1' })
    client.send(
      encodeRecord(
        deviceStream.encoder.encode(new TextEncoder().encode(refusedOp), { final: false }),
      ),
    )
    // an oversized page would come back too big for a 64 KiB frame, so it is
    // refused at the request, again without closing.
    const oversizedHistory = JSON.stringify({
      op: 'term.history',
      session: 'session-1',
      until_offset: 4096,
      max_bytes: 512 * 1024,
    })
    client.send(
      encodeRecord(
        deviceStream.encoder.encode(new TextEncoder().encode(oversizedHistory), { final: false }),
      ),
    )

    const descriptor = JSON.parse(await descriptorPromise)
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(upstreams).toHaveLength(1)
    expect(upstreams[0].sent).toHaveLength(0)
    expect(upstreams[0].url).toBe('ws://127.0.0.1:7777/ws')
    expect(upstreams[0].options.headers.authorization).toBe('Bearer daemon')
    expect(upstreams[0].options.headers['x-team-machine-cloud-writer']).toBe('writer-secret')

    upstreams[0].open()
    await new Promise((resolve) => setTimeout(resolve, 10))
    expect(upstreams[0].sent[0]).toBe(firstInput)
    expect(upstreams[0].sent[1]).toBe(attach)
    expect(upstreams[0].sent[2]).toBe(resize)
    expect(upstreams[0].sent[3]).toBe(history)
    // the unknown op and the oversized page were refused, so nothing beyond the
    // four legitimate frames reached the daemon...
    expect(upstreams[0].sent).toHaveLength(4)
    // ...and the terminal is still up, which is the whole point of refusing
    // rather than closing.
    expect(client.readyState).toBe(WebSocket.OPEN)

    const encryptedOutput = new Promise<ArrayBuffer>((resolve, reject) => {
      client.onmessage = (event) =>
        event.data instanceof ArrayBuffer
          ? resolve(event.data)
          : reject(new Error('sidecar record was not binary'))
    })
    const daemonEvent = JSON.stringify({
      type: 'term.output',
      session_id: 'session-1',
      bytes_b64: 'JCA=',
    })
    upstreams[0].emit(daemonEvent)
    const recordReader = new CapabilityRecordReader()
    const frames = recordReader.push(new Uint8Array(await encryptedOutput))
    const decoder = new CapabilityStreamGuard().openDecoder({
      grant,
      descriptor,
      sharedSecret,
    })
    expect(new TextDecoder().decode(decoder.decode(frames[0]).plaintext)).toBe(daemonEvent)

    const encryptedFinal = new Promise<ArrayBuffer>((resolve, reject) => {
      client.onmessage = (event) =>
        event.data instanceof ArrayBuffer
          ? resolve(event.data)
          : reject(new Error('sidecar final record was not binary'))
    })
    upstreams[0].finish()
    const finalFrames = recordReader.push(new Uint8Array(await encryptedFinal))
    expect(finalFrames).toHaveLength(1)
    expect(decoder.decode(finalFrames[0]).final).toBe(true)
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(client.readyState).toBe(WebSocket.OPEN)

    const expired = await new Promise<{ code: number; reason: string }>((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error('capability socket did not expire')), 2_000)
      client.onclose = (event) => {
        clearTimeout(timeout)
        resolve({ code: event.code, reason: event.reason })
      }
    })
    expect(expired).toEqual({ code: 1008, reason: 'capability stream expired' })

    const partialGrant = authorizer.mint({
      commandID: 'command-2',
      grantID: 'grant-2',
      deviceKeyFingerprint: deviceFingerprint,
      sessionID: 'session-1',
      scope: { methods: ['WS'], path_prefix: '/api/sessions/session-1' },
      lifetimeMs: 20_000,
    })
    const partialOffer = capabilityWebSocketProtocols({
      grant: partialGrant,
      devicePrivateKey,
      machineKey,
      path,
      issuedAtMs: NOW,
      randomBytes,
    })
    const partialContext = requestContextV1({
      grant: partialGrant,
      proof: partialOffer.proof,
      carrier: 'ws:agentbus.v1',
    })
    const partialStream = openCapabilityStream({
      grant: partialGrant,
      streamID: socketUpStreamID(partialContext),
      direction: 'device-to-machine',
      sharedSecret,
      randomBytes,
    })
    partialClient = new WebSocket(
      `ws://127.0.0.1:${sidecar.port}${path}`,
      [...partialOffer.protocols],
    )
    await new Promise<void>((resolve, reject) => {
      partialClient!.onopen = () => resolve()
      partialClient!.onerror = () => reject(new Error('partial device websocket failed to open'))
    })
    partialClient.send(JSON.stringify(partialStream.descriptor))
    const partialRecord = encodeRecord(
      partialStream.encoder.encode(new TextEncoder().encode('x'), { final: false }),
    )
    partialClient.send(partialRecord.slice(0, 1))
    const partialClosed = await new Promise<{ code: number; reason: string }>((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error('partial capability record was not cut off')), 12_000)
      partialClient!.onclose = (event) => {
        clearTimeout(timeout)
        resolve({ code: event.code, reason: event.reason })
      }
    })
    expect(partialClosed.code).toBe(1008)
    expect(partialClosed.reason).toMatch(/record deadline expired/)
  } finally {
    partialClient?.close()
    client.close()
    sidecar.stop()
  }
}, 15_000)
