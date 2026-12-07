import { memo, useMemo, type ReactNode } from 'react'
import type { ChangedFile, DiffLine, DiffLineKind } from '~/features/tm/types'
import { style } from 'one'
import * as UI from 'one/ui'
import { inferLanguageFromPath } from 'one/code'
import { column, fill, quietScroll, row, scrollX, scrollY, singleLine, textSize } from '~/interface/layout'
import { useDisplayFilePatch } from './useDisplayPatch'
import { useShadowScheme } from './style'

const diffRows = style(column)
const diffEmpty = style(column, {
  alignItems: 'center',
  paddingLeft: 24,
  paddingRight: 24,
  gap: 4,
})
const diffEmptyCentered = style(diffEmpty, fill, { justifyContent: 'center' })
const diffEmptyPadded = style(diffEmpty, { paddingTop: 18, paddingBottom: 18 })
const diffLine = style(row, {
  alignItems: 'flex-start',
  gap: 7,
  minWidth: '100%',
  paddingLeft: 12,
  paddingRight: 12,
})
const addedDiffLine = style(diffLine, { backgroundColor: 'var(--green2)' })
const deletedDiffLine = style(diffLine, { backgroundColor: 'var(--red2)' })
const hunkDiffLine = style(diffLine, { backgroundColor: 'var(--blue2)' })

const diffHeader = style(row, {
  minHeight: 56,
  alignItems: 'center',
  gap: 8,
  paddingTop: 8,
  paddingBottom: 8,
  paddingLeft: 16,
  paddingRight: 16,
})

const fileDetails = style(column, fill, { minWidth: 0, gap: 2 })

// the same monospace stack UI.Diff draws its rows in.
const filePath = style(textSize[4], singleLine, {
  fontFamily: 'ui-monospace, Menlo, monospace',
  fontSize: 13,
  lineHeight: '18px',
  fontWeight: '600',
  color: 'var(--color12)',
})

const fileSubtitle = style(textSize[4], singleLine, {
  fontSize: 13,
  lineHeight: '18px',
  color: 'var(--color11)',
})

const fileActions = style(row, {
  alignItems: 'center',
  gap: 8,
  flexShrink: 0,
})

const additionsCount = style(textSize[4], {
  fontSize: 13,
  lineHeight: '18px',
  fontWeight: '600',
  color: 'var(--green11)',
  fontVariant: 'tabular-nums',
})

const deletionsCount = style(textSize[4], {
  fontSize: 13,
  lineHeight: '18px',
  fontWeight: '600',
  color: 'var(--red11)',
  fontVariant: 'tabular-nums',
})

const diffHeaderBody = style(row, fill, {
  alignSelf: 'stretch',
  alignItems: 'center',
  gap: 8,
})
const diffHeaderButton = style(diffHeaderBody, { opacity: { active: '0.86' } })

const diffLines = style(column, { minWidth: '100%' })

const diffScroll = style(scrollX, quietScroll)

const diffViewScroll = style(scrollY, quietScroll)

const overflowCount = style(textSize[4], {
  fontSize: 10,
  lineHeight: '16px',
  color: 'var(--color9)',
  textAlign: 'center',
  paddingTop: 4,
  paddingBottom: 4,
})

const emptyTitle = style(textSize[3], {
  fontWeight: '600',
  color: 'var(--color11)',
  textAlign: 'center',
})

const emptyDetail = style(textSize[2], { color: 'var(--color9)', textAlign: 'center' })

const diffLineMarker = style(textSize[4], {
  width: 16,
  fontSize: 10,
  fontWeight: '600',
  fontVariant: 'tabular-nums',
  textAlign: 'center',
})

const diffLineContent = style(textSize[4], singleLine, { fontFamily: 'var(--f-family-mono)', fontSize: 11 })

export const MobileFileDiffHeader = memo(function MobileFileDiffHeader({
  file,
  projectName,
  actions,
  onPress,
  accessibilityLabel,
  showPath = true,
}: {
  file: ChangedFile
  projectName?: string
  actions?: ReactNode
  onPress?: () => void
  accessibilityLabel?: string
  showPath?: boolean
}) {
  return (
    <div {...diffHeader}>
      <div
        {...(onPress ? diffHeaderButton : diffHeaderBody)}
        onClick={onPress}
        role={onPress ? 'button' : undefined}
        aria-label={accessibilityLabel}
      >
        <div {...fileDetails}>
          {showPath ? <span {...filePath}>{file.path}</span> : null}
          <span {...fileSubtitle}>
            {projectName || 'Project file'}, {file.status}
          </span>
        </div>
        <div {...fileActions}>
          {file.additions > 0 ? <span {...additionsCount}>+{file.additions}</span> : null}
          {file.deletions > 0 ? <span {...deletionsCount}>-{file.deletions}</span> : null}
        </div>
      </div>
      {actions}
    </div>
  )
})

