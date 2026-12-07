import { GitCommitHorizontal, Clipboard } from '~/interface/icons/lucide'
import { memo, useCallback, useMemo, type RefObject } from 'react'
import type { PipPressEvent } from '../floatingPipStack'
import { FileTextIcon } from '~/interface/icons/phosphor/FileTextIcon'
import { FolderOpenIcon } from '~/interface/icons/phosphor/FolderOpenIcon'
import { GlobeIcon } from '~/interface/icons/phosphor/GlobeIcon'
import { ImageSquareIcon } from '~/interface/icons/phosphor/ImageSquareIcon'
import { CaretRightIcon } from '~/interface/icons/phosphor/CaretRightIcon'
import type {
  MobileOverviewCardGlyph,
  MobileOverviewCardItem,
  MobileOverviewListItem,
} from './mobileOverviewTypes'
import { One, type Value, type VirtualListHandle, style } from 'one'
import * as UI from 'one/ui'
import { Android } from 'one/android'
import { column, fill, lines, row, singleLine, textSize } from '~/interface/layout'
import { IS_ANDROID } from '~/features/tm/platform'

const cardStatusDot = style(column, { width: 8, height: 8, borderRadius: 999, flexShrink: 0 })

const emptyColumn = style(column, {
  minHeight: 300,
  alignItems: 'center',
  justifyContent: 'center',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  gap: 'var(--c-space-2)',
})

type AndroidSymbol = Parameters<typeof Android.Icon>[0]['name']

const EMPTY_SHAPE = 112
const emptyShape = style(column, { width: EMPTY_SHAPE, height: EMPTY_SHAPE, alignItems: 'center', justifyContent: 'center', marginBottom: 'var(--c-space-3)' })
const EMPTY_ICON = { width: 48, height: 48 }
const emptyShapeFill = { position: 'absolute', width: EMPTY_SHAPE, height: EMPTY_SHAPE } as const

// material expressive's cookie in the tonal container, the symbol on it
function EmptyShape({ symbol }: { symbol: AndroidSymbol }) {
  const color = Android.Color.dynamic
  return (
    <div {...emptyShape}>
      <Android.Shape.Star style={emptyShapeFill} verticesCount={9} radius={1} innerRadius={0.82} cornerRounding={0.08} color={color.primaryContainer} />
      <Android.Surface style={EMPTY_ICON} color="transparent" contentColor={color.onPrimaryContainer}>
        <Android.Icon name={symbol} size={48} />
      </Android.Surface>
    </div>
  )
}

const emptyText = style(textSize[5], { fontWeight: '800', color: 'var(--color11)' })

const emptyDescription = style(textSize[3], { color: 'var(--color9)', textAlign: 'center' })

const mobileOverviewListBox = style(column, fill, { backgroundColor: 'var(--color1)' })

const mobileOverviewCardRowBase = style(row, {
  width: '100%',
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  minHeight: 92,
  marginBottom: 'var(--c-space-2)',
  padding: 'var(--c-space-3) var(--c-space-3-5)',
  borderRadius: 'var(--c-radius-8)',
})
const mobileOverviewCardRow = style(mobileOverviewCardRowBase, {
  backgroundColor: { active: 'var(--color3)' },
  opacity: { active: '0.88' },
})

const mobileOverviewCardBox = style(column, {
  width: 38,
  height: 38,
  borderRadius: 'var(--c-radius-6)',
  alignItems: 'center',
  justifyContent: 'center',
})

const mobileOverviewCardColumn = style(column, fill, { minWidth: 0, gap: 'var(--c-space-1)' })

const overviewCardDetailsRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  minWidth: 0,
})

const mobileOverviewCardText = style(textSize[5], fill, singleLine, { fontWeight: '800', color: 'var(--color12)' })

const overviewCardBadge = style(textSize[2], singleLine, {
  fontWeight: '700',
  color: 'var(--color10)',
  flexShrink: 0,
})

const overviewCardSubtitle = style(textSize[2], fill, singleLine, { color: 'var(--color9)' })

const overviewCardSummary = style(textSize[3], lines[2], { color: 'var(--color11)' })

const overviewCardSpacer = style(column, fill)

const overviewCardDetail = style(textSize[2], singleLine, { color: 'var(--color9)', fontWeight: '600', flexShrink: 0 })

const mobileOverviewSectionRow = style(row, {
  alignItems: 'center',
  paddingLeft: 'var(--c-space-1)',
  paddingRight: 'var(--c-space-1)',
  paddingTop: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-2)',
})

const mobileOverviewSectionText = style(textSize[1], {
  fontWeight: '800',
  color: 'var(--color9)',
  textTransform: 'uppercase',
  letterSpacing: 0.5,
})

