# Cloud web releases

The cloud Worker serves published One v3 browser assets. For local preview,
`bun run build` writes `gui/dist/assets` and `gui/dist/server/server.mjs`.
The web scripts use Bun and an installed Contrast checkout. Set `ONE_V3_ROOT`
to a checkout containing Contrast commit `8f428ac96c8434ec5d518d6a1ff4d63ae86e0932`
(branch `tm/v3-tm-web-runtime`). Run `bun install --frozen-lockfile` in that
checkout and in `gui` before building. The default framework path is `~/contrast`.

Use `tm app open` or `bun run dev` in `gui` for local web development. Set
`PORT_OFFSET` when running alongside an iOS development server on port 4280.

For the embedded daemon UI, run `bun run build:static` in `gui`. Set
`TM_WEB_ASSETS` to the absolute path of `gui/dist/static` when building the
Rust binary. For deployments behind a reverse proxy at a subpath, pass
`--base-path /tools/tm` to the export and strip that prefix before forwarding
UI requests to the binary. Forward daemon API requests at their existing paths.

`bun run web:release` builds in a fresh temporary directory and prints its
manifest. `bun run web:publish` uploads the hashed files under
`releases/<build-id>/objects/<sha256>/<name>`, along with Brotli and gzip text
variants and a manifest containing the source SHA, build ID, and Zero
schema compatibility identity. The publisher writes objects first, the manifest
second, and `releases/current.json` last. The pointer is the only mutable object;
its replacement is the atomic promotion boundary. Set `WEB_RELEASE_R2_BUCKET`
to override the bucket name and pass `--upload` only when publishing is
intentional. The publish script installs the locked tools dependencies before uploading.

The Worker exposes the current shell at `/` and `/session/:id/terminal`, listed
assets at their original build URLs, and the current manifest at
`/__tm/release.json`. Unknown extensionless paths fall back to `index.html` for
SPA deep links. Hashed assets are immutable and compressed when the client
advertises Brotli or gzip.

`/api`, `/zero`, websocket/tunnel paths, browser auth, and private enrollment,
capability, command, bootstrap, and session endpoints never fall through to the
shell. Network-scoped Orez paths are left to the existing authenticated
Worker handler. Browser bootstrap uses only a short-lived single-use fragment
secret and exchanges it for a Secure, HttpOnly, SameSite session cookie; the
browser then uses the existing encrypted enrollment registry. Browsers without
non-extractable WebCrypto/IndexedDB storage remain unable to mount private data.
See `docs/hosted-web-auth.md` for the threat model and deployment contract.
