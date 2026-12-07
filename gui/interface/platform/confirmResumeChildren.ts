import { Alert } from './alert'

export function confirmResumeChildren(name: string, count: number): Promise<boolean> {
  return new Promise((resolve) => {
    Alert.alert(
      `Resume ${name}'s children?`,
      `It had ${count} closed child ${count === 1 ? 'session' : 'sessions'}. They start without a prompt.`,
      [
        { text: 'Only This One', style: 'cancel', onPress: () => resolve(false) },
        { text: `Resume ${count}`, onPress: () => resolve(true), isPreferred: true },
      ],
      { cancelable: true, onDismiss: () => resolve(false) },
    )
  })
}
