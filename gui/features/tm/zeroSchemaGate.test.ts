import {
  connectionForZeroSchemaGate,
  incompatibleZeroSchemaGate,
  promoteZeroSchemaGateOnConnect,
  zeroSchemaGateForHealth,
} from './zeroSchemaGate'
import { teamMachineZeroSchemaFingerprint } from './zeroSchemaFingerprint'
import type { TeamMachineConnection } from './types'

function check(name: string, condition: boolean) {
  if (!condition) throw new Error(`FAIL: ${name}`)
  console.log(`PASS: ${name}`)
}

const live: TeamMachineConnection = {
  status: 'live',
  url: 'http://127.0.0.1:7777',
  token: 'secret',
}

// --- health classification (observational, never blocks) ---------------------

const exact = zeroSchemaGateForHealth({
  ok: true,
  schema: { fingerprint: teamMachineZeroSchemaFingerprint, publication: { compatible: true } },
})
check('matching fingerprint is exact', exact.status === 'exact')

const skew = zeroSchemaGateForHealth({
  ok: true,
  schema: { fingerprint: 'zsf1-deadbeef-99z', publication: { compatible: true } },
})
check('mismatched fingerprint is skew-detected, not blocked', skew.status === 'skew-detected')
check('skew records the server fingerprint', skew.serverFingerprint === 'zsf1-deadbeef-99z')

const healthErr = zeroSchemaGateForHealth({ ok: false, error: 'boom' } as never)
check('health fault is health-unavailable, never a block', healthErr.status === 'health-unavailable')

// --- connection verdict promotion --------------------------------------------

const promoted = promoteZeroSchemaGateOnConnect(skew)
check('a live connection promotes skew-detected to compatible-skew', promoted.status === 'compatible-skew')
check('promotion is a no-op for exact', promoteZeroSchemaGateOnConnect(exact).status === 'exact')
check(
  'promotion never overrides incompatible',
  promoteZeroSchemaGateOnConnect(incompatibleZeroSchemaGate(skew, 'nope')).status === 'incompatible'
)

// --- incompatible (SchemaVersionNotSupported) --------------------------------

const incompatible = incompatibleZeroSchemaGate(promoted, 'missing column session.foo')
check('incompatible carries the concrete reason', incompatible.reason === 'missing column session.foo')

// --- connection derivation ---------------------------------------------------

check('exact preserves connection identity', connectionForZeroSchemaGate(live, exact) === live)

const skewConn = connectionForZeroSchemaGate(live, promoted)
check('compatible-skew keeps the connection live', skewConn.status === 'live')
check('compatible-skew surfaces an update warning', typeof skewConn.warning === 'string')
check('compatible-skew has no error', skewConn.error === undefined)

const healthConn = connectionForZeroSchemaGate(live, healthErr)
check('health-unavailable keeps the connection live', healthConn.status === 'live')

const incompatibleConn = connectionForZeroSchemaGate(live, incompatible)
check('incompatible degrades the connection to error', incompatibleConn.status === 'error')
check(
  'incompatible surfaces the concrete reason',
  incompatibleConn.error?.includes('missing column session.foo') === true
)
check(
  'incompatible preserves the active endpoint',
  incompatibleConn.url === live.url && incompatibleConn.token === live.token
)

const restError: TeamMachineConnection = { ...live, status: 'error', error: 'daemon unavailable' }
check(
  'REST errors win over schema state',
  connectionForZeroSchemaGate(restError, incompatible) === restError
)
