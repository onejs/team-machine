import { IS_MACOS, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { ExternalLink, FileText, Folder, Link as LinkIcon } from '~/interface/icons/lucide'
import { Suspense, lazy, useState } from 'react'
import type { ShareItem } from '~/features/tm/types'
import { One, style } from 'one'
import { useOptionalTeamMachineConnectionValue } from '~/features/tm/store'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { singleAttachmentGroup, type AttachmentGroup, type SingleAttachmentGroup } from './sessionAttachments'
import { shareFileViewUrl } from './shareUrls'
import { SharePreviewCard } from './SharePreviewCard'
import { opensFilesInPlace, useOpenSharedAttachment } from './useSharedAttachment'
import { useWorkspaceInsets } from './workspace/insets'
import { isSplitShareable, openShareInSideSplit } from './workspace/splitState'
import { useWorkspaceShellState } from './workspace/WorkspaceRoutes'

const ShareFileViewer = lazy(() => import('./ShareFileViewer').then((m) => ({ default: m.ShareFileViewer })))

// off the Mac, a share card is a hairline outline like a sent message, not a fill.
const attachmentCard = style(row, {
  alignSelf: 'flex-start',
  alignItems: 'center',
  gap: 'var(--c-space-2-5)',
  marginTop: 'var(--c-space-1)',
  marginBottom: 'var(--c-space-1)',
  padding: 'var(--c-space-2-5) var(--c-space-3)',
  maxWidth: '100%',
  minWidth: 220,
  borderRadius: IS_MACOS ? 'var(--c-radius-4)' : 'var(--c-radius-6)',
  backgroundColor: IS_MACOS
    ? { default: 'var(--color2)', hover: 'var(--color3)', active: 'var(--color4)' }
    : { default: 'transparent', hover: 'var(--color2)', active: 'var(--color3)' },
  borderWidth: IS_MACOS ? 1 : 'var(--hairline)',
  borderColor: IS_MACOS ? { default: 'var(--color4)', hover: 'var(--color5)' } : 'var(--color5)',
  borderStyle: 'solid',
  userSelect: 'none',
})

const attachmentIcon = style(column, {
  width: 30,
  height: 30,
  borderRadius: 'var(--c-radius-3)',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: IS_MACOS ? 'var(--color4)' : 'var(--color2)',
})

const fileViewerGround = style(column, fill, { backgroundColor: 'var(--pageBg)' })

const attachmentDetails = style(column, fill, { minWidth: 0, gap: 1 })

const attachmentTitle = style(textSize[2], singleLine, { color: 'var(--color12)', fontWeight: '600' })

const attachmentSubtitle = style(textSize[1], singleLine, { color: 'var(--color9)' })

const cardsRow = style(row, { flexWrap: 'wrap', gap: 'var(--c-space-2)', maxWidth: '100%' })
const cardsRowEnd = style(cardsRow, { justifyContent: 'flex-end', alignSelf: 'flex-end' })
const cardsColumn = style(column, { gap: 'var(--c-space-2)', width: '100%', maxWidth: '100%' })
const cardsColumnEnd = style(cardsColumn, { alignItems: 'flex-end' })
const singleEndWrap = style(column, { alignSelf: 'flex-end', alignItems: 'flex-end', maxWidth: '100%' })

// file, folder and link shares inline in a chat; preview cards stack vertically while compact pills wrap.
export function ShareAttachment({
  group,
  align = 'start',
}: {
  group: Exclude<AttachmentGroup, { type: 'gallery' }>
  fullBleed?: boolean
  align?: 'start' | 'end'
}) {
  if (group.type !== 'cards') {
    return align === 'end'
      ? <div {...singleEndWrap}><SingleShareAttachment group={group} /></div>
      : <SingleShareAttachment group={group} />
  }
  const container = opensFilesInPlace
    ? (align === 'end' ? cardsColumnEnd : cardsColumn)
    : (align === 'end' ? cardsRowEnd : cardsRow)
  return (
    <div {...container}>
      {group.items.map((item) => <SingleShareAttachment key={item.id} group={singleAttachmentGroup(item)} />)}
    </div>
  )
}

function SingleShareAttachment({ group }: { group: SingleAttachmentGroup }) {
  const openAttachment = useOpenSharedAttachment()
  const { wide } = useWorkspaceInsets()
  const shell = useWorkspaceShellState()
  const item = group.item
  const splitDesktop = (IS_MACOS || IS_NON_MAC_DESKTOP) && wide
  if (opensFilesInPlace) {
    if (splitDesktop) {
      return (
        <div
          style={{ width: '100%', maxWidth: '100%', minWidth: 0 }}
          onDoubleClick={
            isSplitShareable(item)
              ? () => {
                  openShareInSideSplit(item)
                  shell?.sidebar.set(true)
                }
              : undefined
          }
        >
          <SharePreviewCard item={item} onOpen={() => openAttachment(item)} />
        </div>
      )
    }
    return item.kind === 'file' ? <FileAttachment item={item} /> : <SharePreviewCard item={item} onOpen={() => openAttachment(item)} />
  }
  if (group.type === 'link') {
    return (
      <AttachmentCard
        icon={LinkIcon}
        trailingIcon={ExternalLink}
        title={item.title}
        subtitle={item.url}
        onPress={() => openAttachment(item)}
      />
    )
  }
  return (
    <AttachmentCard
      icon={item.kind === 'folder' ? Folder : FileText}
      title={item.title}
      subtitle={item.subtitle}
      onPress={() => openAttachment(item)}
    />
  )
}

// the file viewer grows out of the card and shrinks back into it
function FileAttachment({ item }: { item: ShareItem }) {
  const connection = useOptionalTeamMachineConnectionValue()
  const [open, setOpen] = useState(false)
  const zoom = `attachment:${item.id}`
  return (
    <>
      <One.Zoom.Source id={zoom}>
        <SharePreviewCard item={item} onOpen={() => setOpen(true)} />
      </One.Zoom.Source>
      <One.Zoom.Presentation source={zoom} open={open}>
        <div {...fileViewerGround}>
          {open ? (
            <Suspense fallback={null}>
              <ShareFileViewer item={item} viewUrl={connection ? shareFileViewUrl(connection, item) : undefined} bg="pageBg" onBack={() => setOpen(false)} />
            </Suspense>
          ) : null}
        </div>
      </One.Zoom.Presentation>
    </>
  )
}

// a stacked file/link row: quiet bordered card, icon tile + title/subtitle, opens
// on tap. mirrors the share-tab ShareRowView look so attachments read as a family.
function AttachmentCard({
  icon: Icon,
  trailingIcon: TrailingIcon,
  title,
  subtitle,
  onPress,
}: {
  icon: typeof FileText
  trailingIcon?: typeof FileText
  title: string
  subtitle?: string
  onPress: () => void
}) {
  return (
    <div {...attachmentCard} onClick={onPress} role="button" aria-label={title}>
      <div {...attachmentIcon}>
        <Icon size={15} color="color11" />
      </div>
      <div {...attachmentDetails}>
        <span {...attachmentTitle}>
          {title}
        </span>
        {subtitle ? (
          <span {...attachmentSubtitle}>
            {subtitle}
          </span>
        ) : null}
      </div>
      {TrailingIcon ? <TrailingIcon size={13} color="color9" /> : null}
    </div>
  )
}
