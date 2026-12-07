import type { ShareAnswerData } from '~/interface/tm/interactiveMarkdown/types'
import { observeMutation, waitForZeroReady, zero } from '../zeroClient'
import { zeroClientAvailable } from '../zeroClientGate'

// The three things the user does TO an inbox item. Plain functions rather than
// hooks: a list row calls them from a press handler and needs no context, and
// the resulting row comes back through the reactive read path like every other
// daemon-owned write.

export function markInboxRead(ids: readonly string[], read = true) {
  if (ids.length === 0 || !zeroClientAvailable()) return
  observeMutation(zero.mutate.inbox_item.read({ ids: [...ids], read }))
}

/// Resolves once the answer is recorded on this device; Zero delivers it and a
/// server rejection rolls it back into the connection banner.
export async function answerInboxItem(input: {
  id: string
  text?: string
  optionIndex?: number
  answerData?: ShareAnswerData
}) {
  try {
    await waitForZeroReady()
  } catch {
    return false
  }
  const result = zero.mutate.inbox_item.answer(input)
  void observeMutation(result)
  try {
    await result.client
  } catch {
    return false
  }
  markInboxRead([input.id], true)
  return true
}

export function muteInboxThread(threadKey: string, muted = true) {
  if (!zeroClientAvailable()) return
  observeMutation(zero.mutate.inbox_item.mute({ threadKey, muted }))
}
