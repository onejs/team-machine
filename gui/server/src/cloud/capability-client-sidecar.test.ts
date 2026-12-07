import { expect, test } from 'bun:test'
import { x25519 } from '@noble/curves/ed25519.js'
import { sha256 } from '@noble/hashes/sha2.js'

import { createPinnedCapabilityClient } from '../../../features/tm/cloud/capabilityClient'
import { CAPABILITY_RESPONSE_LENGTH_HEADER } from '../../../features/tm/cloud/capabilityDataPlane'
import {
  CAPABILITY_GRANT_HEADER,
  CAPABILITY_PROOF_HEADER,
  CapabilityAuthorizer,
  CapabilityGrantMemo,
} from '../../../features/tm/cloud/capabilityMiddleware'
import { CapabilityReplayGuard } from '../../../features/tm/cloud/capabilityGrant'
import type { CloudControlPlane } from '../../../features/tm/cloud/cloudControlPlane'
import { parseCloudCommandEnvelope } from '../../../features/tm/cloud/controlProtocol'
import type { AssembledCloudTarget } from '../../../features/tm/cloud/cloudTargetAssembly'
import {
  decryptCloudCommand,
  encryptCloudCommandResult,
} from '../../../features/tm/encryption/commandEnvelope'
import type { DeviceKeyStore } from '../../../features/tm/encryption/deviceKeyStoreContract'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import type { HydratedCloudCommandRow as CloudCommandRow } from '../../../features/tm/cloud/commandBodies'
import { startCapabilitySidecar } from './capability-sidecar'
import { createFleetCapabilityRuntime } from './fleet-capability-runtime'

const NOW = 1_800_000_000_000

