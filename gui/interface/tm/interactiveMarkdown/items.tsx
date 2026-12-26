'use client'

import { nowMs } from '~/features/tm/now'
import { One, style, systemColor, useRouter } from 'one'
import {
  Children,
  createContext,
  Fragment,
  isValidElement,
  memo,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type MouseEvent,
  type ReactNode,
} from 'react'
import { useSession } from '~/features/session/useSession'
import { useSharesByIds } from '~/features/share/useShare'
import { useTask } from '~/features/tasks/useTasks'
import { loadConnectionProfile } from '~/features/tm/connectionProfile'
import { fleetMachineNamed } from '~/features/tm/fleetEndpoints'
import { useOptionalTeamMachineConnectionValue, useTeamMachineOverviewRowData } from '~/features/tm/store'
import { getFixtureShareViewUrl } from '~/features/tm/storeConfig'
import type { ShareItem } from '~/features/tm/types'
import { Check, ChevronRight } from '~/interface/icons/lucide'
import { column, row, singleLine, textSize } from '~/interface/layout'
import { MetaSeparator } from '../MetaSeparator'
import { MediaGallery } from '~/interface/tm/gallery/MediaGallery'
import { MachineMetricsLine } from '~/interface/tm/mobile/MachineStatusIndicators'
import { buildOverview, machineCpuIdle } from '~/interface/tm/overviewModel'
import { SessionRowMeta } from '~/interface/tm/SessionRowMeta'
import { shareFileViewUrl } from '~/interface/tm/shareUrls'
import { shareIsImage } from '~/interface/tm/shareMedia'
import { useShareFileResource } from '~/interface/tm/shareFileResource'
import { priorityLabel, statusLabel } from '~/features/tasks/taskView'
import { useContainerLayout, usePickerOption } from './ShareFormContext'
import type { ShareItemSize } from './types'

const itemListRow = style(row, {
  alignItems: 'center',
  gap: 10,
  paddingTop: 10,
  paddingBottom: 10,
  width: '100%',
  opacity: { default: 1, active: 0.55 },
})

const itemCompactRow = style(itemListRow, {
  paddingTop: 7,
  paddingBottom: 7,
  gap: 8,
})

const itemGridTile = style(column, {
  gap: 6,
  paddingTop: 10,
  paddingBottom: 10,
  paddingLeft: 12,
  paddingRight: 10,
  borderRadius: 10,
  backgroundColor: 'var(--color2)',
  width: '100%',
  height: '100%',
  opacity: { default: 1, active: 0.7 },
})

const itemBody = style(column, {
  flex: 1,
  minWidth: 0,
  gap: 2,
})

const itemTopRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 8,
})

const itemTitle = style(textSize[3], {
  fontSize: 15,
  lineHeight: '20px',
  fontWeight: '500',
  color: 'var(--color12)',
  flex: 1,
  minWidth: 0,
})

const itemTitleInline = style(textSize[3], singleLine, {
  fontSize: 15,
  lineHeight: '20px',
  fontWeight: '500',
  color: 'var(--color12)',
  flexShrink: 1,
  minWidth: 0,
})

const headerLeftRow = style(row, {
  alignItems: 'center',
  gap: 6,
  flex: 1,
  minWidth: 0,
})

const itemSubtitle = style(textSize[2], {
  fontSize: 13,
  lineHeight: '17px',
  color: 'var(--color10)',
})

const itemMetaLine = style(row, {
  alignItems: 'center',
  gap: 5,
  flexWrap: 'wrap',
})

const itemMuted = style(textSize[1], {
  fontSize: 12,
  lineHeight: '16px',
  color: 'var(--color9)',
})

const checkCircle = style(row, {
  width: 20,
  height: 20,
  borderRadius: 10,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
  borderWidth: 1.5,
  borderStyle: 'solid',
})

const inspectButton = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  width: 24,
  height: 24,
  flexShrink: 0,
})

const statusDot = style(column, {
  width: 7,
  height: 7,
  borderRadius: 4,
  flexShrink: 0,
})

const galleryWrap = style(column, {
  gap: 8,
  width: '100%',
  marginTop: 6,
  marginBottom: 8,
})

const galleryStrip = style(row, {
  gap: 8,
  flexWrap: 'wrap',
  width: '100%',
})

const imageTileWrap = style(column, {
  borderRadius: 10,
  overflow: 'hidden',
  backgroundColor: 'var(--color2)',
  gap: 4,
})

