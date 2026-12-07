//! Projects — the top-level product object (`plans/remote.md` §4b,
//! `plans/apps.md` §3).
//!
//! A project is **derived, never hand-created**: from a working directory
//! Team Machine resolves the git root, the repo's root commit, the current
//! branch/head, and a display name. The `scope` (the nearest-`.git`
//! basename, `src/scope.rs`) is kept as the compatibility/display field; the
//! product UI speaks `project`.
//!
//! Identity is **rename-stable**: the id keys on the repo's *root commit*
//! (plus machine), not its path — so renaming or moving the checkout keeps
//! the same `project_id` (the same idea opencode keys instances on, and what
//! `apps.md` §3 calls for). Outside a git repo we fall back to the canonical
//! cwd + machine. `git_root` / `branch` / `head` ride along as current-state
//! fields, not identity.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::session::SessionRecord;

const DERIVE_CACHE_TTL: Duration = Duration::from_secs(2);
/// wrapper startup walks the same non-repo cwd several times. remember the
/// miss briefly there; the daemon does not, so a later git init stays visible.
const STARTUP_NEGATIVE_DERIVE_TTL: Duration = Duration::from_secs(30);

/// How long configured project rows stay fresh. Derivation shells out to Git
/// once per exact path, and branch metadata rarely needs sub-second refreshes.
const CONFIGURED_PROJECTS_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProjectDeriveCacheKey {
    canonical_cwd: String,
    machine_id: Option<String>,
}

#[derive(Debug, Clone)]
struct CachedProjectRecord {
    project: ProjectRecord,
    expires_at: Instant,
}

fn derive_cache() -> &'static Mutex<HashMap<ProjectDeriveCacheKey, CachedProjectRecord>> {
    static CACHE: OnceLock<Mutex<HashMap<ProjectDeriveCacheKey, CachedProjectRecord>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A derived project. Sessions, local servers, summaries, and diffs all
/// group under one of these (`remote.md` §4b — canonical shape).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct ProjectRecord {
    pub project_id: String,
    /// durable daemon-assigned palette slot. clients render this replicated
    /// value directly; they never derive a color from project order or path.
    pub color_slot: i16,
    /// Machine the project lives on. `None` reads as "this machine",
    /// matching [`SessionRecord::machine_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    /// Display name — repo basename, else cwd basename.
    pub name: String,
    /// Canonical working directory the project was derived from.
    pub cwd: String,
    /// git toplevel, or `None` outside a work tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_root: Option<String>,
    /// The repo's first (parentless) commit — the rename-stable identity
    /// anchor. `None` outside git / before the first commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_commit: Option<String>,
    /// Current branch (`None` outside git or in detached HEAD).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Current HEAD commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// The Team Machine scope (nearest-`.git` basename) — compatibility field.
    pub scope: String,
}

