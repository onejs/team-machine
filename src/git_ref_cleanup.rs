//! Safe fleet git ref cleanup: parent plan items 3b, 3d and 3e.
//!
//! Three families, each fail-closed — anything not provably redundant stays:
//!
//! * 3b — `refs/remotes/<name>/` namespaces whose `<name>` is not a configured
//!   remote and is not covered by any configured fetch refspec destination.
//!   Tracking copies only; the objects stay, and a re-added remote refetches.
//! * 3d — individual task refs (`refs/team-machine/tasks/<id>`,
//!   `refs/team-machine/global-tasks/<id>`) whose blob is byte-identical to
//!   the task's entry in the local task archive. Equal blobs mean the archive
//!   already holds the record (compaction only archives terminal records), so
//!   deleting the ref loses nothing. Closed-but-unarchived tasks are NOT
//!   touched: that convergence belongs to task archive compaction, and
//!   deleting such a ref would lose task data. Tracking copies under
//!   `refs/team-machine/remotes/<remote>/` are only dropped when `<remote>`
//!   is no longer configured; configured remotes prune through the normal
//!   task sync, which owns their lease and merge-base role.
//! * 3e — `refs/recovery/worktrees/*` and `refs/heads/tm/*` whose content is
//!   already on the main ref (default `origin/main`): same tree, an ancestor,
//!   or a merge whose result tree equals main's tree (the squash-landed
//!   case). Always kept: `*-index` refs (staged source unique by
//!   construction), refs pinned by a live retirement receipt, refs of managed
//!   worktrees that are not fully retired, branches checked out by any
//!   worktree (locked included), and `tm/salvage*` branches. Session
//!   recovery snapshots (`refs/recovery/<session>`) are outside the scanned
//!   prefixes and are never visited.
//!
//! Every delete is a compare-and-swap: one `git update-ref --stdin`
//! transaction per chunk with `delete <ref> <expected-oid>`, so a ref that
//! changed since the scan fails the chunk instead of being clobbered. A
//! failed chunk is reported, not retried: the next scheduled pass converges.
//!
//! The scheduler owns enumeration, admission and metrics; it calls
//! [`cleanup_repo_refs`] per repository. This module takes no locks of its
//! own: the CAS guards make concurrent task writers, compactions and fetches
//! fail a delete rather than lose data.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// how long one git plumbing call may run. maintenance reads on a loaded
/// volume can take seconds; past this the pass fails closed instead of
/// wedging the scheduler.
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
/// refs per update-ref transaction: small enough to hold the ref lock
/// briefly, large enough that thousands of refs do not fork per ref.
const DELETE_CHUNK: usize = 200;
/// skip samples kept in the report; counts are unbounded.
const SKIP_SAMPLE_CAP: usize = 32;

const TASKS_PREFIX: &str = "refs/team-machine/tasks/";
const GLOBAL_TASKS_PREFIX: &str = "refs/team-machine/global-tasks/";
const TASK_ARCHIVE_REF: &str = "refs/team-machine/task-archive";
const GLOBAL_TASK_ARCHIVE_REF: &str = "refs/team-machine/global-task-archive";
const TASK_REMOTES_PREFIX: &str = "refs/team-machine/remotes/";
const REMOTES_PREFIX: &str = "refs/remotes/";
const RECOVERY_WORKTREES_PREFIX: &str = "refs/recovery/worktrees/";
const TM_HEADS_PREFIX: &str = "refs/heads/tm/";
const SALVAGE_PREFIX: &str = "refs/heads/tm/salvage";

/// options for [`cleanup_repo_refs`].
#[derive(Debug, Clone)]
pub struct RefCleanupOptions {
    /// report what would be deleted without deleting anything.
    pub dry_run: bool,
    /// the ref whose tree proves content survival for family 3e.
    pub main_ref: String,
    /// run family 3e. it costs one merge test per unique tip, minutes on a
    /// repository holding thousands of tm branches.
    pub merged_content: bool,
}

impl Default for RefCleanupOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            main_ref: "origin/main".to_string(),
            merged_content: true,
        }
    }
}

/// outcome of one repository pass.
#[derive(Debug, Default)]
pub struct RefCleanupReport {
    /// repository the pass ran in.
    pub repo: PathBuf,
    /// whether this was a dry run (nothing deleted).
    pub dry_run: bool,
    /// refs deleted, in delete order.
    pub deleted: Vec<String>,
    /// dry-run only: refs that would have been deleted, in scan order.
    pub would_delete: Vec<String>,
    /// deleted refs per family (`3b`, `3d`, `3e`).
    pub deleted_by_family: BTreeMap<&'static str, usize>,
    /// skipped refs per reason.
    pub skipped_by_reason: BTreeMap<String, usize>,
    /// up to [`SKIP_SAMPLE_CAP`] skipped refs with their reasons.
    pub skipped_sample: Vec<(String, String)>,
    /// non-fatal family errors (the family was skipped, the rest ran).
    pub errors: Vec<String>,
}

impl RefCleanupReport {
    fn record_delete(&mut self, family: &'static str, refname: &str) {
        self.deleted.push(refname.to_string());
        *self.deleted_by_family.entry(family).or_default() += 1;
    }

    fn record_skip(&mut self, refname: &str, reason: &str) {
        *self
            .skipped_by_reason
            .entry(reason.to_string())
            .or_default() += 1;
        if self.skipped_sample.len() < SKIP_SAMPLE_CAP {
            self.skipped_sample
                .push((refname.to_string(), reason.to_string()));
        }
    }
}

