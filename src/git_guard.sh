#!/bin/sh
# Team Machine shared-checkout git guard (src/git_guard.rs). `tm _session`
# writes this file and puts its directory first on every agent session's PATH.
#
# A primary checkout can hold other sessions' uncommitted work.
# Command-text policy cannot see which directory git will act on (a failed
# `cd x && git checkout -f ...` runs in the primary checkout), so the check
# lives here, where the real cwd and arguments are known. Starting a rebase
# requires a linked worktree even when the primary checkout is clean. A linked
# worktree is refused only a dirty merge without --ff-only; every other
# subcommand execs git directly.
# A stash in a dirty primary checkout, including a rebase, pull or merge
# autostash, takes every session's edits out of the tree, and a reapply that
# fails leaves them in a stash entry their owners never see.

# the real git is the first one on PATH that is not a guard. every guard is
# installed as <TM_HOME>/git-guard/git, and a session nested under another
# TM_HOME (a test or review harness) puts a second copy on PATH.
#
# re-entrancy: a hook, helper, or alias can re-invoke `git` inside a guarded
# git, and a shim replaced on disk mid-run no longer matches its own inode.
# the outer invocation exports its resolved git; nested invocations use it
# directly instead of scanning PATH (where only guards may remain). the scan
# also skips its own path by string, so a replaced-while-running shim never
# resolves to its own pathname. depth fails closed: legit nesting (a hook's
# git) is one level deep, so anything past the cap is guards exec-ing each
# other.
set -f
depth=${TM_GIT_GUARD_DEPTH:-0}
case $depth in '' | *[!0-9]*) depth=0 ;; esac
if [ "$depth" -gt 8 ]; then
  echo "Team Machine git guard: refusing nested git at depth $depth: the guard is invoking itself instead of real git" >&2
  exit 1
fi
export TM_GIT_GUARD_DEPTH=$((depth + 1))
real_git=
if [ "${TM_GIT_GUARD_ACTIVE:-}" = 1 ] && [ -n "${TM_GIT_GUARD_REAL_GIT:-}" ] && [ -x "$TM_GIT_GUARD_REAL_GIT" ]; then
  real_git=$TM_GIT_GUARD_REAL_GIT
else
  old_ifs=$IFS
  IFS=:
  for dir in $PATH; do
    case $dir in */git-guard | */git-guard/ | */disk-guard | */disk-guard/) continue ;; esac
    if [ -f "${dir:-.}/git" ] && [ -x "${dir:-.}/git" ] && [ "${dir:-.}/git" != "$0" ] && ! [ "${dir:-.}/git" -ef "$0" ]; then
      real_git=${dir:-.}/git
      break
    fi
  done
  IFS=$old_ifs
  if [ -z "$real_git" ]; then
    echo "git: not found on PATH (only the Team Machine guard at $0)" >&2
    exit 127
  fi
  export TM_GIT_GUARD_ACTIVE=1 TM_GIT_GUARD_REAL_GIT="$real_git"
fi
set +f

# a login shell can put another git ahead of the daemon's direct-git link.
# discard the link's paths, leaving different overrides intact.
direct_git=${TM_HOME:-$HOME/.team-machine}/direct-git/git
if [ -n "${GIT_EXEC_PATH:-}" ] && [ -L "$direct_git" ] && ! [ "$real_git" -ef "$direct_git" ]; then
  direct_usr=$(dirname "$(dirname "$(readlink "$direct_git")")")
  [ "$GIT_EXEC_PATH" != "$direct_usr/libexec/git-core" ] || unset GIT_EXEC_PATH
  [ "${GIT_TEMPLATE_DIR:-}" != "$direct_usr/share/git-core/templates" ] || unset GIT_TEMPLATE_DIR
fi