impl ProjectRecord {
    /// Derive a project from a working directory. Best-effort: git lookups
    /// that fail (not a repo, repo on another machine the coordinator can't
    /// see) leave the git fields `None` and the id falls back to cwd+machine.
    pub fn derive(cwd: &Path, machine_id: Option<&str>) -> ProjectRecord {
        let canonical = std::fs::canonicalize(cwd)
            .unwrap_or_else(|_| cwd.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let key = ProjectDeriveCacheKey {
            canonical_cwd: canonical.clone(),
            machine_id: machine_id.map(str::to_string),
        };
        let now = Instant::now();

        if let Some(project) = derive_cache()
            .lock()
            .expect("project derive cache")
            .get(&key)
            .filter(|entry| entry.expires_at > now)
            .map(|entry| entry.project.clone())
        {
            return project;
        }

        let project = Self::derive_uncached(cwd, machine_id, canonical);
        // a failed git read is not a durable non-git identity. local launch
        // and placement must see the next successful read without a cache wait.
        if !project.has_git_identity() {
            if crate::diag::in_startup_progress() {
                let mut cache = derive_cache().lock().expect("project derive cache");
                let fresh_at = Instant::now();
                cache.retain(|_, entry| entry.expires_at > fresh_at);
                cache.insert(
                    key,
                    CachedProjectRecord {
                        project: project.clone(),
                        expires_at: fresh_at + STARTUP_NEGATIVE_DERIVE_TTL,
                    },
                );
            }
            return project;
        }
        let mut cache = derive_cache().lock().expect("project derive cache");
        let expires_at = Instant::now() + DERIVE_CACHE_TTL;
        cache.retain(|_, entry| entry.expires_at > now);
        cache.insert(
            key,
            CachedProjectRecord {
                project: project.clone(),
                expires_at,
            },
        );
        project
    }

    /// a configured-inventory row for a checkout Git could not read: present on
    /// disk, no git_root and no root_commit. the picker lists it as unreadable;
    /// placement and catalogs must not treat it as a usable project. only
    /// meaningful for rows from the configured inventory, since a plain
    /// directory derived from a request cwd has the same shape.
    pub fn is_unreadable_checkout(&self) -> bool {
        self.git_root.is_none() && self.root_commit.is_none()
    }

    fn has_git_identity(&self) -> bool {
        self.git_root.is_some() && self.root_commit.is_some() && self.head.is_some()
    }

    /// Derive the repository-level row shown in project inventory. Sessions in
    /// linked worktrees still belong to the primary checkout's project card;
    /// the separate worktree rows retain their own paths and branches.
    pub fn derive_for_inventory(cwd: &Path, machine_id: Option<&str>) -> ProjectRecord {
        let project = Self::derive(cwd, machine_id);
        let Some(git_root) = project.git_root.as_deref() else {
            return project;
        };
        let Some(primary) = crate::git::primary_worktree(Path::new(git_root)) else {
            return project;
        };
        if primary == Path::new(git_root) {
            return project;
        }
        Self::derive(&primary, machine_id)
    }

    fn derive_uncached(cwd: &Path, machine_id: Option<&str>, canonical: String) -> ProjectRecord {
        // daemon principals resolve from the non-git state directory on every
        // request. check the checkout on disk before starting git: negative git
        // reads are uncached, and slow children otherwise delay authentication.
        // recheck each time so a later git init is visible immediately.
        // each step reports to a launching parent's progress log, so a slow
        // checkout names the step instead of reading as one silent stall.
        let in_git =
            crate::diag::startup_operation("project_git_marker", Path::new(&canonical), || {
                crate::scope::in_git_project(Path::new(&canonical))
            });
        let mut git_root = in_git
            .then(|| {
                crate::diag::startup_operation("project_git_toplevel", cwd, || {
                    crate::git::toplevel(cwd)
                })
            })
            .flatten();
        // the marker exists but git could not read the checkout: a stall or
        // a sick repo, not a non-repo. one retry before answering without
        // git; failures are uncached, so this re-runs the read.
        if git_root.is_none() && in_git {
            git_root = crate::diag::startup_operation("project_git_toplevel", cwd, || {
                crate::git::toplevel(cwd)
            });
        }
        let root_commit = git_root.as_deref().and_then(|root| {
            crate::diag::startup_operation("project_git_root_commit", root, || {
                crate::git::root_commit(root)
            })
        });
        let branch = git_root.as_deref().and_then(|root| {
            crate::diag::startup_operation("project_git_branch", root, || crate::git::branch(root))
        });
        let head = git_root.as_deref().and_then(|root| {
            crate::diag::startup_operation("project_git_head", root, || crate::git::head(root))
        });

        // name: repo basename, else cwd basename.
        let name = git_root
            .as_deref()
            .or_else(|| Some(Path::new(&canonical)))
            .and_then(|p| Path::new(p).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "_".to_string());

        let scope =
            crate::diag::startup_operation("project_scope", cwd, || crate::scope::resolve(cwd));

        let project_id = project_id(root_commit.as_deref(), &canonical, machine_id);

        ProjectRecord {
            color_slot: color_slot_for_project_id(&project_id),
            project_id,
            machine_id: machine_id.map(str::to_string),
            name,
            cwd: canonical,
            git_root: git_root.map(|p| p.to_string_lossy().into_owned()),
            root_commit,
            branch,
            head,
            scope,
        }
    }

    /// true when this derived record should appear in the project inventory.
    /// a session launched from `/` is not a project: it has no git root and no
    /// basename, so surfacing it produces the junk `_` picker row. A non-git
    /// checkout under a system scratch root (sandbox-eval dirs like
    /// `/private/tmp/sb-eval/a1`, `mktemp` scratch) is throwaway, never a real
    /// project — keep it out of the picker too.
    pub fn belongs_in_inventory(&self) -> bool {
        if self.git_root.is_none() && under_temp_root(&self.cwd) {
            return false;
        }
        self.git_root.is_some() || Path::new(&self.cwd).file_name().is_some()
    }
}

/// System scratch roots whose contents are ephemeral. `cwd` is canonicalized in
/// [`ProjectRecord::derive`], so macOS' `/tmp` → `/private/tmp` and
/// `$TMPDIR` → `/private/var/folders/…` already; both spellings are listed so a
/// non-canonical caller is covered too.
fn under_temp_root(cwd: &str) -> bool {
    const TEMP_ROOTS: &[&str] = &[
        "/tmp/",
        "/private/tmp/",
        "/var/folders/",
        "/private/var/folders/",
    ];
    TEMP_ROOTS.iter().any(|root| cwd.starts_with(root))
}

/// Cross-machine project identity: the repo's **root commit** plus the caller
/// cwd's **path inside the repo**. This is the one definition shared by
/// capacity placement (`src/placement.rs`, `src/serve.rs`) and the mobile
/// machine picker (`gui/interface/tm/mobile/machinePicker.ts`, which matches
/// projects across machines by shared `root_commit`): both sides read the
/// same project-row fields (`root_commit` for identity, `git_root`/`cwd`
/// for the checkout path). `docs/placement.md` states the rule and names
/// the remaining picker/placement disagreements.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct ProjectIdentity {
    pub root_commit: String,
    /// Repo-relative path from the toplevel to the caller cwd, `""` at the
    /// root. Always `""` when the caller cwd is inside a linked worktree: a
    /// worktree cwd maps to the peer's primary checkout unless the peer
    /// holds that same path as a checkout of the same project.
    pub relpath: String,
    /// The caller cwd was inside a linked worktree (toplevel != primary).
    pub from_worktree: bool,
}

/// One machine's own absolute checkout for a [`ProjectIdentity`]: the cwd a
/// spawn should run in there, plus the checkout root (the relpath may not
/// exist on a peer whose branch never created that subdir).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedCheckout {
    pub cwd: PathBuf,
    pub root: PathBuf,
    pub has_git: bool,
}

impl ProjectIdentity {
    /// Derive the identity of `cwd`. `None` outside a repo or before the
    /// first commit (no root commit): such a cwd has no cross-machine
    /// identity and only ever matches by literal path.
    pub fn derive(cwd: &Path) -> Option<Self> {
        let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let toplevel = crate::git::toplevel(&canonical)?;
        let root_commit = crate::git::root_commit(&toplevel)?;
        let from_worktree =
            crate::git::primary_worktree(&toplevel).is_some_and(|primary| primary != toplevel);
        let relpath = if from_worktree {
            String::new()
        } else {
            canonical
                .strip_prefix(&toplevel)
                .ok()?
                .to_string_lossy()
                .into_owned()
        };
        Some(ProjectIdentity {
            root_commit,
            relpath,
            from_worktree,
        })
    }

    /// The project id a checkout of this project has on `machine_id`: the
    /// root-commit id `ProjectRecord::derive` gives any git checkout there,
    /// without reading a path that may exist only on that machine.
    pub fn project_id_on(&self, machine_id: Option<&str>) -> String {
        project_id(Some(&self.root_commit), "", machine_id)
    }

