import { useAccountCommand } from '~/features/tm/useAccountCommand'
import { Alert } from '~/interface/platform/alert'
import { accountLabel, providerTitle, resetClock, type Account } from './dashboardModel'

// why an account isn't being picked, in a sentence; nothing when it is fine
export function accountReason(account: Account, paused: boolean, now: number): string | undefined {
  if (paused) return 'Paused. Agents skip it unless you choose it.'
  const reset = account.reset_at_ms ?? account.primary_reset_at_ms
  const until = reset && reset > now ? ` until ${resetClock(reset, now)}` : ' for now'
  switch (account.status) {
    case 'rate_limited': return `Rate limited${until}.`
    case 'quota_exceeded': return `Out of usage${until}.`
    case 'low': return 'Running low. Agents pick a fuller account first.'
    case 'credits': return 'Past its included usage and spending credits.'
    case 'unknown': return account.last_error ? `Couldn’t check it: ${account.last_error}` : 'Not checked yet.'
    default: return undefined
  }
}

export function useAccountChanges() {
  const { command } = useAccountCommand()
  async function update(action: 'make_default' | 'remove', account: Account, done?: () => void) {
    try {
      await command({ action, provider: account.provider, account: account.account })
      done?.()
    } catch {
      Alert.alert('Couldn’t update this account', 'Check your connection and try again.')
    }
  }
  return {
    isDefault: (account: Account) => account.active,
    makeDefault: (account: Account) => update('make_default', account),
    remove(account: Account, done: () => void) {
      Alert.alert(`Remove ${accountLabel(account)}?`, 'Agents on all your Macs stop using it. Chats already open on it keep running.', [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Remove', style: 'destructive', onPress: () => { void update('remove', account, done) } },
      ])
    },
  }
}

export const ACCOUNTS_HINT = 'Open an account to pause it, make it the default or remove it.'
export const AGENT_ACCESS = 'Turn off an agent to keep it from picking this account. You can still choose it yourself.'

export const defaultTitle = (account: Account) => `Default ${providerTitle(account.provider)} account`
