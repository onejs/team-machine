import { memo, useCallback, type ReactElement, type RefObject } from 'react'
import type { PipPressEvent } from './floatingPipStack'
import type { ShareItem } from '~/features/tm/types'
import { CaretRightIcon } from '~/interface/icons/phosphor/CaretRightIcon'
import { FileTextIcon } from '~/interface/icons/phosphor/FileTextIcon'
import { FolderOpenIcon } from '~/interface/icons/phosphor/FolderOpenIcon'
import { GlobeIcon } from '~/interface/icons/phosphor/GlobeIcon'
import { ImageSquareIcon } from '~/interface/icons/phosphor/ImageSquareIcon'
import type { ShareRow } from './shareModel'
import { type VirtualListHandle, style } from 'one'
import * as UI from 'one/ui'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const shareListBox = style(column, fill, { backgroundColor: 'var(--color1)' })

const shareListColumn = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  minHeight: 260,
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  gap: 'var(--c-space-2)',
})

const shareListText = style(textSize[5], { fontWeight: '800', color: 'var(--color11)' })

const shareListText2 = style(textSize[3], { color: 'var(--color9)', textAlign: 'center' })

const sectionHeaderRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-1-5)',
})

const sectionHeaderText = style(textSize[1], {
  fontWeight: '800',
  color: 'var(--color10)',
  textTransform: 'uppercase',
  letterSpacing: 0.5,
})

const shareRowViewRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  marginLeft: 'var(--c-space-3)',
  marginRight: 'var(--c-space-3)',
  marginBottom: 'var(--c-space-1-5)',
  padding: 'var(--c-space-2-5) var(--c-space-3)',
  minHeight: 56,
  backgroundColor: { default: 'var(--color2)', hover: 'var(--color2)', active: 'var(--color3)' },
  borderRadius: 'var(--c-radius-5)',
})

const shareRowViewBox = style(column, {
  width: 34,
  height: 34,
  borderRadius: 'var(--c-radius-4)',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'var(--color3)',
})

const shareRowViewColumn = style(column, fill, { minWidth: 0, gap: 'var(--c-space-0-5)' })

const shareRowViewText = style(textSize[4], singleLine, { color: 'var(--color12)', fontWeight: '600' })

const shareRowViewText2 = style(textSize[2], singleLine, { color: 'var(--color10)' })

// ── the Share list ──────────────────────────────────────────────────────────
// a native-feeling plain list (NOT an icon grid): each row is icon + label +
// optional subtitle + a disclosure caret on drillable rows. the root list is
// sectioned (Sites / Sessions / Workspaces); a drilled-in folder is a flat list.
//
// `folder`/`url`/`session` rows drill or open; `file` rows open the file viewer.

const ROW_ICON: Record<ShareItem['kind'], typeof FolderOpenIcon> = {
  folder: FolderOpenIcon,
  url: GlobeIcon,
  session: GlobeIcon,
  file: FileTextIcon,
}

function rowIcon(item: ShareItem) {
  if (item.kind === 'file' && item.mimeType?.startsWith('image/')) return ImageSquareIcon
  return ROW_ICON[item.kind]
}

// a row drills in / navigates when it's a folder, url, or session — those get a
// disclosure caret. a file opens inline (no caret), it's a leaf.
function isDrillable(item: ShareItem) {
  return item.kind !== 'file'
}

function shareRowKey(row: ShareRow) {
  return row.kind === 'section' ? `section-${row.id}` : `item-${row.item.id}`
}

export const ShareList = memo(function ShareList({
  rows,
  onOpenItem,
  onOpenFolder,
  topInset = 0,
  bottomInset = 0,
  onScrollOffsetChange,
  scrollViewRef,
  header,
}: {
  rows: ShareRow[]
  onOpenItem: (item: ShareItem, event?: PipPressEvent) => void
  onOpenFolder: (item: ShareItem, event?: PipPressEvent) => void
  topInset?: number
  bottomInset?: number
  onScrollOffsetChange?: (offset: number) => void
  scrollViewRef?: RefObject<VirtualListHandle | null>
  header?: ReactElement
}) {
  const renderRow = useCallback((row: ShareRow) =>
    row.kind === 'section' ? (
      <SectionHeader label={row.label} />
    ) : (
      <ShareItemRow item={row.item} onOpenItem={onOpenItem} onOpenFolder={onOpenFolder} />
    ), [onOpenFolder, onOpenItem])

  return (
    <div {...shareListBox}>
      <UI.VirtualList
        data-testid="share-list"
        ref={scrollViewRef}
        items={rows}
        itemKey={shareRowKey}
        estimatedRowHeight={60}
        showsScrollIndicator={false}
        onScrollOffsetChange={onScrollOffsetChange}
        contentStyle={{ paddingTop: topInset, paddingBottom: bottomInset }}
        empty={
          <div {...shareListColumn}>
            <span {...shareListText}>
              Nothing to share
            </span>
            <span {...shareListText2}>
              {'Agents share URLs, files, and folders with "tm share".\nWorkspace files appear automatically.'}
            </span>
          </div>
        }
        renderItem={renderRow}
        header={header}
      />
    </div>
  )
})

const SectionHeader = memo(function SectionHeader({ label }: { label: string }) {
  return (
    <div {...sectionHeaderRow}>
      <span {...sectionHeaderText}>
        {label}
      </span>
    </div>
  )
})

const ShareItemRow = memo(function ShareItemRow({
  item,
  onOpenItem,
  onOpenFolder,
}: {
  item: ShareItem
  onOpenItem: (item: ShareItem, event?: PipPressEvent) => void
  onOpenFolder: (item: ShareItem, event?: PipPressEvent) => void
}) {
  const handlePress = useCallback((event?: PipPressEvent) => {
    if (item.kind === 'folder') {
      onOpenFolder(item, event)
    } else {
      onOpenItem(item, event)
    }
  }, [item, onOpenFolder, onOpenItem])

  return <ShareRowView item={item} onPress={handlePress} />
})

const ShareRowView = memo(function ShareRowView({
  item,
  onPress,
}: {
  item: ShareItem
  onPress: (event?: PipPressEvent) => void
}) {
  const Icon = rowIcon(item)
  const drillable = isDrillable(item)
  const subtitle = item.subtitle ?? (item.kind === 'url' ? item.url : undefined)
  return (
    <UI.Button
      {...shareRowViewRow}
      onClick={onPress}
      aria-label={`Open ${item.title}`}
    >
      <div {...shareRowViewBox}>
        <Icon size={19} color="color11" />
      </div>
      <div {...shareRowViewColumn}>
        <span {...shareRowViewText}>
          {item.title}
        </span>
        {subtitle ? (
          <span {...shareRowViewText2}>
            {subtitle}
          </span>
        ) : null}
      </div>
      {drillable ? <CaretRightIcon size={16} color="color9" /> : null}
    </UI.Button>
  )
})
