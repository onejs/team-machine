import { renderMarkdownBlock } from 'one/markdown'
import {
  ensureShareMarkdownClientsRegistered,
  SHARE_MARKDOWN_COMPONENTS,
} from '~/interface/tm/interactiveMarkdown/allowlist'

const MAX_BLOCK_BYTES = 64 * 1024

export async function POST(request: Request) {
  const source = await request.text()
  if (!source.trim()) {
    return Response.json({ error: 'Empty Markdown block' }, { status: 400 })
  }
  if (source.length > MAX_BLOCK_BYTES) {
    return Response.json({ error: 'Markdown block exceeds 64 KB limit' }, { status: 413 })
  }
  ensureShareMarkdownClientsRegistered()
  try {
    const envelope = await renderMarkdownBlock(source, {
      components: SHARE_MARKDOWN_COMPONENTS,
    })
    return Response.json(envelope)
  } catch (error) {
    const message = error instanceof Error ? error.message : 'Invalid Markdown component block'
    return Response.json({ error: message }, { status: 400 })
  }
}
