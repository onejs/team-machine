import { mutations, serverWhere } from 'limesync/data'

import { parseCloudCommandEnvelope, parseCloudCommandReference, type CloudCommandReferenceV1 } from '../../cloud/controlProtocol'

const writePermission = serverWhere('cloud_command', (eb, auth) => {
  if (!auth) return false
  if (auth.role === 'admin') return true
  if (auth.role === 'machine-writer' && auth.sourceID) {
    return eb.cmp('machine_id', auth.sourceID)
  }
  if (auth.role === 'device' || auth.role === 'approver') {
    return eb.cmp('requesting_device_id', auth.deviceID)
  }
  return false
})

// The cloud edge owns this durable trigger. It validates the authenticated
// device, the envelope's kind/session shape, the encrypted envelope, and
// command-id idempotency before inserting the addressed command row. It does
// NOT re-check the route against its own session projection: the addressed
// machine is the authority on which sessions it owns and refuses anything else,
// so that check only turned a lagging projection into a lost message. A local
// daemon Zero server must reject this mutation so a wrong connection cannot
// acknowledge a command it never delivered.
export const mutate = mutations('cloud_command', writePermission, {
  enqueue: async (_ctx, input: CloudCommandReferenceV1) => {
    if ('ciphertext' in input) parseCloudCommandEnvelope(input)
    else parseCloudCommandReference(input)
    if (process.env.VITE_ENVIRONMENT === 'ssr') {
      throw new Error('cloud command enqueue requires the fleet Zero edge')
    }
  },
})