const embeddedDiffStyle = { borderWidth: 0, borderRadius: 0 } as const
const transparentDiffStyle = { borderWidth: 0, borderRadius: 0, backgroundColor: 'transparent' } as const

export const MobileFileDiffRows = memo(function MobileFileDiffRows({
  lines,
  filePath,
  patch,
  compact = false,
  maxLines,
  showOverflowCount = true,
  lineKeyPrefix = '',
  bg = 'color1',
}: {
  lines: DiffLine[]
  filePath?: string
  patch?: string
  compact?: boolean
  maxLines?: number
  showOverflowCount?: boolean
  lineKeyPrefix?: string
  bg?: string | null
}) {
  const scheme = useShadowScheme()
  const visibleLines = useMemo(
    () => (typeof maxLines === 'number' ? lines.slice(0, maxLines) : lines),
    [lines, maxLines],
  )
  const diffChunks = useDisplayFilePatch(visibleLines, typeof maxLines === 'number' ? undefined : patch)
  const language = useMemo(() => (filePath ? inferLanguageFromPath(filePath) : undefined), [filePath])
  return (
    <div {...diffRows} style={{ paddingTop: compact ? 6 : 4, paddingBottom: compact ? 6 : 4, backgroundColor: bg ? `var(--${bg})` : undefined }}>
      {diffChunks === undefined ? null : diffChunks ? (
        diffChunks.map((chunk, index) => (
          <UI.Diff
            key={`${lineKeyPrefix}chunk:${index}`}
            patch={chunk}
            language={language}
            layout="stacked"
            theme={scheme}
            showLineNumbers={!compact}
            style={bg === null ? transparentDiffStyle : embeddedDiffStyle}
          />
        ))
      ) : (
        <div {...diffScroll}>
          <div {...diffLines}>
            {visibleLines.map((line, index) => (
              <MobileFileDiffLineRow
                key={`${lineKeyPrefix}${index}`}
                kind={line.kind}
                text={line.text}
                compact={compact}
              />
            ))}
          </div>
        </div>
      )}
      {showOverflowCount && typeof maxLines === 'number' && lines.length > maxLines ? (
        <span {...overflowCount}>
          +{lines.length - maxLines} more lines
        </span>
      ) : null}
    </div>
  )
})

export const MobileFileDiffEmpty = memo(function MobileFileDiffEmpty({
  centered = false,
}: {
  centered?: boolean
}) {
  return (
    <div {...(centered ? diffEmptyCentered : diffEmptyPadded)}>
      <span {...emptyTitle}>
        No text diff
      </span>
      <span {...emptyDetail}>
        This file has no inline patch content.
      </span>
    </div>
  )
})

export const MobileFileDiffScrollView = memo(function MobileFileDiffScrollView({
  children,
  maxHeight,
  bottomInset = 18,
}: {
  children: ReactNode
  maxHeight?: number
  // hosts with bottom chrome the content scrolls beneath (the PiP control band)
  // pass a taller inset so the last diff rows can clear it.
  bottomInset?: number
}) {
  return (
    <div {...diffViewScroll} style={{ maxHeight }}>
      <div {...column} style={{ paddingBottom: bottomInset }}>
        {children}
      </div>
    </div>
  )
})

export const MobileFileDiffLineRow = memo(function MobileFileDiffLineRow({
  kind,
  text,
  compact = false,
}: {
  kind: DiffLineKind
  text: string
  compact?: boolean
}) {
  const isAdd = kind === 'add'
  const isDel = kind === 'del'
  const isHunk = kind === 'hunk'
  return (
    <div {...(isAdd ? addedDiffLine : isDel ? deletedDiffLine : isHunk ? hunkDiffLine : diffLine)} style={{ paddingTop: compact ? 1 : 1.5, paddingBottom: compact ? 1 : 1.5 }}>
      <span
        {...diffLineMarker}
        style={{ lineHeight: compact ? '15px' : '18px', color: isAdd ? 'var(--green10)' : isDel ? 'var(--red10)' : isHunk ? 'var(--blue10)' : 'var(--color8)' }}
      >
        {isAdd ? '+' : isDel ? '-' : ' '}
      </span>
      <span
        {...diffLineContent}
        style={{ lineHeight: compact ? '15px' : '18px', color: isAdd ? 'var(--green10)' : isDel ? 'var(--red10)' : isHunk ? 'var(--blue10)' : 'var(--color11)' }}
      >
        {text || ' '}
      </span>
    </div>
  )
})
