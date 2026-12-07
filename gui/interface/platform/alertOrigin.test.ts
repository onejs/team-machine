import { expect, test } from 'bun:test'
import { alertOrigin } from './alertOrigin'

test('names the sender from whatever the origin carries', () => {
  expect(
    alertOrigin({ session_id: 'p12113', session_label: 'cloud-pull-fix', machine: 'alpha-24' }),
  ).toBe('cloud-pull-fix (p12113) on alpha-24')

  // a fleet-loop probe or supervisor has no session at all, and the machine is
  // then the only thing that names it — this is the case that made an alert
  // arrive as an anonymous chime
  expect(alertOrigin({ machine: 'alpha-24' })).toBe('alpha-24')

  // an unnamed session falls back to its id rather than printing it twice
  expect(alertOrigin({ session_id: 'p12113', machine: 'alpha-24' })).toBe('p12113 on alpha-24')
  expect(alertOrigin({ session_id: 'p12113', session_label: 'p12113' })).toBe('p12113')

  expect(alertOrigin({ session_label: 'cloud-pull-fix' })).toBe('cloud-pull-fix')
  expect(alertOrigin({})).toBeUndefined()
  expect(alertOrigin({ session_id: null, session_label: null, machine: null })).toBeUndefined()
})
