import { runCloudWriter } from './cloud-writer'
import { runMessengerBridge } from './messenger-bridge'
import { settleServiceRuntime } from './service-settle'

if (import.meta.main) {
  if (process.argv.includes('--messenger')) await settleServiceRuntime(runMessengerBridge)
  else await settleServiceRuntime(runCloudWriter)
}
