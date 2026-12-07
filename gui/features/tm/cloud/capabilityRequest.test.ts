import { expect, test } from 'bun:test'

import { capabilityRequestPayload, isSessionCapabilityPurpose } from './capabilityRequest'

const fingerprint = 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA'

test('session input is a strict session-scoped capability request', () => {
  expect(isSessionCapabilityPurpose('session-input')).toBe(true)
  expect(isSessionCapabilityPurpose('voice')).toBe(false)
  expect(capabilityRequestPayload({ purpose: 'session-input' }, fingerprint)).toEqual({
    purpose: 'session-input',
    device_key_fingerprint: fingerprint,
  })
  expect(() =>
    capabilityRequestPayload(
      { purpose: 'session-input', path_prefix: '/' } as never,
      fingerprint,
    ),
  ).toThrow('unknown or missing fields')
})


test.each(['spawn-preview', 'fleet-search'] as const)('%s is a strict machine capability purpose', (purpose) => {
  expect(isSessionCapabilityPurpose(purpose)).toBe(false)
  expect(capabilityRequestPayload({ purpose }, fingerprint)).toEqual({ purpose, device_key_fingerprint: fingerprint })
  expect(() => capabilityRequestPayload({ purpose, methods: ['POST'] } as never, fingerprint)).toThrow('unknown or missing fields')
})
