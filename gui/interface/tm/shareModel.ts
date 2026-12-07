import { sameShareUrlServer, shareUrlKey } from '~/features/tm/shareUrl'
import type { ShareItem, Site } from '~/features/tm/types'

// ── Share root grouping ────────────────────────────────────────────────────
// a workspace row counts the same projected share records its listing displays.

export type ShareRow = { kind: 'section'; id: string; label: string } | { kind: 'item'; item: ShareItem }

export type ShareRootOptions = {
  sites?: readonly Site[]
  scopedProjectId?: string
}

function workspaceShareProject(item: ShareItem): string | undefined {
  if (!item.autoOpen && (item.kind === 'file' || item.kind === 'folder')) return item.projectId
}

export function workspaceShareItems(items: readonly ShareItem[], projectId: string): ShareItem[] {
  return items.filter((item) => workspaceShareProject(item) === projectId).sort(compareFolderEntries)
}

let folderNameOrder: Intl.Collator | null = null

export function compareFolderEntries(a: ShareItem, b: ShareItem) {
  return (
    Number(b.kind === 'folder') - Number(a.kind === 'folder') ||
    (folderNameOrder ??= new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' })).compare(
      a.title,
      b.title,
    )
  )
}

// a workspace folder row minted from the project a file/folder belongs to. the
// title is the project name when known (falls back to the projectId), and the
// count is how many shared items live under it.
function workspaceFolder(
  projectId: string,
  name: string,
  count: number,
  createdAtMs: number,
  title = name
): ShareItem {
  return {
    id: `share-workspace-${projectId}`,
    kind: 'folder',
    title,
    subtitle: count > 0 ? `${count} ${count === 1 ? 'item' : 'items'}` : name,
    projectId,
    createdAtMs,
  }
}

// group the flat root share items into top-level workspace folders. file/folder
// items collapse into one folder row per projectId; the workspace's most-recent
// item timestamp orders them. items with no projectId are dropped from the
// workspace grouping (they can't be drilled into) — in practice every scanned
// file/folder carries one.
export function groupWorkspaceFolders(
  items: ShareItem[],
  projectName: (projectId: string) => string
): ShareItem[] {
  const byProject = new Map<string, { count: number; latest: number }>()
  for (const item of items) {
    const projectId = workspaceShareProject(item)
    if (!projectId) continue
    const prev = byProject.get(projectId)
    if (prev) {
      prev.count += 1
      prev.latest = Math.max(prev.latest, item.createdAtMs)
    } else {
      byProject.set(projectId, { count: 1, latest: item.createdAtMs })
    }
  }
  return [...byProject.entries()]
    .map(([projectId, { count, latest }]) =>
      workspaceFolder(projectId, projectName(projectId), count, latest)
    )
    .sort((a, b) => a.title.toLowerCase().localeCompare(b.title.toLowerCase()))
}

function siteShareItem(site: Site): ShareItem {
  return {
    id: `share-url-${site.id}`,
    kind: 'url',
    title: site.title,
    subtitle: site.url,
    url: site.url,
    projectId: site.projectId,
    sessionId: site.sessionId,
    createdAtMs: site.exposedAtMs,
  }
}

// A site is a SERVER, and sharing a loopback url is what exposes one
// (`commands/share.rs` calls `sites::expose` with the share's own title), so the
// site and the share that made it always wear the same name. Keying the site on
// the full url therefore listed that one thing twice the moment the share named
// a path: `tm share http://127.0.0.1:7777/api/version` put "TEST deck B" in the
// list beside "TEST deck B". The site drops out when any explicit share is on
// the same server, which `sameShareUrlServer` decides, so loopback aliases
// (`localhost:4297` vs `127.0.0.1:4297`) collapse too.
//
// Shares still key on the whole url among themselves: two paths on one origin
// are two different things to open.
function portItemsFromSites(sites: readonly Site[], explicitUrls: ShareItem[]): ShareItem[] {
  const byKey = new Map<string, ShareItem>()
  for (const site of sites) {
    const item = siteShareItem(site)
    if (explicitUrls.some((explicit) => sameShareUrlServer(explicit.url, item.url))) continue
    byKey.set(shareUrlKey(item.url), item)
  }
  for (const item of explicitUrls) {
    const key = shareUrlKey(item.url)
    const previous = byKey.get(key)
    // keep the newest share of each URL.
    if (previous && previous.createdAtMs >= item.createdAtMs) continue
    byKey.set(key, item)
  }
  return [...byKey.values()].sort((a, b) => a.title.localeCompare(b.title) || (a.url ?? '').localeCompare(b.url ?? ''))
}

function fileRows(
  items: ShareItem[],
  projectName: (projectId: string) => string,
  scopedProjectId?: string
): ShareItem[] {
  const workspaces = groupWorkspaceFolders(items, projectName)
  if (!scopedProjectId) return workspaces
  const existing = workspaces.find((item) => item.projectId === scopedProjectId)
  const name = projectName(scopedProjectId)
  return [
    {
      ...(existing ?? workspaceFolder(scopedProjectId, name, 0, 0)),
      id: `share-files-${scopedProjectId}`,
      title: 'Files',
      subtitle: name,
    },
  ]
}

// build the root list rows: files first, then live ports, then explicit shares.
// each section is section-header + item rows so a single list can render the
// whole screen. sections with no items are omitted. session rows are not shown.
export function buildShareRootRows(
  items: ShareItem[],
  projectName: (projectId: string) => string,
  options: ShareRootOptions = {}
): ShareRow[] {
  const urls = portItemsFromSites(options.sites ?? [], items.filter((i) => i.kind === 'url'))
  const explicitFiles = items.filter((i) => i.autoOpen && (i.kind === 'file' || i.kind === 'folder'))
  const files = fileRows(items, projectName, options.scopedProjectId)

  const rows: ShareRow[] = []
  const pushSection = (id: string, label: string, sectionItems: ShareItem[]) => {
    if (sectionItems.length === 0) return
    rows.push({ kind: 'section', id, label })
    for (const item of sectionItems) rows.push({ kind: 'item', item })
  }
  if (options.scopedProjectId) {
    for (const item of files) rows.push({ kind: 'item', item })
  } else {
    pushSection('files', 'Files', files)
  }
  pushSection('ports', 'Ports', urls)
  pushSection('shared', 'Shared', explicitFiles)
  return rows
}

// rows inside a drilled-in folder: a plain list of its items, no sections.
export function buildShareFolderRows(items: ShareItem[]): ShareRow[] {
  return items.map((item) => ({ kind: 'item' as const, item }))
}

// when a share renders a leading question/caption above markdown, the lead container
// clears the floating titlebar inset so the question never collides with the header
export function shareLeadInsets(hasLead: boolean, topInset: number, bottomInset: number) {
  return {
    containerTopInset: hasLead ? topInset : 0,
    markdownTopInset: hasLead ? 0 : topInset,
    bottomInset,
  }
}