struct ScannedRef {
    refname: String,
    oid: String,
    object_type: String,
    symref: String,
}

/// run `git -C <repo> <args>` with piped stdin, bounded. output goes to
/// temp files so an inheriting descendant cannot hold a pipe open.
fn run_git(
    repo: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<std::process::Output> {
    use std::io::{Read, Seek, Write};
    use std::os::unix::process::CommandExt;

    let mut input_file = tempfile::tempfile().context("capture git stdin")?;
    if let Some(input) = stdin {
        input_file.write_all(input)?;
        input_file.rewind()?;
    }
    let stdout = tempfile::tempfile().context("capture git stdout")?;
    let stderr = tempfile::tempfile().context("capture git stderr")?;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::from(input_file)
        } else {
            Stdio::null()
        })
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .process_group(0)
        .spawn()
        .with_context(|| format!("spawn git {args:?}"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                crate::session_resources::end_owned_group_within(&mut child, Duration::ZERO);
                bail!(
                    "git {args:?} in {} timed out after {timeout:?}",
                    repo.display()
                );
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                crate::session_resources::end_owned_group_within(&mut child, Duration::ZERO);
                return Err(error).with_context(|| format!("wait for git {args:?}"));
            }
        }
    };
    crate::session_resources::end_owned_group_within(
        &mut child,
        timeout.saturating_sub(started.elapsed()),
    );
    let mut stdout_text = Vec::new();
    let mut stdout = stdout;
    stdout.rewind()?;
    stdout.read_to_end(&mut stdout_text)?;
    let mut stderr_text = Vec::new();
    let mut stderr = stderr;
    stderr.rewind()?;
    stderr.read_to_end(&mut stderr_text)?;
    Ok(std::process::Output {
        status,
        stdout: stdout_text,
        stderr: stderr_text,
    })
}

fn git_lines(repo: &Path, args: &[&str]) -> Result<Vec<String>> {
    let output = run_git(repo, args, None, GIT_TIMEOUT)?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// one snapshot of every ref the three families may visit.
fn snapshot_refs(repo: &Path) -> Result<Vec<ScannedRef>> {
    let lines = git_lines(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%09%(objectname)%09%(objecttype)%09%(symref)",
            REMOTES_PREFIX,
            TASKS_PREFIX,
            GLOBAL_TASKS_PREFIX,
            TASK_REMOTES_PREFIX,
            RECOVERY_WORKTREES_PREFIX,
            TM_HEADS_PREFIX,
        ],
    )?;
    let mut refs = Vec::with_capacity(lines.len());
    for line in lines {
        let mut fields = line.split('\t');
        let (Some(refname), Some(oid), Some(object_type)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        refs.push(ScannedRef {
            refname: refname.to_string(),
            oid: oid.to_string(),
            object_type: object_type.to_string(),
            symref: fields.next().unwrap_or("").to_string(),
        });
    }
    Ok(refs)
}

/// configured remote names plus the literal destination prefixes of every
/// configured fetch refspec, so an orphan-looking namespace that a refspec
/// still targets is never treated as dead.
fn configured_remotes(repo: &Path) -> Result<(HashSet<String>, Vec<String>)> {
    let names: HashSet<String> = git_lines(repo, &["remote"])?
        .into_iter()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    let mut destinations = Vec::new();
    // `git config --get-regexp` exits 1 when nothing matches; that means no
    // fetch refspecs, not an error.
    let output = run_git(
        repo,
        &["config", "--get-regexp", "^remote\\..*\\.fetch$"],
        None,
        GIT_TIMEOUT,
    )?;
    if output.status.success() {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let Some(spec) = line.split_whitespace().nth(1) else {
                continue;
            };
            let Some(dst) = spec.split_once(':').map(|(_, dst)| dst) else {
                continue;
            };
            let literal: String = dst
                .chars()
                .take_while(|c| !matches!(c, '*' | '?' | '[' | '\\'))
                .collect();
            if !literal.is_empty() {
                destinations.push(literal);
            }
        }
    }
    Ok((names, destinations))
}

/// a fetch destination covers a namespace when either literal-prefixes the
/// other: an exact ref inside the namespace, or a wildcard above it.
fn destination_covers(destinations: &[String], namespace: &str) -> bool {
    destinations
        .iter()
        .any(|dst| dst.starts_with(namespace) || namespace.starts_with(dst.as_str()))
}

/// branches checked out by any worktree of this repository, locked or not.
fn checked_out_branches(repo: &Path) -> Result<HashSet<String>> {
    let mut branches = HashSet::new();
    for line in git_lines(repo, &["worktree", "list", "--porcelain"])? {
        if let Some(branch) = line.strip_prefix("branch ") {
            branches.insert(branch.trim().to_string());
        }
    }
    Ok(branches)
}

/// `<id> -> blob oid` entries of one task archive tree. a missing archive is
/// an empty map, not an error.
fn archive_entries(repo: &Path, archive_ref: &str) -> Result<BTreeMap<String, String>> {
    let output = run_git(
        repo,
        &["rev-parse", "--verify", archive_ref],
        None,
        GIT_TIMEOUT,
    )?;
    if !output.status.success() {
        return Ok(BTreeMap::new());
    }
    let oid = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if oid.is_empty() {
        return Ok(BTreeMap::new());
    }
    let output = run_git(repo, &["ls-tree", &oid], None, GIT_TIMEOUT)?;
    if !output.status.success() {
        bail!(
            "cannot read task archive {archive_ref}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut entries = BTreeMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((metadata, name)) = line.split_once('\t') else {
            continue;
        };
        let Some(id) = name.strip_suffix(".md") else {
            continue;
        };
        let mut fields = metadata.split_whitespace();
        if fields.next() != Some("100644") || fields.next() != Some("blob") {
            continue;
        }
        if let Some(blob) = fields.next() {
            entries.insert(id.to_string(), blob.to_string());
        }
    }
    Ok(entries)
}

