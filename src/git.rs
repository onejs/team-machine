//! Read-only git plumbing for M2 attribution.
//!
//! Every call is a plain `git -C <repo> …` invocation that only *reads* —
//! no checkout, reset, stash, or index mutation (design rule #5: Team Machine
//! never touches the user's worktree). The helpers here back
//! `tm git why <commit>` / `explain <path:line>`: resolve a commit's
//! diff, trailers, and timing, and blame a line back to the commit that
//! introduced it.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// Start a Git command that targets its explicit repository, not its caller's.
pub(crate) fn command() -> Command {
    tm_machine::git::command("git")
}

/// How long a checkout-shape read (toplevel, primary worktree, branch) stays
/// cached. Checkouts change rarely, a clone or a new worktree, which is the
/// same reasoning that already sets `PEER_INVENTORY_TTL` in `serve.rs`.
const CHECKOUT_TTL: Duration = Duration::from_secs(30);

/// How long a `HEAD` read stays cached. Every commit moves it, so turns and
/// attribution read it nearly fresh; but a burst of concurrent placements
/// must not each fork `rev-parse`, so the window still collapses those into
/// one read per repo. Readers already race a concurrent commit (head is read
/// separately from the file scan), so a seconds-wide window adds no new kind
/// of staleness.
const HEAD_TTL: Duration = Duration::from_secs(5);

/// How long one git metadata read may block. A healthy volume answers
/// rev-parse in milliseconds; a stalled one hangs forever (the studio-ext
/// getcwd stall stranded model-api launches behind `rev-parse
/// --show-toplevel`), so fail fast and let callers fall back.
const GIT_METADATA_TIMEOUT: Duration = Duration::from_secs(2);

/// `git worktree list` stats every linked worktree, so it grows with the
/// fleet and slows while another worktree operation holds the repository
/// busy (a failed `tm git worktree add` came from this read passing 2s). It
/// still needs a bound for the stalled-volume case, just a wider one.
const GIT_WORKTREE_LIST_TIMEOUT: Duration = Duration::from_secs(30);

// a cold root lookup walks full history before its identity can be cached.
const GIT_ROOT_COMMIT_TIMEOUT: Duration = Duration::from_secs(30);

fn metadata_timeout(args: &[&str]) -> Duration {
    match args {
        ["worktree", "list", ..] => GIT_WORKTREE_LIST_TIMEOUT,
        ["rev-list", "--max-parents=0", _, "--"] => GIT_ROOT_COMMIT_TIMEOUT,
        _ => GIT_METADATA_TIMEOUT,
    }
}

/// How often the bounded wait below polls the child.

#[derive(Debug)]
pub(crate) struct MetadataTimeout(String);

impl std::fmt::Display for MetadataTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MetadataTimeout {}

struct CachedRead {
    value: String,
    expires_at: Instant,
}

fn read_cache() -> &'static Mutex<HashMap<String, CachedRead>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedRead>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Memoize a git read that is stable for the life of a checkout.
///
/// `ProjectRecord::derive` caches a whole derived record for 2s keyed by cwd,
/// so each distinct working directory re-ran every underlying git read every
/// 2s. With one directory per live session that measured ~10 `git` processes a
/// second on this machine, all of them re-answering questions whose answers
/// cannot change. Caching here rather than at the caller keeps one path for
/// every consumer of these helpers, and lets several cwds inside one repo share
/// a single answer.
///
/// Only successful reads are cached. A path that is not a repository today can
/// become one (`git init`, a new worktree), and re-running one cheap read for
/// that case is worth more than the code to expire a negative entry.
fn cached_read(
    key: String,
    ttl: Duration,
    compute: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let now = Instant::now();
    if let Some(hit) = read_cache()
        .lock()
        .expect("git read cache")
        .get(&key)
        .filter(|entry| entry.expires_at > now)
        .map(|entry| entry.value.clone())
    {
        return Some(hit);
    }
    let value = compute()?;
    let mut cache = read_cache().lock().expect("git read cache");
    cache.retain(|_, entry| entry.expires_at > now);
    cache.insert(
        key,
        CachedRead {
            value: value.clone(),
            expires_at: Instant::now() + ttl,
        },
    );
    Some(value)
}

