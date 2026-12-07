import { UserDefaults } from 'one/ios/Foundation'
import { parseIsolatedBackendUrl } from './isolatedBackendPolicy'

export const isolatedBackendUrl = parseIsolatedBackendUrl(
  UserDefaults.standard.string('TM_ISOLATED_BACKEND_URL'),
)
