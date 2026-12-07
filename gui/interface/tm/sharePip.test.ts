import assert from 'node:assert/strict'

import { encodeBase64URL } from '~/features/tm/encryption/encoding'
import { fingerprintPublicKey } from '~/features/tm/encryption/enrollmentCrypto'
import type { EncryptionEnrollmentStatusV1 } from '~/features/tm/encryption/protocol'
import { activateCloudConnection } from '~/features/tm/cloud/cloudConnectionEngine'
import {
  clearCloudConnection,
  cloudConnectionMode,
} from '~/features/tm/cloud/cloudConnectionRuntime'
import type { ShareItem, Site, TeamMachineConnection } from '~/features/tm/types'
import { resolveSharePipOptions, shareFloatingSurface, siteForShareUrl } from './sharePip'

// `tm share http://localhost:4297` records the url with a trailing slash and
// `sites::expose` records the same server without one, so every case below uses
// the two spellings the daemon actually produces.
const connection: TeamMachineConnection = {
  status: 'live',
  url: 'http://10.0.0.5:7777',
  token: 'tok',
}

const liveSite: Site = {
  id: 'site-p1-4297',
  sessionId: 'p1',
  machineId: 'mc-1',
  title: 'urlprobe',
  scheme: 'http',
  host: 'localhost',
  port: 4297,
  url: 'http://localhost:4297',
  exposedAtMs: 10,
}

function urlShare(url: string, id = 'share-url-p1-abc'): ShareItem {
  return { id, kind: 'url', title: 'urlprobe', url, sessionId: 'p1', createdAtMs: 20 }
}

// ── daemon connection ───────────────────────────────────────────────────────
{
  const resolved = resolveSharePipOptions({
    connection,
    sites: [liveSite],
    item: urlShare('http://localhost:4297/'),
  })
  assert.equal(resolved.site, liveSite, 'a share resolves to its site across the trailing slash')
  assert.equal(
    resolved.proxyUrl,
    'http://10.0.0.5:7777/api/sites/site-p1-4297/proxy/?token=tok',
    'a live site loads through the daemon reverse proxy, never raw localhost'
  )
}

{
  const otherSessionSite = { ...liveSite, id: 'site-p2-4297', sessionId: 'p2' }
  const resolved = resolveSharePipOptions({
    connection,
    sites: [otherSessionSite, liveSite],
    item: urlShare('http://localhost:4297/'),
  })
  assert.equal(
    resolved.site,
    liveSite,
    'a shared localhost port resolves to the site owned by the sharing session'
  )
}

{
  const otherSessionSite = { ...liveSite, id: 'site-p2-4297', sessionId: 'p2' }
  const resolved = resolveSharePipOptions({
    connection,
    sites: [otherSessionSite],
    item: urlShare('http://localhost:4297/'),
  })
  assert.equal(resolved.proxyUrl, undefined, 'another session cannot provide the share route')
  assert.equal(resolved.site?.sessionId, '', 'the unresolved share uses the honest stand-in site')
}

{
  const resolved = resolveSharePipOptions({
    connection,
    sites: [liveSite],
    item: urlShare('http://localhost:4297/reports?q=1'),
  })
  assert.equal(
    resolved.proxyUrl,
    'http://10.0.0.5:7777/api/sites/site-p1-4297/proxy/reports?q=1&token=tok',
    'the share path rides through to the proxied site'
  )
}

{
  // the backing site is gone (its session ended, `sites::read_live` GC'd it).
  const resolved = resolveSharePipOptions({
    connection,
    sites: [],
    item: urlShare('http://localhost:4297/'),
  })
  assert.equal(resolved.proxyUrl, undefined, 'no site, no proxy route')
  assert.equal(resolved.site?.host, 'localhost')
  assert.equal(resolved.site?.port, 4297, 'the stand-in site still describes the target')
  assert.equal(resolved.site?.sessionId, '', 'a stand-in site never presents as routable')
  assert.equal(resolved.site?.machineId, undefined)
  assert.ok(resolved.site?.unreachableReason, 'a loopback share with no route says so')
}

