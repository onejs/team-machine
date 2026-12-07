#!/bin/sh
# agent disk scans are refused, including unknown paths and all option forms,
# except the bounded one-level form: nice -n 19 du -x -k -d 1 <paths>.
# the scan is maintenance: it stops for another command's quiet barrier.
windows="${TM_HOME:-$HOME/.team-machine}/windows/state.json"
ancestors=" "
pid=$$
while [ "${pid:-1}" -gt 1 ]; do
  ancestors="$ancestors$pid "
  pid=$(ps -o ppid= -p "$pid" | tr -d ' ')
done
holders() {
  awk -F'[:,]' -v want="\"$1\"" '
    function emit() { if (pid && index(kind, want) && !unavailable) print pid }
    /^ *"kind":/ { emit(); kind = $2; pid = unavailable = 0 }
    /^ *"holder_pid":/ { pid = $2 + 0 }
    /^ *"unavailable":/ { unavailable = ($2 ~ /true/) }
    END { emit() }
  ' "$windows" 2>/dev/null
}
held_by_ancestor() {
  for holder in $(holders "$1"); do
    case $ancestors in *" $holder "*) return 0 ;; esac
  done
  return 1
}
quiet_active() {
  held_by_ancestor heavy && return 1
  for holder in $(holders quiet); do
    case $ancestors in *" $holder "*) ;; *) return 0 ;; esac
  done
  return 1
}
if [ "$1" = -x ] && [ "$2" = -k ] && [ "$3" = -d ] && [ "$4" = 1 ] && [ $# -gt 4 ] &&
  [ "$(ps -o nice= -p $$)" -ge 19 ]; then
  shift 4
  bounded=1
  for path in "$@"; do
    case $path in -*) bounded= ;; esac
  done
  if [ -n "$bounded" ]; then
    if quiet_active; then
      echo 'Team Machine deferred du: a quiet measurement window is waiting or running on this host. Retry after it ends.' >&2
      exit 75
    fi
    /usr/bin/du -x -k -d 1 "$@" &
    scan=$!
    trap 'kill -CONT "$scan" 2>/dev/null; kill "$scan" 2>/dev/null; exit 143' INT TERM HUP
    stopped=
    while kill -0 "$scan" 2>/dev/null; do
      if quiet_active; then
        [ -n "$stopped" ] || kill -STOP "$scan" 2>/dev/null
        stopped=1
      elif [ -n "$stopped" ]; then
        kill -CONT "$scan" 2>/dev/null
        stopped=
      fi
      sleep 1
    done
    wait "$scan"
    exit $?
  fi
fi
echo 'Team Machine refused du: recursive disk scans are disabled. Use tm machine disk report for cached sizes and freshness, df -h for volume free space, stat -f %z <file> for one file, or the bounded form nice -n 19 du -x -k -d 1 <paths>. Unknown sizes remain unknown.' >&2
exit 1
