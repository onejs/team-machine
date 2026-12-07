# libghostty-vt vendor manifest

Team Machine links a prebuilt static `libghostty-vt.a` archive pinned in
`vendor/native-libs.tsv` (hosted on GitHub Release `native-libs-v1` and cached
locally under `~/.cache/team-machine-native/prebuilt/`). Normal builds and CI
never need Zig or the upstream Ghostty source tree.

- Upstream repository: `https://github.com/ghostty-org/ghostty`
- Upstream commit: `e8525c0fd907a6bfa91286984c767894b2b8fa65`
- Zig version for on-demand rebuilds: `0.16.0`
- Licenses: `vendor/libghostty-vt/licenses/`
- Local patches: `vendor/libghostty-vt/patches/authoritative-terminal.patch`, `vendor/libghostty-vt/patches/no-host-apple-sdk.patch`

To rebuild and upload updated prebuilt archives on demand, run:

```sh
bun scripts/build/build-native-libs.ts --upload
```
