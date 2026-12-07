import { chmod, mkdtemp, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { describe, expect, test } from 'bun:test'
import { createEncryptedColumnCodec } from 'limesync/encryption'

import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import { createTeamMachineCloudCodec, loadCloudWriterConfig } from './codec'
import { createTeamMachineCloudManifest } from './schema'
import { prepareCloudBatchForUpload, type CloudRowBatch } from './batch'

const key = new Uint8Array(32).fill(23)
const machinePublicKey = new Uint8Array(32).fill(7)
const machinePublicKeyEncoded = Buffer.from(machinePublicKey).toString('base64url')
const machineKeyFingerprint = fingerprintPublicKey(machinePublicKey)

describe('Team Machine cloud codec boundary', () => {
  test('separates exact manifest identity from deployment compatibility', () => {
    const manifest = createTeamMachineCloudManifest('codec-pin-network')
    const keyring = {
      current: async () => ({ epoch: 7, key }),
      get: async (epoch: number) => (epoch === 7 ? key : undefined),
    }
    const codec = createEncryptedColumnCodec({ manifest, keyring })
    const extended = createEncryptedColumnCodec({
      manifest: {
        ...manifest,
        tables: {
          ...manifest.tables,
          fixture_additive_table: { primaryKey: ['id'], columns: { note: {} } },
        },
      },
      keyring,
    })

    expect(codec.id).not.toBe(extended.id)
    expect(codec.compatibilityID).toBe('orez-e1:codec-pin-network:agentbus-cloud-v1')
    expect(extended.compatibilityID).toBe(codec.compatibilityID)
  })

  test('encrypts protected fields while preserving explicit routing fields', async () => {
    const codec = createEncryptedColumnCodec({
      manifest: createTeamMachineCloudManifest('network-1'),
      keyring: {
        current: async () => ({ epoch: 7, key }),
        get: async (epoch) => (epoch === 7 ? key : undefined),
      },
    })
    const batch: CloudRowBatch = {
      version: 1,
      networkID: 'network-1',
      schemaID: 'agentbus-cloud-v1',
      codecID: codec.compatibilityID,
      sourceID: 'machine-clear',
      ackedSeq: 0,
      sequenceEpoch: 1,
      fromSeq: 1,
      throughSeq: 6,
      rows: [
        {
          version: 1,
          seq: 1,
          op: 'put',
          table: 'message',
          key: { id: 'message-clear' },
          value: {
            id: 'message-clear',
            session_id: 'session-clear',
            seq: 44,
            kind: 'message',
            title: 'protected-title-canary',
            body: 'protected-body-canary',
            status: 'complete',
            options: null,
            sender: { kind: 'principal', actor_kind: 'agent_session', id: 'protected-sender-canary' },
            ts_ms: 1234,
          },
        },
        {
          version: 1,
          seq: 2,
          op: 'put',
          table: 'project',
          key: { project_id: 'project-clear-routing' },
          value: {
            project_id: 'project-clear-routing',
            machine_id: 'machine-clear',
            name: 'protected-project-name-canary',
            cwd: 'protected-project-cwd-canary',
            git_root: null,
            root_commit: null,
            branch: null,
            head: null,
            scope: 'workspace',
          },
        },
        {
          version: 1,
          seq: 3,
          op: 'put',
          table: 'machine',
          key: { machine_id: 'machine-clear' },
          value: {
            machine_id: 'machine-clear',
            label: 'protected-machine-label-canary',
            disk_free_bytes: 80 * 1024 ** 3,
            home_disk_free_bytes: 17 * 1024 ** 3,
            windows: { heavy_held: 1, heavy_waiting: 2, quiet: false, quiet_waiting: true },
            online: true,
            last_seen_ms: 1234,
            role: 'self',
            load_1m: 1.25,
            cores: 8,
            battery_percent: 88,
            memory_pressure: 'normal',
            retention_armed: true,
            retention_over_budget_bytes: 100,
            retention_planned_reclaim_bytes: 80,
            retention_planned_victim_count: 2,
            retention_last_error: 'protected-retention-error-canary',
          },
        },
        {
          version: 1,
          seq: 4,
          op: 'put',
          table: 'session',
          key: { id: 'session-local' },
          value: {
            id: 'session-local',
            machine_id: 'machine-clear',
            state: 'running',
            runner_options: { model: 'protected-runner-option-canary' },
            runner_schema: {
              presentation: {
                label: 'protected-runner-label-canary',
                create_session: true,
              },
              options: {},
            },
            activity_status: 'tool',
            last_action: 'local-action-preview-canary',
            last_action_ts_ms: 1234,
          },
        },
        {
          version: 1,
          seq: 5,
          op: 'put',
          table: 'machine_storage',
          key: { machine_id: 'machine-clear' },
          value: {
            machine_id: 'machine-clear',
            volumes: [{ mount_path: '/Volumes/protected-volume-canary', filesystem_id: 'protected-fsid-canary', total_bytes: 1000 * 1024 ** 3, free_bytes: 80 * 1024 ** 3 }],
          },
        },
        {
          version: 1,
          seq: 6,
          op: 'put',
          table: 'machine_account',
          key: { machine_id: 'machine-clear' },
          value: {
            machine_id: 'machine-clear',
            providers: [{ provider: 'protected-account-provider-canary', accounts: [] }],
            harness_versions: { agy: { installed: true, version: 'protected-harness-version-canary' } },
          },
        },
      ],
    }
    const encoded = await codec.encodePush({
      mutations: [
        {
          type: 'custom',
          clientID: 'zero-client-clear',
          id: 9,
          name: 'cloud.applyBatch',
          args: [prepareCloudBatchForUpload(batch)],
        },
      ],
    })
    const wire = JSON.stringify(encoded)
    const encodedBatch = encoded.mutations[0].args[0] as unknown as CloudRowBatch
    expect(encodedBatch.rows[2].value?.disk_free_bytes).toBe(80 * 1024 ** 3)
    expect(encodedBatch.rows[2].value?.home_disk_free_bytes).toBe(17 * 1024 ** 3)
    expect(encodedBatch.rows[2].value?.windows).toEqual({
      heavy_held: 1, heavy_waiting: 2, quiet: false, quiet_waiting: true,
    })
    expect(wire).not.toContain('protected-title-canary')
    expect(wire).not.toContain('protected-body-canary')
    expect(wire).not.toContain('protected-sender-canary')
    expect(wire).not.toContain('protected-project-name-canary')
    expect(wire).not.toContain('protected-project-cwd-canary')
    expect(wire).not.toContain('protected-machine-label-canary')
    expect(wire).not.toContain('protected-volume-canary')
    expect(wire).not.toContain('protected-fsid-canary')
    expect(encodedBatch.rows[5].value?.machine_id).toBe('machine-clear')
    expect(encodedBatch.rows[5].value?.providers).toMatch(/^orez-e1\./)
    expect(encodedBatch.rows[5].value?.harness_versions).toMatch(/^orez-e1\./)
    expect(wire).not.toContain('protected-account-provider-canary')
    expect(wire).not.toContain('protected-harness-version-canary')
    expect(wire).not.toContain('protected-retention-error-canary')
    expect(wire).not.toContain('protected-runner-option-canary')
    expect(wire).not.toContain('protected-runner-label-canary')
    expect(wire).not.toContain('local-action-preview-canary')
    expect(wire).toContain('machine-clear')
    expect(wire).toContain('message-clear')
    expect(wire).toContain('session-clear')
    expect(wire).toContain('project-clear-routing')
    expect(wire).toContain('zero-client-clear')
    expect(wire).toContain('cloud.applyBatch')
  })

  test('seals roster metadata under its own table codec, never copied session ciphertext', async () => {
    const codec = createEncryptedColumnCodec({
      manifest: createTeamMachineCloudManifest('network-1'),
      keyring: {
        current: async () => ({ epoch: 7, key }),
        get: async (epoch) => (epoch === 7 ? key : undefined),
      },
    })
    const batch: CloudRowBatch = {
      version: 1,
      networkID: 'network-1',
      schemaID: 'agentbus-cloud-v1',
      codecID: codec.compatibilityID,
      sourceID: 'machine-clear',
      ackedSeq: 0,
      sequenceEpoch: 1,
      fromSeq: 1,
      throughSeq: 2,
      rows: [
        {
          version: 1,
          seq: 1,
          op: 'put',
          table: 'session',
          key: { id: 'session-roster-codec' },
          value: {
            id: 'session-roster-codec',
            machine_id: 'machine-clear',
            state: 'running',
            runner_schema: { presentation: { label: 'session-schema-canary' } },
          },
        },
        {
          version: 1,
          seq: 2,
          op: 'put',
          table: 'session_roster',
          key: { id: 'session-roster-codec' },
          value: {
            id: 'session-roster-codec',
            machine_id: 'machine-clear',
            state: 'running',
            kind: 'worker',
            last_state_change_ms: 1234,
            metadata: {
              id: 'session-roster-codec',
              title: 'roster-metadata-title-canary',
              runner_schema: null,
              agent_commands: null,
              launch_receipt: null,
            },
          },
        },
      ],
    }
    const encoded = await codec.encodePush({
      mutations: [
        {
          type: 'custom',
          clientID: 'zero-client-clear',
          id: 9,
          name: 'cloud.applyBatch',
          args: [prepareCloudBatchForUpload(batch)],
        },
      ],
    })
    const wire = JSON.stringify(encoded)
    const encodedBatch = encoded.mutations[0].args[0] as unknown as CloudRowBatch
    const rosterRow = encodedBatch.rows[1]
    // routing scalars stay clear for the edge; the blob is sealed.
    expect(rosterRow.value?.state).toBe('running')
    expect(rosterRow.value?.kind).toBe('worker')
    expect(rosterRow.value?.last_state_change_ms).toBe(1234)
    expect(typeof rosterRow.value?.metadata).toBe('string')
    expect(rosterRow.value?.metadata).toMatch(/^orez-e1\./)
    // the seal is the roster table's own: not the session row's ciphertext
    // copied over, and the plaintext title never reaches the wire.
    expect(rosterRow.value?.metadata).not.toBe(encodedBatch.rows[0].value?.runner_schema)
    expect(wire).not.toContain('roster-metadata-title-canary')
    expect(wire).not.toContain('session-schema-canary')
    expect(wire).toContain('session-roster-codec')
  })

  test('fails closed on a wrong configured codec identity', async () => {
    const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-codec-'))
    const keyringPath = join(root, 'keyring.json')
    await writeFile(
      keyringPath,
      JSON.stringify({
        version: 1,
        currentEpoch: 7,
        keys: { 7: Buffer.from(key).toString('base64url') },
      }),
    )
    await chmod(keyringPath, 0o600)
    await expect(
      createTeamMachineCloudCodec({
        version: 1,
        networkID: 'network-1',
        schemaID: 'agentbus-cloud-v1',
        codecID: 'orez-e1:network-1:agentbus-cloud-v1:wrong',
        origin: 'https://cloud.invalid',
        authToken: 'token',
        approvesDeviceEnrollments: true,
        enrollmentAuthToken: 'enrollment-token',
        tunnelOrigin: 'https://machine-cloud.invalid',
        encryptionPublicKey: machinePublicKeyEncoded,
        encryptionKeyFingerprint: machineKeyFingerprint,
        keyringPath,
      }),
    ).rejects.toThrow('codec identity mismatch')
  })

  test('accepts the schema compatibility identity without pinning one manifest hash', async () => {
    const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-codec-compatible-'))
    const keyringPath = join(root, 'keyring.json')
    await writeFile(
      keyringPath,
      JSON.stringify({
        version: 1,
        currentEpoch: 7,
        keys: { 7: Buffer.from(key).toString('base64url') },
      }),
    )
    await chmod(keyringPath, 0o600)

    const codec = await createTeamMachineCloudCodec({
      version: 1,
      networkID: 'network-1',
      schemaID: 'agentbus-cloud-v1',
      codecID: 'orez-e1:network-1:agentbus-cloud-v1',
      origin: 'https://cloud.invalid',
      authToken: 'token',
      approvesDeviceEnrollments: false,
      tunnelOrigin: 'https://machine-cloud.invalid',
      encryptionPublicKey: machinePublicKeyEncoded,
      encryptionKeyFingerprint: machineKeyFingerprint,
      keyringPath,
    })

    expect(codec.compatibilityID).toBe('orez-e1:network-1:agentbus-cloud-v1')
    expect(codec.id).not.toBe(codec.compatibilityID)
  })

  test('allows plaintext HTTP only for loopback development origins', async () => {
    const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-config-'))
    const configPath = join(root, 'cloud-writer.json')
    const config = {
      version: 1,
      networkID: 'network-1',
      schemaID: 'agentbus-cloud-v1',
      codecID: 'orez-e1:network-1:agentbus-cloud-v1:test',
      origin: 'http://cloud.example.test/network-1',
      authToken: 'token',
      approvesDeviceEnrollments: true,
      enrollmentAuthToken: 'enrollment-token',
      tunnelOrigin: 'https://machine-cloud.example.test',
      encryptionPublicKey: machinePublicKeyEncoded,
      encryptionKeyFingerprint: machineKeyFingerprint,
      keyringPath: join(root, 'keyring.json'),
    }
    await writeFile(configPath, JSON.stringify(config))
    await chmod(configPath, 0o600)

    await expect(loadCloudWriterConfig(configPath)).rejects.toThrow('invalid cloud writer config')

    await writeFile(
      configPath,
      JSON.stringify({
        ...config,
        origin: 'https://cloud.example.test/network-1',
        approvesDeviceEnrollments: false,
        enrollmentAuthToken: undefined,
      }),
    )
    const participant = await loadCloudWriterConfig(configPath)
    expect(participant.approvesDeviceEnrollments).toBe(false)
    expect('enrollmentAuthToken' in participant).toBe(false)

    for (const origin of [
      'http://localhost:4848/network-1',
      'http://127.0.0.1:4848/network-1',
      'http://127.0.0.2:4848/network-1',
      'http://[::1]:4848/network-1',
    ]) {
      await writeFile(configPath, JSON.stringify({ ...config, origin }))
      expect((await loadCloudWriterConfig(configPath)).origin).toBe(origin)
    }
    await writeFile(
      configPath,
      JSON.stringify({ ...config, origin: 'https://cloud.example.test/other-network' }),
    )
    await expect(loadCloudWriterConfig(configPath)).rejects.toThrow('invalid cloud writer config')
  })
})
