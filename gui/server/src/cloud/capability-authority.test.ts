import { expect, test } from 'bun:test'
import { chmod, mkdir, mkdtemp, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { x25519 } from '@noble/curves/ed25519.js'

import { encryptCloudCommand } from '../../../features/tm/encryption/commandEnvelope'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import { createCapabilityProof } from '../../../features/tm/cloud/capabilityGrant'
import { encodeCapabilityHeaders } from '../../../features/tm/cloud/capabilityMiddleware'
import { verifyPinnedMachineKey } from '../../../features/tm/cloud/capabilityRoute'
import { createMachineCapabilityAuthority } from './capability-authority'

test('machine authority mints only fixed scopes for locally paired device keys', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-authority-'))
  const machinePath = join(root, 'machine.json')
  const stateRoot = join(root, 'state')
  const machinePrivateKey = new Uint8Array(32).fill(3)
  const machinePublicKey = x25519.getPublicKey(machinePrivateKey)
  const devicePublicKey = x25519.getPublicKey(new Uint8Array(32).fill(4))
  const fingerprint = fingerprintPublicKey(devicePublicKey)
  await mkdir(root, { recursive: true })
  await writeFile(
    machinePath,
    JSON.stringify({
      id: 'machine-1',
      encryption_keypair: {
        version: 1,
        algorithm: 'X25519',
        public_key: encodeBase64URL(machinePublicKey),
        private_key: encodeBase64URL(machinePrivateKey),
      },
    }),
    { mode: 0o600 },
  )
  await chmod(machinePath, 0o600)
  // the authority resolves requesters from the encryption-recipient registry,
  // which carries owner-approved phones and the signed fleet's machines
  const registry = {
    version: 1,
    recipients: [
      {
        version: 1,
        device_id: 'phone-1',
        public_key: encodeBase64URL(devicePublicKey),
        key_fingerprint: fingerprint,
        paired_at_ms: 100,
      },
    ],
  }
  const authority = await createMachineCapabilityAuthority({
    networkID: 'network-1',
    machineID: 'machine-1',
    epoch: 1,
    local: { origin: 'http://127.0.0.1:7777', headers: { 'x-team-machine-cloud-writer': 'local' } },
    machinePath,
    stateRoot,
    now: () => 1_000,
    randomBytes: (length) => new Uint8Array(length).fill(9),
    fetch: (async () => Response.json(registry)) as unknown as typeof fetch,
  })
  try {
    const command = encryptCloudCommand({
      networkID: 'network-1',
      epoch: 1,
      contentKey: new Uint8Array(32).fill(8),
      issuedAtMs: 1_800_000_000_000,
      lifetimeMs: 15 * 60 * 1000,
      commandID: 'command-1',
      requestingDeviceID: 'phone-1',
      machineID: 'machine-1',
      sessionID: 'session:encoded',
      kind: 'capability-request',
      payload: { purpose: 'terminal', device_key_fingerprint: fingerprint },
      randomBytes: (length) => new Uint8Array(length).fill(7),
    })
    const first = await authority.mint(
      command,
      { purpose: 'terminal', device_key_fingerprint: fingerprint },
      'phone-1',
    )
    const retry = await authority.mint(
      command,
      { purpose: 'terminal', device_key_fingerprint: fingerprint },
      'phone-1',
    )
    expect(retry).toEqual(first)
    expect(first.grant_id).toBe('command-1')
    expect(first.session_id).toBe('session:encoded')
    expect(first.scope).toEqual({
      methods: ['WS'],
      path_prefix: '/api/sessions/session:encoded/terminal',
    })
    const conversation = await authority.mint(
      { ...command, command_id: 'command-conversation' },
      { purpose: 'conversation', device_key_fingerprint: fingerprint },
      'phone-1',
    )
    expect(conversation.scope).toEqual({
      methods: ['WS'],
      path_prefix: '/api/sessions/session:encoded/timeline',
    })
    const input = await authority.mint(
      { ...command, command_id: 'command-input' },
      { purpose: 'session-input', device_key_fingerprint: fingerprint },
      'phone-1',
    )
    expect(input.session_id).toBe('session:encoded')
    expect(input.scope).toEqual({
      methods: ['POST'],
      path_prefix: '/api/sessions/session:encoded/input',
    })
    const voiceCommand = encryptCloudCommand({
      networkID: 'network-1',
      epoch: 1,
      contentKey: new Uint8Array(32).fill(8),
      issuedAtMs: 1_800_000_000_000,
      lifetimeMs: 15 * 60 * 1000,
      commandID: 'command-voice',
      requestingDeviceID: 'phone-1',
      machineID: 'machine-1',
      sessionID: null,
      kind: 'machine-capability-request',
      payload: { purpose: 'voice', device_key_fingerprint: fingerprint },
      randomBytes: (length) => new Uint8Array(length).fill(6),
    })
    const voice = await authority.mint(
      voiceCommand,
      { purpose: 'voice', device_key_fingerprint: fingerprint },
      'phone-1',
    )
    expect(voice.session_id).toBeNull()
    expect(voice.scope).toEqual({
      methods: ['POST'],
      path_prefix: '/api/voice/transcribe',
    })
    const probeCommand = encryptCloudCommand({
      networkID: 'network-1',
      epoch: 1,
      contentKey: new Uint8Array(32).fill(8),
      issuedAtMs: 1_800_000_000_000,
      lifetimeMs: 15 * 60 * 1000,
      commandID: 'command-probe',
      requestingDeviceID: 'phone-1',
      machineID: 'machine-1',
      sessionID: null,
      kind: 'machine-capability-request',
      payload: { purpose: 'machine-probe', device_key_fingerprint: fingerprint },
      randomBytes: (length) => new Uint8Array(length).fill(5),
    })
    const probe = await authority.mint(
      probeCommand,
      { purpose: 'machine-probe', device_key_fingerprint: fingerprint },
      'phone-1',
    )
    expect(probe.scope).toEqual({
      methods: ['GET'],
      path_prefix: '/api/cloud/identity',
    })
    const fleet = await authority.mint(
      { ...probeCommand, command_id: 'command-fleet' },
      { purpose: 'fleet-read', device_key_fingerprint: fingerprint },
      'phone-1',
    )
    expect(fleet.scope).toEqual({
      methods: ['GET'],
      path_prefix: '/api/fleet',
    })
    const pinnedMachine = verifyPinnedMachineKey({
      route: { machine_id: 'machine-1', machine_public_key: encodeBase64URL(machinePublicKey), encryption_key_fingerprint: fingerprintPublicKey(machinePublicKey) },
      pinned: { version: 1, machine_id: 'machine-1', public_key: encodeBase64URL(machinePublicKey), key_fingerprint: fingerprintPublicKey(machinePublicKey) },
    })
    let proofCounter = 0
    for (const [purpose, path, otherPath] of [
      ['spawn-preview', '/api/fleet/spawn-preview', '/api/fleet/search'],
      ['fleet-search', '/api/fleet/search', '/api/fleet/spawn-preview'],
      ['launch-settle', '/api/fleet/launch-settle', '/api/fleet/launch-lookup'],
    ] as const) {
      const grant = await authority.mint(
        { ...probeCommand, command_id: `command-${purpose}` },
        { purpose, device_key_fingerprint: fingerprint }, 'phone-1',
      )
      expect(grant.session_id).toBeNull()
      expect(grant.scope).toEqual({ methods: ['POST'], path_prefix: path })
      await expect(authority.mint(command, { purpose, device_key_fingerprint: fingerprint }, 'phone-1')).rejects.toThrow('must target the machine')
      const body = new TextEncoder().encode(JSON.stringify({ query: 'é'.repeat(512) }))
      const proof = createCapabilityProof({
        grant, devicePrivateKey: new Uint8Array(32).fill(4), machineKey: pinnedMachine,
        method: 'POST', path, query: '', contentType: 'application/json', body, issuedAtMs: 1_000,
        randomBytes: (length) => new Uint8Array(length).fill(++proofCounter),
      })
      const request = { headers: new Headers(encodeCapabilityHeaders(grant, proof)), method: 'POST' as const, path, query: '', contentType: 'application/json', body }
      const changed = body.slice()
      changed[changed.length - 1] ^= 1
      expect(() => authority.authorize({ ...request, body: changed })).toThrow('request body')
      expect(() => authority.authorize({ ...request, contentType: 'text/plain' })).toThrow()
      expect(() => authority.authorize({ ...request, method: 'GET' })).toThrow()
      expect(() => authority.authorize({ ...request, path: otherPath })).toThrow()
      expect(authority.authorize(request).body).toEqual(body)
      expect(() => createCapabilityProof({
        grant: fleet, devicePrivateKey: new Uint8Array(32).fill(4), machineKey: pinnedMachine,
        method: 'POST', path, body, issuedAtMs: 1_000, randomBytes: (length) => new Uint8Array(length).fill(25),
      })).toThrow()
    }
    const site = await authority.mint(
      { ...probeCommand, command_id: 'command-site' },
      {
        purpose: 'resource-read',
        resource_kind: 'site',
        resource_id: 'site-one',
        device_key_fingerprint: fingerprint,
      },
      'phone-1',
    )
    expect(site.scope).toEqual({
      methods: ['POST'],
      path_prefix: '/api/cloud/sites/site-one/proxy',
    })
    const workspaceFile = await authority.mint(
      { ...probeCommand, command_id: 'command-workspace-file' },
      {
        purpose: 'workspace-file',
        project_id: 'project-1',
        path: 'docs/cloud plan.md',
        device_key_fingerprint: fingerprint,
      },
      'phone-1',
    )
    expect(workspaceFile.scope).toEqual({
      methods: ['GET'],
      path_prefix: '/api/share/view/docs/cloud%20plan.md',
    })
    const upload = await authority.mint(
      { ...probeCommand, command_id: 'command-upload' },
      {
        purpose: 'attachment-upload',
        device_key_fingerprint: fingerprint,
      },
      'phone-1',
    )
    expect(upload.scope).toEqual({
      methods: ['POST'],
      path_prefix: '/api/attachments',
    })
    expect(authority.sharedSecret(fingerprint)).toEqual(
      x25519.getSharedSecret(machinePrivateKey, devicePublicKey),
    )
    expect(authority.sharedSecret(encodeBase64URL(new Uint8Array(32).fill(6)))).toBeUndefined()
    expect((await stat(join(stateRoot, 'grant-secret'))).mode & 0o077).toBe(0)
    expect((await stat(join(stateRoot, 'capability.sqlite'))).mode & 0o077).toBe(0)

    await expect(
      authority.mint(
        { ...command, command_id: 'command-2' },
        { purpose: 'terminal', device_key_fingerprint: fingerprint },
        'phone-attacker',
      ),
    ).rejects.toThrow('locally paired device')
    await expect(
      authority.mint(
        { ...command, command_id: 'command-3' },
        {
          purpose: 'terminal',
          device_key_fingerprint: fingerprint,
          path_prefix: '/',
        },
        'phone-1',
      ),
    ).rejects.toThrow('unknown or missing fields')
    await expect(
      authority.mint(
        { ...voiceCommand, kind: 'capability-request', session_id: 'session:encoded' },
        { purpose: 'voice', device_key_fingerprint: fingerprint },
        'phone-1',
      ),
    ).rejects.toThrow('must target the machine')
  } finally {
    authority.close()
    await rm(root, { recursive: true, force: true })
  }
})
