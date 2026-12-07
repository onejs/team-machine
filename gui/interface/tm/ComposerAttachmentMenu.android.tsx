import { useRouter } from 'one'
import * as UI from 'one/ui'
import { Plus } from '~/interface/icons/lucide'
import { AttachmentDialog } from './ComposerAttachments'
import { getComposerDraft, stashComposerDraft } from './composerDrafts'
import { createLibraryDraft, useDraftMenu } from './draftLibrary'
import type { ComposerAttachmentMenuProps } from './ComposerAttachmentMenuTypes'
import { renderMenuActions, type MenuAction } from './menuActions'

export function ComposerAttachmentMenu({ composer }: ComposerAttachmentMenuProps) {
  const { sessionId, attachment, draftRef } = composer
  const router = useRouter()
  const { items: drafts } = useDraftMenu()
  const openDraft = (id: string) => router.push({ pathname: '/draft/[id]', params: { id, session: sessionId } })
  const actions: MenuAction[] = [
    { id: 'attach', title: 'Add Attachment Path', onSelect: () => attachment.setOpen(true) },
    {
      id: 'new-draft',
      title: drafts.length ? 'New Draft' : 'Draft',
      onSelect: () => {
        const { id } = createLibraryDraft(draftRef.current)
        stashComposerDraft(sessionId, { draft: '', attachments: getComposerDraft(sessionId).attachments })
        openDraft(id)
      },
    },
    ...drafts.map((item): MenuAction => ({ id: item.id, title: item.title, onSelect: () => openDraft(item.id) })),
  ]
  return (
    <>
      <UI.Menu.Root>
        <UI.Menu.Trigger aria-label="Add to message" data-testid="mobile-composer-plus" style={{ width: 40, height: 40 }}>
          <Plus size={15} color="color10" />
        </UI.Menu.Trigger>
        <UI.Menu.Popup className="tm-menu">{renderMenuActions(actions)}</UI.Menu.Popup>
      </UI.Menu.Root>
      <AttachmentDialog
        open={attachment.open}
        path={attachment.path}
        onOpenChange={attachment.setOpen}
        onPathChange={attachment.setPath}
        onAdd={attachment.add}
      />
    </>
  )
}
