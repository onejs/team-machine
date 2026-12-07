import { style, systemColor, useRouter } from 'one'
import * as UI from 'one/ui'
import { memo, useCallback, useMemo, useState } from 'react'
import { setFeedPinned } from '~/features/tm/feed/pins'
import { useFeed } from '~/features/tm/feed/useFeed'
import type { FeedEntry } from '~/features/tm/feed/model'
import { Bookmark, X } from '~/interface/icons/lucide'
import { IS_MACOS } from '~/features/tm/platform'
import { Dialog } from '~/ui/Dialog'
import { column, fill, lines, row, singleLine, textSize } from '../layout'
import { feedEntryDisplayTitle } from './feedPip'
import { hairline, useShadowScheme } from './style'
import { workspaceFeedFilter } from './workspace/feedState'
import { sidebarHeaderButton } from './workspace/sidebarBandStyle'

const action = style(sidebarHeaderButton, {
  width: 30,
  minWidth: 30,
})

const popoverPopup = style(column, {
  boxSizing: 'border-box',
  width: 340,
  maxWidth: 'calc(100vw - 24px)',
  padding: 14,
  gap: 'var(--c-space-2-5)',
  borderRadius: IS_MACOS ? 0 : 12,
  backgroundColor: IS_MACOS ? 'transparent' : 'var(--color2)',
  borderWidth: IS_MACOS ? 0 : 1,
  borderStyle: 'solid',
  borderColor: 'var(--color5)',
  boxShadow: IS_MACOS ? 'none' : '0 10px 30px rgba(0, 0, 0, 0.24)',
  outlineStyle: 'none',
})

const header = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
})

const titleText = style(textSize[4], fill, { fontWeight: '600', color: IS_MACOS ? systemColor.label : 'var(--color12)' })
const countText = style(textSize[2], { color: IS_MACOS ? systemColor.secondaryLabel : 'var(--color10)' })
const emptyText = style(textSize[2], { color: IS_MACOS ? systemColor.secondaryLabel : 'var(--color9)', paddingBlock: 12 })

const list = style(column, {
  gap: 'var(--c-space-1-5)',
  maxHeight: 340,
  overflowY: 'auto',
})

const itemRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  padding: 'var(--c-space-2) var(--c-space-2-5)',
  borderRadius: 'var(--c-radius-4)',
  borderWidth: 1,
  borderStyle: 'solid',
  backgroundColor: IS_MACOS
    ? {
        default: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.08))',
        hover: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.14))',
      }
    : { default: 'var(--color2)', hover: 'var(--color3)' },
})

const itemText = style(column, fill, { gap: 2, minWidth: 0 })
const itemTitle = style(textSize[2], singleLine, {
  fontWeight: '600',
  color: IS_MACOS ? systemColor.label : 'var(--color12)',
})
const itemBody = style(textSize[2], lines[2], {
  color: IS_MACOS ? systemColor.secondaryLabel : 'var(--color10)',
})

const removeButton = style(column, {
  padding: 'var(--c-space-1)',
  borderRadius: 'var(--c-radius-3)',
  backgroundColor: { default: 'transparent', hover: 'var(--color4)' },
  flexShrink: 0,
})

function SavedPopoverBody({
  entries,
  onSelect,
}: {
  entries: readonly FeedEntry[]
  onSelect: (entry: FeedEntry) => void
}) {
  const scheme = useShadowScheme()
  if (entries.length === 0) {
    return <span {...emptyText}>No saved items yet.</span>
  }
  return (
    <div {...list}>
      {entries.map((entry) => {
        const title = feedEntryDisplayTitle(entry)
        return (
          <div
            key={entry.key}
            {...itemRow}
            role="button"
            data-tm-clickable
            data-testid={`saved-item-${entry.key}`}
            style={{ borderColor: hairline(scheme, 0.08) }}
            onClick={() => onSelect(entry)}
          >
            <div {...itemText}>
              <span {...itemTitle}>{title}</span>
              {entry.body ? <span {...itemBody}>{entry.body}</span> : null}
            </div>
            <UI.Button
              {...removeButton}
              aria-label={`Unsave ${title}`}
              onClick={(event) => {
                event.stopPropagation()
                setFeedPinned(entry.key, false)
              }}
            >
              <X size={13} color="color10" />
            </UI.Button>
          </div>
        )
      })}
    </div>
  )
}

export function useSavedPopover() {
  const [open, setOpen] = useState(false)
  const [anchor, setAnchor] = useState<HTMLElement | null>(null)
  const { entries } = useFeed()
  const router = useRouter()
  const saved = useMemo(() => entries.filter((entry) => entry.saved), [entries])
  const openEntry = useCallback(
    (entry: FeedEntry) => {
      setOpen(false)
      workspaceFeedFilter.set('saved')
      void router.push(`/feed/${encodeURIComponent(entry.key)}`, { scroll: false })
    },
    [router],
  )
  return {
    count: saved.length,
    open: useCallback(() => setOpen((current) => !current), []),
    close: useCallback(() => setOpen(false), []),
    setAnchor,
    popover: open ? (
      anchor ? (
        <UI.Popover.Root open={open} onOpenChange={setOpen} anchor={anchor}>
          <UI.Popover.Popup {...popoverPopup} side="bottom" align={IS_MACOS ? 'end' : 'start'} sideOffset={6} data-testid="saved-items-popover">
            <div {...header}>
              <UI.Popover.Title {...titleText}>Saved</UI.Popover.Title>
              {saved.length > 0 ? <span {...countText}>{saved.length}</span> : null}
            </div>
            <SavedPopoverBody entries={saved} onSelect={openEntry} />
          </UI.Popover.Popup>
        </UI.Popover.Root>
      ) : (
        <Dialog open={open} onOpenChange={setOpen} title="Saved" width={420}>
          <SavedPopoverBody entries={saved} onSelect={openEntry} />
        </Dialog>
      )
    ) : null,
  }
}

export const SavedAction = memo(function SavedAction() {
  const { count, open, setAnchor, popover } = useSavedPopover()
  return (
    <>
      <UI.Button
        ref={setAnchor}
        {...action}
        data-testid="saved-items-button"
        aria-label={count > 0 ? `Saved, ${count}` : 'Saved'}
        onClick={open}
      >
        <Bookmark size={15} color="color11" />
      </UI.Button>
      {popover}
    </>
  )
})