const imageCaption = style(textSize[1], singleLine, {
  fontSize: 12,
  lineHeight: '16px',
  color: 'var(--color10)',
  paddingLeft: 8,
  paddingRight: 8,
  paddingBottom: 6,
})

function parseBoolProp(value: boolean | string | undefined): boolean {
  if (typeof value === 'boolean') return value
  if (typeof value === 'string') return value === 'true' || value === 'yes' || value === '1'
  return false
}

function formatAgeText(createdAtMs?: number | null): string | undefined {
  if (!createdAtMs || !Number.isFinite(createdAtMs)) return undefined
  const ageMs = Math.max(0, nowMs() - createdAtMs)
  const dayMs = 86_400_000
  if (ageMs < dayMs) return 'Today'
  const days = Math.floor(ageMs / dayMs)
  if (days < 30) return `${days}d`
  const months = Math.floor(days / 30)
  return `${months}mo`
}

function priorityAccent(priority?: number | null): { text: string; color?: string } | null {
  switch (priority) {
    case 4:
      return { text: 'Urgent', color: systemColor.systemRed }
    case 3:
      return { text: 'High', color: systemColor.systemOrange }
    case 2:
      return { text: 'Medium' }
    case 1:
      return { text: 'Low' }
    default: {
      const label = priorityLabel(priority)
      return label ? { text: label } : null
    }
  }
}

function firstLine(text?: string | null): string {
  if (!text) return ''
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim().replace(/^#+\s*/, '')
    if (trimmed) return trimmed
  }
  return ''
}

function useItemSelection({
  value,
  label,
  sizeProp,
  selectable = true,
}: {
  value: string
  label: string
  sizeProp?: ShareItemSize
  selectable?: boolean
}) {
  const picker = usePickerOption(value, label, selectable)
  const layout = useContainerLayout()

  const selected = picker ? picker.isSelected(value) : false
  const size: ShareItemSize = sizeProp ?? picker?.size ?? layout?.size ?? 'card'
  const inGrid = picker?.inGrid ?? layout?.inGrid ?? false
  const inPicker = picker !== null
  const isSingle = picker?.kind === 'single'
  const readOnly = picker?.readOnly ?? false

  const toggle = useCallback(() => {
    if (picker && !readOnly) picker.select(value)
  }, [picker, readOnly, value])

  return { inPicker, inGrid, isSingle, selected, size, readOnly, toggle }
}

function SelectionCheck({ selected }: { selected: boolean }) {
  return (
    <div
      {...checkCircle}
      style={{
        backgroundColor: selected ? systemColor.systemBlue : 'transparent',
        borderColor: selected ? systemColor.systemBlue : 'var(--color6)',
      }}
    >
      {selected ? <Check size={12} color="#ffffff" strokeWidth={3} /> : null}
    </div>
  )
}

function InspectChevron({
  label,
  onInspect,
}: {
  label: string
  onInspect: () => void
}) {
  const handleClick = useCallback(
    (event: MouseEvent) => {
      event.stopPropagation()
      onInspect()
    },
    [onInspect],
  )
  return (
    <div
      {...inspectButton}
      role="button"
      aria-label={label}
      onClick={handleClick}
    >
      <ChevronRight size={15} color="var(--color8)" />
    </div>
  )
}

