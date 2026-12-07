import { Paperclip, X as XIcon } from '~/interface/icons/lucide'
import { memo, useCallback } from 'react'
import { attachmentKey, attachmentMarker, type Attachment } from './composerModel'
import { Dialog } from '~/ui/Dialog'
import { DialogField } from '~/ui/DialogField'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, row, singleLine, textSize } from '~/interface/layout'

const attachmentInput = style({ flex: 1, height: 34, paddingLeft: 'var(--c-space-2-5)', paddingRight: 'var(--c-space-2-5)', backgroundColor: 'transparent', color: 'var(--color12)', fontFamily: 'var(--f-family)', border: 0, outline: 0 })
const attachmentThumbnail = style({ width: 34, height: 26, borderRadius: 4, backgroundColor: 'rgba(0,0,0,0.05)', objectFit: 'cover' })

const composerAttachmentStripRow = style(row, { flexWrap: 'wrap', gap: 'var(--c-space-1-5)' })

const composerAttachmentChipRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1-5)',
  padding: 'var(--c-space-1) var(--c-space-2)',
  backgroundColor: 'var(--color3)',
  maxWidth: '100%',
})

const composerAttachmentChipText = style(textSize[1], { color: 'var(--color10)', fontWeight: '800' })

const composerAttachmentChipText2 = style(textSize[1], singleLine, {
  color: 'var(--color11)',
  fontWeight: '700',
  maxWidth: 240,
})

const attachmentRemoveButtonBox = style(column, {
  width: 18,
  height: 18,
  borderRadius: 'var(--c-radius-10)',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { hover: 'var(--color5)' },
})

export const ComposerAttachmentStrip = memo(function ComposerAttachmentStrip({
  attachments,
  onRemove,
}: {
  attachments: Attachment[]
  onRemove: (attachment: Attachment) => void
}) {
  return (
    <div {...composerAttachmentStripRow}>
      {attachments.map((attachment, index) => (
        <ComposerAttachmentChip
          key={attachmentKey(attachment)}
          attachment={attachment}
          index={index}
          onRemove={onRemove}
        />
      ))}
    </div>
  )
})

const ComposerAttachmentChip = memo(function ComposerAttachmentChip({
  attachment,
  index,
  onRemove,
}: {
  attachment: Attachment
  index: number
  onRemove: (attachment: Attachment) => void
}) {
  const handleRemove = useCallback(() => onRemove(attachment), [attachment, onRemove])
  return (
    <div
      {...composerAttachmentChipRow}
      style={{ borderRadius: attachment.kind === 'image' ? 'var(--c-radius-3)' : 'var(--c-radius-10)' }}
    >
      {attachment.kind === 'image' ? (
        <img {...attachmentThumbnail} src={attachment.previewUri ?? attachment.path} alt="" />
      ) : null}
      <span {...composerAttachmentChipText}>
        {attachmentMarker(attachment, index)}
      </span>
      <span {...composerAttachmentChipText2}>
        {attachment.name ?? attachment.path}
      </span>
      <AttachmentRemoveButton index={index} path={attachment.path} onPress={handleRemove} />
    </div>
  )
})

export const AttachmentRemoveButton = memo(function AttachmentRemoveButton({
  index,
  path,
  onPress,
}: {
  index: number
  path: string
  onPress: () => void
}) {
  return (
    <UI.Button
      {...attachmentRemoveButtonBox}
      aria-label={`Remove attachment ${index + 1}`}
      onClick={onPress}
    >
      <XIcon size={11} color="color9" />
    </UI.Button>
  )
})

export const AttachmentDialog = memo(function AttachmentDialog({
  open,
  path,
  onOpenChange,
  onPathChange,
  onAdd,
}: {
  open: boolean
  path: string
  onOpenChange: (open: boolean) => void
  onPathChange: (path: string) => void
  onAdd: () => void
}) {
  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      icon={<Paperclip size={16} color="color10" />}
      title="Attach path"
      subtitle="Add a file or folder path to the next message."
      closeLabel="Cancel attachment"
      secondary={{ label: 'Cancel', onPress: () => onOpenChange(false) }}
      primary={{ label: 'Add', disabled: !path.trim(), onPress: onAdd }}
    >
      <DialogField>
        <input
          {...attachmentInput}
          value={path}
          onChange={(event) => onPathChange(event.currentTarget.value)}
          autoCapitalize="none"
          autoCorrect="off"
          placeholder="/path/to/file"
          onKeyDown={(event) => {
            if (event.key === 'Enter' && path.trim()) onAdd()
          }}
        />
      </DialogField>
    </Dialog>
  )
})
