# Local dev-server detection fixtures

Authentic HTTP probe captures from real dev servers running on this machine
(captured 2026-05-22). Each `<framework>-<probe>.txt` file is the raw
`curl -sS -i` output (status line + headers + body) for one probe. Use these to
write framework-detection unit tests for the team-machine local dev-server detector.

Capture method: `curl -sS -i -m <timeout> http://localhost:<port><path>` plus
framework-specific headers where noted. Large bodies (Metro bundle 44 MB, Vite
client 200 KB, Next/One HTML 170 KB+) are trimmed to the discriminating head;
the marker bytes are all retained.

---

## Detection priority

Order matters — several frameworks share a base. Check the most specific
discriminator first:

1. **Metro / classic React Native** — `X-React-Native-Project-Root` header
   (on `/status`) OR `packager-status:running` body OR `X-Metro-Delta-ID`
   header (on `/index.bundle`). Strongest, header-level, no body parse needed.
2. **Expo dev server (manifest mode)** — `expo-protocol-version` +
   `expo-sfv-version` response headers when probing `/` with
   `expo-platform: ios` + `Accept: application/json`. JSON body has
   `launchAsset` + `runtimeVersion: "exposdk:..."`. (Expo's web `/` is served
   by a Metro instance — see note below.)
3. **Next.js** — `X-Powered-By: Next.js` header, and `Vary:` containing
   `rsc, next-router-state-tree`. HMR WS at `/_next/webpack-hmr`.
4. **Vite** — root HTML contains `<script type="module" src="/@vite/client">`;
   `/@vite/client` returns `Content-Type: text/javascript` importing
   `/@fs/.../vite/dist/client/env.mjs`.
5. **One / vxrn** — root HTML has `modulepreload` to `/assets/*-<hash>.js`
   and `_virtual_one-entry-*`, `__one_css_*` style ids. (Note: the captured
   instance is a `one serve` production build, not vite-dev — see caveat.)
6. **Generic / static (Python http.server, etc.)** — `Server: SimpleHTTP/...`
   header, `HTTP/1.0` response line. Fallback bucket.

---

## Per-framework signatures (observed, not theoretical)

### Metro — classic `react-native start` (demo-app :8088, demo-site :8089)
- Files: `metro-8088-root.txt`, `metro-8088-status.txt`,
  `metro-8088-index-bundle-head.txt`, `metro-8089-root.txt`,
  `metro-8089-status.txt`
- **`GET /status`** → `200`, body is exactly `packager-status:running`,
  header **`X-React-Native-Project-Root: /Users/example/demo-app`**. This header
  is the single cleanest Metro discriminator.
- Root `/` → `200 text/html`, headers `X-Content-Type-Options: nosniff` +
  `Surrogate-Control: no-store`; body `<title>React Native</title>` and
  `<strong>Welcome to React Native!</strong>`.
- **`GET /index.bundle?platform=ios&dev=true`** → `200
  application/javascript`, headers **`X-Metro-Delta-ID`** and
  **`X-Metro-Files-Changed-Count`**; body starts with
  `var __BUNDLE_START_TIME__=...,__METRO_GLOBAL_PREFIX__=...`. (Bundle is
  44 MB; fixture is the first 2 KB.)

### Expo — react-native-web web target (demo-notes :8084, demo-trade :8085, demo catalog :9034)
- Files: `expo-rnw-8084-root.txt`, `expo-rnw-8085-root.txt`,
  `expo-rnw-9034-root.txt`, `expo-manifest-9034.txt`
- Root `/` (plain browser request) → `200 text/html`, body markers:
  `<style id="expo-reset">`, the comment
  `<!-- The \`react-native-web\` recommended style reset: ... -->`, and the
  JSX-style attribute `httpEquiv="X-UA-Compatible"` (note camelCase — distinct
  from Next.js which uses normal `http-equiv` in static HTML).
- **`GET /` with `Accept: application/json` + `expo-platform: ios`** → `200
  application/json`, headers **`expo-protocol-version: 0`** +
  **`expo-sfv-version: 0`**. Body is the Expo Updates manifest:
  `{"id":"...","runtimeVersion":"exposdk:55.0.0","launchAsset":{"key":"bundle",
  "contentType":"application/javascript","url":".../index.bundle?platform=ios&
  dev=true&...transform.engine=hermes..."}, ... "expoClient":{...}, ...}`. This
  is the definitive Expo signature.
- Note: Expo's `/status` also returns `packager-status:running` +
  `X-React-Native-Project-Root` (it runs Metro underneath). So Metro and Expo
  share the `/status` signature; the **manifest probe** is what tells them
  apart. Detect Expo by the manifest headers; fall back to Metro otherwise.

### Next.js (next-turbopack test app :3456, Next 16.1.1, turbopack)
- Files: `next-3456-root.txt`, `next-3456-_next-static.txt`,
  `next-3456-webpack-hmr.txt`
