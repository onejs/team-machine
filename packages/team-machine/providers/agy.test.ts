import { expect, test } from 'bun:test'
import { agyUsageFromAnswer } from './agy'

// the /usage answer a live probe read on 2026-10-31
const observed = {
  num_turns: 0,
  command: { name: 'usage', data: { groups: [
    { name: 'Gemini Models', buckets: [
      { id: 'gemini-weekly', remaining_fraction: 0.49743157625198364, reset_time: '2026-11-07T02:55:35Z' },
      { id: 'gemini-5h', remaining_fraction: 0.5937761664390564, reset_time: '2026-11-01T01:39:27Z' },
    ] },
    { name: 'Claude and GPT models', buckets: [{ id: '3p-weekly', remaining_fraction: 1 }, { id: '3p-5h', remaining_fraction: 1 }] },
  ] } },
}

test('the gemini buckets are the primary and weekly windows', () => {
  const usage = agyUsageFromAnswer(observed)
  expect(usage.status).toBe('active')
  expect(usage.availablePrimaryPercent).toBeCloseTo(59.37761664390564, 9)
  expect(usage.availableSecondaryPercent).toBeCloseTo(49.743157625198364, 9)
  expect(usage.primaryResetAtMs).toBe(Date.parse('2026-11-01T01:39:27Z'))
  expect(usage.secondaryResetAtMs).toBe(Date.parse('2026-11-07T02:55:35Z'))
  expect(usage.resetAtMs).toBeUndefined()
})

test('a spent bucket exhausts the account until its reset', () => {
  const spent = structuredClone(observed)
  spent.command.data.groups[0]!.buckets[0]!.remaining_fraction = 0
  expect(agyUsageFromAnswer(spent)).toMatchObject({ status: 'quota_exceeded', resetAtMs: Date.parse('2026-11-07T02:55:35Z') })
  expect(() => agyUsageFromAnswer({ command: { data: { groups: [] } } })).toThrow('gemini-5h')
})
