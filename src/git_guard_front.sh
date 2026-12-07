# Team Machine git guard, PATH half (src/git_guard.rs). `tm _session` writes
# this file; `tm setup shell` sources it from the tail of ~/.zshenv and
# ~/.zlogin, and `_session` points BASH_ENV at it, which bash reads after its
# profile files. Startup files and macOS path_helper (/etc/zprofile,
# /etc/profile) push the guard behind /usr/bin; this puts it back first.
# local shells only move guards already on PATH. non-interactive ssh shells
# also protect disk scans and locked worktrees, without enabling the
# other agent restrictions. POSIX sh, also sourced by zsh and bash.
@SSH_OWNER@
__tm_guard=@GUARD_DIR@
case ":$PATH:" in
  *":$__tm_guard:"*) ;;
  *)
    case $- in
      *i*) ;;
      *)
        if [ -n "${SSH_CONNECTION:-}" ]; then
          __tm_guard=@DISK_GUARD_DIR@
          case ":$PATH:" in
            *":$__tm_guard:"*) ;;
            *) PATH=$__tm_guard:$PATH; export PATH ;;
          esac
        fi
        ;;
    esac
    ;;
esac
case ":$PATH:" in
  ":$__tm_guard:"*) ;;
  *":$__tm_guard:"*)
    __tm_rest=":$PATH:"
    __tm_kept=
    while :; do
      case $__tm_rest in
        *":$__tm_guard:"*)
          __tm_kept=$__tm_kept${__tm_rest%%":$__tm_guard:"*}
          __tm_rest=:${__tm_rest#*":$__tm_guard:"}
          ;;
        *) break ;;
      esac
    done
    __tm_kept=${__tm_kept}${__tm_rest%:}
    PATH=$__tm_guard${__tm_kept}
    export PATH
    unset __tm_rest __tm_kept
    ;;
esac
# mise's shims resolve a repo's pinned node and bun for shells that never run
# the `mise activate` hook (agent tool shells). path_helper moves them behind
# /opt/homebrew/bin, so a session that carries them gets them back directly
# after the guard. shells without them on PATH stay as they are.
__tm_shims=@MISE_SHIMS_DIR@
# keep explicitly activated mise tools ahead of the shim, while still
# restoring the shim ahead of system tools in shells without activation.
__tm_before_shims=${PATH%%"$__tm_shims"*}
__tm_mise_installs=${MISE_DATA_DIR:-${__tm_shims%/shims}}/installs
case ":$__tm_before_shims:" in
  *":$__tm_mise_installs/"*) __tm_activated=1 ;;
  *) __tm_activated= ;;
esac
if [ -n "$__tm_shims" ] && [ -z "$__tm_activated" ]; then
  case ":$PATH:" in
    *":$__tm_shims:"*)
      __tm_rest=":$PATH:"
      __tm_kept=
      while :; do
        case $__tm_rest in
          *":$__tm_shims:"*)
            __tm_kept=$__tm_kept${__tm_rest%%":$__tm_shims:"*}
            __tm_rest=:${__tm_rest#*":$__tm_shims:"}
            ;;
          *) break ;;
        esac
      done
      __tm_kept=${__tm_kept}${__tm_rest%:}
      case $__tm_kept in
        ":$__tm_guard" | ":$__tm_guard:"*)
          PATH=$__tm_guard:$__tm_shims${__tm_kept#":$__tm_guard"}
          ;;
        *) PATH=$__tm_shims$__tm_kept ;;
      esac
      export PATH
      unset __tm_rest __tm_kept
      ;;
  esac
fi
if [ -r "${__tm_guard%/*}/shell-front.sh" ]; then
  . "${__tm_guard%/*}/shell-front.sh"
fi
unset __tm_guard __tm_shims __tm_before_shims __tm_mise_installs __tm_activated