/// Run `git -C <repo> <args>`, returning trimmed stdout. Errors on a
/// non-zero exit with stderr attached.
fn git(repo: &Path, args: &[&str]) -> Result<String> {
    git_observed(repo, args, &mut |_| {})
}

fn git_observed(
    repo: &Path,
    args: &[&str],
    observe: &mut impl FnMut(&Result<std::process::Output>),
) -> Result<String> {
    let result = git_output(repo, args);
    observe(&result);
    let out = result?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Run `git -C <repo> <args>` bounded. Stdin is null so git never blocks
/// on input. Output goes to temp files, never pipes: a descendant that
/// inherits stdout/stderr then has nothing to hold open, so no reader can
/// outlive the call. git leads its own process group, and the group is ended
/// (the shared `end_owned_group` policy) both on a read past
/// [`GIT_METADATA_TIMEOUT`] and after a normal exit, so nothing git started
/// survives the call.
pub(crate) fn git_output(repo: &Path, args: &[&str]) -> Result<std::process::Output> {
    use std::io::{Read, Seek};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let mut stdout = tempfile::tempfile().context("capture git stdout")?;
    let mut stderr = tempfile::tempfile().context("capture git stderr")?;
    // t-mv9nldpn-1yqd0: reads through here must never take
    // index.lock: a plain status rewrites the index, failing a
    // concurrent rebase's picks. the flag precedes the subcommand;
    // the env covers git children.
    // a bounded read must not fetch a missing object from a promisor remote:
    // the fetch outlasts the deadline and reads as an unreadable checkout.
    let mut child = tm_machine::git::command("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .arg("-C")
        .arg(repo)
        .arg("--no-optional-locks")
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .process_group(0)
        .spawn()
        .with_context(|| format!("failed to spawn git {args:?}"))?;
    let timeout = metadata_timeout(args);
    let started = Instant::now();
    let status = match crate::process_exit::wait_child_until(&mut child, started + timeout) {
        Ok(Some(status)) => status,
        Ok(None) => {
            crate::session_resources::end_owned_group_within(&mut child, Duration::ZERO);
            return Err(MetadataTimeout(format!(
                "git {args:?} in {} timed out after {:?}",
                repo.display(),
                timeout
            ))
            .into());
        }
        Err(error) => {
            crate::session_resources::end_owned_group_within(&mut child, Duration::ZERO);
            return Err(error).with_context(|| format!("wait for git {args:?}"));
        }
    };
    // the leader exited; whatever it left running in the group goes too,
    // within what remains of the deadline.
    crate::session_resources::end_owned_group_within(
        &mut child,
        timeout.saturating_sub(started.elapsed()),
    );
    let mut output = std::process::Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    stdout.rewind()?;
    stderr.rewind()?;
    stdout.read_to_end(&mut output.stdout)?;
    stderr.read_to_end(&mut output.stderr)?;
    Ok(output)
}

/// The git toplevel directory containing `path`, or `None` if `path` is
/// not inside a work tree.
pub fn toplevel(path: &Path) -> Option<PathBuf> {
    toplevel_observed(path, &mut |_| {})
}

/// observe only reads actually attempted, retaining the usual cache behavior.
pub(crate) fn toplevel_observed(
    path: &Path,
    observe: &mut impl FnMut(&Result<std::process::Output>),
) -> Option<PathBuf> {
    cached_read(
        format!("toplevel\0{}", path.display()),
        CHECKOUT_TTL,
        || {
            git_observed(path, &["rev-parse", "--show-toplevel"], observe)
                .ok()
                .filter(|s| !s.is_empty())
        },
    )
    .map(PathBuf::from)
}

/// The primary checkout for a repository, even when `path` is inside a linked
/// worktree. Git lists the primary checkout first in porcelain worktree output.
/// A failed lookup reads as no primary; use [`try_primary_worktree`] to tell
/// the two apart.
pub fn primary_worktree(path: &Path) -> Option<PathBuf> {
    primary_worktree_observed(path, &mut |_| {})
}

/// observe only reads actually attempted, retaining the usual cache behavior.
pub(crate) fn primary_worktree_observed(
    path: &Path,
    observe: &mut impl FnMut(&Result<std::process::Output>),
) -> Option<PathBuf> {
    try_primary_worktree_observed(path, observe).ok().flatten()
}

/// `Ok(None)` means git answered without a primary; `Err` carries the
/// bounded read's failure (timeout, spawn error, non-zero exit). Only
/// answers are cached, never a failure.
pub fn try_primary_worktree(path: &Path) -> Result<Option<PathBuf>> {
    try_primary_worktree_observed(path, &mut |_| {})
}

pub(crate) fn try_primary_worktree_observed(
    path: &Path,
    observe: &mut impl FnMut(&Result<std::process::Output>),
) -> Result<Option<PathBuf>> {
    let mut failure = None;
    let primary = cached_read(format!("primary\0{}", path.display()), CHECKOUT_TTL, || {
        let marker = path.join(".git");
        // git verifies the checkout; a normal primary's own git
        // directory needs no scan of its linked worktrees.
        if marker.symlink_metadata().is_ok_and(|stat| stat.is_dir())
            && marker
                .join("commondir")
                .symlink_metadata()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            && let Some(root) = toplevel_observed(path, observe)
            && root == path
        {
            return Some(root.to_string_lossy().into_owned());
        }
        match git_observed(path, &["worktree", "list", "--porcelain"], observe) {
            Ok(listing) => listing
                .lines()
                .find_map(|line| line.strip_prefix("worktree "))
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            Err(error) => {
                failure = Some(error);
                None
            }
        }
    });
    match failure {
        Some(error) => Err(error),
        None => Ok(primary.map(PathBuf::from)),
    }
}

/// True if `rev` resolves to an existing commit object in `repo`. Used to
/// reject a hallucinated SHA before attributing anything to it.
pub fn commit_exists(repo: &Path, rev: &str) -> bool {
    git(repo, &["cat-file", "-e", &format!("{rev}^{{commit}}")]).is_ok()
}

/// The repo's **root commit** — the first commit reachable from `HEAD`
/// with no parents. Stable across directory renames, so it is the strongest
/// component of a [`crate::projects::ProjectRecord`] identity (the same idea
/// opencode keys instances on; see `plans/remote.md` §4b). `None` for a repo
/// with no commits yet. When history has multiple roots, the first line is
/// taken; a cached root is retained while it remains reachable from `HEAD`.
pub fn root_commit(repo: &Path) -> Option<String> {
    // retain identity across descendant commits, but not an unrelated checkout
    // in the same `.git`. persist the expensive history walk across restarts.
    let head = head(repo)?;
    let key = repo.to_string_lossy().into_owned();
    // device, inode and birth time of `<repo>/.git`: a stat, no git. absent
    // for a bare repo or a nested checkout, which are answered but not cached.
    let instance = std::fs::symlink_metadata(repo.join(".git"))
        .ok()
        .map(|metadata| {
            use std::os::unix::fs::MetadataExt;
            let birth = metadata
                .created()
                .ok()
                .and_then(|created| created.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |age| age.as_nanos() as u64);
            [metadata.dev(), metadata.ino(), birth]
        });
    let cached = root_commit_store()
        .lock()
        .expect("root commit store")
        .get(&key)
        .cloned();
    if let Some(mut entry) = cached
        && entry.valid_for(repo, instance, &head)
    {
        let root = entry.root.clone();
        entry.head = Some(head);
        root_commit_store()
            .lock()
            .expect("root commit store")
            .insert(key, entry);
        return Some(root);
    }
    let path = root_commit_file();
    let mut persisted = path
        .as_deref()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, RootCommitEntry>>(&bytes).ok())
        .unwrap_or_default();
    if let Some(mut entry) = persisted.get(&key).cloned()
        && entry.valid_for(repo, instance, &head)
    {
        let root = entry.root.clone();
        let upgrade = entry.head.is_none();
        entry.head = Some(head.clone());
        if upgrade && let Some(path) = path.as_deref() {
            persisted.insert(key.clone(), entry.clone());
            persist_root_commits(path, &persisted);
        }
        root_commit_store()
            .lock()
            .expect("root commit store")
            .insert(key, entry);
        return Some(root);
    }
    // trailing `--`: a file named HEAD in the worktree would otherwise make
    // the revision ambiguous and fail the lookup, silently rekeying the
    // project's identity (and orphaning every stored worktree id).
    let root = git(repo, &["rev-list", "--max-parents=0", &head, "--"])
        .ok()
        .and_then(|out| out.lines().next().map(str::to_string))
        .filter(|s| !s.is_empty())?;
    // no stat means no way to tell instances apart, and a shallow clone's
    // first root is its depth boundary, which unshallowing replaces with the
    // real root while HEAD stays put; answer either without caching.
    let shallow = git(repo, &["rev-parse", "--is-shallow-repository"])
        .map_or(true, |out| out.trim() != "false");
    let Some(instance) = instance.filter(|_| !shallow) else {
        return Some(root);
    };
    let entry = RootCommitEntry {
        root: root.clone(),
        instance,
        head: Some(head),
        full_history: true,
    };
    root_commit_store()
        .lock()
        .expect("root commit store")
        .insert(key.clone(), entry.clone());
    if let Some(path) = path {
        persisted.insert(key, entry);
        persist_root_commits(&path, &persisted);
    }
    Some(root)
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct RootCommitEntry {
    root: String,
    instance: [u64; 3],
    #[serde(default)]
    head: Option<String>,
    /// computed from a complete history; entries cached before this was
    /// checked may hold a shallow boundary and are recomputed once.
    #[serde(default)]
    full_history: bool,
}

impl RootCommitEntry {
    fn valid_for(&self, repo: &Path, instance: Option<[u64; 3]>, head: &str) -> bool {
        self.full_history
            && instance == Some(self.instance)
            && (self.head.as_deref() == Some(head)
                || self.head.as_deref().is_some_and(|previous| {
                    git(repo, &["merge-base", "--is-ancestor", previous, head]).is_ok()
                })
                || git(repo, &["merge-base", "--is-ancestor", &self.root, head]).is_ok())
    }
}

fn root_commit_store() -> &'static Mutex<HashMap<String, RootCommitEntry>> {
    static STORE: OnceLock<Mutex<HashMap<String, RootCommitEntry>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn persist_root_commits(path: &Path, entries: &HashMap<String, RootCommitEntry>) {
    if let Ok(bytes) = serde_json::to_vec(entries) {
        let _ = crate::paths::atomic_write_private(path, &bytes);
    }
}

fn root_commit_file() -> Option<PathBuf> {
    crate::paths::state_dir()
        .ok()
        .map(|dir| dir.join("cache").join("root-commits.json"))
}

pub(crate) fn porcelain_status_rows(raw: &str) -> impl Iterator<Item = (&str, &str, Option<&str>)> {
    let mut fields = raw.split_terminator('\0');
    std::iter::from_fn(move || {
        let field = fields.next()?;
        let code = field.get(..2)?;
        let path = field.get(3..)?;
        let source = if code.contains(['R', 'C']) {
            fields.next()
        } else {
            None
        };
        Some((code, path, source.filter(|_| code.contains('R'))))
    })
}

/// Fresh commit identity for callers performing Git operations.
pub(crate) fn head_fresh(repo: &Path) -> Option<String> {
    git(repo, &["rev-parse", "--verify", "HEAD^{commit}"])
        .ok()
        .filter(|s| !s.is_empty())
}

/// Cached inventory view of the current commit.
pub fn head(repo: &Path) -> Option<String> {
    cached_read(format!("head\0{}", repo.display()), HEAD_TTL, || {
        head_fresh(repo)
    })
}

/// Include a session's detached HEAD alongside the repository's branch refs.
pub(crate) fn detached_head(repo: &Path) -> Option<String> {
    let out = git_output(repo, &["symbolic-ref", "-q", "HEAD"]).ok()?;
    if out.status.code() != Some(1) {
        return None;
    }
    git(repo, &["rev-parse", "--verify", "HEAD"])
        .ok()
        .filter(|s| !s.is_empty())
}

/// The current branch name (`git rev-parse --abbrev-ref HEAD`). Returns
/// `None` outside a repo; returns `"HEAD"` in detached-HEAD state, which the
/// caller may map to `None`. Cached like the other checkout-shape reads: only
/// inventory display consumes it, never an action base.
pub fn branch(repo: &Path) -> Option<String> {
    cached_read(format!("branch\0{}", repo.display()), CHECKOUT_TTL, || {
        git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .filter(|s| !s.is_empty() && s != "HEAD")
    })
}

/// The `origin` remote's URL, or `None` outside a repo or with no origin.
/// Uncached beyond one [`with_origin_memo`] scope: model selection reads it to
/// decide what may see a repository's contents, so a stale answer would clear
/// the wrong repo.
pub fn origin_url(repo: &Path) -> Option<String> {
    let read = || {
        git(repo, &["remote", "get-url", "origin"])
            .ok()
            .filter(|url| !url.is_empty())
    };
    ORIGIN_MEMO.with_borrow_mut(|memo| match memo {
        Some(memo) => memo.entry(repo.to_path_buf()).or_insert_with(read).clone(),
        None => read(),
    })
}

thread_local! {
    static ORIGIN_MEMO: std::cell::RefCell<Option<HashMap<PathBuf, Option<String>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `f` with [`origin_url`] answered once per repository on this thread.
/// One build that selects a runner for every agent asks the same question
/// dozens of times; each answer is still read fresh when the build starts.
pub fn with_origin_memo<T>(f: impl FnOnce() -> T) -> T {
    // the outermost scope owns the memo and clears it even on unwind, so a
    // reused pool thread never answers from an earlier build.
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            ORIGIN_MEMO.with_borrow_mut(|memo| *memo = None);
        }
    }
    let nested = ORIGIN_MEMO.with_borrow_mut(|memo| {
        let nested = memo.is_some();
        memo.get_or_insert_with(HashMap::new);
        nested
    });
    let _clear = (!nested).then_some(Clear);
    f()
}

/// A commit's metadata and the files it touched.
#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub sha: String,
    pub subject: String,
    /// Committer time in epoch milliseconds.
    pub committer_time_ms: u64,
    /// Parsed commit-message trailers (`Key: value`).
    pub trailers: HashMap<String, String>,
    /// Repo-relative paths the commit changed.
    pub files: Vec<String>,
}