export const Task = memo(function Task({
  id,
  size: sizeProp,
  value: valueProp,
  reason,
  filedBy,
  lane,
}: {
  id: string
  size?: ShareItemSize
  value?: string
  reason?: string
  filedBy?: string
  lane?: string
}) {
  const router = useRouter()
  const { task } = useTask(id)
  const itemValue = valueProp ?? id
  const title = task?.title?.trim() || id
  const { inPicker, inGrid, isSingle, selected, size, readOnly, toggle } = useItemSelection({
    value: itemValue,
    label: title,
    sizeProp,
  })

  const openTask = useCallback(() => {
    router.push({ pathname: '/task/[id]', params: { id, inspectShare: '1' } })
  }, [id, router])

  const priority = priorityAccent(task?.priority)
  const age = formatAgeText(task?.created_at)
  const taskLane =
    lane ??
    task?.labels
      ?.find((entry) => entry.startsWith('lane:'))
      ?.slice('lane:'.length)
  const summary = reason?.trim() || firstLine(task?.body) || ''
  const author =
    filedBy?.trim() ||
    (task?.extra && typeof task.extra === 'object' && 'filed_by' in task.extra
      ? String((task.extra as Record<string, unknown>).filed_by ?? '')
      : '') ||
    task?.claimed_by ||
    ''

  const metaParts = [
    task?.status ? statusLabel(task.status) : undefined,
    age,
    taskLane,
    author ? `by ${author}` : undefined,
  ].filter(Boolean)

  const content = (
    <div {...itemBody}>
      <div {...itemTopRow}>
        <span {...itemTitle} style={{ fontWeight: inPicker && selected ? '600' : '500' }}>
          {title}
        </span>
        {inPicker && isSingle && selected ? (
          <Check size={15} color={systemColor.systemBlue} strokeWidth={2.5} />
        ) : null}
        <InspectChevron label={`Inspect task ${title}`} onInspect={openTask} />
      </div>
      {priority || metaParts.length > 0 ? (
        <div {...itemMetaLine}>
          {priority ? (
            <span {...itemMuted} style={priority.color ? { color: priority.color, fontWeight: '600' } : undefined}>
              {priority.text}
            </span>
          ) : null}
          {metaParts.map((part, index) => (
            <Fragment key={index}>
              {priority || index > 0 ? <MetaSeparator /> : null}
              <span {...itemMuted}>{part}</span>
            </Fragment>
          ))}
        </div>
      ) : null}
      {size !== 'compact' && summary ? (
        <span {...itemSubtitle}>{summary}</span>
      ) : null}
    </div>
  )

  if (inGrid) {
    return (
      <div
        {...itemGridTile}
        role="button"
        aria-pressed={inPicker ? selected : undefined}
        data-testid={`share-task:${id}`}
        onClick={inPicker ? toggle : openTask}
        style={{
          outline: inPicker && selected ? `1.5px solid ${systemColor.systemBlue}` : undefined,
          opacity: inPicker && readOnly && !selected ? 0.45 : 1,
        }}
      >
        {content}
      </div>
    )
  }

  return (
    <div
      {...(size === 'compact' ? itemCompactRow : itemListRow)}
      role="button"
      aria-pressed={inPicker ? selected : undefined}
      data-testid={`share-task:${id}`}
      onClick={inPicker ? toggle : openTask}
      style={{ opacity: inPicker && readOnly && !selected ? 0.45 : 1 }}
    >
      {inPicker && !isSingle ? <SelectionCheck selected={selected} /> : null}
      {content}
    </div>
  )
})

export const Session = memo(function Session({
  id,
  size: sizeProp,
  value: valueProp,
  note,
}: {
  id: string
  size?: ShareItemSize
  value?: string
  note?: string
}) {
  const router = useRouter()
  const { session } = useSession(id)
  const overviewRows = useTeamMachineOverviewRowData()

  const card = useMemo(
    () =>
      session
        ? buildOverview(
            [session],
            overviewRows.projectRows,
            overviewRows.worktreeRows,
            overviewRows.machineRows,
            'created',
            [],
            {},
            'all',
          )[0]
        : undefined,
    [overviewRows.machineRows, overviewRows.projectRows, overviewRows.worktreeRows, session],
  )

  const itemValue = valueProp ?? id
  const title = session?.slug || session?.title || card?.title || id
  const { inPicker, inGrid, isSingle, selected, size, readOnly, toggle } = useItemSelection({
    value: itemValue,
    label: title,
    sizeProp,
  })

  const openSession = useCallback(() => {
    router.push({ pathname: '/session/[id]', params: { id, inspectShare: '1' } })
  }, [id, router])

  const summary =
    note?.trim() ||
    session?.latest_summary_headline ||
    session?.last_action ||
    ''

  const content = (
    <div {...itemBody}>
      <div {...itemTopRow}>
        <span {...itemTitle} style={{ fontWeight: inPicker && selected ? '600' : '500' }}>
          {title}
        </span>
        {card ? <SessionRowMeta card={card} /> : null}
        {inPicker && isSingle && selected ? (
          <Check size={15} color={systemColor.systemBlue} strokeWidth={2.5} />
        ) : null}
        <InspectChevron label={`Inspect session ${title}`} onInspect={openSession} />
      </div>
      {size !== 'compact' && summary ? (
        <span {...itemSubtitle}>{summary}</span>
      ) : null}
    </div>
  )

  if (inGrid) {
    return (
      <div
        {...itemGridTile}
        role="button"
        aria-pressed={inPicker ? selected : undefined}
        data-testid={`share-session:${id}`}
        onClick={inPicker ? toggle : openSession}
        style={{
          outline: inPicker && selected ? `1.5px solid ${systemColor.systemBlue}` : undefined,
          opacity: inPicker && readOnly && !selected ? 0.45 : 1,
        }}
      >
        {content}
      </div>
    )
  }

  return (
    <div
      {...(size === 'compact' ? itemCompactRow : itemListRow)}
      role="button"
      aria-pressed={inPicker ? selected : undefined}
      data-testid={`share-session:${id}`}
      onClick={inPicker ? toggle : openSession}
      style={{ opacity: inPicker && readOnly && !selected ? 0.45 : 1 }}
    >
      {inPicker && !isSingle ? <SelectionCheck selected={selected} /> : null}
      {content}
    </div>
  )
})

