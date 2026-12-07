import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactElement } from 'react'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import type { ShareItem } from '~/features/tm/types'
import { ShareFileViewer, ShareLoadingPlaceholder } from './ShareFileViewer'
import { ShareFolderGrid } from './ShareFolderGrid'
import { ShareList } from './ShareList'
import { ShareStageHeader } from './ShareStageHeader'
import { buildShareFolderRows } from './shareModel'
import { fetchShareFolderItems, peekShareFolderItems, shareFolderCacheKey } from './shareFolderItems'
import { resolveSharePipOptions } from './sharePip'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, fill, row, textSize } from '~/interface/layout'

const shareFolderBrowserColumn = style(column, fill)

const shareFolderBrowserColumn2 = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  paddingLeft: 'var(--c-space-5)',
  paddingRight: 'var(--c-space-5)',
  gap: 'var(--c-space-3)',
})

const shareFolderBrowserText = style(textSize[3], { color: 'var(--color9)', textAlign: 'center' })

const shareFolderBrowserRow = style(row, {
  padding: 'var(--c-space-2) var(--c-space-3)',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: { default: 'var(--color3)', active: 'var(--color4)' },
  opacity: { active: '0.85' },
})

const shareFolderBrowserText2 = style(textSize[3], { color: 'var(--accent10)', fontWeight: '700' })

const shareFolderBrowserColumn3 = style(column, fill, { alignItems: 'center', justifyContent: 'center' })

const shareFolderBrowserText3 = style(textSize[3], { color: 'var(--color9)' })

const NO_SITES: never[] = []