/// refs the worktree lifecycle still needs: live retirement receipts pin
/// their safety refs (mirroring the sweep's `expire_recovery_refs`), and any
/// managed record that is not fully retired pins its branch and its recovery
/// refs, which relaunch reads as resume sources.
fn lifecycle_pins(repo: &Path) -> Result<HashSet<String>> {
    use crate::git_operations::ManagedLifecycle;
    let mut pins = HashSet::new();
    for managed in crate::git_operations::list_managed_for_repo(repo)? {
        if managed
            .retirement
            .as_ref()
            .is_some_and(|receipt| receipt.retains_files && Path::new(&receipt.entry_path).exists())
        {
            let prefix = format!(
                "{}{}",
                RECOVERY_WORKTREES_PREFIX, managed.managed_worktree_id
            );
            pins.extend(managed.safety_refs.iter().cloned());
            pins.insert(format!("{prefix}-head"));
            pins.insert(prefix);
        }
        if matches!(
            managed.lifecycle,
            ManagedLifecycle::Planned
                | ManagedLifecycle::Active
                | ManagedLifecycle::ArchivePending
                | ManagedLifecycle::NeedsRecovery
        ) {
            if !managed.branch.is_empty() {
                if let Some(stripped) = managed.branch.strip_prefix("refs/heads/") {
                    pins.insert(format!("refs/heads/{stripped}"));
                } else {
                    pins.insert(format!("refs/heads/{}", managed.branch));
                }
            }
            let prefix = format!(
                "{}{}",
                RECOVERY_WORKTREES_PREFIX, managed.managed_worktree_id
            );
            pins.insert(format!("{prefix}-head"));
            pins.insert(format!("{prefix}-index"));
            pins.insert(prefix);
        }
    }
    Ok(pins)
}

