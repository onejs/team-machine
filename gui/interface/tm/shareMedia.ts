import type { ShareItem } from '~/features/tm/types'

const VIDEO_EXTENSIONS = /\.(mp4|m4v|mov|webm)$/i
const IMAGE_EXTENSIONS = /\.(gif|jpe?g|png|svg|webp|ico|heic)$/i
export const isImagePath = (path: string) => IMAGE_EXTENSIONS.test(path)
export const isMarkdownPath = (path: string) => /\.(md|mdx|markdown)$/i.test(path)
const JSON_EXTENSIONS = /\.json$/i
const DIFF_EXTENSIONS = /\.(diff|patch)$/i
const TEXT_EXTENSIONS = /\.(txt|log|csv|diff|patch|ya?ml|toml|xml|css|[cm]?[jt]sx?|py|rb|rs|go|java|kt|swift|sh|zsh|sql|c|cc|cpp|h|hpp|m|mm)$/i
const CODE_EXTENSIONS = /\.(log|csv|diff|patch|ya?ml|toml|xml|css|json|[cm]?[jt]sx?|py|rb|rs|go|java|kt|swift|sh|zsh|sql|c|cc|cpp|h|hpp|m|mm)$/i

export function shareMimeType(item: Pick<ShareItem, 'mimeType' | 'path' | 'title'>): string {
  const mime = item.mimeType?.toLowerCase()
  if (mime && mime !== 'application/octet-stream') return mime
  const name = item.path || item.title
  if (/\.mp4$/i.test(name)) return 'video/mp4'
  if (/\.m4v$/i.test(name)) return 'video/x-m4v'
  if (/\.mov$/i.test(name)) return 'video/quicktime'
  if (/\.webm$/i.test(name)) return 'video/webm'
  if (isMarkdownPath(name)) return 'text/markdown'
  if (JSON_EXTENSIONS.test(name)) return 'application/json'
  if (/\.html?$/i.test(name)) return 'text/html'
  if (/\.glb$/i.test(name)) return 'model/gltf-binary'
  if (TEXT_EXTENSIONS.test(name)) return 'text/plain'
  return mime || 'application/octet-stream'
}

export function shareIsModel(item: Pick<ShareItem, 'mimeType' | 'path' | 'title'>): boolean {
  return shareMimeType(item) === 'model/gltf-binary'
}

export function shareIsVideo(item: Pick<ShareItem, 'mimeType' | 'path' | 'title'>): boolean {
  return shareMimeType(item).startsWith('video/') || VIDEO_EXTENSIONS.test(item.path || item.title)
}

// The one image predicate. `classifyShareItem` routes through this too, so the
// conversation's image gallery holds exactly what ShareFileViewer paints as an
// image — a set built on a second opinion would put members in the pager that
// the viewer refuses to draw, and leave out ones it does.
export function shareIsImage(item: Pick<ShareItem, 'mimeType' | 'path' | 'title'>): boolean {
  const mime = shareMimeType(item)
  if (mime.startsWith('image/')) return true
  // an explicit, recognized mime wins over the filename: a share the daemon
  // typed as text or markdown is not an image because it happens to end in
  // `.svg`. octet-stream means the daemon inferred nothing, so the extension is
  // all there is (older shares carry it for every file).
  if (mime !== 'application/octet-stream') return false
  return isImagePath(item.path || item.title)
}

export function shareIsText(item: Pick<ShareItem, 'mimeType' | 'path' | 'title'>): boolean {
  const mime = shareMimeType(item)
  return mime.startsWith('text/') || mime === 'application/json'
}

export function shareIsCode(item: Pick<ShareItem, 'mimeType' | 'path' | 'title'>): boolean {
  const mime = shareMimeType(item)
  if (!mime.startsWith('text/') && mime !== 'application/json') return false
  if (mime !== 'text/plain') return true
  return CODE_EXTENSIONS.test(item.path ?? '') || CODE_EXTENSIONS.test(item.title)
}

export function shareIsDiff(item: Pick<ShareItem, 'mimeType' | 'path' | 'title'>): boolean {
  const mime = shareMimeType(item)
  if (mime === 'text/x-diff' || mime === 'text/x-patch') return true
  return DIFF_EXTENSIONS.test(item.path ?? '') || DIFF_EXTENSIONS.test(item.title)
}
