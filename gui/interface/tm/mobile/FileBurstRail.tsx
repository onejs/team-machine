import { memo, useEffect, useState, type ReactNode } from 'react'
import { style } from 'one'
import * as UI from 'one/ui'
import { Code, FileText, Image as ImageIcon } from '~/interface/icons/lucide'
import { useTeamMachineCommands } from '~/features/tm/store'
import { column, fill, quietScroll, row, scrollX, singleLine, textSize } from '~/interface/layout'
import { PlaceholderLines } from '~/interface/Loader'
import { OverflowStrip } from '~/interface/OverflowStrip'
import { isImagePath } from '../shareMedia'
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

const rail = style(scrollX, quietScroll)
const RAIL_FADE = 12
const railFadeBox = { width: '100%', minWidth: 0 }
const railRow = style(row, { gap: 8, paddingTop: 3, paddingBottom: 6, alignItems: 'stretch' })
const card = style(column, {
  width: 84,
  height: 92,
  flexShrink: 0,
  borderRadius: 10,
  overflow: 'hidden',
  backgroundColor: 'var(--pageBg)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'var(--color4)',
  boxShadow: '0 1px 5px rgba(0, 0, 0, 0.05)',
  textAlign: 'left',
  userSelect: 'none',
  opacity: { default: 1, active: 0.78 },
})
const miniPage = style(column, fill, {
  padding: '6px 6px 2px',
  gap: 1,
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
  maskImage: 'linear-gradient(to bottom, black 60%, transparent 100%)',
})
const miniText = style(textSize[1], {
  fontFamily: 'var(--f-family-mono)',
  fontSize: 6.5,
  lineHeight: '8.5px',
  whiteSpace: 'pre',
  overflow: 'hidden',
  color: 'var(--color10)',
})
const miniAdd = { color: 'var(--green11)' } as const
const miniDel = { color: 'var(--red11)' } as const
const glyphStage = style(column, fill, { alignItems: 'center', justifyContent: 'center' })
const overflowNames = style(textSize[1], { fontSize: 8.5, lineHeight: '11px', whiteSpace: 'pre', overflow: 'hidden', color: 'var(--color11)' })
const footer = style(column, {
  padding: '4px 7px 5px',
  gap: 1,
  borderWidth: 0,
  borderTopWidth: 1,
  borderStyle: 'solid',
  borderTopColor: 'var(--color4)',
})
const titleText = style(textSize[2], singleLine, { fontSize: 10.5, lineHeight: '13px', fontWeight: '600', color: 'var(--color12)' })
const metaRow = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 4, minWidth: 0 })
const metaText = style(textSize[1], singleLine, fill, { fontSize: 9.5, lineHeight: '12px', color: 'var(--color10)' })
const counts = style(row, { gap: 3, flexShrink: 0 })
const addText = style(textSize[1], { fontSize: 9.5, lineHeight: '12px', fontWeight: '600', color: 'var(--green11)' })
const delText = style(addText, { color: 'var(--red11)' })

function FileCardFooter({ title, meta, children }: { title: string; meta: string; children?: ReactNode }) {
  return (
    <div {...footer}>
      <span {...titleText}>{title}</span>
      <div {...metaRow}>
        <span {...metaText}>{meta}</span>
        {children}
      </div>
    </div>
  )
}

const FileBurstCard = memo(function FileBurstCard({
  entry,
  sessionId,
  allowFetch,
  onOpen,
}: {
  entry: FileBurstEntry
  sessionId?: string
  allowFetch: boolean
  onOpen: (entry: FileBurstEntry) => void
}) {
  const { file, shown, read, diff, lines, placeholder } = useFileBurstPreview(entry, sessionId, allowFetch)
  const name = shown.split('/').filter(Boolean).at(-1) ?? shown
  const ext = shown.split('.').pop()?.toLowerCase() ?? ''
  const Icon = isImagePath(shown) ? ImageIcon : CODE_EXTENSIONS.has(ext) ? Code : FileText
  const action = read ? 'Read' : 'Edited'
  const hasCounts = Boolean(file && (file.additions > 0 || file.deletions > 0))
  return (
    <UI.Button {...card} aria-label={`${action} ${shown}`} onClick={() => onOpen(entry)}>
      {placeholder ? (
        <div {...glyphStage}>
          <Icon size={16} color="color8" />
        </div>
      ) : diff.length > 0 || lines ? (
        <div {...miniPage}>
          <span {...miniText}>
            {diff.length > 0 ? diff.map((line, index) => (
              <span key={index} style={line.kind === 'add' ? miniAdd : miniDel}>
                {`${index ? '\n' : ''}${line.kind === 'add' ? '+' : '−'} ${line.text}`}
              </span>
            )) : lines?.join('\n')}
          </span>
        </div>
      ) : (
        <div {...miniPage} aria-label="Loading preview">
          <PlaceholderLines widths={FILE_PREVIEW_PLACEHOLDER_LINES} height={3} gap={4} radius={1.5} style={{ paddingTop: 1 }} />
        </div>
      )}
      <FileCardFooter title={name} meta={fileTypeLabel(shown)}>
        {hasCounts ? (
          <span {...counts}>
            {file!.additions > 0 ? <span {...addText}>{`+${file!.additions}`}</span> : null}
            {file!.deletions > 0 ? <span {...delText}>{`−${file!.deletions}`}</span> : null}
          </span>
        ) : null}
      </FileCardFooter>
    </UI.Button>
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
    <UI.Button {...card} aria-label={`Show ${overflow.length} more files`} onClick={onOpen}>
      <div {...miniPage}>
        <span {...overflowNames}>{sample.join('\n')}</span>
      </div>
      <FileCardFooter title={`${overflow.length} more`} meta={overflow.length === 1 ? 'File' : 'Files'} />
    </UI.Button>
  )
})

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
  useEffect(() => {
    if (!sessionId || entries.length === 0) return
    if (shouldThrottleGitActivityRefresh(sessionId)) return
    refreshSessionGitActivity(sessionId)
  }, [entries.length, refreshSessionGitActivity, sessionId])
  if (entries.length === 0) return null
  return (
    <OverflowStrip fade={RAIL_FADE} style={railFadeBox}>
      <div {...rail}>
      <div {...railRow}>
        {[...entries, ...overflowFiles.slice(0, revealed)].map((entry, index) => (
          <FileBurstCard
            key={entry.path}
            entry={entry}
            sessionId={sessionId}
            allowFetch={index < MAX_FILE_PREVIEW_FETCHES}
            onOpen={onOpen}
          />
        ))}
        {revealed < overflowFiles.length ? (
          <FileBurstOverflowCard overflow={overflowFiles.slice(revealed)} onOpen={() => setRevealed(revealed + MAX_FILE_BURST_CARDS)} />
        ) : null}
      </div>
      </div>
    </OverflowStrip>
  )
})