/// resolve `<rev>^{tree}` for many oids in one call.
fn resolve_trees(repo: &Path, oids: &[String]) -> Result<HashMap<String, String>> {
    let mut trees = HashMap::new();
    if oids.is_empty() {
        return Ok(trees);
    }
    let revs: Vec<String> = oids.iter().map(|oid| format!("{oid}^{{tree}}")).collect();
    let mut args = vec!["rev-parse"];
    args.extend(revs.iter().map(String::as_str));
    let output = run_git(repo, &args, None, GIT_TIMEOUT)?;
    if !output.status.success() {
        bail!(
            "git rev-parse trees failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    for (oid, tree) in oids
        .iter()
        .zip(String::from_utf8_lossy(&output.stdout).lines())
    {
        trees.insert(oid.clone(), tree.trim().to_string());
    }
    Ok(trees)
}

/// true when `oid` adds nothing to `main`: same commit, an ancestor of it,
/// or a merge whose result tree equals main's tree (the squash-landed case).
/// any failure or ambiguity answers false.
fn content_on_main(repo: &Path, oid: &str, main: &str, main_tree: &str) -> bool {
    if oid == main {
        return true;
    }
    let ancestor = run_git(
        repo,
        &["merge-base", "--is-ancestor", oid, main],
        None,
        GIT_TIMEOUT,
    );
    match ancestor {
        Ok(output) if output.status.success() => return true,
        Ok(output) if output.status.code() == Some(1) => {}
        _ => return false,
    }
    match resolve_trees(repo, &[oid.to_string()]) {
        Ok(trees) if trees.get(oid).is_some_and(|tree| tree == main_tree) => return true,
        Ok(_) => {}
        Err(_) => return false,
    }
    let merged = run_git(
        repo,
        &["merge-tree", "--write-tree", oid, main],
        None,
        GIT_TIMEOUT,
    );
    match merged {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim() == main_tree
        }
        _ => false,
    }
}

/// delete one chunk as a single compare-and-swap transaction. any ref that
/// moved since the scan fails the whole chunk, and nothing is deleted.
fn delete_chunk(repo: &Path, chunk: &[(String, String)]) -> Result<()> {
    let mut transaction = String::from("start\n");
    for (refname, oid) in chunk {
        transaction.push_str(&format!("delete {refname} {oid}\n"));
    }
    transaction.push_str("prepare\ncommit\n");
    let output = run_git(
        repo,
        &["update-ref", "--stdin"],
        Some(transaction.as_bytes()),
        GIT_TIMEOUT,
    )?;
    if !output.status.success() {
        bail!(
            "ref delete transaction failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Run the 3b/3d/3e pass over one repository checkout. `repo` may be any
/// worktree: refs are repository-wide. Never touches the index, the working
/// tree, or any ref outside the six scanned prefixes.
pub fn cleanup_repo_refs(repo: &Path, options: &RefCleanupOptions) -> Result<RefCleanupReport> {
    cleanup_repo_refs_with(repo, options, &checked_out_branches)
}

/// implementation with the checked-out-branch discovery injected, so tests
/// can fail or stall it without touching git or global state. either
/// listing failure fails closed (see the arms below): unknown checkout
/// state must never read as no checked-out branches.
fn cleanup_repo_refs_with(
    repo: &Path,
    options: &RefCleanupOptions,
    list_checked_out: &dyn Fn(&Path) -> Result<HashSet<String>>,
) -> Result<RefCleanupReport> {
    let mut report = RefCleanupReport {
        repo: repo.to_path_buf(),
        dry_run: options.dry_run,
        ..Default::default()
    };
    let refs = snapshot_refs(repo)?;
    let (remotes, destinations) = configured_remotes(repo)?;
    let is_orphan_namespace = |namespace: &str, name: &str| -> bool {
        if remotes.contains(name) || remotes.iter().any(|r| r.starts_with(&format!("{name}/"))) {
            return false;
        }
        !destination_covers(&destinations, namespace)
    };

    // family 3b + the orphan-remote half of 3d: whole namespaces whose remote
    // is gone. symrefs go separately: a symref has no oid to CAS on, and an
    // orphan namespace has no legitimate concurrent writer.
    let mut deletes: Vec<(&'static str, String, String)> = Vec::new();
    let mut symref_deletes: Vec<String> = Vec::new();
    for scanned in &refs {
        let namespace: Option<(&'static str, &str)> =
            if let Some(rest) = scanned.refname.strip_prefix(REMOTES_PREFIX) {
                rest.split_once('/').map(|(name, _)| ("3b", name))
            } else if let Some(rest) = scanned.refname.strip_prefix(TASK_REMOTES_PREFIX) {
                rest.split_once('/').map(|(name, _)| ("3d", name))
            } else {
                None
            };
        let Some((family, name)) = namespace else {
            continue;
        };
        let prefix = if family == "3b" {
            REMOTES_PREFIX
        } else {
            TASK_REMOTES_PREFIX
        };
        if !is_orphan_namespace(&format!("{prefix}{name}/"), name) {
            report.record_skip(&scanned.refname, "remote-configured");
            continue;
        }
        if !scanned.symref.is_empty() {
            symref_deletes.push(scanned.refname.clone());
            continue;
        }
        deletes.push((family, scanned.refname.clone(), scanned.oid.clone()));
    }

    // family 3d, local half: an individual task ref dies only when the local
    // archive holds the same id with the identical blob. identical content is
    // terminal content, so live tasks can never match.
    let load_archives = refs.iter().any(|scanned| {
        scanned.refname.starts_with(TASKS_PREFIX)
            || scanned.refname.starts_with(GLOBAL_TASKS_PREFIX)
    });
    if load_archives {
        let project = archive_entries(repo, TASK_ARCHIVE_REF)?;
        let global = archive_entries(repo, GLOBAL_TASK_ARCHIVE_REF)?;
        for scanned in &refs {
            let (id, archive) = if let Some(id) = scanned.refname.strip_prefix(TASKS_PREFIX) {
                (id, &project)
            } else if let Some(id) = scanned.refname.strip_prefix(GLOBAL_TASKS_PREFIX) {
                (id, &global)
            } else {
                continue;
            };
            if !scanned.symref.is_empty() {
                report.record_skip(&scanned.refname, "symref");
                continue;
            }
            if scanned.object_type != "blob" {
                report.record_skip(&scanned.refname, "non-blob");
                continue;
            }
            match archive.get(id) {
                Some(blob) if blob == &scanned.oid => {
                    deletes.push(("3d", scanned.refname.clone(), scanned.oid.clone()));
                }
                Some(_) => report.record_skip(&scanned.refname, "archive-diverged"),
                None => report.record_skip(&scanned.refname, "unarchived"),
            }
        }
    }

    // family 3e: recovery snapshots and tm branches already on main.
    let candidates: Vec<&ScannedRef> = refs
        .iter()
        .filter(|scanned| {
            scanned.refname.starts_with(RECOVERY_WORKTREES_PREFIX)
                || scanned.refname.starts_with(TM_HEADS_PREFIX)
        })
        .collect();
    if options.merged_content && !candidates.is_empty() {
        match (lifecycle_pins(repo), list_checked_out(repo)) {
            (Ok(pins), Ok(checked_out)) => {
                let main = run_git(
                    repo,
                    &["rev-parse", "--verify", &options.main_ref],
                    None,
                    GIT_TIMEOUT,
                )
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
                .filter(|main| !main.is_empty());
                let main_tree = main.as_ref().and_then(|main| {
                    resolve_trees(repo, std::slice::from_ref(main))
                        .ok()
                        .and_then(|mut trees| trees.remove(main))
                });
                match (main, main_tree) {
                    (Some(main), Some(main_tree)) => {
                        // one merge test per unique oid: thousands of
                        // snapshots usually share a handful of tips.
                        let mut verdicts: HashMap<String, bool> = HashMap::new();
                        for scanned in &candidates {
                            if scanned.refname.starts_with(SALVAGE_PREFIX) {
                                report.record_skip(&scanned.refname, "salvage");
                                continue;
                            }
                            if scanned.refname.starts_with(RECOVERY_WORKTREES_PREFIX)
                                && scanned.refname.ends_with("-index")
                            {
                                report.record_skip(&scanned.refname, "staged-index");
                                continue;
                            }
                            if pins.contains(&scanned.refname) {
                                report.record_skip(&scanned.refname, "lifecycle-pinned");
                                continue;
                            }
                            if checked_out.contains(&scanned.refname) {
                                report.record_skip(&scanned.refname, "checked-out");
                                continue;
                            }
                            if !scanned.symref.is_empty() {
                                report.record_skip(&scanned.refname, "symref");
                                continue;
                            }
                            if scanned.object_type != "commit" {
                                report.record_skip(&scanned.refname, "non-commit");
                                continue;
                            }
                            let merged =
                                *verdicts.entry(scanned.oid.clone()).or_insert_with(|| {
                                    content_on_main(repo, &scanned.oid, &main, &main_tree)
                                });
                            if merged {
                                deletes.push(("3e", scanned.refname.clone(), scanned.oid.clone()));
                            } else {
                                report.record_skip(&scanned.refname, "unique-content");
                            }
                        }
                    }
                    _ => {
                        for scanned in &candidates {
                            report.record_skip(&scanned.refname, "no-main-ref");
                        }
                    }
                }
            }
            (Err(error), _) => {
                report.errors.push(format!(
                    "3e skipped: cannot list managed worktrees: {error:#}"
                ));
                for scanned in &candidates {
                    report.record_skip(&scanned.refname, "pins-unreadable");
                }
            }
            (Ok(_), Err(error)) => {
                report.errors.push(format!(
                    "3e skipped: cannot list checked-out branches: {error:#}"
                ));
                for scanned in &candidates {
                    report.record_skip(&scanned.refname, "checkout-unreadable");
                }
            }
        }
    }

    if options.dry_run {
        for (family, refname, _) in &deletes {
            report.record_skip(refname, &format!("would-delete-{family}"));
            report.would_delete.push(refname.clone());
        }
        for refname in &symref_deletes {
            report.record_skip(refname, "would-delete-3b-symref");
        }
        return Ok(report);
    }

    // branch refs are re-checked against fresh worktree listings per chunk: a
    // checkout created after the scan must not lose its branch. a failed
    // re-listing protects every branch in the chunk instead of reading as
    // no checked-out branches; non-branch refs still delete.
    let mut fresh_guard_reported = false;
    for chunk in deletes.chunks(DELETE_CHUNK) {
        let has_branch = chunk
            .iter()
            .any(|(_, refname, _)| refname.starts_with("refs/heads/"));
        let fresh = if has_branch {
            match list_checked_out(repo) {
                Ok(listing) => Some(listing),
                Err(error) => {
                    if !fresh_guard_reported {
                        fresh_guard_reported = true;
                        report.errors.push(format!(
                            "branch deletes skipped: cannot re-list checked-out branches: {error:#}"
                        ));
                    }
                    None
                }
            }
        } else {
            Some(HashSet::new())
        };
        let guarded: Vec<(String, String)> = chunk
            .iter()
            .filter(|(_, refname, _)| match &fresh {
                Some(listing) if listing.contains(refname) => {
                    report.record_skip(refname, "checked-out");
                    false
                }
                None if refname.starts_with("refs/heads/") => {
                    report.record_skip(refname, "checkout-unreadable");
                    false
                }
                _ => true,
            })
            .map(|(_, refname, oid)| (refname.clone(), oid.clone()))
            .collect();
        if guarded.is_empty() {
            continue;
        }
        match delete_chunk(repo, &guarded) {
            Ok(()) => {
                for (refname, _) in &guarded {
                    let family = chunk
                        .iter()
                        .find(|(_, name, _)| name == refname)
                        .map(|(family, _, _)| *family)
                        .unwrap_or("3?");
                    report.record_delete(family, refname);
                }
            }
            Err(_) => {
                for (refname, _) in &guarded {
                    report.record_skip(refname, "concurrent-change");
                }
            }
        }
    }
    for refname in &symref_deletes {
        let output = run_git(
            repo,
            &["update-ref", "--no-deref", "-d", refname],
            None,
            GIT_TIMEOUT,
        )?;
        if output.status.success() {
            report.record_delete("3b", refname);
        } else {
            report.record_skip(
                &format!(
                    "{refname}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
                "delete-failed",
            );
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn git_stdin(repo: &Path, args: &[&str], input: &str) -> String {
        use std::io::Write;
        let mut child = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn ref_exists(repo: &Path, refname: &str) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "--verify", "--quiet", refname])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    /// disposable repo with an `origin` remote and a local `origin/main`.
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin.git");
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();
        let out = Command::new("git")
            .args(["init", "--bare", "--initial-branch=main"])
            .arg(&origin)
            .output()
            .unwrap();
        assert!(out.status.success());
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "test"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        fs::write(repo.join("file.txt"), "base\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-m", "base"]);
        git(&repo, &["push", "origin", "main"]);
        git(&repo, &["fetch", "origin"]);
        assert!(ref_exists(&repo, "refs/remotes/origin/main"));
        (dir, repo)
    }

    fn commit_file(repo: &Path, name: &str, content: &str, message: &str) -> String {
        fs::write(repo.join(name), content).unwrap();
        git(repo, &["add", name]);
        git(repo, &["commit", "-m", message]);
        git(repo, &["rev-parse", "HEAD"])
    }

    fn options() -> RefCleanupOptions {
        RefCleanupOptions::default()
    }

    #[test]
    fn orphan_remote_namespaces_go_configured_and_refspec_covered_stay() {
        let (_dir, repo) = fixture();
        let main = git(&repo, &["rev-parse", "HEAD"]);
        for namespace in ["stale", "ghost"] {
            git(
                &repo,
                &[
                    "update-ref",
                    &format!("refs/remotes/{namespace}/main"),
                    &main,
                ],
            );
        }
        // a configured fetch destination keeps the namespace even though no
        // remote by that name exists.
        git(
            &repo,
            &[
                "config",
                "remote.ghost.fetch",
                "+refs/heads/*:refs/remotes/ghost/*",
            ],
        );
        let report = cleanup_repo_refs(&repo, &options()).unwrap();
        assert!(!ref_exists(&repo, "refs/remotes/stale/main"));
        assert!(ref_exists(&repo, "refs/remotes/origin/main"));
        assert!(ref_exists(&repo, "refs/remotes/ghost/main"));
        assert!(
            report
                .deleted
                .contains(&"refs/remotes/stale/main".to_string())
        );
        assert_eq!(report.deleted_by_family.get("3b"), Some(&1));
    }

    #[test]
    fn archived_task_refs_go_live_unarchived_and_configured_tracking_stay() {
        let (_dir, repo) = fixture();
        let archived_blob = git_stdin(&repo, &["hash-object", "-w", "--stdin"], "done task");
        let live_blob = git_stdin(&repo, &["hash-object", "-w", "--stdin"], "open task");
        let closed_blob = git_stdin(&repo, &["hash-object", "-w", "--stdin"], "closed elsewhere");
        let tree = git_stdin(
            &repo,
            &["mktree"],
            &format!("100644 blob {archived_blob}\tt-archived.md\n"),
        );
        git(&repo, &["update-ref", TASK_ARCHIVE_REF, &tree]);
        git(
            &repo,
            &[
                "update-ref",
                &format!("{TASKS_PREFIX}t-archived"),
                &archived_blob,
            ],
        );
        git(
            &repo,
            &["update-ref", &format!("{TASKS_PREFIX}t-live"), &live_blob],
        );
        git(
            &repo,
            &[
                "update-ref",
                &format!("{TASKS_PREFIX}t-closed"),
                &closed_blob,
            ],
        );
        // the archive holds a different blob for this id: convergence belongs
        // to compaction, not to cleanup.
        let stale_blob = git_stdin(&repo, &["hash-object", "-w", "--stdin"], "reopened");
        git(
            &repo,
            &[
                "update-ref",
                &format!("{TASKS_PREFIX}t-archived-2"),
                &stale_blob,
            ],
        );
        let global_blob = git_stdin(&repo, &["hash-object", "-w", "--stdin"], "done global");
        let global_tree = git_stdin(
            &repo,
            &["mktree"],
            &format!("100644 blob {global_blob}\tt-g.md\n"),
        );
        git(
            &repo,
            &["update-ref", GLOBAL_TASK_ARCHIVE_REF, &global_tree],
        );
        git(
            &repo,
            &[
                "update-ref",
                &format!("{GLOBAL_TASKS_PREFIX}t-g"),
                &global_blob,
            ],
        );
        // tracking copies: the gone remote's go, origin's stay.
        git(
            &repo,
            &[
                "update-ref",
                &format!("{TASK_REMOTES_PREFIX}gone/tasks/t-x"),
                &live_blob,
            ],
        );
        git(
            &repo,
            &[
                "update-ref",
                &format!("{TASK_REMOTES_PREFIX}origin/tasks/t-live"),
                &live_blob,
            ],
        );

        let report = cleanup_repo_refs(&repo, &options()).unwrap();
        assert!(!ref_exists(&repo, &format!("{TASKS_PREFIX}t-archived")));
        assert!(!ref_exists(&repo, &format!("{GLOBAL_TASKS_PREFIX}t-g")));
        assert!(!ref_exists(
            &repo,
            &format!("{TASK_REMOTES_PREFIX}gone/tasks/t-x")
        ));
        assert!(ref_exists(&repo, &format!("{TASKS_PREFIX}t-live")));
        assert!(ref_exists(&repo, &format!("{TASKS_PREFIX}t-closed")));
        assert!(ref_exists(&repo, &format!("{TASKS_PREFIX}t-archived-2")));
        assert!(ref_exists(
            &repo,
            &format!("{TASK_REMOTES_PREFIX}origin/tasks/t-live")
        ));
        assert!(ref_exists(&repo, TASK_ARCHIVE_REF));
        assert_eq!(report.deleted_by_family.get("3d"), Some(&3));
    }

    fn write_managed_record(repo: &Path, record: &crate::git_operations::ManagedWorktree) {
        let common = git(
            repo,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        let dir = Path::new(&common).join("team-machine/git-operations/worktrees");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{}.json", record.managed_worktree_id)),
            serde_json::to_vec(record).unwrap(),
        )
        .unwrap();
    }

    fn managed_record(id: &str, branch: &str) -> crate::git_operations::ManagedWorktree {
        use crate::git_operations::ManagedLifecycle;
        crate::git_operations::ManagedWorktree {
            managed_worktree_id: id.to_string(),
            repo_id: "repo".to_string(),
            project_id: "project".to_string(),
            machine_id: "machine".to_string(),
            canonical_path: "/nonexistent".to_string(),
            git_dir: String::new(),
            branch: branch.to_string(),
            requested_base: "origin/main".to_string(),
            created_head: String::new(),
            creator_actor: "test".to_string(),
            creator_session: None,
            task_id: None,
            creation_operation: "test".to_string(),
            lifecycle: ManagedLifecycle::Active,
            pending_setup: None,
            attached_sessions: Vec::new(),
            session_ended_at_ms: None,
            safety_refs: Vec::new(),
            retirement: None,
            managed_root: None,
            ownership_version: 1,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn merged_snapshots_and_branches_go_unique_data_stays() {
        let (_dir, repo) = fixture();
        // main advances with two commits after the base.
        git(&repo, &["checkout", "-q", "-b", "tm/ancestor"]);
        let ancestor_tip = commit_file(&repo, "work.txt", "landed\n", "landed work");
        git(&repo, &["checkout", "-q", "main"]);
        git(&repo, &["merge", "--ff-only", "-q", "tm/ancestor"]);
        commit_file(&repo, "other.txt", "later\n", "later work");
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);

        // squash-landed: same tree as origin/main, unrelated history.
        let squash_base = git(&repo, &["rev-parse", "origin/main~1"]);
        git(
            &repo,
            &["checkout", "-q", "-b", "tm/squashed", &squash_base],
        );
        commit_file(&repo, "other.txt", "later\n", "squashed copy");
        let squash_tip = git(&repo, &["rev-parse", "HEAD"]);

        // unique: content main does not have.
        git(&repo, &["checkout", "-q", "-b", "tm/unique", "origin/main"]);
        commit_file(&repo, "unique.txt", "mine\n", "unique work");

        // conflicting: same file changed both ways, merge cannot be clean.
        git(
            &repo,
            &["checkout", "-q", "-b", "tm/conflict", "origin/main~1"],
        );
        commit_file(&repo, "other.txt", "conflict\n", "conflicting work");

        // salvage and checked-out branches hold merged content but stay.
        git(&repo, &["branch", "-f", "tm/salvage-keep", "origin/main"]);
        git(&repo, &["checkout", "-q", "main"]);
        let wt = _dir.path().join("wt-linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                wt.to_str().unwrap(),
                "-b",
                "tm/linked",
                &ancestor_tip,
            ],
        );

        // recovery snapshots: merged head goes, unique head and every index
        // ref stay.
        git(
            &repo,
            &[
                "update-ref",
                "refs/recovery/worktrees/merged-head",
                &ancestor_tip,
            ],
        );
        let unique_tip = git(&repo, &["rev-parse", "tm/unique"]);
        git(
            &repo,
            &[
                "update-ref",
                "refs/recovery/worktrees/unique-head",
                &unique_tip,
            ],
        );
        git(
            &repo,
            &[
                "update-ref",
                "refs/recovery/worktrees/idx1-index",
                &ancestor_tip,
            ],
        );
        // a non-commit recovery ref is pathological (git refuses non-commits
        // under refs/heads/ itself): keep it.
        let blob = git_stdin(&repo, &["hash-object", "-w", "--stdin"], "not a commit");
        git(
            &repo,
            &["update-ref", "refs/recovery/worktrees/blobby", &blob],
        );

        // a live retirement receipt pins its merged head.
        let entry = _dir.path().join("archive-entry");
        fs::create_dir(&entry).unwrap();
        let mut retired = managed_record("ret1", "tm/ret1");
        retired.lifecycle = crate::git_operations::ManagedLifecycle::Archived;
        retired.retirement = Some(crate::git_operations::WorktreeRetirement {
            entry_path: entry.to_str().unwrap().to_string(),
            retains_files: true,
            prepared_at_ms: 0,
        });
        retired.safety_refs = vec!["refs/recovery/worktrees/ret1-head".to_string()];
        write_managed_record(&repo, &retired);
        git(
            &repo,
            &[
                "update-ref",
                "refs/recovery/worktrees/ret1-head",
                &ancestor_tip,
            ],
        );
        // an active managed record pins its merged branch.
        let active = managed_record("act1", "tm/act1");
        git(&repo, &["branch", "-f", "tm/act1", &ancestor_tip]);
        write_managed_record(&repo, &active);

        let report = cleanup_repo_refs(&repo, &options()).unwrap();
        assert!(
            !ref_exists(&repo, "refs/heads/tm/ancestor"),
            "ancestor goes"
        );
        assert!(
            !ref_exists(&repo, "refs/heads/tm/squashed"),
            "squashed goes"
        );
        assert!(
            !ref_exists(&repo, "refs/recovery/worktrees/merged-head"),
            "merged head goes"
        );
        assert!(ref_exists(&repo, "refs/heads/tm/unique"), "unique stays");
        assert!(
            ref_exists(&repo, "refs/heads/tm/conflict"),
            "conflict stays"
        );
        assert!(
            ref_exists(&repo, "refs/heads/tm/salvage-keep"),
            "salvage stays"
        );
        assert!(
            ref_exists(&repo, "refs/heads/tm/linked"),
            "checked-out stays"
        );
        assert!(
            ref_exists(&repo, "refs/recovery/worktrees/unique-head"),
            "unique head stays"
        );
        assert!(
            ref_exists(&repo, "refs/recovery/worktrees/idx1-index"),
            "index stays"
        );
        assert!(
            ref_exists(&repo, "refs/recovery/worktrees/blobby"),
            "non-commit stays"
        );
        assert!(
            ref_exists(&repo, "refs/recovery/worktrees/ret1-head"),
            "receipt-pinned stays"
        );
        assert!(
            ref_exists(&repo, "refs/heads/tm/act1"),
            "active-record branch stays"
        );
        assert!(!squash_tip.is_empty());
        assert!(report.deleted_by_family.get("3e").unwrap_or(&0) >= &3);
    }

    #[test]
    fn stale_expected_oid_fails_the_delete() {
        let (_dir, repo) = fixture();
        let main = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["update-ref", "refs/remotes/stale/main", &main]);
        // the ref moved after the scan: the transaction must refuse it.
        let other = commit_file(&repo, "other.txt", "x\n", "other");
        git(&repo, &["update-ref", "refs/remotes/stale/main", &other]);
        let stale = vec![("refs/remotes/stale/main".to_string(), main)];
        assert!(delete_chunk(&repo, &stale).is_err());
        assert_eq!(git(&repo, &["rev-parse", "refs/remotes/stale/main"]), other);
        // the fresh oid deletes cleanly.
        let fresh = vec![("refs/remotes/stale/main".to_string(), other)];
        delete_chunk(&repo, &fresh).unwrap();
        assert!(!ref_exists(&repo, "refs/remotes/stale/main"));
    }

    #[test]
    fn dry_run_deletes_nothing() {
        let (_dir, repo) = fixture();
        let main = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["update-ref", "refs/remotes/stale/main", &main]);
        let options = RefCleanupOptions {
            dry_run: true,
            ..options()
        };
        let report = cleanup_repo_refs(&repo, &options).unwrap();
        assert!(report.dry_run);
        assert!(report.deleted.is_empty());
        assert!(ref_exists(&repo, "refs/remotes/stale/main"));
        assert!(report.skipped_by_reason.contains_key("would-delete-3b"));
        assert_eq!(
            report.would_delete,
            vec!["refs/remotes/stale/main".to_string()]
        );
    }

    /// tm/in-use checked out at origin/main's tip (the fail-open shape: a
    /// listing failure must not delete the branch HEAD points at),
    /// tm/victim merged but not checked out, plus an orphan remote
    /// namespace, an archived task ref and a merged recovery head.
    fn checkout_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let (dir, repo) = fixture();
        let tip = commit_file(&repo, "landed.txt", "landed\n", "landed");
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        assert_eq!(git(&repo, &["rev-parse", "origin/main"]), tip);
        git(&repo, &["branch", "-f", "tm/victim", &tip]);
        let worktree = dir.path().join("wt-in-use");
        git(
            &repo,
            &[
                "worktree",
                "add",
                worktree.to_str().unwrap(),
                "-b",
                "tm/in-use",
                &tip,
            ],
        );
        git(&repo, &["update-ref", "refs/remotes/stale/main", &tip]);
        git(
            &repo,
            &["update-ref", "refs/recovery/worktrees/gone-head", &tip],
        );
        let blob = git_stdin(&repo, &["hash-object", "-w", "--stdin"], "done task");
        let tree = git_stdin(
            &repo,
            &["mktree"],
            &format!("100644 blob {blob}\tt-done.md\n"),
        );
        git(&repo, &["update-ref", TASK_ARCHIVE_REF, &tree]);
        git(
            &repo,
            &["update-ref", &format!("{TASKS_PREFIX}t-done"), &blob],
        );
        (dir, repo, worktree)
    }

    /// genuine listing failure, not a fabricated error: worktree list
    /// outside any repository exits nonzero.
    fn failing_lister(empty: &Path) -> impl Fn(&Path) -> Result<HashSet<String>> + '_ {
        move |_| git_lines(empty, &["worktree", "list", "--porcelain"]).map(|_| HashSet::new())
    }

    fn head_points_at(worktree: &Path) -> String {
        git(worktree, &["symbolic-ref", "HEAD"])
    }

    #[test]
    fn initial_listing_failure_fails_family_3e_closed() {
        let (dir, repo, worktree) = checkout_fixture();
        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let report = cleanup_repo_refs_with(&repo, &options(), &failing_lister(&empty)).unwrap();
        assert!(
            ref_exists(&repo, "refs/heads/tm/in-use"),
            "checked-out branch stays"
        );
        assert_eq!(
            head_points_at(&worktree),
            "refs/heads/tm/in-use",
            "HEAD intact"
        );
        assert!(
            ref_exists(&repo, "refs/heads/tm/victim"),
            "family fails, victim stays"
        );
        assert!(
            ref_exists(&repo, "refs/recovery/worktrees/gone-head"),
            "family fails, recovery stays"
        );
        assert!(
            !ref_exists(&repo, "refs/remotes/stale/main"),
            "3b still cleans"
        );
        assert!(
            !ref_exists(&repo, &format!("{TASKS_PREFIX}t-done")),
            "3d still cleans"
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.contains("cannot list checked-out branches")),
            "errors: {:?}",
            report.errors
        );
        assert!(report.skipped_by_reason.contains_key("checkout-unreadable"));
    }

    /// initial discovery healthy, the fresh pre-delete guard fails: the
    /// first listing call selects, later calls guard.
    fn fresh_failing_lister<'a>(
        empty: &'a Path,
        calls: &'a std::sync::atomic::AtomicUsize,
    ) -> impl Fn(&Path) -> Result<HashSet<String>> + 'a {
        move |repo| {
            if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                checked_out_branches(repo)
            } else {
                git_lines(empty, &["worktree", "list", "--porcelain"]).map(|_| HashSet::new())
            }
        }
    }

    #[test]
    fn fresh_listing_failure_skips_branches_keeps_deleting_others() {
        let (dir, repo, worktree) = checkout_fixture();
        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let report =
            cleanup_repo_refs_with(&repo, &options(), &fresh_failing_lister(&empty, &calls))
                .unwrap();
        assert!(
            ref_exists(&repo, "refs/heads/tm/in-use"),
            "checked-out branch stays"
        );
        assert_eq!(
            head_points_at(&worktree),
            "refs/heads/tm/in-use",
            "HEAD intact"
        );
        assert!(
            ref_exists(&repo, "refs/heads/tm/victim"),
            "unknown checkout skips the branch"
        );
        assert!(
            !ref_exists(&repo, "refs/recovery/worktrees/gone-head"),
            "non-branch refs still delete"
        );
        assert!(
            !ref_exists(&repo, "refs/remotes/stale/main"),
            "3b still cleans"
        );
        assert!(
            !ref_exists(&repo, &format!("{TASKS_PREFIX}t-done")),
            "3d still cleans"
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.contains("cannot re-list checked-out branches")),
            "errors: {:?}",
            report.errors
        );
        assert!(report.skipped_by_reason.contains_key("checkout-unreadable"));
    }
}