/// The hidden note's trailers for `rev`, without touching the message.
/// Attribution folds these in at lower precedence than the commit's own
/// trailers; the identity boundary reads the mapped counterpart's note the
/// same way so a rewrite keeps its session evidence.
pub(crate) fn commit_note_trailers(repo: &Path, rev: &str) -> HashMap<String, String> {
    let note_raw = git(repo, &["notes", "--ref=team-machine", "show", rev]).unwrap_or_default();
    parse_trailers(&note_raw)
}

/// Gather a commit's subject, committer time, trailers, and changed files.
pub fn commit_info(repo: &Path, rev: &str) -> Result<CommitInfo> {
    let meta = git(repo, &["show", "-s", "--format=%H%n%ct%n%s", rev])?;
    let mut lines = meta.lines();
    let sha = lines.next().unwrap_or_default().to_string();
    let committer_time_ms = lines
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
        .saturating_mul(1000);
    let subject = lines.next().unwrap_or_default().to_string();

    let trailers_raw =
        git(repo, &["show", "-s", "--format=%(trailers:only=true)", rev]).unwrap_or_default();
    let mut trailers = parse_trailers(&trailers_raw);

    // Team Machine may also record the session in a hidden git note
    // (refs/notes/team-machine) instead of / in addition to a message trailer —
    // it travels with the repo but isn't pulled down by a normal clone. Fold
    // any note trailers in so the same attribution path sees both carriers;
    // an explicit message trailer wins over the note.
    let note_raw = git(repo, &["notes", "--ref=team-machine", "show", rev]).unwrap_or_default();
    for (k, v) in parse_trailers(&note_raw) {
        trailers.entry(k).or_insert(v);
    }

    let numstat = git(repo, &["show", "--numstat", "--format=", rev]).unwrap_or_default();
    let files = parse_numstat_files(&numstat);

    Ok(CommitInfo {
        sha,
        subject,
        committer_time_ms,
        trailers,
        files,
    })
}

