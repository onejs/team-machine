import { describe, expect, test } from 'bun:test'

import { mintCloudWakeToken, verifyCloudWakeToken } from './wake-token'

const secret = 'wake-secret-0123456789abcdef-0123456789abcdef'

describe('cloud wake capabilities', () => {
  test('bind a short-lived token to one network namespace', async () => {
    const token = await mintCloudWakeToken({
      secret,
      networkID: 'fleet-a',
      deviceID: 'device-a',
      now: () => 10_000,
    })

    expect(
      await verifyCloudWakeToken({
        token,
        secret,
        networkID: 'fleet-a',
        now: () => 69_999,
      })
    ).toBe(true)
    expect(
      await verifyCloudWakeToken({
        token,
        secret,
        networkID: 'fleet-b',
        now: () => 20_000,
      })
    ).toBe(false)
    expect(
      await verifyCloudWakeToken({
        token,
        secret,
        networkID: 'fleet-a',
        now: () => 70_001,
      })
    ).toBe(false)
  })

  test('refuses tampering, missing secrets, and far-future tokens', async () => {
    const token = await mintCloudWakeToken({
      secret,
      networkID: 'fleet-a',
      deviceID: 'device-a',
      now: () => 100_000,
    })
    const [payload, signature] = token.split('.')

    expect(
      await verifyCloudWakeToken({
        token: `${payload.slice(0, -1)}A.${signature}`,
        secret,
        networkID: 'fleet-a',
        now: () => 100_001,
      })
    ).toBe(false)
    expect(
      await verifyCloudWakeToken({
        token,
        secret: undefined,
        networkID: 'fleet-a',
        now: () => 100_001,
      })
    ).toBe(false)
    expect(
      await verifyCloudWakeToken({
        token,
        secret,
        networkID: 'fleet-a',
        now: () => 90_000,
      })
    ).toBe(false)
  })
})