    /// Map this identity onto one machine's project inventory: that
    /// machine's own absolute cwd for the same project. Reads only the
    /// project-row fields (`root_commit`, `git_root`, `cwd`) — the same
    /// fields the picker reads from the Zero project rows. First checkout
    /// with a matching root commit wins.
    pub fn map_checkout(&self, projects: &[ProjectRecord]) -> Option<MappedCheckout> {
        let project = projects
            .iter()
            .find(|project| project.root_commit.as_deref() == Some(self.root_commit.as_str()))?;
        let root = PathBuf::from(project.git_root.as_deref().unwrap_or(&project.cwd));
        let cwd = if self.relpath.is_empty() {
            root.clone()
        } else {
            root.join(&self.relpath)
        };
        Some(MappedCheckout {
            cwd,
            root,
            has_git: project.git_root.is_some(),
        })
    }
}

/// Map a spawn's cwd onto this machine's own checkout of the same
/// project (root commit + path inside the repo — the same identity placement
/// and the picker match on). The caller's identity is authoritative: when it
/// does not resolve to a checkout here, the launch is refused. The
/// home-relative mapping the caller applied never stands in for a missing
/// project — the same relative path on the target can be a different checkout
/// (most of the fleet shares one user home), and a wrong launch is worse than
/// a refusal. Only a caller without an identity (a cwd outside a repo, or an
/// older binary) keeps the home-relative behavior.
pub(crate) fn map_spawn_cwd_onto_local_checkout(
    cwd: Option<PathBuf>,
    identity: Option<&crate::projects::ProjectIdentity>,
) -> Result<Option<PathBuf>> {
    let Some(identity) = identity else {
        return Ok(cwd);
    };
    // linked worktrees retain their execution directory. primary launches
    // use the configured checkout, even while a retained original exists.
    let own = cwd
        .as_deref()
        .filter(|path| path.is_dir())
        .and_then(crate::projects::ProjectIdentity::derive)
        .filter(|own| own.root_commit == identity.root_commit);
    if own.as_ref().is_some_and(|own| own.from_worktree) {
        return Ok(cwd);
    }
    let machine = crate::machine::this_machine_id();
    // the cached inventory can lack a present checkout whose git read timed out
    // on a busy host. read the roots once more, uncached, before concluding the
    // project is absent.
    let cached = configured_projects(machine.as_deref());
    let fresh = || {
        let roots = configured_project_roots().unwrap_or_default();
        projects_from_paths(&roots, machine.as_deref(), RootScan::Lenient)
            .map(|(projects, _)| projects)
            .unwrap_or_default()
    };
    let mut proof = ClaimedRootDiagnostic::default();
    let mapped = ProjectIdentity::map_checkout(identity, &cached)
        .or_else(|| ProjectIdentity::map_checkout(identity, &fresh()))
        .or_else(|| checkout_proving_claimed_root(identity, &mut proof));
    if let Some(mapped) = mapped {
        if mapped.cwd.is_dir() {
            return Ok(Some(mapped.cwd));
        }
        // the repo-relative subdir may not exist on this checkout's branch;
        // stay in the project rather than failing the spawn.
        if mapped.root.is_dir() {
            return Ok(Some(mapped.root));
        }
    }
    // a project with no configured inventory retains its literal checkout.
    if own.is_some() {
        return Ok(cwd);
    }
    let root = identity
        .root_commit
        .get(..12)
        .unwrap_or(&identity.root_commit);
    let diagnostic = mapping_refusal_diagnostic(identity, cwd.as_deref(), &proof);
    if proof.timed_out {
        return Err(ClaimedRootPending(format!(
            "project root {root} proof pending; mapping_refusal={diagnostic}"
        ))
        .into());
    }
    if proof.unreadable {
        bail!(
            "a checkout of the project (root {root}) on this machine could not be read, so it is not proven absent; retry the launch; mapping_refusal={diagnostic}"
        );
    }
    bail!("no checkout of the project (root {root}) on this machine; mapping_refusal={diagnostic}")
}

#[derive(Debug)]
pub(crate) struct ClaimedRootPending(pub(crate) String);

impl std::fmt::Display for ClaimedRootPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClaimedRootPending {}