- Root `/` → `200 text/html`, **`X-Powered-By: Next.js`**, and
  **`Vary: rsc, next-router-state-tree, next-router-prefetch,
  next-router-segment-prefetch, Accept-Encoding`** (the `rsc`/`next-router-*`
  tokens are unique to Next App Router). Also `Cache-Control: no-store,
  must-revalidate`.
- **`GET /_next/static/`** → `308 Permanent Redirect`, `location: /_next/static`
  (a request hitting any `/_next/...` path is a strong Next hint).
- **WS upgrade to `/_next/webpack-hmr`** → `101 Switching Protocols`, then the
  server immediately pushes HMR frames:
  `{"type":"turbopack-connected",...}`, `{"type":"isrManifest",...}`,
  `{"type":"sync","errors":[],...,"versionInfo":{...,"installed":"16.1.1"}}`.
  (Turbopack reuses the `/_next/webpack-hmr` path; `/_next/turbopack-hmr` did
  NOT respond.)

### Vite (vite dev server :5173, Vite/rolldown)
- Files: `vite-root.txt`, `vite-vite-client.txt`
- Root `/` → `200 text/html`; body has
  **`<script type="module" src="/@vite/client"></script>`** in `<head>`.
  Headers include `Document-Policy: js-profiling`,
  `Cross-Origin-Opener-Policy: same-origin`,
  `Cross-Origin-Embedder-Policy: credentialless` (this CSP/COOP trio is typical
  of a Vite dev server).
- **`GET /@vite/client`** → `200`, **`Content-Type: text/javascript`**, body
  first line `import "/@fs/.../node_modules/vite/dist/client/env.mjs";`. The
  `/@fs/` virtual import prefix is Vite-specific.

### One / vxrn (one test server :53300 — `one serve`, production build)
- Files: `one-vxrn-53300-root.txt`, `one-vxrn-53300-404.txt`
- Root `/` → `200 text/html`, `cache-control: public, s-maxage=60,
  stale-while-revalidate=120`. Body markers: many
  `<link rel="modulepreload" fetchPriority="low" href="/assets/<name>-<hash>.js"/>`,
  notably `_virtual_one-entry-<hash>.js`, and inline `<style id="__one_css_0">`
  with the One/Tamagui reset (`.is_Fieldset{all:unset}`, `--white0:#fff0`).
- CAVEAT: this instance is **`one serve`** (a built/served bundle: hashed
  assets, `s-maxage` caching, no `/@vite/client`, `/@vite/client` → 404). A One
  *dev* server (`one dev`, vite-backed) would instead show the Vite
  `/@vite/client` signature. The captured fixture identifies One's *served*
  output, not its dev mode. Treat `_virtual_one-entry` + `__one_css_` as the
  One marker regardless of mode.

### Generic static — Python `http.server` (started for capture on :8099, now killed)
- Files: `python-http-server-root.txt`, `python-http-server-404.txt`
- Any response → status line **`HTTP/1.0`** (not 1.1) and header
  **`Server: SimpleHTTP/0.6 Python/3.14.3`**.
- `GET /` (with index.html) → `200 text/html`; `GET /<missing>` →
  `404 File not found` with a small `<!DOCTYPE HTML>` error page,
  `Connection: close`. This is the catch-all "plain static server / unknown"
  bucket — no JS-framework markers.

---

## Servers seen but excluded (not JS framework dev servers)
- :8065 Mattermost preview (`x-version-id: 10.11.0`, JSON API) — bun script.
- :8849 / :8850 — health stubs returning `OK` (text/plain).
- :9011 — CloudFront proxy (`403`, `Via: ...cloudfront.net`).
- :3000, :8081, :8082, :8091 — listening but timed out on `/` (busy/compiling
  Metro or non-HTTP); no usable capture.
- :8087, :8090, :8093 — additional Metro instances (same `Surrogate-Control:
  no-store` signature as :8088/:8089; not separately captured).

---

## Files in this directory
- `expo-manifest-9034.txt` — Expo Updates manifest (the key Expo signature)
- `expo-rnw-8084-root.txt`, `expo-rnw-8085-root.txt`, `expo-rnw-9034-root.txt`
  — Expo RNW web root HTML
- `metro-8088-root.txt`, `metro-8089-root.txt` — Metro root HTML
- `metro-8088-status.txt`, `metro-8089-status.txt` — Metro `/status`
- `metro-8088-index-bundle-head.txt` — Metro `/index.bundle` headers + preamble
- `next-3456-root.txt` — Next.js root (headers + body head)
- `next-3456-_next-static.txt` — Next.js `/_next/static/` 308 redirect
- `next-3456-webpack-hmr.txt` — Next.js HMR WS 101 + first frames
- `vite-root.txt` — Vite root HTML
- `vite-vite-client.txt` — Vite `/@vite/client` (headers + head)
- `one-vxrn-53300-root.txt`, `one-vxrn-53300-404.txt` — One served root + 404
- `python-http-server-root.txt`, `python-http-server-404.txt` — generic static
