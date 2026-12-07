import { describe, expect, test } from 'bun:test'
import { finalReplyMessageId } from './model'
import { missingSharedIds, sharedMarkdownDocument, sharedMarkdownIds, sharedMarkdownParts } from './sharedMarkdown'

describe('shared Markdown attachments', () => {
  test('keeps Markdown around images, videos, and linked files', () => {
    const body = [
      '## Proof',
      '',
      '![Screenshot](tm-share://image-1)',
      '[Demo clip](tm-share://video-1)',
      '',
      '- **See [the report](tm-share://file-1) for details.**',
      '- [Website](https://example.com)',
    ].join('\n')
    expect(sharedMarkdownIds(body)).toEqual(['image-1', 'video-1', 'file-1'])
    expect(sharedMarkdownParts(body)).toEqual([
      { type: 'text', text: '## Proof\n\n' },
      { type: 'attachment', id: 'image-1', label: 'Screenshot' },
      { type: 'attachment', id: 'video-1', label: 'Demo clip' },
      { type: 'text', text: '\n- **See the report for details.**\n- [Website](https://example.com)' },
      { type: 'attachment', id: 'file-1', label: '' },
    ])
  })

  test('leaves fenced, indented and inline code and escaped markup intact', () => {
    const body = [
      '> ```md',
      '> [Quoted code](tm-share://quoted-code)',
      '> ```',
      '',
      '    ![Indented example](tm-share://indented-code)',
      '',
      '`` ` [Inline code](tm-share://inline-code) ` ``',
      '\\[Escaped](tm-share://escaped)',
    ].join('\n')
    expect(sharedMarkdownParts(body)).toEqual([{ type: 'text', text: body }])
  })

  test('streams and rewrites the open tail without reparsing a completed attachment run', () => {
    const prefix = 'Intro\n\n![Proof](tm-share://image)\n'
    const complete = `${prefix}Text with [a file](tm-share://file)\n\n\x60\x60\x60md\n[x](tm-share://example)\n\x60\x60\x60\n`
    const first = sharedMarkdownDocument(prefix)
    let current = first
    for (let end = prefix.length + 1; end <= complete.length; end++) {
      const text = complete.slice(0, end)
      current = sharedMarkdownDocument(text, current)
      expect(current.parts).toEqual(sharedMarkdownParts(text))
      expect(current.parts[0]).toBe(first.parts[0])
      expect(current.parts[1]).toBe(first.parts[1])
    }
    const replacement = `${prefix}Changed [attachment](tm-share://other)`
    expect(sharedMarkdownDocument(replacement, current).parts).toEqual(sharedMarkdownParts(replacement))
  })

  test('uses the same decision form identity for every part of a final reply', () => {
    expect(finalReplyMessageId({
      kind: 'update',
      session_id: 'session-1',
      payload: { auto_open: true, replace_key: 'evt-000014:part:2/3' },
    })).toBe('session-1:evt-000014')
    expect(finalReplyMessageId({
      kind: 'update',
      session_id: 'session-1',
      payload: { auto_open: true, replace_key: 'msg-native' },
    })).toBe('msg-native')
  })

  test('missingSharedIds skips shares already resolved in the feed map', () => {
    const known = new Map<string, { id: string }>([
      ['share-1', { id: 'share-1' }],
      ['share-2', { id: 'share-2' }],
    ])
    expect(missingSharedIds(['share-1', 'share-2'], known)).toEqual([])
    expect(missingSharedIds(['share-1', 'share-3', 'share-2'], known)).toEqual(['share-3'])
    expect(missingSharedIds(['share-1'], undefined)).toEqual(['share-1'])
  })
})
