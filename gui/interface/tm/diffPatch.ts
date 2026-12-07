import type { ChangedFile, DiffLine } from '~/features/tm/types'

const HUNK_HEADER = /^@@ -\d+(?:,\d+)? \+\d+(?:,\d+)? @@/m

export type ParsedPatchSection = {
  path: string
  patch: string
  hasHunks: boolean
}

const FILE_HEADER_NEW = /^\+\+\+ (?:b\/)?(.+)$/m
const FILE_HEADER_OLD = /^--- (?:a\/)?(.+)$/m
const GIT_DIFF_HEADER = /^diff --git a\/(.+?) b\/(.+)$/

const HUNK_COUNTS = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/

// splits a multi-file git patch into per-file sections so ShareFileViewer keeps
// every file boundary, rename/mode entry, and per-file syntax language.
export function splitUnifiedPatchFiles(patch: string): ParsedPatchSection[] | null {
  const normalized = patch.replace(/\r\n?/g, '\n')
  const lines = normalized.split('\n')
  const gitStarts: number[] = []
  for (let i = 0; i < lines.length; i++) {
    if (lines[i]!.startsWith('diff --git ')) gitStarts.push(i)
  }
  if (gitStarts.length > 0) {
    const sections: ParsedPatchSection[] = []
    for (let i = 0; i < gitStarts.length; i++) {
      const start = gitStarts[i]!
      const end = i + 1 < gitStarts.length ? gitStarts[i + 1]! : lines.length
      const slice = lines.slice(start, end)
      // drop only a single trailing blank line produced by a final LF, never trailing spaces on diff rows
      if (slice.length > 0 && slice[slice.length - 1] === '' && end === lines.length) {
        slice.pop()
      }
      const chunk = slice.join('\n')
      const gitMatch = GIT_DIFF_HEADER.exec(lines[start]!)
      const rawPath =
        gitMatch?.[2] ??
        FILE_HEADER_NEW.exec(chunk)?.[1] ??
        FILE_HEADER_OLD.exec(chunk)?.[1] ??
        `file-${i + 1}`
      sections.push({
        path: rawPath === '/dev/null' ? (gitMatch?.[1] ?? rawPath) : rawPath,
        patch: chunk,
        hasHunks: patchHasHunks(chunk),
      })
    }
    return sections
  }

  // non-git multi-file patches repeat `--- ` file headers outside active hunks;
  // track hunk line budgets so in-hunk `--- old`/`+++ new` edits are never counted as headers.
  let fileHeaders = 0
  let oldRemaining = 0
  let newRemaining = 0
  let oldHeaderPath = ''
  let newHeaderPath = ''
  for (const line of lines) {
    const hunk = HUNK_COUNTS.exec(line)
    if (hunk) {
      oldRemaining = hunk[2] === undefined ? 1 : Number(hunk[2])
      newRemaining = hunk[4] === undefined ? 1 : Number(hunk[4])
      continue
    }
    if (oldRemaining > 0 || newRemaining > 0) {
      if (line.startsWith('-')) {
        if (oldRemaining > 0) oldRemaining--
        continue
      }
      if (line.startsWith('+')) {
        if (newRemaining > 0) newRemaining--
        continue
      }
      if (line.startsWith(' ')) {
        if (oldRemaining > 0) oldRemaining--
        if (newRemaining > 0) newRemaining--
        continue
      }
    }
    if (line.startsWith('--- ')) {
      fileHeaders++
      if (!oldHeaderPath) oldHeaderPath = line.slice(4).replace(/^a\//, '')
    } else if (line.startsWith('+++ ') && !newHeaderPath) {
      newHeaderPath = line.slice(4).replace(/^b\//, '')
    }
  }
  if (fileHeaders > 1) return null
  if (!patchHasHunks(normalized)) return null
  const path = newHeaderPath && newHeaderPath !== '/dev/null' ? newHeaderPath : oldHeaderPath
  return [{ path, patch: normalized, hasHunks: true }]
}

export function patchHasHunks(patch: string): boolean {
  return HUNK_HEADER.test(patch)
}

export function hasFileDiff(file: ChangedFile | undefined): boolean {
  return !!file && (file.diff.length > 0 || !!file.patch && patchHasHunks(file.patch))
}

function syntheticHunkHeader(lines: readonly DiffLine[]): string {
  let oldCount = 0
  let newCount = 0
  for (const line of lines) {
    if (line.kind === 'add') {
      newCount++
    } else if (line.kind === 'del') {
      oldCount++
    } else if (line.kind === 'ctx') {
      oldCount++
      newCount++
    }
  }
  return `@@ -1,${oldCount} +1,${newCount} @@`
}

// builds a unified diff patch suitable for UI.Diff from Team Machine's
// prefix-free DiffLine rows, preferring the original git patch when it already
// carries hunk headers.
export function diffLinesToPatch(lines: readonly DiffLine[], rawPatch?: string): string | null {
  if (rawPatch && patchHasHunks(rawPatch)) return rawPatch
  if (lines.length === 0) return null
  const out: string[] = []
  let inHunk = false
  let index = 0
  while (index < lines.length) {
    const line = lines[index]!
    if (line.kind === 'hunk') {
      if (!HUNK_COUNTS.test(line.text)) return null
      inHunk = true
      out.push(line.text)
      index++
      continue
    }
    if (!inHunk) {
      let nextHunk = index
      while (nextHunk < lines.length && lines[nextHunk]!.kind !== 'hunk') nextHunk++
      out.push(syntheticHunkHeader(lines.slice(index, nextHunk)))
      inHunk = true
    }
    if (line.kind === 'add') out.push(`+${line.text}`)
    else if (line.kind === 'del') out.push(`-${line.text}`)
    else out.push(` ${line.text}`)
    index++
  }
  return out.length ? out.join('\n') : null
}

// workaround: UI.Diff switches to a virtualized branch above 200 rows whose
// inline style passes `flex: '0 0 auto'`, throwing unsupported native style on iOS.
// split large unified patches into <=160-row valid unified chunks while keeping
// exact old/new line numbers so native diffs stay highlighted and never crash.
export function splitPatchForNativeDiff(patch: string, maxRows = 160): string[] {
  const normalized = patch.replace(/\r\n?/g, '\n')
  const lines = normalized.split('\n')
  if (lines.length <= maxRows) return [normalized]

  const chunks: string[] = []
  let chunkHunks: string[] = []
  let chunkRows = 0
  let hunkOldStart = 1
  let hunkNewStart = 1
  let hunkOldCount = 0
  let hunkNewCount = 0
  let hunkOldRemaining = 0
  let hunkNewRemaining = 0
  let hunkSuffix = ''
  let hunkLines: string[] = []
  let inHunk = false

  const flushHunk = () => {
    if (!inHunk || hunkLines.length === 0) return
    const header = `@@ -${hunkOldStart},${hunkOldCount} +${hunkNewStart},${hunkNewCount} @@${hunkSuffix}`
    chunkHunks.push(`${header}\n${hunkLines.join('\n')}`)
    chunkRows += 1 + hunkLines.length
    hunkOldStart += hunkOldCount
    hunkNewStart += hunkNewCount
    hunkOldCount = 0
    hunkNewCount = 0
    hunkSuffix = ''
    hunkLines = []
  }

  const flushChunk = () => {
    flushHunk()
    if (chunkHunks.length === 0) return
    chunks.push(chunkHunks.join('\n'))
    chunkHunks = []
    chunkRows = 0
  }

  for (const line of lines) {
    const match = HUNK_COUNTS.exec(line)
    if (match) {
      flushHunk()
      if (chunkRows >= maxRows - 1) flushChunk()
      hunkOldStart = Number(match[1])
      hunkNewStart = Number(match[3])
      hunkOldCount = 0
      hunkNewCount = 0
      hunkOldRemaining = match[2] === undefined ? 1 : Number(match[2])
      hunkNewRemaining = match[4] === undefined ? 1 : Number(match[4])
      hunkSuffix = line.slice(match[0].length)
      inHunk = hunkOldRemaining > 0 || hunkNewRemaining > 0
      continue
    }
    if (!inHunk) continue
    if (line.startsWith('\\')) continue
    if (line.startsWith('+')) {
      if (hunkNewRemaining <= 0) continue
      if (chunkRows + 1 + hunkLines.length >= maxRows) flushChunk()
      hunkLines.push(line)
      hunkNewCount++
      hunkNewRemaining--
    } else if (line.startsWith('-')) {
      if (hunkOldRemaining <= 0) continue
      if (chunkRows + 1 + hunkLines.length >= maxRows) flushChunk()
      hunkLines.push(line)
      hunkOldCount++
      hunkOldRemaining--
    } else if (line.startsWith(' ')) {
      if (hunkOldRemaining <= 0 || hunkNewRemaining <= 0) continue
      if (chunkRows + 1 + hunkLines.length >= maxRows) flushChunk()
      hunkLines.push(line)
      hunkOldCount++
      hunkNewCount++
      hunkOldRemaining--
      hunkNewRemaining--
    } else {
      continue
    }
    if (hunkOldRemaining === 0 && hunkNewRemaining === 0) {
      flushHunk()
      inHunk = false
    }
  }
  flushChunk()
  return chunks.length ? chunks : [normalized]
}

// CodeTab sits beside a ~280-340px sidebar, so UI.Diff's 860px viewport check
// flips to side-by-side too early and chops lines in half on 1050-1360px windows.
export const CODE_SPLIT_DIFF_MIN_WINDOW_WIDTH = 1440

export function resolveCodeDiffLayout(
  layout: 'auto' | 'split' | 'stacked',
  wideForSplit: boolean,
): 'split' | 'stacked' {
  if (layout !== 'auto') return layout
  return wideForSplit ? 'split' : 'stacked'
}