/// a configured checkout whose root-history scan keeps hitting Git's read
/// deadline (a cold or loaded volume, a repository with thousands of packs) is
/// present, not absent. the caller already names the root commit it wants, so
/// ask Git the narrower questions that claim implies: that commit is a
/// parentless commit reachable from a local or remote branch. repositories
/// can have multiple roots, but an unrelated fetched object alone does not
/// establish this checkout's identity.
fn checkout_proving_claimed_root(
    identity: &ProjectIdentity,
    diagnostic: &mut ClaimedRootDiagnostic,
) -> Option<MappedCheckout> {
    let claimed = identity.root_commit.as_str();
    // the claim arrives from a peer and becomes a Git argument.
    if !(claimed.len() == 40 || claimed.len() == 64)
        || !claimed.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let roots = configured_project_roots().ok()?;
    roots
        .iter()
        .filter(|raw| !raw.trim().is_empty())
        .find_map(|raw| {
            let path = PathBuf::from(crate::paths::expand_home(raw));
            if !path.is_dir() {
                return None;
            }
            let toplevel = crate::git::toplevel_observed(&path, &mut |result| {
                diagnostic.observe("toplevel", &path, &["rev-parse", "--show-toplevel"], result);
            })?;
            let root = crate::git::primary_worktree_observed(&toplevel, &mut |result| {
                diagnostic.observe(
                    "primary",
                    &toplevel,
                    &["worktree", "list", "--porcelain"],
                    result,
                );
            })
            .unwrap_or(toplevel);
            let args = ["cat-file", "commit", claimed];
            let commit = crate::git::git_output(&root, &args);
            diagnostic.observe("commit", &root, &args, &commit);
            let commit = commit.ok()?;
            if !commit.status.success() {
                return None;
            }
            // header lines end at the first blank line; a parent line there means
            // the claimed commit is not a root.
            let header = String::from_utf8_lossy(&commit.stdout);
            if header
                .lines()
                .take_while(|line| !line.is_empty())
                .any(|line| line.starts_with("parent "))
            {
                diagnostic.record(
                    "commit",
                    &root,
                    &args,
                    Some(commit.status),
                    "claimed commit has parents",
                );
                return None;
            }
            let contains = format!("--contains={claimed}");
            let args = [
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                &contains,
                "refs/heads",
                "refs/remotes",
            ];
            let refs = crate::git::git_output(&root, &args);
            diagnostic.observe("branch", &root, &args, &refs);
            let refs = refs.ok()?;
            if !refs.status.success() {
                return None;
            }
            if refs.stdout.iter().all(u8::is_ascii_whitespace) {
                diagnostic.record(
                    "branch",
                    &root,
                    &args,
                    Some(refs.status),
                    "claimed root is not reachable from a local or remote branch",
                );
                return None;
            }
            let root = std::fs::canonicalize(&root).unwrap_or(root);
            let cwd = if identity.relpath.is_empty() {
                root.clone()
            } else {
                root.join(&identity.relpath)
            };
            Some(MappedCheckout {
                cwd,
                root,
                has_git: true,
            })
        })
}

// keep facts in the error itself: receipts retain it, and some consumers display
// only the outer message. this seam cannot know the original caller cwd, home,
// implicit-selection flags or caller build, so none are inferred here.
fn mapping_refusal_diagnostic(
    identity: &ProjectIdentity,
    cwd: Option<&Path>,
    proof: &ClaimedRootDiagnostic,
) -> String {
    let build = crate::build_info::current();
    serde_json::json!({
        "claimed_root_proof": {
            "failures": proof.failures,
            "omitted_failures": proof.omitted,
        },
        "project": {
            "root_commit": diagnostic_fact(&identity.root_commit),
            "relpath": diagnostic_fact(&identity.relpath),
            "from_worktree": identity.from_worktree,
        },
        "mapper_input_cwd": cwd.map(|path| diagnostic_fact(&path.to_string_lossy())),
        "executor_cwd": std::env::current_dir().ok().map(|path| diagnostic_fact(&path.to_string_lossy())),
        "executor_build": {
            "git_sha": diagnostic_fact(&build.git_sha),
            "git_dirty": (build.git_sha != "unknown").then_some(build.git_dirty),
            "build_time": diagnostic_fact(&build.build_time),
            "source_cwd": diagnostic_fact(&build.source_cwd),
        },
    })
    .to_string()
}

// bound retained failures and each text fact. never retain commit contents or
// rerun Git for diagnostics: report the result observed at the proof boundary.
#[derive(Default)]
struct ClaimedRootDiagnostic {
    failures: Vec<serde_json::Value>,
    omitted: usize,
    // git never answered (deadline, spawn or wait error). a checkout that
    // could not be read is not a checkout that is absent.
    unreadable: bool,
    timed_out: bool,
}

impl ClaimedRootDiagnostic {
    fn observe(
        &mut self,
        stage: &str,
        path: &Path,
        args: &[&str],
        result: &Result<std::process::Output>,
    ) {
        match result {
            Err(error) => {
                self.unreadable = true;
                self.timed_out |= error.is::<crate::git::MetadataTimeout>();
                self.record(stage, path, args, None, &format!("{error:#}"))
            }
            Ok(output) if !output.status.success() => self.record(
                stage,
                path,
                args,
                Some(output.status),
                &String::from_utf8_lossy(&output.stderr),
            ),
            Ok(_) => {}
        }
    }

    fn record(
        &mut self,
        stage: &str,
        path: &Path,
        args: &[&str],
        status: Option<std::process::ExitStatus>,
        error: &str,
    ) {
        if self.failures.len() == 16 {
            self.omitted += 1;
            return;
        }
        self.failures.push(serde_json::json!({
            "stage": stage,
            "path": diagnostic_fact(&path.to_string_lossy()),
            "command": diagnostic_fact(&format!("git {args:?}")),
            "status": status.map(|status| status.to_string()),
            "error": diagnostic_fact(error),
        }));
    }
}

fn diagnostic_fact(value: &str) -> serde_json::Value {
    let mut end = value.len().min(4096);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    serde_json::json!({ "value": &value[..end], "truncated": end != value.len() })
}

/// Compute the stable project id. Keyed on the **root commit + machine**
/// when in a repo (rename-stable: moving the checkout keeps the id), else on
/// the **canonical cwd + machine**. The machine dimension keeps two clones
/// of the same repo on different machines distinct (`remote.md` §4b).
fn project_id(root_commit: Option<&str>, canonical_cwd: &str, machine_id: Option<&str>) -> String {
    let machine = machine_id.unwrap_or("local");
    let key = match root_commit {
        Some(commit) => format!("git\0{commit}\0{machine}"),
        None => format!("cwd\0{canonical_cwd}\0{machine}"),
    };
    format!("proj-{}", crate::session_id::base36(fnv1a(key.as_bytes())))
}

/// number of project accent slots shared by the daemon and GUI palette.
pub const PROJECT_COLOR_SLOT_COUNT: u64 = 8;

/// stable initial assignment for a canonical daemon-owned project id. the
/// assigned value is persisted on the project row and preserved by upserts;
/// this function is also the deterministic migration for pre-slot rows.
pub fn color_slot_for_project_id(project_id: &str) -> i16 {
    (fnv1a(project_id.as_bytes()) % PROJECT_COLOR_SLOT_COUNT) as i16
}