{
  const resolved = resolveSharePipOptions({
    connection,
    sites: [],
    item: urlShare('https://example.com/'),
  })
  assert.equal(resolved.proxyUrl, undefined)
  assert.equal(resolved.site?.url, 'https://example.com/')
  assert.equal(resolved.site?.port, 443)
  assert.equal(
    resolved.site?.unreachableReason,
    undefined,
    'a public url needs no route and loads as it is'
  )
}

// ── cloud (edge) connection ─────────────────────────────────────────────────
// The device reaches a site through the capability-backed loopback bridge, so
// the daemon-origin proxy url must not be offered; everything else about how a
// share resolves to a site has to match the daemon case.
{
  const networkID = 'sharepip-net'
  const machinePublicKey = new Uint8Array(32).fill(17)
  const recipientPublicKey = new Uint8Array(32).fill(23)
  const activated = activateCloudConnection({
    anchor: {
      cloud: {
        version: 2 as const,
        origin: `http://127.0.0.1:9993/${networkID}`,
        networkID,
        deviceID: 'phone-sharepip',
        deviceToken: 'phone-sharepip-token',
        pairingUrl: 'http://100.64.0.1:7777',
        adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      },
      machineEncryptionKey: {
        version: 1 as const,
        machine_id: 'machine-sharepip',
        public_key: encodeBase64URL(machinePublicKey),
        key_fingerprint: fingerprintPublicKey(machinePublicKey),
      },
    },
    status: {
      version: 1,
      state: 'active',
      current_epoch: 1,
      network_id: networkID,
      enrollment_request_id: 'enrollment-sharepip',
      recipient_device_id: 'phone-sharepip',
      recipient: {
        version: 1,
        algorithm: 'X25519',
        public_key: encodeBase64URL(recipientPublicKey),
        key_fingerprint: fingerprintPublicKey(recipientPublicKey),
      },
      wrapped_epochs: [1],
      acknowledged_epochs: [1],
    } as EncryptionEnrollmentStatusV1,
    store: {
      async availability() {
        return { available: true as const, provider: 'one-secure-store' as const }
      },
      async listDeviceKeys() {
        return []
      },
      async saveDeviceKey() {},
      async removeDeviceKey() {},
      async listContentKeys() {
        return []
      },
      async saveContentKey() {},
      async removeContentKey() {},
    },
    auth: 'phone-sharepip-token',
  })
  assert.ok(activated)
  assert.equal(cloudConnectionMode(), 'edge')

  const live = resolveSharePipOptions({
    connection,
    sites: [liveSite],
    item: urlShare('http://localhost:4297/'),
  })
  assert.equal(live.site, liveSite, 'edge resolves a share to its site the same way')
  assert.equal(live.proxyUrl, undefined, 'edge routes through the loopback bridge, not the daemon origin')
  assert.equal(live.site?.machineId, 'mc-1', 'the bridge needs the site row it will address')

  const gone = resolveSharePipOptions({
    connection,
    sites: [],
    item: urlShare('http://localhost:4297/'),
  })
  assert.ok(gone.site?.unreachableReason, 'edge says the same thing when the site is gone')

  const external = resolveSharePipOptions({
    connection,
    sites: [],
    item: urlShare('https://example.com/'),
  })
  assert.equal(
    external.site?.unreachableReason,
    undefined,
    'a public url still loads directly on a cloud connection'
  )
  assert.equal(external.site?.sessionId, '', 'and never gets sent to the bridge')

  clearCloudConnection()
  assert.equal(cloudConnectionMode(), 'daemon')
}

// ── the stand-in site is built one way, whatever the connection is ──────────
{
  const item = urlShare('http://127.0.0.1:8080/')
  const site = siteForShareUrl(item)
  assert.equal(site.id, item.id)
  assert.equal(site.scheme, 'http')
  assert.equal(site.host, '127.0.0.1')
  assert.equal(site.port, 8080)
  assert.ok(site.unreachableReason)
}

