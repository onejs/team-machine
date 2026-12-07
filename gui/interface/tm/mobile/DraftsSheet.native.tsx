import { One, style } from 'one'
import * as UI from 'one/ui'
import { memo } from 'react'
import { Sheet } from '~/interface/Sheet'
import { XIcon } from '~/interface/icons/phosphor/XIcon'
import { draftListTitle, useDraftLibrary, type LibraryDraft } from '../draftLibrary'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const draftsSheetColumn = style(column, {
  gap: 'var(--c-space-2-5)',
  paddingBottom: 'var(--c-space-2)',
})

const draftsSheetText = style(textSize[8], { fontWeight: '800', color: 'var(--color12)' })

const draftsSheetColumn2 = style(column, { gap: 'var(--c-space-2)' })

const draftsSheetText2 = style(textSize[4], {
  color: 'var(--color10)',
  paddingTop: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-4)',
})

const draftRowRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })

const draftRowColumn = style(column, fill, {
  minWidth: 0,
  padding: 'var(--c-space-3) var(--c-space-3-5)',
  borderRadius: 'var(--c-radius-6)',
  backgroundColor: { default: 'var(--color2)', active: 'var(--color4)' },
})

const draftRowText = style(textSize[5], singleLine, { fontWeight: '700', color: 'var(--color12)' })

const draftDeleteButton = style(row, {
  width: 44,
  height: 44,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 10,
  backgroundColor: { default: 'var(--color2)', active: 'var(--color4)' },
})

const draftRowText2 = style(textSize[3], singleLine, { color: 'var(--color10)' })

// the "Show all" adaptive dialog for the composer's Drafts menu — a scrollable
// list of every saved draft (title = slug or "Draft N", plus a body preview). tap
// a row to open it in the full-screen editor; the trash affordance deletes it.
export const DraftsSheet = memo(function DraftsSheet({
  open,
  onOpenChange,
  onOpen,
  onDelete,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onOpen: (id: string) => void
  onDelete: (id: string) => void
}) {
  const drafts = useDraftLibrary(open)
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <div {...draftsSheetColumn}>
        <span {...draftsSheetText}>
          Drafts
        </span>
        {drafts.length ? (
          <div {...draftsSheetColumn2}>
            {drafts.map((draft) => (
              <DraftRow
                key={draft.id}
                draft={draft}
                onOpen={() => onOpen(draft.id)}
                onDelete={() => onDelete(draft.id)}
              />
            ))}
          </div>
        ) : (
          <span {...draftsSheetText2}>
            No saved drafts yet. Tap the + button, then Draft to start one.
          </span>
        )}
      </div>
    </Sheet>
  )
})

const DraftRow = memo(function DraftRow({
  draft,
  onOpen,
  onDelete,
}: {
  draft: LibraryDraft
  onOpen: () => void
  onDelete: () => void
}) {
  const preview = draft.body.trim().replace(/\s+/g, ' ')
  return (
    <div {...draftRowRow}>
      <UI.Button
        {...draftRowColumn}
        onClick={() => {
          One.Haptics.selection()
          onOpen()
        }}
        aria-label={`Open ${draftListTitle(draft)}`}
      >
        <span {...draftRowText}>
          {draftListTitle(draft)}
        </span>
        {preview ? (
          <span {...draftRowText2}>
            {preview}
          </span>
        ) : null}
      </UI.Button>
      <UI.Button
        {...draftDeleteButton}
        onClick={() => {
          One.Haptics.impact('soft')
          onDelete()
        }}
        aria-label={`Delete ${draftListTitle(draft)}`}
      >
        <XIcon size={18} color="color10" />
      </UI.Button>
    </div>
  )
})
