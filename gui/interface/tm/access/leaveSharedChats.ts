import { Alert } from '~/interface/platform/alert'
import { leaveLink, sharedLink } from '~/features/tm/access/links'

export function confirmLeave(device: string) {
  const owner = sharedLink(device)?.owner
  Alert.alert(owner ? `Leave ${owner}’s chats?` : 'Leave these chats?', 'You’ll need a new invitation to see them again.', [
    { text: 'Cancel', style: 'cancel' },
    { text: 'Leave', style: 'destructive', onPress: () => void leaveLink(device) },
  ])
}