// ── a `.localhost` vhost is this machine, not a public address ──────────────
// The regression: `tm share https://example-app.localhost:3000/...` was treated as
// public, so the app loaded the VIEWING device's own loopback and rendered a
// blank page with no explanation. It must resolve through the site proxy when a
// site backs it, and say why when none does.
{
  const item = urlShare('https://example-app.localhost:3000/home-redesign-shop-lab')
  const site: Site = {
    id: 'site-r21778-3000',
    sessionId: item.sessionId ?? '',
    projectId: item.projectId,
    title: 'Editable 3D shop study',
    url: 'https://example-app.localhost:3000',
    scheme: 'https',
    host: 'example-app.localhost',
    port: 3000,
    exposedAtMs: 1,
  }
  const resolved = resolveSharePipOptions({ connection, sites: [site], item })
  assert.equal(resolved.site?.id, 'site-r21778-3000', 'binds to the exposed vhost site')
  assert.ok(resolved.proxyUrl, 'and reaches it through the daemon proxy')

  const orphan = siteForShareUrl(item)
  assert.equal(orphan.host, 'example-app.localhost')
  assert.ok(orphan.unreachableReason, 'with no site it explains itself instead of loading nothing')
}

// ── one loopback port, more than one hostname ───────────────────────────────
// The regression this fixes: `tm share https://localhost:3248/film-editor` while
// the site was exposed as `https://example-app.localhost:3248`. Both names are the
// same dev server on the same machine (the daemon proxied that exact port fine),
// but matching on full origin found no site, so the share claimed the server was
// no longer exposed and never loaded. A site's identity is its session and port.
{
  const item = urlShare('https://localhost:3248/film-editor?clip=example-app-promo-design')
  const site: Site = {
    id: 'site-p1-3248',
    sessionId: 'p1',
    title: 'film editor',
    url: 'https://example-app.localhost:3248',
    scheme: 'https',
    host: 'example-app.localhost',
    port: 3248,
    exposedAtMs: 1,
  }
  const resolved = resolveSharePipOptions({ connection, sites: [site], item })
  assert.equal(resolved.site?.id, 'site-p1-3248', 'another hostname for the same port is the same site')
  assert.equal(
    resolved.proxyUrl,
    'http://10.0.0.5:7777/api/sites/site-p1-3248/proxy/film-editor?clip=example-app-promo-design&token=tok',
    'and the share path and query still ride through the proxy'
  )
}

// A public host is not aliased like loopback is, so two hosts on one port stay
// two servers.
{
  const item = urlShare('https://example.com/report')
  const site: Site = {
    id: 'site-p1-443',
    sessionId: 'p1',
    title: 'other',
    url: 'https://other.example.com',
    scheme: 'https',
    host: 'other.example.com',
    port: 443,
    exposedAtMs: 1,
  }
  const resolved = resolveSharePipOptions({ connection, sites: [site], item })
  assert.equal(resolved.site?.id, item.id, 'a public url only binds to its own origin')
  assert.equal(resolved.proxyUrl, undefined)
}

{
  const folder: ShareItem = {
    id: 'share-folder-docs',
    kind: 'folder',
    title: 'docs',
    path: 'docs',
    sessionId: 'p1',
    createdAtMs: 1,
  }
  assert.equal(shareFloatingSurface(folder), 'folder', 'a folder share is a native listing')
  assert.equal(shareFloatingSurface({ ...folder, kind: 'file', title: 'readme.md' }), 'file')
  assert.equal(shareFloatingSurface(urlShare('https://example.com/')), 'web')
  assert.equal(
    shareFloatingSurface({ ...folder, kind: 'url', url: undefined }),
    null,
    'a url share with no url cannot open'
  )
  const resolved = resolveSharePipOptions({ connection, sites: [], item: folder })
  assert.equal(resolved.site, undefined, 'a folder is not a web share')
  assert.equal(resolved.proxyUrl, undefined)
}

console.log('SHARE_PIP_PASS')
