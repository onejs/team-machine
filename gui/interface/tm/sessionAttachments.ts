import { shareFileName } from '~/features/share/shareCacheModel'
import type { ShareItem } from '~/features/tm/types'
import { shareIsImage } from './shareMedia'

// Shares from the timeline and share catalog use the same display groups.
// Renderers resolve the URLs when a person opens a share.

export type AttachmentClass = 'image' | 'file' | 'link'

// classify a share for attachment display. image-ness is shareMedia's
// `shareIsImage` — the SAME predicate ShareFileViewer uses to decide it is
// painting an image — because the gallery set and the viewer have to agree:
// anything the viewer opens as an image is a member of the session's image
// gallery, and anything it does not is not. folders and other files stack as
// file rows; urls are links. `session` shares are not attachments and are
// filtered out upstream (see attachmentShares).
export function classifyShareItem(item: ShareItem): AttachmentClass | null {
  if (item.kind === 'url') return 'link'
  if (item.kind === 'file') return shareIsImage(item) ? 'image' : 'file'
  if (item.kind === 'folder') return 'file'
  return null
}

// the shares that count as conversation attachments, oldest → newest. drops
// `session` cross-links and anything unclassifiable, and sorts chronologically so
// they interleave into the chat feed in the order they were shared.
export function attachmentShares(items: readonly ShareItem[]): ShareItem[] {
  return items
    .filter((item) => classifyShareItem(item) !== null)
    .slice()
    .sort((a, b) => a.createdAtMs - b.createdAtMs)
}

// the attachments menu splits shares into one combined image gallery, a list of
// files, and a list of links — newest first (what a menu wants), because the menu
// is a random-access index of everything shared, not a chronological stream.
export type AttachmentPartition = {
  images: ShareItem[]
  files: ShareItem[]
  links: ShareItem[]
  total: number
}

export function partitionAttachments(items: readonly ShareItem[]): AttachmentPartition {
  const ordered = attachmentShares(items).reverse()
  const images: ShareItem[] = []
  const files: ShareItem[] = []
  const links: ShareItem[] = []
  for (const item of ordered) {
    const cls = classifyShareItem(item)
    if (cls === 'image') images.push(item)
    else if (cls === 'file') files.push(item)
    else if (cls === 'link') links.push(item)
  }
  return { images, files, links, total: images.length + files.length + links.length }
}

// how many attachments a conversation has — drives the top-bar menu count badge.
export function attachmentCount(items: readonly ShareItem[]): number {
  return attachmentShares(items).length
}

// a group in the inline chat feed. adjacent image shares collapse into one
// `gallery` (a filmstrip of proof); each non-image file/folder is its own `file`
// row; each url is a `link` chip. the chat feed fuses back-to-back file and
// link rows into one `cards` group so they lay out together. groups carry
// createdAtMs so the feed can interleave them with messages by timestamp.
export type AttachmentGroup =
  | { type: 'gallery'; id: string; createdAtMs: number; items: ShareItem[] }
  | { type: 'cards'; id: string; createdAtMs: number; items: ShareItem[] }
  | { type: 'file'; id: string; createdAtMs: number; item: ShareItem }
  | { type: 'link'; id: string; createdAtMs: number; item: ShareItem }

export type SingleAttachmentGroup = Extract<AttachmentGroup, { item: ShareItem }>

export function attachmentGroupItems(group: AttachmentGroup): ShareItem[] {
  return 'items' in group ? group.items : [group.item]
}

export function singleAttachmentGroup(item: ShareItem): SingleAttachmentGroup {
  return { type: item.kind === 'url' ? 'link' : 'file', id: item.id, createdAtMs: item.createdAtMs, item }
}

const USER_ATTACHMENT_PATH_RE = /(?:^|\/)attachments\/att-[0-9a-f]{32}\.[a-z0-9]{1,10}$/i

// files uploaded from the composer land under ~/.team-machine/attachments/att-<hex>.<ext>,
// so the chat feed aligns them on the trailing side next to the sender's bubble.
export function isUserAttachmentShare(item: Pick<ShareItem, 'path'>): boolean {
  return !!item.path && USER_ATTACHMENT_PATH_RE.test(item.path)
}

export function isUserAttachmentGroup(group: AttachmentGroup): boolean {
  const items = attachmentGroupItems(group)
  return items.length > 0 && items.every(isUserAttachmentShare)
}

