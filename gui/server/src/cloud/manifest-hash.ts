// Prints the SHA-256 hex of canonicalCloudManifestJSON for the checkout.
// The deploy gate compares this against the network mutator's GET /<networkID>/cloud-manifest
// before building or promoting anything.
import { createHash } from 'node:crypto'

import { canonicalCloudManifestJSON } from '../../../features/tm/encryption/cloudManifestColumns'

console.log(createHash('sha256').update(canonicalCloudManifestJSON(), 'utf8').digest('hex'))
