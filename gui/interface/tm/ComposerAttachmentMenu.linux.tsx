import { ComposerDesktopActions } from './ComposerDesktopActions'
import type { ComposerAttachmentMenuProps } from './ComposerAttachmentMenuTypes'

export function ComposerAttachmentMenu({ composer }: ComposerAttachmentMenuProps) {
  return (
    <ComposerDesktopActions
      draft={composer.draftRef}
      onPick={composer.attachment.pickNativeFiles}
      onAddPath={composer.attachment.promptNativePath}
    />
  )
}