pub(crate) fn attributed_commit_infos(
    repo: &Path,
    detached_heads: impl IntoIterator<Item = String>,
    session_ids: &[&str],
    since_ms: u64,
) -> Result<Vec<CommitInfo>> {
    let mut args = vec![
        "log".to_string(),
        "--branches".to_string(),
        "--remotes".to_string(),
        "--no-patch".to_string(),
        "--no-notes".to_string(),
        "--fixed-strings".to_string(),
        format!("--since=@{}", since_ms / 1000),
        "--format=%x1e%H%x1f%ct%x1f%s%x1f%(trailers:only=true)%x1f%N".to_string(),
    ];
    // treeless clones can have the notes ref without its tree. git can still
    // read the commit messages without hydrating any promisor objects.
    if git_output(repo, &["cat-file", "-e", "refs/notes/team-machine^{tree}"])?
        .status
        .success()
    {
        args.push("--show-notes=team-machine".to_string());
    }
    args.extend(session_ids.iter().map(|id| format!("--grep={id}")));
    args.extend(detached_heads);
    args.push("--".to_string());
    let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    let out = git(repo, &refs)?;
    Ok(parse_commit_info_records(&out))
}

/// Blame a single line of `path` (1-based) back to the commit that last
/// touched it. Returns the commit sha, or `None` when the line is not yet
/// committed — `git blame` reports the all-zeros sha for a line changed in
/// the working tree, which has no commit to attribute.
pub fn blame_line(repo: &Path, path: &str, line: usize) -> Result<Option<String>> {
    let range = format!("{line},{line}");
    let out = git(repo, &["blame", "-L", &range, "--porcelain", "--", path])?;
    let sha = out
        .split_whitespace()
        .next()
        .context("git blame produced no output")?;
    if sha.chars().all(|c| c == '0') {
        return Ok(None);
    }
    Ok(Some(sha.to_string()))
}