export const MobileOverviewList = memo(function MobileOverviewList({
  items,
  topInset,
  bottomInset,
  emptyTitle,
  emptyBody,
  emptySymbol,
  onOpenItem,
  zoomIdPrefix,
  scrollOffset,
  scrollViewRef,
  testID,
}: {
  items: readonly MobileOverviewListItem[]
  topInset: number
  bottomInset: number
  emptyTitle: string
  emptyBody: string
  // android draws this material symbol on an expressive shape above the empty title
  emptySymbol?: AndroidSymbol
  onOpenItem: (id: string, event?: PipPressEvent) => void
  zoomIdPrefix?: string
  scrollOffset?: Value<number>
  scrollViewRef?: RefObject<VirtualListHandle | null>
  testID?: string
}) {
  const nativeTableSelection = One.platform === 'ios'
  const handleSelectItem = useCallback(
    (item: MobileOverviewListItem) => {
      if (item.type === 'card') onOpenItem(item.id)
    },
    [onOpenItem],
  )
  const renderItem = useCallback(
    (item: MobileOverviewListItem) =>
      item.type === 'section' ? (
        <MobileOverviewSection title={item.title} />
      ) : (
        <MobileOverviewCard
          id={item.id}
          title={item.title}
          subtitle={item.subtitle}
          summary={item.summary}
          detail={item.detail}
          badge={item.badge}
          glyph={item.glyph}
          statusColor={item.statusColor}
          accentTheme={item.accentTheme}
          accessibilityLabel={item.accessibilityLabel}
          zoomId={zoomIdPrefix ? `${zoomIdPrefix}:${item.id}` : undefined}
          onOpenItem={onOpenItem}
          listHandlesSelection={nativeTableSelection}
        />
      ),
    [nativeTableSelection, onOpenItem, zoomIdPrefix]
  )
  const contentContainerStyle = useMemo(
    () => ({ paddingTop: topInset, paddingBottom: bottomInset, paddingLeft: 12, paddingRight: 12 }),
    [bottomInset, topInset]
  )
  const empty = useMemo(
    () => (
      <div {...emptyColumn} data-testid={`${testID}:empty`}>
        {IS_ANDROID && emptySymbol ? <EmptyShape symbol={emptySymbol} /> : null}
        <span {...emptyText}>
          {emptyTitle}
        </span>
        <span {...emptyDescription}>
          {emptyBody}
        </span>
      </div>
    ),
    [emptyBody, emptySymbol, emptyTitle, testID]
  )

  return (
    <div {...mobileOverviewListBox}>
      <UI.VirtualList
        data-testid={testID}
        ref={scrollViewRef}
        items={items}
        itemKey={overviewItemKey}
        estimatedRowHeight={104}
        isItemSelectable={nativeTableSelection ? isOverviewCardItem : undefined}
        onSelectItem={nativeTableSelection ? handleSelectItem : undefined}
        showsScrollIndicator={false}
        contentStyle={contentContainerStyle}
        scrollOffset={scrollOffset}
        empty={empty}
        renderItem={renderItem}
      />
    </div>
  )
})

const MobileOverviewCard = memo(function MobileOverviewCard({
  id,
  title,
  subtitle,
  summary,
  detail,
  badge,
  glyph,
  statusColor = 'color8',
  accentTheme,
  accessibilityLabel,
  zoomId,
  onOpenItem,
  listHandlesSelection = false,
}: Omit<MobileOverviewCardItem, 'type'> & {
  zoomId?: string
  onOpenItem: (id: string, event?: PipPressEvent) => void
  listHandlesSelection?: boolean
}) {
  const handlePress = useCallback(
    (event?: PipPressEvent) => onOpenItem(id, event),
    [id, onOpenItem]
  )
  const cardBody = (
    <>
      <div
        {...mobileOverviewCardBox}
        data-theme={accentTheme ?? undefined}
        style={{ backgroundColor: accentTheme ? 'var(--color9)' : 'var(--color3)' }}
      >
        <OverviewGlyph glyph={glyph} color={accentTheme ? 'white' : 'color11'} />
      </div>
      <div {...mobileOverviewCardColumn}>
        <div {...overviewCardDetailsRow}>
          <div {...cardStatusDot} style={{ backgroundColor: `var(--${statusColor})` }} />
          <span {...mobileOverviewCardText}>
            {title}
          </span>
          {badge ? (
            <span {...overviewCardBadge}>
              {badge}
            </span>
          ) : null}
        </div>
        {summary ? (
          <span {...overviewCardSummary}>
            {summary}
          </span>
        ) : null}
        {subtitle || detail ? (
          <div {...overviewCardDetailsRow}>
            {subtitle ? (
              <span {...overviewCardSubtitle}>
                {subtitle}
              </span>
            ) : <div {...overviewCardSpacer} />}
            {detail ? (
              <span {...overviewCardDetail}>
                {detail}
              </span>
            ) : null}
          </div>
        ) : null}
      </div>
      <CaretRightIcon size={16} color="color8" />
    </>
  )
  const card = listHandlesSelection ? (
    <div
      {...mobileOverviewCardRowBase}
      data-testid={`mobile-overview-card:${id}`}
      aria-label={accessibilityLabel}
    >
      {cardBody}
    </div>
  ) : (
    <UI.Button
      {...mobileOverviewCardRow}
      data-testid={`mobile-overview-card:${id}`}
      onClick={handlePress}
      aria-label={accessibilityLabel}
    >
      {cardBody}
    </UI.Button>
  )
  return zoomId ? (
    <div style={{ display: 'grid', gridTemplateColumns: 'minmax(0, 1fr)' }}>
      <One.Zoom.Source id={zoomId}>{card}</One.Zoom.Source>
    </div>
  ) : card
})

const MobileOverviewSection = memo(function MobileOverviewSection({ title }: { title: string }) {
  return (
    <div {...mobileOverviewSectionRow}>
      <span {...mobileOverviewSectionText}>
        {title}
      </span>
    </div>
  )
})

function OverviewGlyph({ glyph, color }: { glyph: MobileOverviewCardGlyph; color: string }) {
  if (glyph === 'git') return <GitCommitHorizontal size={20} color={color as never} />
  if (glyph === 'task') return <Clipboard size={19} color={color as never} />
  if (glyph === 'folder') return <FolderOpenIcon size={20} color={color} />
  if (glyph === 'url' || glyph === 'session') return <GlobeIcon size={20} color={color} />
  if (glyph === 'image') return <ImageSquareIcon size={20} color={color} />
  return <FileTextIcon size={20} color={color} />
}

function isOverviewCardItem(item: MobileOverviewListItem) {
  return item.type === 'card'
}

function overviewItemKey(item: MobileOverviewListItem) {
  return `${item.type}:${item.id}`
}
