import { memo, useCallback, useEffect, useState } from 'react'
import { style, systemColor, type SFSymbolName } from 'one'
import { useTeamMachineCommands, useTeamMachineConnectionValue } from '~/features/tm/store'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import type { ShareItem } from '~/features/tm/types'
import { column, fill, row, text } from '~/interface/layout'
import { PlaceholderLines } from '~/interface/Loader'
import { HostedSymbol } from '../HostedSymbol.native'
import { isImagePath, isMarkdownPath } from '../shareMedia'
import { shareFileViewUrl } from '../shareUrls'
import {
  PortraitCardShell,
  portraitRail,
} from '../ShareCard.native'
import { useShareQuickLook } from '../useShareQuickLook.native'
import {
  fileTypeLabel,
  MAX_FILE_BURST_CARDS,
  MAX_FILE_PREVIEW_FETCHES,
  type FileBurstEntry,
} from './sessionFeedModel'
import { shouldThrottleGitActivityRefresh, useFileBurstPreview } from './useSessionChangedFiles'

const CODE_EXTENSIONS = new Set([
  'ts', 'tsx', 'js', 'jsx', 'mjs', 'cjs', 'rs', 'swift', 'py', 'go', 'c', 'h', 'm', 'mm',
  'cpp', 'hpp', 'css', 'scss', 'html', 'json', 'yaml', 'yml', 'toml', 'sh', 'zsh', 'sql',
])

const FILE_PREVIEW_PLACEHOLDER_LINES = ['72%', '90%', '58%', '82%', '44%', '66%'] as const

function fileSymbol(path: string): SFSymbolName {
  const ext = path.split('.').pop()?.toLowerCase() ?? ''
  if (isImagePath(path)) return 'photo'
  if (isMarkdownPath(path)) return 'doc.richtext'
  if (CODE_EXTENSIONS.has(ext)) return 'chevron.left.forwardslash.chevron.right'
  return 'doc.text'
}

const miniPage = style(column, fill, {
  padding: '6px 6px 2px',
  gap: 1,
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
})

const miniPageFade = {
  maskImage: 'linear-gradient(to bottom, black 60%, transparent 100%)',
} as const

// one text node per card: a node per line made file-heavy chats slow to mount.
const miniText = style(text, {
  fontFamily: 'var(--f-family-mono)',
  fontSize: 6.5,
  lineHeight: '8.5px',
  whiteSpace: 'pre',
  overflow: 'clip',
  color: systemColor.secondaryLabel,
})
const miniAdd = { color: 'var(--green11)' } as const
const miniDel = { color: 'var(--red11)' } as const

const glyphStage = style(column, fill, { alignItems: 'center', justifyContent: 'center' })

const overflowNames = style(text, {
  fontFamily: 'var(--f-family)',
  fontSize: 8.5,
  lineHeight: '11px',
  whiteSpace: 'pre',
  color: systemColor.secondaryLabel,
  overflow: 'clip',
})

const countsRow = style(row, { alignItems: 'center', gap: 3, flexShrink: 0 })
const addCount = style(text, {
  fontFamily: 'var(--f-family)',
  fontSize: 9.5,
  lineHeight: '12px',
  fontWeight: 600,
  color: 'var(--green11)',
  fontVariant: 'tabular-nums',
})
const delCount = style(addCount, { color: 'var(--red11)' })

// file cards sit inside the tool burst's indented rail, flush with its left edge.
const fileRailRow = style(row, {
  gap: 8,
  paddingTop: 3,
  paddingBottom: 6,
  paddingRight: 8,
  alignItems: 'stretch',
})

const fileSingleWrap = style(column, {
  alignItems: 'flex-start',
  paddingTop: 3,
  paddingBottom: 6,
  minWidth: 0,
})