/// Whether `path` has uncommitted changes (unstaged or staged) in `repo`'s
/// working tree. `git blame` maps a line number to the *working-tree* file,
/// so when this is true the blamed commit is for the line as it last stood in
/// HEAD, which may not be the line the caller currently sees — attribution
/// should say so rather than silently blame a pre-edit commit.
pub fn working_tree_dirty(repo: &Path, path: &str) -> Result<bool> {
    for args in [
        &["diff", "--quiet", "--", path][..],
        &["diff", "--cached", "--quiet", "--", path][..],
    ] {
        let output = git_output(repo, args)?;
        match output.status.code() {
            Some(0) => {}
            Some(1) => return Ok(true),
            _ => bail!(
                "git {args:?} failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
    }
    Ok(false)
}

/// Parse `Key: value` trailer lines into a map (last value wins).
fn parse_trailers(raw: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() && !v.is_empty() {
                out.insert(k.to_string(), v.to_string());
            }
        }
    }
    out
}

/// Parse the changed paths from `git show --numstat` output. Each line is
/// `<adds>\t<dels>\t<path>`; `-` marks a binary file.
fn parse_numstat_files(raw: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in raw.lines() {
        let mut cols = line.splitn(3, '\t');
        let _adds = cols.next();
        let _dels = cols.next();
        let Some(path) = cols.next() else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        // a rename renders as `old => new`; keep the new path.
        let path = path
            .rsplit_once(" => ")
            .map(|(_, new)| new.trim_end_matches('}'))
            .unwrap_or(path);
        files.push(path.to_string());
    }
    files
}

