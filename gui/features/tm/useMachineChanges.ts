import { useEffect, useState } from 'react'
import { Alert } from '~/interface/platform/alert'
import { Linking } from '~/interface/platform/linking'
import { isLoopbackDaemonUrl } from './localDaemonToken'
import { IS_MOBILE } from './platform'
import { TeamMachineClient } from './api'
import { activeCloudBootstrapMachineID, cloudConnectionMode, machineRequest } from './cloud/cloudConnectionRuntime'
import { useTeamMachineConnectionValue } from './store'
import { openInvite } from './access/links'
import { joinLink } from './access/member'

type Action = 'invite' | 'invite/status' | 'join' | 'rename' | 'update'
type Invitation = { token: string; link: string; expires_at_ms: number }

export function useMachineChanges() {
  const connection = useTeamMachineConnectionValue()
  const [pending, setPending] = useState<Action>()
  const [error, setError] = useState<string>()
  async function send<T>(action: Action, body: object, machineId?: string): Promise<T | undefined> {
    setPending(action)
    setError(undefined)
    try {
      if (cloudConnectionMode() === 'edge') {
        return await machineRequest(machineId ?? activeCloudBootstrapMachineID(), body, action)
      }
      const client = new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin })
      return await client.changeMachine<T>(action, body)
    } catch {
      setError(action === 'join' ? 'Check the invitation and the connection to the other machine.'
        : action === 'update' ? 'Could not update this machine. Check that it runs an installed release.'
        : action === 'rename' ? 'Could not rename this machine. Check that it is online.'
        : 'Could not change the fleet. Check your connection and permissions.')
    } finally {
      setPending(undefined)
    }
  }
  return {
    pending, error,
    async invite(label = ''): Promise<Invitation | undefined> {
      const result = await send<Invitation>('invite', { label: label.trim(), ttl_secs: 150 })
      if (!result) return
      if (result.link) return result
      setError('This machine has no address the other computer can reach.')
    },
    status: (token: string, cancel = false) => send<{ label: string | null }>('invite/status', { token, cancel }),
    join: (link: string) => send<{ joined: boolean }>('join', { link: link.trim() }),
    rename: (machineId: string, label: string) => send<{ renamed: boolean }>('rename', { machine_id: machineId, label: label.trim() }, machineId),
    update: (machineId: string) => send<{ updating: boolean }>('update', { machine_id: machineId }, machineId),
  }
}

const prefix = 'team-machine://join#'

export function invitationLink(url: string) {
  return prefix + encodeURIComponent(url)
}

function confirmJoin(value: string, join: (link: string) => Promise<unknown>) {
  let url: URL
  try {
    if (!value.startsWith(prefix)) throw new Error()
    url = new URL(decodeURIComponent(value.slice(prefix.length)))
    if (!['https:', 'http:'].includes(url.protocol) || !url.pathname.startsWith('/pair/')) throw new Error()
  } catch {
    Alert.alert('Invalid invitation', 'Use the link from Add a Mac.')
    return
  }
  Alert.alert('Join this fleet?', 'Only join if you trust ' + url.host + ' to run work on this computer.', [
    { text: 'Cancel', style: 'cancel' },
    { text: 'Join', onPress: async () => {
      const result = await join(url.href)
      if (!result) Alert.alert('Couldn’t join', 'Check the invitation and your connection.')
    } },
  ])
}

export function promptToJoin(join: (link: string) => Promise<unknown>) {
  Alert.prompt('Join a fleet', 'Paste the invitation from the other computer.', [
    { text: 'Cancel', style: 'cancel' },
    { text: 'Continue', onPress: value => {
      const link = value?.trim()
      if (!link) return
      // a person's invitation shares their chats, and never joins this Mac to their fleet
      if (joinLink.test(link)) void openInvite(link)
      else confirmJoin(link, join)
    } },
  ], 'plain-text')
}

export function MachineInvitationListener() {
  const { join } = useMachineChanges()
  const connection = useTeamMachineConnectionValue()
  // a phone never joins a fleet as a machine, and its join links are a person's invitation
  const local = !IS_MOBILE && cloudConnectionMode() !== 'edge' && isLoopbackDaemonUrl(connection.url)
  useEffect(() => {
    if (!local) return
    let active = true
    const open = (url: string | null) => {
      if (active && url?.startsWith(prefix) && !joinLink.test(url)) confirmJoin(url, join)
    }
    void Linking.initialURL().then(open).catch(() => {})
    const unsubscribe = Linking.subscribe(open)
    return () => { active = false; unsubscribe() }
  }, [local, connection.url, connection.token])
  return null
}
