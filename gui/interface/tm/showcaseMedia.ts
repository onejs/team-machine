import { One } from 'one'
import { useEffect, useState } from 'react'
import { SHOWCASE_GALLERY_ITEMS } from '~/features/tm/showcaseAssets'
import { registerShowcaseImageUrls } from './interactiveMarkdown/items'

registerShowcaseImageUrls(SHOWCASE_GALLERY_ITEMS)

export type ResolvedShowcasePhoto = {
  readonly id: string
  readonly title: string
  readonly url: string
}

function webPhotos(): readonly ResolvedShowcasePhoto[] {
  return SHOWCASE_GALLERY_ITEMS.map((item) => ({
    id: item.id,
    title: item.title,
    url: `/showcase-media/${item.id}.png`,
  }))
}

function decodeBase64Bytes(dataUrl: string): Uint8Array {
  const comma = dataUrl.indexOf(',')
  const raw = comma === -1 ? dataUrl : dataUrl.slice(comma + 1)
  const binary = atob(raw)
  const out = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i)
  return out
}

let nativePhotoPromise: Promise<readonly ResolvedShowcasePhoto[]> | null = null

async function materializeNativePhotos(): Promise<readonly ResolvedShowcasePhoto[]> {
  if (nativePhotoPromise) return nativePhotoPromise
  nativePhotoPromise = (async () => {
    const fs = One.FileSystem
    if (!fs?.Directory || !fs?.File || !fs?.Paths?.cache) {
      return SHOWCASE_GALLERY_ITEMS
    }
    try {
      const dir = new fs.Directory(fs.Paths.cache, 'tm-markdown-showcase')
      await fs.makeDirectory(dir.uri, true)
      const resolved: ResolvedShowcasePhoto[] = []
      for (const item of SHOWCASE_GALLERY_ITEMS) {
        const file = new fs.File(dir.uri, `${item.id}.png`)
        const info = await fs.getInfo(file.uri).catch(() => ({ exists: false }))
        if (!info.exists) {
          await file.write(decodeBase64Bytes(item.url))
        }
        resolved.push({ id: item.id, title: item.title, url: file.uri })
      }
      return resolved
    } catch {
      return SHOWCASE_GALLERY_ITEMS
    }
  })()
  return nativePhotoPromise
}

let resolvedNativePhotos: readonly ResolvedShowcasePhoto[] | null = null

export function useShowcasePhotos(): readonly ResolvedShowcasePhoto[] {
  const [photos, setPhotos] = useState<readonly ResolvedShowcasePhoto[]>(() =>
    One.platform === 'web'
      ? webPhotos()
      : (resolvedNativePhotos ?? []),
  )

  useEffect(() => {
    if (One.platform === 'web') return
    if (resolvedNativePhotos) {
      setPhotos(resolvedNativePhotos)
      return
    }
    let active = true
    void materializeNativePhotos().then((next) => {
      resolvedNativePhotos = next
      registerShowcaseImageUrls(next)
      if (active) setPhotos(next)
    })
    return () => {
      active = false
    }
  }, [])

  return photos
}
