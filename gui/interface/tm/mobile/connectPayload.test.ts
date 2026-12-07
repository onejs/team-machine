import { parseConnectPayload, probePlansForConnectPayload } from './connectPayload'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

// canonical connect link
let p = parseConnectPayload('team-machine://connect?u=http://100.1.2.3:7777&t=abc')
assert(p?.baseUrl === 'http://100.1.2.3:7777', 'deep link base url')
assert(p?.token === 'abc', 'deep link token')
assert(p?.baseUrls.length === 1 && p?.baseUrls[0] === 'http://100.1.2.3:7777', 'single candidate')

const machinePublicKey = new Uint8Array(32).fill(11)
const machinePublicKeyEncoded = encodeBase64URL(machinePublicKey)
const machineKeyFingerprint = fingerprintPublicKey(machinePublicKey)
const adminIdentityPublicKey = btoa(String.fromCharCode(...new Uint8Array(32).fill(19)))
const cloudQuery =
  'v=2&o=edge.example.com&d=phone-1&b=phone-bearer' +
  `&a=${encodeURIComponent(adminIdentityPublicKey)}` +
  `&i=mc-test&k=${machinePublicKeyEncoded}`
p = parseConnectPayload(
  `agentbus://connect?u=http://100.1.2.3:7777&t=abc&i=mc-test&k=${machinePublicKeyEncoded}`,
)
assert(p?.machineEncryptionKey?.machine_id === 'mc-test', 'trusted machine id parsed')
assert(
  p?.machineEncryptionKey?.public_key === machinePublicKeyEncoded,
  'trusted machine public key parsed',
)
assert(
  p?.machineEncryptionKey?.key_fingerprint === machineKeyFingerprint,
  'trusted machine key fingerprint derived from public key',
)
assert(
  parseConnectPayload('agentbus://connect?u=http://100.1.2.3:7777&i=mc-test') === null,
  'incomplete machine key is rejected',
)

p = parseConnectPayload(
  `agentbus://connect?v=3&t=abc&u=http://100.64.0.1:7777&u=http://192.168.1.5:7777&x=https%3A%2F%2Ftunnel-alpha.example.invalid&p=027164&i=mc-test&k=${machinePublicKeyEncoded}`,
)
assert(p?.cloudBootstrap === true, 'short cloud QR requests authenticated bootstrap')
assert(p?.cloud === undefined, 'short cloud QR carries no cloud credential')
assert(p?.baseUrls.length === 2, 'short cloud QR carries tailnet and LAN candidates')
assert(p?.tunnelUrl === 'https://tunnel-alpha.example.invalid', 'short cloud QR carries tunnel route')
assert(p?.pin === '027164', 'short cloud QR carries tunnel PIN')
assert(
  p?.machineEncryptionKey?.key_fingerprint === machineKeyFingerprint,
  'short cloud QR keeps the physical machine-key pin',
)
for (const invalid of [
  `agentbus://connect?v=3&t=abc&u=http://1:7777&u=http://2:7777&u=http://3:7777&u=http://4:7777&i=mc-test&k=${machinePublicKeyEncoded}`,
  `agentbus://connect?v=3&t=abc&u=http://100.64.0.1:7777&i=mc-test&k=${machinePublicKeyEncoded}&x=https://edge.example.com`,
  `agentbus://connect?v=3&u=http://100.64.0.1:7777&i=mc-test&k=${machinePublicKeyEncoded}`,
]) {
  assert(parseConnectPayload(invalid) === null, 'short cloud QR rejects invalid direct profiles')
}

// multi-url (happy-eyeballs): repeated url= → candidate list, tailnet first
p = parseConnectPayload(
  'agentbus://connect?t=t&n=Mac&u=http://100.1.2.3:7777&u=http://192.168.1.5:7777',
)
assert(p?.baseUrl === 'http://100.1.2.3:7777', 'multi: first candidate is primary')
assert(p?.baseUrls.length === 2, 'multi: two candidates')
assert(p?.baseUrls[1] === 'http://192.168.1.5:7777', 'multi: second candidate')
assert(p?.token === 't', 'multi: token')

