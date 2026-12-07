import type { ApiWsEvent } from '~/features/tm/api'
import { alertOrigin } from './alertOrigin'
import { showToast } from './toast'
import { sendStrongAlert } from './strongAlert'
import { chatOnScreen } from '~/interface/tm/workspace/chats/visibleChat'

// cold-launch notification deep-linking is native-only; no-op on web so the
// native gate's mounted-effect call typechecks against this shared surface.
export async function consumeInitialAlertNotification() {}

export function handleTeamMachineAlertFrame(frame: ApiWsEvent) {
  if (!('type' in frame) || frame.type !== 'alert') return
  if (chatOnScreen(frame.session_id)) return
  const origin = alertOrigin(frame)
  showToast(frame.title, {
    description: frame.message,
    type: frame.tier === 'strong' ? 'warning' : 'info',
    duration: frame.tier === 'strong' ? 8_000 : 4_000,
    meta: origin ? `from ${origin}` : undefined,
  })

  if (frame.tier === 'strong') sendStrongAlert(frame.title, frame.message, origin || undefined, frame.session_id ?? undefined)
}