# the daemon's direct-git link points at an Xcode git whose helper and
# template paths are compiled in as /Applications/Xcode.app, so a session that
# inherited the link's PATH without GIT_EXEC_PATH (started under an older
# daemon) breaks https remotes once Xcode has another name. name them from
# the link's target, as the daemon does.
case $real_git in
  */direct-git/git)
    if [ -z "${GIT_EXEC_PATH:-}" ] && [ -L "$real_git" ]; then
      usr=$(dirname "$(dirname "$(readlink "$real_git")")")
      if [ -d "$usr/libexec/git-core" ]; then
        export GIT_EXEC_PATH="$usr/libexec/git-core" GIT_TEMPLATE_DIR="$usr/share/git-core/templates"
      fi
    fi
    ;;
esac

sub=
takes_value=false
for arg do
  if $takes_value; then
    takes_value=false
    continue
  fi
  case $arg in
    -C | -c | --git-dir | --work-tree | --namespace | --config-env | --super-prefix) takes_value=true ;;
    -*) ;;
    *)
      sub=$arg
      break
      ;;
  esac
done
case $0 in
  */disk-guard/git) [ "$sub" = worktree ] || exec "$real_git" "$@" ;;
esac
# a pickaxe diffs every commit it walks, and -n does not stop the walk for a
# rare string: unbounded over 109k commits it held a core for 7 minutes, where
# a pathspec answered in 0.9 s and --since=14.days in 27 s.
# --all also walks the notes ref's half-million commits: 58 s with a pathspec
# where --branches --remotes took 8 s (2026-11-21).
if [ "$sub" = log ]; then
  pickaxe=false bounded=false all=false
  for arg do
    case $arg in
      -S | -S?* | -G | -G?* | --pickaxe-regex) pickaxe=true ;;
      -- | --since | --since=* | --after | --after=* | --max-age=* | *..*) bounded=true ;;
      --all) all=true ;;
    esac
  done
  if $pickaxe && $all; then
    printf 'Team Machine refused `git %s`: --all walks the notes history too (minutes here). Use --branches --remotes, and --not origin/main to skip main.\n' "$*" >&2
    exit 1
  fi
  if $pickaxe && ! $bounded; then
    printf 'Team Machine refused `git %s`: a pickaxe (-S/-G) over all history takes minutes here. Add a pathspec (`-- <dir>`), --since=<date>, or a revision range; `-- .` searches everything on purpose.\n' "$*" >&2
    exit 1
  fi
fi
# existence and type/size probes are local by default, including over a promisor remote.
if [ "$sub" = cat-file ] && [ -z "${GIT_NO_LAZY_FETCH+x}" ]; then
  for arg do
    case $arg in
      --) break ;;
      -e | -t | -s)
        for object do :; done
        case $object in *:*) break ;; esac
        export GIT_NO_LAZY_FETCH=1
        break
        ;;
      --batch-check | --batch-check=*)
        export GIT_NO_LAZY_FETCH=1
        break
        ;;
    esac
  done
fi
if [ "$sub" = show ] && [ -n "${GIT_NO_LAZY_FETCH+x}" ]; then
  exec "$real_git" "$@"
fi
case $sub in
  checkout | switch | reset | restore | clean | fetch | pull | push | rebase | merge | stash | init | worktree | show) ;;
  *) exec "$real_git" "$@" ;;
esac

