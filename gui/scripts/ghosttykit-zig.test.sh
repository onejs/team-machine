#!/usr/bin/env bash
set -euo pipefail

GUI_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
RESOLVER="$GUI_ROOT/scripts/ghosttykit-zig.sh"
TEST_ROOT=$(mktemp -d)
trap 'rm -rf "$TEST_ROOT"' EXIT

fake_bin="$TEST_ROOT/bin"
zig_prefix="$TEST_ROOT/zig@0.15"
version_file="$TEST_ROOT/zig-version"
brew_calls="$TEST_ROOT/brew-calls"
mkdir -p "$fake_bin" "$zig_prefix/bin"

cat > "$fake_bin/brew" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$GHOSTTYKIT_ZIG_TEST_BREW_CALLS"
case "${1:-}" in
  --prefix)
    [[ "${2:-}" == "zig@0.15" ]]
    printf '%s\n' "$GHOSTTYKIT_ZIG_TEST_PREFIX"
    ;;
  install)
    [[ "${2:-}" == "zig@0.15" ]]
    [[ "${HOMEBREW_NO_AUTO_UPDATE:-}" == "1" ]]
    ;;
  *)
    exit 2
    ;;
esac
SH
chmod +x "$fake_bin/brew"

cat > "$zig_prefix/bin/zig" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[[ "${1:-}" == "version" ]]
cat "$GHOSTTYKIT_ZIG_TEST_VERSION_FILE"
SH
chmod +x "$zig_prefix/bin/zig"

run_resolver() {
  PATH="$fake_bin:/usr/bin:/bin" \
    GHOSTTYKIT_ZIG_TEST_BREW_CALLS="$brew_calls" \
    GHOSTTYKIT_ZIG_TEST_PREFIX="$zig_prefix" \
    GHOSTTYKIT_ZIG_TEST_VERSION_FILE="$version_file" \
    bash "$RESOLVER" "$@"
}

printf '0.16.0\n' > "$version_file"
if run_resolver resolve > "$TEST_ROOT/mismatch.out" 2> "$TEST_ROOT/mismatch.err"; then
  echo 'GhosttyKit Zig resolver accepted 0.16.0' >&2
  exit 1
fi
test ! -s "$TEST_ROOT/mismatch.out"
grep -Fq 'GhosttyKit requires Zig 0.15.2; found 0.16.0' "$TEST_ROOT/mismatch.err"

printf '0.15.2\n' > "$version_file"
resolved=$(run_resolver resolve 2> "$TEST_ROOT/exact.err")
test "$resolved" = "$zig_prefix/bin/zig"
test "$(GHOSTTYKIT_ZIG_TEST_VERSION_FILE="$version_file" "$resolved" version)" = '0.15.2'
grep -Fq "GhosttyKit Zig 0.15.2 selected at $zig_prefix/bin/zig" "$TEST_ROOT/exact.err"

: > "$brew_calls"
test "$(run_resolver install 2> "$TEST_ROOT/install.err")" = "$zig_prefix/bin/zig"
grep -Fxq 'install zig@0.15' "$brew_calls"
grep -Fxq -- '--prefix zig@0.15' "$brew_calls"

echo 'GhosttyKit Zig resolver tests passed'
