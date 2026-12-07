// passwords live only in the phone's keychain (secretStore.native.ts).
export const secretStoreAvailable = false

export async function listSecretNames(): Promise<string[]> {
  return []
}

export async function saveSecret(_name: string, _value: string) {
  throw new Error('Passwords are saved on the phone')
}

export async function deleteSecret(_name: string) {
  throw new Error('Passwords are saved on the phone')
}

export async function readSecret(_name: string, _reason: string): Promise<string | null> {
  throw new Error('Approve password requests on the phone')
}
