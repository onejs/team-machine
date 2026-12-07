import { describe, expect, test } from 'bun:test'
import { markdownPeekSource, markdownToPlainText } from './markdownText'

describe('markdownToPlainText', () => {
  test('strips headings, emphasis, links, images, and lists while preserving prose', () => {
    const input = [
      '# Title Here ##',
      '',
      'Read **bold**, *italic*, ~~old~~, and `foo_bar` in [the docs](https://example.com/a_(b)).',
      '',
      '- [x] done item',
      '1. second _word_ with snake_case_id',
      '',
      '![architecture diagram](https://example.com/img.png)',
    ].join('\n')
    expect(markdownToPlainText(input)).toBe(
      [
        'Title Here',
        '',
        'Read bold, italic, old, and foo_bar in the docs.',
        '',
        'done item',
        'second word with snake_case_id',
        '',
        'architecture diagram',
      ].join('\n'),
    )
  })

  test('preserves fenced code block contents verbatim', () => {
    const input = '```ts\nconst x = **not_bold**\n// # keep comment\n```'
    expect(markdownToPlainText(input)).toBe('const x = **not_bold**\n// # keep comment')
  })

  test('formats tables without divider rows', () => {
    const input = '| lens | source |\n| --- | --- |\n| terminal | `PTY` |'
    expect(markdownToPlainText(input)).toBe('lens source\nterminal PTY')
  })
})

describe('markdownPeekSource', () => {
  test('takes up to 4 opening blocks and closes truncated fences', () => {
    const input = [
      '# Heading',
      '',
      '```ts',
      'const a = 1',
      '',
      'const b = 2',
    ].join('\n')
    expect(markdownPeekSource(input)).toBe('# Heading\n\n```ts\nconst a = 1\n\nconst b = 2\n```')
  })

  test('stops once plain text exceeds budget', () => {
    const long = 'a'.repeat(350)
    const input = `${long}\n\nsecond block\n\nthird block`
    expect(markdownPeekSource(input)).toBe(long)
  })
})
