import { expect, test } from 'bun:test'
import { fakeSession } from '../tm/testRows'
import { SessionRosterRows } from './sessionRosterRows'

test('metadata owns lifecycle while visible details supply omitted fields', () => {
  const merge = new SessionRosterRows()
  const metadata = fakeSession('a', { state: 'exited', last_state_change_ms: 20 })
  const detail = fakeSession('a', { state: 'thinking', last_state_change_ms: 10, activity_status: 'reading', last_action: 'file.ts' })
  const [row] = merge.merge([metadata], [detail])
  expect(row.state).toBe('exited')
  expect(row.last_state_change_ms).toBe(20)
  expect(row.activity_status).toBe('reading')
  expect(row.last_action).toBe('file.ts')
})

test('unrelated details retain row identity and expired details disappear', () => {
  const merge = new SessionRosterRows()
  const a = fakeSession('a'), b = fakeSession('b')
  const metadata = [a, b]
  const detail = fakeSession('a', { activity_status: 'reading' })
  const first = merge.merge(metadata, [detail])
  const second = merge.merge(metadata, [{ ...detail, pid: 99 }])
  expect(second[0]).toBe(first[0])
  expect(second[1]).toBe(first[1])
  expect(second).toBe(first)
  expect(merge.merge([{ ...a }, { ...b }], [detail])).toBe(first)
  const third = merge.merge(metadata, [])
  expect(third).not.toBe(second)
  expect(third[0].activity_status).toBeNull()
  expect(first[0].activity_status).toBe('reading')
  expect(third[1]).toBe(first[1])
  expect(merge.merge([a], []).map((row) => row.id)).toEqual(['a'])
  const changed = fakeSession('a', { state: 'exited', last_state_change_ms: 20 })
  expect(merge.merge([changed], [detail])[0].state).toBe('exited')
  const empty = merge.merge([], [detail])
  expect(empty).toEqual([])
  expect(merge.merge([], [])).toBe(empty)
})
