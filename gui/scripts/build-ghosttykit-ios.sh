#!/usr/bin/env bash
set -euo pipefail

# Build the earliest official post-1.3.1 Ghostty revision whose static
# XCFramework is self-contained for external linkers. The 1.3.1 tag drops
# native dependency objects from its iOS archive; upstream fixed that in
# #12217. Team Machine carries one auditable external-byte-backend patch and no
# Geistty application code.
GUI_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=../vendor/ghostty/versions.env
source "$GUI_ROOT/vendor/ghostty/versions.env"
PATCH_FILE="$GUI_ROOT/vendor/ghostty/ios-external-backend.patch"
PATCH_HASH="$(shasum -a 256 "$PATCH_FILE" | awk '{print $1}')"
LIBXEV_PATCH_FILE="$GUI_ROOT/vendor/ghostty/libxev-ios-async.patch"
LIBXEV_PATCH_HASH="$(shasum -a 256 "$LIBXEV_PATCH_FILE" | awk '{print $1}')"
SOURCE_LAYOUT="7"
BUILD_ID="$GHOSTTYKIT_REV-$PATCH_HASH-$LIBXEV_PATCH_HASH-$SOURCE_LAYOUT"
# Keep generated Ghostty sources outside gui/: Metro/Vite watches the app tree,
# and a universal Zig build creates thousands of files that would otherwise
# trigger needless reloads while the native framework is compiling.
CACHE_ROOT="${TM_GHOSTTY_CACHE:-$HOME/.cache/team-machine/ghosttykit}"
BUILD_JOBS="${TM_GHOSTTY_JOBS:-1}"
SOURCE_DIR="$CACHE_ROOT/$BUILD_ID"
LIBXEV_CACHE="$CACHE_ROOT/libxev-$LIBXEV_PATCH_HASH"
# bun copies the file: dependency at install, before this runs, so the framework
# goes into the installed copy that CocoaPods reads.
OUTPUT_DIR="$GUI_ROOT/node_modules/tm-native/ios/Frameworks"
FRAMEWORK="$OUTPUT_DIR/GhosttyKit.xcframework"
STAMP="$CACHE_ROOT/installed-rev"
ZIG_BIN="$(bash "$GUI_ROOT/scripts/ghosttykit-zig.sh" resolve)"

if [[ -f "$STAMP" ]] && [[ "$(<"$STAMP")" == "$BUILD_ID" ]] && \
   [[ -f "$FRAMEWORK/ios-arm64/libghostty-internal-fat.a" ]] && \
   [[ -f "$FRAMEWORK/ios-arm64-simulator/libghostty-internal-fat.a" ]]; then
  echo "GhosttyKit $GHOSTTYKIT_REV already installed"
  exit 0
fi

command -v git >/dev/null || { echo "git is required to build GhosttyKit" >&2; exit 1; }
command -v patch >/dev/null || { echo "patch is required to build GhosttyKit" >&2; exit 1; }

mkdir -p "$CACHE_ROOT" "$OUTPUT_DIR"

# serialize access to the shared content-addressed cache so concurrent ios
# builds do not race inside zig build or xcodebuild -create-xcframework
if [[ "${TM_GHOSTTY_LOCKED:-}" != "$BUILD_ID" ]]; then
  exec /usr/bin/lockf -k "$CACHE_ROOT/.lock-$BUILD_ID" env TM_GHOSTTY_LOCKED="$BUILD_ID" bash "$0" "$@"
fi

if [[ ! -d "$SOURCE_DIR/.git" ]]; then
  git clone --filter=blob:none --no-checkout "$GHOSTTYKIT_REPO" "$SOURCE_DIR"
fi
if [[ ! -f "$SOURCE_DIR/.team-machine-patch-applied" ]]; then
  git -C "$SOURCE_DIR" fetch origin "$GHOSTTYKIT_REV"
  git -C "$SOURCE_DIR" checkout --detach "$GHOSTTYKIT_REV"
  git -C "$SOURCE_DIR" apply --check "$PATCH_FILE"
  git -C "$SOURCE_DIR" apply "$PATCH_FILE"
  touch "$SOURCE_DIR/.team-machine-patch-applied"
fi
declared_zig=$(sed -n 's/.*\.minimum_zig_version[^"]*"\([^"]*\)".*/\1/p' \
  "$SOURCE_DIR/build.zig.zon" | head -1)
