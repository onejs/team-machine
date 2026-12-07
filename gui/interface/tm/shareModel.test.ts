import type { ShareItem, Site } from '~/features/tm/types'
import { buildShareFolderRows, buildShareRootRows, groupWorkspaceFolders, shareLeadInsets } from './shareModel'

const failures: string[] = []
function assert(condition: unknown, message: string) {
  if (!condition) failures.push(message)
}

function file(id: string, projectId: string, createdAtMs = 1): ShareItem {
  return { id, kind: 'file', title: id, projectId, createdAtMs }
}
function folder(id: string, projectId: string, createdAtMs = 1): ShareItem {
  return { id, kind: 'folder', title: id, projectId, createdAtMs }
}
function url(id: string, createdAtMs = 1): ShareItem {
  return { id, kind: 'url', title: id, url: `http://localhost/${id}`, createdAtMs }
}
function session(id: string, createdAtMs = 1): ShareItem {
  return { id, kind: 'session', title: id, sessionId: id, createdAtMs }
}
function explicitFile(id: string, projectId: string, createdAtMs = 1): ShareItem {
  return { id, kind: 'file', title: id, projectId, createdAtMs, autoOpen: true }
}
function site(id: string, port: number): Site {
  return {
    id,
    sessionId: 'auto-local',
    title: `Vite · :${port}`,
    scheme: 'http',
    host: 'localhost',
    port,
    url: `http://localhost:${port}`,
    exposedAtMs: port,
  }
}

const name = (projectId: string) => ({ 'p-one': 'one', 'p-two': 'two' })[projectId] ?? projectId

// ── the core bug: a flat ~200-item root must collapse to one folder per workspace
{
  const items: ShareItem[] = [
    ...Array.from({ length: 120 }, (_, i) => file(`a-${i}`, 'p-one')),
    ...Array.from({ length: 80 }, (_, i) => folder(`b-${i}`, 'p-two')),
  ]
  const folders = groupWorkspaceFolders(items, name)
  assert(folders.length === 2, `200 flat items should collapse to 2 workspace folders, got ${folders.length}`)
  const one = folders.find((f) => f.projectId === 'p-one')
  assert(one?.kind === 'folder', 'a workspace row is a drillable folder')
  assert(one?.title === 'one', 'workspace folder uses the project display name')
  assert(one?.subtitle === '120 items', `workspace folder shows its item count, got ${one?.subtitle}`)
}

// ── singular count label
{
  const folders = groupWorkspaceFolders([file('only', 'p-two')], name)
  assert(folders[0]?.subtitle === '1 item', `single item should read "1 item", got ${folders[0]?.subtitle}`)
}

// ── folders are sorted by display name, not insertion order
{
  const folders = groupWorkspaceFolders([file('z', 'p-two'), file('a', 'p-one')], name)
  assert(folders.map((f) => f.title).join(',') === 'one,two', 'workspace folders sort by name')
}

// ── items without a projectId can't be drilled into, so they're excluded
{
  const orphan: ShareItem = { id: 'x', kind: 'file', title: 'x', createdAtMs: 1 }
  assert(groupWorkspaceFolders([orphan], name).length === 0, 'project-less items are excluded from workspaces')
}

// ── root rows: Files then Ports, with session items dropped entirely
{
  const rows = buildShareRootRows([url('u1'), session('s1'), file('f1', 'p-one'), folder('d1', 'p-two')], name)
  const sections = rows.filter((r) => r.kind === 'section').map((r) => (r as { label: string }).label)
  assert(sections.join(',') === 'Files,Ports', `section order should be Files,Ports, got ${sections.join(',')}`)
  // two workspace folder rows (p-one, p-two) + one url row; the session is not surfaced.
  const itemRows = rows.filter((r) => r.kind === 'item')
  assert(itemRows.length === 3, `expected 3 item rows (1 url + 2 workspaces), got ${itemRows.length}`)
  assert(!rows.some((r) => r.kind === 'item' && r.item.kind === 'session'), 'session items are not shown in the share root')
}

// ── empty sections are omitted
{
  const rows = buildShareRootRows([file('f1', 'p-one')], name)
  const labels = rows.filter((r) => r.kind === 'section').map((r) => (r as { label: string }).label)
  assert(labels.join(',') === 'Files', `only non-empty sections appear, got ${labels.join(',')}`)
}

// ── explicit file/folder shares surface directly and do not inflate workspace grouping
{
  const rows = buildShareRootRows([explicitFile('shared.md', 'p-one'), file('f1', 'p-one')], name)
  const labels = rows.filter((r) => r.kind === 'section').map((r) => (r as { label: string }).label)
  assert(labels.join(',') === 'Files,Shared', `explicit shares get their own section, got ${labels.join(',')}`)
  const workspace = rows.find((r) => r.kind === 'item' && r.item.id === 'share-workspace-p-one')
  assert(workspace?.kind === 'item' && workspace.item.subtitle === '1 item', `workspace count should exclude explicit share, got ${workspace?.kind === 'item' ? workspace.item.subtitle : 'missing'}`)
}

// ── selected workspace root gets one top Files row before sections
{
  const rows = buildShareRootRows([file('f1', 'p-one')], name, { scopedProjectId: 'p-one' })
  const first = rows[0]
  assert(first?.kind === 'item' && first.item.title === 'Files', 'selected workspace root starts with a Files row')
  assert(first?.kind === 'item' && first.item.subtitle === 'one', `Files row subtitle should be project name, got ${first?.kind === 'item' ? first.item.subtitle : 'missing'}`)
}

