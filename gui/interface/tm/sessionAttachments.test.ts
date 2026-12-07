import {
  attachmentCount,
  attachmentGalleryItems,
  attachmentShares,
  buildAttachmentFeedGroups,
  classifyShareItem,
  partitionAttachments,
  sessionImageGallery,
  sessionImageShares,
} from './sessionAttachments'
import type { ShareItem } from '~/features/tm/types'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`SESSION_ATTACHMENTS_FAIL ${message}`)
    process.exit(1)
  }
}

function share(partial: Partial<ShareItem> & { id: string; createdAtMs: number }): ShareItem {
  return {
    kind: 'file',
    title: partial.id,
    ...partial,
  }
}

// ── classify ────────────────────────────────────────────────────────────────
assert(
  classifyShareItem(share({ id: 'a', createdAtMs: 1, mimeType: 'image/png' })) === 'image',
  'image mime classifies as image'
)
assert(
  classifyShareItem(share({ id: 'b', createdAtMs: 1, path: '/tmp/shot.PNG' })) === 'image',
  'image extension classifies as image when mime absent'
)
assert(
  classifyShareItem(share({ id: 'c', createdAtMs: 1, mimeType: 'text/markdown', path: 'plan.md' })) ===
    'file',
  'non-image file classifies as file'
)
assert(
  classifyShareItem(share({ id: 'd', createdAtMs: 1, kind: 'folder' })) === 'file',
  'folder classifies as file (stacks like a file row)'
)
assert(
  classifyShareItem(share({ id: 'e', createdAtMs: 1, kind: 'url', url: 'http://x' })) === 'link',
  'url classifies as link'
)
assert(
  classifyShareItem(share({ id: 'f', createdAtMs: 1, kind: 'session' })) === null,
  'session share is not an attachment'
)
// a .svg path with an explicit non-image mime is still driven by the mime.
assert(
  classifyShareItem(share({ id: 'g', createdAtMs: 1, mimeType: 'text/plain', path: 'a.svg' })) === 'file',
  'explicit mime wins over extension'
)

// ── attachmentShares: filters + chronological order ──────────────────────────
const raw: ShareItem[] = [
  share({ id: 'img2', createdAtMs: 30, mimeType: 'image/jpeg' }),
  share({ id: 'sess', createdAtMs: 20, kind: 'session' }),
  share({ id: 'img1', createdAtMs: 10, mimeType: 'image/png' }),
  share({ id: 'doc', createdAtMs: 40, mimeType: 'text/markdown', path: 'plan.md' }),
]
const ordered = attachmentShares(raw)
assert(ordered.length === 3, 'session share dropped from attachments')
assert(
  ordered.map((i) => i.id).join(',') === 'img1,img2,doc',
  'attachments sorted oldest → newest by createdAtMs'
)
assert(attachmentCount(raw) === 3, 'attachmentCount counts only real attachments')

const repeatedName = attachmentShares([
  share({ id: 'proof-event-2', createdAtMs: 51, title: 'proof.mp4', mimeType: 'video/mp4' }),
  share({ id: 'proof-event-1', createdAtMs: 50, title: 'proof.mp4', mimeType: 'video/mp4' }),
])
assert(repeatedName.length === 2, 'same-filename share events remain distinct attachments')
assert(
  repeatedName.map((item) => item.id).join(',') === 'proof-event-1,proof-event-2',
  'same-filename share events retain identity and chronological order'
)

// ── partitionAttachments: newest-first buckets for the menu ──────────────────
const part = partitionAttachments(raw)
assert(part.total === 3, 'partition total excludes session share')
assert(part.images.map((i) => i.id).join(',') === 'img2,img1', 'menu images newest-first')
assert(part.files.map((i) => i.id).join(',') === 'doc', 'menu files bucket')
assert(part.links.length === 0, 'no links in this fixture')

// ── buildAttachmentFeedGroups: adjacency fuses image runs ────────────────────
// img1, img2 are adjacent images → one gallery; doc is a file → its own row.
const groups = buildAttachmentFeedGroups(raw)
assert(groups.length === 2, 'adjacent images fuse into one gallery + a file row')
assert(groups[0].type === 'gallery', 'first group is the fused gallery')
assert(
  groups[0].type === 'gallery' && groups[0].items.map((i) => i.id).join(',') === 'img1,img2',
  'gallery holds both adjacent images in order'
)
assert(groups[0].createdAtMs === 10, 'gallery timestamp is its first image (for feed interleave)')
assert(groups[1].type === 'file' && groups[1].item.id === 'doc', 'trailing file is its own group')