test('the production capability client reaches the real sidecar over HTTP and terminal WS', async () => {
  const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => index + 1)
  const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => index + 41)
  const machinePublicKey = x25519.getPublicKey(machinePrivateKey)
  const devicePublicKey = x25519.getPublicKey(devicePrivateKey)
  const deviceFingerprint = encodeBase64URL(sha256(devicePublicKey))
  const contentKey = new Uint8Array(32).fill(19)
  let randomCounter = 0
  const randomBytes = (length: number) => {
    randomCounter += 1
    return Uint8Array.from({ length }, (_, index) => (index * 23 + randomCounter * 31) & 0xff)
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
  const contentReaders: Array<string | null> = []
  const launchRequests: Array<{ method: string; query: string; authority: string | null; body: unknown }> = []
  const voiceRequests: Array<{
    query: string
    contentType: string | null
    body: Uint8Array
  }> = []
  const tunnelPostBodies: Array<{ path: string; body: Uint8Array }> = []
  const fleetCapabilityHeaders: Array<{ grant: boolean; proof: boolean }> = []
  const structuredRequests: Array<{ method: string; path: string; query: string; contentType: string | null; body: unknown }> = []

  const upstreams: LoopbackTerminalWebSocket[] = []
  class LoopbackTerminalWebSocket {
    readyState = 0
    binaryType = 'blob'
    onopen: ((event: Event) => void) | null = null
    onmessage: ((event: MessageEvent) => void) | null = null
    onclose: ((event: CloseEvent) => void) | null = null
    onerror: ((event: Event) => void) | null = null
    readonly sent: string[] = []
    onSent: ((value: string) => void) | undefined

    constructor(
      readonly url: string,
      readonly options: { headers: Readonly<Record<string, string>> },
    ) {
      upstreams.push(this)
      setTimeout(() => {
        this.readyState = 1
        this.onopen?.(new Event('open'))
      }, 0)
    }

    send(value: string) {
      if (typeof value !== 'string') throw new Error('daemon terminal input must be text')
      this.sent.push(value)
      this.onSent?.(value)
    }

    close() {
      this.readyState = 3
    }

    emit(value: Record<string, unknown>) {
      this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(value) }))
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
    fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
      const request = new Request(input, init)
      const url = new URL(request.url)
      if (url.pathname === '/api/voice/transcribe') {
        voiceRequests.push({
          query: url.search,
          contentType: request.headers.get('content-type'),
          body: new Uint8Array(await request.arrayBuffer()),
        })
        const body = JSON.stringify({ text: 'voice transcript' })
        return new Response(body, {
          headers: {
            'content-length': String(new TextEncoder().encode(body).byteLength),
            'content-type': 'application/json',
          },
        })
      }
      if (url.pathname === '/api/cloud/identity') {
        const body = JSON.stringify({
          version: 1,
          machine_id: 'machine-1',
          public_key: encodeBase64URL(machinePublicKey),
          key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
        })
        return new Response(body, {
          headers: {
            'content-length': String(new TextEncoder().encode(body).byteLength),
            'content-type': 'application/json',
          },
        })
      }
      if (url.pathname === '/api/fleet/spawn-preview' || url.pathname === '/api/fleet/search') {
        const body = await request.json()
        structuredRequests.push({ method: request.method, path: url.pathname, query: url.search, contentType: request.headers.get('content-type'), body })
        const response = JSON.stringify({ owner: 'machine-1', request: body })
        return new Response(response, { headers: { 'content-length': String(new TextEncoder().encode(response).byteLength), 'content-type': 'application/json' } })
      }
      if (url.pathname === '/api/fleet/launch-lookup' || url.pathname === '/api/fleet/launch-settle') {
        launchRequests.push({ method: request.method, query: url.search,
          authority: request.headers.get('x-team-machine-content-reader'),
          body: request.method === 'POST' ? await request.json() : null })
        return Response.json({ found: false })
      }
      if (url.pathname === '/api/fleet') {
        const body = JSON.stringify({ machines: [{ id: 'machine-1' }] })
        return new Response(body, {
          headers: {
            'content-length': String(new TextEncoder().encode(body).byteLength),
            'content-type': 'application/json',
          },
        })
      }
      if (url.pathname === '/api/sessions/session-1/transcript') {
        contentReaders.push(request.headers.get('x-team-machine-content-reader'))
        const body = JSON.stringify({
          raw: { machine_id: 'machine-1', state: 'exited', exit_code: 0, text: 'TM_CARGO_ADMIT_OK\n' },
        })
        return new Response(body, {
          headers: {
            'content-type': 'application/json',
            'content-length': String(new TextEncoder().encode(body).byteLength),
          },
        })
      }
      const body = JSON.stringify({ screen_b64: 'JCA=' })
      return new Response(body, {
        headers: {
          'content-length': String(new TextEncoder().encode(body).byteLength),
          'content-type': 'application/json',
        },
      })
    }) as unknown as typeof fetch,
    randomBytes,
    now: () => NOW,
    webSocket: LoopbackTerminalWebSocket as unknown as Parameters<
      typeof startCapabilitySidecar
    >[0]['webSocket'],
  })

  const sidecarOrigin = `http://127.0.0.1:${sidecar.port}`
  const tunnelOrigin = 'https://machine-1.example.com'
  const route = {
    version: 1 as const,
    session_id: 'session-1',
    machine_id: 'machine-1',
    state: 'running' as const,
    tunnel_origin: tunnelOrigin,
    tailscale_origins: [],
    machine_public_key: encodeBase64URL(machinePublicKey),
    encryption_key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
    online: true,
    lease_expires_at_ms: NOW + 600_000,
  }
  const store: DeviceKeyStore = {
    availability: async () => ({ available: true, provider: 'one-secure-store' }),
    listDeviceKeys: async () => [
      {
        version: 1,
        algorithm: 'X25519',
        deviceID: 'phone-1',
        keyFingerprint: deviceFingerprint,
        publicKey: devicePublicKey,
        privateKey: devicePrivateKey,
        createdAtMs: NOW - 1_000,
      },
    ],
    saveDeviceKey: async () => {},
    removeDeviceKey: async () => {},
    listContentKeys: async () => [
      { version: 1, networkID: 'network-1', epoch: 1, key: contentKey, installedAtMs: NOW },
    ],
    saveContentKey: async () => {},
    removeContentKey: async () => {},
  }
  const snapshot: AssembledCloudTarget = {
    networkID: 'network-1',
    adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
    pinnedMachineKey: {
      version: 1,
      machine_id: 'machine-1',
      public_key: encodeBase64URL(machinePublicKey),
      key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
    },
    target: {
      networkOrigin: 'http://127.0.0.1:8787/network-1',
      auth: 'phone-token',
      store,
      status: {
        version: 1,
        network_id: 'network-1',
        enrollment_request_id: 'enrollment-1',
        recipient_device_id: 'phone-1',
        recipient: {
          version: 1,
          algorithm: 'X25519',
          public_key: encodeBase64URL(devicePublicKey),
          key_fingerprint: deviceFingerprint,
        },
        state: 'active',
        current_epoch: 1,
        wrapped_epochs: [1],
        acknowledged_epochs: [1],
      },
    },
  }

  let relayContentReader: string | null | undefined
  let stripCallerBinding = false
  const directFetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init)
    const url = new URL(request.url)
    if (url.origin === tunnelOrigin) {
      if (url.pathname === '/api/fleet') {
        fleetCapabilityHeaders.push({
          grant: request.headers.has(CAPABILITY_GRANT_HEADER),
          proof: request.headers.has(CAPABILITY_PROOF_HEADER),
        })
      }
      if (request.method === 'POST') {
        tunnelPostBodies.push({
          path: url.pathname,
          body: new Uint8Array(await request.clone().arrayBuffer()),
        })
      }
      if (stripCallerBinding) {
        const proof = JSON.parse(
          Buffer.from(request.headers.get(CAPABILITY_PROOF_HEADER)!, 'base64url').toString()
        )
        delete proof.caller_authority_hash
        request.headers.set(
          CAPABILITY_PROOF_HEADER,
          Buffer.from(JSON.stringify(proof)).toString('base64url')
        )
      }
      if (relayContentReader !== undefined) {
        if (relayContentReader === null) {
          request.headers.delete('x-team-machine-content-reader')
        } else {
          request.headers.set('x-team-machine-content-reader', relayContentReader)
        }
      }
      return fetch(new Request(`${sidecarOrigin}${url.pathname}${url.search}`, request))
    }
    throw new Error(`unexpected request ${request.method} ${request.url}`)
  }
  const mobileBufferedFetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const response = await directFetch(input, init)
    return {
      headers: response.headers,
      body: null,
      arrayBuffer: () => response.arrayBuffer(),
    } as Response
  }
  let commandRow: CloudCommandRow | undefined
  const commandPurposes = new Map<string, string>()
  const subscriptionPurposes: string[] = []
  const controlPlane: CloudControlPlane = {
    resolveMachine(machineID) {
      expect(machineID).toBe('machine-1')
      return snapshot.pinnedMachineKey
    },
    async resolveMachineRoute(machineID) {
      expect(machineID).toBe('machine-1')
      return {
        route: {
          version: 1,
          machine_id: 'machine-1',
          tunnel_origin: tunnelOrigin,
          tailscale_origins: [],
          machine_public_key: route.machine_public_key,
          encryption_key_fingerprint: route.encryption_key_fingerprint,
          interval_ms: 15_000,
          online: true,
          lease_expires_at_ms: NOW + 600_000,
        },
        registryMachinePin: snapshot.pinnedMachineKey,
      }
    },
    async resolveProject() {
      throw new Error('unexpected project resolution')
    },
    async resolveWorktree() {
      throw new Error('unexpected worktree resolution')
    },
    async resolveSession(sessionID) {
      expect(sessionID).toBe('session-1')
      return { route, registryMachinePin: snapshot.pinnedMachineKey }
    },
    enqueue(value) {
      const server = (async () => {
        const envelope = parseCloudCommandEnvelope(value)
        const payload = decryptCloudCommand({ envelope, contentKey }) as {
          purpose:
            | 'terminal'
            | 'conversation'
            | 'session-read'
            | 'voice'
            | 'machine-probe'
            | 'fleet-read'
            | 'spawn-preview'
            | 'fleet-search'
            | 'launch-settle'
            | 'resource-read'
            | 'workspace-file'
            | 'attachment-upload'
          device_key_fingerprint: string
        }
        commandPurposes.set(envelope.command_id, payload.purpose)
        const sessionID =
          payload.purpose !== 'terminal' && payload.purpose !== 'conversation' && payload.purpose !== 'session-read'
            ? null
            : 'session-1'
        const grant = authorizer.mint({
          commandID: envelope.command_id,
          grantID: envelope.command_id,
          deviceKeyFingerprint: payload.device_key_fingerprint,
          sessionID,
          scope:
            payload.purpose === 'terminal'
              ? { methods: ['WS'], path_prefix: '/api/sessions/session-1/terminal' }
              : payload.purpose === 'conversation'
                ? { methods: ['WS'], path_prefix: '/api/sessions/session-1/timeline' }
              : payload.purpose === 'voice'
                ? { methods: ['POST'], path_prefix: '/api/voice/transcribe' }
                : payload.purpose === 'machine-probe'
                  ? { methods: ['GET'], path_prefix: '/api/cloud/identity' }
                  : payload.purpose === 'fleet-read'
                    ? { methods: ['GET'], path_prefix: '/api/fleet' }
                    : payload.purpose === 'launch-settle'
                      ? { methods: ['POST'], path_prefix: '/api/fleet/launch-settle' }
                    : payload.purpose === 'spawn-preview'
                      ? { methods: ['POST'], path_prefix: '/api/fleet/spawn-preview' }
                      : payload.purpose === 'fleet-search'
                        ? { methods: ['POST'], path_prefix: '/api/fleet/search' }
                : { methods: ['GET'], path_prefix: '/api/sessions/session-1' },
          lifetimeMs: 300_000,
        })
        const result = encryptCloudCommandResult({
          networkID: 'network-1',
          epoch: 1,
          contentKey,
          commandID: envelope.command_id,
          machineID: 'machine-1',
          recipientDeviceID: 'phone-1',
          payload: { grant },
          randomBytes,
        })
        commandRow = {
          command_id: envelope.command_id,
          machine_id: 'machine-1',
          session_id: sessionID,
          kind: envelope.kind,
          requesting_device_id: 'phone-1',
          state: 'applied',
          created_at_ms: NOW,
          acknowledged_at_ms: NOW,
          envelope,
          acknowledgement: {
            version: 1,
            command_id: envelope.command_id,
            status: 'applied',
            result,
          },
        }
        return { type: 'success' as const }
      })()
      return { server }
    },
    async waitForCommand(commandID) {
      subscriptionPurposes.push(commandPurposes.get(commandID) ?? 'missing')
      expect(commandRow).toMatchObject({
        command_id: commandID,
        machine_id: 'machine-1',
        state: 'applied',
      })
      expect(commandRow?.command_id).toBe(commandID)
      return commandRow!
    },
    async waitForSessionStopped() {
      throw new Error('unexpected session stop wait')
    },
  }

  try {
    const unsignedFleet = await fetch(`${sidecarOrigin}/api/fleet`)
    expect(unsignedFleet.status).toBe(403)

    const fleetClient = await createPinnedCapabilityClient({
      snapshot,
      controlPlane,
      machineID: 'machine-1',
      intent: { purpose: 'fleet-read' },
      fetch: directFetch as typeof fetch,
      now: () => NOW,
    })
    const fleet = await fleetClient.fetch('/api/fleet')
    expect(fleet.prelude.status).toBe(200)
    expect(JSON.parse(new TextDecoder().decode(fleet.body))).toEqual({
      machines: [{ id: 'machine-1' }],
    })
    expect(fleetCapabilityHeaders).toEqual([{ grant: true, proof: true }])

    for (const [purpose, path] of [
      ['spawn-preview', '/api/fleet/spawn-preview'], ['fleet-search', '/api/fleet/search'],
    ] as const) {
      const client = await createPinnedCapabilityClient({ snapshot, controlPlane, machineID: 'machine-1', intent: { purpose }, fetch: directFetch as typeof fetch, now: () => NOW })
      const body = { query: 'é'.repeat(512), plan: { actor: { grants: Array.from({ length: 24 }, (_, i) => ({ action: `fixture.action${i}`, scope: 'network' })) } } }
      expect(new URLSearchParams({ plan: JSON.stringify(body) }).toString().length).toBeGreaterThan(2048)
      const chunks: Uint8Array[] = []
      await client.stream('POST', path, '', new TextEncoder().encode(JSON.stringify(body)), 'application/json', {
        onPrelude: (prelude) => { expect(prelude.status).toBe(200) },
        onChunk: (chunk) => { chunks.push(chunk) },
      })
      expect(JSON.parse(Buffer.concat(chunks).toString())).toEqual({ owner: 'machine-1', request: body })
      expect(structuredRequests.at(-1)).toEqual({ method: 'POST', path, query: '', contentType: 'application/json', body })
      const posted = tunnelPostBodies.at(-1)!
      const plaintext = new TextEncoder().encode(JSON.stringify(body))
      expect(posted.path).toBe(path)
      expect(posted.body).not.toEqual(plaintext)
      expect(posted.body.byteLength).toBeGreaterThan(plaintext.byteLength)
    }
    const probeClient = await createPinnedCapabilityClient({
      snapshot,
      controlPlane,
      machineID: 'machine-1',
      intent: { purpose: 'machine-probe' },
      carrierOrigin: tunnelOrigin,
      fetch: mobileBufferedFetch as typeof fetch,
      now: () => NOW,
    })
    const probe = await probeClient.fetch('/api/cloud/identity')
    expect(JSON.parse(new TextDecoder().decode(probe.body))).toEqual(
      snapshot.pinnedMachineKey,
    )

    let oversizedBodyRead = false
    const oversizedFetch = async (input: RequestInfo | URL, init?: RequestInit) => {
      const response = await directFetch(input, init)
      const headers = new Headers(response.headers)
      headers.set(CAPABILITY_RESPONSE_LENGTH_HEADER, String(500 * 1024 * 1024))
      return {
        headers,
        body: null,
        arrayBuffer: async () => {
          oversizedBodyRead = true
          return response.arrayBuffer()
        },
      } as Response
    }
    const oversizedProbeClient = await createPinnedCapabilityClient({
      snapshot,
      controlPlane,
      machineID: 'machine-1',
      intent: { purpose: 'machine-probe' },
      carrierOrigin: tunnelOrigin,
      fetch: oversizedFetch as typeof fetch,
      now: () => NOW,
    })
    await expect(oversizedProbeClient.fetch('/api/cloud/identity')).rejects.toThrow(
      'capability response is missing a bounded content length',
    )
    expect(oversizedBodyRead).toBe(false)

    const httpClient = await createPinnedCapabilityClient({
      snapshot,
      controlPlane,
      sessionID: 'session-1',
      intent: { purpose: 'session-read' },
      fetch: directFetch as typeof fetch,
      now: () => NOW,
    })
    const reader = encodeBase64URL(new TextEncoder().encode(JSON.stringify({ proof: 'owner-verifies-this' })))
    const chunks: Uint8Array[] = []
    const read = await httpClient.stream('GET', '/api/sessions/session-1/transcript', '?raw=true&since=0',
      new Uint8Array(), '', { onPrelude: () => {}, onChunk: (chunk) => { chunks.push(chunk) } }, reader)
    expect(read.prelude.status).toBe(200)
    expect(contentReaders.at(-1)).toBe(reader)
    expect(chunks.length).toBeGreaterThan(0)

    // the relay has no endpoint key, only an opaque proof captured from another caller.
    const otherReader = encodeBase64URL(
      new TextEncoder().encode(JSON.stringify({ proof: 'other-caller' }))
    )
    const forwardedBeforeAttack = contentReaders.length
    const readAsCaller = (authority?: string) =>
      httpClient.stream(
        'GET',
        '/api/sessions/session-1/transcript',
        '?raw=true&since=0',
        new Uint8Array(),
        '',
        { onPrelude: () => {}, onChunk: () => {} },
        authority
      )
    for (const replacement of [otherReader, null]) {
      relayContentReader = replacement
      await expect(readAsCaller(reader)).rejects.toThrow('HTTP 403')
      expect(contentReaders.length).toBe(forwardedBeforeAttack)
    }
    // a proof made without caller authority cannot acquire a captured header.
    relayContentReader = otherReader
    await expect(readAsCaller()).rejects.toThrow('HTTP 403')
    expect(contentReaders.length).toBe(forwardedBeforeAttack)
    // deleting the signed digest cannot downgrade a caller-bound possession proof.
    relayContentReader = null
    stripCallerBinding = true
    await expect(readAsCaller(reader)).rejects.toThrow('HTTP 403')
    expect(contentReaders.length).toBe(forwardedBeforeAttack)
    stripCallerBinding = false
    relayContentReader = undefined
    expect((await readAsCaller(otherReader)).prelude.status).toBe(200)
    expect(contentReaders.at(-1)).toBe(otherReader)
    const launchAuthority = encodeBase64URL(new TextEncoder().encode(JSON.stringify({ launch_proof: 'owner-verifies-separately' })))
    const launchRead = () => fleetClient.stream('GET', '/api/fleet/launch-lookup', '?launch_token=lt-synthetic',
      new Uint8Array(), '', { onPrelude: () => {}, onChunk: () => {} }, launchAuthority)
    expect((await launchRead()).prelude.status).toBe(200)
    expect(launchRequests.at(-1)).toEqual({ method: 'GET', query: '?launch_token=lt-synthetic', authority: launchAuthority, body: null })
    const settleClient = await createPinnedCapabilityClient({
      snapshot, controlPlane, machineID: 'machine-1', intent: { purpose: 'launch-settle' },
      fetch: directFetch as typeof fetch, now: () => NOW,
    })
    const settlement = new TextEncoder().encode(JSON.stringify({ launch_token: 'lt-synthetic' }))
    const launchSettle = () => settleClient.stream('POST', '/api/fleet/launch-settle', '', settlement, 'application/json',
      { onPrelude: () => {}, onChunk: () => {} }, launchAuthority)
    expect((await launchSettle()).prelude.status).toBe(200)
    expect(launchRequests.at(-1)).toEqual({ method: 'POST', query: '', authority: launchAuthority, body: { launch_token: 'lt-synthetic' } })
    const launchCount = launchRequests.length
    for (const replacement of [otherReader, null]) {
      relayContentReader = replacement
      await expect(launchRead()).rejects.toThrow('HTTP 403')
      await expect(launchSettle()).rejects.toThrow('HTTP 403')
      expect(launchRequests.length).toBe(launchCount)
    }
    relayContentReader = undefined
    const terminal = await httpClient.fetch('/api/sessions/session-1/terminal')
    expect(terminal.prelude.status).toBe(200)
    expect(JSON.parse(new TextDecoder().decode(terminal.body))).toEqual({ screen_b64: 'JCA=' })

    const exitedControlPlane: CloudControlPlane = {
      ...controlPlane,
      async resolveSession(sessionID) {
        expect(sessionID).toBe('session-1')
        return {
          route: { ...route, state: 'exited' as const },
          registryMachinePin: snapshot.pinnedMachineKey,
        }
      },
    }
    const exitedSessionClient = await createPinnedCapabilityClient({
      snapshot,
      controlPlane: exitedControlPlane,
      sessionID: 'session-1',
      intent: { purpose: 'session-read' },
      fetch: directFetch as typeof fetch,
      now: () => NOW,
    })
    const exitedTimeline = await exitedSessionClient.fetch('/api/sessions/session-1/timeline')
    expect(exitedTimeline.prelude.status).toBe(200)

    // a launch receipt knows the owner before the session appears in the
    // bounded fleet projection, and keeps knowing it after history eviction.
    const unprojectedControlPlane: CloudControlPlane = {
      ...controlPlane,
      async resolveSession() {
        throw new Error('cloud session is unavailable from the synchronized fleet')
      },
    }
    const runtime = createFleetCapabilityRuntime({
      snapshot,
      controlPlane: unprojectedControlPlane,
      fetch: directFetch as typeof fetch,
      createClient: (input) => createPinnedCapabilityClient({ ...input, now: () => NOW }),
    })
    try {
      const connected = await runtime.connect(
        { machineID: 'machine-1', sessionID: 'session-1' },
        { purpose: 'session-read' },
        new AbortController().signal,
      )
      const completed = await connected.client.fetch('/api/sessions/session-1/transcript')
      expect(completed.prelude.status).toBe(200)
      expect(JSON.parse(new TextDecoder().decode(completed.body))).toEqual({
        raw: { machine_id: 'machine-1', state: 'exited', exit_code: 0, text: 'TM_CARGO_ADMIT_OK\n' },
      })
      await expect(connected.client.fetch('/api/sessions/other/transcript')).rejects.toThrow()
    } finally {
      runtime.stop()
    }
    await expect(
      createPinnedCapabilityClient({
        snapshot,
        controlPlane: exitedControlPlane,
        sessionID: 'session-1',
        intent: { purpose: 'terminal' },
        fetch: directFetch as typeof fetch,
        now: () => NOW,
      }),
    ).rejects.toThrow('cloud capability route is not live for the requested session')

    const wsClient = await createPinnedCapabilityClient({
      snapshot,
      controlPlane,
      sessionID: 'session-1',
      intent: { purpose: 'terminal' },
      fetch: directFetch as typeof fetch,
      webSocket: (_url, protocols) =>
        new WebSocket(
          `ws://127.0.0.1:${sidecar.port}/api/sessions/session-1/terminal`,
          [...protocols],
        ),
      now: () => NOW,
    })
    const socket = wsClient.openSessionSocket('/api/sessions/session-1/terminal')
    await new Promise<void>((resolve, reject) => {
      socket.onopen = resolve
      socket.onerror = reject
    })
    // history is the scrollback-backfill request remote CLI attach sends;
    // the validator must forward it, not refuse the attach for an unknown key.
    const attach = JSON.stringify({
      op: 'term.attach',
      session: 'session-1',
      viewport: { cols: 80, rows: 24 },
      authoritative: true,
      history: true,
    })
    socket.send(attach)
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(upstreams).toHaveLength(1)
    expect(upstreams[0].url).toBe('ws://127.0.0.1:7777/ws')
    expect(upstreams[0].sent).toEqual([attach])

    const received = new Promise<string>((resolve) => {
      socket.onmessage = (event) => resolve(event.data)
    })
    upstreams[0].emit({ type: 'term.output', session_id: 'session-1', bytes_b64: 'JCA=' })
    expect(JSON.parse(await received)).toEqual({
      type: 'term.output',
      session_id: 'session-1',
      bytes_b64: 'JCA=',
    })
    socket.close()

    // the same enrolled capability transport serves a read-only conversation,
    // including a session no longer present in the bounded fleet projection.
    const conversationClient = await createPinnedCapabilityClient({
      snapshot,
      controlPlane: unprojectedControlPlane,
      machineID: 'machine-1',
      sessionID: 'session-1',
      intent: { purpose: 'conversation' },
      fetch: directFetch as typeof fetch,
      webSocket: (_url, protocols) => new WebSocket(
        `ws://127.0.0.1:${sidecar.port}/api/sessions/session-1/timeline`, [...protocols],
      ),
      now: () => NOW,
    })
    const conversation = conversationClient.openSessionSocket('/api/sessions/session-1/timeline')
    await new Promise<void>((resolve, reject) => {
      conversation.onopen = resolve
      conversation.onerror = reject
    })
    const conversationUpstream = upstreams.at(-1)!
    const subscribed = new Promise<string>((resolve) => { conversationUpstream.onSent = resolve })
    conversation.send(attach)
    conversation.send(JSON.stringify({ op: 'send', session: 'session-1', text: 'forbidden' }))
    conversation.send(JSON.stringify({ op: 'subscribe', session: 'other', since_seq: 1, summary_only: false }))
    const subscribe = JSON.stringify({ op: 'subscribe', session: 'session-1', since_seq: 42, summary_only: false })
    conversation.send(subscribe)
    expect(JSON.parse(await subscribed)).toEqual({ ...JSON.parse(subscribe), skip_summary_replay: true })
    expect(conversationUpstream.sent).toHaveLength(1)
    const conversationFrames: string[] = []
    const liveMessage = new Promise<void>((resolve) => {
      conversation.onmessage = ({ data }) => { conversationFrames.push(data); resolve() }
    })
    conversationUpstream.emit({ type: 'activity.assistant_message', session_id: 'other', text: 'wrong session' })
    conversationUpstream.emit({ type: 'term.output', session_id: 'session-1', bytes_b64: 'JCA=' })
    conversationUpstream.emit({ type: 'send.delivery', session_id: 'session-1', status: 'sent' })
    conversationUpstream.emit({ type: 'mutation.failed', session_id: 'session-1', message: 'forbidden' })
    const reply = { type: 'activity.assistant_message', session_id: 'session-1', seq: 43, text: 'remote reply' }
    conversationUpstream.emit(reply)
    await liveMessage
    expect(conversationFrames.map((frame) => JSON.parse(frame))).toEqual([reply])
    conversation.close()

    const voiceClient = await createPinnedCapabilityClient({
      snapshot,
      controlPlane,
      machineID: 'machine-1',
      intent: { purpose: 'voice' },
      fetch: directFetch as typeof fetch,
      now: () => NOW,
    })
    const voice = await voiceClient.request(
      'POST',
      '/api/voice/transcribe',
      '?model=tiny.en&language=en',
      new Uint8Array([1, 2, 3, 4]),
      'audio/wav',
    )
    expect(voice.prelude.status).toBe(200)
    expect(JSON.parse(new TextDecoder().decode(voice.body))).toEqual({
      text: 'voice transcript',
    })
    expect(voiceRequests).toEqual([{
      query: '?model=tiny.en&language=en',
      contentType: 'audio/wav',
      body: new Uint8Array([1, 2, 3, 4]),
    }])
    expect(tunnelPostBodies.map(({ path }) => path)).toEqual([
      '/api/fleet/spawn-preview', '/api/fleet/search', '/api/fleet/launch-settle',
      '/api/fleet/launch-settle', '/api/fleet/launch-settle', '/api/voice/transcribe',
    ])
    expect(tunnelPostBodies.at(-1)!.body).not.toEqual(new Uint8Array([1, 2, 3, 4]))
    expect(tunnelPostBodies.at(-1)!.body.byteLength).toBeGreaterThan(4)
    expect(subscriptionPurposes).toEqual([
      'fleet-read', 'spawn-preview', 'fleet-search', 'machine-probe',
      'machine-probe', 'session-read', 'launch-settle', 'session-read', 'machine-probe', 'session-read',
      'terminal', 'conversation', 'voice',
    ])
  } finally {
    sidecar.stop()
  }
}, 10_000)