// JSON with urls[] array
p = parseConnectPayload('{"us":["http://a:7777","http://b:7777"],"t":"t"}')
assert(p?.baseUrls.length === 2 && p?.baseUrl === 'http://a:7777', 'json urls array')
assert(p?.tunnelUrl === undefined && p?.pin === undefined, 'no tunnel → undefined tunnel fields')

// tunnel + pin: one scan carries both the local candidates and the away endpoint
p = parseConnectPayload(
  'agentbus://connect?t=t&u=http://192.168.1.5:7777&x=https%3A%2F%2Fx.trycloudflare.com&p=027164',
)
assert(p?.baseUrl === 'http://192.168.1.5:7777', 'tunnel: local stays primary')
assert(p?.token === 't', 'tunnel: bearer for local')
assert(p?.tunnelUrl === 'https://x.trycloudflare.com', 'tunnel: away url decoded')
assert(p?.pin === '027164', 'tunnel: pin parsed')
let plans = p ? probePlansForConnectPayload(p) : []
assert(plans.length === 2, 'tunnel: scan probes direct then tunnel')
assert(plans[0]?.baseUrls[0] === 'http://192.168.1.5:7777', 'tunnel: first plan is direct')
assert(
  plans[0]?.token === 't' && plans[0]?.pin === undefined,
  'tunnel: direct plan uses bearer only',
)
assert(plans[1]?.baseUrls[0] === 'https://x.trycloudflare.com', 'tunnel: second plan is tunnel')
assert(
  plans[1]?.pin === '027164' && plans[1]?.token === undefined,
  'tunnel: tunnel plan uses pin only',
)

// tunnel-only payload (no LAN candidate) is still valid — base falls to the tunnel
p = parseConnectPayload('agentbus://connect?x=https://x.trycloudflare.com&p=027164')
assert(p?.baseUrl === 'https://x.trycloudflare.com', 'tunnel-only: tunnel is the base url')
assert(p?.baseUrls.length === 0, 'tunnel-only: no local candidates')
assert(p?.pin === '027164', 'tunnel-only: pin parsed')
plans = p ? probePlansForConnectPayload(p) : []
assert(plans.length === 1 && plans[0]?.pin === '027164', 'tunnel-only: scan probes tunnel')

// JSON form carries tunnel + pin too
p = parseConnectPayload(
  '{"us":["http://a:7777"],"t":"t","x":"https://x.trycloudflare.com","p":"027164"}',
)
assert(p?.tunnelUrl === 'https://x.trycloudflare.com' && p?.pin === '027164', 'json tunnel + pin')

// duplicate candidates collapse
p = parseConnectPayload('agentbus://connect?t=t&u=http://a:7777&u=http://a:7777/')
assert(p?.baseUrls.length === 1, 'duplicate candidates dedupe')

// url-encoded params decode
p = parseConnectPayload('agentbus://connect?u=http%3A%2F%2F100.1.2.3%3A7777&t=a%20b')
assert(p?.baseUrl === 'http://100.1.2.3:7777', 'encoded url decodes')
assert(p?.token === 'a b', 'encoded token decodes')

// bare JSON
p = parseConnectPayload('{"u":"http://x:7777","t":"t"}')
assert(p?.baseUrl === 'http://x:7777' && p?.token === 't', 'json payload')

// bare daemon url — trailing slash trimmed, no token
p = parseConnectPayload('http://host:7777/')
assert(
  p?.baseUrl === 'http://host:7777' && p?.token === undefined,
  'bare url trims slash, no token',
)

// a federation invite QR (`<url>/pair/<token>`) → base only; the pair token is NOT a
// client bearer, so token stays undefined and the caller falls back to manual entry.
p = parseConnectPayload('http://100.1.2.3:7777/pair/XYZ123')
assert(p?.baseUrl === 'http://100.1.2.3:7777', 'pair url yields daemon base')
assert(p?.token === undefined, 'pair token is not used as a bearer')

// a url with any other path is not a daemon url. a simulator hands the app its
// own bundle url through Linking.getInitialURL(), and taking that as a payload
// prefilled `http://host:port/bundle.js` and opened the manual sheet on launch.
assert(
  parseConnectPayload('http://127.0.0.1:7777/bundle.js') === null,
  'a bundle url is not a connect payload',
)
assert(
  parseConnectPayload('http://host:7777/app?x=1') === null,
  'a url with a path and query is not a connect payload',
)

