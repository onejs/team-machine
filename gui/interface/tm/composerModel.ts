export const TEXTAREA_MAX_HEIGHT = 132
export const TEXTAREA_LINE_HEIGHT = 20
export const TEXTAREA_FONT_SIZE = 15

export type Attachment = {
  kind: 'file' | 'image'
  id?: string
  shareId?: string
  name?: string
  path: string
  previewUri?: string
  url?: string
  mimeType?: string
  sizeBytes?: number
  marker?: string
  snippet?: string
  pendingUpload?: import('~/features/tm/api').StoreAttachmentInput
}

export type ComposerSubmitState = {
  text: string
  attachments: Attachment[]
  connected: boolean
  disabled?: boolean
  sending?: boolean
  textControlAvailable: boolean
}

export type ComposerKeyState = {
  key?: string
  shiftKey?: boolean
  metaKey?: boolean
  ctrlKey?: boolean
  isComposing?: boolean
  web?: boolean
  desktop?: boolean
}

export type ComposerKeyIntent = 'allow' | 'blur' | 'submit'

export const VOICE_DICTATION_NOTE = '[This message was dictated via voice.]'

export function appendVoiceDictationNote(text: string) {
  const trimmed = text.trimEnd()
  if (!trimmed.trim()) return trimmed
  if (trimmed.endsWith(VOICE_DICTATION_NOTE)) return trimmed
  return `${trimmed}\n\n${VOICE_DICTATION_NOTE}`
}

export function messageWithAttachments(text: string, attachments: Attachment[]) {
  if (!attachments.length) return text
  const unresolved: string[] = []
  let resolvedText = text
  attachments.forEach((attachment, index) => {
    const marker = attachmentMarker(attachment, index)
    const resolved = `${marker} ${attachment.path}`
    if (resolvedText.includes(marker)) {
      resolvedText = resolvedText.split(marker).join(resolved)
    } else {
      unresolved.push(resolved)
    }
  })
  if (!unresolved.length) return resolvedText
  const attachmentText = unresolved.join('\n')
  return resolvedText.trim() ? `${attachmentText}\n\n${resolvedText}` : attachmentText
}

