const ENTITY_MAP: Record<string, string> = {
  amp: '&',
  lt: '<',
  gt: '>',
  quot: '"',
  apos: "'",
  nbsp: ' ',
}

function decodeInlineEntities(text: string): string {
  return text.replace(/&(amp|lt|gt|quot|apos|nbsp|#\d+|#x[\da-f]+);/gi, (raw, entity: string) => {
    const lower = entity.toLowerCase()
    if (lower in ENTITY_MAP) return ENTITY_MAP[lower]
    if (lower.startsWith('#x')) {
      const cp = Number.parseInt(lower.slice(2), 16)
      return cp > 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : raw
    }
    if (lower.startsWith('#')) {
      const cp = Number.parseInt(lower.slice(1), 10)
      return cp > 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : raw
    }
    return raw
  })
}

function stripInlineFormatting(segment: string): string {
  let out = segment
  out = out.replace(/!\[([^\]]*)\]\((?:[^()\s]+|\([^()\s]*\))*(?:\s+(?:"[^"]*"|'[^']*'))?\)/g, '$1')
  out = out.replace(/!\[([^\]]*)\]\[[^\]]*\]/g, '$1')
  out = out.replace(/<img\b[^>]*\balt=(?:"([^"]*)"|'([^']*)'|([^\s>]+))[^>]*>/gi, (_, a, b, c) => a ?? b ?? c ?? '')
  out = out.replace(/<img\b[^>]*>/gi, '')
  out = out.replace(/\[([^\]]+)\]\((?:[^()\s]+|\([^()\s]*\))*(?:\s+(?:"[^"]*"|'[^']*'))?\)/g, '$1')
  out = out.replace(/\[([^\]]+)\]\[[^\]]*\]/g, '$1')
  out = out.replace(/<((?:https?:\/\/|mailto:)[^>\s]+)>/gi, '$1')
  out = out.replace(/(\*\*\*|___)([^\n]+?)\1/g, '$2')
  out = out.replace(/(\*\*|__)([^\n]+?)\1/g, '$2')
  out = out.replace(/~~([^\n]+?)~~/g, '$1')
  out = out.replace(/\*([^*\n]+?)\*/g, '$1')
  out = out.replace(/(?<![\p{L}\p{N}_])_([^_\n]+?)_(?![\p{L}\p{N}_])/gu, '$1')
  out = out.replace(/\\([!-/:-@[-`{-~])/g, '$1')
  return decodeInlineEntities(out)
}

function stripInlineMarkdown(text: string): string {
  // preserve inline code spans verbatim while stripping formatting around them
  const codeSpan = /(`+)([\s\S]*?)\1/g
  let out = ''
  let cursor = 0
  for (let match = codeSpan.exec(text); match; match = codeSpan.exec(text)) {
    if (match.index > cursor) out += stripInlineFormatting(text.slice(cursor, match.index))
    out += match[2].trim()
    cursor = match.index + match[0].length
  }
  if (cursor < text.length) out += stripInlineFormatting(text.slice(cursor))
  return out
}

const FENCE_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/
const RULE_RE = /^ {0,3}(?:(?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})$/
const TABLE_DIVIDER_RE = /^ {0,3}\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$/

/**
 * Convert markdown prose to plain text for clipboard copy, share sheets,
 * speech synthesis, and repeated-title checks.
 */
export function markdownToPlainText(source: string): string {
  if (!source) return ''
  const lines = source.replace(/\r\n?/g, '\n').split('\n')
  const out: string[] = []
  let fenceChar = ''
  let fenceLen = 0

  for (const rawLine of lines) {
    const fence = FENCE_RE.exec(rawLine)
    if (fenceChar) {
      if (fence && fence[1][0] === fenceChar && fence[1].length >= fenceLen && !fence[2].trim()) {
        fenceChar = ''
        fenceLen = 0
      } else {
        out.push(rawLine)
      }
      continue
    }
    if (fence) {
      fenceChar = fence[1][0]
      fenceLen = fence[1].length
      continue
    }

    if (RULE_RE.test(rawLine)) {
      if (out.length && out[out.length - 1] !== '') out.push('')
      continue
    }

    let line = rawLine
    // strip leading blockquote prefixes
    line = line.replace(/^(?: {0,3}>[ \t]?)+/, '')

    if (TABLE_DIVIDER_RE.test(line) && line.includes('|')) {
      continue
    }
    if (/^ {0,3}\|.*\|[ \t]*$/.test(line)) {
      const cells = line
        .trim()
        .replace(/^\||\|$/g, '')
        .split('|')
        .map((cell) => stripInlineMarkdown(cell.trim()))
        .filter(Boolean)
      out.push(cells.join(' '))
      continue
    }

    const heading = /^ {0,3}#{1,6}[ \t]+(.*)$/.exec(line)
    if (heading) {
      line = heading[1].replace(/[ \t]+#+[ \t]*$/, '')
    } else {
      line = line.replace(/^ {0,3}(?:[*+-]|\d{1,9}[.)])[ \t]+/, '')
      line = line.replace(/^\[[ xX]\][ \t]+/, '')
    }

    out.push(stripInlineMarkdown(line))
  }

  return out.join('\n').replace(/\n{3,}/g, '\n\n').trim()
}

/**
 * Extract the opening blocks of a markdown document for compact preview cards,
 * closing an open code fence if the slice cuts mid-block.
 */
export function markdownPeekSource(source: string, maxChars = 320, maxBlocks = 4): string {
  if (!source) return ''
  const lines = source.slice(0, 4000).replace(/\r\n?/g, '\n').split('\n')
  const blocks: string[] = []
  let current: string[] = []
  let fence = ''

  const flush = () => {
    if (!current.length) return
    if (fence) {
      current.push(fence)
      fence = ''
    }
    blocks.push(current.join('\n'))
    current = []
  }

  for (const line of lines) {
    const match = FENCE_RE.exec(line)
    if (fence) {
      current.push(line)
      if (match && match[1][0] === fence[0] && match[1].length >= fence.length && !match[2].trim()) {
        fence = ''
      }
      continue
    }
    if (!line.trim()) {
      flush()
      if (blocks.length >= maxBlocks) break
      continue
    }
    if (match) fence = match[1]
    current.push(line)
  }
  flush()

  const selected: string[] = []
  let length = 0
  for (const block of blocks) {
    selected.push(block)
    length += markdownToPlainText(block).length
    if (selected.length >= maxBlocks || length > maxChars) break
  }
  return selected.join('\n\n')
}
