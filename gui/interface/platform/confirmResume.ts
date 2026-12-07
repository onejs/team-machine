import type { ApiResumeCheck } from '~/features/tm/api'
import { Alert } from './alert'

export function confirmResume(name: string, check: ApiResumeCheck): Promise<{ account?: string } | undefined> {
  return new Promise((resolve) => {
    const cancel = { text: 'Cancel', style: 'cancel' as const, onPress: () => resolve(undefined) }
    const chooseAccount = () => Alert.alert('Choose Account', 'Wake it with this account:', [
      ...check.accounts.map((account) => ({ text: account, onPress: () => resolve({ account }) })),
      cancel,
    ], { cancelable: true, onDismiss: () => resolve(undefined) })
    Alert.alert(`Resume ${name}?`, `${check.reason}\n\nThis wakes it with its conversation in the same session. It starts no turn until you send something.`, [
      cancel,
      { text: 'Choose Account', onPress: chooseAccount },
      { text: 'Resume Anyway', onPress: () => resolve({}), isPreferred: true },
    ], { cancelable: true, onDismiss: () => resolve(undefined) })
  })
}