/// FNV-1a 64-bit — a small, well-defined, stable hash (no dependency, no
/// version drift, unlike `std::hash::Hash`).
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Build the project inventory from a set of sessions: derive local session
/// projects from cwd/root commit and dedupe by `project_id`. A project's
/// `machine_id` comes from the session that surfaced it, so remote
/// (peer-mirrored) sessions yield projects tagged to their own machine.
///
/// Remote sessions keep their owner-computed `project_id` when present because
/// a coordinator may not be able to resolve the peer's path locally. Local
/// persisted ids are intentionally ignored; stale records are read through the
/// current derivation so one repo cannot split into multiple project rows.
///
/// First occurrence wins, so the inventory order follows session order.
pub fn inventory(sessions: &[SessionRecord], local_machine_id: Option<&str>) -> Vec<ProjectRecord> {
    let mut out: Vec<ProjectRecord> = Vec::new();
    for session in sessions {
        let remote_session = session
            .machine_id
            .as_deref()
            .zip(local_machine_id)
            .is_some_and(|(session_machine, local_machine)| session_machine != local_machine);
        let mut project = if remote_session {
            ProjectRecord::derive(Path::new(&session.cwd), session.machine_id.as_deref())
        } else {
            ProjectRecord::derive_for_inventory(
                Path::new(&session.cwd),
                session.machine_id.as_deref(),
            )
        };
        if remote_session && let Some(project_id) = &session.project_id {
            project.project_id = project_id.clone();
            project.color_slot = color_slot_for_project_id(project_id);
        }
        if !project.belongs_in_inventory() {
            continue;
        }
        if !out.iter().any(|p| p.project_id == project.project_id) {
            out.push(project);
        }
    }
    out
}

#[derive(Debug, Clone)]
struct CachedConfiguredProjects {
    machine_id: Option<String>,
    roots: Vec<String>,
    resolved_roots: Vec<(PathBuf, Option<PathBuf>)>,
    projects: Vec<ProjectRecord>,
    expires_at: Instant,
}

fn configured_projects_cache() -> &'static Mutex<Option<CachedConfiguredProjects>> {
    static CACHE: OnceLock<Mutex<Option<CachedConfiguredProjects>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// The exact configured repository paths, as project rows.
///
/// This answers "what can this machine host a session for?" without depending
/// on history. It is the authoritative project-picker source, so sessions,
/// worktrees, and temporary dev-server paths cannot grow the inventory.
///
/// Nothing enumerates a containing directory or searches beneath a configured
/// path. Each path must resolve directly into a real Git checkout.
///
/// Blocking (`git`), so runtime callers wrap this in `spawn_blocking`. Cached
/// for [`CONFIGURED_PROJECTS_CACHE_TTL`].
pub fn configured_projects(machine_id: Option<&str>) -> Vec<ProjectRecord> {
    let Ok(roots) = configured_project_roots() else {
        return Vec::new();
    };
    let now = Instant::now();
    if let Some(hit) = configured_projects_cache()
        .lock()
        .expect("configured projects cache")
        .as_ref()
        .filter(|entry| {
            entry.expires_at > now
                && entry.machine_id.as_deref() == machine_id
                && entry.roots == roots
                && entry.resolved_roots.iter().all(|(path, resolved)| {
                    std::fs::canonicalize(path).ok().as_ref() == resolved.as_ref()
                })
        })
        .map(|entry| entry.projects.clone())
    {
        return hit;
    }

    // resolve aliases before deriving rows so an in-flight retarget also
    // invalidates this entry on the next read. warm reads make no git calls.
    let resolved_roots = roots
        .iter()
        .filter(|raw| !raw.trim().is_empty())
        .map(|raw| {
            let path = PathBuf::from(crate::paths::expand_home(raw));
            let resolved = std::fs::canonicalize(&path).ok();
            (path, resolved)
        })
        .collect();
    let (projects, cacheable) =
        projects_from_paths(&roots, machine_id, RootScan::Lenient).unwrap_or_default();

    // missing roots are checked by canonicalization above. unreadable metadata
    // on a present root must be read again, never retained as a missing project.
    *configured_projects_cache()
        .lock()
        .expect("configured projects cache") = cacheable.then(|| CachedConfiguredProjects {
        machine_id: machine_id.map(str::to_string),
        roots,
        resolved_roots,
        projects: projects.clone(),
        expires_at: Instant::now() + CONFIGURED_PROJECTS_CACHE_TTL,
    });
    projects
}

/// The bootstrap inventory read. A bad config, unreadable path, or checkout
/// that Git cannot inspect fails instead of looking like an authoritative
/// smaller project list.
pub(crate) fn configured_projects_complete(machine_id: Option<&str>) -> Result<Vec<ProjectRecord>> {
    configured_projects_from_global_engine(machine_id, RootScan::Complete)
}

/// The configured projects checked out on this machine. A light machine need
/// not hold every configured repository, and a lane it does not hold cannot be
/// read here, so readers of local lanes skip absent roots; config errors still
/// fail.
pub(crate) fn configured_projects_present(machine_id: Option<&str>) -> Result<Vec<ProjectRecord>> {
    configured_projects_from_global_engine(machine_id, RootScan::Present)
}

/// the configured projects Git can read here, for callers whose own work does
/// not depend on every project. a root that is absent, unreadable or rejected
/// by Git is skipped with a note on stderr naming it and Git's reason, so a
/// stale mount or an ownership dispute in one project cannot hold the caller.
pub(crate) fn configured_projects_reachable(
    machine_id: Option<&str>,
) -> Result<Vec<ProjectRecord>> {
    configured_projects_from_global_engine(machine_id, RootScan::Reachable)
}

