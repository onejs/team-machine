export async function createBrowserDeviceMasterKey() {
  const key = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt'])
  if (!('type' in key)) throw new Error('WebCrypto did not return a symmetric key')
  return key
}