# prints the refusal, or nothing when the command may run. it runs in a
# subshell, so the replayed -C and --git-dir never leak into the final exec.
# (a function because bash 3.2, macOS /bin/sh, misparses `case` inside `$(`.)
guard() {
  CDPATH=
  while [ $# -gt 0 ]; do
    case $1 in
      -C)
        cd -- "$2" 2>/dev/null || exit 0
        shift 2
        ;;
      --git-dir) export GIT_DIR="$2" && shift 2 ;;
      --git-dir=*) export GIT_DIR="${1#*=}" && shift ;;
      --work-tree) export GIT_WORK_TREE="$2" && shift 2 ;;
      --work-tree=*) export GIT_WORK_TREE="${1#*=}" && shift ;;
      -c)
        # replayed through the environment so `git config` below sees it;
        # a bare `-c key` means true, as git reads it.
        n=${GIT_CONFIG_COUNT:-0}
        case $2 in
          *=*) export "GIT_CONFIG_KEY_$n=${2%%=*}" "GIT_CONFIG_VALUE_$n=${2#*=}" ;;
          *) export "GIT_CONFIG_KEY_$n=$2" "GIT_CONFIG_VALUE_$n=true" ;;
        esac
        export GIT_CONFIG_COUNT=$((n + 1))
        shift 2
        ;;
      --namespace | --config-env | --super-prefix) shift 2 ;;
      -*) shift ;;
      *) break ;;
    esac
  done
  sub=$1
  shift

  # a promisor fetch of a missing commit sends no haves, so it downloads the
  # commit's whole history of commits and trees (minutes and gigabytes here).
  case $sub in
    show | checkout | switch | reset)
      [ -z "${GIT_NO_LAZY_FETCH+x}" ] || exit 0
      value=false
      for arg do
        if $value; then
          value=false
          continue
        fi
        case $sub:$arg in
          *:--) break ;;
          show:--*=* | show:--stat | show:--shortstat | show:--numstat | show:--summary | show:--raw | show:--oneline | show:--name-only | show:--name-status | show:--no-color | show:--no-patch | show:--no-walk | show:--quiet | show:--patch | show:--abbrev-commit | show:--no-abbrev-commit | show:-s | show:-q | show:-p | show:-[0-9]*) continue ;;
          show:-*) break ;;
          checkout:-[bB] | checkout:--orphan | switch:-[cC] | switch:--create | switch:--force-create | switch:--orphan)
            value=true
            continue
            ;;
          *:-*) continue ;;
        esac
        object=${arg%%[:~^]*}
        case $object in
          "" | *[!0123456789abcdefABCDEF]*) continue ;;
        esac
        if [ "${#object}" -ge 7 ] && [ "${#object}" -le 64 ] && [ ! -e "$object" ]; then
          if ! GIT_NO_LAZY_FETCH=1 "$real_git" cat-file -e "${object}^{object}" 2>/dev/null; then
            printf 'Git object %s is missing from this checkout (partial clone), and fetching it lazily downloads its whole history. Fetch a branch containing it, or pass GIT_NO_LAZY_FETCH=0 to force a promisor fetch.\n' "$object"
            exit 128
          fi
        fi
      done
      [ "$sub" != show ] || exit 0
      ;;
  esac

  if [ "$sub" = worktree ]; then
    [ "${1:-}" = remove ] || exit 0
    shift
    for path do
      case $path in -*) continue ;; esac
      locked=$(unset GIT_DIR GIT_WORK_TREE; "$real_git" -C "$path" rev-parse --path-format=absolute --git-path locked 2>/dev/null) || exit 0
      if [ -f "$locked" ]; then
        printf 'Team Machine refused to remove locked worktree %s: %s\n' "$path" "$(cat "$locked")"
        echo 'Release it through tm finish on its owning machine; a remote worker can be live without any process on this host.'
      fi
      exit 0
    done
    exit 0
  fi

  if [ "$sub" = init ]; then
    want_bare=false
    separate=false
    init_dir=
    takes_value=false
    end_opts=false
    for arg do
      if $takes_value; then
        takes_value=false
        continue
      fi
      if ! $end_opts; then
        case $arg in
          -h | --help) exit 0 ;;
          --)
            end_opts=true
            continue
            ;;
          --bare)
            want_bare=true
            continue
            ;;
          --no-bare)
            want_bare=false
            continue
            ;;
          --separate-git-dir)
            separate=true
            takes_value=true
            continue
            ;;
          --separate-git-dir=*)
            separate=true
            continue
            ;;
          --no-separate-git-dir)
            separate=false
            continue
            ;;
          -b | --initial-branch | --template | --object-format | --ref-format)
            takes_value=true
            continue
            ;;
          -*) continue ;;
        esac
      fi
      [ -z "$init_dir" ] && init_dir=$arg
    done
    if [ -n "${GIT_DIR:-}" ] && ! $separate; then
      if ! $want_bare || [ -z "$init_dir" ]; then
        if [ -z "${GIT_WORK_TREE:-}" ] || $want_bare; then
          if init_dirs=$("$real_git" rev-parse --is-bare-repository --path-format=absolute --git-common-dir 2>/dev/null); then
            {
              read -r init_bare
              read -r init_common
            } <<EOF
