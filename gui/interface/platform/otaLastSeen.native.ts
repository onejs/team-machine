import { One } from 'one'

const KEY = 'agentbus.otaLastSeenCommit'

export async function getLastSeenCommit(): Promise<string | null> {
  try {
    return await One.SecureStore.getItem(KEY)
  } catch {
    // a keychain read failure is non-fatal — treat as "not yet seen".
    return null
  }
}

export async function setLastSeenCommit(commit: string): Promise<void> {
  try {
    await One.SecureStore.setItem(KEY, commit)
  } catch {
    // write-through best-effort; worst case the sheet shows again next launch.
  }
}