// a non-image between two images breaks the run into two galleries.
const split: ShareItem[] = [
  share({ id: 'i1', createdAtMs: 1, mimeType: 'image/png' }),
  share({ id: 'log', createdAtMs: 2, mimeType: 'text/plain', path: 'build.log' }),
  share({ id: 'i2', createdAtMs: 3, mimeType: 'image/png' }),
]
const splitGroups = buildAttachmentFeedGroups(split)
assert(
  splitGroups.map((g) => g.type).join(',') === 'gallery,file,gallery',
  'a file between images splits the gallery run'
)
assert(
  attachmentGalleryItems([...splitGroups, splitGroups[0]]).map((item) => item.id).join(',') ===
    'i1,i2',
  'thread gallery keeps image order across split groups and deduplicates repeated shares'
)

// ── sessionImageShares: the conversation's one ordered image set ─────────────
// a daemon-typed image, a legacy octet-stream png, and a no-mime jpg are all
// images; the video, the doc, the folder, the link, and the session row are not.
const mixed: ShareItem[] = [
  share({ id: 'link', createdAtMs: 60, kind: 'url', url: 'http://x', title: 'site' }),
  share({ id: 'clip', createdAtMs: 50, title: 'proof.mp4', mimeType: 'video/mp4' }),
  share({ id: 'shot-b', createdAtMs: 40, title: 'shot.png', mimeType: 'image/png' }),
  share({ id: 'dir', createdAtMs: 35, kind: 'folder', title: 'out' }),
  share({ id: 'legacy', createdAtMs: 30, title: 'frame', path: '/tmp/frame.png', mimeType: 'application/octet-stream' }),
  share({ id: 'plan', createdAtMs: 25, title: 'plan.md', mimeType: 'text/markdown' }),
  share({ id: 'shot-a', createdAtMs: 20, title: 'shot.png', mimeType: 'image/png' }),
  share({ id: 'sess', createdAtMs: 10, kind: 'session' }),
]
assert(
  sessionImageShares(mixed).map((item) => item.id).join(',') === 'shot-a,legacy,shot-b',
  'session image set is creation order, images only'
)
assert(
  sessionImageShares(mixed).length === 3,
  'video, folder, markdown, link and session rows stay out of the image set'
)
// identity is the share id, so the same filename twice is two members...
assert(
  sessionImageShares(mixed).filter((item) => item.title === 'shot.png').length === 2,
  'two shares of the same filename are two gallery members'
)
// ...and the same share arriving twice is one.
assert(
  sessionImageShares([...mixed, mixed[2], mixed[6]]).map((item) => item.id).join(',') ===
    'shot-a,legacy,shot-b',
  'a repeated share id collapses to one gallery member'
)
// an image share reaching the gallery does not depend on the daemon inferring a
// mime, but an explicit non-image mime still wins over the filename.
assert(
  sessionImageShares([share({ id: 'svg', createdAtMs: 1, title: 'icon.svg', mimeType: 'text/plain' })]).length === 0,
  'a text-typed file is not an image because of its extension'
)
assert(
  sessionImageShares([share({ id: 'bare', createdAtMs: 1, title: 'bare', path: '/tmp/bare.JPEG' })]).length === 1,
  'an image extension classifies when the daemon inferred no mime'
)

// ── sessionImageGallery: index-aligned pairing, holes removed ────────────────
const set = sessionImageShares(mixed)
const paired = sessionImageGallery(set, ['a.png', 'b.png', 'c.png'])
assert(paired.urls.join(',') === 'a.png,b.png,c.png', 'resolved urls stay in set order')
assert(paired.names.length === paired.urls.length, 'gallery names stay aligned with urls')
assert(
  [...paired.indexById.entries()].map(([id, i]) => `${id}=${i}`).join(',') ===
    'shot-a=0,legacy=1,shot-b=2',
  'every member indexes to its own slot'
)
// an unresolved member is dropped, and everything after it renumbers — which is
// why a caller must read its index from indexById rather than its own loop.
const withHole = sessionImageGallery(set, ['a.png', '', 'c.png'])
assert(withHole.urls.join(',') === 'a.png,c.png', 'a member with no resolved url is dropped')
assert(withHole.indexById.get('legacy') === undefined, 'the dropped member has no index')
assert(withHole.indexById.get('shot-b') === 1, 'members after a dropped one renumber')
// the surface already painting an image supplies that image's url for its slot.
const overridden = sessionImageGallery(set, ['a.png', '', 'c.png'], { override: { id: 'legacy', url: 'file:///cached.png' } })
assert(overridden.urls.join(',') === 'a.png,file:///cached.png,c.png', 'override fills its own slot')
assert(overridden.indexById.get('legacy') === 1, 'the overridden member keeps its creation-order slot')

console.log(`SESSION_ATTACHMENTS_PASS cases=${cases}`)