$init_dirs
EOF
            if [ "$init_bare" = false ]; then
              printf 'Team Machine refused `git init %s`: GIT_DIR points at the non-bare repository %s, and running git init here writes core.bare=true into its shared config.\n' "$*" "$init_common"
              echo 'Unset GIT_DIR and GIT_WORK_TREE (env -u GIT_DIR -u GIT_WORK_TREE) before initializing another repository.'
              exit 0
            fi
          fi
        fi
      fi
    fi
    if $want_bare && ! $separate; then
      target=${init_dir:-.}
      if [ -e "$target/.git" ] || [ "$("$real_git" --git-dir="$target" rev-parse --is-bare-repository 2>/dev/null)" = false ]; then
        printf 'Team Machine refused `git init %s`: %s is an existing non-bare checkout, and --bare marks it or its shared repository bare.\n' "$*" "$target"
        echo 'Initialize bare repositories in a fresh directory (git init --bare <new-dir>).'
        exit 0
      fi
    fi
    exit 0
  fi

  # Shallow fetches affect the common git dir in every repository form. The
  # checkout-discard rules below apply only to non-bare primary checkouts.
  dirs=$("$real_git" rev-parse --is-bare-repository --path-format=absolute --git-dir --git-common-dir 2>/dev/null) || exit 0
  {
    read -r bare
    read -r git_dir
    read -r common_dir
  } <<EOF