// ── ports come from live site rows even when there is no explicit URL share
{
  const rows = buildShareRootRows([file('f1', 'p-one')], name, { sites: [site('site-auto-local-3000', 3000)] })
  const port = rows.find((r) => r.kind === 'item' && r.item.id === 'share-url-site-auto-local-3000')
  assert(port?.kind === 'item' && port.item.url === 'http://localhost:3000', 'live site rows surface under Ports')
  const labels = rows.filter((r) => r.kind === 'section').map((r) => (r as { label: string }).label)
  assert(labels.join(',') === 'Files,Ports', `site rows should create a Ports section, got ${labels.join(',')}`)
}

// ── explicit URL shares replace duplicate live port rows by URL
{
  const rows = buildShareRootRows([{ ...url('u1', 50), url: 'http://localhost:3000' }], name, {
    sites: [site('site-auto-local-3000', 3000)],
  })
  const portItems = rows.filter((r) => r.kind === 'item' && r.item.kind === 'url')
  assert(portItems.length === 1, `duplicate live and explicit URLs should collapse to one row, got ${portItems.length}`)
  assert(portItems[0]?.kind === 'item' && portItems[0].item.id === 'u1', 'explicit URL row should win duplicate URL collapse')
}

// ── the two spellings the daemon actually produces are one port, not two:
// `tm share` stores `http://localhost:3000/`, `sites::expose` stores it without
// the trailing slash. keying on the raw strings listed the port twice.
{
  const rows = buildShareRootRows([{ ...url('u1', 50), url: 'http://localhost:3000/' }], name, {
    sites: [site('site-auto-local-3000', 3000)],
  })
  const portItems = rows.filter((r) => r.kind === 'item' && r.item.kind === 'url')
  assert(portItems.length === 1, `trailing-slash spellings should collapse to one row, got ${portItems.length}`)
  assert(portItems[0]?.kind === 'item' && portItems[0].item.id === 'u1', 'the explicit share still wins the collapse')
}

// ── a share that names a PATH on a loopback server still exposes that server,
// under the share's own title, so keying the site on the full url listed the
// same name twice in Ports. The site is the server, so it collapses.
{
  const rows = buildShareRootRows([{ ...url('u1', 50), title: 'deck B', url: 'http://localhost:3000/api/version' }], name, {
    sites: [{ ...site('site-auto-local-3000', 3000), title: 'deck B' }],
  })
  const portItems = rows.filter((r) => r.kind === 'item' && r.item.kind === 'url')
  assert(portItems.length === 1, `a path share and its site are one row, got ${portItems.length}`)
  assert(portItems[0]?.kind === 'item' && portItems[0].item.id === 'u1', 'the explicit path share is the row that survives')
}

// ── loopback aliases are the same server: a share written against 127.0.0.1
// collapses the site recorded as localhost, and vice versa.
{
  const rows = buildShareRootRows([{ ...url('u1', 50), url: 'http://127.0.0.1:3000/' }], name, {
    sites: [site('site-auto-local-3000', 3000)],
  })
  const portItems = rows.filter((r) => r.kind === 'item' && r.item.kind === 'url')
  assert(portItems.length === 1, `loopback aliases are one server, got ${portItems.length}`)
}

// ── re-sharing a url keeps the NEWEST share of it. The list arrives
// newest-first, and taking whichever came last kept the oldest, so a fresh
// share of a url shared before looked like it had done nothing.
{
  const rows = buildShareRootRows([
    { ...url('newer', 90), title: 'deck A', url: 'http://localhost:4285/' },
    { ...url('older', 10), title: 'old probe', url: 'http://localhost:4285/' },
  ], name)
  const portItems = rows.filter((r) => r.kind === 'item' && r.item.kind === 'url')
  assert(portItems.length === 1, `one url is one row, got ${portItems.length}`)
  assert(portItems[0]?.kind === 'item' && portItems[0].item.id === 'newer', 'the newest share of a url wins')
}

// a non-root trailing slash is path identity, so `/reports` and `/reports/`
// remain two explicit shares.
{
  const rows = buildShareRootRows([
    { ...url('u1', 50), url: 'http://localhost:3000/reports' },
    { ...url('u2', 51), url: 'http://localhost:3000/reports/' },
  ], name)
  const portItems = rows.filter((r) => r.kind === 'item' && r.item.kind === 'url')
  assert(portItems.length === 2, `path trailing slashes stay distinct, got ${portItems.length}`)
}

// ── folder drill-down rows are a plain list, no sections
{
  const rows = buildShareFolderRows([file('a', 'p-one'), folder('b', 'p-one')])
  assert(rows.every((r) => r.kind === 'item'), 'folder rows are all items, no section headers')
  assert(rows.length === 2, 'folder rows preserve each item')
}

// ── split-view share top inset clears header when a question lead is present
{
  const withLead = shareLeadInsets(true, 48, 76)
  assert(withLead.containerTopInset === 48, 'lead container receives the top header inset')
  assert(withLead.markdownTopInset === 0, 'markdown avoids double top inset below a lead')
  assert(withLead.bottomInset === 76, 'bottom dock clearance is preserved')
  const withoutLead = shareLeadInsets(false, 48, 76)
  assert(withoutLead.containerTopInset === 0, 'no container top inset without a lead')
  assert(withoutLead.markdownTopInset === 48, 'markdown receives the top header inset when alone')
}

if (failures.length) {
  console.error(`SHARE_MODEL_FAIL ${failures.join('; ')}`)
  process.exit(1)
}
console.log('shareModel.test passed')
