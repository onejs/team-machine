#!/bin/sh
set -eu

case "$(uname -s):$(uname -m)" in
  Darwin:arm64) platform=macos-arm64 ;;
  Linux:x86_64) platform=linux-x86_64 ;;
  Linux:aarch64|Linux:arm64) platform=linux-arm64 ;;
  *) printf '%s\n' "Team Machine does not publish a binary for $(uname -s) $(uname -m)." >&2; exit 1 ;;
esac

releases=https://teammachine.sh/releases
install_dir="${HOME}/.local/lib/team-machine"
bin_dir="${HOME}/.local/bin"
command_path="$bin_dir/tm"
executable="$install_dir/tm"
if [ -e "$command_path" ] || [ -L "$command_path" ]; then
  if [ "$(readlink "$command_path" || true)" != "$executable" ]; then
    printf 'Move the existing command at %s before installing Team Machine.\n' "$command_path" >&2
    exit 1
  fi
fi

mkdir -p "$install_dir" "$bin_dir"
stage=$(mktemp -d "$install_dir/.download.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
download() {
  if ! curl -fsSL --proto '=https' "$1" -o "$2"; then
    printf 'Could not download %s. Check your connection and retry with `curl -fsSL https://teammachine.sh/install.sh | sh`.\n' "$1" >&2
    exit 1
  fi
}
download "$releases/stable" "$stage/version"
version=$(cat "$stage/version")
if ! printf '%s\n' "$version" | awk 'NR == 1 && /^v[0-9]+\.[0-9]+\.[0-9]+$/ { valid = 1 } END { exit !(NR == 1 && valid) }'; then
  printf 'Invalid release version at %s/stable. Retry the installer when the release is available.\n' "$releases" >&2
  exit 1
fi
url="$releases/$version/tm-$platform"
download "$url.sha256" "$stage/expected"
download "$url" "$stage/tm"
if command -v sha256sum >/dev/null 2>&1; then
  checksum=$(sha256sum "$stage/tm")
else
  checksum=$(shasum -a 256 "$stage/tm")
fi
if [ ! -s "$stage/tm" ] || [ "${checksum%% *}" != "$(cat "$stage/expected")" ]; then
  printf 'Checksum mismatch for %s. Retry the installer to download a fresh copy.\n' "$url" >&2
  exit 1
fi

test ! -d "$executable"
chmod 755 "$stage/tm"
mv -f "$stage/tm" "$executable"
if [ ! -L "$command_path" ]; then
  ln -s "$executable" "$command_path"
fi
printf 'Installed %s.\n' "$command_path"
printf 'Run "%s" setup to get started.\n' "$command_path"
printf '%s\n' 'Run export PATH="$HOME/.local/bin:$PATH" to use tm by name. Add it to your shell startup file for future terminals.'