/// resolve a known tree against configuration without requiring unrelated
/// checkouts to be healthy. the caller runs on the machine owning the path.
pub(crate) fn configured_project_for_path(
    path: &Path,
    machine_id: Option<&str>,
) -> Result<ProjectRecord> {
    let inventory = ProjectRecord::derive_for_inventory(path, machine_id);
    let Some(root) = inventory.git_root else {
        // a tree linked to a bare repository is a worktree, but has no primary
        // checkout to name its configured project
        if let Some(bare) =
            crate::git::toplevel(path).and_then(|_| crate::git::primary_worktree(path))
        {
            bail!(
                "source is linked to bare repository {}; only trees of a configured project's checkout can be adopted",
                bare.display()
            );
        }
        // the refusal must carry git's own reason: a stalled volume
        // (rev-parse past its deadline), an ownership dispute, and a plain
        // directory all read the same `.git`-present shape, and the adopter
        // cannot tell them apart from this line alone.
        bail!(
            "source is not a Git worktree: {}",
            rejection_reason(path, &["rev-parse", "--show-toplevel"])
        );
    };
    let primary = std::fs::canonicalize(root)?;
    let configured = crate::config_engine::runtime_global_engine()
        .context("load configured projects")?
        .projects
        .roots
        .into_iter()
        .map(|root| {
            let path = crate::paths::expand_home(&root.to_string_lossy());
            ProjectRecord::derive_for_inventory(Path::new(&path), machine_id)
        })
        .find(|project| {
            project
                .git_root
                .as_deref()
                .and_then(|root| std::fs::canonicalize(root).ok())
                .as_ref()
                == Some(&primary)
        });
    if let Some(project) = configured {
        return Ok(project);
    }
    // a repository cloned after the last configuration still owns the trees
    // this machine's own launch created in its ledger, so such a tree can be
    // adopted; a tree without a ledger record needs the project configured.
    let tree = std::fs::canonicalize(path)?;
    let recorded = crate::git_operations::list_managed_for_repo(&primary)
        .unwrap_or_default()
        .into_iter()
        .any(|managed| {
            std::fs::canonicalize(&managed.canonical_path).is_ok_and(|recorded| recorded == tree)
        });
    if recorded {
        return Ok(ProjectRecord::derive_for_inventory(&primary, machine_id));
    }
    bail!("source repository is not a configured project on this machine")
}

fn configured_projects_from_global_engine(
    machine_id: Option<&str>,
    scan: RootScan,
) -> Result<Vec<ProjectRecord>> {
    projects_from_paths(&configured_project_roots()?, machine_id, scan)
        .map(|(projects, _)| projects)
}

fn configured_project_roots() -> Result<Vec<String>> {
    Ok(crate::config_engine::runtime_global_engine()
        .context("load configured projects")?
        .projects
        .roots
        .into_iter()
        .map(|root| root.to_string_lossy().into_owned())
        .collect())
}

/// how a configured root that cannot be read is treated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RootScan {
    /// any unreadable, invalid or absent root fails.
    Complete,
    /// an absent checkout is skipped; a root that is present but unreadable,
    /// not a directory or rejected by Git fails, since it may hold task lanes.
    Present,
    /// the project picker: every bad root is skipped.
    Lenient,
    /// like `Lenient`, for a command that can proceed without the root: each
    /// root skipped is named on stderr with the reason.
    Reachable,
}