// garbage / incomplete → null
assert(parseConnectPayload('hello world') === null, 'non-url text is null')
assert(parseConnectPayload('') === null, 'empty is null')
assert(parseConnectPayload('agentbus://connect') === null, 'deep link without query is null')
assert(parseConnectPayload('{"nope":1}') === null, 'json without url is null')

// --- QR cloud field: the edge this phone was paired to -----------------------
// absent stays absent, so every existing QR keeps parsing exactly as before.
p = parseConnectPayload('agentbus://connect?u=http://100.1.2.3:7777&t=abc')
assert(p !== null && p.cloud === undefined, 'no cloud field when the QR has none')

// present + well-formed: the network id is DERIVED from machine_id, so the QR
// does not repeat a path segment that the phone can calculate.
p = parseConnectPayload(`agentbus://connect?u=http://100.64.0.1:7777&t=abc&${cloudQuery}`)
assert(
  p?.cloud?.origin === 'https://edge.example.com/net-ab49bc7d32266cd2',
  'cloud origin reconstructed from deep link',
)
assert(p?.cloud?.networkID === 'net-ab49bc7d32266cd2', 'network id derived from machine id')
assert(p?.cloud?.deviceID === 'phone-1', 'cloud phone id parsed')
assert(p?.cloud?.deviceToken === 'phone-bearer', 'cloud bearer parsed')
assert(p?.cloud?.pairingUrl === 'http://100.64.0.1:7777', 'dedicated tailnet pairing url parsed')

// malformed cloud field rejects the WHOLE payload — connecting with a
// half-configured edge is worse than refusing the scan.
for (const bad of [
  'https://edge.example.com',
  'edge.example.com/path',
  'edge.example.com?x=1',
  'edge example.com',
  '',
]) {
  assert(
    parseConnectPayload(
      `agentbus://connect?u=http://100.64.0.1:7777&t=abc&${cloudQuery.replace('o=edge.example.com', `o=${encodeURIComponent(bad)}`)}`,
    ) === null,
    `malformed cloud host rejects the payload: ${bad || '(blank)'}`,
  )
}

// a QR with no cloud field must produce the EXACT shape it did before this field
// existed — not merely an undefined value, but no key at all, so anything that
// compares payloads structurally (deep equality, key enumeration) is unaffected.
p = parseConnectPayload('agentbus://connect?u=http://100.1.2.3:7777&t=abc')
assert(p !== null && !('cloud' in p), 'legacy payloads gain no cloud key')

// a damaged scan must return null, not throw: decodeURIComponent raises URIError
// on a malformed percent escape, and this parser's contract is null-on-garbage.
assert(
  parseConnectPayload('agentbus://connect?u=http://100.1.2.3:7777&t=%ZZ') === null,
  'malformed percent escape returns null instead of throwing',
)
assert(
  parseConnectPayload(`agentbus://connect?u=http://100.64.0.1:7777&${cloudQuery}&o=%E0%A4%A`) ===
    null,
  'truncated percent escape in cloud host returns null instead of throwing',
)

// a repeated cloud host is ambiguous on a trust anchor: refuse rather than
// silently taking the first and connecting somewhere the other value disagreed with.
assert(
  parseConnectPayload(
    `agentbus://connect?u=http://100.64.0.1:7777&${cloudQuery}&o=edge.example.net`,
  ) === null,
  'duplicate cloud host rejects the payload',
)

assert(
  parseConnectPayload(
    'agentbus://connect?url=http://100.1.2.3:7777&token=abc' +
      '&cloud_version=1&cloud_origin=https%3A%2F%2Fedge.example.com%2FnetA' +
      '&cloud_device_id=phone-1&cloud_device_token=phone-bearer' +
      '&cloud_pairing_url=http%3A%2F%2F100.64.0.1%3A7777' +
      `&cloud_admin_identity_public_key=${encodeURIComponent(adminIdentityPublicKey)}` +
      `&machine_id=mc-test&machine_public_key=${machinePublicKeyEncoded}&machine_key_fingerprint=${machineKeyFingerprint}`,
  ) === null,
  'legacy cloud QR is rejected by the version-2 parser',
)

