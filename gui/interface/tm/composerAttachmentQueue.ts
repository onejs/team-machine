import { attachmentSourceMetadata, storeAttachment, type StoreAttachmentInput } from '~/features/tm/api'
import { randomID } from '~/features/tm/encryption/random'
import { pendingSessionLaunch, waitForPendingSession } from '~/features/tm/pendingSessionLaunch'
import { messageWithAttachments, type Attachment } from './composerModel'
import { getComposerDraft } from './composerDrafts'

const uploads = new Map<string, Promise<Attachment>>()

export async function stageComposerAttachment(input: StoreAttachmentInput): Promise<Attachment> {
  const pending = pendingSessionLaunch(input.sessionId)
  if (!pending) return storeAttachment(input)
  if (pending.sessionId) return storeAttachment({ ...input, sessionId: pending.sessionId })
  const id = randomID()
  const { name, type } = attachmentSourceMetadata(input)
  return {
    id,
    kind: type.startsWith('image/') ? 'image' : 'file',
    name,
    path: input.uri ?? `pending-attachment:${id}`,
    previewUri: input.uri,
    mimeType: type,
    pendingUpload: { ...input, name, type },
  }
}

export async function uploadComposerAttachment(sessionId: string, attachment: Attachment): Promise<Attachment> {
  if (!attachment.pendingUpload) return attachment
  const key = attachment.id!
  let upload = uploads.get(key)
  if (!upload) {
    upload = waitForPendingSession(sessionId)
      .then((id) => storeAttachment({ ...attachment.pendingUpload!, sessionId: id }))
    uploads.set(key, upload)
    void upload.catch(() => uploads.delete(key))
  }
  return { ...await upload, marker: attachment.marker }
}

// delivery owns the identity handoff: never send placeholder ids or local paths.
export async function sendComposerMessage(
  sessionId: string,
  text: string,
  attachments: Attachment[],
  draftAttachments: Attachment[],
  submitter: (sessionId: string, text: string) => Promise<void> | void,
  beforeSubmit?: (sessionId: string, draftAttachments: Attachment[]) => void,
) {
  const targetId = pendingSessionLaunch(sessionId) ? await waitForPendingSession(sessionId) : sessionId
  let deliveredDraftAttachments = draftAttachments
  if (targetId !== sessionId) {
    const migrated = getComposerDraft(targetId)
    if (migrated.attachments.length === attachments.length && migrated.attachments.every((attachment, i) => attachment === attachments[i])) {
      deliveredDraftAttachments = migrated.attachments
    }
  }
  const uploaded = attachments.some((attachment) => attachment.pendingUpload)
    ? await Promise.all(attachments.map((attachment) => uploadComposerAttachment(targetId, attachment)))
    : attachments
  const payload = messageWithAttachments(text, uploaded)
  beforeSubmit?.(targetId, deliveredDraftAttachments)
  await submitter(targetId, payload)
}
