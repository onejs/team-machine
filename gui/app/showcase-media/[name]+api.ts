import { SHOWCASE_GALLERY_ITEMS } from '~/features/tm/showcaseAssets'

function decodeBase64Png(dataUrl: string): Uint8Array {
  const comma = dataUrl.indexOf(',')
  const raw = comma === -1 ? dataUrl : dataUrl.slice(comma + 1)
  return Uint8Array.from(atob(raw), (c) => c.charCodeAt(0))
}

export async function GET(_request: Request, { params }: { params: { name?: string } }) {
  const stem = (params.name ?? '').replace(/\.png$/i, '')
  const item = SHOWCASE_GALLERY_ITEMS.find((entry) => entry.id === stem)
  if (!item) return new Response('Not found', { status: 404 })
  const bytes = decodeBase64Png(item.url)
  return new Response(bytes as BodyInit, {
    status: 200,
    headers: {
      'content-type': 'image/png',
      'cache-control': 'public, max-age=3600',
    },
  })
}
