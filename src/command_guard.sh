#!/bin/sh
# Team Machine command guard (src/git_guard.rs installs it as sudo, doas, su,
# osascript, diskutil, umount, emulator and xcrun first on every agent session's PATH).
#
# root: pre-tool hooks judge the commands an agent types against the tool-call
# guards; this catches what they cannot see: a harness with no pre-command hook
# (privilege.hookless_runners), a `tm exec` shell, and a script that escalates
# inside a command. the shared policy checker applies the same guards here, so
# an `approval` guard asks the owner from this shim too.
#
# unmount: a forced unmount pulls the backing pages out from under every
# process running from that volume, and each one dies with SIGBUS. a plain
# unmount refuses while files are open, which is the check this keeps.
#
# emulator: an agent boots an android emulator only on a serial it claimed
# through scripts/sim-claim.sh (crates/tm-policy emulator_launch_refusal);
# the pre-tool hook applies the same verdict to absolute-path launches.
#
# xcrun: an agent boots an ios simulator only on a udid its session (or a
# process above the boot call) claimed through sim-claim.sh, so the claim cap
# and load admission count every booted device, xcodebuildmcp's included.
name=${0##*/}
simulator_work=
refuse() {
  echo "$name: refused for this agent session: $1 (Team Machine guardrail)" >&2
  exit 1
}
forced="a forced unmount kills every process running from the volume; stop the holders that lsof +f -- <mount point> lists, then unmount without force"
case $name in
  diskutil)
    gated=no
    case $(printf '%s' "${1:-}" | tr '[:upper:]' '[:lower:]') in
      unmount | unmountdisk | umount | umountdisk)
        for arg in "$@"; do
          if [ "$(printf '%s' "$arg" | tr '[:upper:]' '[:lower:]')" = force ]; then refuse "$forced"; fi
        done
        ;;
    esac
    ;;
  umount)
    gated=no
    for arg in "$@"; do
      case $arg in
        --) break ;;
        -*f*) refuse "$forced" ;;
      esac
    done
    ;;
  osascript)
    case $(printf '%s' "$*" | tr '[:upper:]' '[:lower:]') in
      *"administrator privileges"*) ;;
      *) gated=no ;;
    esac
    ;;
  xcrun)
    case "${1:-} ${2:-}" in
      "simctl boot") simulator_work=boot ;;
      "simctl bootstatus")
        for arg in "$@"; do
          case "$arg" in
            --*) ;;
            -*b*) simulator_work=boot; break ;;
          esac
        done
        ;;
      "simctl io")
        gated=no
        if [ "${4:-}" = recordVideo ]; then simulator_work=record; fi
        ;;
      xctrace\ *) ;;
      *) gated=no ;;
    esac
    ;;
esac
# the check may print a priority clamp to run the real command under.
prefix=
if [ "${gated:-yes}" = yes ]; then
  prefix=$(tm _policy-check --privilege-shim "$name" "$@") || exit $?
fi

# the real binary is the first one on PATH that is not a guard (see git_guard.sh).
set -f
real=
old_ifs=$IFS
IFS=:
for dir in $PATH; do
  case $dir in */git-guard | */git-guard/) continue ;; esac
  if [ -f "${dir:-.}/$name" ] && [ -x "${dir:-.}/$name" ] && ! [ "${dir:-.}/$name" -ef "$0" ]; then
    real=${dir:-.}/$name
    break
  fi
done
IFS=$old_ifs
set +f
if [ -z "$real" ]; then
  echo "$name: not found on PATH (only the Team Machine guard at $0)" >&2
  exit 127
fi
# launchd reads the disabled list only while a simulator starts, so write it before the boot.
if [ "$simulator_work" = boot ]; then
  for arg in "$@"; do
    case $arg in
      ????????-????-????-????-????????????)
        python3 "$HOME/team-machine/scripts/sim-background-services.py" preseed "$arg" >/dev/null 2>&1 || true
        ;;
    esac
  done
fi
if [ -n "$simulator_work" ] && [ -n "${TM_SESSION:-}" ] && ! tm machine grant show >/dev/null; then
  if [ "$simulator_work" = record ]; then
    exec tm run --here --window heavy --cores 2 --wait --wait-timeout 2m -- "$real" "$@"
  fi
  exec tm run --here --window heavy --wait --wait-timeout 2m --param profile=simulator-boot -- /bin/sh -c '
    real=$1; shift
    if [ "$2" = boot ]; then
      "$real" "$@" || exit $?
      exec "$real" simctl bootstatus "$3" -b >&2
    fi
    exec "$real" "$@"
  ' simulator-boot "$real" "$@"
fi
# shellcheck disable=SC2086 # the clamp is a fixed word list from the check
exec $prefix "$real" "$@"