fn parse_commit_info_records(raw: &str) -> Vec<CommitInfo> {
    raw.split('\x1e')
        .filter_map(|record| {
            let mut fields = record.splitn(5, '\x1f');
            let sha = fields.next()?.trim();
            if sha.is_empty() {
                return None;
            }
            let committer_time_ms = fields
                .next()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(0)
                .saturating_mul(1000);
            let subject = fields.next()?.trim_end().to_string();
            let mut trailers = parse_trailers(fields.next()?);
            for (key, value) in parse_trailers(fields.next()?) {
                trailers.entry(key).or_insert(value);
            }
            Some(CommitInfo {
                sha: sha.to_string(),
                subject,
                committer_time_ms,
                trailers,
                files: Vec::new(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_read_caches_preserve_index_state_and_repository_identity() {
        {
            let raw = "Team-Machine-Session: ab123\nSigned-off-by: Someone <x@y.z>";
            let t = parse_trailers(raw);
            assert_eq!(
                t.get("Team-Machine-Session").map(String::as_str),
                Some("ab123")
            );
            assert_eq!(t.len(), 2);
        }

        // t-mv9nldpn-1yqd0: attribution reads run `git status`/`diff` in the
        // session's tree; a plain status rewrites the index (taking
        // index.lock) and fails a concurrent rebase's picks. reads through
        // this helper must report the edit while leaving the index untouched.
        {
            use std::os::unix::fs::MetadataExt;

            let dir = tempfile::tempdir().expect("tempdir");
            let repo = dir.path();
            let run = |args: &[&str]| {
                let ok = Command::new("git")
                    .arg("-C")
                    .arg(repo)
                    .args(args)
                    .output()
                    .expect("git")
                    .status
                    .success();
                assert!(ok, "git {args:?} failed");
            };
            run(&["init", "-q"]);
            crate::test_env::isolate_git_hooks(repo);
            run(&["config", "user.email", "t@t.test"]);
            run(&["config", "user.name", "T"]);
            run(&["config", "commit.gpgsign", "false"]);
            std::fs::write(repo.join("a.txt"), "line one\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", "seed"]);
            // a longer replacement stales the index stat info, so a plain
            // status would rewrite the index to record it.
            std::fs::write(repo.join("a.txt"), "line one\nline two\nmore\n").unwrap();
            let before = std::fs::metadata(repo.join(".git/index")).unwrap().ino();
            let out = git_output(repo, &["status", "--porcelain"]).expect("status");
            assert!(out.status.success());
            assert!(
                String::from_utf8_lossy(&out.stdout).contains("a.txt"),
                "status must still report the edit"
            );
            let after = std::fs::metadata(repo.join(".git/index")).unwrap().ino();
            assert_eq!(
                before, after,
                "a status read must not rewrite the index (t-mv9nldpn-1yqd0)"
            );
        }
    }

    /// The three cached reads share one map, so their keys must not collide:
    /// keyed on the path alone, `root_commit` would hand back whatever
    /// `toplevel` cached for the same path, i.e. a directory instead of a sha.
    /// Two separate repos must also stay distinct, since a project's identity
    /// is derived from its root commit.
    #[test]
    fn cached_reads_do_not_collide_across_keys_or_repos() {
        let make = |name: &str| {
            let dir = tempfile::tempdir().expect("tempdir");
            let repo = dir.path().to_path_buf();
            let run = |args: &[&str]| {
                let ok = Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .output()
                    .expect("git")
                    .status
                    .success();
                assert!(ok, "git {args:?} failed");
            };
            run(&["init", "-q"]);
            run(&["config", "user.email", "t@t.test"]);
            run(&["config", "user.name", "T"]);
            run(&["config", "commit.gpgsign", "false"]);
            std::fs::write(repo.join("a.txt"), name).unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", name]);
            (dir, repo)
        };

        let (_d1, repo1) = make("one");
        let (_d2, repo2) = make("two");

        let root1 = root_commit(&repo1).expect("root commit for repo1");
        let root2 = root_commit(&repo2).expect("root commit for repo2");
        let top1 = toplevel(&repo1).expect("toplevel for repo1");

        // a sha, never a path — this is what a key collision would produce
        assert_eq!(root1.len(), 40, "root commit should be a sha, got {root1}");
        assert!(
            !root1.contains('/'),
            "root commit looks like a path: {root1}"
        );
        assert_ne!(root1, top1.to_string_lossy(), "toplevel leaked into root");
        assert_ne!(root1, root2, "two repos must not share a root commit");

        // second read comes from cache and must agree with the first
        assert_eq!(root_commit(&repo1).as_deref(), Some(root1.as_str()));
        assert_eq!(toplevel(&repo1), Some(top1));
        assert_eq!(root_commit(&repo2).as_deref(), Some(root2.as_str()));
    }

    /// a worktree file named HEAD must not break root-commit resolution: the
    /// revision would otherwise read as ambiguous, the lookup fails, and the
    /// project's identity silently rekeys (orphaning stored worktree ids).
    #[test]
    fn root_commit_survives_a_file_named_head() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        let run = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .expect("git")
                .status
                .success();
            assert!(ok, "git {args:?} failed");
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@t.test"]);
        run(&["config", "user.name", "T"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "seed\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "seed"]);
        // a botched redirect away: the lookup runs once, uncached, against
        // the collision and must still resolve to the real root.
        std::fs::write(repo.join("HEAD"), "stray redirect output\n").unwrap();
        let root = root_commit(repo).expect("root commit despite HEAD file");
        assert_eq!(root.len(), 40, "root commit should be a sha, got {root}");
        let bare = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-list", "--max-parents=0", "HEAD", "--"])
            .output()
            .expect("git");
        assert_eq!(String::from_utf8_lossy(&bare.stdout).trim(), root.as_str());
    }
}
