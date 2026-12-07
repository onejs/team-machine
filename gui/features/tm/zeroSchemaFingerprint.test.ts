import {
  teamMachineZeroSchemaFingerprint,
  teamMachineZeroSchemaSignature,
  zeroSchemaFingerprint,
  zeroSchemaHealthMismatchReason,
} from './zeroSchemaFingerprint'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`ZERO_SCHEMA_FINGERPRINT_FAIL ${message}`)
    process.exit(1)
  }
}

assert(
  zeroSchemaFingerprint(teamMachineZeroSchemaSignature) === teamMachineZeroSchemaFingerprint,
  'fingerprint is deterministic'
)

assert(
  zeroSchemaHealthMismatchReason({
    schema: {
      fingerprint: teamMachineZeroSchemaFingerprint,
      publication: { compatible: true },
    },
  }) === undefined,
  'matching health is accepted'
)

assert(
  zeroSchemaHealthMismatchReason({
    schema: {
      fingerprint: 'zsf1-other',
      publication: { compatible: true },
    },
  })?.includes('schema fingerprint mismatch'),
  'fingerprint mismatch blocks'
)

assert(
  zeroSchemaHealthMismatchReason({
    schema: {
      fingerprint: teamMachineZeroSchemaFingerprint,
      publication: { compatible: false, missing_tables: ['session'], missing_columns: [] },
    },
  })?.includes('schema publication not compatible'),
  'publication mismatch blocks'
)

assert(
  zeroSchemaHealthMismatchReason({
    schema: {
      fingerprint: teamMachineZeroSchemaFingerprint,
    },
  })?.includes('schema publication not compatible'),
  'missing publication health blocks'
)

console.log(`ZERO_SCHEMA_FINGERPRINT_PASS cases=${cases}`)