// the bare-JSON form carries it too, with the same exact parse.
p = parseConnectPayload(
  JSON.stringify({
    u: 'http://100.64.0.1:7777',
    t: 'abc',
    v: 2,
    o: 'edge.example.com',
    d: 'phone-1',
    b: 'phone-bearer',
    a: adminIdentityPublicKey,
    i: 'mc-test',
    k: machinePublicKeyEncoded,
  }),
)
assert(
  p?.cloud?.networkID === 'net-ab49bc7d32266cd2',
  'cloud origin reconstructed from json payload',
)
assert(
  parseConnectPayload('{"u":"http://100.64.0.1:7777","t":"abc","o":"edge.example.com"}') === null,
  'partial compact cloud group rejects the json payload',
)

// the OTHER two json branches carry it as well: a urls array, and tunnel-only
// (a phone that only ever connects from away still gets its edge anchor).
p = parseConnectPayload(
  JSON.stringify({
    us: ['http://100.64.0.1:7777'],
    t: 'abc',
    v: 2,
    o: 'edge.example.com',
    d: 'phone-1',
    b: 'phone-bearer',
    a: adminIdentityPublicKey,
    i: 'mc-test',
    k: machinePublicKeyEncoded,
  }),
)
assert(
  p?.cloud?.networkID === 'net-ab49bc7d32266cd2',
  'urls-array json branch carries the cloud anchor',
)
p = parseConnectPayload(
  JSON.stringify({
    x: 'https://x.trycloudflare.com',
    p: '1',
    t: 'abc',
    v: 2,
    o: 'edge.example.com',
    d: 'phone-1',
    b: 'phone-bearer',
    a: adminIdentityPublicKey,
    i: 'mc-test',
    k: machinePublicKeyEncoded,
  }),
)
assert(p === null, 'cloud QR without its direct pairing URL is rejected')
assert(
  parseConnectPayload('{"us":["http://lan:7777"],"o":"edge.example.com","v":2}') === null,
  'a partial compact cloud group rejects the urls-array payload too',
)

// The QR `tm app connect` prints on a machine with NO cloud config: v=2, a bearer,
// local candidates, and the away-from-home tunnel pair. `v` is the envelope
// version AND the cloud group's version, and counting it as one of that group's
// own fields made every one of these links parse as a half-filled cloud group
// and be rejected whole — so the primary pairing QR could not be scanned at all.
p = parseConnectPayload(
  `agentbus://connect?v=2&t=abc&u=http://100.1.2.3:7777&u=http://192.168.1.5:7777` +
    `&x=${encodeURIComponent('https://tunnel-charlie.example.invalid')}&p=445566` +
    `&i=mc-test&k=${machinePublicKeyEncoded}`,
)
assert(p !== null, 'a v2 tunnel+LAN QR with no cloud group still parses')
assert(p?.tunnelUrl === 'https://tunnel-charlie.example.invalid', 'that QR carries its tunnel url')
assert(p?.pin === '445566', 'that QR carries its tunnel pin')
assert(p?.cloud === undefined, 'and names no cloud anchor')
assert(p?.baseUrls.length === 2, 'and keeps both local candidates')
assert(
  parseConnectPayload(
    `agentbus://connect?t=abc&u=http://100.1.2.3:7777&o=edge.example.com&d=phone-1` +
      `&b=phone-bearer&a=${encodeURIComponent(adminIdentityPublicKey)}` +
      `&i=mc-test&k=${machinePublicKeyEncoded}`,
  ) === null,
  'a cloud group without its version is still rejected',
)

// direct physical QR carries an optional single-use pairing nonce (`q=`)
const directNonce = 'ABCDEFGHIJKLMNOPQRSTUV'
p = parseConnectPayload(
  `agentbus://connect?v=2&t=abc&u=http://100.1.2.3:7777&i=mc-test&k=${machinePublicKeyEncoded}&q=${directNonce}`,
)
assert(p?.directPairingNonce === directNonce, 'direct physical QR parses single-use pairing nonce')
assert(
  parseConnectPayload(
    `agentbus://connect?v=2&t=abc&u=http://100.1.2.3:7777&i=mc-test&k=${machinePublicKeyEncoded}&q=short`,
  ) === null,
  'malformed direct pairing nonce is rejected',
)

console.log('connectPayload.test passed')
