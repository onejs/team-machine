import { markdownishToBlocks } from './summaryBlocks'

// plain-script test (run via `bun <file>`), matching the repo's other model tests.
let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) {
    console.log(`ok   ${name}`)
  } else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

// real daemon summary body shape: indented bullets, nested sub-bullets at a
// deeper indent, terminal-wrapped continuation lines, hyphen-split words.
const realSample = [
  'Current state: the session is currently unable to continue authenticated work because token refresh is failing, so it is effectively blocked on re-',
  '  authentication.',
  '  - Worker: ab-mq1zf9bl-16636',
  '  - Files touched: None shown in this activity.',
  '  - Errors:',
  '      - Received 401 Unauthorized from auth refresh endpoint.',
  '      - Message indicates the refresh token was already used to generate a new',
  '        access token.',
  '  - Blocked/waiting: user must log out and sign in again.',
].join('\n')

{
  const blocks = markdownishToBlocks(realSample)
  const para = blocks.find((b) => b.t === 'p') as { t: 'p'; text: string } | undefined
  check('leading paragraph parses', !!para)
  check(
    'hyphen wrap glued without space',
    !!para && para.text.includes('re-authentication') && !para.text.includes('re- authentication'),
    para?.text
  )
  const ul = blocks.find((b) => b.t === 'ul') as
    | { t: 'ul'; items: { lead?: string; text: string; depth?: number }[] }
    | undefined
  check('indented bullets parse as a list (the column-0-only bug)', !!ul, blocks)
  check('all six bullets land in one list', ul?.items.length === 6, ul?.items)
  check('lead split works on indented bullets', ul?.items[0]?.lead === 'Worker', ul?.items[0])
  check('top-level bullets have no depth', ul?.items[0]?.depth === undefined, ul?.items[0])
  check('bare group header becomes a lead', ul?.items[2]?.lead === 'Errors' && ul?.items[2]?.text === '', ul?.items[2])
  check('nested bullets carry depth 1', ul?.items[3]?.depth === 1, ul?.items[3])
  check(
    'wrapped bullet continuation joins the bullet, not a paragraph',
    !!ul?.items[4]?.text.includes('generate a new access token'),
    ul?.items[4]
  )
}

{
  // column-0 markdown bullets (summarizer output that is real markdown)
  const blocks = markdownishToBlocks('- one: alpha\n- two\n\nafter')
  const ul = blocks[0] as { t: 'ul'; items: { lead?: string; text: string }[] }
  check('column-0 bullets still parse', ul.t === 'ul' && ul.items.length === 2)
  check('blank line ends the list', blocks[1]?.t === 'p')
}

{
  // headings, code fences, and bullet glyph variants
  const blocks = markdownishToBlocks('## Title\n```\ncode line\n```\n• dot bullet')
  check('heading parses', blocks[0]?.t === 'h')
  check('code fence parses', blocks[1]?.t === 'code')
  check('• bullet glyph parses', blocks[2]?.t === 'ul')
}

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('summaryBlocks: all tests passed')