$dirs
EOF
  # a depth-limited fetch into a complete clone records shallow roots in the
  # common git dir, so the primary and every worktree of that clone turn
  # shallow; history walks then stop there. clones that are already shallow
  # (CI checkouts) and --unshallow are left alone. a fresh init has no refs and
  # an unborn HEAD, so its first fetch may be shallow. any ref counts, including
  # a branch HEAD does not name, and so does a detached HEAD with no ref. the
  # inspection reads no object: in a partial clone, reading one that is gone
  # (a removed alternate) fetches it from the promisor remote, and rev-list
  # --all spent 399s that way before the real git started (t-mw4mvswp-1w460).
  # an inspection that fails is not an empty repository: git's own error stands.
  # main is not branch-protected on the shared remotes, so a push whose source
  # came out empty (`git push origin "$sha:refs/heads/main"` with no sha)
  # would delete it for everyone. deleting main is never an agent's push.
  case $sub in
    push)
      deleting=false
      remote=
      repo=
      refspecs=false
      srcs=
      takes_value=false
      takes_repo=false
      for arg do
        if $takes_value; then
          takes_value=false
          $takes_repo && repo=$arg
          takes_repo=false
          continue
        fi
        case $arg in
          -d | --delete) deleting=true ;;
          --repo=*) repo=${arg#--repo=} ;;
          --repo)
            takes_value=true
            takes_repo=true
            ;;
          -o | --push-option | --receive-pack | --exec) takes_value=true ;;
          --all | --mirror | --branches)
            refspecs=true
            srcs="$srcs --branches"
            ;;
          -*) ;;
          *)
            if [ -z "$remote" ]; then
              remote=$arg
            else
              refspecs=true
              src=${arg#+}
              src=${src%%:*}
              [ -n "$src" ] && srcs="$srcs $src"
            fi
            ;;
        esac
      done
      # --repo names the remote only when no positional remote is given.
      [ -n "$remote" ] || remote=$repo
      if [ -z "$remote" ]; then
        current=$("$real_git" symbolic-ref --short -q HEAD)
        remote=$("$real_git" config --get "branch.$current.remote" 2>/dev/null || echo origin)
      fi
      # a push with no refspec of its own uses remote.<name>.push of the
      # remote it pushes to, so that remote's configured deletion counts too.
      configured=
      $refspecs || configured=$("$real_git" config --get-all "remote.$remote.push" 2>/dev/null)
      for arg in "$@" $configured; do
        case $arg in
          :main | +:main | :refs/heads/main | +:refs/heads/main) gone=$arg ;;
          main | refs/heads/main)
            $deleting || continue
            gone="--delete $arg"
            ;;
          *) continue ;;
        esac
        printf 'Team Machine refused `git push %s`: `%s` deletes the remote main, which no branch protection stops.\n' "$*" "$gone"
        echo 'An empty source ref (":refs/heads/main") usually means a variable holding a commit came out empty; check it before pushing.'
        exit 0
      done
      # an optional executable config hook receives git, remote URL,
      # published-ref selector and source revisions on every push. its exit
      # status decides; stdout goes to stderr so a diagnostic stays visible
      # without the outer capture reading it as a refusal.
      hook=${TM_HOME:-$HOME/.team-machine}/git-push-guard
      if [ -x "$hook" ]; then
        published=--remotes="$remote"
        url=$("$real_git" remote get-url "$remote" 2>/dev/null) || {
          url=$remote
          published=--remotes
        }
        "$hook" "$real_git" "$url" "$published" ${srcs:-HEAD} >&2
        hook_status=$?
        [ "$hook_status" -eq 0 ] || {
          printf 'Team Machine refused `git push`: configured hook %s exited %s.\n' "$hook" "$hook_status"
          exit "$hook_status"
        }
      fi
      exit 0
      ;;
  esac
  case $sub in
    fetch | pull)
      for arg do
        case $arg in
          --) break ;;
          --depth | --depth=* | --shallow-since | --shallow-since=* | --shallow-exclude | --shallow-exclude=*)
            [ "$("$real_git" rev-parse --is-shallow-repository 2>/dev/null)" = false ] || exit 0
            # an actions runner's own checkout is no agent's shared git dir,
            # and actions/checkout fetches it shallow on every reuse.
            case $common_dir in "${GITHUB_WORKSPACE:-/nonexistent}"/*) exit 0 ;; esac
            # stdout only: a warning on stderr must not look like a ref.
            # a non-zero exit is unknown, and unknown is not empty.
            refs=$("$real_git" for-each-ref --count=1 --format=x 2>/dev/null)
            refs_status=$?
            if [ "$refs_status" -ne 0 ]; then
              detail=$("$real_git" for-each-ref --count=1 --format=x 2>&1 >/dev/null)
              if [ -z "$detail" ]; then
                printf 'git for-each-ref --count=1 exited %s\n' "$refs_status"
              else
                printf '%s\n' "$detail"
              fi
              exit "$refs_status"
            fi
            [ -n "$refs" ] || "$real_git" rev-parse -q --verify HEAD >/dev/null 2>&1 || exit 0
            printf 'Team Machine refused `git %s %s`: the repository at %s is complete, and %s would make it shallow for every checkout sharing its git dir.\n' "$sub" "$*" "$common_dir" "$arg"
            # an alternate that no longer exists leaves the history it held
            # unreadable; relative entries are relative to the objects dir.
            if [ -f "$common_dir/objects/info/alternates" ]; then
              while IFS= read -r alt || [ -n "$alt" ]; do
                case $alt in
                  '' | '#'* | '"'*) continue ;;
                  /*) ;;
                  *) alt=$common_dir/objects/$alt ;;
                esac
                [ -d "$alt" ] || printf 'Its object store borrows %s, which no longer exists, so history held only there is unreadable.\n' "$alt"
              done <"$common_dir/objects/info/alternates"
            fi
            echo 'Fetch without a depth (git fetch origin <ref>), or make a separate shallow clone for a throwaway read.'
            exit 0
            ;;
        esac
      done
      [ "$sub" = pull ] || exit 0
      ;;
  esac

  [ "$bare" = false ] || exit 0
  # a remote builder workspace (scripts/exec/backend/remote.sh) is the scratch
  # tree of the one job holding its lock, marked for its whole life by a file
  # in its git dir (the payload directory is gone before the job's command
  # runs); its leftovers, including a delivery's staged source, are a previous
  # build's, never another session's work.
  [ ! -e "$git_dir/tm-exec-workspace" ] || exit 0
  # a linked worktree holds one owner's edits, so only the merge rule below
  # applies there: a failed merge restoring its saved index loses dirty edits
  # to any process holding index.lock (tm's own background reads stay
  # lock-free; a user's parallel git command can still hold it).
  linked=false
  [ "$git_dir" = "$common_dir" ] || linked=true
  if $linked; then
    case $sub in
      merge | pull) ;;
      *) exit 0 ;;
    esac
  fi
  # a clone that was never checked out has no index: its "changes" are every
  # file reading as deleted, and there is nothing on disk to lose. a build
  # script's `clone --no-checkout` then `checkout <sha>` (libghostty-vt-sys
  # under rust/target) was refused over 5901 of them.
  [ -f "$git_dir/index" ] || exit 0

  # a pathspec naming files is someone's own edit; a directory, glob, or magic
  # pathspec (`.`, `src/`, `*`, `:/`) sweeps up every session's edits under it.
  # a route file like `app/[id]/page.tsx` reads as a glob but names one file,
  # so glob characters count only when git matches more than one path.
  broad() {
    case $1 in
      :*) return 0 ;;
    esac
    [ -d "$1" ] && return 0
    case $1 in
      *[*?[]*) [ "$("$real_git" ls-files -- "$1" 2>/dev/null | wc -l)" -gt 1 ] ;;
      *) return 1 ;;
    esac
  }

  why=
  stashes=false
  case $sub in
    rebase | merge | pull)
      # a clean primary checkout does not establish exclusive ownership.
      # starting a rebase belongs in a linked worktree; continuation and
      # recovery actions remain available in an existing rebase.
      rebases=false
      case $sub in
        merge)
          for arg do
            case $arg in
              --) break ;;
              --abort | --quit | --continue) exit 0 ;;
            esac
          done
          ;;
        rebase)
          rebases=true
          for arg do
            case $arg in
              --continue | --abort | --skip | --quit | --edit-todo | --show-current-patch) rebases=false ;;
            esac
          done
          ;;
        pull)
          # git reads branch.<current>.rebase before pull.rebase.
          current=$("$real_git" symbolic-ref --short -q HEAD)
          key=branch.$current.rebase
          if ! mode=$("$real_git" config --get "$key" 2>/dev/null); then
            key=pull.rebase
            mode=$("$real_git" config --get "$key" 2>/dev/null)
          fi
          # git normalizes boolean spellings; merges and interactive stay raw.
          if boolean=$("$real_git" config --bool --get "$key" 2>/dev/null); then
            mode=$boolean
          fi
          case $mode in
            '' | false) ;;
            *) rebases=true ;;
          esac
          for arg do
            case $arg in
              --) break ;;
              --rebase=false | --no-rebase) rebases=false ;;
              --rebase | --rebase=* | -r) rebases=true ;;
            esac
          done
          ;;
      esac
      if $rebases; then
        $linked && exit 0
        top=$("$real_git" rev-parse --show-toplevel)
        printf 'Team Machine refused `git %s %s`: %s is a primary checkout other sessions share. To put your commits on the latest main and push them, run: tm run land\n' "$sub" "$*" "$top"
        return
      fi
      autostash=
      for arg do
        case $arg in
          --) break ;;
          --autostash) autostash=true ;;
          --no-autostash) autostash=false ;;
        esac
      done
      if [ -z "$autostash" ]; then
        # a pull rebases or merges by its own config, so either key counts
        case $sub in
          rebase) keys=rebase.autostash ;;
          merge) keys=merge.autostash ;;
          pull) keys='rebase.autostash merge.autostash' ;;
        esac
        for key in $keys; do
          [ "$("$real_git" config --bool --get "$key" 2>/dev/null)" = true ] && autostash=true
        done
      fi
      if [ "$autostash" = true ] && ! $linked; then
        why=autostash
        stashes=true
      elif [ "$sub" = merge ] || [ "$sub" = pull ]; then
        # a failed non-fast-forward merge can restore its saved index and
        # overwrite dirty edits. require the mode that never starts one.
        ff_only=false
        for arg do
          case $arg in
            --) break ;;
            --ff-only) ff_only=true ;;
            --ff | --no-ff) ff_only=false ;;
          esac
        done
        $ff_only || why='merge without --ff-only'
      else
        exit 0
      fi
      ;;
    stash)
      # list, show, pop, apply, drop and the rest leave the tree's edits in place
      case ${1:-push} in
        push | save | -*) why=stash stashes=true ;;
        *) exit 0 ;;
      esac
      ;;
    checkout | switch)
      current=$("$real_git" symbolic-ref --short -q HEAD)
      force=
      branch=
      restoring=
      target=
      extra=0
      paths=false
      takes_value=false
      for arg do
        if $takes_value; then
          takes_value=false
          branch="creating branch $arg"
          continue
        fi
        if $paths; then
          broad "$arg" && restoring=${restoring:-"restoring $arg"}
          continue
        fi
        case $arg in
          --) [ "$sub" = checkout ] && paths=true ;;
          -f | --force | --discard-changes | --detach) force=$arg ;;
          -b | -B | -c | -C | --orphan) takes_value=true ;;
          --*) ;;
          -?*)
            case $arg in *f*) force=-f ;; esac
            [ "$sub" = switch ] && case $arg in *d*) force=--detach ;; esac
            case $arg in *[bBcC]*) branch="creating a branch" ;; esac
            ;;
          *)
            if [ -z "$target" ]; then
              target=$arg
            else
              extra=$((extra + 1))
              broad "$arg" && restoring=${restoring:-"restoring $arg"}
            fi
            ;;
        esac
      done
      if [ "$sub" = checkout ] && { $paths || [ "$extra" -gt 0 ]; }; then
        # `checkout [<tree>] -- <paths>` rewrites only those paths (-f there
        # just skips unmerged entries), so only a broad pathspec is refused.
        why=$restoring
      elif [ -n "$force$branch" ]; then
        why=${force:-$branch}
      elif [ -n "$target" ] && [ "$target" != main ] && [ "$target" != "$current" ]; then
        # `checkout <file>` without `--` is a restore when it names no commit.
        if [ "$sub" = checkout ] && ! "$real_git" rev-parse -q --verify "$target^{commit}" >/dev/null 2>&1 && [ -e "$target" ]; then
          broad "$target" && why="restoring $target"
        else
          why="switching to $target"
        fi
      fi
      ;;
    reset)
      for arg do
        [ "$arg" = --hard ] && why=--hard
      done
      ;;
    restore)
      staged=false
      worktree=false
      takes_value=false
      for arg do
        if $takes_value; then
          takes_value=false
          continue
        fi
        case $arg in
          --) ;;
          -s | --source) takes_value=true ;;
          -S | --staged) staged=true ;;
          -W | --worktree) worktree=true ;;
          --*) ;;
          -*)
            case $arg in *S*) staged=true ;; esac
            case $arg in *W*) worktree=true ;; esac
            case $arg in *s) takes_value=true ;; esac
            ;;
          *) broad "$arg" && why=${why:-"restoring $arg"} ;;
        esac
      done
      # `--staged` alone only unstages; the working tree keeps its edits.
      $staged && ! $worktree && why=
      ;;
    clean)
      force=false
      for arg do
        case $arg in
          -f | --force) force=true ;;
          -n | --dry-run | -i | --interactive) exit 0 ;;
          -e | --exclude) ;;
          --*) ;;
          -*)
            case $arg in *[ni]*) exit 0 ;; esac
            case $arg in *f*) force=true ;; esac
            ;;
        esac
      done
      $force || exit 0
      # a runner's workspace belongs to its one job; refusing its clean makes actions/checkout re-clone every run.
      [ "${GITHUB_ACTIONS:-}" = true ] && exit 0
      # clean discards untracked files, so its dirt is exactly what it would delete.
      doomed=$("$real_git" clean --dry-run "$@" 2>/dev/null | sed 's/^Would remove //')
      [ -n "$doomed" ] || exit 0
      top=$("$real_git" rev-parse --show-toplevel)
      count=$(printf '%s\n' "$doomed" | wc -l | tr -d ' ')
      printf 'Team Machine refused `git clean %s`: %s is a shared primary checkout and this would delete %s untracked path(s) other sessions may own:\n' "$*" "$top" "$count"
      printf '%s\n' "$doomed" | head -5 | sed 's/^/  /'
      echo 'Delete your own files by name (rm <file>), or run the clean in your worktree (git -C <worktree> clean ...).'
      exit 0
      ;;
  esac
  [ -n "$why" ] || exit 0

  dirt=$("$real_git" status --porcelain --untracked-files=no 2>/dev/null)
  [ -n "$dirt" ] || exit 0
  top=$("$real_git" rev-parse --show-toplevel)
  count=$(printf '%s\n' "$dirt" | wc -l | tr -d ' ')
  if [ "$why" = 'merge without --ff-only' ]; then
    if $linked; then
      printf 'Team Machine refused `git %s %s`: worktree %s has %s uncommitted change(s); a failed merge can overwrite those edits while restoring its saved index:\n' "$sub" "$*" "$top" "$count"
      printf '%s\n' "$dirt" | head -5 | sed 's/^/  /'
      echo 'Commit the edits first (a branch commit is a save point), then merge; or use git merge --ff-only when the branch has not diverged.'
      return
    fi
    printf 'Team Machine refused `git %s %s`: %s is a shared primary checkout with %s uncommitted change(s); a failed merge can overwrite those edits while restoring its saved index:\n' "$sub" "$*" "$top" "$count"
    printf '%s\n' "$dirt" | head -5 | sed 's/^/  /'
    echo 'Sync with git fetch origin main && git merge --ff-only origin/main. If your commits diverged from main, run: tm run land'
    return
  fi
  if $stashes; then
    printf 'Team Machine refused `git %s %s` (%s): %s is a shared primary checkout with %s uncommitted change(s), and a stash takes them out of the tree; a reapply that fails leaves them in a stash entry their owners never see:\n' "$sub" "$*" "$why" "$top" "$count"
    printf '%s\n' "$dirt" | head -5 | sed 's/^/  /'
    echo 'Commit your own files by path, then sync with git merge --ff-only origin/main, which leaves unrelated edits alone.'
    echo 'To put your own commits on the latest main and push them, run: tm run land'
    return
  fi
  printf 'Team Machine refused `git %s %s` (%s): %s is a shared primary checkout with %s uncommitted change(s), and this would discard or overwrite them:\n' "$sub" "$*" "$why" "$top" "$count"
  printf '%s\n' "$dirt" | head -5 | sed 's/^/  /'
  echo 'Meant a worktree? Target it explicitly: git -C <worktree> ..., or `cd <dir> || exit` so a failed cd stops the chain.'
  echo 'Switching refs or resetting belongs in a worktree: tm git worktree add <name> --base <ref> (it hydrates, locks, and removes itself; a hand-made git worktree never gets swept).'
  echo 'Discarding your own edits: name the files (git restore -- <file>...).'
}
refusal=$(guard "$@")
status=$?
if [ -n "$refusal" ]; then
  printf '%s\n' "$refusal" >&2
  # a refusal the guard composed exits 0 from the subshell and becomes 1 here.
  # an inspection failure exits with git's status so that error is unchanged.
  if [ "$status" -ne 0 ]; then
    exit "$status"
  fi
  exit 1
fi
exec "$real_git" "$@"