export const Machine = memo(function Machine({
  id,
  size: sizeProp,
  value: valueProp,
  note,
}: {
  id: string
  size?: ShareItemSize
  value?: string
  note?: string
}) {
  const router = useRouter()
  const { machineRows: machines } = useTeamMachineOverviewRowData()
  const machine = useMemo(() => {
    const shown = machines.find((row) => row.machine_id === id || row.label === id)
    if (shown) return shown
    const named = fleetMachineNamed(loadConnectionProfile()?.fleetEndpoints, id)
    return named && machines.find((row) => row.machine_id === named.machine_id)
  }, [id, machines])
  const itemValue = valueProp ?? id
  const label = machine?.label || id
  const { inPicker, inGrid, isSingle, selected, size, readOnly, toggle } = useItemSelection({
    value: itemValue,
    label,
    sizeProp,
  })

  const openMachine = useCallback(() => {
    router.push({ pathname: '/machine/[id]', params: { id: machine?.machine_id ?? id, inspectShare: '1' } })
  }, [id, machine?.machine_id, router])

  const online = machine?.online ?? false
  const liveCount = machine?.live_sessions ?? 0

  const content = (
    <div {...itemBody}>
      <div {...itemTopRow}>
        <div {...headerLeftRow}>
          <div
            {...statusDot}
            style={{ backgroundColor: online ? systemColor.systemGreen : 'var(--color7)' }}
          />
          <span {...itemTitleInline} style={{ fontWeight: inPicker && selected ? '600' : '500' }}>
            {label}
          </span>
          <span {...itemMuted}>{online ? `${liveCount} live` : 'offline'}</span>
        </div>
        {inPicker && isSingle && selected ? (
          <Check size={15} color={systemColor.systemBlue} strokeWidth={2.5} />
        ) : null}
        <InspectChevron label={`Inspect machine ${label}`} onInspect={openMachine} />
      </div>
      {machine ? (
        <MachineMetricsLine
          cpuIdlePercent={machineCpuIdle(machine)}
          batteryPercent={machine.battery_percent}
          memoryAvailableBytes={machine.memory_available_bytes}
          diskFreeBytes={machine.disk_free_bytes}
          fontSize={11}
        />
      ) : null}
      {size !== 'compact' && note ? <span {...itemSubtitle}>{note}</span> : null}
    </div>
  )

  if (inGrid) {
    return (
      <div
        {...itemGridTile}
        role="button"
        aria-pressed={inPicker ? selected : undefined}
        data-testid={`share-machine:${id}`}
        onClick={inPicker ? toggle : openMachine}
        style={{
          outline: inPicker && selected ? `1.5px solid ${systemColor.systemBlue}` : undefined,
          opacity: inPicker && readOnly && !selected ? 0.45 : 1,
        }}
      >
        {content}
      </div>
    )
  }

  return (
    <div
      {...(size === 'compact' ? itemCompactRow : itemListRow)}
      role="button"
      aria-pressed={inPicker ? selected : undefined}
      data-testid={`share-machine:${id}`}
      onClick={inPicker ? toggle : openMachine}
      style={{ opacity: inPicker && readOnly && !selected ? 0.45 : 1 }}
    >
      {inPicker && !isSingle ? <SelectionCheck selected={selected} /> : null}
      {content}
    </div>
  )
})

type GalleryEntry = {
  readonly id: string
  readonly url: string
  readonly caption?: string
}

type ImageGalleryContextValue = {
  readonly size: ShareItemSize
  readonly items: readonly GalleryEntry[]
  registerImage: (entry: GalleryEntry) => void
}

