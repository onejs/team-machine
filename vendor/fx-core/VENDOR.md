# fx core vendor manifest

Team Machine links a prebuilt static `libfx-core.a` archive pinned in
`vendor/native-libs.tsv` (hosted on GitHub Release `native-libs-v1` and cached
locally under `~/.cache/team-machine-native/prebuilt/`). Normal builds and CI
never need Zig or the upstream `fx` source tree.

- Upstream repository: `https://github.com/vercel-labs/fx`
- Upstream commit: `f73a51b26eb3073dd5c845bf8612485c4c8dce23`
- Zig version for on-demand rebuilds: `0.17.1`
- Licenses & notices: `vendor/fx-core/licenses/`
- Local patches: `vendor/fx-core/patches/static-c-api.patch`, `vendor/fx-core/patches/global-rule-home.patch`

To rebuild and upload updated prebuilt archives on demand, run:

```sh
bun scripts/build/build-native-libs.ts --upload
```
