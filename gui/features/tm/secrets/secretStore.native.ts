import { One } from 'one'

// passwords agents can request with `tm app secret <name>`. each value sits in the
// keychain behind Face ID (biometryCurrentSet), so reading one is the approval;
// the names index carries no secret and reads without a prompt.
const NAMES_KEY = 'tm-secret-names'

export const secretStoreAvailable = true

function valueKey(name: string) {
  const hex = Array.from(new TextEncoder().encode(name), (byte) => byte.toString(16).padStart(2, '0')).join('')
  return `tm-secret.${hex}`
}

export async function listSecretNames(): Promise<string[]> {
  const raw = await One.SecureStore.getItem(NAMES_KEY)
  return raw ? (JSON.parse(raw) as string[]) : []
}

export async function saveSecret(name: string, value: string) {
  await One.SecureStore.setItem(valueKey(name), value, { requireAuthentication: true })
  const names = await listSecretNames()
  if (!names.includes(name)) {
    await One.SecureStore.setItem(NAMES_KEY, JSON.stringify([...names, name].sort()))
  }
}

export async function deleteSecret(name: string) {
  await One.SecureStore.deleteItem(valueKey(name))
  const names = await listSecretNames()
  await One.SecureStore.setItem(NAMES_KEY, JSON.stringify(names.filter((entry) => entry !== name)))
}

/// prompts Face ID. null when nothing is saved under the name.
export async function readSecret(name: string, reason: string): Promise<string | null> {
  if (!(await listSecretNames()).includes(name)) return null
  return One.SecureStore.getItem(valueKey(name), { requireAuthentication: true, authenticationPrompt: reason })
}
