# fx core local patches

`static-c-api.patch` replaces the Node binding with a static C ABI for ACP
and host fetch. It enables the built-in tools for Team Machine's ACP server
and pins the revision reported by the core.

`global-rule-home.patch` passes the per-session home to upstream's filesystem
instruction reader.

`scripts/build/build-native-libs.ts` fetches the commit in `../VENDOR.md` into
`../source` and applies these patches in name order; regenerate a patch with
`git -C vendor/fx-core/source diff` from that tree.
