#!/bin/sh
# Team Machine `open` shim (src/agent_tabs.rs). It sits first on every agent
# session's PATH next to the git guard and records each web page a session
# opens in a browser, so the daemon can close that tab when the session ends
# or sits idle an hour. Arguments pass to the real open unchanged, and a
# human's own shells never see this file.
if [ -n "${TM_SESSION:-}" ]; then
  for __tm_arg in "$@"; do
    __tm_url=
    case "$__tm_arg" in
      http://* | https://*) __tm_url=$__tm_arg ;;
      *.html | *.htm)
        if [ -f "$__tm_arg" ]; then
          # browsers report file URLs percent-encoded; spaces are the common case.
          __tm_url="file://$(cd "$(dirname "$__tm_arg")" 2>/dev/null && pwd)/$(basename "$__tm_arg")"
          __tm_url=$(printf '%s' "$__tm_url" | sed 's/ /%20/g')
        fi
        ;;
    esac
    if [ -n "$__tm_url" ]; then
      printf '%s\t%s\t%s\t%s\n' "$(date +%s)" "$TM_SESSION" "${TM_MACHINE_ID:-}" "$__tm_url" \
        >>@LEDGER@ 2>/dev/null
    fi
  done
fi
exec /usr/bin/open "$@"
