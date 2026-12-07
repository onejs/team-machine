import { macOS } from 'one/macos'
import type { ComposerAttachmentMenuProps } from './ComposerAttachmentMenuTypes'

export function ComposerAttachmentMenu({ composer }: ComposerAttachmentMenuProps) {
  return (
    <macOS.Button
      testID="composer-add"
      accessibilityLabel="Attach a file"
      title=""
      style={{ width: 28, height: 28 }}
      bordered={false}
      systemImage="paperclip"
      onPress={composer.attachment.pickNativeFiles}
    />
  )
}
