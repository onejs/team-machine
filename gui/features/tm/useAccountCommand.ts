import { TeamMachineClient } from './api'
import { machineRequest, activeCloudBootstrapMachineID, cloudConnectionMode } from './cloud/cloudConnectionRuntime'
import { useTeamMachineConnectionValue } from './store'

export function useAccountCommand() {
  const connection = useTeamMachineConnectionValue()
  const client = new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin })
  const edge = cloudConnectionMode() === 'edge'
  const command = <T>(body: unknown, signal?: AbortSignal, machine?: string): Promise<T> => edge
    ? machineRequest(machine ?? activeCloudBootstrapMachineID(), body, 'login')
    : client.accountLogin<T>(body, signal)
  return { command, edge, client, connection }
}
