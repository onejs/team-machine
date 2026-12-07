import { expect, test } from 'bun:test'

import {
  betaEnrollmentBundle,
  betaTokenRecords,
  extendBetaBootstrap,
  parseBetaBootstrap,
  provisionBetaBootstrap,
} from './beta-bootstrap'

const secret = (prefix: string) => `${prefix}-${'x'.repeat(40)}`
const bootstrap = parseBetaBootstrap({
  version: 1,
  workerOrigin: 'https://cloud.example.com',
  networkID: 'network-1',
  machines: {
    'machine-1': {
      approverToken: secret('approver-1'),
      writerToken: secret('writer-1'),
      tunnelOrigin: 'https://machine-1.example.com',
    },
  },
  phone: { deviceID: 'phone-1', token: secret('phone') },
  operator: {
    adminToken: secret('admin'),
    proofToken: secret('proof'),
    proofSourceID: 'proof-1',
  },
})

test('a beta machine extension is idempotent and preserves the existing registry', () => {
  const added = extendBetaBootstrap(bootstrap, {
    machineID: 'machine-2',
    tunnelOrigin: 'https://machine-2.example.com',
    secret: (prefix) => secret(`${prefix}-2`),
  })
  expect(added.created).toBe(true)
  expect(Object.keys(added.bootstrap.machines).sort()).toEqual(['machine-1', 'machine-2'])
  expect(betaTokenRecords(added.bootstrap, 'codec-1')).toHaveLength(6)
  expect(betaEnrollmentBundle(added.bootstrap, 'machine-2')).toMatchObject({
    machineID: 'machine-2',
    networkOrigin: 'https://cloud.example.com/network-1',
    tunnelOrigin: 'https://machine-2.example.com',
  })

  const repeated = extendBetaBootstrap(added.bootstrap, {
    machineID: 'machine-2',
    tunnelOrigin: 'https://machine-2.example.com',
    secret: () => {
      throw new Error('idempotent extension must not rotate credentials')
    },
  })
  expect(repeated.created).toBe(false)
  expect(repeated.bootstrap).toBe(added.bootstrap)
  expect(() =>
    extendBetaBootstrap(added.bootstrap, {
      machineID: 'machine-2',
      tunnelOrigin: 'https://other.example.com',
    }),
  ).toThrow('different tunnel origin')
})

// preserve the phone device id across provisioning runs.
test('re-provisioning a network keeps the phone identity and the other machines', () => {
  const fleet = extendBetaBootstrap(bootstrap, {
    machineID: 'machine-2',
    tunnelOrigin: 'https://machine-2.example.com',
    secret: (prefix) => secret(`${prefix}-2`),
  }).bootstrap

  const reprovisioned = provisionBetaBootstrap({
    prior: fleet,
    machineID: 'machine-1',
    networkID: 'network-1',
    workerOrigin: 'https://cloud.example.com',
    tunnelOrigin: 'https://machine-1.example.com',
    secret: (prefix) => secret(`${prefix}-rotated`),
  })

  expect(reprovisioned.phone).toEqual(fleet.phone)
  expect(reprovisioned.operator).toEqual(fleet.operator)
  // the peer's writer token lives only in the worker secret this replaces, so
  // dropping it here is what stops that machine's writer
  expect(reprovisioned.machines['machine-2']).toEqual(fleet.machines['machine-2']!)
  // this machine re-reads its own cloud-writer.json from these, so they rotate
  expect(reprovisioned.machines['machine-1']!.writerToken).not.toBe(
    fleet.machines['machine-1']!.writerToken,
  )
  expect(() => parseBetaBootstrap(reprovisioned)).not.toThrow()
})

test('a first provision mints a phone identity and carries nothing forward', () => {
  const fresh = provisionBetaBootstrap({
    prior: undefined,
    machineID: 'machine-1',
    networkID: 'network-1',
    workerOrigin: 'https://cloud.example.com',
    tunnelOrigin: 'https://machine-1.example.com',
    secret,
  })

  expect(fresh.phone.deviceID).toMatch(/^phone-[0-9a-f]{32}$/)
  expect(Object.keys(fresh.machines)).toEqual(['machine-1'])
  expect(() => parseBetaBootstrap(fresh)).not.toThrow()
})

// Tokens are scoped to one network in the worker secret, so material from a
// different network is never inherited.
test('a prior bootstrap for a different network is refused', () => {
  expect(() =>
    provisionBetaBootstrap({
      prior: bootstrap,
      machineID: 'machine-1',
      networkID: 'network-2',
      workerOrigin: 'https://cloud.example.com',
      tunnelOrigin: 'https://machine-1.example.com',
      secret,
    }),
  ).toThrow('same network')
})

test('beta credential files reject extra fields and insecure origins', () => {
  expect(() =>
    parseBetaBootstrap({
      ...bootstrap,
      extra: true,
    }),
  ).toThrow('unknown or missing fields')
  expect(() =>
    extendBetaBootstrap(bootstrap, {
      machineID: 'machine-2',
      tunnelOrigin: 'http://machine-2.example.com',
    }),
  ).toThrow('must be an HTTPS origin')
})