export function imagePath(path: string) {
  return /\.(avif|bmp|gif|heic|heif|jpe?g|png|tiff?|webp)$/i.test(path.split(/[?#]/)[0] || '')
}

export function pathToFileUri(path: string): string {
  if (/^file:\/\//i.test(path)) return path
  const normalized = path.startsWith('/') ? path : `/${path}`
  return `file://${normalized.split('/').map(encodeURIComponent).join('/')}`
}

function normalizeDroppedImageToken(raw: string): string | null {
  let token = raw.trim()
  if (!token) return null
  if ((token.startsWith("'") && token.endsWith("'")) || (token.startsWith('"') && token.endsWith('"'))) {
    token = token.slice(1, -1)
  }
  if (/^file:\/\//i.test(token)) {
    try {
      token = decodeURIComponent(new URL(token).pathname)
    } catch {
      return null
    }
  } else {
    token = token.replace(/\\([ ()[\]{}'"&;#@])/g, '$1')
  }
  if (!token.startsWith('/') || !imagePath(token)) return null
  return token
}

function splitShellPathLine(line: string): string[] {
  const tokens: string[] = []
  let current = ''
  let quote: "'" | '"' | null = null
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i]!
    if (quote) {
      if (ch === quote) quote = null
      else current += ch
      continue
    }
    if (ch === "'" || ch === '"') {
      quote = ch
      continue
    }
    if (ch === '\\' && i + 1 < line.length) {
      current += `\\${line[i + 1]}`
      i += 1
      continue
    }
    if (/\s/.test(ch)) {
      if (current) {
        tokens.push(current)
        current = ''
      }
      continue
    }
    current += ch
  }
  if (quote) return []
  if (current) tokens.push(current)
  return tokens
}

// detects Finder drag-and-drop or pasted local image file paths into the composer
// and returns the restored draft text alongside the extracted local paths.
export function extractInsertedImagePaths(previous: string, next: string): { draft: string; paths: string[] } | null {
  if (next.length <= previous.length) return null
  const edit = composerTextEdit(previous, next)
  const inserted = edit.inserted.trim()
  if (inserted.length < 8) return null
  const lines = inserted.split(/\r?\n/).map((line) => line.trim()).filter(Boolean)
  if (!lines.length) return null
  const paths: string[] = []
  for (const line of lines) {
    const parts = splitShellPathLine(line)
    if (parts.length > 1) {
      const parsed = parts.map(normalizeDroppedImageToken)
      if (parsed.every((value): value is string => value !== null)) {
        paths.push(...parsed)
        continue
      }
    }
    const single = normalizeDroppedImageToken(line)
    if (single) {
      paths.push(single)
      continue
    }
    return null
  }
  if (!paths.length) return null
  const draft = previous.slice(0, edit.start) + previous.slice(edit.end)
  return { draft, paths }
}

export function attachmentKey(attachment: Attachment) {
  return `${attachment.kind}:${attachment.id ?? attachment.path}:${attachment.previewUri ?? ''}`
}

export function attachmentMarker(attachment: Attachment, index: number) {
  return attachment.marker ?? `[${attachment.kind} ${index + 1}]`
}

export function assignAttachmentMarkers(attachments: Attachment[], startIndex = 0) {
  // a marker is sticky once assigned, because it is inlined into the draft text.
  // so a new attachment cannot simply take its array position: removing an
  // attachment frees its position while a later one still holds that number, and
  // two attachments sharing a marker makes messageWithAttachments resolve both to
  // the same path. skip numbers already in use.
  const taken = new Set(attachments.map((attachment) => attachment.marker).filter(Boolean))
  return attachments.map((attachment, index) => {
    if (attachment.marker) return attachment
    let n = startIndex + index + 1
    while (taken.has(`[${attachment.kind} ${n}]`)) n += 1
    const marker = `[${attachment.kind} ${n}]`
    taken.add(marker)
    return { ...attachment, marker }
  })
}

export function mergeComposerDrafts(
  previousDraft: string,
  previousAttachments: Attachment[],
  currentDraft: string,
  currentAttachments: Attachment[],
): {
  mergedDraft: string
  mergedAttachments: Attachment[]
} {
  // Map previous attachments by key
  const previousByKey = new Map<string, Attachment>()
  for (const a of previousAttachments) {
    previousByKey.set(attachmentKey(a), a)
  }

  // Collect all markers already in use by previousAttachments
  const usedMarkers = new Set(previousAttachments.map((a) => a.marker).filter(Boolean) as string[])

  // Reserve all fresh markers that do not collide with previous attachments
  const preservedFreshMarkers = new Set<string>()
  for (const attachment of currentAttachments) {
    const key = attachmentKey(attachment)
    if (!previousByKey.has(key) && attachment.marker) {
      if (!usedMarkers.has(attachment.marker) && !preservedFreshMarkers.has(attachment.marker)) {
        preservedFreshMarkers.add(attachment.marker)
      }
    }
  }

  // All markers currently taken across previous and preserved fresh attachments
  const allTakenMarkers = new Set([...usedMarkers, ...preservedFreshMarkers])

  // Remap dictionary from current marker -> resolved marker
  const markerRemap = new Map<string, string>()
  const freshAttachments: Attachment[] = []

  for (const attachment of currentAttachments) {
    const key = attachmentKey(attachment)
    const existing = previousByKey.get(key)
    if (existing) {
      // Deduplicated attachment: remap its current marker to the retained existing marker
      if (attachment.marker && existing.marker && attachment.marker !== existing.marker) {
        markerRemap.set(attachment.marker, existing.marker)
      }
    } else {
      if (attachment.marker && preservedFreshMarkers.has(attachment.marker)) {
        // Retain uncollided fresh marker without renumbering
        preservedFreshMarkers.delete(attachment.marker)
        freshAttachments.push(attachment)
      } else {
        // Fresh attachment: allocate the lowest available number avoiding all taken markers
        let n = 1
        const kind = attachment.kind || 'file'
        while (allTakenMarkers.has(`[${kind} ${n}]`)) n += 1
        const newMarker = `[${kind} ${n}]`
        allTakenMarkers.add(newMarker)
        if (attachment.marker) {
          markerRemap.set(attachment.marker, newMarker)
        }
        freshAttachments.push({ ...attachment, marker: newMarker })
      }
    }
  }

  // Update currentDraft text with remapped markers in a single regex replacement pass
  let updatedCurrentDraft = currentDraft
  if (markerRemap.size > 0) {
    const escapedKeys = Array.from(markerRemap.keys())
      .map((k) => k.replace(/[-/\\^$*+?.()|[\]{}]/g, '\\$&'))
      .join('|')
    const regex = new RegExp(escapedKeys, 'g')
    updatedCurrentDraft = updatedCurrentDraft.replace(regex, (match) => markerRemap.get(match) ?? match)
  }

  const mergedAttachments = [...previousAttachments, ...freshAttachments]

  // Preserve user content exactly without trim() altering whitespace
  let mergedDraft = previousDraft
  if (!updatedCurrentDraft) {
    mergedDraft = previousDraft
  } else if (!previousDraft) {
    mergedDraft = updatedCurrentDraft
  } else {
    const separator = previousDraft.endsWith('\n') ? '' : '\n'
    mergedDraft = `${previousDraft}${separator}${updatedCurrentDraft}`
  }

  return { mergedDraft, mergedAttachments }
}

export function removeAttachmentMarker(text: string, marker?: string) {
  if (!marker || !text.includes(marker)) return text
  return text
    .replace(marker, '')
    .replace(/[ \t]{2,}/g, ' ')
    .replace(/\n{3,}/g, '\n\n')
    .trimStart()
}

export function canSubmitComposer(state: ComposerSubmitState) {
  return (
    state.connected &&
    !state.disabled &&
    !state.sending &&
    state.textControlAvailable &&
    (!!state.text.trim() || state.attachments.length > 0)
  )
}

export function composerKeyIntent(state: ComposerKeyState): ComposerKeyIntent {
  if (state.key === 'Escape') return 'blur'
  if (state.key === 'Enter' && !state.isComposing) {
    if (state.metaKey || state.ctrlKey) return 'submit'
    // native owns Return through onSubmitEditing. handling it here
    // too double-sends, and skipping onSubmitEditing makes Enter a no-op
    // because the native keydown never delivers Enter to onKeyPress.
    if (state.web && !state.shiftKey) return 'submit'
  }
  return 'allow'
}

export function textFromSubmitEvent(eventOrText: unknown) {
  if (typeof eventOrText === 'string') return eventOrText
  const nativeEvent = (eventOrText as { nativeEvent?: { text?: unknown; value?: unknown } } | undefined)
    ?.nativeEvent
  if (typeof nativeEvent?.text === 'string') return nativeEvent.text
  return typeof nativeEvent?.value === 'string' ? nativeEvent.value : undefined
}

// a large single insertion is a paste, independent of the total draft size.
export const PASTED_TEXT_ATTACHMENT_THRESHOLD = 4_000

export function composerTextEdit(previous: string, next: string) {
  let start = 0
  while (start < previous.length && start < next.length && previous[start] === next[start]) start++
  let previousEnd = previous.length
  let nextEnd = next.length
  while (previousEnd > start && nextEnd > start && previous[previousEnd - 1] === next[nextEnd - 1]) {
    previousEnd--
    nextEnd--
  }
  return { start, end: previousEnd, inserted: next.slice(start, nextEnd) }
}

export type AgentCommand = { name: string; description?: string }

// the agent's slash commands that complete a draft still on its leading `/word`:
// prefix matches first, then names containing the word. a typed full name ends it.
export function slashCommandMatches(draft: string, commands: readonly AgentCommand[] | null | undefined) {
  const query = /^\/(\S*)$/.exec(draft)?.[1].toLowerCase()
  if (query === undefined || !commands?.length) return []
  const named = commands.map((command) => ({ command, name: command.name.toLowerCase() }))
  if (named.some(({ name }) => name === query)) return []
  return [
    ...named.filter(({ name }) => name.startsWith(query)),
    ...named.filter(({ name }) => query && !name.startsWith(query) && name.includes(query)),
  ].map(({ command }) => command)
}
