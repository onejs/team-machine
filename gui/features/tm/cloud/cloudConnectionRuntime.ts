// Lightweight facade for cloud connection state and lazy-loaded encrypted cloud
// operations so startup on local daemon / fixture paths never evaluates @noble
// crypto, limesync/encryption, or Zero control-plane code until cloud is used.

import type * as Engine from './cloudConnectionEngine'

export {
  activeCloudBootstrapMachineID,
  activeCloudConnection,
  activeCloudFleetMachineIDs,
  activeCloudFleetMembership,
  clearCloudConnection,
  cloudConnectionMode,
  cloudTransportStatus,
  registerActiveFleetRegistry,
  reportCloudSyncState,
  requireCloudConnection,
  requireDaemonConnection,
  setBrowserCloudEdgeActive,
  subscribeCloudConnectionMode,
  subscribeCloudTransportStatus,
  waitForActiveCloudSessionStopped,
  type CloudConnectionMode,
  type CloudSyncState,
  type CloudTransportRoute,
  type CloudTransportStatus,
} from './cloudConnectionState'

function loadEngine() {
  return import('./cloudConnectionEngine')
}

export async function refreshActiveFleetRegistry(
  ...args: Parameters<typeof Engine.refreshActiveFleetRegistry>
) {
  return (await loadEngine()).refreshActiveFleetRegistry(...args)
}

export async function sendActiveCloudCommand(
  ...args: Parameters<typeof Engine.sendActiveCloudCommand>
) {
  return (await loadEngine()).sendActiveCloudCommand(...args)
}

export async function stopActiveCloudSession(
  ...args: Parameters<typeof Engine.stopActiveCloudSession>
) {
  return (await loadEngine()).stopActiveCloudSession(...args)
}

export async function sendActiveCloudMachineCommand(
  ...args: Parameters<typeof Engine.sendActiveCloudMachineCommand>
) {
  return (await loadEngine()).sendActiveCloudMachineCommand(...args)
}

export async function sendActiveCloudProjectCommand(
  ...args: Parameters<typeof Engine.sendActiveCloudProjectCommand>
) {
  return (await loadEngine()).sendActiveCloudProjectCommand(...args)
}

export async function sendActiveCloudWorktreeCommand(
  ...args: Parameters<typeof Engine.sendActiveCloudWorktreeCommand>
) {
  return (await loadEngine()).sendActiveCloudWorktreeCommand(...args)
}

export async function sendActiveCloudSessionCommandWithResult(
  ...args: Parameters<typeof Engine.sendActiveCloudSessionCommandWithResult>
) {
  return (await loadEngine()).sendActiveCloudSessionCommandWithResult(...args)
}

export async function fetchActiveCloudSessionJSON<Result>(
  ...args: Parameters<typeof Engine.fetchActiveCloudSessionJSON<Result>>
): Promise<Result> {
  return (await loadEngine()).fetchActiveCloudSessionJSON<Result>(...args)
}

export async function sendActiveCloudSessionInput(
  ...args: Parameters<typeof Engine.sendActiveCloudSessionInput>
) {
  return (await loadEngine()).sendActiveCloudSessionInput(...args)
}

export async function fetchActiveCloudResource(
  ...args: Parameters<typeof Engine.fetchActiveCloudResource>
) {
  return (await loadEngine()).fetchActiveCloudResource(...args)
}

export async function streamActiveCloudResource(
  ...args: Parameters<typeof Engine.streamActiveCloudResource>
) {
  return (await loadEngine()).streamActiveCloudResource(...args)
}

export async function fetchActiveCloudResourceJSON<Result>(
  ...args: Parameters<typeof Engine.fetchActiveCloudResourceJSON<Result>>
): Promise<Result> {
  return (await loadEngine()).fetchActiveCloudResourceJSON<Result>(...args)
}

export async function fetchActiveCloudWorktreeJSON<Result>(
  ...args: Parameters<typeof Engine.fetchActiveCloudWorktreeJSON<Result>>
): Promise<Result> {
  return (await loadEngine()).fetchActiveCloudWorktreeJSON<Result>(...args)
}

export async function fetchActiveCloudProjectJSON<Result>(
  ...args: Parameters<typeof Engine.fetchActiveCloudProjectJSON<Result>>
): Promise<Result> {
  return (await loadEngine()).fetchActiveCloudProjectJSON<Result>(...args)
}

export async function fetchActiveCloudWorkspaceFile(
  ...args: Parameters<typeof Engine.fetchActiveCloudWorkspaceFile>
) {
  return (await loadEngine()).fetchActiveCloudWorkspaceFile(...args)
}

export async function streamActiveCloudWorkspaceFile(
  ...args: Parameters<typeof Engine.streamActiveCloudWorkspaceFile>
) {
  return (await loadEngine()).streamActiveCloudWorkspaceFile(...args)
}

export async function machineForActiveCloudSession(
  ...args: Parameters<typeof Engine.machineForActiveCloudSession>
) {
  return (await loadEngine()).machineForActiveCloudSession(...args)
}

export async function machineForActiveCloudProject(
  ...args: Parameters<typeof Engine.machineForActiveCloudProject>
) {
  return (await loadEngine()).machineForActiveCloudProject(...args)
}

export async function refreshActiveCloudAccountUsage(
  ...args: Parameters<typeof Engine.refreshActiveCloudAccountUsage>
) {
  return (await loadEngine()).refreshActiveCloudAccountUsage(...args)
}

export async function openActiveCloudTerminalSocket(
  ...args: Parameters<typeof Engine.openActiveCloudTerminalSocket>
) {
  return (await loadEngine()).openActiveCloudTerminalSocket(...args)
}

export async function openActiveCloudConversationSocket(sessionID: string) {
  return (await loadEngine()).openActiveCloudConversationSocket(sessionID)
}

export async function machineRequest(...args: Parameters<typeof Engine.machineRequest>) {
  return (await loadEngine()).machineRequest(...args)
}

export async function transcribeActiveCloudVoice(
  ...args: Parameters<typeof Engine.transcribeActiveCloudVoice>
) {
  return (await loadEngine()).transcribeActiveCloudVoice(...args)
}

export async function uploadActiveCloudAttachment(
  ...args: Parameters<typeof Engine.uploadActiveCloudAttachment>
) {
  return (await loadEngine()).uploadActiveCloudAttachment(...args)
}