/// why Git will not identify `path`, read again so the answer is current rather
/// than the cached miss that sent the caller here.
fn rejection_reason(path: &Path, args: &[&str]) -> String {
    match crate::git::git_output(path, args) {
        Err(error) => format!("git {args:?}: {error:#}"),
        Ok(out) if out.status.success() => {
            format!(
                "git {args:?} answers now; the first read was transient, so run the command again"
            )
        }
        Ok(out) => format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

type KnownCheckouts = HashMap<(PathBuf, Option<String>), ProjectRecord>;

/// the last row each configured root read with a full git identity. a root
/// commit and checkout root never change for a checkout that is still there,
/// but every git read has a short deadline, so a loaded host or a slow volume
/// drops a present checkout from one scan. placement reads a published
/// snapshot while the launch check scans live: without this, the snapshot
/// advertises the checkout and the launch then refuses it as absent.
fn known_checkouts() -> &'static Mutex<KnownCheckouts> {
    static KNOWN: OnceLock<Mutex<KnownCheckouts>> = OnceLock::new();
    KNOWN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// remember a fully read root, and keep the remembered identity when a read of
/// a root that is still a checkout on disk came back without one. the
/// picker-style scans tolerate bad roots; the strict scans keep failing loudly.
fn retain_checkout_identity(
    project: ProjectRecord,
    path: &Path,
    machine_id: Option<&str>,
    scan: RootScan,
) -> ProjectRecord {
    let key = (path.to_path_buf(), machine_id.map(str::to_string));
    let mut known = known_checkouts().lock().expect("known checkouts");
    if project.has_git_identity() {
        known.insert(key, project.clone());
        return project;
    }
    if !matches!(scan, RootScan::Lenient | RootScan::Reachable) {
        return project;
    }
    match known.get(&key) {
        Some(last)
            if last
                .git_root
                .as_deref()
                .is_some_and(|root| Path::new(root).join(".git").exists())
                && std::fs::canonicalize(path).ok().as_deref() == Some(Path::new(&last.cwd)) =>
        {
            last.clone()
        }
        _ => project,
    }
}

fn projects_from_paths(
    paths: &[String],
    machine_id: Option<&str>,
    scan: RootScan,
) -> Result<(Vec<ProjectRecord>, bool)> {
    let mut out: Vec<ProjectRecord> = Vec::new();
    let mut cacheable = true;
    for raw in paths.iter().filter(|path| !path.trim().is_empty()) {
        let path = PathBuf::from(crate::paths::expand_home(raw));
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                let absent = error.kind() == std::io::ErrorKind::NotFound;
                if scan == RootScan::Complete || (scan == RootScan::Present && !absent) {
                    return Err(error)
                        .with_context(|| format!("inspect configured project {}", path.display()));
                }
                cacheable &= absent;
                if scan == RootScan::Reachable && !absent {
                    eprintln!("skipping configured project {}: {error}", path.display());
                }
                continue;
            }
        };
        if !metadata.is_dir() {
            if !matches!(scan, RootScan::Lenient | RootScan::Reachable) {
                bail!("configured project is not a directory: {}", path.display());
            }
            if scan == RootScan::Reachable {
                eprintln!(
                    "skipping configured project {}: not a directory",
                    path.display()
                );
            }
            cacheable = false;
            continue;
        }

        let mut project = ProjectRecord::derive_for_inventory(&path, machine_id);
        cacheable &= project.has_git_identity();
        project = retain_checkout_identity(project, &path, machine_id, scan);
        if project.git_root.is_none() {
            match scan {
                // the picker keeps a configured root whose `.git` is on disk but
                // which Git could not read in time, so it reads "unreadable" and
                // not "no checkout". the row carries no git_root or root_commit
                // (the id is path-keyed), so it maps no launch and the strict
                // scans below still refuse it.
                RootScan::Lenient => {
                    if crate::scope::in_git_project(Path::new(&project.cwd))
                        && !out.iter().any(|row| row.project_id == project.project_id)
                    {
                        out.push(project);
                    }
                }
                RootScan::Reachable => eprintln!(
                    "skipping configured project {}: {}",
                    path.display(),
                    rejection_reason(&path, &["rev-parse", "--show-toplevel"])
                ),
                RootScan::Complete | RootScan::Present => bail!(
                    "git rejected configured project {}: {}",
                    path.display(),
                    rejection_reason(&path, &["rev-parse", "--show-toplevel"])
                ),
            }
        } else if !out.iter().any(|row| row.project_id == project.project_id) {
            out.push(project);
        }
    }
    Ok((out, cacheable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::process::Command;

    fn git(repo: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git")
            .status
            .success();
        assert!(ok, "git {args:?} failed");
    }

    fn init_repo(repo: &Path) {
        init_repo_seeded(repo, "hi\n");
    }

    #[test]
    fn a_tree_of_a_bare_repository_names_why_it_cannot_be_adopted() {
        let root = tempfile::tempdir().unwrap();
        let seed = root.path().join("seed");
        let bare = root.path().join("source.git");
        let tree = root.path().join("tree");
        std::fs::create_dir_all(&seed).unwrap();
        init_repo(&seed);
        git(
            root.path(),
            &[
                "clone",
                "-q",
                "--bare",
                seed.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        git(
            &bare,
            &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
        );
        let error = configured_project_for_path(&tree, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("bare repository"), "{error}");
        let plain = root.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let error = configured_project_for_path(&plain, None)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("source is not a Git worktree: "),
            "{error}"
        );
        // the refusal carries git's own reason, so an adopter can tell a
        // plain directory from a stall or an ownership dispute.
        assert!(error.contains("not a git repository"), "{error}");
    }

    /// `project_id` keys on the repo's root commit, so two fixture repos with
    /// byte-identical seed commits (same content, message, author, second)
    /// legitimately collapse to one project. Any test that wants N distinct
    /// projects must seed them distinctly.
    fn init_repo_seeded(repo: &Path, seed: &str) {
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["config", "user.email", "t@t.test"]);
        git(repo, &["config", "user.name", "T"]);
        git(repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), seed).unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", "seed"]);
    }

    fn inventory_session(
        id: &str,
        cwd: &Path,
        machine_id: Option<&str>,
        project_id: Option<&str>,
    ) -> SessionRecord {
        SessionRecord {
            execution_target: None,
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            tier_authority: None,
            compact_at_override: None,
            compact_at: None,
            finish_notice_muted: false,
            id: id.to_string(),
            machine_id: machine_id.map(str::to_string),
            project_id: project_id.map(str::to_string),
            worktree_id: None,
            wrapper_pid: None,
            pid: 42,
            command: vec!["codex".to_string()],
            cwd: cwd.to_string_lossy().into_owned(),
            scope: "project".to_string(),
            harness: crate::harness::Harness::Codex,
            kind: crate::session::SessionKind::Worker,
            headless: false,
            wrapper_protocol_version: Some(crate::session::WRAPPER_PROTOCOL_CURRENT),
            build_sha_short: Some("test-build".to_string()),
            build_dirty: false,
            agent: None,
            permissions: Some("global:test".to_string()),
            permission_override: None,
            authorization_token_hash: None,
            runner: None,
            runner_mode: None,
            runner_options: std::collections::BTreeMap::new(),
            runner_schema: None,
            agent_commands: Vec::new(),
            config_revision: None,
            launch_receipt: None,
            config_context: None,
            lifecycle_managed: false,
            roster_hidden: Some(false),
            team_run_id: None,
            parent_id: None,
            spawner_id: None,
            has_launched_worker: false,
            workflow: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            chat_controls: Default::default(),
            state: crate::state::State::Running,
            input_ready_at_ms: None,
            awaiting_answer: false,
            pending_question: None,
            provider_limit_wedge: None,
            awaiting_since_ms: None,
            latest_summary: None,
            activity_status: None,
            last_action: None,
            last_action_ts_ms: None,
            last_agent_message_ts_ms: None,
            title: None,
            slug: None,
            slug_pinned: false,
            harness_session_id: None,
            claude_session_uuids: Vec::new(),
            model: None,
            effort: None,
            privilege_origin: None,
            launch_actor_kind: None,
            started_at_ms: 1,
            last_state_change_ms: 1,
            socket_path: PathBuf::from(format!("{id}.sock")),
            pty_log_path: PathBuf::from(format!("{id}.pty.log")),
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: PathBuf::from(format!("{id}.events.jsonl")),
            summary_path: PathBuf::from(format!("{id}.summaries.jsonl")),
            exited_at_ms: None,
            terminal_detached_at_ms: None,
            exit_code: None,
            exit_reason: None,
            startup_failed: false,
            claude_config_dir: None,
            provider_env: BTreeMap::new(),
            launch_account: None,
            finished_at_ms: None,
            finish_grace_ms: None,
            finish_backstop: false,
            finish_notified_at_ms: None,
            finish_result: None,
            finish_refusal: None,
            launch_token: None,
        }
    }

    #[test]
    fn id_is_rename_stable_and_subdir_stable() {
        let dir = tempfile::tempdir().expect("tempdir");
        init_repo(dir.path());
        // a nested cwd inside the same repo derives the SAME project id
        // (keyed on the root commit, not the path).
        let sub = dir.path().join("src/deep");
        std::fs::create_dir_all(&sub).unwrap();

        let root = ProjectRecord::derive(dir.path(), Some("mc-1"));
        let nested = ProjectRecord::derive(&sub, Some("mc-1"));
        assert_eq!(root.project_id, nested.project_id, "subdir → same project");
        assert_eq!(
            root.color_slot, nested.color_slot,
            "subdir → same durable color slot"
        );

        // a different machine → a different id for the same repo.
        let other_machine = ProjectRecord::derive(dir.path(), Some("mc-2"));
        assert_ne!(root.project_id, other_machine.project_id);
    }

    #[test]
    fn identity_maps_a_clone_at_a_different_path_and_keeps_subdir() {
        let home_a = tempfile::tempdir().expect("tempdir");
        let home_b = tempfile::tempdir().expect("tempdir");
        let repo_a = home_a.path().join("repo");
        std::fs::create_dir_all(&repo_a).unwrap();
        init_repo(&repo_a);
        // a clone shares the root commit at a different absolute path.
        git(
            home_b.path(),
            &[
                "clone",
                "-q",
                repo_a.to_str().unwrap(),
                home_b.path().join("repo").to_str().unwrap(),
            ],
        );
        let repo_b = home_b.path().join("repo");

        let sub = repo_a.join("src/deep");
        std::fs::create_dir_all(&sub).unwrap();
        let identity = ProjectIdentity::derive(&sub).expect("identity of repo subdir");
        assert_eq!(identity.relpath, "src/deep");
        assert!(!identity.from_worktree);

        // the peer inventory holds the peer's own checkout rows.
        let peer_project = ProjectRecord::derive(&repo_b, Some("mc-peer"));
        assert_eq!(
            peer_project.root_commit,
            ProjectRecord::derive(&repo_a, Some("mc-self")).root_commit,
            "clone shares the root commit"
        );
        let mapped = identity
            .map_checkout(std::slice::from_ref(&peer_project))
            .expect("same project maps across homes");
        // derivation canonicalizes (macOS /tmp → /private/tmp), so the
        // mapped peer path is canonical too.
        let canon_b = std::fs::canonicalize(&repo_b).unwrap();
        assert_eq!(mapped.cwd, canon_b.join("src/deep"));
        assert_eq!(mapped.root, canon_b);
        assert!(mapped.has_git);

        // an unrelated repo never maps, even at a basename-matching path.
        let other = home_b.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        init_repo_seeded(&other, "unrelated\n");
        let other_project = ProjectRecord::derive(&other, Some("mc-peer"));
        assert!(
            identity
                .map_checkout(std::slice::from_ref(&other_project))
                .is_none(),
            "unrelated root commit does not map"
        );

        // outside a repo there is no cross-machine identity.
        let plain = home_a.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(ProjectIdentity::derive(&plain).is_none());
    }

    #[test]
    fn identity_from_a_linked_worktree_maps_to_the_primary_checkout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        git(&repo, &["worktree", "add", "../linked"]);
        let linked = dir.path().join("linked");

        let identity = ProjectIdentity::derive(&linked).expect("identity inside worktree");
        assert!(identity.from_worktree);
        assert_eq!(identity.relpath, "");

        let primary_project = ProjectRecord::derive_for_inventory(&linked, Some("mc-peer"));
        let mapped = identity
            .map_checkout(std::slice::from_ref(&primary_project))
            .expect("worktree maps to primary");
        assert_eq!(
            mapped.cwd,
            std::fs::canonicalize(&repo).unwrap(),
            "worktree cwd maps to the primary checkout, never a same-named path"
        );
    }

    #[test]
    fn project_identity_survives_checkout_changes_and_preserves_owner_inventory() {
        {
            let (_guard, global) = crate::test_env::EnvGuard::temp_state_home();

            let repo = global.join("configured");
            std::fs::create_dir_all(&repo).expect("repo");
            init_repo(&repo);
            let mut engine = crate::config_engine::EngineFile::default();
            engine.projects.roots.push(repo.clone());
            std::fs::write(
                global.join("config/engine.yaml"),
                serde_yaml::to_string(&engine).expect("engine yaml"),
            )
            .expect("engine");

            let projects =
                configured_projects_from_global_engine(Some("mc-air"), RootScan::Complete)
                    .expect("configured projects");
            assert_eq!(projects.len(), 1);
            assert_eq!(projects[0].name, "configured");
            assert_eq!(
                projects[0].cwd,
                std::fs::canonicalize(repo).unwrap().to_string_lossy()
            );
        }

        {
            let remote = inventory_session(
                "ab-remote",
                Path::new("/peer/work/team-machine"),
                Some("mc-peer"),
                Some("proj-peer-owned"),
            );

            let projects = inventory(&[remote], Some("mc-local"));

            assert_eq!(projects.len(), 1);
            assert_eq!(projects[0].project_id, "proj-peer-owned");
            assert_eq!(
                projects[0].color_slot,
                color_slot_for_project_id("proj-peer-owned")
            );
            assert_eq!(projects[0].machine_id.as_deref(), Some("mc-peer"));
        }
    }
}
