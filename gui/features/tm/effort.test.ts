import { expect, test } from 'bun:test'
import { EFFORT_LEVELS, effortDisplayLabel, effortLevelsUpTo } from './effort'

test('the shared effort vocabulary includes every selectable level in order', () => {
  expect(EFFORT_LEVELS).toEqual(['low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'persistent'])
  expect(effortLevelsUpTo('max').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
})

test('configured effort values use canonical labels without hiding new values', () => {
  expect(effortDisplayLabel('xhigh', 'Extra high')).toBe('XHigh')
  expect(effortDisplayLabel('extreme', 'Extreme')).toBe('Extreme')
  expect(effortDisplayLabel('', 'Default effort')).toBe('Default effort')
  expect(effortDisplayLabel('future')).toBe('future')
})
