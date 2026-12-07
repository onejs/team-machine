type SessionIdentity = {
  id: string
  slug?: string | null
  live?: boolean | null
}

export type Mention = { start: number; end: number; id: string }

const catalogCache = new WeakMap<readonly SessionIdentity[], {
  ids: string[]
  bySlug: Map<string, SessionIdentity>
}>()
const mentionPattern = /(?<![\p{L}\p{N}_@./+\\-])@([a-z0-9][a-z0-9_-]*)(?![\p{L}\p{N}_@/-])/giu
const inlineLiteral = /(?<!`)(`+)(?!`)(?:[^`\n]|`+(?!`)|\n(?![ \t\r]*\n))*?\1(?!`)|!?\[[^\]\n]*\]\([^\n)]*\)|(?:https?:\/\/|mailto:)\S+|<\/?[A-Z][\w.-]*(?=[\s/>])(?:[^<>"']|"[^"]*"|'[^']*')*>/g
const fenceLine = /^( {0,3}(?:>[ \t]? {0,3})*)(`{3,}|~{3,})?/
export const sessionMentionLink = 'https://chat.team-machine.invalid/session/'

export function mentionAtCaret(text: string, caret: number) {
  if (caret <= 0 || !/[a-z0-9_@-]/i.test(text[caret - 1] ?? '')) return null
  const start = text.lastIndexOf('@', caret - 1)
  if (start === -1 || /[\p{L}\p{N}_@./+\\-]$/u.test(text.slice(0, start))) return null
  const query = text.slice(start + 1, caret)
  if (query && !/^[a-z0-9][a-z0-9_-]*$/i.test(query)) return null
  const suffix = /^[a-z0-9_-]*/i.exec(text.slice(caret))![0]
  const end = caret + suffix.length
  if (/[\p{L}\p{N}_@/-]/u.test(String.fromCodePoint(text.codePointAt(end) ?? 32))) return null
  return { start, end, query: query.toLowerCase() }
}

export function findMentions(text: string, sessions: readonly SessionIdentity[]): Mention[] {
  if (!text.includes('@')) return []
  let lookup = catalogCache.get(sessions)
  if (!lookup) {
    const bySlug = new Map<string, SessionIdentity>()
    for (const session of sessions) {
      if (!session.slug) continue
      const slug = session.slug.toLowerCase()
      const existing = bySlug.get(slug)
      if (!existing || (session.live && !existing.live)) bySlug.set(slug, session)
    }
    lookup = { bySlug, ids: sessions.map((row) => row.id).sort() }
    catalogCache.set(sessions, lookup)
  }
  const { bySlug, ids } = lookup
  const mentions: Mention[] = []
  for (const match of text.matchAll(mentionPattern)) {
    const label = match[1].toLowerCase()
    const slug = bySlug.get(label)
    if (slug) {
      mentions.push({ start: match.index, end: match.index + match[0].length, id: slug.id })
      continue
    }
    let low = 0
    let high = ids.length
    while (low < high) {
      const mid = (low + high) >>> 1
      if (ids[mid] < label) low = mid + 1
      else high = mid
    }
    const id = ids[low]
    if (id === label || (id?.startsWith(label) && !ids[low + 1]?.startsWith(label))) {
      mentions.push({ start: match.index, end: match.index + match[0].length, id })
    }
  }
  return mentions
}

function hasUnescapedTrailingDelimiter(before: string, delimiter: string): boolean {
  if (!before.endsWith(delimiter)) return false
  let backslashes = 0
  for (let index = before.length - delimiter.length - 1; index >= 0 && before[index] === '\\'; index -= 1) {
    backslashes += 1
  }
  return backslashes % 2 === 0
}

export function linkifyMentions(markdown: string, sessions: readonly SessionIdentity[]) {
  if (!markdown.includes('@')) return markdown
  let output = ''
  function appendText(text: string) {
    let end = 0
    for (const mention of findMentions(text, sessions)) {
      const before = text.slice(end, mention.start)
      const after = text.slice(mention.end)
      const bold = hasUnescapedTrailingDelimiter(before, '**') && after.startsWith('**')
      if (bold) {
        // step bolded @mentions down to normal weight so blue agent links stay calm
        output += before.slice(0, -2)
        output += `[${text.slice(mention.start, mention.end)}](${sessionMentionLink}${encodeURIComponent(mention.id)})`
        end = mention.end + 2
      } else {
        output += before
        output += `[${text.slice(mention.start, mention.end)}](${sessionMentionLink}${encodeURIComponent(mention.id)})`
        end = mention.end
      }
    }
    output += text.slice(end)
  }
  function appendMarkdown(text: string) {
    let offset = 0
    for (const literal of text.matchAll(inlineLiteral)) {
      appendText(text.slice(offset, literal.index))
      output += literal[0]
      offset = literal.index + literal[0].length
    }
    appendText(text.slice(offset))
  }
  let offset = 0
  if (markdown.includes('```') || markdown.includes('~~~')) {
    let fence: { offset: number; marker: string; quotes: number } | undefined
    for (const line of markdown.matchAll(/[^\n]*(?:\n|$)/g)) {
      const [leading, prefix, marker] = fenceLine.exec(line[0])!
      const quotes = prefix.split('>').length - 1
      if (fence && quotes < fence.quotes) {
        output += markdown.slice(fence.offset, line.index)
        offset = line.index
        fence = undefined
      }
      if (fence) {
        if (quotes === fence.quotes && marker?.startsWith(fence.marker) && !line[0].slice(leading.length).trim()) {
          offset = line.index + line[0].length
          output += markdown.slice(fence.offset, offset)
          fence = undefined
        }
      } else if (marker && !(marker.startsWith('`') && line[0].includes('`', leading.length))) {
        appendMarkdown(markdown.slice(offset, line.index))
        fence = { offset: line.index, marker, quotes }
      }
    }
    if (fence) return output + markdown.slice(fence.offset)
  }
  appendMarkdown(markdown.slice(offset))
  return output
}

export function sessionIdFromMentionHref(href: string) {
  if (!href.startsWith(sessionMentionLink)) return null
  const id = href.slice(sessionMentionLink.length)
  return /^[a-z0-9][a-z0-9_-]*$/i.test(id) ? id : null
}
