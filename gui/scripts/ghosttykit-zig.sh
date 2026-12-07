#!/usr/bin/env bash
set -euo pipefail

GUI_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# shellcheck source=../vendor/ghostty/versions.env
source "$GUI_ROOT/vendor/ghostty/versions.env"

command -v brew >/dev/null || {
  echo "GhosttyKit Zig toolchain requires Homebrew" >&2
  exit 1
}

case "${1:-}" in
  install)
    HOMEBREW_NO_AUTO_UPDATE=1 brew install "$GHOSTTYKIT_ZIG_HOMEBREW_FORMULA"
    ;;
  resolve) ;;
  *)
    echo "usage: $0 install|resolve" >&2
    exit 2
    ;;
esac

zig_prefix=$(brew --prefix "$GHOSTTYKIT_ZIG_HOMEBREW_FORMULA" 2>/dev/null) || {
  echo "GhosttyKit requires $GHOSTTYKIT_ZIG_HOMEBREW_FORMULA; install it with: brew install $GHOSTTYKIT_ZIG_HOMEBREW_FORMULA" >&2
  exit 1
}
zig_bin="$zig_prefix/bin/zig"
[[ -x "$zig_bin" ]] || {
  echo "GhosttyKit requires Zig $GHOSTTYKIT_ZIG_VERSION at $zig_bin" >&2
  exit 1
}
found=$("$zig_bin" version 2>/dev/null) || {
  echo "GhosttyKit could not read the Zig version from $zig_bin" >&2
  exit 1
}
[[ "$found" == "$GHOSTTYKIT_ZIG_VERSION" ]] || {
  echo "GhosttyKit requires Zig $GHOSTTYKIT_ZIG_VERSION; found ${found:-unavailable} at $zig_bin" >&2
  exit 1
}

echo "GhosttyKit Zig $GHOSTTYKIT_ZIG_VERSION selected at $zig_bin" >&2
printf '%s\n' "$zig_bin"