// A workspace folder, explorable in place: one level per press, back unwinds
// the stack, and a file inside opens in the same frame. Every listing goes
// through fetchShareFolderItems so the cloud and daemon routes stay in one
// place.
//
// No container here paints across the content rect; ShareList and each viewer
// paint their own surface.
export const ShareFolderBrowser = memo(function ShareFolderBrowser({
  root,
  onBack,
  onOpenChild,
  contentTopInset = 0,
  contentBottomInset = 0,
  bg,
  lead,
}: {
  root: ShareItem
  // shown at the top of the root listing, scrolling with it
  lead?: ReactElement
  onBack?: () => void
  onOpenChild?: (item: ShareItem) => void
  contentTopInset?: number
  contentBottomInset?: number
  bg?: 'color1' | 'transparent'
}) {
  const connection = useTeamMachineConnectionValue()
  const rootKey = shareFolderCacheKey(root)
  const [stack, setStack] = useState<ShareItem[]>([root])
  const [file, setFile] = useState<ShareItem | null>(null)
  const [retryCount, setRetryCount] = useState(0)
  const [state, setState] = useState<{ items: ShareItem[]; loading: boolean; error?: string }>(() => {
    const cached = peekShareFolderItems(root)
    return cached ? { items: cached, loading: false } : { items: [], loading: true }
  })
  const folder = stack[stack.length - 1]
  const folderKey = shareFolderCacheKey(folder)
  const connectionKey = `${connection.url ?? ''}|${connection.token ?? ''}`
  const connectionRef = useRef(connection)
  connectionRef.current = connection
  const rootRef = useRef(root)
  rootRef.current = root
  const folderRef = useRef(folder)
  folderRef.current = folder

  const retry = useCallback(() => {
    setRetryCount((c) => c + 1)
  }, [])

  const prevRootKeyRef = useRef(rootKey)
  useEffect(() => {
    if (prevRootKeyRef.current === rootKey) return
    prevRootKeyRef.current = rootKey
    setStack([rootRef.current])
    setFile(null)
  }, [rootKey])

  useEffect(() => {
    let active = true
    const currentFolder = folderRef.current
    const cached = peekShareFolderItems(currentFolder)
    if (cached) {
      setState((prev) => (prev.items === cached && !prev.loading && !prev.error ? prev : { items: cached, loading: false }))
    } else {
      setState({ items: [], loading: true })
    }
    fetchShareFolderItems({ connection: connectionRef.current, folder: currentFolder })
      .then((items) => {
        if (!active) return
        setState((prev) => {
          if (
            !prev.loading &&
            !prev.error &&
            prev.items.length === items.length &&
            prev.items.every((item, i) => item.id === items[i]?.id && item.title === items[i]?.title)
          ) {
            return prev
          }
          return { items, loading: false }
        })
      })
      .catch((error: unknown) => {
        if (!active) return
        const detail = error instanceof Error ? error.message.trim() : ''
        setState((prev) =>
          prev.items.length > 0
            ? prev
            : {
                items: [],
                loading: false,
                error: detail ? `Couldn’t read this folder: ${detail}` : 'Couldn’t read this folder',
              }
        )
      })
    return () => {
      active = false
    }
  }, [connectionKey, folderKey, retryCount])

  const fileViewUrl = file
    ? resolveSharePipOptions({ connection, sites: NO_SITES, item: file }).viewUrl
    : undefined

  const rows = useMemo(() => buildShareFolderRows(state.items), [state.items])

  const back = useCallback(() => {
    if (file) {
      setFile(null)
      return
    }
    if (stack.length > 1) {
      setStack((current) => current.slice(0, -1))
      return
    }
    onBack?.()
  }, [file, onBack, stack.length])

  const openFolder = useCallback((item: ShareItem) => {
    setStack((current) => [...current, item])
  }, [])
  const stageHeader = useMemo(
    () => (
      <ShareStageHeader
        title={file?.title ?? folder.title}
        subtitle={file?.subtitle ?? (state.loading ? 'Loading…' : itemCountLabel(state.items.length))}
        onBack={file || stack.length > 1 ? back : onBack}
        bg={bg}
        wrap={!!lead}
      />
    ),
    [back, bg, file, folder.title, lead, onBack, stack.length, state.items.length, state.loading]
  )
  const scrollingHeader = useMemo(
    () => (lead ? <>{stack.length === 1 ? lead : null}{file || stack.length > 1 ? stageHeader : null}</> : undefined),
    [file, lead, stack.length, stageHeader]
  )

  if (file) {
    return (
      <div {...shareFolderBrowserColumn}>
        {lead ? null : stageHeader}
        <ShareFileViewer
          lead={scrollingHeader}
          bg={bg}
          item={file}
          viewUrl={fileViewUrl}
          onBack={back}
          showHeader={false}
          contentTopInset={contentTopInset}
          contentBottomInset={contentBottomInset}
        />
      </div>
    )
  }

  return (
    <div {...shareFolderBrowserColumn} data-testid="share-folder-browser">
      {onOpenChild || lead ? null : stageHeader}
      {(state.error || state.loading || state.items.length === 0) && scrollingHeader ? (
        <div style={contentTopInset ? { paddingTop: contentTopInset } : undefined}>
          {scrollingHeader}
        </div>
      ) : null}
      {state.error ? (
        <div {...shareFolderBrowserColumn2}>
          <span {...shareFolderBrowserText}>{state.error}</span>
          <UI.Button
            {...shareFolderBrowserRow}
            onClick={retry}
            aria-label="Retry reading folder"
          >
            <span {...shareFolderBrowserText2}>
              Try again
            </span>
          </UI.Button>
        </div>
      ) : state.loading ? (
        <ShareLoadingPlaceholder item={folder} contentBottomInset={contentBottomInset} />
      ) : state.items.length === 0 ? (
        <div {...shareFolderBrowserColumn3}>
          <span {...shareFolderBrowserText3}>This folder is empty</span>
        </div>
      ) : onOpenChild ? (
        <ShareFolderGrid
          bg={bg}
          items={state.items}
          folderTitle={folder.title}
          onOpenItem={onOpenChild}
          topInset={contentTopInset}
          bottomInset={12 + contentBottomInset}
          header={scrollingHeader}
        />
      ) : (
        <ShareList
          rows={rows}
          onOpenItem={setFile}
          onOpenFolder={openFolder}
          topInset={4 + contentTopInset}
          bottomInset={12 + contentBottomInset}
          header={scrollingHeader}
        />
      )}
    </div>
  )
})

function itemCountLabel(count: number) {
  return `${count} ${count === 1 ? 'item' : 'items'}`
}