[[ "$declared_zig" == "$GHOSTTYKIT_ZIG_VERSION" ]] || {
  echo "GhosttyKit source requires Zig ${declared_zig:-unavailable}; pinned toolchain is $GHOSTTYKIT_ZIG_VERSION" >&2
  exit 1
}

BUILT_FRAMEWORK="$SOURCE_DIR/macos/GhosttyKit.xcframework"
# SOURCE_DIR is content-addressed by BUILD_ID, so a complete framework in it is
# this build's output. Rerunning zig build only reruns xcodebuild
# -create-xcframework, which can hang indefinitely on the CI host.
if [[ ! -f "$BUILT_FRAMEWORK/ios-arm64/libghostty-internal-fat.a" ]] || \
   [[ ! -f "$BUILT_FRAMEWORK/ios-arm64-simulator/libghostty-internal-fat.a" ]]; then
  # Ghostty's pinned libxev uses EVFILT_MACHPORT for every Darwin target, but
  # iOS kqueue never delivers that filter. Patch a private content-addressed Zig
  # cache so renderer, IO, and shutdown wakeups share one correct implementation
  # without mutating the user's global cache.
  mkdir -p "$LIBXEV_CACHE"
  (
    cd "$SOURCE_DIR"
    "$ZIG_BIN" build \
      --fetch=all \
      --cache-dir "$SOURCE_DIR/.zig-cache" \
      --global-cache-dir "$LIBXEV_CACHE"
  )
  LIBXEV_DIRS=("$LIBXEV_CACHE"/p/libxev-*)
  [[ "${#LIBXEV_DIRS[@]}" -eq 1 ]] && [[ -d "${LIBXEV_DIRS[0]}" ]] || {
    echo "Expected one pinned libxev package in $LIBXEV_CACHE/p" >&2
    exit 1
  }
  LIBXEV_DIR="${LIBXEV_DIRS[0]}"
  if [[ ! -f "$LIBXEV_DIR/.team-machine-ios-async-$LIBXEV_PATCH_HASH" ]]; then
    patch --batch --forward -p1 -d "$LIBXEV_DIR" < "$LIBXEV_PATCH_FILE"
    touch "$LIBXEV_DIR/.team-machine-ios-async-$LIBXEV_PATCH_HASH"
  fi

  # remove partial xcframework outputs from interrupted runs so xcodebuild
  # -create-xcframework does not exit 70 on an existing output directory
  rm -rf "$SOURCE_DIR/zig-out/lib/ghostty-vt.xcframework" "$BUILT_FRAMEWORK"

  (
    cd "$SOURCE_DIR"
    "$ZIG_BIN" build \
      "-j$BUILD_JOBS" \
      --cache-dir "$SOURCE_DIR/.zig-cache" \
      --global-cache-dir "$LIBXEV_CACHE" \
      -Demit-xcframework=true \
      -Dxcframework-target=universal \
      -Demit-macos-app=false \
      -Doptimize=ReleaseFast
  )

fi

[[ -d "$BUILT_FRAMEWORK" ]] || { echo "GhosttyKit build produced no XCFramework" >&2; exit 1; }

rm -rf "$FRAMEWORK"
cp -R "$BUILT_FRAMEWORK" "$FRAMEWORK"

# CocoaPods requires every slice in a vendored static XCFramework to expose the
# same library basename. Ghostty's universal product also includes a macOS
# `ghostty-internal.a` slice beside the iOS `libghostty-internal-fat.a` slices, which makes pod
# validation reject the framework even though this pod is iOS-only. Identify
# that slice by platform—XCFramework array order is not stable between builds.
while IFS= read -r index; do
  plutil -remove "AvailableLibraries.$index" "$FRAMEWORK/Info.plist"
done < <(
  plutil -extract AvailableLibraries json -o - "$FRAMEWORK/Info.plist" |
    jq -r 'to_entries | reverse[] | select(.value.SupportedPlatform == "macos") | .key'
)
rm -rf "$FRAMEWORK/macos-arm64_x86_64"
printf '%s\n' "$BUILD_ID" > "$STAMP"

echo "Installed GhosttyKit $GHOSTTYKIT_REV at $FRAMEWORK"
