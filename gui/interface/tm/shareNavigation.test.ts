import { strict as assert } from 'node:assert'
import { parseShareFolderRouteParams, shareFolderHref, shareWorkspaceItemsUrl } from './shareNavigation'
import { shareFileViewUrl, shareFolderBrowseUrl } from './shareUrls'
import { fetchShareFolderItems } from './shareFolderItems'
import type { TeamMachineConnection, ShareItem } from '~/features/tm/types'

const connection: TeamMachineConnection = {
  status: 'live',
  url: 'http://coordinator.test:7777',
}

const nestedFolder: ShareItem = {
  id: 'folder-1',
  kind: 'folder',
  title: 'Plans',
  path: 'docs/plans',
  projectId: 'proj/with space',
  createdAtMs: 1,
}

assert.equal(
  shareFolderHref(nestedFolder),
  '/share/folder?projectId=proj%2Fwith+space&title=Plans&path=docs%2Fplans',
  'folder drill-ins should push a route carrying the project and nested path'
)

assert.equal(
  shareWorkspaceItemsUrl('http://127.0.0.1:7777', 'proj/with space', 'docs/plans'),
  'http://127.0.0.1:7777/api/share/workspace/proj%2Fwith%20space?path=docs%2Fplans',
  'workspace folder API urls should preserve nested folder paths'
)

assert.deepEqual(
  parseShareFolderRouteParams({
    projectId: ['proj-1', 'ignored'],
    title: 'Docs',
    path: 'src/ui',
  }),
  { projectId: 'proj-1', title: 'Docs', path: 'src/ui' },
  'route params should normalize One search-param strings and arrays'
)

assert.equal(
  parseShareFolderRouteParams({ projectId: '   ' }),
  undefined,
  'route params without a project id should be rejected'
)

const remoteFile: ShareItem = {
  id: 'share-file-ab-peer-proof',
  kind: 'file',
  title: 'proof.md',
  path: 'proof.md',
  projectId: 'proj-peer',
  sessionId: 'ab-peer',
  createdAtMs: 2,
  autoOpen: false,
}
assert.equal(
  shareFileViewUrl(connection, remoteFile),
  'http://coordinator.test:7777/api/share/item/share-file-ab-peer-proof/view',
  'session-bound shares must use the coordinator item route'
)

assert.equal(
  shareFolderBrowseUrl(connection, { ...remoteFile, id: 'share-folder-ab-peer-proof', kind: 'folder' }),
  'http://coordinator.test:7777/api/share/item/share-folder-ab-peer-proof/browse',
  'session-bound folders must browse through their owning daemon'
)

const nestedRemoteFile: ShareItem = {
  ...remoteFile,
  id: 'share-folder-ab-peer-proof:docs/proof.md',
  path: 'docs/proof.md',
  sourceShareId: 'share-folder-ab-peer-proof',
}
assert.equal(
  shareFileViewUrl(connection, nestedRemoteFile),
  'http://coordinator.test:7777/api/share/item/share-folder-ab-peer-proof/view/docs/proof.md',
  'files inside an explicit folder must retain the root share route'
)
assert.equal(
  shareFolderBrowseUrl(connection, { ...nestedRemoteFile, kind: 'folder', path: 'docs' }),
  'http://coordinator.test:7777/api/share/item/share-folder-ab-peer-proof/browse?path=docs',
  'nested explicit folders must retain the root share route and child path'
)

const originalFetch = globalThis.fetch
const explicitFolder: ShareItem = { ...remoteFile, id: 'share-folder-ab-peer-proof', kind: 'folder' }
const explicitRoute = new URL(String(shareFolderHref(explicitFolder)), connection.url)
const explicitParams = parseShareFolderRouteParams(Object.fromEntries(explicitRoute.searchParams))
assert.equal(explicitParams?.shareId, explicitFolder.id)
assert.equal(explicitParams?.sessionId, explicitFolder.sessionId)
assert.equal(explicitParams?.path, undefined, 'the root share path must not become a nested child path')
let requestedFolderUrl = ''
globalThis.fetch = (async (input: RequestInfo | URL) => {
  requestedFolderUrl = input.toString()
  return new Response(JSON.stringify([{
    shareId: 'scanned-proof',
    kind: 'File',
    title: 'proof.md',
    path: 'proof.md',
    projectId: 'proj-peer',
    sessionId: 'ab-peer',
    createdAtMs: 3,
  }]), { status: 200, headers: { 'content-type': 'application/json' } })
}) as typeof fetch
try {
  const children = await fetchShareFolderItems({
    connection,
    folder: {
      ...remoteFile,
      id: explicitParams!.shareId!,
      kind: 'folder',
      sourceShareId: explicitParams!.shareId,
      path: explicitParams!.path,
      sessionId: explicitParams!.sessionId,
    },
  })
  assert.equal(
    requestedFolderUrl,
    'http://coordinator.test:7777/api/share/item/share-folder-ab-peer-proof/browse?format=json',
    'an explicit folder must load its durable share listing as JSON'
  )
  assert.equal(children[0]?.sourceShareId, 'share-folder-ab-peer-proof')
  assert.equal(
    shareFileViewUrl(connection, children[0]!),
    'http://coordinator.test:7777/api/share/item/share-folder-ab-peer-proof/view/proof.md',
    'a loaded child must open through the same durable share'
  )
} finally {
  globalThis.fetch = originalFetch
}

console.log('shareNavigation.test passed')
