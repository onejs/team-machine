# libghostty-vt local patches

Team Machine carries a small source-level patch for authoritative terminal
rehydration:

- export non-mutating C formatters for terminal-only state and a selected
  primary or alternate screen buffer;
- let `TerminalFormatter` target an explicitly selected screen;
- expose scrolling-region coordinates and a monotonic scrollback generation
  through `GhosttyTerminalData`;
- expose row-relative grid references so descending history chunks do not
  rescan from the oldest retained page;
- count rows moved into scrollback so background attach backfill can detect
  eviction without pausing the PTY tail.

The reproducible patch is `authoritative-terminal.patch`.
`scripts/build/build-native-libs.ts` fetches the upstream commit recorded in
`../VENDOR.md` into `../source` and applies every patch here in name order.

The local `GhosttyTerminalData` values start after the highest value owned by
the pinned upstream. When upstream adds data kinds, renumber the local values
and the matching constants in `src/terminal_engine.rs` together.

Regenerate a patch from the fetched tree after changing it:

```sh
git -C vendor/libghostty-vt/source diff > \
  vendor/libghostty-vt/patches/authoritative-terminal.patch
```

`no-host-apple-sdk.patch` drops the host Apple SDK from the lib-vt build
(`src/build/GhosttyLibVt.zig`): the static archive links no frameworks, and
zig 0.16's bundled libc++ does not compile against the Xcode 27 SDK headers,
so lib-vt uses zig's bundled darwin headers on every Xcode.
