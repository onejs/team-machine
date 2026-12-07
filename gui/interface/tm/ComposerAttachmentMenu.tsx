import * as UI from 'one/ui'
import { Paperclip } from '~/interface/icons/lucide'
import { defaultTeamMachineUrl } from '~/features/tm/api'
import { isLoopbackDaemonUrl } from '~/features/tm/localDaemonToken'
import { AttachmentDialog } from './ComposerAttachments'
import { toolbarButton } from './composerToolbar'
import { COMPOSER_GLYPH, COMPOSER_GLYPH_STROKE } from './style'
import type { ComposerAttachmentMenuProps } from './ComposerAttachmentMenuTypes'
import './one-ui-menu.css'

// the button opens the file picker. a typed path names a file on the daemon's machine,
// so only a daemon on this computer also offers it, from the button's context menu.
export function ComposerAttachmentMenu({ composer }: ComposerAttachmentMenuProps) {
  const { attachment } = composer
  const button = (
    <UI.Button {...toolbarButton} data-testid="composer-add" aria-label="Attach files" onClick={attachment.pickFiles}>
      <Paperclip size={COMPOSER_GLYPH} strokeWidth={COMPOSER_GLYPH_STROKE} color="color10" />
    </UI.Button>
  )
  return (
    <>
      {isLoopbackDaemonUrl(defaultTeamMachineUrl()) ? (
        <UI.ContextMenu.Root>
          <UI.ContextMenu.Trigger className="tm-attach-trigger">{button}</UI.ContextMenu.Trigger>
          <UI.ContextMenu.Popup className="tm-menu">
            <UI.ContextMenu.Item className="tm-menu-item" onClick={attachment.pickFiles}>
              Choose Files…
            </UI.ContextMenu.Item>
            <UI.ContextMenu.Item className="tm-menu-item" onClick={() => attachment.setOpen(true)}>
              Attach Path…
            </UI.ContextMenu.Item>
          </UI.ContextMenu.Popup>
        </UI.ContextMenu.Root>
      ) : button}
      <AttachmentDialog
        open={attachment.open}
        path={attachment.path}
        onOpenChange={attachment.setOpen}
        onPathChange={attachment.setPath}
        onAdd={attachment.add}
      />
      <input
        ref={composer.fileInputRef}
        aria-label="Pick attachment files"
        type="file"
        multiple
        onChange={attachment.onFileInputChange}
        style={{ display: 'none' }}
      />
    </>
  )
}
