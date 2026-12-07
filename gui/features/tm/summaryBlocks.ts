import type { MsgBlock } from './types'

// parse a daemon summary body (markdown-ish, often PTY-derived) into render
// blocks. summaries arrive with terminal artifacts: bullets indented from
// column 0 ("  - Worker: …", "      - Received 401 …"), hard-wrapped lines
// continuing on an indented next line, and hyphen-split words at wrap points —
// all handled here so the summary lens renders a clean bullet outline.
export function markdownishToBlocks(markdown: string): MsgBlock[] {
  const blocks: MsgBlock[] = []
  const lines = markdown.split('\n')
  let paragraph: string[] = []
  let bullets: { lead?: string; text: string; depth?: number }[] = []
  // bullet depth is relative to the first bullet's indent in the run
  let bulletBaseIndent: number | null = null
  let code: string[] = []
  let inCode = false

  function flushParagraph() {
    if (paragraph.length) {
      // join terminal-wrapped lines: a trailing hyphen is a hard wrap mid-word
      // ("re-\nauthentication"), so glue those without a space.
      const text = paragraph.reduce((acc, line) => (acc.endsWith('-') ? acc + line : `${acc} ${line}`))
      blocks.push({ t: 'p', text })
      paragraph = []
    }
  }
  function flushBullets() {
    if (bullets.length) {
      blocks.push({ t: 'ul', items: bullets })
      bullets = []
    }
    bulletBaseIndent = null
  }
  function flushCode() {
    if (code.length) {
      blocks.push({ t: 'code', text: code.join('\n') })
      code = []
    }
  }

  for (const raw of lines) {
    const line = raw.trimEnd()
    if (line.trimStart().startsWith('```')) {
      if (inCode) flushCode()
      inCode = !inCode
      continue
    }
    if (inCode) {
      code.push(line)
      continue
    }
    if (!line.trim()) {
      flushParagraph()
      flushBullets()
      continue
    }
    const heading = line.match(/^#{1,4}\s+(.+)$/)
    if (heading) {
      flushParagraph()
      flushBullets()
      blocks.push({ t: 'h', text: heading[1] })
      continue
    }
    const bullet = line.match(/^(\s*)[-*•]\s+(.+)$/)
    if (bullet) {
      flushParagraph()
      const indent = bullet[1].length
      if (bulletBaseIndent === null) bulletBaseIndent = indent
      const depth = Math.max(0, Math.min(2, Math.round((indent - bulletBaseIndent) / 4)))
      const parts = bullet[2].split(/:\s+| — /)
      if (parts.length > 1) {
        bullets.push({ lead: parts[0], text: parts.slice(1).join(' — '), ...(depth && { depth }) })
      } else if (bullet[2].endsWith(':')) {
        // a bare group header like "- Errors:" — bold lead, children follow
        bullets.push({ lead: bullet[2].slice(0, -1), text: '', ...(depth && { depth }) })
      } else {
        bullets.push({ text: bullet[2], ...(depth && { depth }) })
      }
      continue
    }
    // an indented non-bullet line inside a list is a terminal-wrapped
    // continuation of the previous bullet — join it rather than flushing the
    // list into a paragraph.
    if (bullets.length && /^\s/.test(raw)) {
      const last = bullets[bullets.length - 1]
      last.text = last.text.endsWith('-') ? last.text + line.trim() : `${last.text} ${line.trim()}`
      continue
    }
    flushBullets()
    paragraph.push(line.trim())
  }
  flushParagraph()
  flushBullets()
  flushCode()
  return blocks
}
