import { apiErrorDetail } from './api'

let failures = 0

function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) {
    console.log(`ok   ${name}`)
    return
  }
  failures += 1
  console.error(`FAIL ${name}`, detail ?? '')
}

// the fleet envelope is the shape that actually reached a user as
// "[object Object]": a nested error object, not a string. this is the case
// that matters.
const fleet = {
  version: 1,
  error: {
    code: 'unknown_target',
    message:
      'session not found: a2796 (fleet view incomplete: mc-demo00000007 have no projection rows)',
    data: { projection_complete: false, missing_machine_ids: ['mc-demo00000007'] },
  },
}
const fleetDetail = apiErrorDetail(fleet)
check(
  'fleet envelope yields the nested message',
  fleetDetail ===
    'session not found: a2796 (fleet view incomplete: mc-demo00000007 have no projection rows)',
  fleetDetail,
)
check(
  'fleet envelope never stringifies to [object Object]',
  !fleetDetail.includes('[object Object]'),
  fleetDetail,
)

check(
  'plain handler shape yields its string',
  apiErrorDetail({ error: 'no daemon configured' }) === 'no daemon configured',
)
check(
  'top-level message is used when there is no error field',
  apiErrorDetail({ message: 'request timed out' }) === 'request timed out',
)
check(
  'fleet envelope with no message falls back to the code',
  apiErrorDetail({ error: { code: 'route_unavailable' } }) === 'route_unavailable',
)

// a caller does `apiErrorDetail(body) || res.statusText`, so "nothing usable"
// must be falsy rather than a string like "undefined" that would mask the
// status text.
check('null is empty', apiErrorDetail(null) === '')
check('undefined is empty', apiErrorDetail(undefined) === '')
check('a bare string body is empty', apiErrorDetail('boom') === '')
check('an unrelated object is empty', apiErrorDetail({ foo: 1 }) === '')
check('an empty error string is empty', apiErrorDetail({ error: '' }) === '')
check('a non-string nested message is empty', apiErrorDetail({ error: { message: 42 } }) === '')

if (failures > 0) {
  console.error(`${failures} check(s) failed`)
  process.exit(1)
}
console.log('all checks passed')
