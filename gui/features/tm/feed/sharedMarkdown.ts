export type SharedMarkdownPart =
  | { type: 'text'; text: string }
  | { type: 'attachment'; id: string; label: string }

type SharedMarkdownDocument = {
  source: string
  parts: SharedMarkdownPart[]
  ids: readonly string[]
  checkpoint?: { offset: number; count: number }
}

const shareLink = /\\.|(?<!`)(`+)(?!`).*?(?<!`)\1(?!`)|!?\[((?:\\.|[^\[\]\\]|\[(?:\\.|[^\]\\])*\])*)\]\(tm-share:\/\/([\w.-]+)\)/g
const noIds: readonly string[] = []

export function sharedMarkdownDocument(source: string, previous?: SharedMarkdownDocument): SharedMarkdownDocument {
  if (source === previous?.source) return previous
  if (!source.includes('tm-share://')) return { source, parts: [{ type: 'text', text: source }], ids: noIds }

  // a completed attachment run starts a new markdown document at the next line.
  let checkpoint = previous?.checkpoint && source.startsWith(previous.source.slice(0, previous.checkpoint.offset))
    ? previous.checkpoint
    : undefined
  const parts = previous && checkpoint ? previous.parts.slice(0, checkpoint.count) : []
  const inlineAttachments: SharedMarkdownPart[] = []
  let text = ''
  let fence: string | undefined
  const flush = () => {
    if (text.trim()) parts.push({ type: 'text', text })
    parts.push(...inlineAttachments.splice(0))
    text = ''
  }
  for (let offset = checkpoint?.offset ?? 0; offset < source.length;) {
    const newline = source.indexOf('\n', offset)
    const end = newline === -1 ? source.length : newline + 1
    const line = source.slice(offset, end)
    offset = end
    const content = line.replace(/^(?: {0,3}> ?)+/, '')
    const marker = content.match(/^ {0,3}(`{3,}|~{3,})/)
    if (marker) {
      const sequence = marker[1]
      if (!fence) fence = sequence
      else if (sequence[0] === fence[0] && sequence.length >= fence.length && !content.slice(marker[0].length).trim()) {
        fence = undefined
      }
      text += line
      continue
    }
    if (fence || /^( {4}|\t)/.test(content)) {
      text += line
      continue
    }
    let standalone: SharedMarkdownPart | undefined
    const rewritten = line.includes('tm-share://')
      ? line.replace(shareLink, (match, _code, label: string | undefined, id: string | undefined) => {
          if (!id) return match
          const attachment = { type: 'attachment' as const, id, label: label ?? '' }
          if (line.trim() === match) standalone = attachment
          else inlineAttachments.push({ ...attachment, label: '' })
          return label ?? ''
        })
      : line
    if (standalone) {
      flush()
      parts.push(standalone)
      if (newline !== -1) checkpoint = { offset, count: parts.length }
    } else {
      text += rewritten
      if (!line.trim() && inlineAttachments.length) {
        flush()
        if (newline !== -1) checkpoint = { offset, count: parts.length }
      }
    }
  }
  flush()
  const ids = [...new Set(parts.flatMap((part) => part.type === 'attachment' ? [part.id] : []))]
  return {
    source,
    parts,
    ids: previous && ids.length === previous.ids.length && ids.every((id, i) => id === previous.ids[i])
      ? previous.ids
      : ids,
    checkpoint,
  }
}

export function sharedMarkdownParts(body: string): SharedMarkdownPart[] {
  return sharedMarkdownDocument(body).parts
}

export function sharedMarkdownIds(body: string): string[] {
  return sharedMarkdownParts(body).flatMap((part) => part.type === 'attachment' ? [part.id] : [])
}

export function missingSharedIds(ids: readonly string[], available?: ReadonlyMap<string, unknown>): string[] {
  if (!available) return [...ids]
  const missing: string[] = []
  for (const id of ids) {
    if (!available.has(id)) missing.push(id)
  }
  return missing
}