const FileBurstCard = memo(function FileBurstCard({
  entry,
  sessionId,
  allowFetch,
  onOpen,
  onOpenImage,
}: {
  entry: FileBurstEntry
  sessionId?: string
  allowFetch: boolean
  onOpen: (entry: FileBurstEntry) => void
  onOpenImage: (item: ShareItem) => void
}) {
  const { file, shown, image, read, diff, lines, placeholder } = useFileBurstPreview(entry, sessionId, allowFetch)
  const name = shown.split('/').filter(Boolean).at(-1) ?? shown
  const hasCounts = Boolean(file && (file.additions > 0 || file.deletions > 0))
  const action = read ? 'Read' : 'Edited'

  const preview = placeholder ? (
    <div {...glyphStage}>
      <HostedSymbol name={fileSymbol(shown)} size={16} color={systemColor.tertiaryLabel} box={20} />
    </div>
  ) : diff.length > 0 || lines ? (
    <div {...miniPage} style={miniPageFade}>
      <div {...miniText}>
        {diff.length > 0 ? diff.map((line, index) => (
          <span key={index} style={line.kind === 'add' ? miniAdd : miniDel}>
            {`${index ? '\n' : ''}${line.kind === 'add' ? '+' : '−'} ${line.text}`}
          </span>
        )) : lines?.join('\n')}
      </div>
    </div>
  ) : (
    <div {...miniPage} aria-label="Loading preview">
      <PlaceholderLines widths={FILE_PREVIEW_PLACEHOLDER_LINES} height={3} gap={4} radius={1.5} style={{ paddingTop: 1 }} />
    </div>
  )

  return (
    <PortraitCardShell
      title={name}
      meta={fileTypeLabel(shown)}
      metaTrailing={hasCounts ? (
        <div {...countsRow}>
          {file!.additions > 0 ? <div {...addCount}>{`+${file!.additions}`}</div> : null}
          {file!.deletions > 0 ? <div {...delCount}>{`−${file!.deletions}`}</div> : null}
        </div>
      ) : null}
      preview={preview}
      onPress={() => (image ? onOpenImage(image) : onOpen(entry))}
      accessibilityLabel={`${action} ${shown}`}
    />
  )
})

const FileBurstOverflowCard = memo(function FileBurstOverflowCard({
  overflow,
  onOpen,
}: {
  overflow: readonly FileBurstEntry[]
  onOpen: () => void
}) {
  const sample = overflow.slice(0, 5).map((entry) => entry.path.split('/').filter(Boolean).at(-1) ?? entry.path)
  return (
    <PortraitCardShell
      title={`${overflow.length} more`}
      meta={overflow.length === 1 ? 'File' : 'Files'}
      preview={(
        <div {...miniPage} style={miniPageFade}>
          <div {...overflowNames}>{sample.join('\n')}</div>
        </div>
      )}
      onPress={onOpen}
      accessibilityLabel={`Show ${overflow.length} more files`}
    />
  )
})

// expanded file edits/reads render as the exact same vertical portrait card
// family as inline shares: one file sits on the leading edge; multiple files
// scroll edge-to-edge in a full-bleed horizontal rail.
export const FileBurstRail = memo(function FileBurstRail({
  entries,
  overflowFiles = [],
  sessionId,
  onOpen,
}: {
  entries: readonly FileBurstEntry[]
  overflowFiles?: readonly FileBurstEntry[]
  sessionId?: string
  onOpen: (entry: FileBurstEntry) => void
}) {
  const [revealed, setRevealed] = useState(0)
  const { refreshSessionGitActivity } = useTeamMachineCommands()
  const connection = useTeamMachineConnectionValue()
  const quickLook = useShareQuickLook()
  const openQuickLook = quickLook.open
  // image bytes load only here, on tap, never while the rail renders.
  const openImage = useCallback((item: ShareItem) => {
    void openQuickLook(item, cloudConnectionMode() === 'edge' ? undefined : shareFileViewUrl(connection, item))
  }, [connection, openQuickLook])
  useEffect(() => {
    if (!sessionId || entries.length === 0) return
    if (shouldThrottleGitActivityRefresh(sessionId)) return
    refreshSessionGitActivity(sessionId)
  }, [entries.length, refreshSessionGitActivity, sessionId])

  if (entries.length === 0) return null
  const single = entries.length === 1 && overflowFiles.length === 0
  const cards = [...entries, ...overflowFiles.slice(0, revealed)].map((entry, index) => (
    <FileBurstCard
      key={entry.path}
      entry={entry}
      sessionId={sessionId}
      allowFetch={single || index < MAX_FILE_PREVIEW_FETCHES}
      onOpen={onOpen}
      onOpenImage={openImage}
    />
  ))
  return (
    <>
      {single ? (
        <div {...fileSingleWrap}>{cards}</div>
      ) : (
        <div {...portraitRail}>
          <div {...fileRailRow}>
            {cards}
            {revealed < overflowFiles.length ? (
              <FileBurstOverflowCard overflow={overflowFiles.slice(revealed)} onOpen={() => setRevealed(revealed + MAX_FILE_BURST_CARDS)} />
            ) : null}
          </div>
        </div>
      )}
      {quickLook.element}
    </>
  )
})