const ImageGalleryContext = createContext<ImageGalleryContextValue | null>(null)

function collectImageIds(children: ReactNode, ids: Set<string>) {
  Children.forEach(children, (child) => {
    if (!isValidElement<{ shareId?: string; children?: ReactNode }>(child)) return
    if (typeof child.props.shareId === 'string') ids.add(child.props.shareId)
    else collectImageIds(child.props.children, ids)
  })
}

const SHOWCASE_IMAGE_IDS = new Set([
  'showcase-latency',
  'showcase-frames',
  'showcase-fleet',
  'showcase-memory',
])
const registeredShowcaseUrls = new Map<string, string>()

export function registerShowcaseImageUrls(entries: readonly { id: string; url: string }[]) {
  for (const entry of entries) registeredShowcaseUrls.set(entry.id, entry.url)
}

function staticImageUrl(shareId: string): string | undefined {
  if (SHOWCASE_IMAGE_IDS.has(shareId)) {
    return One.platform === 'web'
      ? `/showcase-media/${shareId}.png`
      : registeredShowcaseUrls.get(shareId)
  }
  const fixture = getFixtureShareViewUrl(shareId)
  if (fixture) return fixture
  if (
    shareId.startsWith('http://') ||
    shareId.startsWith('https://') ||
    shareId.startsWith('data:') ||
    shareId.startsWith('file:')
  ) {
    return shareId
  }
}

export function ImageGallery({
  size: sizeProp,
  value: valueProp,
  label,
  children,
}: {
  size?: ShareItemSize
  value?: string
  label?: string
  children?: ReactNode
}) {
  const [loadedImages, setLoadedImages] = useState<ReadonlyMap<string, GalleryEntry>>(() => new Map())
  const imageOrder = useMemo(() => {
    const ids = new Set<string>()
    collectImageIds(children, ids)
    return ids
  }, [children])
  const entries = useMemo(() => {
    const ordered: GalleryEntry[] = []
    for (const id of imageOrder) {
      const entry = loadedImages.get(id)
      if (entry) ordered.push(entry)
    }
    return ordered
  }, [imageOrder, loadedImages])
  const itemValue = valueProp ?? label ?? 'gallery'
  const { inPicker, selected, size, readOnly, toggle } = useItemSelection({
    value: itemValue,
    label: label ?? 'Image gallery',
    sizeProp,
  })

  const registerImage = useCallback((entry: GalleryEntry) => {
    setLoadedImages((prev) => {
      const current = prev.get(entry.id)
      if (current?.url === entry.url && current.caption === entry.caption) return prev
      return new Map(prev).set(entry.id, entry)
    })
  }, [])

  const contextValue = useMemo<ImageGalleryContextValue>(
    () => ({ size, items: entries, registerImage }),
    [entries, registerImage, size],
  )

  const urls = useMemo(() => entries.map((item) => item.url), [entries])
  const ids = useMemo(() => entries.map((item) => item.id), [entries])
  const names = useMemo(() => entries.map((item) => item.caption ?? item.id), [entries])

  const content = (
    <div
      {...galleryWrap}
      data-testid={`share-image-gallery:${itemValue}`}
      style={{ opacity: inPicker && readOnly && !selected ? 0.45 : 1 }}
    >
      {label || inPicker ? (
        <div
          {...itemTopRow}
          role={inPicker ? 'button' : undefined}
          aria-pressed={inPicker ? selected : undefined}
          aria-disabled={inPicker ? readOnly : undefined}
          onClick={inPicker ? toggle : undefined}
        >
          <div {...headerLeftRow}>
            {inPicker ? <SelectionCheck selected={selected} /> : null}
            {label ? <span {...itemTitleInline}>{label}</span> : null}
          </div>
          {entries.length > 0 ? (
            <span {...itemMuted}>{`${entries.length} image${entries.length === 1 ? '' : 's'}`}</span>
          ) : null}
        </div>
      ) : null}
      <div {...galleryStrip}>{children}</div>
    </div>
  )

  return (
    <ImageGalleryContext.Provider value={contextValue}>
      <MediaGallery urls={urls} ids={ids} names={names}>
        {content}
      </MediaGallery>
    </ImageGalleryContext.Provider>
  )
}

type ImageProps = {
  shareId: string
  caption?: string
  value?: string
  size?: ShareItemSize
}

