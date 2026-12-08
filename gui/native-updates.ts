// release builds run the bun engine; their updates ship plain javascript
export const nativeEngine = 'bun'

export const nativeUpdates = {
  url: 'https://ota.teammachine.sh',
  runtimeVersion: '111',
}

const directNativeKey = process.env.TM_IOS_DIRECT_NATIVE_KEY
if (process.env.TM_IOS_DIRECT_INSTALL === '1' && directNativeKey) {
  nativeUpdates.runtimeVersion += `-${directNativeKey}`
}