export function attachmentGroupRenderKey(group: AttachmentGroup): string {
  const items = attachmentGroupItems(group)
  const itemKey = items
    .map((item) =>
      [
        item.id,
        item.kind,
        item.title,
        item.subtitle ?? '',
        item.path ?? '',
        item.url ?? '',
        item.mimeType ?? '',
        item.createdAtMs,
      ].join('\u001f')
    )
    .join('\u001e')
  return [group.type, group.id, group.createdAtMs, itemKey].join('\u001f')
}

// build the ordered inline-feed groups. runs of consecutive image shares fuse
// into a single gallery so several screenshots read as one filmstrip rather than
// a stack of separate rows; a non-image share flushes the current run.
export function buildAttachmentFeedGroups(items: readonly ShareItem[]): AttachmentGroup[] {
  const ordered = attachmentShares(items)
  const groups: AttachmentGroup[] = []
  let run: ShareItem[] = []

  const flushRun = () => {
    if (run.length === 0) return
    groups.push({
      type: 'gallery',
      id: `gallery-${run[0].id}`,
      createdAtMs: run[0].createdAtMs,
      items: run,
    })
    run = []
  }

  for (const item of ordered) {
    const cls = classifyShareItem(item)
    if (cls === 'image') {
      run.push(item)
      continue
    }
    flushRun()
    if (cls === 'link') {
      groups.push({ type: 'link', id: item.id, createdAtMs: item.createdAtMs, item })
    } else {
      groups.push({ type: 'file', id: item.id, createdAtMs: item.createdAtMs, item })
    }
  }
  flushRun()
  return groups
}

// THE ordered image set for a conversation: every image share it holds, oldest →
// newest, deduplicated by share id. one authority, used by every surface that can
// open the fullscreen viewer — the inline chat feed, the attachments menu, and
// the share PiP's viewer — so a tapped image opens at itself and swipes across
// the whole conversation instead of across whatever that one surface happened to
// render.
//
// creation order is the ordering because it is the order the shares arrived in
// and the order the feed already paints, and because the daemon makes it a total
// order: `next_explicit_share_created_at` gives each new explicit share
// max(now, previous + 1) (src/share.rs), so two shares in the same millisecond
// still land on distinct, increasing timestamps.
//
// identity is the share id, never the filename or the url. an explicit share id
// carries its creation time and an event nonce (`explicit_share_id`), so sharing
// the same file twice is two members and the same share seen twice is one.
export function sessionImageShares(items: readonly ShareItem[]): ShareItem[] {
  const images: ShareItem[] = []
  const seen = new Set<string>()
  for (const item of attachmentShares(items)) {
    if (classifyShareItem(item) !== 'image') continue
    if (seen.has(item.id)) continue
    seen.add(item.id)
    images.push(item)
  }
  return images
}

// the same set, derived from already-built feed groups (an inbox thread fuses
// groups from several thread items, so it has groups rather than one share list).
export function attachmentGalleryItems(groups: readonly AttachmentGroup[]): ShareItem[] {
  return sessionImageShares(
    groups.flatMap((group) => (group.type === 'gallery' ? group.items : []))
  )
}

export type SessionImageGallery = {
  urls: string[]
  names: string[]
  indexById: ReadonlyMap<string, number>
}

// pair the ordered set with the urls resolved for it. `urls[i]` belongs to
// `images[i]`; a member whose bytes have not resolved yet is dropped, because a
// gallery slot with no image is a blank page the user can swipe onto. Dropping
// members renumbers them, which is exactly why every surface has to take a
// tapped image's index from `indexById` rather than from its own render loop.
//
// `override` lets a surface that already holds an image supply that image's url
// for its own slot: the share viewer and this list both resolve the same cache
// entry, but not necessarily on the same frame.
export function sessionImageGallery(
  images: readonly ShareItem[],
  urls: readonly string[],
  { override }: { override?: { id: string; url: string } } = {}
): SessionImageGallery {
  const entries: { id: string; url: string; title: string }[] = []
  for (let i = 0; i < images.length; i += 1) {
    const image = images[i]
    if (!image) continue
    const url = override && image.id === override.id ? override.url : urls[i]
    if (!url) continue
    entries.push({ id: image.id, url, title: shareFileName(image) })
  }
  return {
    urls: entries.map((item) => item.url),
    names: entries.map((item) => item.title),
    indexById: new Map(entries.map((item, index) => [item.id, index])),
  }
}
