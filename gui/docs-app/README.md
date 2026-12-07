# Docs site

A static One v3 app that renders the Markdown in `docs-site/`. Each file's
frontmatter supplies its title, description and sidebar order, and its path
becomes its URL (`docs-site/concepts/sessions.md` is `/concepts/sessions`).
The home page shows only the logo; `docs-site/index.md` renders at `/overview`.
`content.ts` maps folders to sidebar sections; a Markdown file in an unlisted
folder fails the build.

Run from `gui/` with the same `ONE_V3_ROOT` checkout the web app uses
(`server/WEB_RELEASES.md`):

```sh
bun run docs:dev     # http://127.0.0.1:4290
bun run docs:build   # writes docs-app/dist
```

Published to `https://teammachine.sh` by `.github/workflows/installer-site.yml` on pushes to `main` touching `docs-site/` or `gui/docs-app/` (with `install.sh`, `docs-site/public/_headers`, `_worker.js` and `support.html`).
