//! Preserve uncommitted work without touching the real Git index or worktree.
//!
//! Auto-reap and native handoff share this one implementation. Failures are a
//! first-class result: callers must surface or stop on [`PreserveOutcome::Error`]
//! instead of quietly treating failed preservation as a clean tree.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreserveOutcome {
    Clean,
    Preserved {
        refname: String,
        commit: String,
        files: usize,
        bytes: u64,
    },
    Error {
        error: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrimaryPathPreservation {
    pub path: String,
    pub working_blob: String,
    pub working_sha256: String,
    pub index_entry: String,
    pub index_blob: String,
    pub head_blob: String,
    pub authors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrimaryReconcileManifest {
    pub head: String,
    pub archive_ref: String,
    pub archive_commit: String,
    pub caller_session: String,
    pub reason: String,
    pub timestamp_utc: String,
    pub paths: Vec<PrimaryPathPreservation>,
    pub outgoing_commits: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum PrimaryReconcileOutcome {
    Reconciled(PrimaryReconcileManifest),
    Rejected {
        reason: String,
    },
    RaceDetected {
        path: String,
        expected_sha256: String,
        actual_sha256: String,
    },
    Error {
        error: String,
    },
}

fn prune_orphaned_temp_indexes(temp_dir: &Path) {
    static LAST_SWEEP_SECS: AtomicU64 = AtomicU64::new(0);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let prev = LAST_SWEEP_SECS.load(Ordering::Relaxed);
    if now_secs.saturating_sub(prev) < 600
        || LAST_SWEEP_SECS
            .compare_exchange(prev, now_secs, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let Ok(entries) = std::fs::read_dir(temp_dir) else {
        return;
    };
    let stale_cutoff =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(600));
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix("team-machine-") else {
            continue;
        };
        let mut parts = rest.rsplitn(3, '-');
        let (Some(seq), Some(pid_str), Some(mid)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if (!mid.ends_with("-index") && mid != "index") || seq.parse::<u64>().is_err() {
            continue;
        }
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid <= 1 || pid == std::process::id() {
            continue;
        }
        if let Some(cutoff) = stale_cutoff
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|mtime| mtime > cutoff)
        {
            continue;
        }
        if !crate::governor::pid_alive(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub(crate) struct TemporaryGitIndex {
    path: PathBuf,
}

impl TemporaryGitIndex {
    pub(crate) fn create(purpose: &str) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let temp_dir = std::env::temp_dir();
        prune_orphaned_temp_indexes(&temp_dir);
        for _ in 0..100 {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = temp_dir.join(format!(
                "team-machine-{purpose}-index-{}-{sequence}",
                std::process::id()
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).context("create temporary Git index directory");
                }
            }
        }
        bail!("could not allocate a unique temporary Git index directory")
    }

    pub(crate) fn index_path(&self) -> PathBuf {
        self.path.join("index")
    }
}

impl Drop for TemporaryGitIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Snapshot a dirty worktree under `refs/recovery/<session_id>` using a
/// temporary index. When `reuse_existing_when_clean` is true, a clean tree
/// returns a prior recovery ref rather than hiding it from native handoff.
pub fn preserve_worktree(
    cwd: &str,
    session_id: &str,
    reason: &str,
    reuse_existing_when_clean: bool,
) -> PreserveOutcome {
    preserve(cwd, session_id, reason, reuse_existing_when_clean, true)
}

// retirement retains nontracked files in the whole-tree archive, outside git.
pub(crate) fn preserve_tracked_worktree(
    cwd: &str,
    session_id: &str,
    reason: &str,
) -> PreserveOutcome {
    preserve(cwd, session_id, reason, false, false)
}

fn preserve(
    cwd: &str,
    session_id: &str,
    reason: &str,
    reuse_existing_when_clean: bool,
    include_untracked: bool,
) -> PreserveOutcome {
    match preserve_worktree_inner(
        cwd,
        session_id,
        reason,
        reuse_existing_when_clean,
        include_untracked,
    ) {
        Ok(outcome) => outcome,
        Err(error) => PreserveOutcome::Error {
            error: format!("{error:#}"),
        },
    }
}

pub fn existing_ref(cwd: &str, session_id: &str) -> Result<Option<(String, String)>> {
    if cwd.is_empty() {
        return Ok(None);
    }
    let cwd = Path::new(cwd);
    if !cwd.exists() {
        bail!("recovery cwd does not exist: {}", cwd.display());
    }
    if !cwd.ancestors().any(|path| path.join(".git").exists()) {
        return Ok(None);
    }
    let refname = format!("refs/recovery/{session_id}");
    let output = git_output(cwd, &["rev-parse", "--verify", "--quiet", &refname], None)?;
    if output.status.success() {
        let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if commit.is_empty() {
            bail!("git resolved {refname} to an empty commit id");
        }
        return Ok(Some((refname, commit)));
    }
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        return Ok(None);
    }
    bail!(
        "git rev-parse {refname} failed in {}: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

fn preserve_worktree_inner(
    cwd: &str,
    session_id: &str,
    reason: &str,
    reuse_existing_when_clean: bool,
    include_untracked: bool,
) -> Result<PreserveOutcome> {
    if cwd.is_empty() {
        return Ok(PreserveOutcome::Clean);
    }
    let cwd = Path::new(cwd);
    let repo = git_output(cwd, &["rev-parse", "--show-toplevel"], None)?;
    if !repo.status.success() {
        let stderr = String::from_utf8_lossy(&repo.stderr);
        if stderr.contains("not a git repository") {
            return Ok(PreserveOutcome::Clean);
        }
        bail!("inspect Git worktree {}: {}", cwd.display(), stderr.trim());
    }

    let status = git_checked(
        cwd,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            if include_untracked {
                "--untracked-files=all"
            } else {
                "--untracked-files=no"
            },
        ],
        None,
    )?;
    if status.stdout.is_empty() {
        if reuse_existing_when_clean
            && let Some((refname, commit)) =
                existing_ref(cwd.to_string_lossy().as_ref(), session_id)?
        {
            return Ok(PreserveOutcome::Preserved {
                refname,
                commit,
                files: 0,
                bytes: 0,
            });
        }
        return Ok(PreserveOutcome::Clean);
    }

    let head = git_output(cwd, &["rev-parse", "HEAD"], None)?;
    if !head.status.success() {
        bail!(
            "dirty Git worktree {} has no HEAD; refusing to silently skip recovery: {}",
            cwd.display(),
            String::from_utf8_lossy(&head.stderr).trim()
        );
    }
    let temp = TemporaryGitIndex::create("recovery")?;
    let index_path = temp.index_path();
    initialize_capture_index(cwd, &index_path)?;
    git_checked(
        cwd,
        &["add", if include_untracked { "-A" } else { "-u" }],
        Some(&index_path),
    )?;
    let tree = git_checked(cwd, &["write-tree"], Some(&index_path))?;
    let tree = String::from_utf8_lossy(&tree.stdout).trim().to_string();
    if tree.is_empty() {
        bail!("temporary recovery index produced an empty tree id");
    }
    let message = format!("recovery: {session_id} ({reason})");
    let commit = git_checked(
        cwd,
        &["commit-tree", &tree, "-p", "HEAD", "-m", &message],
        None,
    )?;
    let commit = String::from_utf8_lossy(&commit.stdout).trim().to_string();
    if commit.is_empty() {
        bail!("git commit-tree produced an empty commit id");
    }
    let refname = format!("refs/recovery/{session_id}");
    git_checked(cwd, &["update-ref", &refname, &commit], None)?;
    let (files, bytes) = dirty_extent(cwd, &status.stdout);
    Ok(PreserveOutcome::Preserved {
        refname,
        commit,
        files,
        bytes,
    })
}

pub(crate) fn initialize_capture_index(cwd: &Path, index_path: &Path) -> Result<()> {
    // start from the real index in both modes. it keeps staged additions absent
    // from head, and its cached stat data lets `add` skip unchanged files: a
    // `read-tree HEAD` index has none, so `add -A` rehashed every tracked file,
    // minutes per capture on a busy external volume.
    let output = git_checked(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        None,
    )?;
    let source = String::from_utf8(output.stdout)?;
    // git reads a missing index file as an empty index (a tree whose metadata
    // was recreated has none); seed from HEAD when present so `add -u` keeps
    // tracked files instead of writing an empty tree.
    if Path::new(source.trim()).exists() {
        std::fs::copy(source.trim(), index_path).context("copy capture index")?;
    } else {
        let _ = git_output(cwd, &["read-tree", "HEAD"], Some(index_path));
    }
    Ok(())
}

pub(crate) fn git_output(cwd: &Path, args: &[&str], index: Option<&Path>) -> Result<Output> {
    let mut command = Command::new("git");
    // t-mv9nldpn-1yqd0: reads through here (preserve `status` included)
    // must never take index.lock: a plain status rewrites the index,
    // failing a concurrent rebase's picks. the flag precedes the
    // subcommand; the env covers git children. index writes here use
    // a temp GIT_INDEX_FILE and keep their required locks.
    command.env("GIT_OPTIONAL_LOCKS", "0");
    command
        .arg("-C")
        .arg(cwd)
        .arg("--no-optional-locks")
        .args(args);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    command
        .output()
        .with_context(|| format!("spawn git {args:?} in {}", cwd.display()))
}

pub(crate) fn git_checked(cwd: &Path, args: &[&str], index: Option<&Path>) -> Result<Output> {
    let output = git_output(cwd, args, index)?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

fn dirty_extent(cwd: &Path, status: &[u8]) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut fields = status
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    while let Some(field) = fields.next() {
        if field.len() < 4 {
            continue;
        }
        files = files.saturating_add(1);
        let mut path = PathBuf::from(String::from_utf8_lossy(&field[3..]).into_owned());
        if matches!(field[0], b'R' | b'C')
            && let Some(destination) = fields.next()
        {
            path = PathBuf::from(String::from_utf8_lossy(destination).into_owned());
        }
        bytes = bytes.saturating_add(
            std::fs::metadata(cwd.join(path))
                .map(|metadata| metadata.len())
                .unwrap_or(0),
        );
    }
    (files, bytes)
}

fn is_author_live(author: &str) -> bool {
    if author.is_empty() {
        return false;
    }
    if author == "human" || author == "user" || author.starts_with("live-") {
        return true;
    }
    if let Ok(record) = crate::session::load_record(author)
        && crate::session::is_record_live(&record)
    {
        return true;
    }
    false
}

/// Reconcile primary checkout variants under supported archive-first policy.
/// Positively preserves exact historical working bytes, index state, outgoing commits
/// and author provenance into a durable recovery ref and manifest before modifying the checkout.
/// Verifies no pre-mutation race occurred before restoring to HEAD.
/// Prunes dirty-owners receipts only after postcondition confirms files are cleanly at HEAD.
pub fn reconcile_primary_variants(
    repo_root: &Path,
    paths: &[String],
    caller_session: &str,
    reason: &str,
    explicit_archive_ref: Option<&str>,
) -> PrimaryReconcileOutcome {
    match reconcile_primary_variants_inner(
        repo_root,
        paths,
        caller_session,
        reason,
        explicit_archive_ref,
    ) {
        Ok(outcome) => outcome,
        Err(err) => PrimaryReconcileOutcome::Error {
            error: format!("{err:#}"),
        },
    }
}

// git stores the link target itself, including non-UTF-8 bytes, with mode 120000.
// lstat also distinguishes a dangling link from a missing working path.
fn read_working_variant(path: &Path) -> Result<Option<(Vec<u8>, &'static str)>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect working path"),
    };
    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(path)?;
        return Ok(Some((
            target.as_os_str().as_encoded_bytes().to_vec(),
            "120000",
        )));
    }
    if !metadata.is_file() {
        bail!(
            "working path is not a regular file or symlink: {}",
            path.display()
        );
    }
    use std::os::unix::fs::PermissionsExt;
    // git records only the owner-execute bit in its regular-file mode.
    let mode = if metadata.permissions().mode() & 0o100 != 0 {
        "100755"
    } else {
        "100644"
    };
    Ok(Some((std::fs::read(path)?, mode)))
}

fn write_working_blob(repo: &Path, bytes: &[u8]) -> Result<String> {
    use std::io::Write;
    use std::process::Stdio;

    // hash the same captured bytes as the race digest, without reopening the path.
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn git hash-object")?;
    let written = child.stdin.take().unwrap().write_all(bytes);
    let output = child.wait_with_output()?;
    written.context("write captured working bytes to git hash-object")?;
    if !output.status.success() {
        bail!(
            "hash working blob: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn archive_entry(repo: &Path, commit: &str, path: &str) -> Result<(String, String)> {
    let output = git_checked(repo, &["ls-tree", "-z", commit, "--", path], None)?;
    let entry = String::from_utf8_lossy(&output.stdout);
    let mut fields = entry.split_whitespace();
    let mode = fields.next().unwrap_or_default().to_string();
    let blob = fields.nth(1).unwrap_or_default().to_string();
    Ok((mode, blob))
}

fn reconcile_primary_variants_inner(
    repo_root: &Path,
    target_paths: &[String],
    caller_session: &str,
    reason: &str,
    explicit_archive_ref: Option<&str>,
) -> Result<PrimaryReconcileOutcome> {
    if !repo_root.exists() {
        bail!("repository root does not exist: {}", repo_root.display());
    }
    let toplevel_out = git_output(repo_root, &["rev-parse", "--show-toplevel"], None)?;
    if !toplevel_out.status.success() {
        bail!(
            "path is not a git repository: {}: {}",
            repo_root.display(),
            String::from_utf8_lossy(&toplevel_out.stderr).trim()
        );
    }
    let resolved_root = PathBuf::from(String::from_utf8_lossy(&toplevel_out.stdout).trim());

    // 1. Resolve HEAD
    let head_out = git_output(&resolved_root, &["rev-parse", "HEAD"], None)?;
    if !head_out.status.success() {
        bail!(
            "repository {} has no valid HEAD: {}",
            resolved_root.display(),
            String::from_utf8_lossy(&head_out.stderr).trim()
        );
    }
    let head_commit = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    // 2. Discover or normalize target paths
    let paths_to_process: Vec<String> = if target_paths.is_empty() {
        let status = git_checked(
            &resolved_root,
            &["status", "--porcelain=v1", "-z", "--untracked-files=no"],
            None,
        )?;
        let mut list = Vec::new();
        let mut fields = status
            .stdout
            .split(|byte| *byte == 0)
            .filter(|field| !field.is_empty());
        while let Some(field) = fields.next() {
            if field.len() < 4 {
                continue;
            }
            let mut p = String::from_utf8_lossy(&field[3..]).into_owned();
            if matches!(field[0], b'R' | b'C')
                && let Some(dest) = fields.next()
            {
                p = String::from_utf8_lossy(dest).into_owned();
            }
            list.push(p);
        }
        list
    } else {
        target_paths
            .iter()
            .map(|p| {
                let trimmed = p.trim().trim_start_matches("./");
                if let Ok(rel) = Path::new(trimmed).strip_prefix(&resolved_root) {
                    rel.to_string_lossy().to_string()
                } else {
                    trimmed.to_string()
                }
            })
            .collect()
    };

    if paths_to_process.is_empty() {
        return Ok(PrimaryReconcileOutcome::Rejected {
            reason: "no dirty or specified paths to reconcile".to_string(),
        });
    }

    // 3. Check author provenance and liveness guard
    let dirty_owners = tm_policy::load_dirty_owners(&resolved_root);
    for rel_path in &paths_to_process {
        let authors = dirty_owners.get(rel_path).cloned().unwrap_or_default();
        for author in &authors {
            if author != caller_session && is_author_live(author) {
                return Ok(PrimaryReconcileOutcome::Rejected {
                    reason: format!(
                        "path `{rel_path}` is authored by live/held session `{author}`; foreign restore blocked"
                    ),
                });
            }
        }
    }

    // 4. Capture positive preservation info for each path
    let mut path_preservations = Vec::new();
    let mut working_modes = Vec::new();
    let mut head_modes = Vec::new();
    for rel_path in &paths_to_process {
        let abs_path = resolved_root.join(rel_path);
        let variant = read_working_variant(&abs_path)
            .with_context(|| format!("read working variant of {rel_path}"))?;
        let (working_sha256, working_blob, working_mode) = if let Some((bytes, mode)) = variant {
            let sha = crate::crypto::sha256_hex(&bytes);
            let blob = write_working_blob(&resolved_root, &bytes)?;
            (sha, blob, mode)
        } else {
            (String::new(), String::new(), "")
        };
        working_modes.push(working_mode);

        // Read index entry
        let ls_files = git_output(&resolved_root, &["ls-files", "-s", "--", rel_path], None)?;
        let index_entry = String::from_utf8_lossy(&ls_files.stdout).trim().to_string();
        let index_blob = if let Some(first_line) = index_entry.lines().next() {
            first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        };

        // read the HEAD identity without following a symlink's target.
        let (head_mode, head_blob) = archive_entry(&resolved_root, "HEAD", rel_path)?;
        head_modes.push(head_mode);

        if working_blob.is_empty() && index_blob.is_empty() && head_blob.is_empty() {
            bail!("path `{rel_path}` does not exist in working tree, index, or HEAD");
        }

        let authors = dirty_owners.get(rel_path).cloned().unwrap_or_default();

        path_preservations.push(PrimaryPathPreservation {
            path: rel_path.clone(),
            working_blob,
            working_sha256,
            index_entry,
            index_blob,
            head_blob,
            authors,
        });
    }

    // 5. Inspect outgoing commits
    let mut outgoing_commits = Vec::new();
    let upstream_check = git_output(&resolved_root, &["rev-parse", "--verify", "@{u}"], None)
        .or_else(|_| {
            git_output(
                &resolved_root,
                &["rev-parse", "--verify", "origin/main"],
                None,
            )
        });
    if let Ok(up) = upstream_check
        && up.status.success()
    {
        let upstream_ref = String::from_utf8_lossy(&up.stdout).trim().to_string();
        if let Ok(rev_list) = git_output(
            &resolved_root,
            &["rev-list", &format!("{upstream_ref}..HEAD")],
            None,
        ) && rev_list.status.success()
        {
            for line in String::from_utf8_lossy(&rev_list.stdout).lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    outgoing_commits.push(trimmed.to_string());
                }
            }
        }
    }
    if outgoing_commits.is_empty()
        && let Ok(rev_list) = git_output(&resolved_root, &["rev-list", "-n", "10", "HEAD"], None)
        && rev_list.status.success()
    {
        for line in String::from_utf8_lossy(&rev_list.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                outgoing_commits.push(trimmed.to_string());
            }
        }
    }

    // a staged entry distinct from both the working and HEAD identities is otherwise
    // referenced only by the index, which the reset below discards. the
    // generated archive commit takes a staged-tree commit as a second parent so
    // the blob stays reachable; a caller-supplied archive cannot carry it.
    let staged: Vec<&PrimaryPathPreservation> = path_preservations
        .iter()
        .enumerate()
        .filter(|(i, pres)| {
            let index_mode = pres
                .index_entry
                .split_whitespace()
                .next()
                .unwrap_or_default();
            !pres.index_blob.is_empty()
                && (pres.index_blob != pres.head_blob || index_mode != head_modes[*i])
                && (pres.index_blob != pres.working_blob || index_mode != working_modes[*i])
        })
        .map(|(_, pres)| pres)
        .collect();
    if explicit_archive_ref.is_some()
        && let Some(pres) = staged.first()
    {
        return Ok(PrimaryReconcileOutcome::Rejected {
            reason: format!(
                "`{}` has staged bytes `{}` distinct from the working tree and HEAD; an explicit archive ref cannot preserve them",
                pres.path, pres.index_blob
            ),
        });
    }

    // 6. Ensure archive ref & commit exist and positively contain the exact working variants
    let (archive_ref, archive_commit) = if let Some(explicit_ref) = explicit_archive_ref {
        let rev = git_output(
            &resolved_root,
            &["rev-parse", "--verify", explicit_ref],
            None,
        )?;
        if !rev.status.success() {
            return Ok(PrimaryReconcileOutcome::Rejected {
                reason: format!("explicit archive ref `{explicit_ref}` not found in repository"),
            });
        }
        let commit = String::from_utf8_lossy(&rev.stdout).trim().to_string();
        for (pres, mode) in path_preservations.iter().zip(&working_modes) {
            if !pres.working_blob.is_empty() {
                let (archive_mode, blob) = archive_entry(&resolved_root, &commit, &pres.path)?;
                if blob != pres.working_blob || archive_mode != *mode {
                    return Ok(PrimaryReconcileOutcome::Rejected {
                        reason: format!(
                            "explicit archive commit `{commit}` entry `{archive_mode} {blob}` for `{}` does not match working entry `{mode} {}`",
                            pres.path, pres.working_blob
                        ),
                    });
                }
            }
        }
        (explicit_ref.to_string(), commit)
    } else {
        let temp = TemporaryGitIndex::create("primary-reconcile")?;
        let index_path = temp.index_path();
        git_checked(&resolved_root, &["read-tree", "HEAD"], Some(&index_path))?;
        for (pres, mode) in path_preservations.iter().zip(&working_modes) {
            if pres.working_blob.is_empty() {
                let _ = git_output(
                    &resolved_root,
                    &["update-index", "--remove", "--", &pres.path],
                    Some(&index_path),
                );
            } else {
                git_checked(
                    &resolved_root,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("{mode},{},{}", pres.working_blob, pres.path),
                    ],
                    Some(&index_path),
                )?;
            }
        }
        let tree = git_checked(&resolved_root, &["write-tree"], Some(&index_path))?;
        let tree = String::from_utf8_lossy(&tree.stdout).trim().to_string();
        let timestamp_sec = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let message = format!(
            "primary-preservation: {caller_session} ({reason})\n\nPreserved paths:\n{}",
            paths_to_process
                .iter()
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let mut args = vec!["commit-tree", &tree, "-p", "HEAD"];
        let staged_commit = if staged.is_empty() {
            None
        } else {
            let staged_index = TemporaryGitIndex::create("primary-reconcile-staged")?;
            let staged_index_path = staged_index.index_path();
            git_checked(
                &resolved_root,
                &["read-tree", "HEAD"],
                Some(&staged_index_path),
            )?;
            for pres in &staged {
                let Some(mode) = pres.index_entry.split_whitespace().next() else {
                    bail!("staged path `{}` has no recorded index mode", pres.path);
                };
                git_checked(
                    &resolved_root,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("{mode},{},{}", pres.index_blob, pres.path),
                    ],
                    Some(&staged_index_path),
                )?;
            }
            let staged_tree =
                git_checked(&resolved_root, &["write-tree"], Some(&staged_index_path))?;
            let staged_tree = String::from_utf8_lossy(&staged_tree.stdout)
                .trim()
                .to_string();
            let staged_message =
                format!("primary-preservation staged: {caller_session} ({reason})");
            let out = git_checked(
                &resolved_root,
                &[
                    "commit-tree",
                    &staged_tree,
                    "-p",
                    "HEAD",
                    "-m",
                    &staged_message,
                ],
                None,
            )?;
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        if let Some(staged_commit) = &staged_commit {
            args.extend(["-p", staged_commit]);
        }
        args.extend(["-m", &message]);
        let commit = git_checked(&resolved_root, &args, None)?;
        let commit = String::from_utf8_lossy(&commit.stdout).trim().to_string();
        let refname = format!("refs/team-machine/preservation/{caller_session}-{timestamp_sec}");
        git_checked(&resolved_root, &["update-ref", &refname, &commit], None)?;
        for (pres, mode) in path_preservations.iter().zip(&working_modes) {
            if !pres.working_blob.is_empty() {
                let (archive_mode, blob) = archive_entry(&resolved_root, &commit, &pres.path)?;
                if blob != pres.working_blob || archive_mode != *mode {
                    bail!(
                        "preservation verification failed: `{}` archive entry `{archive_mode} {blob}` != `{mode} {}`",
                        pres.path,
                        pres.working_blob
                    );
                }
            }
        }
        (refname, commit)
    };

    // 7. PRE-MUTATION RACE CHECK
    for (pres, mode) in path_preservations.iter().zip(&working_modes) {
        let abs_path = resolved_root.join(&pres.path);
        let (current_sha256, current_mode) =
            if let Some((bytes, mode)) = read_working_variant(&abs_path)? {
                (crate::crypto::sha256_hex(&bytes), mode)
            } else {
                (String::new(), "")
            };
        if current_sha256 != pres.working_sha256 {
            return Ok(PrimaryReconcileOutcome::RaceDetected {
                path: pres.path.clone(),
                expected_sha256: pres.working_sha256.clone(),
                actual_sha256: current_sha256,
            });
        }
        if current_mode != *mode {
            // keep content-digest fields as hashes when only the Git mode changed.
            return Ok(PrimaryReconcileOutcome::Rejected {
                reason: format!(
                    "pre-mutation race detected on `{}`: expected mode `{mode}`, actual `{current_mode}`; originals kept untouched",
                    pres.path
                ),
            });
        }
        let ls_files = git_output(&resolved_root, &["ls-files", "-s", "--", &pres.path], None)?;
        let current_index_entry = String::from_utf8_lossy(&ls_files.stdout).trim().to_string();
        if current_index_entry != pres.index_entry {
            return Ok(PrimaryReconcileOutcome::RaceDetected {
                path: pres.path.clone(),
                expected_sha256: pres.index_entry.clone(),
                actual_sha256: current_index_entry,
            });
        }
    }

    // 8. RECONCILE CHECKOUT: Restore to HEAD
    for pres in &path_preservations {
        let abs_path = resolved_root.join(&pres.path);
        if pres.head_blob.is_empty() {
            let _ = git_output(&resolved_root, &["reset", "HEAD", "--", &pres.path], None);
            match std::fs::remove_file(&abs_path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("remove reconciled working path"),
            }
        } else {
            let _ = git_output(&resolved_root, &["reset", "HEAD", "--", &pres.path], None);
            git_checked(
                &resolved_root,
                &["checkout", "HEAD", "--", &pres.path],
                None,
            )?;
        }
    }

    // Verify postconditions: diff against HEAD must be clean
    for pres in &path_preservations {
        let diff_worktree = git_output(
            &resolved_root,
            &["diff", "--quiet", "HEAD", "--", &pres.path],
            None,
        )?;
        if !diff_worktree.status.success() {
            bail!(
                "reconcile postcondition failed: `{}` still has working tree diff against HEAD",
                pres.path
            );
        }
        let diff_cached = git_output(
            &resolved_root,
            &["diff", "--cached", "--quiet", "HEAD", "--", &pres.path],
            None,
        )?;
        if !diff_cached.status.success() {
            bail!(
                "reconcile postcondition failed: `{}` still has staged diff against HEAD",
                pres.path
            );
        }
    }

    // 9. Prune clean dirty ownership receipts
    for pres in &path_preservations {
        let _ = tm_policy::clear_dirty_owner(&resolved_root, &pres.path, None);
    }

    // 10. Persist reconcile receipt manifest
    let now_iso = chrono::Utc::now().to_rfc3339();
    let manifest = PrimaryReconcileManifest {
        head: head_commit,
        archive_ref: archive_ref.clone(),
        archive_commit: archive_commit.clone(),
        caller_session: caller_session.to_string(),
        reason: reason.to_string(),
        timestamp_utc: now_iso,
        paths: path_preservations,
        outgoing_commits,
    };

    let receipts_dir = resolved_root
        .join(".git")
        .join("team-machine")
        .join("reconcile-receipts");
    if let Ok(()) = std::fs::create_dir_all(&receipts_dir) {
        let receipt_slug = archive_ref.replace('/', "-");
        let receipt_path = receipts_dir.join(format!("{receipt_slug}.json"));
        if let Ok(bytes) = serde_json::to_vec_pretty(&manifest) {
            let _ = std::fs::write(receipt_path, bytes);
        }
    }

    Ok(PrimaryReconcileOutcome::Reconciled(manifest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(path: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .status()
                .unwrap()
                .success(),
            "git {args:?}"
        );
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        crate::test_env::isolate_git_hooks(dir.path());
        git(
            dir.path(),
            &["config", "user.email", "recovery@test.invalid"],
        );
        git(dir.path(), &["config", "user.name", "Recovery Test"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("tracked.txt"), "original\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-q", "-m", "seed"]);
        dir
    }

    #[test]
    fn tracked_capture_keeps_staged_additions_without_copying_nontracked_evidence() {
        let dir = repo();
        std::fs::write(dir.path().join("staged.txt"), b"staged input\n").unwrap();
        git(dir.path(), &["add", "staged.txt"]);
        std::fs::write(dir.path().join("capture.mov"), b"nontracked movie\0\xff").unwrap();
        let before = std::fs::read(dir.path().join(".git/index")).unwrap();
        let PreserveOutcome::Preserved { refname, .. } =
            preserve_tracked_worktree(dir.path().to_str().unwrap(), "tracked-fixture", "test")
        else {
            panic!("tracked capture failed");
        };
        let staged = git_checked(
            dir.path(),
            &["show", &format!("{refname}:staged.txt")],
            None,
        )
        .unwrap();
        assert_eq!(staged.stdout, b"staged input\n");
        assert!(
            !git_output(
                dir.path(),
                &["cat-file", "-e", &format!("{refname}:capture.mov")],
                None
            )
            .unwrap()
            .status
            .success()
        );
        assert_eq!(
            std::fs::read(dir.path().join(".git/index")).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(dir.path().join("capture.mov")).unwrap(),
            b"nontracked movie\0\xff"
        );
    }

    #[test]
    fn recovery_preserves_original_index_and_distinct_staged_bytes() {
        {
            let dir = repo();
            std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
            std::fs::write(dir.path().join("new.txt"), "new\n").unwrap();
            let outcome = preserve_worktree(
                dir.path().to_string_lossy().as_ref(),
                "ab-test",
                "test",
                false,
            );
            let PreserveOutcome::Preserved {
                refname,
                files,
                bytes,
                ..
            } = outcome
            else {
                panic!("expected preserved outcome: {outcome:?}");
            };
            assert_eq!(refname, "refs/recovery/ab-test");
            assert_eq!(files, 2);
            assert!(bytes >= 12);
            let status = git_checked(dir.path(), &["status", "--porcelain"], None).unwrap();
            let status = String::from_utf8_lossy(&status.stdout);
            assert!(status.contains(" M tracked.txt"));
            assert!(status.contains("?? new.txt"));
        }

        {
            let dir = tempfile::tempdir().unwrap();
            git(dir.path(), &["init", "-q"]);
            crate::test_env::isolate_git_hooks(dir.path());
            std::fs::write(dir.path().join("untracked.txt"), "evidence\n").unwrap();
            let outcome = preserve_worktree(
                dir.path().to_string_lossy().as_ref(),
                "ab-unborn",
                "test",
                false,
            );
            assert!(matches!(outcome, PreserveOutcome::Error { .. }));
        }
    }

    #[test]
    fn test_failure_before_repair_foreign_restore_blocked_for_s30045() {
        let dir = repo();
        let path = "packages/demo-app-engine/src/remote-stream/session.ts";
        let abs = dir.path().join(path);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(&abs, "original session code\n").unwrap();
        git(dir.path(), &["add", path]);
        git(dir.path(), &["commit", "-q", "-m", "add session"]);

        // Author modifies file
        std::fs::write(&abs, "modified dirty session code\n").unwrap();
        tm_policy::record_dirty_owner(dir.path(), path, "01a12720-9ad5-7102-a371-fb9cb3b5c8b6")
            .unwrap();

        // Evaluate PreToolUse via tm_policy for caller s30045 attempting raw git restore
        let policy = tm_policy::Policy::empty();
        let cmd = format!("git restore --source=HEAD --worktree -- {path}");
        let verdict = tm_policy::evaluate_hook_with_caller(
            &policy,
            "PreToolUse",
            Some("Bash"),
            &cmd,
            dir.path(),
            Some(tm_policy::PrivilegeCaller::from_session("s30045")),
        );
        assert!(
            verdict.is_block(),
            "raw foreign restore must be blocked before repair: {verdict:?}"
        );
        let reason = verdict.reason.unwrap_or_default();
        assert!(
            reason.contains("01a12720-9ad5-7102-a371-fb9cb3b5c8b6"),
            "block reason must name foreign author: {reason}"
        );
    }

    #[test]
    fn reconciliation_keeps_distinct_staged_bytes_through_prune() {
        let dir = repo();
        let path = "staged.txt";
        let abs = dir.path().join(path);
        std::fs::write(&abs, "base\n").unwrap();
        git(dir.path(), &["add", path]);
        git(dir.path(), &["commit", "-q", "-m", "base"]);
        std::fs::write(&abs, "staged A\n").unwrap();
        git(dir.path(), &["add", path]);
        std::fs::write(&abs, "working B\n").unwrap();
        let staged = String::from_utf8_lossy(
            &git_checked(dir.path(), &["rev-parse", &format!(":{path}")], None)
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();

        let outcome =
            reconcile_primary_variants(dir.path(), &[path.to_string()], "s1", "staged", None);
        assert!(matches!(outcome, PrimaryReconcileOutcome::Reconciled(_)));

        git(dir.path(), &["reflog", "expire", "--expire=now", "--all"]);
        git(dir.path(), &["prune", "--expire", "now"]);
        git_checked(dir.path(), &["cat-file", "-e", &staged], None)
            .expect("staged blob must survive prune");

        let refs = git_checked(
            dir.path(),
            &["for-each-ref", "refs/team-machine/preservation/"],
            None,
        )
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&refs.stdout).lines().count(), 1);

        // an explicit archive cannot carry distinct staged bytes: rejected untouched
        std::fs::write(&abs, "staged C\n").unwrap();
        git(dir.path(), &["add", path]);
        std::fs::write(&abs, "working D\n").unwrap();
        let outcome = reconcile_primary_variants(
            dir.path(),
            &[path.to_string()],
            "s1",
            "staged",
            Some("HEAD"),
        );
        assert!(matches!(outcome, PrimaryReconcileOutcome::Rejected { .. }));
        assert_eq!(std::fs::read(&abs).unwrap(), b"working D\n");
    }

    #[test]
    fn test_supported_archive_first_reconciliation_preserves_and_reconciles() {
        let dir = repo();
        let path1 = "packages/demo-app-engine/src/remote-stream/session.ts";
        let path2 = "specs/sootsim-engine/scroll-to-top.md";
        for p in &[path1, path2] {
            let abs = dir.path().join(p);
            std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
            std::fs::write(&abs, format!("original content of {p}\n")).unwrap();
            git(dir.path(), &["add", p]);
        }
        git(dir.path(), &["commit", "-q", "-m", "seed scroll paths"]);

        // Author modifies both files
        let abs1 = dir.path().join(path1);
        let abs2 = dir.path().join(path2);
        std::fs::write(&abs1, "variant 1 dirty content\n").unwrap();
        std::fs::write(&abs2, "variant 2 dirty content\n").unwrap();

        // Stage one file, leave other unstaged
        git(dir.path(), &["add", path1]);

        tm_policy::record_dirty_owner(dir.path(), path1, "01a12720-9ad5-7102-a371-fb9cb3b5c8b6")
            .unwrap();
        tm_policy::record_dirty_owner(dir.path(), path2, "01a12720-9ad5-7102-a371-fb9cb3b5c8b6")
            .unwrap();

        let paths = vec![path1.to_string(), path2.to_string()];
        let outcome = reconcile_primary_variants(
            dir.path(),
            &paths,
            "s30045",
            "preserve and reconcile stale scroll paths",
            None,
        );

        let PrimaryReconcileOutcome::Reconciled(manifest) = outcome else {
            panic!("expected Reconciled outcome, got {outcome:?}");
        };

        assert_eq!(manifest.paths.len(), 2);
        assert_eq!(manifest.caller_session, "s30045");
        assert!(
            manifest.paths[0]
                .authors
                .contains(&"01a12720-9ad5-7102-a371-fb9cb3b5c8b6".to_string())
        );
        assert!(
            manifest.paths[1]
                .authors
                .contains(&"01a12720-9ad5-7102-a371-fb9cb3b5c8b6".to_string())
        );

        // Verify positive preservation in archive commit
        let archive_content1 = git_checked(
            dir.path(),
            &["show", &format!("{}:{}", manifest.archive_commit, path1)],
            None,
        )
        .unwrap();
        assert_eq!(archive_content1.stdout, b"variant 1 dirty content\n");

        let archive_content2 = git_checked(
            dir.path(),
            &["show", &format!("{}:{}", manifest.archive_commit, path2)],
            None,
        )
        .unwrap();
        assert_eq!(archive_content2.stdout, b"variant 2 dirty content\n");

        // Verify checkout was restored to HEAD
        assert_eq!(
            std::fs::read(&abs1).unwrap(),
            format!("original content of {path1}\n").as_bytes()
        );
        assert_eq!(
            std::fs::read(&abs2).unwrap(),
            format!("original content of {path2}\n").as_bytes()
        );

        // Verify git diff against HEAD is clean
        let status = git_checked(dir.path(), &["status", "--porcelain"], None).unwrap();
        assert!(
            status.stdout.is_empty(),
            "worktree should be completely clean: {:?}",
            String::from_utf8_lossy(&status.stdout)
        );

        // Verify dirty receipts were pruned
        let owners = tm_policy::load_dirty_owners(dir.path());
        assert!(
            !owners.contains_key(path1),
            "path1 must be pruned from dirty-owners"
        );
        assert!(
            !owners.contains_key(path2),
            "path2 must be pruned from dirty-owners"
        );
    }

    #[test]
    fn test_archive_first_reconciliation_rejects_race_without_touching_file() {
        let dir = repo();
        let path = "tracked.txt";
        let abs = dir.path().join(path);
        std::fs::write(&abs, "first dirty content\n").unwrap();
        tm_policy::record_dirty_owner(dir.path(), path, "old-author").unwrap();

        // Create explicit archive with old hash, but file on disk has changed
        let temp = TemporaryGitIndex::create("test-race").unwrap();
        git_checked(dir.path(), &["read-tree", "HEAD"], Some(&temp.index_path())).unwrap();
        let hash_out = git_checked(
            dir.path(),
            &["hash-object", "-w", "--", &abs.to_string_lossy()],
            None,
        )
        .unwrap();
        let old_blob = String::from_utf8_lossy(&hash_out.stdout).trim().to_string();
        git_checked(
            dir.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{old_blob},{path}"),
            ],
            Some(&temp.index_path()),
        )
        .unwrap();
        let tree = git_checked(dir.path(), &["write-tree"], Some(&temp.index_path())).unwrap();
        let commit = git_checked(
            dir.path(),
            &[
                "commit-tree",
                String::from_utf8_lossy(&tree.stdout).trim(),
                "-p",
                "HEAD",
                "-m",
                "archive",
            ],
            None,
        )
        .unwrap();
        let commit = String::from_utf8_lossy(&commit.stdout).trim().to_string();
        let explicit_ref = "refs/team-machine/preservation/test-race-ref";
        git_checked(dir.path(), &["update-ref", explicit_ref, &commit], None).unwrap();

        // Now simulate race: file on disk changes right before reconciliation
        std::fs::write(&abs, "concurrent modified bytes\n").unwrap();

        let outcome = reconcile_primary_variants(
            dir.path(),
            &[path.to_string()],
            "s30045",
            "test race detection",
            Some(explicit_ref),
        );

        assert!(
            matches!(
                outcome,
                PrimaryReconcileOutcome::Rejected { .. }
                    | PrimaryReconcileOutcome::RaceDetected { .. }
            ),
            "race or mismatch must reject: {outcome:?}"
        );

        // Crucial guarantee: file on disk must NOT be modified or restored!
        assert_eq!(
            std::fs::read(&abs).unwrap(),
            b"concurrent modified bytes\n",
            "original working copy must remain untouched"
        );
    }
}