// native showcase assets stay out of the cold-start bundle; the first one a
// chat shows loads them.
function useStaticImageUrl(shareId: string) {
  const pending = One.platform !== 'web' && SHOWCASE_IMAGE_IDS.has(shareId) && !registeredShowcaseUrls.has(shareId)
  const [, setLoaded] = useState(false)
  useEffect(() => {
    if (!pending) return
    let active = true
    void import('../showcaseMedia').then(() => {
      if (active) setLoaded(true)
    })
    return () => {
      active = false
    }
  }, [pending])
  return staticImageUrl(shareId)
}

export function Image(props: ImageProps) {
  const url = useStaticImageUrl(props.shareId)
  return url ? <ImageTile {...props} url={url} /> : <SharedImage {...props} />
}

function SharedImage(props: ImageProps) {
  const ids = useMemo(() => [props.shareId], [props.shareId])
  const { items } = useSharesByIds(ids)
  const item = items[0]
  return item && shareIsImage(item) ? <SharedImageResource {...props} item={item} /> : <ImageTile {...props} />
}

function SharedImageResource({ item, ...props }: ImageProps & { item: ShareItem }) {
  const connection = useOptionalTeamMachineConnectionValue()
  const viewUrl = connection ? shareFileViewUrl(connection, item) : undefined
  const { uri } = useShareFileResource({ item, viewUrl })
  return <ImageTile {...props} url={uri} />
}

function ImageTile({
  shareId,
  caption,
  value: valueProp,
  size: sizeProp,
  url,
}: ImageProps & { url?: string }) {
  const gallery = useContext(ImageGalleryContext)
  const registerImage = gallery?.registerImage

  const itemValue = valueProp ?? shareId
  const { inPicker: directInPicker, selected, size, readOnly, toggle } = useItemSelection({
    value: itemValue,
    label: caption ?? shareId,
    sizeProp: sizeProp ?? gallery?.size,
    selectable: gallery === null,
  })
  useEffect(() => {
    // the block owns its images; the viewer may remount its thumbnails when the first URL registers.
    if (url) registerImage?.({ id: shareId, url, caption })
  }, [caption, registerImage, shareId, url])

  const galleryIndex = gallery ? gallery.items.findIndex((item) => item.id === shareId) : -1
  const tileHeight = size === 'compact' ? 88 : size === 'list' ? 124 : 152
  const tileWidth = size === 'compact' ? 126 : size === 'list' ? 186 : 228
  const picture = url ? (
    <img
      src={url}
      alt={caption ?? shareId}
      style={{
        display: 'block',
        width: '100%',
        height: tileHeight,
        objectFit: 'cover',
      }}
    />
  ) : (
    <div
      style={{
        height: tileHeight,
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        backgroundColor: 'var(--color3)',
      }}
    >
      <span {...itemMuted}>{shareId}</span>
    </div>
  )

  return (
    <div
      {...imageTileWrap}
      data-testid={`share-image:${shareId}`}
      role={directInPicker ? 'button' : undefined}
      aria-pressed={directInPicker ? selected : undefined}
      aria-disabled={directInPicker ? readOnly : undefined}
      onClick={directInPicker ? toggle : undefined}
      style={{
        width: directInPicker ? '100%' : tileWidth,
        outline: directInPicker && selected ? `1.5px solid ${systemColor.systemBlue}` : undefined,
        opacity: directInPicker && readOnly && !selected ? 0.45 : 1,
      }}
    >
      {gallery && galleryIndex >= 0 && url ? (
        <MediaGallery.Image
          index={galleryIndex}
          url={url}
          style={{ width: '100%', height: tileHeight }}
        >
          {picture}
        </MediaGallery.Image>
      ) : !gallery && !directInPicker && url ? (
        <MediaGallery urls={[url]} ids={[shareId]} names={[caption ?? shareId]}>
          <MediaGallery.Image
            index={0}
            url={url}
            style={{ width: '100%', height: tileHeight }}
          >
            {picture}
          </MediaGallery.Image>
        </MediaGallery>
      ) : (
        picture
      )}
      {caption || directInPicker ? (
        <div {...row} style={{ alignItems: 'center', gap: 6, paddingLeft: 8, paddingRight: 8, paddingBottom: 6 }}>
          {directInPicker ? <SelectionCheck selected={selected} /> : null}
          {caption ? <span {...imageCaption}>{caption}</span> : null}
        </div>
      ) : null}
    </div>
  )
}
