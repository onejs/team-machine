import { clearMobileChatSelection, openMobileChat } from '../../interface/tm/mobile/openMobileChat'

export type ConformanceChatCommand = {
  kind: 'open'
  sessionId: string
  focusComposer: boolean
}

// deep link: team-machine-conformance://conformance-command/chat/open/<id>[/focus].
// opens the session's chat pane the same way tapping its board row does,
// optionally focusing the composer (which raises the keyboard).
export function parseConformanceChatCommand(command: string): ConformanceChatCommand | undefined {
  const prefix = 'chat/open/'
  if (!command.startsWith(prefix)) return undefined
  const rest = command.slice(prefix.length).split('/')
  const sessionId = rest[0]?.trim()
  if (!sessionId) throw new Error(`invalid conformance chat command: ${command}`)
  if (rest.length === 1) return { kind: 'open', sessionId, focusComposer: false }
  if (rest.length === 2 && rest[1] === 'focus') {
    return { kind: 'open', sessionId, focusComposer: true }
  }
  throw new Error(`invalid conformance chat command: ${command}`)
}

// navigation is global (router plus the selection store), so unlike the
// scroll drivers this needs no mounted-view registration and always drives.
export function runConformanceChatCommand(command: ConformanceChatCommand): boolean {
  void openMobileChat(
    command.sessionId,
    command.focusComposer ? { focusComposer: true } : undefined,
  )
  return true
}

export function resetConformanceChatSelection(): void {
  clearMobileChatSelection()
}
