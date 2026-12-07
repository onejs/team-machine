use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::error::ErrorKind;
use clap::{ArgAction, Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::answer::AnswerSelection;
use crate::config::{ArtifactConfigOverrides, ArtifactSyncMode};
use crate::config_engine::EmbeddedEngine;
use crate::harness::Harness;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    pub tier_authority: Option<String>,
    pub command: Vec<OsString>,
    /// In-process harness selected by the resolved runner contract. Hidden
    /// from the public CLI because users select a configured runner, not an
    /// implementation engine.
    pub embedded_engine: Option<EmbeddedEngine>,
    /// Named provider route resolved alongside the embedded engine.
    pub provider_route: Option<String>,
    pub cwd: Option<PathBuf>,
    /// Repository context used to resolve project-scoped configuration when
    /// the selected agent launches in a state or explicit path workspace.
    pub config_cwd: Option<PathBuf>,
    /// revision selected by the canonical spawn resolver before crossing into
    /// the detached `tm run` process.
    pub config_revision: Option<String>,
    pub harness: Option<Harness>,
    /// canonical configured agent identity for this session.
    pub agent: Option<String>,
    /// explicit permission-set binding for an inline session.
    pub permissions: Option<String>,
    /// Keep sidecars away from this session (`sidecars_off` on the record).
    pub sidecars_off: bool,
    /// Coalescing window for inbound agent messages, in ms. A planned launch
    /// takes it from the agent's inbox setting or the policy `[mail]` section
    /// so agent mail costs one turn per window instead of one per message.
    /// `None` delivers each message as it arrives.
    pub throttle_interval_ms: Option<u64>,
    pub artifact_overrides: ArtifactConfigOverrides,
    /// When set, the launched session reuses this existing Team Machine session id
    /// instead of minting a fresh one, so its event log, pty log, rolling
    /// summary and commit attribution all continue under one id. `resume` sets
    /// it when relaunching an exited session via the harness's own `--resume`.
    /// A raw `tm run <harness> --resume <native-id>` resolves the same id
    /// by lookup (see `pty::resolve_adopt_id`), so adoption has one mechanism.
    pub adopt_session_id: Option<String>,
    /// Explicit canonical session id to use instead of minting a fresh one.
    pub session_id: Option<String>,
    /// The session that spawned this one (captured from `TM_SESSION` by
    /// `tm run`). Recorded as the new session's `parent_id` so that
    /// ending the parent cascades down to its spawned sub-agents. `None` for a
    /// human-launched `tm run`.
    pub parent_id: Option<String>,
    /// session that launched this worker, used for finish notices only.
    pub spawner_id: Option<String>,
    /// Optional explicit slug for the session: its title + durable, addressable
    /// handle. Normalized to slug form and pinned so a sidecar never renames
    /// it (`crate::title::slugify_explicit`, plumbed to `record.slug` in
    /// `pty::run`). Resolves anywhere a session id is accepted.
    pub slug: Option<String>,
    /// internal spawn contract: hold external delivery until the spawning
    /// process confirms its exact first prompt started a harness turn.
    pub startup_prompt_pending: bool,
    /// parent muted this session's automatic finish notice at launch.
    pub finish_notice_muted: bool,
    /// Unique launch token for correlating lost spawn replies.
    pub launch_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRequest {
    pub shell: Option<String>,
    pub machine: Option<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLocalRequest {
    pub shell_command: Option<String>,
    pub argv: Vec<OsString>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendRequest {
    pub session: String,
    pub children_recursive: Option<bool>,
    pub machine: Option<String>,
    pub text: String,
    pub enter: bool,
    pub source_session: Option<String>,
    pub client_message_id: Option<String>,
    /// Read the message body from stdin instead of positional arguments.
    pub read_stdin: bool,
    /// Image files to stage on the machine that owns the target session. Each
    /// becomes an `[image N] <owner-local path>` marker ahead of the text, the
    /// same wire shape the mobile composer sends, so harnesses see one format.
    pub attachments: Vec<PathBuf>,
    pub priority: crate::delivery::SendPriority,
    /// Deliver to a target idle past the prompt-cache window. Without it the
    /// daemon refuses an agent's send to such a session as `cold_target`.
    pub wake_cold: bool,
    /// Send without human presence verification (marked as an unverified shell).
    pub unverified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRequest {
    pub session: String,
    pub machine: Option<String>,
    pub text: String,
    pub enter: bool,
    /// Deliver to a target idle past the prompt-cache window.
    pub wake_cold: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerRequest {
    pub session: String,
    pub machine: Option<String>,
    pub selection: AnswerSelection,
    pub enter: bool,
    /// Deliver to a target idle past the prompt-cache window.
    pub wake_cold: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRequest {
    pub session: String,
    pub machine: Option<String>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListRequest {
    pub scope: Option<String>,
    /// include every scope on every machine visible to the local daemon.
    pub all: bool,
    pub include_exited: bool,
    /// list closed sessions from this far back instead of the default
    /// recently-closed window; the bound is applied where sessions are read.
    pub ended_since_ms: Option<u64>,
    pub json: bool,
    /// show diagnostic columns in human output; json is unchanged.
    pub wide: bool,
    /// Show each workflow-owned worker and roster-hidden jobs.
    pub internal: bool,
    /// Limit to sessions on a specific federated machine (id, label, or
    /// hostname). implies every scope on that machine.
    pub machine: Option<String>,
    /// Keep only sessions whose summary is tagged with (any of) these topics.
    /// Values are normalized to the closed vocab, so `--tag ios` matches
    /// `mobile`. Empty = no tag filter.
    pub tags: Vec<String>,
    /// Keep only sessions waiting on this target (`user`/`ci`/`agent`/
    /// `external`), normalized. None = no waiting-on filter.
    pub waiting_on: Option<String>,
    /// show only this session's children, fleet-wide.
    pub children: Option<ChildrenRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildrenRequest {
    pub parent: String,
    pub subtree: bool,
    pub turns: usize,
    pub tools: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusRequest {
    pub session: String,
    pub machine: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchTokenRequest {
    pub token: String,
    pub repair: bool,
    /// `tm show <lt-...>` prints the session record once it exists, or the
    /// pending receipt. `tm show launch-token` keeps the status wrapper.
    pub as_record: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRequest {
    pub session: String,
    pub machine: Option<String>,
    pub tail_lines: usize,
    pub since_seq: Option<u64>,
    pub consumer: Option<String>,
    pub advance: bool,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalContextRequest {
    pub command: GlobalContextCommand,
    pub git_lock_fd: Option<i32>,
    pub source_commit: Option<String>,
    pub source_repository: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalContextCommand {
    PreparePublication,
    Status {
        all: bool,
        json: bool,
    },
    Diff {
        path: Option<PathBuf>,
    },
    Plan {
        machine: Option<String>,
        all: bool,
        json: bool,
        sets: Option<String>,
    },
    Check {
        cwd: Option<PathBuf>,
        json: bool,
        mode: ContextCheckMode,
    },
    Apply {
        sets: Option<String>,
    },
    Adopt {
        path: PathBuf,
        machine: Option<String>,
        recent: bool,
    },
    Restore {
        path: PathBuf,
        from: String,
    },
    Propose {
        path: PathBuf,
        message: Option<String>,
    },
    Proposals {
        json: bool,
    },
    Accept {
        id: String,
        force: bool,
    },
    Reject {
        id: String,
    },
    Publish {
        message: Option<String>,
    },
    Pause {
        reason: Option<String>,
    },
    Resume,
    Update,
    Deploy {
        machine: Option<String>,
        all: bool,
        commit: Option<String>,
        overwrite_target: Vec<String>,
        reviewed_sha256: Vec<String>,
    },
    AuthorityTransfer {
        to: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextCheckMode {
    All,
    Synced,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachRequest {
    pub session: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlugRequest {
    pub session: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeRequest {
    pub summary: bool,
    /// Free-text description of the session to find (e.g. "debugging
    /// performance react native"). Joined from trailing args.
    pub query: String,
    /// Optional model URI override for the matcher; falls back to `resume.model`.
    pub model: Option<String>,
    /// Limit the search to one stored scope. Defaults to the cwd's Git project,
    /// including linked worktrees.
    pub scope: Option<String>,
    /// Search every scope instead of just the cwd's Git project.
    pub all_scopes: bool,
    /// Read and relaunch the session on this federated machine.
    pub machine: Option<String>,
    /// Pin the resumed harness to one configured provider account. Account
    /// convenience launchers (`cxwork resume ...`) set this so they share the
    /// same Team Machine reference resolution path instead of handing the ref to
    /// the harness as though it were a native id.
    pub account: Option<String>,
    /// Print the ranked matches as JSON instead of attaching/relaunching.
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailRequest {
    pub session: String,
    pub machine: Option<String>,
    pub lines: usize,
    pub max_bytes: usize,
    pub follow: bool,
    pub strip_ansi: bool,
}

/// Full PTY transcript dump for a session (the target of `tail --full`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptRequest {
    pub session: String,
    pub machine: Option<String>,
    pub strip_ansi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnsRequest {
    pub session: String,
    pub machine: Option<String>,
    pub json: bool,
    pub final_output: bool,
    pub last: Option<usize>,
    pub since_ms: Option<u64>,
    pub all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputRequest {
    pub session: String,
    pub machine: Option<String>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesRequest {
    pub session: String,
    pub machine: Option<String>,
    pub json: bool,
    pub show_diff: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchRequest {
    pub query: String,
    pub scope: Option<String>,
    pub all_scopes: bool,
    pub since: Option<String>,
    pub limit: usize,
    pub json: bool,
    /// Search only this machine. Default is the whole fleet (every connected
    /// machine), falling back to local when the daemon is unreachable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_only: bool,
    /// search only Team Machine sessions, excluding native provider archives.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tracked_only: bool,
    /// Keep only these event kinds (e.g. `user_message,send`). Empty = all.
    pub kinds: Vec<String>,
    /// Keep only directly-human turns (user prompts, mid-session control
    /// turns) — the "find what I/the user said" lens. Relayed agent mail is
    /// excluded even when it quotes the user.
    pub human: bool,
    /// Include the calling session's own hits. Off by default so an agent's
    /// own in-flight `tm search …` doesn't dominate its own results.
    pub include_self: bool,
    /// Calling session resolved by the CLI before a federated request. The
    /// owner daemon does not inherit the requester's TM_SESSION env.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_session: Option<String>,
    /// Cap hits surfaced per session so one chatty session can't evict every
    /// other session's best match. `0` disables the cap.
    pub per_session: usize,
    /// Run the projection on one owning machine (id or label) through the
    /// coordinator daemon.
    pub machine: Option<String>,
    /// Run bounded projections on the coordinator and every connected peer,
    /// then merge only their returned hits.
    pub all_machines: bool,
    /// Scope the search to sessions whose summary is tagged with (any of) these
    /// topics. Values fold to the closed vocab (`ios`->`mobile`). Empty = no
    /// tag scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Scope the search to sessions waiting on this target
    /// (`user`/`ci`/`agent`/`external`). None = no waiting-on scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
    /// Search the compact agent history stored in the retention destination,
    /// which reaches past the local index window. Runs on this machine only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archive: bool,
    /// Search one session's rows only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DriftRequest {
    /// Inspect one owner machine by id or label.
    pub machine: Option<String>,
    /// Inspect this owner and every connected peer.
    pub all_machines: bool,
    /// Scan only the local worktrees holding these paths (files or trees).
    pub paths: Vec<PathBuf>,
    /// Keep only projects matching this id, name, or path substring.
    pub project: Option<String>,
    /// Include rows with no reported risk state in text output.
    pub include_clean: bool,
    /// Bypass the owner-local 60 second scan cache.
    pub refresh: bool,
    /// Maximum changed paths returned per worktree.
    pub path_limit: usize,
    pub json: bool,
    /// Exit nonzero when drift or incomplete evidence is present.
    pub check: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeRequest {
    LandedSources {
        ledger: String,
        base: String,
    },
    PruneStep {
        request: PathBuf,
        response: PathBuf,
        execute: bool,
    },
    Release {
        target: String,
        machine: Option<String>,
        json: bool,
    },
    Adopt {
        target: String,
        machine: Option<String>,
        json: bool,
    },
    Add {
        slug: String,
        project: Option<String>,
        base: Option<String>,
        branch: Option<String>,
        detach: bool,
        no_hydrate: bool,
        root: Option<PathBuf>,
        json: bool,
    },
    Remove {
        target: String,
        machine: Option<String>,
        json: bool,
    },
    List {
        project: Option<String>,
        all: bool,
        json: bool,
    },
    Prune {
        all: bool,
        entry: Option<PathBuf>,
        apply: bool,
        budget_secs: Option<u64>,
        scheduled: Option<crate::worktree_lifecycle::prune::ScheduledPass>,
        drain_width: u16,
        json: bool,
    },
    SetupStatus {
        path: PathBuf,
        json: bool,
    },
    SetupWait {
        path: PathBuf,
        worktree_id: String,
        generation: String,
        json: bool,
        released: bool,
    },
    DependencyWrite {
        path: PathBuf,
        worktree_id: String,
        generation: Option<String>,
        command: Vec<String>,
    },
    /// the detached install `add` starts for one existing tree.
    Setup {
        worktree_id: String,
        project: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Prompts,
    Feedback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptsRequest {
    pub session: String,
    pub machine: Option<String>,
    pub kind: PromptKind,
    pub substantive: bool,
    pub json: bool,
    pub all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillsRequest {
    List {
        cwd: Option<PathBuf>,
        json: bool,
    },
    /// Stage project skills into the context repository, which is the only
    /// writer of harness skill directories.
    Add {
        cwd: Option<PathBuf>,
        names: Vec<String>,
        yes: bool,
        dry_run: bool,
        overwrite_context: bool,
    },
}

/// How `tm task list` prints. JSON leaves task bodies out unless asked: a
/// listing is for finding tasks, and the bodies are most of its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskListOutput {
    Text,
    Json,
    JsonWithBodies,
}

/// `tm task …` is the durable work unit (`plans/tasks-feature.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskRequest {
    WatchRecord {
        id: String,
        dir: PathBuf,
        claimer: String,
    },
    Board {
        lane: String,
        json: bool,
        peek: bool,
        full: bool,
    },
    Inbox {
        lane: Option<String>,
        session: Option<String>,
    },
    WatchBoard {
        lane: String,
        reader: String,
        done: usize,
        digest_ms: u64,
    },
    Slots(crate::task_slots::SlotsArgs),
    ArchiveClosed,
    CloudImport {
        global: bool,
    },
    CloudExport {
        dir: PathBuf,
        keep_days: u64,
    },
    LocalImport {
        snapshot: Option<PathBuf>,
    },
    CloudWrites {
        paused: Option<bool>,
        confirm: Option<String>,
    },

    Publish {
        id: String,
        json: bool,
    },
    Create {
        title: String,
        body: Option<String>,
        status: Option<String>,
        assignees: Vec<String>,
        labels: Vec<String>,
        priority: Option<String>,
        placement: Option<String>,
        parent: Option<String>,
        blocked_by: Vec<String>,
        global: bool,
        json: bool,
    },
    List {
        status: Option<String>,
        ready: bool,
        blocker: Option<String>,
        parent: Option<String>,
        assignee: Option<String>,
        labels: Vec<String>,
        all_projects: bool,
        all: bool,
        global: bool,
        limit: Option<usize>,
        output: TaskListOutput,
        field_marks: bool,
    },
    Show {
        id: String,
        json: bool,
        all: bool,
        full: bool,
        no_notes: bool,
    },
    Update {
        ids: Vec<String>,
        title: Option<String>,
        status: Option<String>,
        owner_status: Option<String>,
        placement: Option<String>,
        slot_park: Option<String>,
        body: Option<String>,
        append: Option<String>,
        note: Option<String>,
        priority: Option<String>,
        assignees: Vec<String>,
        unassign: Vec<String>,
        labels: Vec<String>,
        remove_labels: Vec<String>,
        parent: Option<String>,
        blocked_by: Vec<String>,
        remove_blockers: Vec<String>,
        claim: bool,
        release: bool,
        session: Option<String>,
        json: bool,
    },
    Link {
        id: String,
        sessions: Vec<String>,
        commits: Vec<String>,
        json: bool,
    },
    Unlink {
        id: String,
        commits: Vec<String>,
        json: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareRequest {
    Create {
        session: Option<String>,
        target: Option<String>,
        title: Option<String>,
        message: Option<String>,
        question: Option<String>,
        options: Vec<String>,
        thread: Option<String>,
        timeout: u64,
        no_wait: bool,
        json: bool,
    },
    List {
        limit: usize,
        json: bool,
    },
    Show {
        share_id: Option<String>,
        json: bool,
    },
    Open {
        share_id: Option<String>,
    },
    Get {
        share_id: String,
    },
    Watch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhyRequest {
    pub rev: String,
    pub repo: Option<PathBuf>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainRequest {
    /// `path:line`.
    pub target: String,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginRequest {
    /// Session id (or `latest`) whose origin to trace.
    pub session: String,
    /// Also show the N most recent human turns in the session (the current
    /// mandate, not just genesis). 0 omits the section.
    pub recent: usize,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitsRequest {
    pub session: String,
    pub limit: usize,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryRequest {
    pub session: String,
    pub machine: Option<String>,
    pub all_machines: bool,
    pub limit: usize,
    pub since: Option<String>,
    pub since_seq: Option<u64>,
    pub consumer: Option<String>,
    pub advance: bool,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRequest {
    pub scope: Option<String>,
    pub all_scopes: bool,
    pub machine: Option<String>,
    pub model: Option<String>,
    pub since: Option<String>,
    pub limit: usize,
    pub json: bool,
}

/// `tm git why checkpoint <…>` provides M3a local checkpoint records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointRequest {
    /// Freeze attribution for a commit into a durable record.
    Create { rev: String, repo: Option<PathBuf> },
    /// Render a stored checkpoint.
    Inspect { id: String, json: bool },
    /// List checkpoints in the current repo's scope.
    List { json: bool },
    /// Copy a linked session's raw + summary log prefix at checkpoint time.
    Fork {
        id: String,
        session: Option<String>,
        json: bool,
    },
}

/// `tm machine artifacts <…>` provides artifact manifest inspection and manual sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactsRequest {
    /// Print a session's manifest, effective config, and known artifact paths.
    Show { session: String, json: bool },
    /// Report local artifact existence and the last sync attempt per artifact.
    Status { session: String, json: bool },
    /// List configured rclone destinations after config/profile layering.
    Destinations { json: bool },
    /// Sync a session's artifacts to a configured rclone destination.
    Sync {
        session: String,
        destination: Option<String>,
        kind: Option<crate::artifacts::ArtifactKind>,
        dry_run: bool,
    },
    /// Run automatic final sync for one session using the manifest's frozen config.
    FinalSync { session: String },
    /// Stop future remote copies of some artifact kinds for one session.
    Narrow {
        session: String,
        kinds: Vec<crate::artifacts::ArtifactKind>,
        reason: String,
    },
    /// Backfill artifacts for historical sessions with bounded parallelism.
    Backfill {
        destination: Option<String>,
        kinds: Vec<crate::artifacts::ArtifactKind>,
        concurrency: usize,
        force: bool,
        dry_run: bool,
        scope: Option<String>,
        history: bool,
        legacy_source: Option<String>,
        delete_legacy: bool,
    },
    /// Index the stored compact history for `tm search --archive`.
    IndexHistory {
        concurrency: usize,
        rebuild: bool,
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeRequest {
    pub bind: String,
    pub port: u16,
    pub token: Option<String>,
    pub isolated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupShellRequest {
    pub shell: Option<String>,
    pub bin_dir: Option<PathBuf>,
    pub wrap: Option<String>,
    pub daemon: Option<String>,
    pub yes: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupGitRequest {
    /// Repository to set up (default: current directory, resolved to toplevel).
    pub repo: Option<PathBuf>,
    /// Remote to configure hidden note/task ref sync against.
    pub remote: Option<String>,
    /// Remove Team Machine hooks + note-sync config instead of installing.
    pub uninstall: bool,
    /// Back up and chain a pre-existing foreign hook rather than refusing.
    pub force: bool,
    pub yes: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineRequest {
    /// Print this machine's identity record.
    Show { json: bool },
    /// List this machine and all known machines.
    List {
        json: bool,
        launch_state: Option<MachineLaunchScope>,
    },
    /// Show harness versions and account sign-ins by machine.
    Status { json: bool },
    /// Rename this machine.
    SetLabel { label: String },
    /// choose the permanent compact-session prefix before the first session.
    SetSessionPrefix { prefix: String },
    /// Print resolved machine policy (plans/fleet-policy.md).
    Policy {
        machine: Option<String>,
        all: bool,
        json: bool,
    },
    /// Run a named script from scripts/machine here, on one machine, or on all.
    Run {
        script: Option<String>,
        machine: Option<String>,
        all: bool,
        args: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduledCommandsRequest {
    /// List when schedules last ran and when they run next.
    List { json: bool },
    /// Run one schedule now.
    Run { id: String },
}

/// `tm machine network <subcommand>` provides federation control (remote.md §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkRequest {
    /// Coordinator: mint a one-shot pairing token + print/render the join URL.
    Invite {
        label: String,
        /// Coordinator URL embedded in the join URL/QR (defaults to the
        /// running daemon's advertised address).
        coordinator_url: Option<String>,
        /// Suppress the terminal QR render.
        no_qr: bool,
    },
    /// participant: join a network via a `tm machine network join <url>/pair/<token>` URL.
    Join {
        /// The full pairing URL `<coordinator-url>/pair/<token>`.
        url: String,
        /// Enroll under a fresh encryption key (a kicked machine rejoining).
        new_key: bool,
    },
    /// Show this machine's connection status (role, network, peers).
    Status { json: bool },
    /// List paired machines.
    Peers { json: bool },
    /// Remove a paired machine.
    Kick { machine_id: String },
    /// Coordinator: push a binary to one peer or all peers, then restart.
    Update { target: String },
    /// Restart daemons on paired machines.
    RestartDaemon { target: String },
    /// Participant: leave the network (drop `network.json`).
    Leave,
}

/// `tm app connect` pairs a phone (the app) to this machine's daemon
/// Prints a phone pairing link and QR code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectRequest {
    /// open the pairing link in this simulator's dev app without displaying it.
    pub simulator: Option<String>,
    /// First bring the daemon up phone-ready (rebind + token) via `daemon install`.
    pub setup: bool,
    /// Bind to use when `--setup` (default 0.0.0.0 — LAN + tailnet).
    pub bind: String,
    /// Token to use when `--setup` (auto-generated if omitted).
    pub token: Option<String>,
    /// Override the embedded URL entirely (skip interface auto-detection).
    pub url: Option<String>,
    /// Only advertise the tailnet (Tailscale) address.
    pub tailnet_only: bool,
    /// Only advertise the LAN address.
    pub lan_only: bool,
    /// Suppress the terminal QR render.
    pub no_qr: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelApiRequest {
    pub bind: String,
    pub port: u16,
    pub config_cwd: Option<PathBuf>,
    pub idle_timeout_seconds: u64,
    pub turn_timeout_seconds: u64,
    /// Account selector the run admits once per provider: active, project,
    /// or a configured account name. Absent, the historical `project`
    /// selector applies. The first launch pins whatever it resolves to.
    pub account: Option<String>,
    pub account_strategy: Option<String>,
    pub account_pool: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiRequest {
    pub args: Vec<OsString>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertInvocation {
    pub request: crate::commands::alert::AlertRequest,
    pub local: bool,
    pub json: bool,
    /// `--require handled`: exit non-zero unless something is scheduled to act.
    pub require_handled: bool,
    /// `--agents`: route to the configured machine owner through durable mail.
    pub agents: bool,
}

pub enum Invocation {
    /// Public configured launch command. Machine selection is one axis of the
    /// same launch request, not a separate command family.
    Run(Box<crate::commands::spawn::SpawnRequest>),
    /// `tm run local`: run one command or `-c` shell snippet directly on this
    /// machine outside remote-shell routing.
    RunLocal(RunLocalRequest),
    /// Command job: explicit peer execution or automatic execution through
    /// the configured dispatcher / local admission.
    Exec(Box<crate::commands::execution::ExecRequest>),
    LandingCheck(crate::landing_check::Args),
    Source(SourceArgs),
    /// create a shell session and attach this terminal to it.
    New(NewRequest),
    /// Internal foreground PTY/session owner used by shell wrappers and the
    /// detached launch implementation.
    Session(RunRequest),
    /// internal payload exec, released only after the wrapper actor is live.
    SessionChild {
        ready_socket: PathBuf,
        command: Vec<OsString>,
    },
    /// internal independent first-prompt delivery worker.
    SpawnDelivery {
        id: String,
        file: PathBuf,
    },
    /// internal process that owns a daemon launch through completion.
    LaunchExecutor,
    /// detached resource cleanup for a stale session with no wrapper.
    CleanupSession(String),
    ResourceStop(crate::session_resources::ResourceStop),
    /// Detached task-lane sync worker: fetch + merge + push, pure git on
    /// argv paths, no state dir needed.
    TaskSync {
        git_dir: PathBuf,
        remote: Option<String>,
        global: bool,
        ids: Vec<String>,
    },
    List(ListRequest),
    /// Round-trip substrate proof: spawn + send + receive + attribution.
    Canary(crate::commands::canary::CanaryRequest),
    /// Diagnose the local Team Machine installation.
    Doctor(crate::commands::doctor::DoctorRequest),
    Alert(AlertInvocation),
    Send(SendRequest),
    ServiceToken(crate::service_credentials::Command),
    Pin(crate::commands::pin::PinRequest),
    /// Run something slow detached so the caller can sleep instead of polling.
    Wait(crate::commands::wait::WaitRequest),
    /// Wake a sleeping session, now or after a delay.
    Wake(crate::commands::wait::WakeRequest),
    Command(CommandRequest),
    Answer(AnswerRequest),
    /// Raw keystroke/byte injection into a session's terminal (key/type).
    Input(InputRequest),
    Status(StatusRequest),
    LaunchToken(LaunchTokenRequest),
    Context(ContextRequest),
    GlobalContext(GlobalContextRequest),
    Slug(SlugRequest),
    /// Attach this terminal to a live session's raw PTY.
    Attach(AttachRequest),
    /// Find a session by description and resume it (attach if live, else
    /// relaunch via the harness's native `--resume`).
    Resume(ResumeRequest),
    Tail(TailRequest),
    /// Full PTY transcript dump (the target of `tail --full`).
    Transcript(TranscriptRequest),
    Summary(SummaryRequest),
    Turns(TurnsRequest),
    Output(OutputRequest),
    Changes(ChangesRequest),
    Search(SearchRequest),
    Drift(DriftRequest),
    Worktree(WorktreeRequest),
    Config(crate::config_engine::ConfigRequest),
    Prompts(PromptsRequest),
    Skills(SkillsRequest),
    /// Post a short markdown update to the user's inbox.
    Update(crate::commands::inbox::MarkdownPost),
    /// Read and act on the user's inbox.
    Inbox(crate::commands::inbox::InboxRequest),
    /// Ask the owner's phone for a saved password.
    Secret(crate::commands::secret::SecretGetRequest),
    /// Share a final reply or a target with the mobile app.
    Share(ShareRequest),
    /// Create/list/show/update/link durable tasks.
    Task(TaskRequest),
    /// List, validate, or run configured workflows.
    Workflow(crate::commands::workflow::WorkflowRequest),
    /// list, inspect, edit, and control profiles.
    Agent(crate::agents::AgentRequest),
    /// Speech-to-text settings and corpus tools.
    Why(WhyRequest),
    Explain(ExplainRequest),
    /// Trace what created a session — the launch/relay instruction and the human
    /// turn behind it (the session→origin inverse of `why`).
    Origin(OriginRequest),
    Commits(CommitsRequest),
    Checkpoint(CheckpointRequest),
    Recovery(crate::commands::recovery::RecoveryRequest),
    /// Inject a harness interrupt into one/scope/all sessions (roles.md §3).
    Interrupt(crate::commands::control_verbs::InterruptRequest),
    /// Resume one/scope/all interrupted sessions (roles.md §3).
    Continue(crate::commands::control_verbs::ContinueRequest),
    /// End one/scope/all sessions and their spawned sub-agents.
    Stop(crate::commands::control_verbs::StopRequest),
    /// Cut a session's `parent_id` link so it roots its own subtree.
    Detach(crate::commands::control_verbs::DetachRequest),
    /// move a session under a new parent in the session tree.
    Organize(crate::commands::control_verbs::OrganizeRequest),
    Respawn(crate::commands::respawn::RespawnRequest),
    RespawnSettle {
        session: String,
        request_id: String,
    },
    RespawnAbandon {
        session: String,
        request_id: String,
        reason: String,
    },
    /// Hand off a session's summary + recent activity to another agent.
    Handoff(crate::commands::handoff::HandoffRequest),
    /// Shut down stale simulators and automation browsers.
    /// Register or remove a session-owned scratch root under the tmp directory.
    /// Run a command inside a heavy or quiet resource window, or list windows.
    Window(crate::commands::window::WindowRequest),
    Shell(String),
    /// durable pending mail that has not reached its recipient yet.
    Mail(crate::commands::mail::MailRequest),
    /// Coalesce a session's inbound agent messages into one delivery per window.
    Throttle(crate::commands::throttle::ThrottleRequest),
    Pause(crate::commands::pause::PauseRequest),
    CompactAt(crate::commands::compact_at::CompactAtRequest),
    FinishNotice(crate::commands::finish_notice::FinishNoticeRequest),
    /// Select and inspect configured provider accounts.
    Account(crate::commands::account::AccountRequest),
    Policy(crate::fleet_policies::Request),
    History(HistoryRequest),
    Latest,
    /// Internal: the claude hook-bridge shim. Reads a hook payload on
    /// stdin and forwards it to the named session's hook socket. Always
    /// exits 0 — fail-open, never blocks a tool call.
    HarnessHook {
        session_id: String,
    },
    /// Internal: the muse mail-bridge shim. Reads a hook payload on
    /// stdin and forwards it to the named session's mail socket. Always
    /// exits 0 — fail-open, never blocks a prompt.
    MuseMailHook {
        session_id: String,
    },
    /// Internal: the agy `PreInvocation` hook. Reads the hook payload on
    /// stdin, routes by its conversation id, and prints held mail as an
    /// `ephemeralMessage` inject step, or `{}`. Always exits 0 — fail-open,
    /// never blocks a turn.
    AgyHook,
    /// internal: verify that this shell is descended from the live wrapper
    /// named by its inherited Team Machine actor environment.
    ShellEnvCheck,
    /// internal: print the bounded ssh command for the repository in the
    /// current directory, for a named option profile.
    GitSshCommand {
        profile: String,
    },
    /// internal: own a non-interactive ssh shell until its transport ends.
    SshOwner {
        shell: u32,
        transport: u32,
        watch: bool,
    },
    /// internal bounded native permission and process-presence helpers.
    AutomationProbe {
        bundle_id: String,
        ask: bool,
        action: Option<String>,
    },
    SessionJobProbe {
        session_id: String,
    },
    /// Internal: the harness-agnostic policy verdict probe (roles.md §4).
    /// Reads the tool command/input on stdin, evaluates the effective policy
    /// for `cwd`, and prints `{"decision","reason"}`. Used by the opencode
    /// plugin and pi guard extension to block before a tool runs; `--codex-hook`
    /// (also `--muse-hook`) and `--grok-hook` are the same adjudication in
    /// those harnesses' native hook payload/verdict shapes.
    PolicyCheck {
        /// PATH command guard: argv is checked without executing the command.
        privilege_shim: Option<Vec<String>>,
        /// Native hook mode (Codex / Muse): read the `PreToolUse` JSON payload from
        /// stdin and answer in native `permissionDecision` shape. Otherwise
        /// the generic surface: a raw command on stdin, a verdict document out.
        codex_hook: bool,
        /// Grok's native hook mode: read its `PreToolUse` JSON payload from
        /// stdin and answer in its top-level `decision` shape.
        grok_hook: bool,
        env_read: bool,
        event: String,
        tool: Option<String>,
        cwd: Option<String>,
    },
    /// Internal: clear recorded dirty-file ownership in a repository (e.g. called from post-commit hook).
    ClearDirtyOwner {
        paths: Vec<String>,
        session: Option<String>,
    },
    /// Internal: print the durable session that owns commits made from this
    /// environment (called from the commit hooks).
    CommitOwner {
        with_model: bool,
    },
    /// Run the local Team Machine daemon (HTTP + WebSocket).
    Serve(ServeRequest),
    /// Manage the user service that supervises `tm daemon serve` (launchd on
    /// macOS, systemd --user on Linux).
    Daemon(crate::commands::daemon::DaemonRequest),
    Mcp {
        http: Option<u16>,
    },
    /// Inspect or request macOS privacy grants for the installed daemon.
    Permissions {
        grant: bool,
    },
    /// start/stop/status the headless encrypted cloud writer.
    CloudWriter(i32),
    /// configure external messenger identities and Team Machine bindings.
    Messenger(crate::commands::messenger::MessengerRequest),
    /// approve/deny a phone's pending device pairing.
    Cloud(i32),
    Setup {
        yes: bool,
    },
    /// Install shell wrappers so agent CLIs go through Team Machine by default.
    SetupShell(SetupShellRequest),
    /// Install git hooks + note sync tying commits to their Team Machine session.
    SetupGit(SetupGitRequest),
    /// Inspect, plan, or apply ended PTY history retention.
    Retention(crate::commands::retention::RetentionRequest),
    /// Inspect or rename this machine's stable identity.
    Machine(MachineRequest),
    ReleaseUpdate(crate::commands::release_update::Channel),
    /// List scheduled commands or fire one now.
    Hooks(crate::hooks::Command),
    ScheduledCommands(ScheduledCommandsRequest),
    /// Serve configured runners through an OpenAI-compatible loopback API.
    ModelApi(ModelApiRequest),
    /// Multi-machine federation control (invite/join/status/peers/kick/update/restart-daemon/leave).
    Network(NetworkRequest),
    /// Pair a phone (the Team Machine app) to this machine's daemon.
    Connect(ConnectRequest),
    /// Inspect artifact manifests and run manual rclone sync.
    Artifacts(ArtifactsRequest),
    /// Run the web app's dev server against this machine's daemon.
    Gui(GuiRequest),
    /// Show host load and governor status, reniced processes, and recent actions.
    Load(crate::commands::load::LoadRequest),
    Disk(crate::disk_cache::DiskCommand),
    DiskRefresh {
        force: bool,
        continuation: bool,
    },
    /// Process classification matching `scripts/fleet/watch-load.ts`.
    Classify(ClassifyArgs),
    /// Show current session identity and local machine.
    Whoami(crate::commands::whoami::WhoamiRequest),
    /// Fresh-token meter by account, lane and session.
    Usage(crate::commands::usage::UsageRequest),
    Exit(i32),
}

impl Invocation {
    /// Whether this command is the deliberate bootstrap of a new machine, and
    /// so may create the state directory. Every other command requires one to
    /// already exist: recreating a state directory that moved away mints a
    /// second machine identity (see `paths::create_state_dir`).
    pub fn bootstraps_state_dir(&self) -> bool {
        matches!(
            self,
            Invocation::SetupShell(_)
                | Invocation::Daemon(crate::commands::daemon::DaemonRequest::Install { .. })
        )
    }

    /// False for the commands that neither create the state dir nor require
    /// one, including the task sync worker that only needs its Git arguments.
    pub fn requires_state_dir(&self) -> bool {
        !matches!(
            self,
            Invocation::Doctor(_)
                | Invocation::Setup { .. }
                | Invocation::Config(crate::config_engine::ConfigRequest::Schema)
                | Invocation::TaskSync { .. }
                | Invocation::SshOwner { .. }
                | Invocation::GitSshCommand { .. }
                | Invocation::Classify(_)
                | Invocation::AutomationProbe { .. }
                | Invocation::LaunchToken(_)
                | Invocation::Hooks(
                    crate::hooks::Command::Sample { .. } | crate::hooks::Command::Schema
                )
                | Invocation::Update(_)
                | Invocation::Exit(_)
        )
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "tm",
    version = match option_env!("TM_RELEASE_TAG") {
        Some(tag) => tag,
        None => env!("CARGO_PKG_VERSION"),
    },
    about = "Run, observe, and coordinate coding agents.",
    long_about = "Run coding agents in their own terminals locally or across machines. \
                  Team Machine records sessions, lets you attach or send messages, \
                  and coordinates tasks across agents.",
    arg_required_else_help = true,
    after_help = concat!(
        "EXAMPLES:\n",
        "  tm setup                            # check agents, sign in, start the daemon\n",
        "  tm run claude                       # launch an interactive agent session\n",
        "  tm run --group md --machine <host>  # launch on a remote machine using a group\n",
        "  tm list                             # list live sessions\n",
        "  tm attach latest                    # attach this terminal to a live session\n",
        "  tm show summary latest              # view the rolling summary for a session\n",
        "  tm send <session> \"...\"             # send a message to a live session\n",
        "  tm task list                        # list open tasks\n",
        "  tm task slots <lane> --limit 2      # auto-staff up to 2 workers on a lane\n",
        "  tm app open                         # open the Team Machine web app\n",
        "\n",
        "Use `latest` anywhere a session id is accepted."
    )
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    #[command(
        visible_alias = "r",
        about = "Launch an agent session or run a job",
        long_about = "Launch an agent session or run a job.\n\n\
                      Choose a runner or group with the positional target, --model, --group, --runner, \
                      or --who, choose a profile with --profile, and target another host with --machine. Pass an explicit command after --.\n\n\
                      Interactive launches without --prompt attach your terminal; --prompt, --quiet, or --wait \
                      stay detached and print the session id. Bare `tm run` opens an interactive launcher \
                      at a terminal (or lists configured runners when piped), and `tm run sh` starts a shell session.\n\n\
                      Run a job on another machine with `tm run --wait --machine <host> -- <command>`. \
                      Use `--window heavy`, `--window narrow`, or `--window quiet` for admission."
    )]
    Run(Box<RunArgs>),
    #[command(
        visible_alias = "x",
        hide = true,
        about = "Execute a command on a machine, or automatically where it fits, and stream output",
        long_about = "Execute a command and stream its output back. With a machine (positional or \
                      --machine) and no --kind, it runs on that machine in the current project \
                      (mapped by project identity). Without a machine (or with --local) it is \
                      automatic execution, and --kind makes even a machine-pinned request \
                      automatic: the configured engine \
                      `execution.dispatcher` executable receives the request in TM_EXEC_REQUEST \
                      (schema 1: machine, local, cores, kind, timeout_ms, cwd, permissions, \
                      params) with the command argv appended untouched, and owns every routing \
                      decision. With no dispatcher configured, automatic execution runs here \
                      under local heavy admission, and --kind fails rather than being ignored. \
                      A peer command's process group ends with it: a server started in the \
                      background stops when the command returns, so keep it in the foreground \
                      under a longer --timeout.\n\n\
                      Examples:\n  tm exec build-host -- xcodebuild -workspace ...\n  \
                      tm exec -- cargo test\n  tm exec --kind build --machine build-host -- make all"
    )]
    Exec(Box<ExecArgs>),
    #[command(
        hide = true,
        about = "Submit a structured check to a configured landing receiver"
    )]
    LandingCheck(crate::landing_check::Args),
    #[command(
        hide = true,
        about = "Read a source file from an authorized project workspace"
    )]
    Source(SourceArgs),
    #[command(
        about = "Manage a session (resume, respawn, pause, handoff, rename, inbox)",
        long_about = "Inspect or control a session. With no subcommand, prints the current session identity and machine (--json for JSON).\n\n\
                      Use `tm session respawn <session> --resume --machine <host>` to move an idle detached agent to another machine."
    )]
    Session(Box<SessionVerbArgs>),
    #[command(about = "Worktree, drift, recovery and why: Git work owned by sessions")]
    Git {
        #[command(subcommand)]
        command: GitCommand,
    },
    // pinned runtime sources still invoke this spelling during build preparation.
    #[command(hide = true)]
    Worktree(WorktreeArgs),
    #[command(about = "The phone and desktop apps: connect, relay, alert, secret, messenger, open")]
    App {
        #[command(subcommand)]
        command: AppCommand,
    },
    #[command(name = "_session", hide = true)]
    InternalSession(Box<SessionArgs>),
    #[command(name = "_session-child", hide = true)]
    SessionChild {
        #[arg(long)]
        ready_socket: PathBuf,
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<OsString>,
    },
    #[command(name = "_spawn-delivery", hide = true)]
    SpawnDelivery { id: String, file: PathBuf },
    #[command(name = "_cleanup-session", hide = true)]
    CleanupSession { id: String },
    #[command(name = "_resource-stop", hide = true)]
    ResourceStop {
        #[command(subcommand)]
        resource: crate::session_resources::ResourceStop,
    },
    #[command(name = "_task-sync", hide = true)]
    TaskSync(TaskSyncArgs),
    #[command(
        visible_aliases = ["ls", "ps"],
        about = "Show live and recently closed Team Machine sessions (--latest prints just the id)"
    )]
    List(ListArgs),
    #[command(
        visible_alias = "msg",
        // `message` is what agents and people reach for; it was an unknown verb
        // whose suggestion list never mentioned `send`, so the obvious spelling
        // routes here instead of costing a round trip.
        alias = "message",
        about = "Send text into a live session (labelled as a send event)"
    )]
    Send(SendArgs),
    #[command(
        hide = true,
        about = "Mint or revoke a credential for one service and recipient"
    )]
    ServiceToken {
        #[command(subcommand)]
        command: crate::service_credentials::Command,
    },
    #[command(about = "Run something slow detached, then sleep instead of polling it")]
    Wait(WaitArgs),
    #[command(about = "Attach this terminal to a live session's raw PTY")]
    Attach(AttachArgs),
    #[command(
        about = "Show a projection of one session, projection first: `tm show turns <session>` (record | context | turns | mail | changes | prompts | output)"
    )]
    Show(ShowArgs),
    #[command(about = "Full-text search sessions, summaries, and external Codex logs")]
    Search(SearchArgs),
    #[command(about = "Manage synced context and local configuration")]
    Context(GlobalContextArgs),
    #[command(
        about = "Share a reply, text, a file, a folder, or a link",
        long_about = "Run tm share during a conversation turn to send its final reply when the turn ends.\n\nPass --message, a URL, file, folder, or localhost port to share immediately. Add --question to ask for a decision with or without an attachment.\n\nWithdraw a shared question with tm session inbox withdraw <ITEM_ID> <REASON>."
    )]
    Share(ShareArgs),
    #[command(
        about = "Create, list, update, and staff tasks",
        long_about = "Create, track, link, and staff tasks in this project or the global lane."
    )]
    Task(TaskArgs),
    #[command(about = "List, validate, or run configured workflows")]
    Workflow(WorkflowArgs),
    #[command(about = "List, inspect, edit, and control profiles")]
    Profile(AgentArgs),
    #[command(
        visible_alias = "kill",
        about = "End one session, a scope, or all live agents, along with the sub-agents they spawned"
    )]
    Stop(StopArgs),
    #[command(
        about = "Finish a session: record its result, notify its parent once, free its simulators and browsers"
    )]
    Finish(FinishArgs),
    #[command(
        hide = true,
        about = "Set a session auto-compaction limit for its next resume or respawn"
    )]
    CompactAt(CompactAtArgs),
    #[command(
        name = "finish-notice",
        hide = true,
        about = "Turn a child session's automatic finish message to its parent off or on",
        long_about = "A finished child messages its parent by default. --off stops routine notices for \
                      the session and --on restores it. Either way the child's result, handoff, \
                      waits and cleanup are recorded as usual, so read the outcome with `tm wait` \
                      or `tm show`. Errors, launch failures and open tasks that need an owner still notify. Launch a child already \
                      muted with `tm run --no-finish-notice`. The change applies to the next finish; \
                      a session on another machine takes it through `tm run --machine <machine> --wait -- tm finish-notice`."
    )]
    FinishNotice(FinishNoticeArgs),
    #[command(about = "Select and inspect provider accounts")]
    Account(AccountArgs),
    #[command(hide = true, about = "Read or record dated fleet policies")]
    Policy(PolicyArgs),
    #[command(
        about = "Run or supervise the local daemon (serve|api|install|restart|status|logs|uninstall)"
    )]
    Daemon(DaemonArgs),
    // deployment scripts invoke these operations across mixed daemon versions.
    #[command(hide = true)]
    Cloud {
        #[command(subcommand)]
        command: DeploymentCloudCommand,
    },
    #[command(
        about = "Set up Team Machine on this computer",
        long_about = "Set up Team Machine on this computer. Run `tm setup` to check installed agents, sign in and start the daemon."
    )]
    Setup(SetupArgs),
    #[command(about = "Inspect or rename this machine's stable identity")]
    Machine(MachineArgs),
    #[command(
        hide = true,
        about = "Run a command in a heavy or quiet resource window granted from machine policy, or list windows",
        long_about = "Run a command in a resource window granted from machine policy (plans/fleet-policy.md).\n\n\
                      `tm window run heavy -- <command>` runs admitted heavy work in one of this machine's \
                      `machines.<m>.heavy_windows` slots. A heavy window without `--timeout` never queues: a refused heavy admission \
                      exits 75 at once unless `--wait` or `--service` holds it, and `--local` keeps that on this host. `tm window run quiet -- <command>` is exclusive: \
                      a waiting request drains later heavy work, allowing one eligible heavy turn when outside activity or requested thresholds block it. A waiter's reason names each holder. While a quiet window runs the machine \
                      takes no placed sessions. Callers may set the admission wait with \
                      --timeout (exit 75), which makes `tm window run quiet` a valid `tm wait --exec` watcher. The command runs \
                      in its own process group with TM_WINDOW set; the wrapper ends its whole group on exit. \
                      Inside a heavy command, `tm window release` returns admission for light work while cleanup stays active."
    )]
    Window(WindowArgs),
    #[command(
        hide = true,
        name = "schedules",
        about = "List schedules or run one now"
    )]
    ScheduledCommands(ScheduledCommandsArgs),
    #[command(name = "_disk-refresh", hide = true)]
    DiskRefresh {
        #[arg(long, conflicts_with = "continuation")]
        force: bool,
        #[arg(long)]
        continuation: bool,
    },
    #[command(name = "_classify", hide = true)]
    Classify(ClassifyArgs),
}

const SECRET_LONG_ABOUT: &str = "Print a password saved on the owner's phone once they approve it with Face ID.\n\nThe request arrives as a question in the app; approving seals the password to this one command, which prints it to stdout. A denial or timeout prints nothing and exits 1. Use it inline in a script: `echo \"$(tm app secret studio-sudo)\" | sudo -S ...`.";

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
struct SessionVerbArgs {
    #[command(flatten)]
    whoami: WhoamiArgs,
    #[command(subcommand)]
    command: Option<SessionCommand>,
}

#[derive(Subcommand, Debug)]
enum SessionCommand {
    #[command(
        about = "Find a session by description and resume it (attach if live, else relaunch)"
    )]
    Resume(ResumeArgs),
    #[command(
        about = "Restart a detached/headless agent from fresh context, or keep its native thread with --resume"
    )]
    Respawn(Box<RespawnArgs>),
    #[command(
        name = "continue",
        visible_alias = "cont",
        about = "Resume one session, a scope, or all live agents"
    )]
    Continue(ContinueArgs),
    #[command(about = "Interrupt one session, a scope, or all live agents")]
    Interrupt(InterruptArgs),
    #[command(
        about = "Pause a session or agent: nothing automated reaches it until `tm session pause --off`",
        long_about = "Pausing keeps the session alive and idle. Agent mail, urgent mail, finish notices, \
                      `tm wait` wakes, `tm session wake`, schedules and loop prompts are held durably; a \
                      person's own message still goes through. A relaunch or `tm profile start` stays paused. \
                      `--off` lifts the pause: five or fewer held messages are delivered as one batch, \
                      and more are offered in the app as attachments to send or clear."
    )]
    Pause(PauseArgs),
    #[command(about = "Wake a sleeping session now, or after a delay")]
    Wake(WakeArgs),
    #[command(
        visible_alias = "reply",
        about = "Answer a session's question (labelled as an answer event)"
    )]
    Answer(AnswerArgs),
    #[command(
        name = "command",
        visible_aliases = ["cmd", "slash"],
        about = "Run a slash command in a live session (labelled as a command event)"
    )]
    Slash(CommandArgs),
    #[command(about = "Low-level raw input into a session's terminal (key | type | bytes)")]
    Input(InputArgs),
    #[command(about = "Hand off a session's summary + recent activity to another agent")]
    Handoff(HandoffArgs),
    #[command(
        name = "rename",
        alias = "slug",
        about = "Rename and pin a session's human-friendly slug"
    )]
    Slug(SlugArgs),
    #[command(
        about = "Set a session's parent in the session tree, or --root to detach it",
        long_about = "Set a session's parent in the session tree. The session keeps running on its current machine. The coordinator serializes parent changes so cycles cannot span machines. Pass --root to detach the session from its parent."
    )]
    Parent(ParentArgs),
    #[command(about = "Switch this session's shell to a configured target or local")]
    Shell { target: String },
    #[command(about = "Read the inbox: what agents have sent you")]
    Inbox(InboxArgs),
}

#[derive(Args, Debug)]
struct ParentArgs {
    #[arg(
        value_name = "SESSION",
        help = "Session id, slug, or alias to reparent"
    )]
    session: String,
    #[arg(
        value_name = "NEW_PARENT",
        required_unless_present = "root",
        help = "New parent session id, slug, or alias"
    )]
    parent: Option<String>,
    #[arg(
        long,
        conflicts_with = "parent",
        help = "Detach the session from its parent so it becomes a root"
    )]
    root: bool,
    #[arg(long, help = "Print the result as JSON")]
    json: bool,
}

#[derive(Subcommand, Debug)]
enum GitCommand {
    #[command(about = "Create, list, remove, and prune managed worktrees")]
    Worktree(WorktreeArgs),
    #[command(about = "Inspect uncommitted, unpublished, diverged, and unowned Git work")]
    Drift(DriftArgs),
    #[command(about = "Archive uncommitted primary work or reconcile stale dirty checkouts")]
    Recovery(RecoveryArgs),
    #[command(about = "Trace why a commit, line, or session exists")]
    Why(WhyArgs),
}

#[derive(Subcommand, Debug)]
enum AppCommand {
    #[command(about = "Pair the Team Machine phone app to this machine and print a QR and link")]
    Connect(ConnectArgs),
    #[command(about = "Manage relay access and phone pairing")]
    Relay(RelaySubcommand),
    #[command(about = "Alert the user in connected apps; --strong also uses system notifications")]
    Alert(AlertArgs),
    #[command(
        about = "Print a password saved on the owner's phone once they approve it with Face ID",
        long_about = SECRET_LONG_ABOUT
    )]
    Secret(SecretArgs),
    #[command(about = "Manage connected Slack and Telegram bots")]
    Messenger(MessengerSubcommand),
    #[command(
        name = "open",
        about = "Open the web app, or start its dev server from a source build"
    )]
    Open(GuiArgs),
}

#[derive(Args, Debug, Clone)]
pub struct UsageArgs {
    #[arg(long, default_value = "24h", help = "Window to count, e.g. 24h or 7d")]
    pub since: String,
    #[arg(long, default_value_t = 8, help = "Rows to show per table")]
    pub top: usize,
    #[arg(long, value_enum, help = "Show one table")]
    pub by: Option<crate::commands::usage::UsageGroup>,
    #[arg(long, help = "Output the full data as JSON")]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct WhoamiArgs {
    #[arg(long, help = "Output identity as JSON")]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct LoadArgs {
    #[arg(long, help = "Output machine and governor state as JSON")]
    pub json: bool,
    #[arg(long, help = "Inspect local machine directly without calling daemon")]
    pub local: bool,
    #[arg(long, conflicts_with_all = ["json", "local"], help = "Read only local VM memory pressure")]
    pub memory_pressure: bool,
    #[arg(long, hide = true, conflicts_with_all = ["json", "local", "memory_pressure"])]
    pub agent_screen_recording: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ClassifyArgs {
    pub comm: String,
    #[arg(default_value = "")]
    pub args: String,
    #[arg(default_value = "1000")]
    pub uid: u32,
    #[arg(default_value = "0")]
    pub sim_ancestor: String,
    #[arg(default_value = "0")]
    pub tm_ancestor: String,
    #[arg(default_value = "0")]
    pub interactive_ancestor: String,
    #[arg(long = "ancestor-comm")]
    pub ancestor_comms: Vec<String>,
}

#[derive(Args, Debug)]
struct GuiArgs {
    #[arg(
        last = true,
        value_name = "ARGS",
        help = "Extra arguments forwarded to `bun run dev`"
    )]
    args: Vec<OsString>,
}

#[derive(Args, Debug)]
struct WaitArgs {
    #[arg(
        value_name = "JOB",
        help = "Read a started job's state, or `cancel <job>` to stop one"
    )]
    job: Option<String>,
    #[arg(
        value_name = "TARGET",
        help = "Target job when the first argument is `cancel`"
    )]
    target: Option<String>,
    #[arg(
        long,
        value_name = "COMMAND",
        conflicts_with_all = ["job", "list", "supervise", "cancel"],
        help = "Shell command to run detached. When it finishes it wakes the session, unless it exits 80 (the waiter already has the result). A command that finishes while arming (within eight seconds, or five for an execution target) prints its result from this call instead. Refused if this session already has a live job on the same command. Commands starting with ssh are refused because the timeout cannot reach the remote side: use `tm run --wait --machine <machine> --wait-timeout <d> -- <cmd>`"
    )]
    exec: Option<String>,
    #[arg(
        long,
        requires = "exec",
        help = "Rearm this --exec watcher after a reboot with its original deadline. Reply, task, board and delayed-wake watchers always recover on their own; a local PID watch is recorded as exited"
    )]
    rearm_on_reboot: bool,
    #[arg(
        long,
        value_name = "SESSION",
        num_args = 1..,
        conflicts_with_all = ["job", "list", "supervise", "cancel", "exec"],
        help = "Wait for replies or handoffs from spawned agents. The first to reply, finish, ask, end or stall wakes you. --timeout counts time with no progress from any of them, so agents that are still working never trip it"
    )]
    reply: Vec<String>,
    #[arg(
        long,
        value_name = "TASK",
        conflicts_with_all = ["job", "list", "supervise", "cancel", "exec", "reply"],
        help = "Wait for a task to be done or blocked, or for its unfinished claim to be released"
    )]
    task: Option<String>,
    #[arg(
        long,
        value_name = "LANE",
        requires = "digest",
        conflicts_with_all = ["job", "target", "list", "supervise", "cancel", "exec", "reply", "task", "pid", "transfer", "open", "process_exit"],
        help = "Wait for new blockers, a group of completed tasks, or a digest of unread changes on a lane task"
    )]
    board: Option<String>,
    #[arg(
        long,
        requires = "board",
        help = "Wake when this many tasks are newly done"
    )]
    done: Option<usize>,
    #[arg(
        long,
        requires = "board",
        help = "Interval for a digest of unread changes, such as 20m"
    )]
    digest: Option<String>,
    #[arg(
        long,
        value_name = "PID",
        conflicts_with_all = ["job", "target", "list", "supervise", "cancel", "exec", "reply", "task", "transfer", "open", "process_exit"],
        help = "Wait once for this local process to exit. The wake shows it ended, not that it succeeded, so read the original command's receipt. For a command you have not started yet, use --exec"
    )]
    pid: Option<u32>,
    #[arg(
        long,
        value_name = "PID",
        conflicts_with_all = ["job", "target", "list", "supervise", "cancel", "exec", "reply", "task", "pid", "transfer", "open", "board", "session", "wall_timeout", "label", "json", "full"],
        help = "Wait in the foreground for a local process to exit. Exits 0 when the process ends or is already gone, 1 on --timeout. Success is in the original receipt"
    )]
    process_exit: Option<u32>,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Deadline for the command (default 30m, max 12h). A watcher that reports progress through $TM_WAIT_PROGRESS (watch-ci, reply watchers) restarts the clock, so the deadline then counts time with no progress, still capped at 12h. A monitor that reports healthy coverage through $TM_WAIT_OBSERVED never restarts it, but two healthy expiries may rearm"
    )]
    timeout: Option<String>,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Maximum wall time from the start, even when the watcher reports progress (max 12h)"
    )]
    wall_timeout: Option<String>,
    #[arg(long, value_name = "TEXT", help = "What this wait is for")]
    label: Option<String>,
    #[arg(
        long,
        value_name = "SESSION",
        help = "Session to wake when the command finishes (default: the calling session). From a session, the target must be on the same machine. Your credentials do not carry over to another session"
    )]
    session: Option<String>,
    #[arg(
        long,
        help = "Run --exec or resolve --pid on this machine instead of the workspace's execution target"
    )]
    local: bool,
    #[arg(
        long,
        help = "List this session's wait jobs, or --session's. Outside a session, lists the running ones. For a session on another machine, lists its open waits on every machine"
    )]
    list: bool,
    #[arg(
        long,
        requires = "list",
        help = "With --list, every wait job on this machine"
    )]
    all: bool,
    #[arg(
        long,
        value_name = "JOB",
        conflicts_with_all = ["exec", "list", "supervise"],
        help = "Cancel a running wait job without waking the session"
    )]
    cancel: Option<String>,
    #[arg(
        long,
        value_name = "JOB",
        conflicts_with_all = ["job", "exec", "list", "supervise", "cancel", "reply", "open"],
        help = "Move a running wait job to a live --session successor without restarting its command. A job armed by a session needs a successor on the job's machine. Run this on the machine where the job started"
    )]
    transfer: Option<String>,
    #[arg(
        long,
        value_name = "SESSION",
        conflicts_with_all = ["exec", "list", "supervise", "cancel", "reply"],
        help = "Ask the fleet whether SESSION is waiting on a wait job or running a command it started (such as a provider background task). Exits 0 and lists each open job with its machine, 1 if none, 2 if the fleet did not answer. Check this before calling a session idle"
    )]
    open: Option<String>,
    #[arg(
        long,
        help = "Print the masked command and whole log; with --list, print every job"
    )]
    full: bool,
    #[arg(long, help = "Emit the job record as JSON")]
    json: bool,
    #[arg(
        long,
        value_name = "JOB",
        hide = true,
        help = "Internal: run the detached supervisor for a job"
    )]
    supervise: Option<String>,
}

#[derive(Args, Debug)]
struct WakeArgs {
    #[arg(value_name = "SESSION", help = "Session to wake")]
    session: String,
    #[arg(
        short = 'm',
        long = "message",
        value_name = "TEXT",
        help = "What to tell the session on wake"
    )]
    message: String,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Wake after this long instead of now (max 12h)"
    )]
    r#in: Option<String>,
    #[arg(
        long,
        help = "Deliver even when the target has been idle over an hour and its prompt cache is cold"
    )]
    wake_cold: bool,
    #[arg(long, help = "Emit the result as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct AlertArgs {
    #[arg(value_name = "MESSAGE", default_value = "Agent needs your attention")]
    message: String,
    #[arg(long, default_value = "Team Machine", help = "Notification title")]
    title: String,
    #[arg(
        long,
        value_name = "LEVEL",
        value_parser = ["info", "warn", "critical"],
        help = "How much response this needs. warn and critical forward to the coordinator and are what triage reads; inbox rules match on it"
    )]
    severity: Option<String>,
    #[arg(
        long,
        conflicts_with = "subtle",
        help = "Use a system notification in addition to the in-app alert"
    )]
    strong: bool,
    #[arg(
        long,
        help = "Sound only, no system notification, whatever the severity implies"
    )]
    subtle: bool,
    #[arg(
        long = "ref",
        value_name = "URL",
        help = "A run, issue, or dashboard URL, handed to whoever triages this"
    )]
    reference: Option<String>,
    #[arg(
        long,
        value_name = "WHAT",
        value_parser = ["handled", "accepted"],
        help = "Require scheduled handling, or accepted for durable coordinator receipt"
    )]
    require: Option<String>,
    #[arg(
        long = "no-local",
        help = "Only broadcast to connected Team Machine apps"
    )]
    no_local: bool,
    #[arg(
        long,
        conflicts_with_all = ["strong", "subtle", "require", "no_local"],
        help = "Machine housekeeping for agents: mail the configured machine owner instead of the user's inbox and phone"
    )]
    agents: bool,
    #[arg(long, help = "Emit the delivery result as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ArtifactsArgs {
    #[command(subcommand)]
    command: ArtifactsCommand,
}

#[derive(Subcommand, Debug)]
enum ArtifactsCommand {
    #[command(about = "Print a session's manifest, effective config, and artifact paths")]
    Show(ArtifactsShowArgs),
    #[command(about = "Report local artifact existence and the last sync attempt per artifact")]
    Status(ArtifactsStatusArgs),
    #[command(about = "List configured rclone destinations after config/profile layering")]
    Destinations(ArtifactsDestinationsArgs),
    #[command(about = "Sync a session's artifacts to a configured rclone destination")]
    Sync(ArtifactsSyncArgs),
    #[command(name = "final-sync", hide = true)]
    FinalSync(ArtifactsFinalSyncArgs),
    #[command(
        about = "Stop future remote copies of a session's artifacts, live or exited",
        long_about = "Stop future remote copies of a session's artifacts, live or exited. Applies to the next debounced tick, the final sync, manual sync and backfill. Local files and objects already copied stay as they are. Narrowing is one-way and each call is recorded with its actor and reason. Run it on the machine that hosts the session (`tm run --wait --machine <machine> -- tm machine artifacts narrow ...`)."
    )]
    Narrow(ArtifactsNarrowArgs),
    #[command(
        visible_alias = "sync-all",
        about = "Backfill historical session artifacts with bounded parallelism"
    )]
    Backfill(ArtifactsBackfillArgs),
    #[command(
        name = "index-history",
        about = "Index the stored compact agent history so `tm search --archive` can query it"
    )]
    IndexHistory(ArtifactsIndexHistoryArgs),
}

#[derive(Args, Debug)]
struct ArtifactsShowArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(long, help = "Emit the manifest as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ArtifactsStatusArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(long, help = "Emit the status as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ArtifactsDestinationsArgs {
    #[arg(long, help = "Emit the destinations as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ArtifactsSyncArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        long,
        value_name = "NAME",
        help = "Destination to sync to (default: configured default_destination)"
    )]
    destination: Option<String>,
    #[arg(
        long,
        value_name = "KIND",
        help = "Limit to one artifact class: transformed|terminal|provider_raw|summaries"
    )]
    kind: Option<String>,
    #[arg(long, help = "Print the planned copies without invoking rclone")]
    dry_run: bool,
}

#[derive(Args, Debug)]
struct ArtifactsNarrowArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        long = "kind",
        value_name = "KIND",
        action = ArgAction::Append,
        help = "Artifact class to stop syncing; repeatable. Default: all of transformed, terminal, provider_raw, summaries"
    )]
    kinds: Vec<String>,
    #[arg(long, help = "Why sync is being narrowed, recorded with the change")]
    reason: String,
}

#[derive(Args, Debug)]
struct ArtifactsFinalSyncArgs {
    #[arg(value_name = "SESSION", help = "Session id")]
    session: String,
}

#[derive(Args, Debug)]
struct ArtifactsIndexHistoryArgs {
    #[arg(
        long,
        default_value_t = 8,
        value_name = "N",
        help = "Parallel sessions to read (max 32)"
    )]
    concurrency: usize,
    #[arg(long, help = "Discard the stored index and index every session again")]
    rebuild: bool,
    #[arg(
        long,
        help = "Count the sessions that would be indexed without reading them"
    )]
    dry_run: bool,
}

#[derive(Args, Debug)]
struct ArtifactsBackfillArgs {
    #[arg(
        long,
        value_name = "NAME",
        help = "Destination to sync to (default: configured default_destination)"
    )]
    destination: Option<String>,
    #[arg(
        long = "kind",
        value_name = "KIND",
        action = ArgAction::Append,
        help = "Artifact class to include; repeatable. Default: transformed, summaries, provider_raw"
    )]
    kinds: Vec<String>,
    #[arg(
        long,
        default_value_t = 4,
        value_name = "N",
        help = "Parallel sessions to sync (default 4, max 6)"
    )]
    concurrency: usize,
    #[arg(
        long,
        help = "Retry artifacts already marked successfully synced to the same remote path"
    )]
    force: bool,
    #[arg(long, help = "Print planned work without invoking rclone")]
    dry_run: bool,
    #[arg(
        long,
        value_name = "SCOPE",
        help = "Limit the backfill to one scope (default: all scopes)"
    )]
    scope: Option<String>,
    #[arg(
        long,
        help = "Write compact redacted conversation history to the retention destination instead of ordinary artifact copies; ignores --kind and --destination"
    )]
    history: bool,
    #[arg(
        long,
        value_name = "REMOTE",
        requires = "history",
        help = "Compact the legacy artifact bucket at this rclone path instead of local sessions; raises the concurrency limit to 32"
    )]
    legacy_source: Option<String>,
    #[arg(
        long,
        requires = "legacy_source",
        help = "After a session's compact history is stored and read back, delete its legacy raw and log objects when the history carries the provider's own prose; other sessions stay untouched"
    )]
    delete_legacy: bool,
}

#[derive(Args, Debug)]
struct RunArgs {
    #[arg(
        value_name = "TARGET",
        num_args = 0..,
        help = "Configured runner or group, with optional machine prefix and trailing prompt words"
    )]
    target: Vec<String>,
    #[arg(
        short = 'm',
        long,
        value_name = "MODEL",
        help = "Model to run, with the runner or group supplying defaults"
    )]
    model: Option<String>,
    #[arg(
        short = 'e',
        long,
        value_name = "EFFORT",
        help = "Effort level (`light`, `standard`, `hard`, `max`) or runner-specific value (e.g. `low`, `medium`, `high`)"
    )]
    effort: Option<String>,
    #[arg(
        long,
        value_name = "GROUP",
        help = "Configured runner group (fallback when combined with --runner)"
    )]
    group: Option<String>,
    #[arg(
        long,
        value_name = "RUNNER",
        help = "Configured runner or model and effort (tried first when combined with --group)"
    )]
    runner: Option<String>,
    #[arg(
        long = "profile",
        value_name = "PROFILE",
        help = "Profile to run as: its prompt and permissions (default: the built-in default profile)"
    )]
    agent: Option<String>,
    #[arg(
        short = 'p',
        long,
        value_name = "TEXT",
        help = "Initial prompt sent once the session is ready (or terminal input for shells)"
    )]
    prompt: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Working directory for the new session"
    )]
    cwd: Option<PathBuf>,
    #[arg(
        short = 'w',
        long,
        value_name = "SLUG",
        help = "Create or reuse a managed git worktree (`<project>-<slug>`) for this session"
    )]
    worktree: Option<String>,
    #[arg(
        short = 's',
        long,
        value_name = "SLUG",
        help = "Set and pin the session slug (title and handle, e.g. `port-legacy-tests`)"
    )]
    slug: Option<String>,
    #[arg(
        long,
        value_name = "TASK_ID",
        help = "Claim this task for the session and include its context in the first prompt"
    )]
    task: Option<String>,
    #[arg(long, help = "Print the resolved launch plan without launching")]
    dry_run: bool,
    #[arg(
        long,
        help = "Emit output as JSON (dry-run plan or detached launch receipt)"
    )]
    json: bool,

    #[arg(
        long,
        value_name = "MACHINE",
        help_heading = "Multi-Machine & Accounts",
        help = "Launch on another machine by id, label, or hostname"
    )]
    machine: Option<String>,
    #[arg(
        long,
        conflicts_with = "machine",
        help_heading = "Multi-Machine & Accounts",
        help = "Launch on this machine regardless of placement policy"
    )]
    here: bool,
    #[arg(
        long,
        value_name = "POOL",
        conflicts_with_all = ["machine", "here"],
        help_heading = "Multi-Machine & Accounts",
        help = "Choose a free machine from this configured machine pool"
    )]
    pool: Option<String>,
    #[arg(
        long,
        value_name = "TARGET",
        help_heading = "Multi-Machine & Accounts",
        help = "Configured shell execution target; the agent stays on its launch machine"
    )]
    execution_target: Option<String>,
    #[arg(
        long,
        value_name = "SELECTOR",
        value_delimiter = ',',
        conflicts_with_all = ["runner", "group"],
        help_heading = "Multi-Machine & Accounts",
        help = "Try these groups or models with effort in order (repeat or comma-separate)"
    )]
    who: Vec<crate::launch_shorthand::LaunchSelector>,
    #[arg(
        long,
        value_name = "ACCOUNT",
        help_heading = "Multi-Machine & Accounts",
        help = "Account selector: active, project, or a configured account name"
    )]
    account: Option<String>,
    #[arg(
        long = "account-strategy",
        value_name = "STRATEGY",
        help_heading = "Multi-Machine & Accounts",
        help = "Account routing strategy: fixed, preferred_then_fallback, round_robin, least_used, manual"
    )]
    account_strategy: Option<String>,
    #[arg(
        long = "account-pool",
        value_name = "A,B",
        value_delimiter = ',',
        help_heading = "Multi-Machine & Accounts",
        help = "Ordered fallback/load-balancing account pool for the selected provider"
    )]
    account_pool: Vec<String>,

    #[arg(
        long,
        help_heading = "Jobs & Windows",
        help = "Wait for the command or session to complete and print its output"
    )]
    wait: bool,
    #[arg(
        long = "wait-timeout",
        value_name = "DURATION",
        help_heading = "Jobs & Windows",
        help = "Maximum duration to wait when --wait is enabled (e.g. 30s, 5m)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        help_heading = "Jobs & Windows",
        help = "Print only the session id (or launch token for a detached --worktree launch)"
    )]
    quiet: bool,
    #[arg(
        long,
        value_enum,
        help_heading = "Jobs & Windows",
        help = "Admission window for a command job (heavy, narrow, or quiet)"
    )]
    window: Option<JobWindow>,
    #[arg(
        long,
        value_name = "N",
        help_heading = "Jobs & Windows",
        help = "CPU cores required for the command job"
    )]
    cores: Option<u32>,
    #[arg(
        long,
        value_name = "DURATION",
        help_heading = "Jobs & Windows",
        help = "Maximum duration for the admitted command (e.g. 60s)"
    )]
    max: Option<String>,
    #[arg(
        long,
        value_name = "COMMAND",
        help_heading = "Jobs & Windows",
        help = "Shell command to run under narrow admission before queuing the main job"
    )]
    prepare: Option<String>,
    #[arg(
        long,
        value_name = "KIND",
        help_heading = "Jobs & Windows",
        help = "Job kind declared in .team-machine/execution.json"
    )]
    kind: Option<String>,
    #[arg(
        long = "min-os",
        value_name = "VERSION",
        help_heading = "Jobs & Windows",
        help = "Minimum numeric OS version required when selecting a host from --pool (e.g. 27.0)"
    )]
    min_os: Option<String>,
    #[arg(
        long = "param",
        value_name = "KEY=VALUE",
        help_heading = "Jobs & Windows",
        help = "Additional job or admission parameter (repeatable)"
    )]
    params: Vec<String>,
    #[arg(
        long = "stdin",
        help_heading = "Jobs & Windows",
        help = "Wait for piped stdin to reach EOF and forward it to the job"
    )]
    stdin: bool,

    #[arg(
        long,
        value_name = "PERMISSION_SET",
        help_heading = "Advanced",
        help = "Permission set for the session, or an explicit narrowing of --profile"
    )]
    permissions: Option<String>,
    #[arg(
        long,
        value_name = "TOKENS",
        value_parser = clap::value_parser!(u64).range(1..),
        help_heading = "Advanced",
        help = "Auto-compaction limit in tokens; overrides agent, runner, and global defaults"
    )]
    compact_at: Option<u64>,
    #[arg(
        long,
        value_name = "SESSION",
        value_parser = parse_parent_id,
        help_heading = "Advanced",
        help = "Explicit parent session; ending it cascades to this launched session"
    )]
    parent_id: Option<String>,
    #[arg(
        long = "option",
        value_name = "KEY=VALUE",
        action = ArgAction::Append,
        help_heading = "Advanced",
        help = "Structured option exposed by the selected runner (repeatable)"
    )]
    options: Vec<String>,
    #[arg(
        long,
        value_name = "TAG",
        help_heading = "Advanced",
        help = "Skip models with this catalog tag when a group picks a runner (e.g. `slow`)"
    )]
    avoid: Vec<String>,
    #[arg(
        long,
        help_heading = "Advanced",
        help = "Treat this launch as private work (refuses contributor models)"
    )]
    private: bool,
    #[arg(
        long,
        help_heading = "Advanced",
        help = "Allow contributor models on an on-request repository for this launch"
    )]
    contributor: bool,
    #[arg(
        long = "no-sidecars",
        alias = "no-summarizer",
        help_heading = "Advanced",
        help = "Keep sidecar scripts away from this session"
    )]
    no_sidecars: bool,
    #[arg(
        long = "no-finish-notice",
        help_heading = "Advanced",
        help = "Suppress routine finish notices to the parent"
    )]
    no_finish_notice: bool,
    #[arg(
        long,
        requires = "worktree",
        conflicts_with = "in_place",
        help_heading = "Advanced",
        help = "Create a new --worktree without ignored-file hydration or setup commands"
    )]
    no_hydrate: bool,
    #[arg(
        long = "in-place",
        help_heading = "Advanced",
        help = "Stay in the current checkout even when worktree.default_for_run is set"
    )]
    in_place: bool,
    #[command(flatten)]
    artifacts: ArtifactOverrideArgs,

    #[arg(
        long,
        value_name = "TEXT",
        hide = true,
        help = "Documented authority authorizing a launch restricted by configured tier rules"
    )]
    tier_authority: Option<String>,
    #[arg(
        long = "inline-mode",
        value_name = "MODE",
        hide = true,
        help = "Explicit command mode: control or terminal; required with COMMAND and no runner"
    )]
    inline_mode: Option<crate::config_engine::RunnerMode>,
    #[arg(
        long = "inline-capture-provider-raw",
        value_name = "BOOL",
        hide = true,
        help = "Whether an explicit command emits provider-native protocol; required with COMMAND and no runner"
    )]
    inline_capture_provider_raw: Option<bool>,

    #[arg(
        value_name = "COMMAND",
        last = true,
        num_args = 0..,
        allow_hyphen_values = true,
        help = "Command and arguments after --"
    )]
    command: Vec<String>,
}

/// the admission a `tm run` command job asks for.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum JobWindow {
    Heavy,
    Narrow,
    Quiet,
}

impl JobWindow {
    fn as_str(self) -> &'static str {
        match self {
            Self::Heavy => "heavy",
            Self::Narrow => "narrow",
            Self::Quiet => "quiet",
        }
    }
}

/// a raw command that names job terms, or waits on a named machine (`--here`
/// included), is a job:
/// it runs once admitted, streams its output and exits with its status. this
fn window_place_request(args: WindowPlaceArgs) -> Result<crate::commands::window::WindowRequest> {
    let max_ms = args
        .max
        .as_deref()
        .map(crate::timeutil::parse_duration_ms)
        .transpose()?;
    anyhow::ensure!(max_ms != Some(0), "placement --max must be positive");
    Ok(crate::commands::window::WindowRequest::Place {
        need: crate::commands::window::PlaceNeed {
            named: false,
            pooled: args.pool.is_some(),
            cores: args.cores,
            max_ms,
            quiet_profile_max_ms: None,
            needs_agent_screen_recording: false,
            gpu: args.gpu,
            min_os: args.min_os,
            min_free_disk_gib: args.min_free_disk_gib,
            min_home_free_disk_gib: args.min_home_free_disk_gib,
            local_tree_free_gib: args.tree.as_deref().map(|tree| {
                crate::machine::disk_free_bytes_at(tree)
                    .map_or(0.0, |bytes| bytes as f64 / 2f64.powi(30))
            }),
            narrow: false,
        },
        machine: args.machine,
        pool: args.pool,
        window: args.window.unwrap_or(crate::windows::WindowKind::Heavy),
        wait: args.wait,
        timeout: args.timeout,
        json: args.json,
    })
}

/// build the command job request, or keep the ordinary session launch.
fn job_invocation(args: &RunArgs) -> Result<Option<Invocation>> {
    let terms = args.pool.is_some()
        || args.window.is_some()
        || args.cores.is_some()
        || args.max.is_some()
        || args.prepare.is_some()
        || args.kind.is_some()
        || args.min_os.is_some()
        || !args.params.is_empty()
        || args.stdin;
    if args.command.is_empty() {
        if terms {
            bail!("job options need a command after --");
        }
        return Ok(None);
    }
    let session_terms = args.slug.is_some()
        || args.worktree.is_some()
        || args.inline_mode.is_some()
        || args.parent_id.is_some()
        || args.task.is_some();
    if !terms && (session_terms || !(args.wait && (args.machine.is_some() || args.here))) {
        return Ok(None);
    }
    if session_terms {
        bail!(
            "a command job takes no --slug, --worktree, --inline-mode, --parent-id or --task; those launch a session"
        );
    }
    if !args.who.is_empty()
        || !args.target.is_empty()
        || args.runner.is_some()
        || args.group.is_some()
        || args.agent.is_some()
        || args.prompt.is_some()
    {
        bail!("a command job takes no profile, agent or prompt; pass only the command after --");
    }
    let max_ms = args
        .max
        .as_deref()
        .map(crate::timeutil::parse_duration_ms)
        .transpose()?;
    let profile_job = if args.machine.is_none() && args.kind.is_none() && args.window.is_none() {
        let profile = args
            .params
            .iter()
            .rev()
            .find_map(|term| term.strip_prefix("profile="));
        args.here && profile.is_some()
            || profile
                .map(crate::commands::window::configured_profile)
                .transpose()?
                .is_some_and(|profile| {
                    profile.window.is_some()
                        || profile.prepare.is_some()
                        || profile.max_ms.is_some()
                })
    } else {
        false
    };
    if args.machine.is_none()
        && args.pool.is_none()
        && args.kind.is_none()
        && (args.window.is_some() || profile_job || args.prepare.is_some())
    {
        let window = args.window;
        let mut argv = vec!["tm run".to_string()];
        if args.here || profile_job || args.prepare.is_some() {
            argv.push("--local".into());
        }
        // a quiet window always queues; a heavy one queues only when asked.
        if args.wait
            && window != Some(JobWindow::Quiet)
            && !args.params.iter().any(|param| param.starts_with("wait="))
        {
            argv.push("--wait".into());
        }
        if let Some(cores) = args.cores {
            argv.extend(["--cores".into(), cores.to_string()]);
        }
        if let Some(max) = &args.max {
            argv.extend(["--max".into(), max.clone()]);
        }
        if let Some(timeout) = &args.wait_timeout {
            argv.extend(["--timeout".into(), timeout.clone()]);
        }
        if window == Some(JobWindow::Narrow) {
            argv.push("--narrow".into());
        }
        // further terms are the window's own flags, named as the dispatcher's
        // local runner names them (`scripts/exec/window.ts`).
        for param in &args.params {
            let Some((key, value)) = param.split_once('=') else {
                bail!("--param takes key=value, got `{param}`");
            };
            let key = key.replace('_', "-");
            let flag = format!("--{key}");
            if matches!(
                key.as_str(),
                "local"
                    | "narrow"
                    | "hold-cores"
                    | "queue-between-quiet-windows"
                    | "no-cpu-pause"
                    | "independent"
                    | "service"
                    | "wait"
                    | "successor"
            ) {
                match value {
                    "true" => argv.push(flag),
                    "false" => {}
                    _ => bail!("--param {key} must be true or false"),
                }
            } else {
                argv.push(format!("{flag}={value}"));
            }
        }
        if let Some(prepare) = &args.prepare {
            argv.push(format!("--prepare={prepare}"));
        }
        if let Some(window) = window {
            argv.push(match window {
                JobWindow::Quiet => "quiet".into(),
                JobWindow::Heavy | JobWindow::Narrow => "heavy".into(),
            });
        }
        argv.push("--".into());
        argv.extend(args.command.iter().cloned());
        let window = match WindowRunArgs::try_parse_from(argv) {
            Ok(window) => window,
            Err(error) => {
                error.print()?;
                return Ok(Some(Invocation::Exit(2)));
            }
        };
        if let Some(cwd) = &args.cwd {
            std::env::set_current_dir(cwd)
                .with_context(|| format!("enter --cwd {}", cwd.display()))?;
        }
        return Ok(Some(Invocation::Window(window_run_request(window)?)));
    }

    let wait_timeout_ms = args
        .wait_timeout
        .as_deref()
        .map(crate::timeutil::parse_duration_ms)
        .transpose()?;
    let declared_job = args.kind.is_some();
    let has_param = |key: &str| {
        args.params
            .iter()
            .any(|param| param.split_once('=').is_some_and(|(name, _)| name == key))
    };
    let params = execution_params(
        args.params
            .iter()
            .cloned()
            .chain(
                args.window
                    .map(|window| format!("window={}", window.as_str())),
            )
            .chain(max_ms.map(|max_ms| format!("max_ms={max_ms}")))
            .chain((declared_job && args.wait && !has_param("wait")).then(|| "wait=true".into()))
            .chain(
                wait_timeout_ms
                    .filter(|_| declared_job && !has_param("admission_timeout_ms"))
                    .map(|ms| format!("admission_timeout_ms={ms}")),
            )
            .chain(
                args.min_os
                    .as_ref()
                    .map(|min_os| format!("min_os={min_os}")),
            )
            .chain(
                args.prepare
                    .as_ref()
                    .map(|prepare| format!("prepare={prepare}")),
            ),
    )?;
    Ok(Some(Invocation::Exec(Box::new(
        crate::commands::execution::ExecRequest {
            machine: args.machine.clone(),
            pool: args.pool.clone(),
            local: args.here,
            cores: args.cores,
            kind: args.kind.clone(),
            params,
            cwd: args.cwd.clone(),
            timeout: args.wait_timeout.clone(),
            local_command_timeout: None,
            permissions: args.permissions.clone(),
            wait_stdin: args.stdin,
            command: args.command.clone(),
        },
    ))))
}

fn execution_params(
    values: impl IntoIterator<Item = String>,
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut params = std::collections::BTreeMap::new();
    for param in values {
        let Some((key, value)) = param.split_once('=') else {
            bail!("--param takes key=value, got `{param}`");
        };
        if key.is_empty() {
            bail!("--param takes key=value with a non-empty key, got `{param}`");
        }
        if params.insert(key.to_owned(), value.to_owned()).is_some() {
            bail!("--param `{key}` was provided more than once");
        }
    }
    Ok(params)
}

#[derive(Args, Debug, Clone)]
struct ExecArgs {
    #[arg(
        long,
        value_name = "MACHINE",
        conflicts_with = "machine_positional",
        help = "Target machine id, label, or hostname"
    )]
    machine: Option<String>,

    #[arg(
        long,
        value_name = "POOL",
        conflicts_with_all = ["machine", "machine_positional", "local"],
        help = "Choose a free machine from this configured machine pool"
    )]
    pool: Option<String>,

    #[arg(
        long,
        conflicts_with_all = ["machine", "machine_positional", "pool"],
        help = "Run on this machine: automatic execution stays local"
    )]
    local: bool,

    #[arg(
        long,
        value_name = "N",
        help = "Cores the job needs, forwarded to the dispatcher or local admission"
    )]
    cores: Option<u32>,

    #[arg(
        long,
        value_name = "KIND",
        help = "Job kind for the configured execution dispatcher (needs engine execution.dispatcher)"
    )]
    kind: Option<String>,

    #[arg(
        long = "param",
        value_name = "KEY=VALUE",
        help = "Dispatcher parameter (repeatable); peer execution accepts wait=true|false for its implicit heavy window and window=narrow|heavy|quiet to name the window its command runs under"
    )]
    params: Vec<String>,

    #[arg(
        long,
        value_name = "PATH",
        help = "Explicit working directory (peer: on the target machine; automatic: defaults to the caller cwd)"
    )]
    cwd: Option<PathBuf>,

    #[arg(
        long = "timeout",
        value_name = "DURATION",
        help = "Peer: maximum wait for launch acknowledgement plus command output (e.g. 30s, 5m, default: 45m); relay launch delivery expires separately. Automatic: forwarded to the dispatcher as timeout_ms / bounds local command execution"
    )]
    timeout: Option<String>,

    #[arg(
        long = "permissions",
        value_name = "SET",
        help = "Permission set for remote execution (default: global:worker)"
    )]
    permissions: Option<String>,

    #[arg(
        long = "stdin",
        help = "Peer: wait for piped stdin to reach EOF and send all of it. Without this, a pipe that shows no data or EOF within 2s is treated as no input (and says so on stderr)"
    )]
    wait_stdin: bool,

    #[arg(
        value_name = "MACHINE",
        help = "Target machine id, label, or hostname (positional form)"
    )]
    machine_positional: Option<String>,

    #[arg(
        last = true,
        required = true,
        num_args = 1..,
        value_name = "COMMAND",
        help = "Command and arguments to execute, after --"
    )]
    command: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub struct SourceArgs {
    #[arg(
        long,
        value_name = "PROJECT_ID",
        help = "Project owning the source file"
    )]
    pub project: String,
    #[arg(
        value_name = "PATH",
        help = "Source file path relative to the project root"
    )]
    pub path: String,
}

#[derive(Args, Debug)]
struct AccountArgs {
    #[command(subcommand)]
    command: AccountCommand,
}

#[derive(Subcommand, Debug)]
enum AccountCommand {
    #[command(
        about = "Fresh input, cached input and output tokens by account, lane, agent, group or session"
    )]
    Usage(UsageArgs),
    #[command(about = "Add an account, sign in, and sync it to the fleet")]
    Add {
        provider: String,
        account: String,
        #[arg(long, value_name = "PATH")]
        home: Option<String>,
        #[arg(long, value_name = "PATH", conflicts_with = "home")]
        config_dir: Option<String>,
        #[arg(long = "default", help = "Make this the provider default account")]
        make_default: bool,
    },
    #[command(about = "Remove an account and its encrypted fleet snapshot")]
    Remove { provider: String, account: String },
    #[command(about = "Sign in again and sync an existing account")]
    Login {
        #[arg(value_name = "PROVIDER")]
        provider: String,
        #[arg(value_name = "ACCOUNT")]
        account: String,
        #[arg(long, help = "Read a Claude setup token from stdin")]
        oauth_token_stdin: bool,
    },
    #[command(about = "Persist the active provider account for daemon-spawned agents")]
    Use {
        #[arg(value_name = "PROVIDER", help = "configured account provider")]
        provider: String,
        #[arg(value_name = "ACCOUNT", help = "configured account name")]
        account: String,
    },
    #[command(about = "Print shell exports for an account selector")]
    Env {
        #[arg(value_name = "PROVIDER", help = "configured account provider")]
        provider: String,
        #[arg(
            value_name = "SELECTOR",
            help = "active, other, or a configured account name"
        )]
        selector: Option<String>,
    },
    // `default` (per-project account policy) was removed: it overrode the
    // active pointer `tm account use` writes. Use `tm account use` instead.
    #[command(
        visible_aliases = ["list", "ls"],
        about = "Table of configured accounts: sign-in, rate limits, reset, staleness"
    )]
    Status {
        #[arg(
            value_name = "PROVIDER",
            help = "configured account provider; omit for every provider"
        )]
        provider: Option<String>,
        #[arg(value_name = "ACCOUNT", help = "configured account name")]
        account: Option<String>,
        #[arg(
            long,
            value_enum,
            value_name = "WHICH",
            num_args = 0..=1,
            default_missing_value = "all",
            help = "Probe the provider before printing status; `due` probes only stale readings, as a scheduled pass"
        )]
        refresh: Option<crate::commands::account::Refresh>,
        #[arg(long, help = "Emit JSON")]
        json: bool,
    },
    #[command(about = "Pause an account so automatic routing skips it")]
    Pause {
        #[arg(value_name = "PROVIDER", help = "configured account provider")]
        provider: Option<String>,
        #[arg(value_name = "ACCOUNT", help = "configured account name")]
        account: Option<String>,
        #[arg(
            long,
            help = "Every configured account, or every account of PROVIDER when one is named"
        )]
        all: bool,
        #[arg(
            long,
            help = "Change only this machine; by default every machine in the fleet roster takes it"
        )]
        local: bool,
        #[arg(long, help = "Emit JSON")]
        json: bool,
    },
    #[command(about = "Clear a manual pause; status becomes unknown until refreshed")]
    Unpause {
        #[arg(
            value_name = "PROVIDER",
            help = "configured account provider; omit with --all"
        )]
        provider: Option<String>,
        #[arg(
            value_name = "ACCOUNT",
            help = "configured account name; omit with --all"
        )]
        account: Option<String>,
        #[arg(
            long,
            help = "Every paused account, or every paused account of PROVIDER when one is named"
        )]
        all: bool,
        #[arg(
            long,
            help = "Change only this machine; by default every machine in the fleet roster takes it"
        )]
        local: bool,
        #[arg(long, help = "Emit JSON")]
        json: bool,
    },
    #[command(hide = true)]
    LoginAudit,
}

#[derive(Args, Debug)]
struct MailArgs {
    #[arg(
        value_name = "SESSION",
        help = "Read one recipient's queue instead of summarizing every mailbox. Your own session, without --json or --history: also consumes what it prints, so it is not delivered again"
    )]
    session: Option<String>,
    #[arg(
        long,
        help = "Include recipients that are no longer live (their mail will never be delivered)"
    )]
    all: bool,
    #[arg(long)]
    json: bool,
    #[arg(
        long,
        help = "Single-recipient view only: include mail already delivered (kept as evidence)"
    )]
    history: bool,
}

#[derive(Args, Debug)]
struct PolicyArgs {
    #[command(subcommand)]
    action: PolicyAction,
}

#[derive(Subcommand, Debug)]
enum PolicyAction {
    List {
        #[arg(long)]
        topic: Option<String>,
        #[arg(long)]
        active: bool,
    },
    Append {
        topic: String,
        text: String,
        #[arg(long)]
        temporary: bool,
    },
    Edit {
        id: String,
        text: String,
    },
    Remove {
        id: String,
    },
}

#[derive(Args, Debug)]
struct InterruptArgs {
    #[arg(value_name = "SESSION", help = "Session id or alias to interrupt")]
    session: Option<String>,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session target to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(
        long,
        value_name = "SCOPE",
        help = "Interrupt every live agent in a scope"
    )]
    scope: Option<String>,
    #[arg(long, help = "Interrupt every live agent on this machine")]
    all: bool,
}

#[derive(Args, Debug)]
struct StopArgs {
    #[arg(long, help = "Record why this session is being stopped")]
    reason: Option<String>,
    #[arg(
        value_name = "SESSION",
        required_unless_present_any = ["scope", "all", "idle_headless"],
        value_parser = clap::builder::NonEmptyStringValueParser::new(),
        help = "Session id or alias to stop, or a launch token (lt-...) to fence a launch that has not started"
    )]
    session: Option<String>,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session target to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(long, value_name = "SCOPE", help = "Stop every live agent in a scope")]
    scope: Option<String>,
    #[arg(long, help = "Stop every live agent on this machine")]
    all: bool,
    #[arg(
        long,
        help = "Only target idle headless agents; dry-run unless --yes is passed"
    )]
    idle_headless: bool,
    #[arg(
        long,
        value_name = "DURATION",
        requires = "idle_headless",
        help = "Minimum idle age for --idle-headless cleanup, e.g. 2h or 45m"
    )]
    older_than: Option<String>,
    #[arg(
        long,
        requires = "idle_headless",
        help = "Actually stop --idle-headless cleanup matches"
    )]
    yes: bool,
    #[arg(
        long,
        requires = "session",
        conflicts_with_all = ["scope", "all", "idle_headless"],
        help = "Stop this session; worker sub-agents keep running as roots"
    )]
    preserve_children: bool,
    #[arg(
        long,
        value_name = "SESSION",
        help = "Move the stopped session's open tasks and live children to this live session before stopping"
    )]
    successor: Option<String>,
    #[arg(
        long,
        help = "Stop even though the session owns open tasks or live children (orphans them)"
    )]
    orphan_ok: bool,
}

#[derive(Args, Debug)]
struct FinishNoticeArgs {
    #[arg(value_name = "SESSION", help = "Child session id, slug, or alias")]
    session: String,
    #[arg(
        long,
        conflicts_with = "on",
        help = "Stop the finish message to the parent"
    )]
    off: bool,
    #[arg(long, help = "Send the finish message again")]
    on: bool,
}

#[derive(Args, Debug)]
struct CompactAtArgs {
    session: String,
    #[arg(value_parser = clap::value_parser!(u64).range(1..))]
    tokens: u64,
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct PauseArgs {
    #[arg(value_name = "SESSION", help = "Session id, slug, alias, or agent id")]
    session: String,
    #[arg(long, help = "Lift the pause and deliver what it held")]
    off: bool,
    #[arg(long, help = "Emit the result as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ThrottleArgs {
    #[arg(
        value_name = "SESSION",
        help = "Session id, slug, or alias whose inbox to configure (default: $TM_SESSION)"
    )]
    session: Option<String>,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Coalesce inbound agent messages into one delivery per window, e.g. `5m`"
    )]
    interval: Option<String>,
    #[arg(long, help = "Stop coalescing and release anything already queued")]
    off: bool,
    #[arg(
        long,
        help = "Deliver the queued window now. On your own session this pulls it into the \
                current turn. On another session it releases the window at that session's \
                next idle or errored moment."
    )]
    flush: bool,
    #[arg(long, help = "Emit the throttle state as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct RespawnArgs {
    #[arg(long, requires_all = ["resume", "machine"], help = "Carry descendants to the target too")]
    tree: bool,
    #[arg(
        long,
        requires = "resume",
        conflicts_with = "quiet",
        help = "Print the resume or move result as JSON"
    )]
    json: bool,
    #[arg(long, value_name = "SELECTOR", value_delimiter = ',', conflicts_with_all = ["runner", "group", "resume", "settle_request", "abandon_request"],
        help = "Try these groups or models with effort in order (repeat or comma-separate)")]
    who: Vec<crate::launch_shorthand::LaunchSelector>,
    #[arg(long, value_name = "REQUEST_ID",
        conflicts_with_all = ["abandon_request", "tier_authority", "confirm_model_change", "resume", "idle", "agent", "runner", "group", "effort", "effort_level", "account", "account_strategy", "account_pool", "permissions", "handoff", "cwd", "machine", "worktree", "execution_target", "slug", "task", "stop_first", "quiet", "reason"],
        help = "Finish this confirmed respawn request on its owning machine: complete custody, commit the successor link and slug, and retire the predecessor. Launches nothing")]
    settle_request: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        hide = true,
        help = "Documented authority authorizing a launch restricted by configured tier rules"
    )]
    tier_authority: Option<String>,

    #[arg(
        long,
        value_name = "TEXT",
        hide = true,
        conflicts_with_all = ["settle_request", "abandon_request"],
        help = "Owner's words authorizing this account change"
    )]
    account_authority: Option<String>,

    #[arg(
        value_name = "SESSION",
        help = "Detached/headless session id or alias to restart"
    )]
    session: String,
    #[arg(long, help = "Confirm a lower-tier or unranked replacement model")]
    confirm_model_change: bool,
    #[arg(
        long,
        help = "Keep the provider's conversation. Changing accounts for agy requires a fresh --handoff"
    )]
    resume: bool,
    #[arg(
        long,
        help = "Start idle. The brief and handoff stay pending, and the replacement starts no turn until its first send, which delivers them"
    )]
    idle: bool,
    #[arg(
        long = "profile",
        value_name = "PROFILE",
        help = "Launch the replacement with this profile"
    )]
    agent: Option<String>,
    #[arg(long, value_name = "RUNNER", help = "Runner for the replacement")]
    runner: Option<String>,
    #[arg(
        long,
        value_name = "GROUP",
        help = "Choose the replacement's runner from this group"
    )]
    group: Option<String>,
    #[arg(
        long,
        value_name = "EFFORT",
        help = "Reasoning effort for the replacement (e.g. `low`, `medium`, `high`)"
    )]
    effort: Option<String>,
    #[arg(
        short = 'e',
        long,
        value_name = "LEVEL",
        conflicts_with = "effort",
        help = "General effort level"
    )]
    effort_level: Option<String>,
    #[arg(
        long,
        value_name = "ACCOUNT",
        help = "Configured provider account for the replacement. With --resume, continue under that account when the provider supports it"
    )]
    account: Option<String>,
    #[arg(
        long,
        value_name = "STRATEGY",
        help = "Account routing strategy for the replacement"
    )]
    account_strategy: Option<String>,
    #[arg(
        long,
        value_name = "A,B",
        value_delimiter = ',',
        help = "Account pool for the replacement's provider"
    )]
    account_pool: Vec<String>,
    #[arg(
        long,
        value_name = "SET",
        help = "Permission set for the replacement instead of the recorded one (e.g. `global:worker`); a caller may only delegate a set it holds"
    )]
    permissions: Option<String>,
    #[arg(
        long,
        value_name = "FILE",
        help = "Read this optional handoff file (under 4 KB) after the replacement's original brief"
    )]
    handoff: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Workspace for the replacement. With --resume, this must be an active managed worktree of the same repository on the owning machine"
    )]
    cwd: Option<String>,
    #[arg(long, value_name = "MACHINE", help = "Replace on another machine")]
    machine: Option<String>,
    #[arg(
        long,
        value_name = "TREE",
        conflicts_with = "resume",
        help = "Create or reuse a managed worktree for the replacement"
    )]
    worktree: Option<String>,
    #[arg(
        long,
        value_name = "TARGET",
        help = "Execution target for the replacement shell, or local"
    )]
    execution_target: Option<String>,
    #[arg(long, value_name = "SLUG", help = "Name for the replacement session")]
    slug: Option<String>,
    #[arg(long, value_name = "TASK", help = "Attach a task to the replacement")]
    task: Option<String>,
    #[arg(
        long,
        requires = "cwd",
        help = "With --resume --cwd, stop a working session first and relocate it instead of refusing until it is idle; the replacement continues the cut turn in the new tree"
    )]
    stop_first: bool,
    #[arg(long, help = "Print only the new session id")]
    quiet: bool,
    #[arg(
        long,
        value_name = "REQUEST_ID",
        requires = "reason",
        conflicts_with_all = ["tier_authority", "confirm_model_change", "resume", "idle", "agent", "runner", "group", "effort", "effort_level", "account", "account_strategy", "account_pool", "handoff", "cwd", "machine", "worktree", "execution_target", "slug", "task", "stop_first", "quiet"],
        help = "Launch nothing. Retire an unsettled respawn whose executor is gone. A live predecessor is allowed only when its staged successor has ended and holds no custody. The request is not continued"
    )]
    abandon_request: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        requires = "abandon_request",
        help = "Why the request is abandoned, recorded on its receipt"
    )]
    reason: Option<String>,
}

#[derive(Args, Debug)]
struct ContinueArgs {
    #[arg(value_name = "SESSION", help = "Session id or alias to resume")]
    session: Option<String>,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session target to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(
        long,
        value_name = "SCOPE",
        help = "Resume every live agent in a scope"
    )]
    scope: Option<String>,
    #[arg(long, help = "Resume every live agent on this machine")]
    all: bool,
    #[arg(long, value_name = "TEXT", help = "Resume text (default: continue)")]
    text: Option<String>,
}

#[derive(Args, Debug)]
struct HandoffArgs {
    #[arg(
        value_name = "TO",
        help = "Recipient session id or alias that should resume the work (omit with --native)"
    )]
    to: Option<String>,
    #[arg(
        long,
        value_name = "FROM",
        help = "Source session id (default: TM_SESSION when invoked by an agent)"
    )]
    from: Option<String>,
    #[arg(
        short = 'm',
        long,
        value_name = "TEXT",
        help = "Extra context appended to the handoff prompt"
    )]
    message: Option<String>,
    #[arg(
        long,
        value_name = "N",
        default_value_t = 50,
        help = "How many denoised recent lines to include from the source PTY"
    )]
    lines: usize,
    #[arg(
        long,
        conflicts_with = "native",
        help = "Full fidelity: park the source's whole transcript in a durable file and point the recipient at it. With no recipient, also spawns the fresh session that receives it."
    )]
    full: bool,
    #[arg(
        long = "profile",
        value_name = "PROFILE",
        requires = "full",
        conflicts_with = "to",
        help = "Profile for the session --full spawns (default: the source session's profile)"
    )]
    agent: Option<String>,
    #[arg(
        long,
        conflicts_with = "native",
        help = "Record the durable handoff only; don't inject as a prompt into the recipient"
    )]
    passive: bool,
    #[arg(
        long,
        help = "Spawn a fresh session that resumes the original provider session (claude --resume or codex resume) and restores its uncommitted work, with the summary as the first message. Needs no recipient."
    )]
    native: bool,
    #[arg(
        long,
        help = "Stop the source session after the handoff is delivered (cascades to its sub-agents). Skipped when the handoff could not be delivered."
    )]
    stop_source: bool,
    #[arg(
        long,
        help = "Deliver even when the recipient has been idle over an hour and its prompt cache is cold"
    )]
    wake_cold: bool,
}

#[derive(Args, Debug)]
struct FinishArgs {
    #[arg(
        value_name = "SESSION",
        help = "Session id or alias (default: this session)"
    )]
    session: Option<String>,
    #[arg(
        long,
        short = 'm',
        value_name = "TEXT",
        help = "Final result text for the parent (required, or --handoff, when finishing yourself)"
    )]
    message: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "UTF-8 handoff file (up to 4096 bytes), or the handoff text itself; shared temp root files need the session id",
        long_help = "UTF-8 handoff file for the parent, at most 4096 bytes.\n\n\
            Use a private directory, e.g. /tmp/$TM_SESSION/handoff.md. Nested private directories do not need a session id in their path.\n\n\
            Files directly in /tmp, /var/tmp, the system temp directory, or a claude-* directory directly under those roots must include the finishing session id in the resolved path, e.g. /tmp/handoff-$TM_SESSION.md.\n\n\
            Text with spaces that names no file is sent as the result, like -m."
    )]
    handoff: Option<String>,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Grace before the daemon closes the session, e.g. 5m (default 5m)"
    )]
    grace: Option<String>,
    #[arg(
        long,
        help = "Finish without checking for open child steps or taking your lane's next ready work"
    )]
    force: bool,
}

#[derive(Args, Debug)]
struct WindowArgs {
    #[command(subcommand)]
    command: WindowCommand,
}

#[derive(Subcommand, Debug)]
enum WindowCommand {
    #[command(
        about = "Associate live user-owned workload PIDs with the current quiet grant without transferring cleanup ownership"
    )]
    Enroll {
        #[arg(required = true, num_args = 1..)]
        pids: Vec<u32>,
    },
    #[command(
        about = "Release the nearest heavy ancestor admission while its command continues",
        long_about = "Call inside the admitted command after its heavy phase ends. The holder verifies kernel peer identity and ancestry, returns capacity, and keeps deadline, signal forwarding and descendant cleanup active. CPU debt still repays normally. Exit 1 without a live heavy ancestor; inherited environment markers grant no authority."
    )]
    Release,
    /// verified ownership transfers for the remote process guardian.
    #[command(name = "_transferred", hide = true)]
    Transferred { root_pid: u32 },
    #[command(
        about = "Report the live window grant this process runs under, verified by kernel ancestry and start identity",
        long_about = "Exit 0 and print the nearest live ancestor's grant (kind, id, holder pid; --json for the full entry) when this process descends from a granted window. Exit 1 when none: an inherited TM_WINDOW marker alone is not a grant. Controllers call this instead of trusting TM_WINDOW."
    )]
    Ancestor {
        #[arg(long)]
        json: bool,
    },
    #[command(
        about = "Run admitted heavy work now, or wait for a quiet measurement window",
        long_about = "Run admitted heavy work now, or wait for a quiet measurement window. A local window cleans up the command's descendants when the command exits. Run a persistent service under its own supervisor outside the window."
    )]
    Run(Box<WindowRunArgs>),
    #[command(
        about = "Print where movable heavy work starts soonest: `local` while this machine admits it now, else the fleet machine with the most idle cores above its heavy floor; exit 75 when none admits it now. Every caller that places work (tm run, bun remote, CI) reads this one admission model: CPU idle over the heavy floor, held core reservations plus the cores queued requests ask for, memory pressure, the free-disk floor and heavy window slots"
    )]
    Place(WindowPlaceArgs),
    #[command(about = "List windows held and waiting on this machine, or a summary per machine")]
    Status(WindowStatusArgs),
}

#[derive(Parser, Debug)]
#[command(name = "tm run")]
struct WindowRunArgs {
    kind: Option<crate::windows::WindowKind>,
    #[arg(
        long,
        help = "Run on this host instead of a dispatcher. A local heavy window exports its configured build environment. A local heavy admission that cannot start now exits 75 at once"
    )]
    local: bool,
    #[arg(
        long,
        default_value_t = 0,
        help = "Cores needed (default: dispatcher budget, or one locally)"
    )]
    cores: u32,
    #[arg(
        long,
        help = "Heavy only: declare a bounded probe (one test, one crate check), not a suite. Two narrow grants share one heavy slot; cores and the CPU floor still gate"
    )]
    narrow: bool,
    #[arg(
        long,
        requires = "local",
        help = "Heavy --local only: keep the core reservation when work runs outside the sampled process tree"
    )]
    hold_cores: bool,
    #[arg(long, requires = "local", conflicts_with = "narrow", hide = true)]
    queue_between_quiet_windows: bool,
    #[arg(
        long,
        requires = "local",
        help = "Heavy --local only: request no CPU-budget pauses for this admitted job; requires a verified session model/effort allowed by windows.heavy_no_cpu_pause. Nested requests are refused; admission and cleanup remain active"
    )]
    no_cpu_pause: bool,
    #[arg(
        long,
        requires_all = ["local", "max", "timeout"],
        help = "Heavy --local only: take ownership from an observer in a detached session, with an own normal grant and positive --max execution/--timeout admission bounds. Observer cleanup preserves only the admitted PID/start-verified owner"
    )]
    independent: bool,
    #[arg(
        long,
        help = "Heavy only: declare service provisioning (a recorder or runtime setup). Waits in the queue instead of exiting 75, holding a queue place; admitted on resource fit. This does not detach the service or its children"
    )]
    service: bool,
    #[arg(
        long,
        help = "Heavy only, for detached watchers: instead of exiting 75 at once, recheck each second until a slot frees or CPU idle recovers, then run; --timeout bounds the wait. Keeps its queue place"
    )]
    wait: bool,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Quiet admission uses this timeout or defaults to machines.<host>.quiet_exclusive_drain_secs. The clock includes time draining held heavy work. A zero machine default leaves the wait unbounded. --timeout 0 expires immediately. A heavy window queues for this long, including on remote builders. Without --timeout, a refused heavy admission exits 75 immediately unless --wait or --service holds its place."
    )]
    timeout: Option<String>,
    #[arg(
        long,
        value_name = "DURATION",
        help = "End the command after this long. The profile sets the default and cap when it defines max_ms. Other quiet commands use the machine or global quiet cap"
    )]
    max: Option<String>,
    #[arg(
        long,
        value_name = "PERCENT",
        help = "Quiet only: wait for at least this much CPU idle before starting (0-100)"
    )]
    min_idle: Option<f64>,
    #[arg(
        long,
        value_name = "PERCENT",
        help = "Quiet only: wait for GPU busy at or below this before starting (0-100)"
    )]
    max_gpu_busy: Option<f64>,
    #[arg(
        long,
        value_name = "LOAD",
        help = "Quiet only: wait for one-minute load at or below this value"
    )]
    max_load_1m: Option<f64>,
    #[arg(
        long,
        value_name = "NAME",
        help = "Apply the named windows.profiles entry from configuration (priority, memory, scopes, cores, niceness); explicit flags override it"
    )]
    profile: Option<String>,
    #[arg(
        long,
        value_name = "COMMAND",
        help = "Run this shell command under narrow admission before the main job queues"
    )]
    prepare: Option<String>,
    #[arg(
        long,
        allow_negative_numbers = true,
        help = "Heavy only: purpose priority; higher goes first, and waiting ages it by windows priority_aging_secs"
    )]
    priority: Option<i32>,
    #[arg(
        long,
        value_name = "MIB",
        help = "Memory reserved against the machine's heavy_memory_mib budget while held; omitted or zero reserves the whole budget for heavy work"
    )]
    memory_mib: Option<u64>,
    #[arg(
        long = "scope",
        value_name = "NAME[=GROUP]",
        help = "Name a resource: NAME is exclusive; NAME=GROUP shares only with the same group. Earlier conflicting requests go first. Repeatable"
    )]
    scopes: Vec<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Heavy only: file holding a priority number while a live boost applies; the better of it and --priority orders the wait, read at every check"
    )]
    boost_file: Option<std::path::PathBuf>,
    #[arg(
        long,
        help = "Quiet only: carry the prepared workload from a heavy grant. Exec this as the final command of a bounded narrow setup to return its grant while the quiet request queues"
    )]
    successor: bool,
    #[arg(last = true, required = true, value_name = "COMMAND")]
    command: Vec<String>,
}

#[derive(Args, Debug)]
struct WindowPlaceArgs {
    #[arg(
        long,
        value_name = "DURATION",
        help = "Execution lease to check against quiet limits or timing-host lending limits"
    )]
    max: Option<String>,
    #[arg(
        long,
        default_value_t = 0.0,
        help = "Idle cores above the heavy floor the job needs"
    )]
    cores: f64,
    #[arg(
        long,
        help = "Only machines with a hardware GPU under half busy (the Macs)"
    )]
    gpu: bool,
    #[arg(
        long = "min-os",
        value_name = "VERSION",
        help = "Only machines running at least this numeric OS version (e.g. 27.0)"
    )]
    min_os: Option<String>,
    #[arg(
        long,
        default_value_t = 0.0,
        help = "Minimum free disk GiB the job requires"
    )]
    min_free_disk_gib: f64,
    #[arg(
        long,
        default_value_t = 0.0,
        help = "Minimum free disk GiB the job requires on the HOME volume"
    )]
    min_home_free_disk_gib: f64,
    #[arg(
        long,
        value_name = "PATH",
        help = "Tree the job writes to; this machine also needs the disk floor free on its volume"
    )]
    tree: Option<std::path::PathBuf>,
    #[arg(
        long,
        value_name = "MACHINE",
        help = "Judge only this machine (label): exit 0 and print its label when it admits the work now, else exit 75 with its reason"
    )]
    machine: Option<String>,
    #[arg(
        long,
        value_name = "POOL",
        conflicts_with = "machine",
        help = "Restrict candidates to machines in this configured machine pool"
    )]
    pool: Option<String>,
    #[arg(
        long,
        value_enum,
        help = "Window kind to place (heavy or quiet; default: heavy)"
    )]
    window: Option<crate::windows::WindowKind>,
    #[arg(
        long,
        requires = "timeout",
        help = "Instead of exiting 75, recheck every few seconds until the verdict admits, so `tm wait --exec 'tm machine place --machine desk --wait --timeout 40m'` wakes exactly when admission would take heavy work"
    )]
    wait: bool,
    #[arg(
        long,
        value_name = "DURATION",
        help = "With --wait: give up and exit 75 after this long"
    )]
    timeout: Option<String>,
    #[arg(long, help = "Emit every machine with its verdict as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct WindowStatusArgs {
    #[arg(long, help = "One summary line per fleet machine")]
    all: bool,
    #[arg(long, help = "Emit JSON")]
    json: bool,
}

#[derive(Subcommand, Debug)]
enum MachineGrantCommand {
    #[command(name = "_transferred", hide = true)]
    Transferred { root_pid: u32 },
    #[command(
        about = "Report the live window grant this process runs under, verified by kernel ancestry and start identity; exit 1 when none"
    )]
    Show {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Release the nearest heavy ancestor admission while its command continues")]
    Release,
    #[command(
        about = "Associate live user-owned workload PIDs with the current quiet grant without transferring cleanup ownership"
    )]
    Enroll {
        #[arg(required = true, num_args = 1..)]
        pids: Vec<u32>,
    },
}

#[derive(Args, Debug)]
struct NetworkArgs {
    #[command(subcommand)]
    command: NetworkCommand,
}

#[derive(Subcommand, Debug)]
enum NetworkCommand {
    #[command(about = "Coordinator: mint a one-shot pairing token + print the join URL")]
    Invite(NetworkInviteArgs),
    #[command(about = "Participant: join a network via a pairing URL")]
    Join(NetworkJoinArgs),
    #[command(about = "Show this machine's connection status")]
    Status(NetworkStatusArgs),
    #[command(about = "List paired machines")]
    Peers(NetworkPeersArgs),
    #[command(about = "Remove a paired machine")]
    Kick(NetworkKickArgs),
    #[command(about = "Update binaries on paired machines and restart their daemons")]
    Update(NetworkUpdateArgs),
    #[command(about = "Restart daemons on paired machines")]
    RestartDaemon(NetworkPeerTargetArgs),
    #[command(about = "Participant: leave the network")]
    Leave,
}

#[derive(Args, Debug)]
struct NetworkInviteArgs {
    #[arg(
        long,
        value_name = "NAME",
        required = true,
        help = "Label for the joining machine"
    )]
    label: String,
    #[arg(
        long = "url",
        value_name = "URL",
        help = "Coordinator URL embedded in the join link (default: the running daemon's address)"
    )]
    coordinator_url: Option<String>,
    #[arg(long, help = "Suppress the terminal QR code")]
    no_qr: bool,
}

#[derive(Args, Debug)]
struct NetworkJoinArgs {
    #[arg(
        value_name = "PAIR_URL",
        help = "The `<coordinator-url>/pair/<token>` URL"
    )]
    url: String,
    #[arg(
        long,
        help = "Enroll under a fresh encryption key. A kicked machine's old key stays revoked, so it rejoins only this way; re-enroll its relay writer afterward"
    )]
    new_key: bool,
}

#[derive(Args, Debug)]
struct NetworkStatusArgs {
    #[arg(long, help = "Emit status as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct NetworkPeersArgs {
    #[arg(long, help = "Emit peers as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct NetworkKickArgs {
    #[arg(value_name = "MACHINE_ID", help = "Machine id of the peer to revoke")]
    machine_id: String,
}

#[derive(Args, Debug)]
struct NetworkUpdateArgs {
    #[arg(
        value_name = "MACHINE_ID|all",
        help = "Remote machine id to update, or `all` to attempt every remote machine"
    )]
    target: String,
}

#[derive(Args, Debug)]
struct NetworkPeerTargetArgs {
    #[arg(
        value_name = "MACHINE_ID|all",
        help = "Remote machine id to target, or `all` for every remote machine"
    )]
    target: String,
}

#[derive(Args, Debug)]
struct MachineArgs {
    #[command(subcommand)]
    command: MachineCommand,
}

#[derive(Args, Debug)]
struct ScheduledCommandsArgs {
    #[command(subcommand)]
    command: ScheduledCommandsCommand,
}

#[derive(Subcommand, Debug)]
enum ScheduledCommandsCommand {
    #[command(about = "List when schedules last ran and when they run next")]
    List(ScheduledCommandsListArgs),
    #[command(about = "Run one schedule now")]
    Run(ScheduledCommandsRunArgs),
}

#[derive(Args, Debug)]
struct ScheduledCommandsListArgs {
    #[arg(long, help = "Emit JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ScheduledCommandsRunArgs {
    #[arg(value_name = "ID", help = "Scheduled command id from the config")]
    id: String,
}

#[derive(Subcommand, Debug)]
enum MachineCommand {
    #[command(about = "Connect and manage machines")]
    Network(NetworkArgs),
    #[command(about = "Inspect artifact manifests and run manual rclone sync")]
    Artifacts(ArtifactsArgs),
    #[command(about = "Print this machine's identity record")]
    Show(MachineShowArgs),
    #[command(about = "List this machine and all known machines")]
    List(MachineListArgs),
    #[command(about = "Show harness versions and account sign-ins by machine")]
    Status {
        #[arg(long, help = "Emit machines as JSON")]
        json: bool,
    },
    #[command(about = "Rename this machine or choose its preferred session prefix")]
    Set(MachineSetArgs),
    #[command(
        about = "Print the resolved machine policy: placement class, idle and disk floors, session, heavy-window and simulator caps"
    )]
    Policy(MachinePolicyArgs),
    #[command(
        about = "Print where movable heavy work starts soonest: `local` while this machine admits it now, else the fleet machine with the most idle cores above its heavy floor; exit 75 when none admits it now. Every caller that places work (tm run, bun remote, CI) reads this one admission model: CPU idle over the heavy floor, held core reservations plus the cores queued requests ask for, memory pressure, the free-disk floor and heavy window slots"
    )]
    Place(WindowPlaceArgs),
    #[command(about = "List windows held and waiting on this machine, or a summary per machine")]
    Windows(WindowStatusArgs),
    #[command(about = "Show host load and governor status, reniced processes, and recent actions")]
    Load(LoadArgs),
    #[command(
        about = "Read the cached local disk inventory or request a bounded background refresh"
    )]
    Disk {
        #[command(subcommand)]
        command: crate::disk_cache::DiskCommand,
    },
    #[command(about = "Inspect or hand back the window grant the calling command runs under")]
    Grant {
        #[command(subcommand)]
        command: MachineGrantCommand,
    },
    #[command(
        about = "Run a named script from scripts/machine (bootstrap-machine, ...) here, on --machine, or on --all; no name lists them"
    )]
    Run(MachineRunArgs),
}

#[derive(Args, Debug)]
struct MachineRunArgs {
    #[arg(
        value_name = "SCRIPT",
        help = "Script name without .sh (omit to list scripts)"
    )]
    script: Option<String>,
    #[arg(
        long,
        value_name = "MACHINE",
        conflicts_with = "all",
        help = "Machine label or id (default: this machine)"
    )]
    machine: Option<String>,
    #[arg(long, help = "This machine, then every online peer, one at a time")]
    all: bool,
    #[arg(
        value_name = "ARGS",
        last = true,
        help = "Arguments for the script, after --"
    )]
    args: Vec<String>,
}

#[derive(Args, Debug)]
struct MachinePolicyArgs {
    #[arg(
        long,
        value_name = "MACHINE",
        conflicts_with = "all",
        help = "Machine label or id (default: this machine)"
    )]
    machine: Option<String>,
    #[arg(long, help = "Every known machine")]
    all: bool,
    #[arg(long, help = "Emit JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct MachineShowArgs {
    #[arg(long, help = "Emit the record as JSON")]
    json: bool,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineLaunchScope {
    Local,
    Remote,
}

#[derive(Args, Debug)]
struct MachineListArgs {
    #[arg(long, help = "Emit machines as JSON")]
    json: bool,
    #[arg(long, value_enum, requires = "json", hide = true)]
    launch_state: Option<MachineLaunchScope>,
}

#[derive(Args, Debug)]
struct MachineSetArgs {
    #[arg(
        long,
        value_name = "NAME",
        required_unless_present = "session_prefix",
        conflicts_with = "session_prefix",
        help = "New machine label"
    )]
    label: Option<String>,
    #[arg(
        long,
        value_name = "LETTERS",
        required_unless_present = "label",
        conflicts_with = "label",
        help = "Permanent letters-only session prefix; allowed only before the first compact id"
    )]
    session_prefix: Option<String>,
}

#[derive(Args, Debug)]
struct TaskSyncArgs {
    #[arg(long, value_name = "PATH")]
    git_dir: PathBuf,
    #[arg(long, value_name = "REMOTE")]
    remote: Option<String>,
    /// sync the global task lane instead of the project lane
    #[arg(long)]
    global: bool,
    #[arg(value_name = "TASK_ID")]
    ids: Vec<String>,
}

#[derive(Args, Debug)]
struct SessionArgs {
    #[arg(
        long,
        value_name = "TEXT",
        hide = true,
        help = "Documented authority authorizing a launch restricted by configured tier rules"
    )]
    tier_authority: Option<String>,

    #[arg(long, value_name = "PATH")]
    cwd: Option<PathBuf>,

    #[arg(long, value_name = "PATH", hide = true)]
    config_cwd: Option<PathBuf>,

    #[arg(long, value_name = "REVISION", hide = true)]
    config_revision: Option<String>,

    #[arg(
        long = "profile",
        value_name = "PROFILE",
        required_unless_present = "permissions",
        help = "Profile for the session"
    )]
    agent: Option<String>,

    #[arg(
        long,
        value_name = "PERMISSION_SET",
        required_unless_present = "agent",
        help = "Explicit permission set for an inline session, or a narrowing of --profile"
    )]
    permissions: Option<String>,

    #[arg(long, value_name = "NAME", help = "Override provider detection")]
    harness: Option<String>,

    #[arg(
        long,
        value_name = "SESSION",
        hide = true,
        help = "Existing session id to continue instead of minting a fresh one (set by daemon resume spawns)"
    )]
    adopt_session_id: Option<String>,

    #[arg(
        long,
        value_name = "SESSION_ID",
        hide = true,
        help = "Explicit canonical session id to use instead of minting a fresh one"
    )]
    session_id: Option<String>,

    #[arg(
        long,
        value_name = "SESSION",
        value_parser = parse_parent_id,
        hide = true,
        help = "Session that spawned this one; ending the parent cascades to this child (set by `tm run`)"
    )]
    parent_id: Option<String>,

    #[arg(long, value_name = "SESSION", hide = true)]
    spawner_id: Option<String>,

    #[arg(long, hide = true)]
    startup_prompt_pending: bool,

    #[arg(long = "no-finish-notice", hide = true)]
    no_finish_notice: bool,

    #[arg(long, value_name = "ENGINE", hide = true)]
    embedded_engine: Option<EmbeddedEngine>,

    #[arg(long, value_name = "PROVIDER", hide = true)]
    provider_route: Option<String>,

    #[arg(
        long = "no-sidecars",
        alias = "no-summarizer",
        help = "Keep sidecar scripts away from this session"
    )]
    no_sidecars: bool,

    #[arg(
        long = "throttle",
        value_name = "DURATION",
        hide = true,
        help = "Coalesce inbound agent messages into one delivery per window \
                (e.g. `5m`). Set by the launch plan's default."
    )]
    throttle: Option<String>,

    #[arg(
        long,
        value_name = "SLUG",
        help = "Set the session's slug (its title + durable handle), e.g. \
                `coordinator`. Normalized to slug form, shown as the session title \
                in list/GUI, resolves anywhere a session id is accepted, and is \
                pinned so a sidecar won't rename it."
    )]
    slug: Option<String>,

    #[arg(long, value_name = "TOKEN", hide = true)]
    launch_token: Option<String>,

    #[command(flatten)]
    artifacts: ArtifactOverrideArgs,

    #[arg(
        value_name = "COMMAND",
        required_unless_present = "embedded_engine",
        trailing_var_arg = true,
        allow_hyphen_values = true,
        action = ArgAction::Append
    )]
    command: Vec<OsString>,
}

#[derive(Args, Debug, Clone, Default)]
struct ArtifactOverrideArgs {
    #[arg(
        long,
        value_name = "NAME",
        help_heading = "Advanced",
        help = "Artifact config profile for this session"
    )]
    artifact_profile: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        help_heading = "Advanced",
        help = "Artifact rclone destination for this session"
    )]
    artifact_destination: Option<String>,
    #[arg(
        long,
        help_heading = "Advanced",
        help = "Capture provider-native raw session files when available"
    )]
    artifact_capture_provider_raw: bool,
    #[arg(
        long,
        value_name = "MODE",
        help_heading = "Advanced",
        help = "Sync mode for transformed events: off|final|debounced"
    )]
    artifact_sync_transformed: Option<String>,
    #[arg(
        long,
        value_name = "MODE",
        help_heading = "Advanced",
        help = "Sync mode for terminal logs: off|final|debounced"
    )]
    artifact_sync_terminal: Option<String>,
    #[arg(
        long,
        value_name = "MODE",
        help_heading = "Advanced",
        help = "Sync mode for provider raw files: off|final|debounced"
    )]
    artifact_sync_provider_raw: Option<String>,
    #[arg(
        long,
        value_name = "MODE",
        help_heading = "Advanced",
        help = "Sync mode for summaries: off|final|debounced"
    )]
    artifact_sync_summaries: Option<String>,
}

impl ArtifactOverrideArgs {
    fn to_overrides(&self) -> Result<ArtifactConfigOverrides> {
        Ok(ArtifactConfigOverrides {
            profile: self.artifact_profile.clone(),
            destination: self.artifact_destination.clone(),
            capture_provider_raw: self.artifact_capture_provider_raw.then_some(true),
            sync_transformed: parse_artifact_sync_mode(self.artifact_sync_transformed.as_deref())?,
            sync_terminal: parse_artifact_sync_mode(self.artifact_sync_terminal.as_deref())?,
            sync_provider_raw: parse_artifact_sync_mode(
                self.artifact_sync_provider_raw.as_deref(),
            )?,
            sync_summaries: parse_artifact_sync_mode(self.artifact_sync_summaries.as_deref())?,
        })
    }
}

#[derive(Args, Debug)]
struct ListArgs {
    #[arg(
        long,
        value_name = "NAME",
        help = "Narrow to one stored scope instead of the current Git project (combines with --all for that scope on every machine)"
    )]
    scope: Option<String>,
    #[arg(
        long,
        conflicts_with = "machine",
        help = "Include every scope on every federated machine (combines with --scope)"
    )]
    all: bool,
    #[arg(long, help = "Include all ended sessions from the archive")]
    ended: bool,
    #[arg(
        long,
        value_name = "DURATION",
        conflicts_with = "ended",
        help = "Include sessions that ended within this long ago (for example 24h), read through the age index instead of the whole archive"
    )]
    ended_since: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["scope", "all", "ended", "json"],
        help = "Print just the id of the most recent session"
    )]
    latest: bool,
    #[arg(long, help = "Emit manager-friendly JSON")]
    json: bool,
    #[arg(
        short = 'l',
        long,
        help = "Show diagnostic columns (id, slug, pid, protocol, build, and cwd)"
    )]
    wide: bool,
    #[arg(
        long,
        help = "Show individual workflow workers and roster-hidden jobs (peer exec shells, canaries)"
    )]
    internal: bool,
    #[arg(
        long,
        value_name = "MACHINE",
        help = "Only sessions on this federated machine (id, label, or hostname); includes every scope unless --scope narrows it"
    )]
    machine: Option<String>,
    #[arg(
        long = "tag",
        value_name = "TAG",
        action = ArgAction::Append,
        help = "Only sessions whose summary is tagged with this topic (repeatable, any-match; synonyms fold, e.g. ios->mobile)"
    )]
    tag: Vec<String>,
    #[arg(
        long = "waiting-on",
        value_name = "TARGET",
        help = "Only sessions waiting on user|ci|agent|external"
    )]
    waiting_on: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["ended", "ended_since", "latest", "wide", "internal", "tag", "waiting_on"],
        help = "List recent sessions and external Codex logs for a scope, with timestamps, topics and native ids"
    )]
    history: bool,
    #[arg(
        long,
        value_name = "MODEL",
        requires = "history",
        help = "With --history, keep sessions whose model name contains this value"
    )]
    model: Option<String>,
    #[arg(
        long,
        value_name = "DURATION",
        requires = "history",
        help = "With --history, only include sessions updated within e.g. 3d, 12h, 45m"
    )]
    since: Option<String>,
    #[arg(
        short = 'n',
        long = "limit",
        requires = "history",
        help = "With --history, maximum sessions to show (default 20, 0 for unlimited)"
    )]
    limit: Option<usize>,
    #[arg(
        long,
        value_name = "SESSION",
        num_args = 0..=1,
        default_missing_value = "",
        conflicts_with_all = ["all", "machine", "history", "latest"],
        help = "Only the children of SESSION (default: this session) on every machine, with the tasks each holds"
    )]
    children: Option<String>,
    #[arg(
        long,
        requires = "children",
        help = "With --children, include every descendant, indented under its parent"
    )]
    subtree: bool,
    #[arg(
        long,
        value_name = "N",
        requires = "children",
        help = "With --children, add each child's last N turns of output text, a running turn's so far included"
    )]
    turns: Option<usize>,
    #[arg(
        long,
        requires = "turns",
        help = "With --turns, add a one-line count of the tools each turn called"
    )]
    tools: bool,
}

#[derive(Parser, Debug)]
#[command(
    name = "tm --_debug=canary",
    about = "Prove the coordination substrate: spawn two shell sessions, send a message \
             through the daemon, and assert it reached the child process, came back with \
             correct attribution, and arrived exactly once. Zero model cost",
    disable_version_flag = true
)]
struct CanaryArgs {
    #[arg(
        long,
        value_name = "PERMISSION_SET",
        help = "Permission set the canary's own shell sessions run under"
    )]
    permissions: String,
    #[arg(
        long,
        help = "Write the permission sets and principal the canary needs into a throwaway \
                TM_HOME beneath the system temporary directory. Refused anywhere else"
    )]
    seed_fixture: bool,
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 30,
        help = "Overall budget for the full round trip"
    )]
    timeout: u64,
    #[arg(
        long,
        help = "Keep the canary sessions and evidence files on failure analysis"
    )]
    keep: bool,
    #[arg(long, help = "Emit the stage results as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct DoctorArgs {
    #[arg(long, help = "Emit diagnostic results as JSON")]
    json: bool,
}

fn children_parent(parent: String, verb: &str) -> Result<String> {
    if parent.is_empty() {
        crate::authorization::current_session().with_context(|| {
            format!(
                "tm {verb} --children needs a session outside one: tm {verb} --children <session>"
            )
        })
    } else {
        Ok(parent)
    }
}

#[derive(Args, Debug)]
struct SendArgs {
    #[arg(
        long,
        value_name = "SESSION",
        num_args = 0..=1,
        default_missing_value = "",
        conflicts_with_all = ["machine", "service"],
        help = "Send to the live children of SESSION (default: this session)"
    )]
    children: Option<String>,

    #[arg(
        long,
        requires = "children",
        help = "With --children, reach every live descendant"
    )]
    subtree: bool,

    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,

    #[arg(long, help = "Type the text without pressing Enter")]
    no_enter: bool,

    #[arg(
        long,
        conflicts_with = "urgent",
        help = "Skip the mail throttle and leave the current turn running"
    )]
    priority: bool,

    #[arg(
        long,
        help = "Mark urgent; verified human sends can interrupt the current turn"
    )]
    urgent: bool,

    #[arg(
        long,
        help = "Deliver even when the target has been idle over an hour and its prompt cache is cold"
    )]
    wake_cold: bool,

    #[arg(short = 'm', long, help = "Message text")]
    message: Option<String>,

    #[arg(
        long,
        help = "Read the message body from stdin (useful for heredocs and multiline messages)"
    )]
    stdin: bool,

    #[arg(
        long = "attach",
        value_name = "PATH",
        action = ArgAction::Append,
        help = "Attach an image file, stored on the machine that owns the target session (repeatable)"
    )]
    attach: Vec<PathBuf>,

    #[arg(
        long,
        help = "Send without human verification (marks the message as an unverified shell)"
    )]
    unverified: bool,

    #[arg(
        long,
        value_name = "NAME",
        conflicts_with = "unverified",
        help = "Send sessionless tool output as a named service registered by the local daemon"
    )]
    service: Option<String>,

    #[arg(
        value_name = "SESSION_OR_TEXT",
        help = "Session id or slug followed by message text. With --children, pass only message text or use -m"
    )]
    words: Vec<String>,
}

#[derive(Args, Debug)]
struct PinArgs {
    #[command(subcommand)]
    command: Option<PinSubcommand>,
}

#[derive(Subcommand, Debug)]
enum PinSubcommand {
    #[command(about = "Set or update the Team Machine PIN")]
    Set,
    #[command(about = "Show PIN and biometric authentication status")]
    Status {
        #[arg(long, help = "Output status as JSON")]
        json: bool,
    },
    #[command(about = "Clear the configured PIN")]
    Clear,
}

#[derive(Args, Debug)]
struct AttachArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
}

#[derive(Args, Debug)]
struct SlugArgs {
    #[arg(value_name = "SESSION", help = "Session id or existing slug")]
    session: String,
    #[arg(value_name = "NEW_NAME", help = "New pinned session name")]
    name: String,
}

#[derive(Args, Debug)]
struct ResumeArgs {
    #[arg(
        long,
        help = "Confirm a fresh conversation from the saved summary, keeping the same Team Machine session"
    )]
    summary: bool,
    #[arg(
        long,
        value_name = "URI",
        help = "Matcher model (e.g. sidecar:pi/deepseek/deepseek-v4, api://anthropic/claude-haiku-4-5); defaults to resume.model"
    )]
    model: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        help = "Narrow to one stored scope instead of the current Git project"
    )]
    scope: Option<String>,
    #[arg(long, help = "Search every scope, not just the cwd's Git project")]
    all: bool,
    #[arg(
        long,
        value_name = "MACHINE",
        conflicts_with_all = ["scope", "all"],
        help = "Find and relaunch the session on one federated machine"
    )]
    machine: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        help = "Resume with one configured Claude/Codex account"
    )]
    account: Option<String>,
    #[arg(long, help = "Print ranked matches as JSON instead of resuming")]
    json: bool,
    // not trailing: `tm session resume r46095 --account cam` must parse the flag, not
    // search for the words "r46095 --account cam".
    #[arg(
        value_name = "QUERY",
        required = false,
        num_args = 0..,
        action = ArgAction::Append,
        help = "What the session was about, in plain words; defaults to the most recently closed session"
    )]
    query: Vec<String>,
}

#[derive(Args, Debug)]
struct CommandArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,

    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,

    #[arg(long, help = "Type the slash command without pressing Enter")]
    no_enter: bool,

    #[arg(
        long,
        help = "Deliver even when the target has been idle over an hour and its prompt cache is cold"
    )]
    wake_cold: bool,

    #[arg(
        value_name = "SLASH_COMMAND",
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        action = ArgAction::Append,
        help = "Slash command text, beginning with `/`"
    )]
    text: Vec<String>,
}

#[derive(Args, Debug)]
struct AnswerArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,

    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,

    #[arg(long, help = "Type the text without pressing Enter")]
    no_enter: bool,

    #[arg(
        long,
        value_name = "INDEX",
        conflicts_with_all = ["option_label", "text"],
        help = "Answer with the pending question option at this zero-based index"
    )]
    option_index: Option<usize>,

    #[arg(
        long,
        value_name = "LABEL",
        conflicts_with_all = ["option_index", "text"],
        help = "Answer with the pending question option whose label matches exactly"
    )]
    option_label: Option<String>,

    #[arg(
        long,
        help = "Deliver even when the target has been idle over an hour and its prompt cache is cold"
    )]
    wake_cold: bool,

    #[arg(
        value_name = "TEXT",
        required_unless_present_any = ["option_index", "option_label"],
        trailing_var_arg = true,
        allow_hyphen_values = true,
        action = ArgAction::Append
    )]
    text: Vec<String>,
}

#[derive(Args, Debug)]
struct InputArgs {
    #[command(subcommand)]
    command: InputCommand,
}

#[derive(Subcommand, Debug)]
enum InputCommand {
    #[command(
        about = "Send named key(s)/chord(s): enter, esc, tab, up, down, delete, ctrl-c, shift-tab, …",
        long_about = crate::commands::input::KEY_HELP
    )]
    Key(InputKeyArgs),
    #[command(
        about = "Type literal text WITHOUT pressing Enter (raw keystrokes, not a logged message)"
    )]
    Type(InputTypeArgs),
}

#[derive(Args, Debug)]
struct InputKeyArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,

    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,

    #[arg(
        value_name = "KEY",
        required = true,
        allow_hyphen_values = true,
        action = ArgAction::Append,
        help = "One or more keys, in order (e.g. down down enter)"
    )]
    keys: Vec<String>,
}

#[derive(Args, Debug)]
struct InputTypeArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,

    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,

    #[arg(
        value_name = "TEXT",
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        action = ArgAction::Append
    )]
    text: Vec<String>,
}

#[derive(Args, Debug)]
struct StatusArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
}

#[derive(Args, Debug)]
struct ContextArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(long, value_name = "N", default_value_t = 30)]
    tail_lines: usize,
    #[arg(long, value_name = "SEQ")]
    since_seq: Option<u64>,
    #[arg(long, value_name = "NAME")]
    consumer: Option<String>,
    #[arg(long, help = "Store the returned cursor for this consumer")]
    advance: bool,
    #[arg(long, help = "Emit as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct TailArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(short = 'n', long = "lines", default_value_t = 50)]
    lines: usize,
    #[arg(
        long,
        value_name = "BYTES",
        default_value_t = crate::commands::tail::DEFAULT_TAIL_BYTES,
        conflicts_with = "full",
        help = "Most bytes of the initial tail, newest kept (0 for no limit)"
    )]
    bytes: usize,
    #[arg(short = 'f', long, help = "Follow the transcript as it grows")]
    follow: bool,
    #[arg(long, help = "Strip ANSI escapes from the output")]
    no_ansi: bool,
    #[arg(
        long,
        conflicts_with_all = ["lines", "follow"],
        help = "Print the entire transcript"
    )]
    full: bool,
}

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
struct ShowArgs {
    #[command(subcommand)]
    command: Option<ShowCommand>,
    /// `tm show <session>` with no projection is the record projection: the
    /// obvious verb for "inspect this session" used to be a clap error naming
    /// nothing, which costs a round trip every time someone reaches for it.
    #[arg(
        value_name = "SESSION",
        help = "Session id (or `latest`) to show the record for"
    )]
    session: Option<String>,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
}

#[derive(Subcommand, Debug)]
enum ShowCommand {
    #[command(about = "Tail a session's PTY transcript (--full prints everything)")]
    Tail(TailArgs),
    #[command(
        visible_alias = "sum",
        about = "Print the whole rolling summary for a session"
    )]
    Summary(SummaryArgs),
    #[command(about = "Inspect a launch token in this machine's own records; emits JSON")]
    LaunchToken {
        #[arg(value_name = "TOKEN")]
        token: String,
        #[arg(
            long,
            help = "Reconcile orphaned pending or unproved failed receipts with session records and retain the outcome; a launch that may still be running stays unsettled"
        )]
        repair: bool,
    },
    #[command(
        visible_aliases = ["status", "stat"],
        about = "Full machine record: state, pid, paths, exit code"
    )]
    Record(StatusArgs),
    #[command(
        visible_alias = "ctx",
        about = "Condensed context: summary chunks + a denoised tail of the transcript"
    )]
    Context(ContextArgs),
    #[command(about = "Structured turn-by-turn: tool calls, messages and questions")]
    Turns(TurnsArgs),
    #[command(about = "Literal final agent output without PTY or truncation")]
    Output(OutputArgs),
    #[command(about = "Durable messages queued for a session but not yet delivered")]
    Mail(MailArgs),
    #[command(about = "Per-tool file mutations the session made (--diff for bodies)")]
    Changes(ChangesArgs),
    #[command(
        about = "Verbatim human turns (--feedback for mid-session send/command/answer control turns)"
    )]
    Prompts(PromptsArgs),
}

#[derive(Args, Debug)]
struct SummaryArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: Option<String>,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["session", "machine", "consumer", "since_seq", "advance"],
        help = "List latest summaries across the coordinator and every peer"
    )]
    all_machines: bool,
    #[arg(
        short = 'n',
        long = "limit",
        default_value_t = 50,
        help = "Maximum native Codex activity entries or --all-machines sessions shown"
    )]
    limit: usize,
    #[arg(
        long,
        value_name = "DURATION",
        conflicts_with_all = ["consumer", "since_seq"],
        help = "Only include summary chunks from the last duration (for example 2h, 45m, 3d)"
    )]
    since: Option<String>,
    #[arg(
        long,
        value_name = "N",
        conflicts_with_all = ["consumer", "since"],
        help = "Only include summary chunks after this raw event-log cursor"
    )]
    since_seq: Option<u64>,
    #[arg(
        long,
        value_name = "NAME",
        help = "Read the since cursor for this consumer from the scope cursor store"
    )]
    consumer: Option<String>,
    #[arg(
        long,
        requires = "consumer",
        help = "Advance the named consumer cursor after reading"
    )]
    advance: bool,
    #[arg(long, help = "Emit JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct TurnsArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(long, help = "Emit the turn list as JSON")]
    json: bool,
    #[arg(long = "final", help = "Print only the literal final assistant output")]
    final_output: bool,
    #[arg(
        long,
        value_name = "N",
        help = "Only the newest N turns (default 10 in text output)"
    )]
    last: Option<usize>,
    #[arg(
        long,
        value_name = "DURATION",
        conflicts_with = "final_output",
        help = "Only activity from the last duration (e.g. 5m, 2h)"
    )]
    since: Option<String>,
    #[arg(
        long,
        help = "Print every turn and every activity row instead of the bounded summary"
    )]
    all: bool,
}

#[derive(Args, Debug)]
struct OutputArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(long, help = "Emit the output record as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ChangesArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(long, help = "Emit the change list as JSON")]
    json: bool,
    #[arg(long = "diff", help = "Print each change's unified diff")]
    show_diff: bool,
}

#[derive(Args, Debug)]
struct SearchArgs {
    #[arg(
        long,
        help = "Search only Team Machine sessions, excluding native provider archives"
    )]
    tracked_only: bool,
    #[arg(long, value_name = "NAME", help = "Limit to a specific scope")]
    scope: Option<String>,
    #[arg(
        long,
        alias = "all-harnesses",
        help = "Search every scope instead of just the current repo scope"
    )]
    all: bool,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Only search recent activity, e.g. 3d, 12h, 45m"
    )]
    since: Option<String>,
    #[arg(
        short = 'n',
        long = "limit",
        default_value_t = 50,
        value_parser = clap::builder::RangedU64ValueParser::<usize>::new()
            .range(1..=crate::commands::search::MAX_LIMIT as u64)
    )]
    limit: usize,
    #[arg(long, help = "Emit matches as JSON")]
    json: bool,
    #[arg(
        long,
        value_name = "KINDS",
        value_delimiter = ',',
        help = "Keep only these event kinds, comma-separated (e.g. user_message,send,summary)"
    )]
    kind: Vec<String>,
    #[arg(
        long,
        visible_alias = "prompts",
        help = "Keep only directly-human turns: user prompts and human send/answer/command (relayed agent mail excluded)"
    )]
    human: bool,
    #[arg(
        long = "self",
        help = "Include the calling session's own hits (excluded by default)"
    )]
    include_self: bool,
    #[arg(
        long,
        value_name = "N",
        default_value_t = 3,
        help = "Max hits surfaced per session so one chatty session can't evict others (0 = no cap)"
    )]
    per_session: usize,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        conflicts_with = "all_machines",
        help = "Execute search on one federated machine (id or label)"
    )]
    machine: Option<String>,
    #[arg(
        long,
        help = "Execute bounded search projections across every connected machine"
    )]
    all_machines: bool,
    #[arg(
        long,
        conflicts_with_all = ["machine", "all_machines"],
        help = "Search only this machine instead of the whole fleet"
    )]
    local: bool,
    #[arg(
        long = "tag",
        value_name = "TAG",
        action = ArgAction::Append,
        help = "Scope the search to sessions tagged with this topic (repeatable, any-match; synonyms fold, e.g. ios->mobile)"
    )]
    tag: Vec<String>,
    #[arg(
        long = "waiting-on",
        value_name = "TARGET",
        help = "Scope the search to sessions waiting on user|ci|agent|external"
    )]
    waiting_on: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["human", "tracked_only", "machine", "all_machines", "tag", "waiting_on"],
        help = "Search the full compact agent history in the retention destination, older than the local index window"
    )]
    archive: bool,
    #[arg(
        value_name = "QUERY",
        required_unless_present = "human",
        action = ArgAction::Append,
        help = "Search literal terms, or prefix a regex with re:; omit with --human to list human turns"
    )]
    query: Vec<String>,
}

#[derive(Args, Debug)]
struct DriftArgs {
    #[arg(
        long,
        value_name = "MACHINE_ID",
        conflicts_with = "all_machines",
        help = "Inspect one federated machine by id or label"
    )]
    machine: Option<String>,
    #[arg(
        long,
        visible_alias = "all",
        help = "Inspect every connected machine using owner-side projections"
    )]
    all_machines: bool,
    #[arg(
        long,
        value_name = "PATH",
        action = ArgAction::Append,
        conflicts_with_all = ["machine", "all_machines"],
        help = "Also inspect this local repository (repeatable)"
    )]
    path: Vec<PathBuf>,
    #[arg(
        long,
        value_name = "PROJECT",
        help = "Filter by project id, name, or path"
    )]
    project: Option<String>,
    #[arg(long, help = "Include clean rows in text output")]
    include_clean: bool,
    #[arg(long, help = "Bypass the owner-local 60 second scan cache")]
    refresh: bool,
    #[arg(long, default_value_t = crate::drift::DEFAULT_PATH_LIMIT, value_name = "N")]
    path_limit: usize,
    #[arg(long, help = "Emit the bounded drift projection as JSON")]
    json: bool,
    #[arg(
        long,
        help = "Exit nonzero when drift or incomplete evidence is present"
    )]
    check: bool,
}

#[derive(Args, Debug)]
struct WorktreeArgs {
    #[command(subcommand)]
    command: WorktreeCommand,
}

#[derive(Subcommand, Debug)]
enum WorktreeCommand {
    #[command(hide = true)]
    LandedSources {
        #[arg(long)]
        ledger: String,
        #[arg(long)]
        base: String,
    },
    #[command(hide = true)]
    PruneStep {
        request: PathBuf,
        response: PathBuf,
        #[arg(long)]
        execute: bool,
    },
    #[command(
        about = "Release only this authenticated session's attachment, preserving the worktree and other owners"
    )]
    Release {
        #[arg(value_name = "PATH_OR_ID")]
        target: String,
        #[arg(long, value_name = "MACHINE")]
        machine: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Attach this authenticated session to an existing linked worktree")]
    Adopt {
        #[arg(value_name = "PATH_OR_ID")]
        target: String,
        #[arg(long, value_name = "MACHINE")]
        machine: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Create a managed worktree under the machine root (default: ~/.worktrees)")]
    Add {
        #[arg(value_name = "SLUG")]
        slug: String,
        #[arg(
            long,
            value_name = "PATH",
            help = "Project checkout (default: current directory)"
        )]
        project: Option<String>,
        #[arg(
            long,
            value_name = "REF",
            help = "Base commit (defaults to the configured branch, or origin/main with origin and HEAD without it)"
        )]
        base: Option<String>,
        #[arg(
            long,
            value_name = "NAME",
            help = "Branch to create (default: tm/<slug>)"
        )]
        branch: Option<String>,
        #[arg(long, help = "Detach HEAD instead of creating a branch")]
        detach: bool,
        #[arg(
            long,
            value_name = "PATH",
            help = "Managed root for this invocation (default: the machine worktree root)"
        )]
        root: Option<PathBuf>,
        #[arg(
            long,
            help = "Create a new checkout without copying ignored paths or running worktree.setup"
        )]
        no_hydrate: bool,
        #[arg(long, help = "Print path and ids as JSON")]
        json: bool,
    },
    #[command(
        about = "Release a worktree: removed when clean and published, snapshotted when not, kept while held (hand-made trees too)"
    )]
    Remove {
        #[arg(value_name = "PATH_OR_ID")]
        target: String,
        #[arg(long, value_name = "MACHINE")]
        machine: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Observe managed root setup readiness without starting setup")]
    SetupStatus {
        #[arg(value_name = "PATH")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Wait on one exact setup attempt using events, without running setup")]
    SetupWait {
        #[arg(value_name = "PATH")]
        path: PathBuf,
        #[arg(long)]
        worktree_id: String,
        #[arg(long)]
        generation: String,
        #[arg(long)]
        json: bool,
        #[arg(
            long,
            help = "Wait for this owner to release its lock instead of root readiness"
        )]
        released: bool,
    },
    #[command(about = "Run dependency writes under the existing exclusive setup owner lock")]
    DependencyWrite {
        #[arg(value_name = "PATH")]
        path: PathBuf,
        #[arg(long)]
        worktree_id: String,
        #[arg(
            long,
            help = "Expected setup generation; omit only for a null generation"
        )]
        generation: Option<String>,
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    #[command(name = "_setup", hide = true)]
    Setup {
        #[arg(value_name = "WORKTREE_ID")]
        worktree_id: String,
        #[arg(long, value_name = "PATH")]
        project: String,
    },
    #[command(about = "List managed worktrees for this project")]
    List {
        #[arg(long, value_name = "PATH")]
        project: Option<String>,
        #[arg(long, help = "Include archived worktrees")]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Apply the daemon sweep rules (dry-run unless --apply)")]
    Prune {
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with = "all",
            help = "Drain only this exact v2 .archive/.trash entry, without sweeping worktrees or compacting other entries"
        )]
        entry: Option<PathBuf>,
        #[arg(
            long,
            help = "Also evaluate unmanaged trees (with --apply, remove those proven clean and published; dirty ones are snapshotted first, after their grace)"
        )]
        all: bool,
        #[arg(long, help = "Perform removals instead of printing the plan")]
        apply: bool,
        #[arg(
            long,
            value_name = "SECONDS",
            conflicts_with = "entry",
            help = "Bound the entire pass, including discovery and apply (default: 120); later runs resume unfinished work"
        )]
        budget_secs: Option<u64>,
        #[arg(
            long,
            value_enum,
            requires = "apply",
            conflicts_with_all = ["entry", "all"],
            help = "Run as a background pass that yields to quiet windows and retry timers: discover queues a fresh sweep, resume only continues queued work"
        )]
        scheduled: Option<crate::worktree_lifecycle::prune::ScheduledPass>,
        #[arg(
            long,
            value_name = "N",
            default_value_t = 1,
            value_parser = clap::value_parser!(u16).range(1..),
            help = "Retired entries to delete concurrently"
        )]
        drain_width: u16,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Debug)]
struct GlobalContextArgs {
    #[arg(long, hide = true)]
    git_lock_fd: Option<i32>,
    #[arg(long, hide = true, requires = "git_lock_fd")]
    source_commit: Option<String>,
    #[arg(long, hide = true, requires = "source_commit")]
    source_repository: Option<PathBuf>,
    #[command(subcommand)]
    command: GlobalContextSubcommand,
}

#[derive(Subcommand, Debug)]
enum GlobalContextSubcommand {
    #[command(hide = true)]
    PreparePublication,
    #[command(about = "Report source, desired, applied, and managed-target state")]
    Status {
        #[arg(long, help = "Include the machine id and selected sets in every row")]
        all: bool,
        #[arg(long, help = "Emit the status as JSON")]
        json: bool,
    },
    #[command(about = "Show exact local differences for managed files")]
    Diff {
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
    },
    #[command(about = "Show the validated create, update, conflict, and removal plan")]
    Plan {
        #[arg(long, value_name = "MACHINE_ID", conflicts_with = "all")]
        machine: Option<String>,
        #[arg(long, conflicts_with = "machine")]
        all: bool,
        #[arg(long, help = "Emit the plan as JSON")]
        json: bool,
        #[arg(long, conflicts_with_all = ["machine", "all"], help = "Preview these comma-separated context sets on this machine")]
        sets: Option<String>,
    },
    #[command(about = "Stage project Agent Skills into the global context repository")]
    Skill(SkillsArgs),
    #[command(flatten)]
    LocalConfig(LocalConfigCommand),
    #[command(about = "Validate local configuration and the synced context repository")]
    Check(ConfigCheckArgs),
    #[command(hide = true)]
    Validate,
    #[command(about = "Merge a YAML or JSON preferences file into this machine's settings.json")]
    Import {
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    #[command(about = "Apply the validated local snapshot to all configured targets")]
    Apply {
        #[arg(
            long,
            help = "Select comma-separated context sets. Pass an empty string to deselect all sets"
        )]
        sets: Option<String>,
    },
    #[command(
        about = "Adopt a managed edit locally or pull one from a peer into the writer repository"
    )]
    Adopt {
        path: PathBuf,
        #[arg(long, value_name = "MACHINE_ID")]
        machine: Option<String>,
        /// adopt only a peer edit under a day old whose writer source has not
        /// moved; otherwise keep it as a proposal for review and exit 3.
        #[arg(long, requires = "machine")]
        recent: bool,
    },
    #[command(about = "Restore a managed file from applied or desired bytes")]
    Restore {
        path: PathBuf,
        #[arg(long, value_name = "SOURCE", value_parser = ["applied", "desired"])]
        from: String,
    },
    #[command(about = "Write a preserved peer edit proposal and deliver it to the writer")]
    Propose {
        path: PathBuf,
        #[arg(short = 'm', long = "message", value_name = "NOTE")]
        message: Option<String>,
    },
    #[command(about = "List received peer proposals on the context writer")]
    Proposals {
        #[arg(long, help = "Emit proposals as JSON")]
        json: bool,
    },
    #[command(about = "Accept and apply a proposed edit into the context repository")]
    Accept {
        id: String,
        #[arg(
            long,
            help = "Accept even if the writer source moved since the base commit"
        )]
        force: bool,
    },
    #[command(about = "Reject and delete a proposed edit on the context writer")]
    Reject { id: String },
    #[command(about = "Validate, commit, and fast-forward-only publish the writer checkout")]
    Publish {
        #[arg(
            short = 'm',
            long = "message",
            value_name = "SUMMARY",
            help = "Short summary of this context change for live agents (required when committing dirty changes)"
        )]
        message: Option<String>,
    },
    #[command(about = "Pause live context deploys and notices until resumed")]
    Pause {
        #[arg(
            value_name = "REASON",
            help = "Optional reason shown in context status"
        )]
        reason: Option<String>,
    },
    #[command(about = "Resume live context deploys and notices")]
    Resume,
    #[command(about = "Explicitly fast-forward a clean checkout to remote main")]
    Update,
    #[command(about = "Build and apply an immutable authenticated snapshot")]
    Deploy {
        #[arg(long, value_name = "MACHINE_ID", conflicts_with = "all")]
        machine: Option<String>,
        #[arg(long, conflicts_with = "machine")]
        all: bool,
        #[arg(
            long,
            value_name = "COMMIT",
            requires = "machine",
            conflicts_with = "all",
            help = "Redeploy an exact previously stored content-addressed snapshot"
        )]
        commit: Option<String>,
        #[arg(
            long,
            value_name = "TARGET_ID/RELATIVE_PATH",
            requires = "reviewed_sha256",
            conflicts_with = "all",
            help = "Replace a drifted or unowned destination or retire a runner shadow whose bytes match --reviewed-sha256; repeat to review several paths in one deploy"
        )]
        overwrite_target: Vec<String>,
        #[arg(long, value_name = "SHA256", requires = "overwrite_target")]
        reviewed_sha256: Vec<String>,
    },
    #[command(about = "Transfer the single automatic-writer authority")]
    Authority {
        #[command(subcommand)]
        command: GlobalContextAuthorityCommand,
    },
}

#[derive(Subcommand, Debug)]
enum GlobalContextAuthorityCommand {
    #[command(about = "Set the writer machine id in context.toml")]
    Transfer {
        #[arg(long, value_name = "MACHINE_ID")]
        to: String,
    },
}

#[derive(Args, Debug)]
struct WorkflowArgs {
    #[command(subcommand)]
    command: WorkflowCommand,
}

#[derive(Subcommand, Debug)]
enum WorkflowCommand {
    #[command(about = "List schedules or run one now")]
    Schedules(ScheduledCommandsArgs),
    #[command(about = "List workflows effective for a repository")]
    List {
        #[arg(long, value_name = "PATH", help = "Repository path (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Show one effective workflow definition")]
    Show {
        #[arg(value_name = "WORKFLOW")]
        workflow: String,
        #[arg(long, value_name = "PATH", help = "Repository path (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Validate workflows effective for a repository")]
    Validate {
        #[arg(long, value_name = "PATH", help = "Repository path (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    #[command(
        about = "Stop a workflow run: cancel it (no future spawns) and stop its workers. `tm stop <run>` does the same."
    )]
    Stop {
        #[arg(value_name = "RUN", help = "Workflow run id (wr-...)")]
        run: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Debug)]
struct RetentionArgs {
    #[command(subcommand)]
    command: RetentionCommand,
}

#[derive(Subcommand, Debug)]
enum RetentionCommand {
    #[command(about = "Show owner-computed PTY retention health and the current plan summary")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Dry-run the deterministic oldest-ended retention plan")]
    Plan {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Apply an unchanged reviewed plan id and arm future background sweeps")]
    Apply {
        #[arg(value_name = "PLAN_ID")]
        plan_id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Debug)]
struct ConfigCheckArgs {
    #[arg(long, value_name = "PATH", help = "Repository path (default: cwd)")]
    cwd: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand, Debug)]
enum LocalConfigCommand {
    /// Inspect and test event hooks.
    #[command(subcommand)]
    Hooks(crate::hooks::Command),
    #[command(about = "Read a value from the global settings file")]
    Get {
        #[arg(value_name = "KEY")]
        key: Option<String>,
    },
    #[command(about = "Set a global setting from a YAML value")]
    Set {
        #[arg(value_name = "KEY")]
        key: String,
        #[arg(value_name = "VALUE", allow_hyphen_values = true)]
        value: String,
    },
    #[command(about = "Edit global settings in $VISUAL or $EDITOR")]
    Edit,
    #[command(about = "Print the configuration JSON Schema")]
    Schema,
    #[command(about = "Show an effective value and its source")]
    Explain {
        #[arg(value_name = "PATH")]
        path: String,
        #[arg(long, value_name = "PATH", help = "Repository path (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Show context Git history for a configuration file")]
    History {
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
}

#[derive(Args, Debug)]
struct PromptsArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: Option<String>,
    #[arg(
        long,
        value_name = "MACHINE_ID",
        help = "Require the session to belong to this federated machine"
    )]
    machine: Option<String>,
    #[arg(
        long,
        help = "Show verbatim mid-session control turns (send/command/answer) instead of user prompts"
    )]
    feedback: bool,
    #[arg(long, help = "Keep only substantive entries")]
    substantive: bool,
    #[arg(long, help = "Emit as JSON (complete)")]
    json: bool,
    #[arg(
        long,
        help = "Print every turn in full instead of the newest few, shortened"
    )]
    all: bool,
}

#[derive(Args, Debug)]
struct SkillsArgs {
    #[command(subcommand)]
    command: SkillsCommand,
}

#[derive(Subcommand, Debug)]
enum SkillsCommand {
    #[command(about = "List project skills and whether they are staged in the context repository")]
    List {
        #[arg(long, value_name = "PATH", help = "Project root (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long, help = "Emit as JSON")]
        json: bool,
    },
    #[command(
        about = "Stage project skills into the context repository (no names: restage everything already staged)"
    )]
    Add {
        #[arg(long, value_name = "PATH", help = "Project root (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long, help = "Apply without prompting")]
        yes: bool,
        #[arg(long, help = "Print the staging plan without writing files")]
        dry_run: bool,
        #[arg(
            long,
            help = "Restage over a staged copy that was edited in the context repository, discarding those edits"
        )]
        overwrite_context: bool,
        #[arg(
            value_name = "NAME",
            help = "Skill names to stage (default: restage every skill already staged)"
        )]
        names: Vec<String>,
    },
}

#[derive(Args, Debug)]
struct UpdateArgs {
    #[arg(long, value_name = "TITLE", help = "Title shown in the inbox list")]
    title: Option<String>,
    #[arg(
        long,
        value_name = "MARKDOWN",
        help = "Body markdown (default: read stdin)"
    )]
    body: Option<String>,
    #[arg(
        long,
        value_name = "THREAD",
        help = "Group under this thread (default: this session)"
    )]
    thread: Option<String>,
    #[arg(
        long,
        value_name = "KEY",
        help = "Replace the prior update with this key instead of appending"
    )]
    key: Option<String>,
    #[arg(
        long = "image",
        value_name = "SHARE_ID",
        help = "Attach a shared image by share id (repeatable)"
    )]
    images: Vec<String>,
    #[arg(long, value_name = "HINT", help = "Severity hint for the user's rules")]
    severity: Option<String>,
    #[arg(long, help = "Emit the posted item as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct AskArgs {
    #[arg(value_name = "QUESTION", help = "What to ask")]
    question: Vec<String>,
    #[arg(
        long = "option",
        value_name = "LABEL",
        help = "Offer this answer as a one-tap option (repeatable)"
    )]
    options: Vec<String>,
    #[arg(
        long,
        value_name = "THREAD",
        help = "Group under this thread (default: this session)"
    )]
    thread: Option<String>,
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 0,
        help = "Give up waiting after this long (0 waits indefinitely)"
    )]
    timeout: u64,
    #[arg(long, help = "Post the question and exit instead of waiting")]
    no_wait: bool,
    #[arg(long, help = "Emit the answered item as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct SecretArgs {
    #[arg(
        value_name = "NAME",
        help = "The password's name as saved on the phone"
    )]
    name: String,
    #[arg(
        long,
        value_name = "TEXT",
        help = "Why the password is needed, shown with the request"
    )]
    reason: Option<String>,
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 300,
        help = "Give up after this long"
    )]
    timeout: u64,
}

#[derive(Args, Debug)]
struct InboxArgs {
    #[command(subcommand)]
    command: Option<InboxCommand>,
}

#[derive(Subcommand, Debug)]
enum InboxCommand {
    #[command(
        about = "Coalesce automated messages into one delivery per window",
        long_about = "An explicit interval starts a window with the first automated message. \
                      Agent messages, service wakes and unverified shell sends join the same window. \
                      Human messages arrive immediately.\n\n\
                      Without an explicit setting, the profile or fleet policy controls delivery. \
                      Use --off to disable the throttle and release the queue.\n\n\
                      With no flags, prints the current setting and what is queued."
    )]
    Throttle(ThrottleArgs),
    #[command(about = "List inbox threads and their items")]
    List {
        #[arg(long, help = "Only unread items")]
        unread: bool,
        #[arg(long, value_name = "KIND", help = "share | update | question | alert")]
        kind: Option<String>,
        #[arg(long, value_name = "THREAD", help = "Only this thread")]
        thread: Option<String>,
        #[arg(
            long,
            help = "Every thread and item instead of the top threads with their newest items (--json is always complete)"
        )]
        all: bool,
        #[arg(long, help = "Emit threads as JSON")]
        json: bool,
    },
    #[command(about = "One rolled-up line per thread: what arrived while you were gone")]
    Digest {
        #[arg(long, help = "Only unread items")]
        unread: bool,
        #[arg(
            long,
            help = "Every thread instead of the top threads (--json is always complete)"
        )]
        all: bool,
        #[arg(long, help = "Emit digest rows as JSON")]
        json: bool,
    },
    #[command(about = "Show one item in full; a person running it marks it read")]
    Show {
        #[arg(value_name = "ITEM_ID")]
        item_id: String,
        #[arg(long, help = "Emit the item as JSON")]
        json: bool,
    },
    #[command(about = "Wait for an answer to a question shared with --no-wait")]
    Wait {
        #[arg(value_name = "ITEM_ID")]
        item_id: String,
        #[arg(
            long,
            value_name = "SECONDS",
            default_value_t = 0,
            help = "Give up waiting after this long (0 waits indefinitely)"
        )]
        timeout: u64,
        #[arg(long, help = "Emit the answered item as JSON")]
        json: bool,
    },
    #[command(about = "Mark an item read")]
    Read {
        #[arg(value_name = "ITEM_ID")]
        item_id: String,
        #[arg(long, help = "Mark it unread instead")]
        unread: bool,
    },
    #[command(about = "Answer a question item, unblocking the agent that asked")]
    Answer {
        #[arg(value_name = "ITEM_ID")]
        item_id: String,
        #[arg(value_name = "TEXT", help = "Free-text answer")]
        text: Vec<String>,
        #[arg(
            long,
            value_name = "INDEX",
            help = "Answer with the offered option at this zero-based index"
        )]
        option_index: Option<usize>,
    },
    #[command(
        about = "Withdraw your own open question, settling it with a reason and no answer",
        long_about = "Withdraw an open question the asking session no longer needs answered, for example because the owner replied elsewhere. The row keeps its history, records the reason with no answer or chosen option, settles the reader's replica, and allows the session to ask another question."
    )]
    Withdraw {
        #[arg(value_name = "ITEM_ID")]
        item_id: String,
        #[arg(
            value_name = "REASON",
            required = true,
            help = "Why it no longer needs an answer"
        )]
        reason: Vec<String>,
    },
    #[command(about = "Mute a thread so it stops raising the badge")]
    Mute {
        #[arg(value_name = "THREAD")]
        thread: String,
        #[arg(long, help = "Unmute instead")]
        unmute: bool,
    },
    #[command(hide = true)]
    Ask(AskArgs),
    #[command(hide = true)]
    Update(UpdateArgs),
}

#[derive(Args, Debug)]
struct ShareArgs {
    #[command(subcommand)]
    command: Option<ShareCommand>,
    #[arg(
        value_name = "URL|FILE|FOLDER|PORT",
        help = "URL, file path, folder path, or localhost port to share immediately"
    )]
    target: Option<String>,
    #[arg(
        long,
        value_name = "SESSION",
        help = "Session to attach the share to (default: $TM_SESSION)"
    )]
    session: Option<String>,
    #[arg(long, value_name = "TITLE", help = "Title shown in the app")]
    title: Option<String>,
    #[arg(
        short = 'm',
        long = "message",
        value_name = "TEXT",
        value_parser = clap::builder::NonEmptyStringValueParser::new(),
        help = "Markdown to share now, or a caption when sharing an attachment"
    )]
    message: Option<String>,
    #[arg(
        long,
        value_name = "QUESTION",
        help = "Ask for a decision with this share"
    )]
    question: Option<String>,
    #[arg(
        long = "option",
        value_name = "LABEL",
        requires = "question",
        help = "Offer a one-tap answer (repeatable)"
    )]
    options: Vec<String>,
    #[arg(
        long,
        value_name = "THREAD",
        requires = "question",
        help = "Group the question under this thread"
    )]
    thread: Option<String>,
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 0,
        requires = "question",
        help = "Stop waiting after this long (0 waits indefinitely)"
    )]
    timeout: u64,
    #[arg(
        long,
        requires = "question",
        help = "Post the question without waiting for an answer"
    )]
    no_wait: bool,
    #[arg(long, help = "Emit the created share as JSON")]
    json: bool,
    #[arg(
        long,
        help = "Watch for new shares and open each with the native opener (no UI)"
    )]
    watch: bool,
}

#[derive(Subcommand, Debug)]
enum ShareCommand {
    #[command(about = "List recent shares across the fleet")]
    List {
        #[arg(long, default_value_t = 20, help = "Maximum number of shares to print")]
        limit: usize,
        #[arg(long, help = "Emit shares as JSON")]
        json: bool,
    },
    #[command(about = "Show one share (defaults to the most recent)")]
    Show {
        #[arg(value_name = "SHARE_ID")]
        share_id: Option<String>,
        #[arg(long, help = "Emit the share as JSON")]
        json: bool,
    },
    #[command(
        about = "Open the share folder in Finder, or one share by id",
        long_about = "With no id, rebuild the local share folder (links to captured files, weblocs for URLs) and open it. File bodies from other machines are not downloaded until you open a specific share. With an id, open that share, fetching a remote file first if needed."
    )]
    Open {
        #[arg(value_name = "SHARE_ID")]
        share_id: Option<String>,
    },
    #[command(about = "Download a share into the library without opening it")]
    Get {
        #[arg(value_name = "SHARE_ID")]
        share_id: String,
    },
}

#[derive(Args, Debug)]
struct TaskArgs {
    #[command(subcommand)]
    command: TaskCommand,
}

#[derive(Subcommand, Debug)]
enum TaskCommand {
    #[command(hide = true, alias = "watch-cloud")]
    WatchRecord {
        id: String,
        dir: PathBuf,
        claimer: String,
    },
    #[command(about = "Read changes since you last read a lane's task board")]
    Board {
        lane: String,
        #[arg(long, help = "Emit all unread changes as JSON")]
        json: bool,
        #[arg(long, help = "Leave your last-read position unchanged")]
        peek: bool,
        #[arg(long, help = "Show all unread changes and complete notes")]
        full: bool,
    },
    #[command(about = "Route incoming agent updates and finish notices to a lane task")]
    Inbox {
        #[arg(value_name = "LANE|off|default")]
        lane: Option<String>,
        #[arg(long, help = "Local recipient (defaults to your session)")]
        session: Option<String>,
    },
    #[command(hide = true)]
    WatchBoard {
        lane: String,
        reader: String,
        done: usize,
        digest_ms: u64,
    },
    #[command(about = "Configure automatic staffing for a lane task")]
    Slots(crate::task_slots::SlotsArgs),
    #[command(hide = true)]
    ArchiveClosed,
    #[command(hide = true, about = "Copy recent tasks to the synced task store")]
    CloudImport {
        #[arg(long, help = "Import the configured global task lane instead")]
        global: bool,
    },
    #[command(hide = true, about = "Back up synced tasks and prune old backups")]
    CloudExport {
        #[arg(long, help = "Directory that holds the dated backups")]
        dir: PathBuf,
        #[arg(long, help = "Delete backups older than this many days")]
        keep_days: u64,
    },
    #[command(about = "Initialize the local task store from a snapshot or as a new board")]
    LocalImport {
        #[arg(required_unless_present = "empty", conflicts_with = "empty")]
        snapshot: Option<PathBuf>,
        #[arg(long)]
        empty: bool,
    },
    #[command(
        hide = true,
        about = "Inspect or pause synced task writes for migration"
    )]
    CloudWrites {
        #[arg(long, requires = "confirm")]
        paused: Option<bool>,
        #[arg(long, requires = "paused")]
        confirm: Option<String>,
    },
    #[command(about = "Publish a task and confirm remote acceptance before sharing its id")]
    Publish {
        #[arg(value_name = "ID", help = "Task id")]
        id: String,
        #[arg(long, help = "Emit the publication receipt as JSON")]
        json: bool,
    },
    #[command(about = "Create a durable task in this project")]
    Create {
        #[arg(value_name = "TITLE", help = "One-line imperative title")]
        title: String,
        #[arg(
            long,
            value_name = "TEXT",
            help = "Markdown body / acceptance criteria"
        )]
        body: Option<String>,
        #[arg(
            long,
            value_name = "STATUS",
            help = "open|in_progress|blocked|done|canceled"
        )]
        status: Option<String>,
        #[arg(
            long = "assignee",
            value_name = "ID",
            value_delimiter = ',',
            help = "Assignee slug for durable assignment, or a session id (repeatable, comma-separated)"
        )]
        assignees: Vec<String>,
        #[arg(
            long = "label",
            value_name = "LABEL",
            value_delimiter = ',',
            help = "Label(s) (repeatable, comma-separated)"
        )]
        labels: Vec<String>,
        #[arg(
            long,
            value_name = "PRIORITY",
            help = "none|low|med|high|urgent or 0..4"
        )]
        priority: Option<String>,
        #[arg(
            long,
            value_name = "PLACEMENT",
            help = "Worker placement: fleet, machine, workspace, or a machine or group"
        )]
        placement: Option<String>,
        #[arg(long, value_name = "ID", help = "Task id to nest under")]
        parent: Option<String>,
        #[arg(
            long = "blocked-by",
            value_delimiter = ',',
            help = "Add prerequisite task ids from this task lane"
        )]
        blocked_by: Vec<String>,
        #[arg(
            long,
            help = "Write to the global lane (~/.team-machine/tasks) not this project; machine-local, use a project lane for cross-machine assignments"
        )]
        global: bool,
        #[arg(long, help = "Emit the created task as JSON")]
        json: bool,
    },
    #[command(about = "List tasks in this project (and the global lane)")]
    List {
        #[arg(long, value_name = "STATUS", help = "Filter by status")]
        status: Option<String>,
        #[arg(long, help = "Only open tasks with no unfinished blockers")]
        ready: bool,
        #[arg(long, value_name = "ID", help = "Tasks directly blocked by this task")]
        blocker: Option<String>,
        #[arg(long, value_name = "ID", help = "Tasks directly under this parent")]
        parent: Option<String>,
        #[arg(
            long,
            value_name = "SLUG|SESSION",
            help = "Filter by assignee slug or session id"
        )]
        assignee: Option<String>,
        #[arg(long, help = "Include done/canceled tasks (hidden by default)")]
        all: bool,
        #[arg(
            long = "label",
            value_name = "LABEL",
            help = "Require every given label"
        )]
        labels: Vec<String>,
        #[arg(
            long,
            conflicts_with = "global",
            help = "Include configured projects and the global lane"
        )]
        all_projects: bool,
        #[arg(long, help = "List only the global lane")]
        global: bool,
        #[arg(
            short = 'n',
            long,
            value_name = "N",
            help = "Show the N most recently updated tasks (0 for every task; default 30 in text, every task in --json)"
        )]
        limit: Option<usize>,
        #[arg(
            long,
            help = "Emit as JSON (task bodies left out; `tm task show` reads one)"
        )]
        json: bool,
        #[arg(long, requires = "json", help = "Include each task's body in the JSON")]
        bodies: bool,
        #[arg(
            long,
            requires = "json",
            help = "Include each task's field_marks in the JSON (left out by default: they are most of a listing's bytes)"
        )]
        field_marks: bool,
    },
    #[command(about = "Show one task in full")]
    Show {
        #[arg(value_name = "ID", help = "Task id")]
        id: String,
        #[arg(long, help = "Emit as JSON")]
        json: bool,
        #[arg(long, help = "Include all task notes")]
        all: bool,
        #[arg(
            long,
            conflicts_with = "no_notes",
            help = "Print all notes and the body without shortening long lines"
        )]
        full: bool,
        #[arg(
            long,
            requires = "json",
            conflicts_with = "all",
            help = "Omit task notes"
        )]
        no_notes: bool,
    },
    #[command(
        about = "Update task(s) (status/title/body/assignees/claim)",
        long_about = "Update one or more tasks with the same patch. Claim one task at a time. A shared task store must confirm a claim before the command reports success. On Git-backed boards, ordinary edits are saved locally and queued for publication."
    )]
    Update(Box<TaskUpdateArgs>),
    #[command(about = "Attach session/commit provenance to a task")]
    Link {
        #[arg(value_name = "ID", help = "Task id")]
        id: String,
        #[arg(
            long = "session",
            value_name = "SESSION",
            value_delimiter = ',',
            help = "Session id(s) to link; repeatable and comma-separated"
        )]
        sessions: Vec<String>,
        #[arg(
            long = "commit",
            value_name = "SHA",
            value_delimiter = ',',
            help = "Commit SHA or local revision (resolved before linking); repeatable and comma-separated"
        )]
        commits: Vec<String>,
        #[arg(long, help = "Emit the updated task as JSON")]
        json: bool,
    },
    #[command(about = "Remove erroneous commit provenance from a task")]
    Unlink {
        #[arg(value_name = "ID", help = "Task id")]
        id: String,
        #[arg(
            long = "commit",
            value_name = "SHA",
            value_delimiter = ',',
            help = "Commit SHA(s) to remove (hex only, never resolved); repeatable and comma-separated"
        )]
        commits: Vec<String>,
        #[arg(long, help = "Emit the updated task as JSON")]
        json: bool,
    },
}

#[derive(Args, Debug)]
struct TaskUpdateArgs {
    #[arg(
        value_name = "ID",
        num_args = 1..,
        required = true,
        help = "Task id(s); one patch applies to each, sharing one publication"
    )]
    ids: Vec<String>,
    #[arg(long, value_name = "TITLE", help = "New title")]
    title: Option<String>,
    #[arg(long, value_name = "STATUS", help = "New status")]
    status: Option<String>,
    #[arg(
        long = "owner-status",
        value_name = "STATE:TEXT",
        help = "Owner lane report, e.g. `working: implementing the fix` (working|blocked|needs|landed, one line); `working:` sets the `doing` line and `working:` with no text clears it"
    )]
    owner_status: Option<String>,
    #[arg(
        long,
        value_name = "PLACEMENT",
        help = "Worker placement: fleet, machine, workspace, a machine or group, or inherit to clear"
    )]
    placement: Option<String>,
    /// Park a series so slots cannot staff it.
    #[arg(long, value_name = "REASON", conflicts_with = "unpark", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    park: Option<String>,
    /// Allow slots to staff this series again.
    #[arg(long)]
    unpark: bool,
    #[arg(long, value_name = "TEXT", help = "Replace the markdown body")]
    body: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        conflicts_with = "body",
        help = "Append one paragraph to the markdown body; the agent holding the task sees exactly these lines at its next turn"
    )]
    append: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        help = "Add a note to the task log; the agent holding the task sees it as one line at its next turn"
    )]
    note: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with_all = ["body", "append"],
        help = "Append a UTF-8 file as one paragraph to the markdown body"
    )]
    append_file: Option<PathBuf>,
    #[arg(
        long,
        value_name = "PRIORITY",
        help = "none|low|med|high|urgent or 0..4"
    )]
    priority: Option<String>,
    #[arg(
        long = "assignee",
        value_name = "ID",
        value_delimiter = ',',
        help = "Add assignee(s)"
    )]
    assignees: Vec<String>,
    #[arg(
        long = "unassign",
        value_name = "ID",
        value_delimiter = ',',
        help = "Remove assignee(s)"
    )]
    unassign: Vec<String>,
    #[arg(
        long = "label",
        value_name = "LABEL",
        value_delimiter = ',',
        help = "Add label(s)"
    )]
    labels: Vec<String>,
    #[arg(
        long = "remove-label",
        value_name = "LABEL",
        value_delimiter = ',',
        help = "Remove label(s); removal wins if also passed with --label"
    )]
    remove_labels: Vec<String>,
    #[arg(long, value_name = "ID", help = "Set task id to nest under")]
    parent: Option<String>,
    #[arg(
        long = "blocked-by",
        value_delimiter = ',',
        help = "Add prerequisite task ids from this task lane"
    )]
    blocked_by: Vec<String>,
    #[arg(
        long = "remove-blocker",
        value_delimiter = ',',
        help = "Remove prerequisite task ids"
    )]
    remove_blockers: Vec<String>,
    #[arg(long, help = "Claim the task for this session (open -> in_progress)")]
    claim: bool,
    #[arg(long, help = "Release any current claim (in_progress -> open)")]
    release: bool,
    #[arg(
        long,
        value_name = "SESSION",
        help = "Acting session for --claim (default: $TM_SESSION)"
    )]
    session: Option<String>,
    #[arg(long, help = "Emit the updated task as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct AgentArgs {
    #[command(subcommand)]
    command: AgentCommand,
}

#[derive(Subcommand, Debug)]
enum AgentCommand {
    #[command(about = "Bind a live session to a manual network profile without replacing it")]
    Adopt {
        name: String,
        session: String,
        #[arg(long, help = "Emit the adoption receipt as JSON")]
        json: bool,
    },
    #[command(about = "List profiles and their runtime status")]
    List {
        #[arg(long, value_name = "PATH", help = "Repository context (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long, help = "Emit as JSON")]
        json: bool,
    },
    #[command(about = "Print a profile")]
    Show {
        name: String,
        #[arg(long, value_name = "PATH", help = "Repository context (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long, help = "Emit the public profile record as JSON")]
        json: bool,
    },
    #[command(about = "Print the path of the agent's agent.ts")]
    Path {
        name: String,
        #[arg(long, value_name = "PATH", help = "Repository context (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(
            long,
            help = "Use ~/.team-machine/config/agents instead of the project"
        )]
        global: bool,
    },
    #[command(about = "Open the agent's agent.ts in $VISUAL/$EDITOR")]
    Edit {
        name: String,
        #[arg(long, value_name = "PATH", help = "Repository context (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(
            long,
            help = "Edit ~/.team-machine/config/agents instead of the project"
        )]
        global: bool,
    },
    #[command(about = "Record running and start the profile now")]
    Start {
        name: String,
        #[arg(long, value_name = "PATH", help = "Repository context (default: cwd)")]
        cwd: Option<PathBuf>,
    },
    #[command(about = "Record stopped and stop the profile's live sessions")]
    Stop {
        name: String,
        #[arg(long, value_name = "PATH", help = "Repository context (default: cwd)")]
        cwd: Option<PathBuf>,
    },
    #[command(about = "Stop the profile, then start it again")]
    Restart {
        name: String,
        #[arg(long, value_name = "PATH", help = "Repository context (default: cwd)")]
        cwd: Option<PathBuf>,
    },
    #[command(about = "Show a profile's desired state and live sessions")]
    Status {
        name: String,
        #[arg(long, value_name = "PATH", help = "Repository context (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long, help = "Emit as JSON")]
        json: bool,
    },
}

#[derive(Args, Debug)]
struct WhyArgs {
    #[command(subcommand)]
    command: WhyCommand,
}

#[derive(Subcommand, Debug)]
enum WhyCommand {
    #[command(about = "Create, inspect, or list durable attribution checkpoints")]
    Checkpoint(CheckpointArgs),
    #[command(about = "Explain why a commit exists — the session(s)/prompt behind it")]
    Commit(WhyCommitArgs),
    #[command(about = "Trace a source line (path:line) to the session/prompt that wrote it")]
    Line(ExplainArgs),
    #[command(
        about = "Trace what a session was asked to do — its launch/relay instruction + the human turn behind it"
    )]
    Session(OriginArgs),
    #[command(about = "List commits attributed to a session")]
    Commits(CommitsArgs),
}

#[derive(Args, Debug)]
struct WhyCommitArgs {
    #[arg(value_name = "COMMIT", help = "Commit-ish (sha, HEAD, tag, …)")]
    rev: String,
    #[arg(
        long,
        value_name = "PATH",
        help = "Repository to resolve the commit in (default: current directory)"
    )]
    repo: Option<PathBuf>,
    #[arg(long, help = "Emit the attribution as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ExplainArgs {
    #[arg(value_name = "PATH:LINE", help = "Source location, e.g. src/lib.rs:42")]
    target: String,
    #[arg(long, help = "Emit the attribution as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct OriginArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        short = 'n',
        long = "recent",
        default_value_t = 3,
        value_name = "N",
        help = "Also show the N most recent human turns (the CURRENT mandate, not just genesis; 0 to omit)"
    )]
    recent: usize,
    #[arg(long, help = "Emit the origin as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct CommitsArgs {
    #[arg(value_name = "SESSION", help = "Session id (or `latest`)")]
    session: String,
    #[arg(
        short = 'n',
        long = "limit",
        default_value_t = 50,
        help = "Maximum number of attributed commits to show"
    )]
    limit: usize,
    #[arg(long, help = "Emit the commit links as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct CheckpointArgs {
    #[command(subcommand)]
    command: CheckpointCommand,
}

#[derive(Subcommand, Debug)]
enum CheckpointCommand {
    #[command(about = "Freeze attribution for a commit into a durable record")]
    Create(CheckpointCreateArgs),
    #[command(about = "Render a stored checkpoint")]
    Inspect(CheckpointInspectArgs),
    #[command(about = "List checkpoints in the current repo's scope")]
    List(CheckpointListArgs),
    #[command(about = "Fork a linked session at the checkpoint event cursor")]
    Fork(CheckpointForkArgs),
}

#[derive(Args, Debug)]
struct CheckpointCreateArgs {
    #[arg(value_name = "COMMIT", help = "Commit-ish to checkpoint")]
    rev: String,
    #[arg(
        long,
        value_name = "PATH",
        help = "Repository (default: current directory)"
    )]
    repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct CheckpointInspectArgs {
    #[arg(value_name = "ID", help = "Checkpoint id (chk-…)")]
    id: String,
    #[arg(long, help = "Emit the checkpoint as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct CheckpointListArgs {
    #[arg(long, help = "Emit the list as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct CheckpointForkArgs {
    #[arg(value_name = "ID", help = "Checkpoint id (chk-…)")]
    id: String,
    #[arg(long, value_name = "SESSION", help = "Linked session to fork")]
    session: Option<String>,
    #[arg(long, help = "Emit the forked session metadata as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct RecoveryArgs {
    #[command(subcommand)]
    command: RecoveryCommand,
}

#[derive(Subcommand, Debug)]
enum RecoveryCommand {
    #[command(about = "Archive-first reconciliation of stale primary checkout paths")]
    Reconcile(RecoveryReconcileArgs),
    #[command(about = "Archive uncommitted primary checkout paths to a recovery ref")]
    Preserve(RecoveryPreserveArgs),
    #[command(about = "Restore sessions interrupted by the last reboot")]
    Reboot(RecoveryRebootArgs),
}

#[derive(Args, Debug)]
struct RecoveryRebootArgs {
    #[arg(long, help = "List candidates without restoring them")]
    list: bool,
    #[arg(long, help = "Print result as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct RecoveryReconcileArgs {
    #[arg(long, help = "Directory of the repository (defaults to current dir)")]
    cwd: Option<PathBuf>,
    #[arg(long, help = "Existing verified archive ref containing exact variants")]
    r#ref: Option<String>,
    #[arg(long, help = "Reason for reconciliation")]
    reason: Option<String>,
    #[arg(long, help = "Print result as JSON")]
    json: bool,
    #[arg(num_args = 0.., help = "Specific paths to reconcile")]
    paths: Vec<String>,
}

#[derive(Args, Debug)]
struct RecoveryPreserveArgs {
    #[arg(long, help = "Directory of the repository (defaults to current dir)")]
    cwd: Option<PathBuf>,
    #[arg(long, help = "Session id or label")]
    session: Option<String>,
    #[arg(long, help = "Reason for preservation")]
    reason: Option<String>,
    #[arg(long, help = "Print result as JSON")]
    json: bool,
}

#[derive(Args, Debug)]
struct ServeArgs {
    #[arg(
        long,
        default_value = "127.0.0.1",
        help = "Bind address (interface or IP)"
    )]
    bind: String,
    #[arg(long, default_value_t = 7777, help = "TCP port")]
    port: u16,
    #[arg(
        long,
        value_name = "HEX",
        help = "Bearer token required on every request. Required when --bind is not loopback."
    )]
    token: Option<String>,
    #[arg(
        long,
        help = "Run against an explicit temporary TM_HOME without requiring landed build provenance"
    )]
    isolated: bool,
}

#[derive(Args, Debug)]
pub struct ConnectArgs {
    #[arg(
        long,
        value_name = "UDID",
        conflicts_with = "setup",
        help = "Pair the Dev (or else Release) app on an explicit booted simulator without printing credentials"
    )]
    simulator: Option<String>,
    #[arg(
        long,
        help = "First make the daemon phone-reachable (rebind + token) via `daemon install`"
    )]
    setup: bool,
    #[arg(
        long,
        default_value = "0.0.0.0",
        help = "Bind address to use with --setup (default 0.0.0.0 = LAN + tailnet)"
    )]
    bind: String,
    #[arg(
        long,
        value_name = "HEX",
        help = "Token to use with --setup (auto-generated if omitted)"
    )]
    token: Option<String>,
    #[arg(
        long,
        value_name = "URL",
        help = "Override the embedded daemon URL (skip interface auto-detect)"
    )]
    url: Option<String>,
    #[arg(long, help = "Only advertise the tailnet (Tailscale) address")]
    tailnet: bool,
    #[arg(long, help = "Only advertise the LAN address")]
    lan: bool,
    #[arg(long = "no-qr", help = "Suppress the terminal QR render")]
    no_qr: bool,
}

#[derive(Args, Debug)]
struct DaemonArgs {
    #[command(subcommand)]
    command: DaemonCommand,
}

#[derive(Args, Debug)]
struct PermissionsArgs {
    #[command(subcommand)]
    command: PermissionsCommand,
}

#[derive(Subcommand, Debug)]
enum PermissionsCommand {
    /// Read the daemon's privacy state without showing a system prompt.
    Status,
    /// Ask macOS for grants from the installed daemon. Run this yourself in a terminal.
    Grant,
}

#[derive(Subcommand, Debug)]
enum DaemonCommand {
    #[command(about = "Serve Team Machine tools over MCP")]
    Mcp {
        /// Listen on loopback HTTP instead of using stdin and stdout.
        #[arg(long, value_name = "PORT", num_args = 0..=1, default_missing_value = "7788")]
        http: Option<u16>,
    },
    #[command(about = "Validate this binary before changing the live daemon")]
    Check {
        #[arg(long, help = "Require the binary to contain this exact Git SHA")]
        expected_sha: Option<String>,
    },
    #[command(
        about = "Write + load the supervised user service (replaces any manual `tm daemon serve`)"
    )]
    Install {
        #[arg(long, help = "TCP port (default: keep existing, else 7777)")]
        port: Option<u16>,
        #[arg(
            long,
            help = "Bind address/interface. Non-loopback (e.g. 0.0.0.0) reaches phones/other machines + requires a token (default: keep existing, else 127.0.0.1)"
        )]
        bind: Option<String>,
        #[arg(
            long,
            value_name = "HEX",
            help = "Bearer token. Kept from the existing service definition if omitted; auto-generated for a non-loopback bind"
        )]
        token: Option<String>,
    },
    #[command(about = "Re-exec the daemon so it picks up a freshly built release binary")]
    Restart {
        #[arg(
            long,
            num_args = 2,
            value_names = ["STAGED", "INSTALLED"],
            help = "Rename STAGED over INSTALLED just before the daemon stops, so the CLI and its daemon change together; repeatable"
        )]
        promote: Vec<PathBuf>,
    },
    #[command(about = "Check supervisor registration safety before replacing the daemon")]
    PromotionPreflight {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Wait for the supervisor to run this exact daemon build")]
    Wait {
        #[arg(
            long,
            default_value_t = 45,
            help = "Seconds of NO published boot progress before calling the daemon wedged. Not a budget for the whole boot: a daemon rehydrating a large durable store keeps its patience while it keeps working"
        )]
        idle_timeout: u64,
    },
    #[command(hide = true)]
    RestartAfterDelay {
        #[arg(long, default_value_t = 250)]
        millis: u64,
    },
    #[command(hide = true)]
    FinishPeerUpdate {
        #[arg(long)]
        expected_sha256: String,
        #[arg(long)]
        previous_sha256: String,
        #[arg(long)]
        expected_git_sha: Option<String>,
        #[arg(long, default_value_t = 750)]
        millis: u64,
    },
    #[command(about = "Show whether the daemon is loaded, its pid, and serve health")]
    Status,
    #[command(about = "Tail the daemon's stdout/stderr logs, spanning rotated generations")]
    Logs {
        #[arg(
            short,
            long,
            help = "Follow the logs, retrying across rotation (tail -F)"
        )]
        follow: bool,
        #[arg(
            short = 'n',
            long,
            default_value_t = 50,
            help = "Lines of history to show per stream; the shortfall after a rotation comes from the rotated file"
        )]
        lines: u64,
    },
    #[command(about = "Stop + unload the daemon and remove its plist")]
    Uninstall,
    #[command(about = "Run the daemon in the foreground (HTTP + WebSocket fanout)")]
    Serve(ServeArgs),
    #[command(
        name = "api",
        about = "Serve configured models through an OpenAI-compatible loopback API"
    )]
    Api(ModelApiArgs),
    #[command(about = "Manage a Cloudflare Tunnel (trycloudflare.com) for phone access")]
    Tunnel {
        #[command(subcommand)]
        command: TunnelSubcommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum TunnelSubcommand {
    #[command(about = "Start the Cloudflare Tunnel")]
    Start,
    #[command(about = "Stop the Cloudflare Tunnel")]
    Stop,
    #[command(hide = true, about = "Internal: run the tunnel supervisor")]
    Run,
    #[command(
        hide = true,
        about = "Internal: run the direct carrier (LAN/tailnet auth proxy)"
    )]
    Carrier,
    #[command(
        hide = true,
        about = "Internal: run a standalone PIN auth proxy on a fixed port"
    )]
    Proxy {
        #[arg(long, help = "Fixed localhost port to bind the auth proxy on")]
        port: u16,
        #[arg(
            long,
            help = "Loopback daemon address to forward PIN-authenticated requests"
        )]
        target: std::net::SocketAddr,
        #[arg(long, help = "Loopback capability sidecar address")]
        capability_target: std::net::SocketAddr,
    },
    #[command(about = "Show tunnel status")]
    Status {
        #[arg(long, help = "JSON output")]
        json: bool,
    },
    #[command(about = "Configure tunnel settings")]
    Setup {
        #[command(subcommand)]
        command: TunnelSetupCommand,
    },
    #[command(about = "Show tunnel logs")]
    Logs {
        #[arg(short, long, help = "Follow the logs")]
        follow: bool,
        #[arg(short = 'n', long, default_value_t = 50, help = "Lines of history")]
        lines: u64,
    },
}

#[derive(Args, Debug)]
pub struct CloudWriterSubcommand {
    #[command(subcommand)]
    pub command: CloudWriterCommand,
}

#[derive(Subcommand, Debug)]
pub enum CloudWriterCommand {
    Start {
        #[arg(long, help = "Run the writer runtime directly in the foreground")]
        foreground: bool,
    },
    Stop,
    /// Discard the unacknowledged outbox tail and rewind the projection to the
    /// acknowledged cursor, so the next rebuild re-projects current state.
    ///
    /// Recovery only, for a pending region the edge will not accept and that
    /// cannot be repaired in place. The exact prior log is preserved first.
    #[command(hide = true)]
    ResetPending,
    /// Remove pending rows this machine cannot publish (rows owned by another
    /// machine), keeping every other queued row. The prior log is preserved.
    DropUnowned,
    /// Force a new sequence-numbering generation: discards the pending queue,
    /// restarts the edge's cursor for this machine, and rebuilds the projection
    /// from durable state. The prior log is preserved first.
    RotateSequenceEpoch,
    #[command(hide = true)]
    Supervise {
        marker: String,
        state_dir: PathBuf,
        owner_token: String,
        bun: PathBuf,
        config: PathBuf,
        runtime: PathBuf,
    },
    #[command(hide = true)]
    BuildRuntime {
        #[arg(long)]
        source_root: PathBuf,
        #[arg(long)]
        target_dir: PathBuf,
    },
}

#[derive(Subcommand, Debug)]
enum DeploymentCloudCommand {
    Writer {
        #[command(subcommand)]
        command: DeploymentWriterCommand,
    },
}

#[derive(Subcommand, Debug)]
enum DeploymentWriterCommand {
    Status {
        #[arg(long)]
        json: bool,
    },
    Reconcile {
        #[arg(long)]
        rollback: bool,
    },
}

#[derive(Args, Debug)]
struct MessengerSetupSubcommand {
    #[command(subcommand)]
    command: MessengerSetupCommand,
}

#[derive(Subcommand, Debug)]
enum MessengerSetupCommand {
    #[command(about = "Connect a Slack bot to a session or configured agent")]
    AddSlack {
        #[arg(value_name = "ID")]
        id: String,
        #[arg(
            long,
            value_name = "TARGET",
            help = "Live session ID or slug, or a configured agent"
        )]
        session: String,
        #[arg(
            long = "team-id",
            value_name = "TEAM_ID",
            help = "Require the bot to belong to this Slack workspace"
        )]
        team_id: Option<String>,
        #[arg(
            long,
            value_name = "MEMBER_ID",
            help = "Use one private Slack DM with this member for messages, questions and shares"
        )]
        owner: Option<String>,
        #[arg(
            long = "allow-channel-posts",
            help = "Allow explicit top-level channel posts without an inbound thread"
        )]
        allow_channel_posts: bool,
        #[arg(
            long = "tokens-stdin",
            help = "Read Slack botToken and appToken as JSON from stdin"
        )]
        tokens_stdin: bool,
    },
    #[command(about = "Start pairing a Telegram bot")]
    AddTelegram {
        #[arg(
            long,
            value_name = "TARGET",
            help = "Live session ID or slug, or a configured agent"
        )]
        session: String,
        #[arg(long, help = "Read the Telegram bot token from stdin")]
        token_stdin: bool,
    },
    #[command(about = "Complete pairing after sending the Telegram connection command")]
    ConfirmTelegram { id: String },
    #[command(about = "Cancel a pending Telegram pairing")]
    CancelTelegram { id: String },
}

#[derive(Args, Debug)]
struct MessengerSubcommand {
    #[command(subcommand)]
    command: MessengerCommand,
}

#[derive(Subcommand, Debug)]
enum MessengerCommand {
    #[command(about = "Post a message through a configured messenger account")]
    Post {
        #[arg(value_name = "ID")]
        id: String,
        #[arg(
            long,
            value_name = "MESSAGE_ID",
            help = "Accepted inbound route to reply to in its own channel thread"
        )]
        route: Option<String>,
        #[arg(
            long,
            value_name = "CHANNEL_ID",
            conflicts_with = "route",
            help = "Channel for a top-level post (needs allowChannelPosts)"
        )]
        channel: Option<String>,
        #[arg(long = "text-stdin", help = "Read post text from stdin")]
        text_stdin: bool,
        #[arg(
            value_name = "TEXT",
            required_unless_present = "text_stdin",
            conflicts_with = "text_stdin",
            help = "Message text to post"
        )]
        text: Vec<String>,
    },
    #[command(about = "Change the Team Machine target for a configured bot")]
    Bind {
        #[arg(value_name = "ID")]
        id: String,
        #[arg(value_name = "SESSION")]
        session: String,
        #[arg(
            long,
            value_name = "CHANNEL",
            help = "Bind only this Slack channel to SESSION; other channels keep the account's binding"
        )]
        channel: Option<String>,
    },
    #[command(about = "List configured messenger identities without secrets")]
    List {
        #[arg(long, help = "Emit JSON")]
        json: bool,
    },
    #[command(about = "Remove a configured messenger identity")]
    Remove {
        #[arg(value_name = "ID")]
        id: String,
    },
    #[command(about = "Show bridge and account connection state")]
    Status {
        #[arg(long, help = "Emit JSON")]
        json: bool,
    },
}

#[derive(Parser, Debug)]
pub struct RelaySubcommand {
    #[command(subcommand)]
    pub command: RelayCommand,
}

#[derive(Subcommand, Debug)]
pub enum RelayCommand {
    #[command(about = "Turn off the relay across all machines")]
    Off,
    #[command(about = "Turn on the relay across all machines")]
    On,
    #[command(about = "Show relay status for this machine and the fleet")]
    Status {
        #[arg(long, help = "Show the local relay writer and supervisor")]
        local: bool,
        #[arg(long, help = "Emit structured relay policy and state")]
        json: bool,
    },
    #[command(
        about = "Read an existing command receipt on its requesting machine without replaying it"
    )]
    Command {
        command_id: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Approve or deny a phone's pending device pairing")]
    Device(CloudDeviceSubcommand),
    #[command(about = "Inspect or change relay write limits")]
    Spend(CloudSpendSubcommand),
    #[command(about = "Arm a short window so the designated phone can finish pairing remotely")]
    Pair(CloudPairSubcommand),
    #[command(about = "Start, stop, or repair the local relay writer")]
    Writer(CloudWriterSubcommand),
}

#[derive(Parser, Debug)]
pub struct CloudPairSubcommand {
    #[command(subcommand)]
    pub command: CloudPairCommand,
}

#[derive(Subcommand, Debug)]
pub enum CloudPairCommand {
    #[command(about = "Let the designated phone pair over the tunnel, without a second approval")]
    Open,
    #[command(about = "Close the pairing window immediately")]
    Close,
}

#[derive(Parser, Debug)]
pub struct CloudSpendSubcommand {
    #[command(subcommand)]
    pub command: CloudSpendCommand,
}

#[derive(Subcommand, Debug)]
pub enum CloudSpendCommand {
    #[command(about = "Show effective limits, current usage, and retry times")]
    Inspect {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Set a durable network override without clearing current usage")]
    Set {
        #[arg(long)]
        window_units: u64,
        #[arg(long)]
        day_units: u64,
        #[arg(long, value_name = "NETWORK-ID")]
        confirm: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Remove the override and return to compiled defaults without clearing usage")]
    Reset {
        #[arg(long, value_name = "NETWORK-ID")]
        confirm: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Parser, Debug)]
pub struct CloudDeviceSubcommand {
    #[command(subcommand)]
    pub command: CloudDeviceCommand,
}

#[derive(Subcommand, Debug)]
pub enum CloudDeviceCommand {
    #[command(about = "Trust a pending device key after comparing its fingerprint with the phone")]
    Approve {
        #[arg(value_name = "REQUEST-ID")]
        request_id: String,
    },
    #[command(about = "Reject a pending device key and clear the request")]
    Deny {
        #[arg(value_name = "REQUEST-ID")]
        request_id: String,
    },
    #[command(
        about = "Untrust an approved device so it can no longer read fleet data or refresh credentials"
    )]
    Revoke {
        #[arg(value_name = "DEVICE-ID")]
        device_id: String,
        #[arg(long, help = "Skip the confirmation prompt")]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum TunnelSetupCommand {
    #[command(about = "Set the PIN (6-128 alphanumeric chars)")]
    Pin { pin: String },
    #[command(about = "Configure cloudflare tunnel type and credentials")]
    Cloudflare {
        #[arg(
            long,
            value_name = "quick|named",
            help = "Tunnel type. Defaults to named when provisioning args are present, else quick"
        )]
        cf_type: Option<String>,
        #[arg(long, help = "Cloudflare zone domain, such as example.com")]
        domain: Option<String>,
        #[arg(
            long,
            value_name = "ACCOUNT_ID",
            help = "Cloudflare account ID (inferred from --domain when omitted)"
        )]
        account: Option<String>,
        #[arg(long, help = "Tunnel name (default: team-machine-<hostname>)")]
        tunnel_name: Option<String>,
        #[arg(long, help = "Stable hostname (default: team-machine.<domain>)")]
        hostname: Option<String>,
        #[arg(
            long,
            value_name = "UUID",
            help = "Adopt an already-provisioned tunnel by UUID instead of creating one"
        )]
        tunnel_id: Option<String>,
        #[arg(
            long,
            value_name = "PATH",
            help = "Credentials JSON for --tunnel-id (default: ~/.cloudflared/<uuid>.json)"
        )]
        credentials_file: Option<String>,
    },
    #[command(about = "Enable/disable auto-start on daemon boot")]
    AutoStart {
        #[arg(value_name = "yes|no")]
        value: String,
    },
    #[command(
        about = "Set the stable public HTTPS URL `tm app connect` advertises (omit to clear)"
    )]
    PublicUrl {
        #[arg(value_name = "https://host")]
        url: Option<String>,
    },
    #[command(about = "Show current tunnel config")]
    Show,
}

#[derive(Args, Debug)]
struct SetupArgs {
    #[arg(long, help = "Accept setup defaults without prompting")]
    yes: bool,
    #[command(subcommand)]
    command: Option<SetupCommand>,
}

#[derive(Subcommand, Debug)]
enum SetupCommand {
    #[command(about = "Check the local installation and show how to fix problems")]
    Check(DoctorArgs),
    #[command(about = "Install the latest Team Machine release")]
    Update {
        #[arg(
            long,
            value_enum,
            help = "Release channel (defaults to the installed channel)"
        )]
        channel: Option<crate::commands::release_update::Channel>,
    },
    #[command(about = "Manage PIN authentication for CLI sends (set|status|verify|clear)")]
    Pin(PinArgs),
    #[command(about = "Inspect or request macOS privacy grants for the installed daemon")]
    Permissions(PermissionsArgs),
    #[command(about = "Install shell wrappers so agent CLIs run through Team Machine by default")]
    Shell(SetupShellArgs),
    #[command(
        about = "Install git hooks + note sync so commits are tied to their Team Machine session"
    )]
    Git(SetupGitArgs),
    #[command(about = "Connect a Slack or Telegram bot")]
    Messenger(MessengerSetupSubcommand),
    #[command(about = "Inspect, plan, or apply ended PTY history retention")]
    Retention(RetentionArgs),
}

#[derive(Args, Debug)]
struct SetupShellArgs {
    #[arg(
        long,
        value_name = "SHELL",
        default_value = "auto",
        help = "Shell to configure: auto|zsh|bash"
    )]
    shell: String,
    #[arg(
        long,
        value_name = "PATH",
        help = "Directory for generated wrapper scripts (default: ~/.team-machine/bin)"
    )]
    bin_dir: Option<PathBuf>,
    #[arg(
        long,
        value_name = "LIST",
        default_value = "claude,codex",
        help = "Comma-separated agent commands to wrap: claude,codex,opencode,pi,grok,agy,muse"
    )]
    wrap: String,
    #[arg(
        long,
        value_name = "MODE",
        default_value = "none",
        help = "Optional daemon install: none, or the platform supervisor (launchd on macOS, systemd on Linux)"
    )]
    daemon: String,
    #[arg(long, help = "Accept defaults without prompting")]
    yes: bool,
    #[arg(long, help = "Print the install plan without writing files")]
    dry_run: bool,
}

#[derive(Args, Debug)]
struct SetupGitArgs {
    #[arg(
        long,
        value_name = "PATH",
        help = "Repository to set up (default: current directory)"
    )]
    repo: Option<PathBuf>,
    #[arg(
        long,
        value_name = "NAME",
        help = "Remote to sync Team Machine notes and task refs with"
    )]
    remote: Option<String>,
    #[arg(long, help = "Remove Team Machine git hooks and note-sync config")]
    uninstall: bool,
    #[arg(
        long,
        help = "Back up and chain a pre-existing foreign hook instead of refusing"
    )]
    force: bool,
    #[arg(long, help = "Apply without prompting")]
    yes: bool,
    #[arg(long, help = "Print the plan without changing anything")]
    dry_run: bool,
}

#[derive(Args, Debug)]
struct ModelApiArgs {
    #[arg(
        long,
        default_value = "127.0.0.1",
        help = "Loopback IP address to bind"
    )]
    bind: String,
    #[arg(long, default_value_t = 8787, help = "TCP port; 0 chooses a free port")]
    port: u16,
    #[arg(
        long,
        value_name = "PATH",
        help = "Directory whose Team Machine configuration supplies profiles and groups"
    )]
    config_cwd: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = 1800,
        help = "Stop an inactive model conversation after this many seconds"
    )]
    idle_timeout_seconds: u64,
    #[arg(
        long,
        default_value_t = 600,
        help = "Fail a model turn after this many seconds"
    )]
    turn_timeout_seconds: u64,
    #[arg(
        long,
        value_name = "ACCOUNT",
        help = "Account selector the run admits once per provider: active, project, or a configured account name"
    )]
    account: Option<String>,
    #[arg(
        long = "account-strategy",
        value_name = "STRATEGY",
        help = "Account routing strategy for run admission: fixed, preferred_then_fallback, round_robin, least_used, manual"
    )]
    account_strategy: Option<String>,
    #[arg(
        long = "account-pool",
        value_name = "A,B",
        value_delimiter = ',',
        help = "Ordered fallback/load-balancing pool for run admission"
    )]
    account_pool: Vec<String>,
}

pub fn parse() -> Result<Invocation> {
    let args: Vec<OsString> = std::env::args_os().collect();
    parse_from(args)
}

fn parse_parent_id(raw: &str) -> Result<String> {
    if raw.trim().is_empty() {
        bail!("parent session must not be blank; omit --parent-id to use the calling session");
    }
    Ok(raw.to_owned())
}

fn validate_explicit_slug_arg(label: &str, raw: &str) -> Result<()> {
    let normalized = crate::title::slugify_explicit(raw).ok_or_else(|| {
        anyhow::anyhow!("`{label} {raw}` has no usable slug characters (need letters or digits)")
    })?;
    crate::names::validate_explicit_slug(&normalized)
        .with_context(|| format!("invalid {label} `{raw}`"))
}

fn parse_runner_options(
    raw_options: Vec<String>,
) -> Result<std::collections::BTreeMap<String, crate::config_engine::OptionValue>> {
    let mut options = std::collections::BTreeMap::new();
    for raw in raw_options {
        let (key, raw_value) = raw
            .split_once('=')
            .with_context(|| format!("profile option `{raw}` must use KEY=VALUE"))?;
        let key = key.trim();
        let raw_value = raw_value.trim();
        if key.is_empty() || raw_value.is_empty() {
            bail!("profile option `{raw}` must use non-empty KEY=VALUE");
        }
        let value = match raw_value {
            "true" => crate::config_engine::OptionValue::Boolean(true),
            "false" => crate::config_engine::OptionValue::Boolean(false),
            value => crate::config_engine::OptionValue::String(value.to_string()),
        };
        if options.insert(key.to_string(), value).is_some() {
            bail!("profile option `{key}` was provided more than once");
        }
    }
    Ok(options)
}

fn debug_tool_from_args(args: &[OsString]) -> Result<Option<(String, Vec<OsString>)>> {
    let Some(first) = args.get(1) else {
        return Ok(None);
    };
    let first = first.to_string_lossy();
    let (tool, skip) = if let Some(tool) = first.strip_prefix("--_debug=") {
        (tool.to_string(), 2)
    } else if first == "--_debug" {
        let Some(tool) = args.get(2) else {
            bail!("`--_debug` requires a tool name");
        };
        (tool.to_string_lossy().into_owned(), 3)
    } else {
        return Ok(None);
    };
    if tool.is_empty() {
        bail!("`--_debug` requires a tool name");
    }
    let rest = std::iter::once(args[0].clone())
        .chain(args.iter().skip(skip).cloned())
        .collect();
    Ok(Some((tool, rest)))
}

fn parse_debug_canary(mut args: Vec<OsString>) -> Result<Invocation> {
    if args.is_empty() {
        args.push(OsString::from("tm --_debug=canary"));
    } else {
        args[0] = OsString::from("tm --_debug=canary");
    }
    let canary = match CanaryArgs::try_parse_from(args) {
        Ok(canary) => canary,
        Err(error) => {
            let code = if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                0
            } else {
                2
            };
            error.print()?;
            return Ok(Invocation::Exit(code));
        }
    };
    Ok(Invocation::Canary(crate::commands::canary::CanaryRequest {
        timeout_secs: canary.timeout,
        keep: canary.keep,
        json: canary.json,
        permissions: canary.permissions,
        seed_fixture: canary.seed_fixture,
    }))
}

fn cloud_writer_invocation(args: CloudWriterSubcommand) -> Result<Invocation> {
    Ok(Invocation::CloudWriter(match args.command {
        CloudWriterCommand::Start { foreground } => {
            crate::commands::cloud_writer::start(foreground, &crate::build_info::current().git_sha)?
        }
        CloudWriterCommand::Stop => crate::commands::cloud_writer::stop()?,
        CloudWriterCommand::ResetPending => crate::commands::cloud_writer::reset_pending()?,
        CloudWriterCommand::DropUnowned => crate::commands::cloud_writer::drop_unowned()?,
        CloudWriterCommand::RotateSequenceEpoch => {
            crate::commands::cloud_writer::rotate_sequence_epoch()?
        }
        CloudWriterCommand::Supervise {
            marker,
            state_dir,
            owner_token,
            bun,
            config,
            runtime,
        } => crate::commands::cloud_writer::supervise(
            &marker,
            &state_dir,
            &owner_token,
            &bun,
            &config,
            &runtime,
        )?,
        CloudWriterCommand::BuildRuntime {
            source_root,
            target_dir,
        } => crate::commands::cloud_writer::build_runtime(&source_root, &target_dir)?,
    }))
}

fn messenger_setup_invocation(args: MessengerSetupSubcommand) -> Result<Invocation> {
    use crate::commands::messenger::MessengerRequest;
    Ok(Invocation::Messenger(match args.command {
        MessengerSetupCommand::AddSlack {
            id,
            session,
            team_id,
            owner,
            allow_channel_posts,
            tokens_stdin,
        } => MessengerRequest::AddSlack {
            id,
            session,
            team_id,
            owner,
            allow_channel_posts,
            tokens_stdin,
        },
        MessengerSetupCommand::AddTelegram {
            session,
            token_stdin,
        } => MessengerRequest::AddTelegram {
            session,
            token_stdin,
        },
        MessengerSetupCommand::ConfirmTelegram { id } => MessengerRequest::ConfirmTelegram { id },
        MessengerSetupCommand::CancelTelegram { id } => MessengerRequest::CancelTelegram { id },
    }))
}

fn messenger_invocation(args: MessengerSubcommand) -> Result<Invocation> {
    use crate::commands::messenger::MessengerRequest;
    Ok(Invocation::Messenger(match args.command {
        MessengerCommand::Post {
            id,
            route,
            channel,
            text_stdin,
            text,
        } => MessengerRequest::Post {
            id,
            route,
            channel,
            text: if text.is_empty() {
                None
            } else {
                Some(text.join(" "))
            },
            text_stdin,
        },
        MessengerCommand::Bind {
            id,
            session,
            channel,
        } => MessengerRequest::Bind {
            id,
            session,
            channel,
        },
        MessengerCommand::List { json } => MessengerRequest::List { json },
        MessengerCommand::Remove { id } => MessengerRequest::Remove { id },
        MessengerCommand::Status { json } => MessengerRequest::Status { json },
    }))
}

fn local_config_invocation(command: LocalConfigCommand) -> Result<Invocation> {
    Ok(Invocation::Config(match command {
        LocalConfigCommand::Hooks(command) => {
            return Ok(Invocation::Hooks(command));
        }
        LocalConfigCommand::Get { key } => crate::config_engine::ConfigRequest::Get { key },
        LocalConfigCommand::Set { key, value } => {
            crate::config_engine::ConfigRequest::Set { key, value }
        }
        LocalConfigCommand::Edit => crate::config_engine::ConfigRequest::Edit,
        LocalConfigCommand::Schema => crate::config_engine::ConfigRequest::Schema,
        LocalConfigCommand::Explain { path, cwd, json } => {
            crate::config_engine::ConfigRequest::Explain {
                cwd: cwd.map_or_else(std::env::current_dir, Ok)?,
                path,
                json,
            }
        }
        LocalConfigCommand::History { file } => {
            crate::config_engine::ConfigRequest::History { file }
        }
    }))
}

fn cli_command() -> clap::Command {
    with_alpha_subcommand_order(Cli::command())
}

fn with_alpha_subcommand_order(mut command: clap::Command) -> clap::Command {
    let mut names: Vec<String> = command
        .get_subcommands()
        .filter(|subcommand| !subcommand.is_hide_set())
        .map(|subcommand| subcommand.get_name().to_string())
        .collect();
    names.sort_by_key(|name| name.to_ascii_lowercase());
    for (index, name) in names.iter().enumerate() {
        command = command.mut_subcommand(name, |subcommand| {
            with_alpha_subcommand_order(subcommand).display_order(index)
        });
    }
    command
}

pub(crate) fn parse_from<I, T>(args: I) -> Result<Invocation>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();

    if args.len() == 1 {
        cli_command().print_help()?;
        println!();
        return Ok(Invocation::Exit(0));
    }

    if matches!(
        args.get(1).map(|arg| arg.to_string_lossy()),
        Some(command) if command == "roster" || command == "who"
    ) {
        bail!("`tm roster` has been removed; use `tm list`");
    }

    // Internal claude hook-bridge shim. `tm _harness-hook <id>` is
    // registered as a claude hook command; it forwards the stdin hook
    // payload to the session's hook socket. Detected before clap so the
    // leading underscore can't collide with a user-facing subcommand.
    if args.len() >= 3 && args[1].to_string_lossy() == "_harness-hook" {
        let session_id = args[2].to_string_lossy().to_string();
        return Ok(Invocation::HarnessHook { session_id });
    }

    // Internal muse mail-bridge shim. `tm _muse-mail-hook <id>` is
    // registered as a muse UserPromptSubmit hook command; it forwards the
    // stdin hook payload to the session's mail socket. Detected before
    // clap so the leading underscore can't collide with a user-facing
    // subcommand.
    if args.len() >= 3 && args[1].to_string_lossy() == "_muse-mail-hook" {
        let session_id = args[2].to_string_lossy().to_string();
        return Ok(Invocation::MuseMailHook { session_id });
    }

    // Internal agy hook. `tm _agy-hook` is registered as an agy
    // `PreInvocation` hook command; it routes by the payload's conversation
    // id, so it takes no session argument. Detected before clap so the
    // leading underscore can't collide with a user-facing subcommand.
    if args.len() == 2 && args[1].to_string_lossy() == "_agy-hook" {
        return Ok(Invocation::AgyHook);
    }

    if (4..=5).contains(&args.len()) && args[1].to_string_lossy() == "_automation-probe" {
        return Ok(Invocation::AutomationProbe {
            bundle_id: args[2].to_string_lossy().to_string(),
            ask: args[3].to_string_lossy().parse::<bool>()?,
            action: args.get(4).map(|arg| arg.to_string_lossy().into_owned()),
        });
    }
    if args.len() == 3 && args[1].to_string_lossy() == "_session-job-probe" {
        return Ok(Invocation::SessionJobProbe {
            session_id: args[2].to_string_lossy().to_string(),
        });
    }
    if args.len() == 2 && args[1].to_string_lossy() == "_launch-executor" {
        return Ok(Invocation::LaunchExecutor);
    }

    // internal shell-startup ownership check. a terminal application can
    // inherit a session actor and copy it into unrelated later tabs. the
    // generated startup snippet checks process ancestry before trusting it.
    if args.len() == 2 && args[1].to_string_lossy() == "_shell-env-check" {
        return Ok(Invocation::ShellEnvCheck);
    }

    if args.len() == 3 && args[1].to_string_lossy() == "_git-ssh-command" {
        return Ok(Invocation::GitSshCommand {
            profile: args[2].to_string_lossy().to_string(),
        });
    }

    if matches!(args.len(), 4 | 5) && args[1].to_string_lossy() == "_ssh-owner" {
        let watch = args.len() == 5;
        if watch && args[4] != "--watch" {
            bail!("invalid ssh ownership mode");
        }
        return Ok(Invocation::SshOwner {
            shell: args[2].to_string_lossy().parse()?,
            transport: args[3].to_string_lossy().parse()?,
            watch,
        });
    }

    if args.get(1).is_some_and(|arg| arg == "_commit-owner") {
        let with_model = args.len() == 3 && args[2] == "--with-model";
        if args.len() == 2 || with_model {
            return Ok(Invocation::CommitOwner { with_model });
        }
    }

    if args.len() >= 3 && args[1].to_string_lossy() == "_clear-dirty-owner" {
        let mut paths = Vec::new();
        let mut session = None;
        let mut iter = args[2..].iter().peekable();
        while let Some(arg) = iter.next() {
            let s = arg.to_string_lossy();
            if s == "--session" {
                if let Some(val) = iter.next() {
                    session = Some(val.to_string_lossy().to_string());
                }
            } else if let Some(val) = s.strip_prefix("--session=") {
                session = Some(val.to_string());
            } else {
                paths.push(s.to_string());
            }
        }
        return Ok(Invocation::ClearDirtyOwner { paths, session });
    }

    // Undocumented internal debug tools. `tm --_debug=canary [args]` is
    // the coordination-substrate proof; keep it off the public command list.
    if let Some((tool, rest)) = debug_tool_from_args(&args)? {
        return match tool.as_str() {
            "canary" => parse_debug_canary(rest),
            other => bail!("unknown debug tool `{other}`"),
        };
    }

    // Internal policy verdict probe. `tm _policy-check --event E
    // [--tool T] [--cwd D]` evaluates the effective policy against the tool
    // command read from stdin; `--codex-hook`, `--muse-hook` and `--grok-hook`
    // read those harnesses' native hook payloads instead. Detected before clap
    // (leading underscore).
    if args.len() >= 2 && args[1].to_string_lossy() == "_policy-check" {
        let mut privilege_shim = None;
        let mut codex_hook = false;
        let mut grok_hook = false;
        let mut env_read = false;
        let mut event = String::new();
        let mut tool = None;
        let mut cwd = None;
        let mut i = 2;
        while i < args.len() {
            match args[i].to_string_lossy().as_ref() {
                "--privilege-shim" => {
                    privilege_shim = Some(
                        args[i + 1..]
                            .iter()
                            .map(|arg| arg.to_string_lossy().to_string())
                            .collect(),
                    );
                    break;
                }
                "--codex-hook" | "--muse-hook" => codex_hook = true,
                "--grok-hook" => grok_hook = true,
                "--env-read" => env_read = true,
                "--event" => {
                    i += 1;
                    event = args
                        .get(i)
                        .map(|a| a.to_string_lossy().to_string())
                        .unwrap_or_default();
                }
                "--tool" => {
                    i += 1;
                    tool = args.get(i).map(|a| a.to_string_lossy().to_string());
                }
                "--cwd" => {
                    i += 1;
                    cwd = args.get(i).map(|a| a.to_string_lossy().to_string());
                }
                _ => {}
            }
            i += 1;
        }
        return Ok(Invocation::PolicyCheck {
            privilege_shim,
            codex_hook,
            grok_hook,
            env_read,
            event,
            tool,
            cwd,
        });
    }

    if args.len() >= 3
        && matches!(args[1].to_string_lossy().as_ref(), "run" | "r")
        && args[2].to_string_lossy() == "local"
    {
        return parse_run_local(&args[3..]);
    }

    let cli = match cli_command().try_get_matches_from(&args) {
        Ok(matches) => match Cli::from_arg_matches(&matches) {
            Ok(cli) => cli,
            Err(error) => {
                let code = if matches!(
                    error.kind(),
                    ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
                ) {
                    0
                } else {
                    2
                };
                error.print()?;
                return Ok(Invocation::Exit(code));
            }
        },
        Err(error) => {
            let code = if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                0
            } else {
                2
            };
            error.print()?;
            return Ok(Invocation::Exit(code));
        }
    };
    command_invocation(cli.command)
}

/// `tm run local` runs a command directly on this machine without daemon
/// overhead or remote-shell routing.
fn parse_run_local(rest: &[OsString]) -> Result<Invocation> {
    const USAGE: &str = "\
Run a command directly on this machine (outside remote-shell routing)

Usage: tm run local <COMMAND>...
       tm run local -- <COMMAND>...
       tm run local -c <SHELL_COMMAND> [ARGS...]";
    let Some(first) = rest.first() else {
        eprintln!("{USAGE}");
        return Ok(Invocation::Exit(2));
    };
    let first_str = first.to_string_lossy();
    if matches!(first_str.as_ref(), "-h" | "--help") {
        println!("{USAGE}");
        return Ok(Invocation::Exit(0));
    }
    if first_str == "-c" {
        let Some(script) = rest.get(1) else {
            eprintln!("{USAGE}");
            return Ok(Invocation::Exit(2));
        };
        return Ok(Invocation::RunLocal(RunLocalRequest {
            shell_command: Some(script.to_string_lossy().into_owned()),
            argv: rest[2..].to_vec(),
        }));
    }
    if first_str == "--" {
        if rest.len() < 2 {
            eprintln!("{USAGE}");
            return Ok(Invocation::Exit(2));
        }
        return Ok(Invocation::RunLocal(RunLocalRequest {
            shell_command: None,
            argv: rest[1..].to_vec(),
        }));
    }
    Ok(Invocation::RunLocal(RunLocalRequest {
        shell_command: None,
        argv: rest.to_vec(),
    }))
}

/// `tm run` and the shell forms of `tm run` (`tm run sh [machine]`) open the same
/// launcher or shell session.
fn new_invocation(
    shell: Option<String>,
    positional_machine: Option<String>,
    explicit_machine: Option<String>,
    cwd: Option<PathBuf>,
) -> Result<Invocation> {
    if positional_machine.is_some() && explicit_machine.is_some() {
        bail!("new accepts one machine target; use either the positional shorthand or --machine")
    }
    let machine = explicit_machine.or(positional_machine);
    let (shell, machine) = match shell.as_deref() {
        None => (None, machine),
        Some("sh" | "bash" | "zsh" | "fish") => (shell, machine),
        Some(shorthand) if machine.is_none() => {
            (Some("sh".to_string()), Some(shorthand.to_string()))
        }
        Some(other) => bail!(
            "unsupported shell `{other}`; use sh, bash, zsh, or fish, then an optional machine"
        ),
    };
    Ok(Invocation::New(NewRequest {
        shell,
        machine,
        cwd,
    }))
}

/// `tm run` with no selection at a terminal opens the launcher, and a leading
/// shell name makes a shell session. Anything else is an agent launch.
fn run_shell_launcher(args: &RunArgs) -> Result<Option<Invocation>> {
    use std::io::IsTerminal;
    let selects_agent = args.runner.is_some()
        || args.group.is_some()
        || args.agent.is_some()
        || !args.who.is_empty()
        || !args.command.is_empty()
        || args.prompt.is_some();
    let shell = args
        .target
        .first()
        .filter(|word| matches!(word.as_str(), "sh" | "bash" | "zsh" | "fish"));
    if selects_agent || args.target.len() > 2 {
        return Ok(None);
    }
    let launcher = match shell {
        Some(shell) => Some(shell.clone()),
        None if args.target.is_empty()
            && std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal() =>
        {
            None
        }
        None => return Ok(None),
    };
    new_invocation(
        launcher,
        args.target.get(1).cloned(),
        args.machine.clone(),
        args.cwd.clone(),
    )
    .map(Some)
}

fn session_invocation(command: SessionCommand) -> Result<Invocation> {
    match command {
        SessionCommand::Resume(args) => {
            let query = match args.query.join(" ").trim() {
                "" => "last".to_string(),
                query => query.to_string(),
            };
            Ok(Invocation::Resume(ResumeRequest {
                summary: args.summary,
                query,
                model: args.model,
                scope: args.scope,
                all_scopes: args.all,
                machine: args.machine,
                account: args.account,
                json: args.json,
            }))
        }
        SessionCommand::Respawn(args) => session_respawn_invocation(*args),
        SessionCommand::Continue(args) => Ok(Invocation::Continue(
            crate::commands::control_verbs::ContinueRequest {
                target: control_target(args.session, args.scope, args.all),
                machine: args.machine,
                text: args.text,
            },
        )),
        SessionCommand::Interrupt(args) => Ok(Invocation::Interrupt(
            crate::commands::control_verbs::InterruptRequest {
                target: control_target(args.session, args.scope, args.all),
                machine: args.machine,
            },
        )),
        SessionCommand::Pause(args) => {
            Ok(Invocation::Pause(crate::commands::pause::PauseRequest {
                session: args.session,
                op: if args.off {
                    crate::pause::PauseOp::Resume
                } else {
                    crate::pause::PauseOp::Pause
                },
                json: args.json,
            }))
        }
        SessionCommand::Wake(args) => Ok(Invocation::Wake(crate::commands::wait::WakeRequest {
            session: args.session,
            message: args.message,
            delay: args.r#in,
            wake_cold: args.wake_cold,
            json: args.json,
        })),
        SessionCommand::Answer(answer) => {
            let selection = match (
                answer.option_index,
                answer.option_label,
                answer.text.is_empty(),
            ) {
                (Some(index), None, true) => AnswerSelection::OptionIndex(index),
                (None, Some(label), true) => AnswerSelection::OptionLabel(label),
                (None, None, false) => AnswerSelection::Text(answer.text.join(" ")),
                (Some(_), Some(_), _) => {
                    bail!("answer accepts only one of text, --option-index, or --option-label")
                }
                (Some(_), None, false) | (None, Some(_), false) => {
                    bail!("answer text cannot be combined with an option selector")
                }
                (None, None, true) => bail!("answer requires text or an option selector"),
            };
            Ok(Invocation::Answer(AnswerRequest {
                session: answer.session,
                machine: answer.machine,
                selection,
                enter: !answer.no_enter,
                wake_cold: answer.wake_cold,
            }))
        }
        SessionCommand::Slash(command) => Ok(Invocation::Command(CommandRequest {
            session: command.session,
            machine: command.machine,
            text: command.text.join(" "),
            enter: !command.no_enter,
            wake_cold: command.wake_cold,
        })),
        SessionCommand::Input(args) => {
            let (session, machine, bytes) = match args.command {
                InputCommand::Key(a) => (
                    a.session,
                    a.machine,
                    crate::commands::input::parse_keys(&a.keys)?,
                ),
                InputCommand::Type(a) => (a.session, a.machine, a.text.join(" ").into_bytes()),
            };
            Ok(Invocation::Input(InputRequest {
                session,
                machine,
                bytes,
            }))
        }
        SessionCommand::Handoff(args) => Ok(Invocation::Handoff(
            crate::commands::handoff::HandoffRequest {
                from: args.from,
                to: args.to,
                message: args.message,
                lines: args.lines,
                full: args.full,
                agent: args.agent,
                passive: args.passive,
                native: args.native,
                stop_source: args.stop_source,
                wake_cold: args.wake_cold,
            },
        )),
        SessionCommand::Slug(args) => {
            validate_explicit_slug_arg("new name", &args.name)?;
            Ok(Invocation::Slug(SlugRequest {
                session: args.session,
                name: args.name,
            }))
        }
        SessionCommand::Parent(args) if args.root => Ok(Invocation::Detach(
            crate::commands::control_verbs::DetachRequest {
                session: args.session,
            },
        )),
        SessionCommand::Parent(args) => Ok(Invocation::Organize(
            crate::commands::control_verbs::OrganizeRequest {
                session: args.session,
                parent: args
                    .parent
                    .expect("clap requires parent unless --root is passed"),
                json: args.json,
            },
        )),
        SessionCommand::Shell { target } => Ok(Invocation::Shell(target)),
        SessionCommand::Inbox(args) => Ok(Invocation::Inbox(
            match args.command.unwrap_or(InboxCommand::List {
                unread: false,
                kind: None,
                thread: None,
                all: false,
                json: false,
            }) {
                InboxCommand::Throttle(args) => return throttle_invocation(args),
                InboxCommand::List {
                    unread,
                    kind,
                    thread,
                    all,
                    json,
                } => crate::commands::inbox::InboxRequest::List {
                    unread,
                    kind,
                    thread,
                    all,
                    json,
                },
                InboxCommand::Digest { unread, all, json } => {
                    crate::commands::inbox::InboxRequest::Digest { unread, all, json }
                }
                InboxCommand::Show { item_id, json } => {
                    crate::commands::inbox::InboxRequest::Show { item_id, json }
                }
                InboxCommand::Wait {
                    item_id,
                    timeout,
                    json,
                } => crate::commands::inbox::InboxRequest::Wait {
                    item_id,
                    timeout_seconds: timeout,
                    json,
                },
                InboxCommand::Read { item_id, unread } => {
                    crate::commands::inbox::InboxRequest::Read { item_id, unread }
                }
                InboxCommand::Answer {
                    item_id,
                    text,
                    option_index,
                } => crate::commands::inbox::InboxRequest::Answer {
                    item_id,
                    text: (!text.is_empty()).then(|| text.join(" ")),
                    option_index,
                },
                InboxCommand::Withdraw { item_id, reason } => {
                    crate::commands::inbox::InboxRequest::Withdraw {
                        item_id,
                        reason: reason.join(" "),
                    }
                }
                InboxCommand::Ask(ask) => {
                    return Ok(Invocation::Share(ShareRequest::Create {
                        question: Some(ask.question.join(" ")),
                        options: ask.options,
                        thread: ask.thread,
                        timeout: ask.timeout,
                        no_wait: ask.no_wait,
                        json: ask.json,
                        session: None,
                        target: None,
                        title: None,
                        message: None,
                    }));
                }
                InboxCommand::Update(update) => {
                    return Ok(Invocation::Update(crate::commands::inbox::MarkdownPost {
                        title: update.title,
                        body: update.body,
                        thread: update.thread,
                        key: update.key,
                        images: update.images,
                        severity: update.severity,
                        session_id: None,
                        auto_open: false,
                        json: update.json,
                    }));
                }
                InboxCommand::Mute { thread, unmute } => {
                    crate::commands::inbox::InboxRequest::Mute { thread, unmute }
                }
            },
        )),
    }
}

fn git_invocation(command: GitCommand) -> Result<Invocation> {
    match command {
        GitCommand::Worktree(args) => Ok(Invocation::Worktree(match args.command {
            WorktreeCommand::LandedSources { ledger, base } => {
                WorktreeRequest::LandedSources { ledger, base }
            }
            WorktreeCommand::Release {
                target,
                machine,
                json,
            } => WorktreeRequest::Release {
                target,
                machine,
                json,
            },
            WorktreeCommand::Adopt {
                target,
                machine,
                json,
            } => WorktreeRequest::Adopt {
                target,
                machine,
                json,
            },
            WorktreeCommand::Add {
                slug,
                project,
                base,
                branch,
                detach,
                no_hydrate,
                root,
                json,
            } => WorktreeRequest::Add {
                slug,
                project,
                base,
                branch,
                detach,
                no_hydrate,
                root,
                json,
            },
            WorktreeCommand::Remove {
                target,
                machine,
                json,
            } => WorktreeRequest::Remove {
                target,
                machine,
                json,
            },
            WorktreeCommand::List { project, all, json } => {
                WorktreeRequest::List { project, all, json }
            }
            WorktreeCommand::Prune {
                all,
                entry,
                apply,
                budget_secs,
                scheduled,
                drain_width,
                json,
            } => WorktreeRequest::Prune {
                all,
                entry,
                apply,
                budget_secs,
                scheduled,
                drain_width,
                json,
            },
            WorktreeCommand::PruneStep {
                request,
                response,
                execute,
            } => WorktreeRequest::PruneStep {
                request,
                response,
                execute,
            },
            WorktreeCommand::SetupStatus { path, json } => {
                WorktreeRequest::SetupStatus { path, json }
            }
            WorktreeCommand::SetupWait {
                path,
                worktree_id,
                generation,
                json,
                released,
            } => WorktreeRequest::SetupWait {
                path,
                worktree_id,
                generation,
                json,
                released,
            },
            WorktreeCommand::DependencyWrite {
                path,
                worktree_id,
                generation,
                command,
            } => WorktreeRequest::DependencyWrite {
                path,
                worktree_id,
                generation,
                command,
            },
            WorktreeCommand::Setup {
                worktree_id,
                project,
            } => WorktreeRequest::Setup {
                worktree_id,
                project,
            },
        })),
        GitCommand::Drift(args) => Ok(Invocation::Drift(DriftRequest {
            machine: args.machine,
            all_machines: args.all_machines,
            paths: args.path,
            project: args.project,
            include_clean: args.include_clean,
            refresh: args.refresh,
            path_limit: args.path_limit,
            json: args.json,
            check: args.check,
        })),
        GitCommand::Recovery(args) => {
            let request = match args.command {
                RecoveryCommand::Reconcile(a) => {
                    crate::commands::recovery::RecoveryRequest::Reconcile(
                        crate::commands::recovery::RecoveryReconcileRequest {
                            cwd: a.cwd,
                            r#ref: a.r#ref,
                            reason: a.reason,
                            json: a.json,
                            paths: a.paths,
                        },
                    )
                }
                RecoveryCommand::Preserve(a) => {
                    crate::commands::recovery::RecoveryRequest::Preserve(
                        crate::commands::recovery::RecoveryPreserveRequest {
                            cwd: a.cwd,
                            session: a.session,
                            reason: a.reason,
                            json: a.json,
                        },
                    )
                }
                RecoveryCommand::Reboot(a) => crate::commands::recovery::RecoveryRequest::Reboot {
                    list: a.list,
                    json: a.json,
                },
            };
            Ok(Invocation::Recovery(request))
        }
        GitCommand::Why(args) => match args.command {
            WhyCommand::Checkpoint(args) => checkpoint_invocation(args),
            WhyCommand::Commit(args) => Ok(Invocation::Why(WhyRequest {
                rev: args.rev,
                repo: args.repo,
                json: args.json,
            })),
            WhyCommand::Line(args) => Ok(Invocation::Explain(ExplainRequest {
                target: args.target,
                json: args.json,
            })),
            WhyCommand::Session(args) => Ok(Invocation::Origin(OriginRequest {
                session: args.session,
                recent: args.recent,
                json: args.json,
            })),
            WhyCommand::Commits(args) => Ok(Invocation::Commits(CommitsRequest {
                session: args.session,
                limit: args.limit,
                json: args.json,
            })),
        },
    }
}

fn app_invocation(command: AppCommand) -> Result<Invocation> {
    match command {
        AppCommand::Connect(args) => Ok(Invocation::Connect(ConnectRequest {
            simulator: args.simulator,
            setup: args.setup,
            bind: args.bind,
            token: args.token,
            url: args.url,
            tailnet_only: args.tailnet,
            lan_only: args.lan,
            no_qr: args.no_qr,
        })),
        AppCommand::Relay(args) => Ok(Invocation::Cloud(match args.command {
            RelayCommand::Off => crate::commands::cloud_writer::set_fleet_cloud(false)?,
            RelayCommand::On => crate::commands::cloud_writer::set_fleet_cloud(true)?,
            RelayCommand::Status { local, json } => {
                if local {
                    crate::commands::cloud_writer::status(json)?
                } else {
                    crate::commands::cloud_writer::fleet_status(json)?
                }
            }
            RelayCommand::Command { command_id, json } => {
                crate::commands::cloud_command::show(&command_id, json)?
            }
            RelayCommand::Device(device) => match device.command {
                CloudDeviceCommand::Approve { request_id } => {
                    crate::commands::cloud_device::approve(&request_id)?
                }
                CloudDeviceCommand::Deny { request_id } => {
                    crate::commands::cloud_device::deny(&request_id)?
                }
                CloudDeviceCommand::Revoke { device_id, yes } => {
                    crate::commands::cloud_device::revoke(&device_id, yes)?
                }
            },
            RelayCommand::Pair(pair) => match pair.command {
                CloudPairCommand::Open => crate::commands::cloud_device::pair_open()?,
                CloudPairCommand::Close => crate::commands::cloud_device::pair_close()?,
            },
            RelayCommand::Writer(args) => return cloud_writer_invocation(args),
            RelayCommand::Spend(spend) => match spend.command {
                CloudSpendCommand::Inspect { json } => crate::commands::cloud_spend::inspect(json)?,
                CloudSpendCommand::Set {
                    window_units,
                    day_units,
                    confirm,
                    json,
                } => crate::commands::cloud_spend::set(window_units, day_units, &confirm, json)?,
                CloudSpendCommand::Reset { confirm, json } => {
                    crate::commands::cloud_spend::reset(&confirm, json)?
                }
            },
        })),
        AppCommand::Alert(alert) => {
            let severity = alert
                .severity
                .as_deref()
                .map(crate::commands::alert::AlertSeverity::parse)
                .transpose()?;
            Ok(Invocation::Alert(AlertInvocation {
                request: crate::commands::alert::AlertRequest {
                    require_coordinator: alert.require.as_deref() == Some("accepted"),
                    title: alert.title,
                    message: alert.message,
                    // Loudness and severity are different questions ("wake me"
                    // versus "an agent should look at this"), so an explicit
                    // --strong or --subtle wins and severity only supplies a
                    // default. With neither flag and no severity this is
                    // Subtle, exactly as it was before severity existed.
                    tier: match (alert.strong, alert.subtle, severity) {
                        (true, _, _) => crate::commands::alert::AlertTier::Strong,
                        (_, true, _) => crate::commands::alert::AlertTier::Subtle,
                        (_, _, Some(severity)) => severity.default_tier(),
                        _ => crate::commands::alert::AlertTier::Subtle,
                    },
                    severity,
                    reference: alert.reference,
                    // all four are stamped in commands::alert::deliver, which
                    // resolves the session record, machine label, and owning lane
                    // at the origin
                    session_id: None,
                    session_label: None,
                    machine: None,
                    project: None,
                },
                local: !alert.no_local,
                json: alert.json,
                require_handled: alert.require.as_deref() == Some("handled"),
                agents: alert.agents,
            }))
        }
        AppCommand::Secret(args) => Ok(Invocation::Secret(
            crate::commands::secret::SecretGetRequest {
                name: args.name,
                reason: args.reason,
                timeout_seconds: args.timeout,
            },
        )),
        AppCommand::Messenger(args) => messenger_invocation(args),
        AppCommand::Open(args) => Ok(Invocation::Gui(GuiRequest { args: args.args })),
    }
}

fn session_respawn_invocation(args: RespawnArgs) -> Result<Invocation> {
    match args {
        RespawnArgs {
            session,
            abandon_request: Some(request_id),
            reason: Some(reason),
            ..
        } => Ok(Invocation::RespawnAbandon {
            session,
            request_id,
            reason,
        }),
        RespawnArgs {
            session,
            settle_request: Some(request_id),
            ..
        } => Ok(Invocation::RespawnSettle {
            session,
            request_id,
        }),
        args => Ok(Invocation::Respawn(
            crate::commands::respawn::RespawnRequest {
                launch: crate::commands::spawn::LaunchSpec {
                    who: args.who,
                    tier_authority: args.tier_authority,
                    agent: args.agent,
                    runner: args.runner,
                    group: args.group,
                    options: args
                        .effort
                        .into_iter()
                        .map(|effort| {
                            (
                                "effort".to_string(),
                                crate::config_engine::OptionValue::String(effort),
                            )
                        })
                        .collect(),
                    effort_level: args.effort_level,
                    account: args.account,
                    account_strategy: args
                        .account_strategy
                        .as_deref()
                        .map(crate::accounts::AccountRoutingStrategy::parse)
                        .transpose()?,
                    account_pool: args.account_pool,
                    permissions: args.permissions,
                    worktree: args.worktree,
                    execution_target: args.execution_target,
                    slug: args.slug,
                    task: args.task,
                    ..Default::default()
                },
                account_authority: args.account_authority,
                confirm_model_change: args.confirm_model_change,
                session: args.session,
                resume: args.resume,
                handoff: args.handoff,
                idle: args.idle,
                cwd: args.cwd,
                stop_first: args.stop_first,
                target_machine: args.machine,
                tree: args.tree,
                json: args.json,
                quiet: args.quiet,
            },
        )),
    }
}

fn summary_invocation(args: SummaryArgs) -> Result<Invocation> {
    Ok(Invocation::Summary(SummaryRequest {
        session: args.session.unwrap_or_else(|| "latest".to_string()),
        machine: args.machine,
        all_machines: args.all_machines,
        limit: args.limit,
        since: args.since,
        since_seq: args.since_seq,
        consumer: args.consumer,
        advance: args.advance,
        json: args.json,
    }))
}

fn tail_invocation(args: TailArgs) -> Result<Invocation> {
    // `--full` reroutes through the transcript pipeline: print the
    // entire transcript and exit instead of tailing the tail.
    if args.full {
        Ok(Invocation::Transcript(TranscriptRequest {
            session: args.session,
            machine: args.machine,
            strip_ansi: args.no_ansi,
        }))
    } else {
        Ok(Invocation::Tail(TailRequest {
            session: args.session,
            machine: args.machine,
            lines: args.lines,
            max_bytes: args.bytes,
            follow: args.follow,
            strip_ansi: args.no_ansi,
        }))
    }
}

fn checkpoint_invocation(args: CheckpointArgs) -> Result<Invocation> {
    let request = match args.command {
        CheckpointCommand::Create(a) => CheckpointRequest::Create {
            rev: a.rev,
            repo: a.repo,
        },
        CheckpointCommand::Inspect(a) => CheckpointRequest::Inspect {
            id: a.id,
            json: a.json,
        },
        CheckpointCommand::List(a) => CheckpointRequest::List { json: a.json },
        CheckpointCommand::Fork(a) => CheckpointRequest::Fork {
            id: a.id,
            session: a.session,
            json: a.json,
        },
    };
    Ok(Invocation::Checkpoint(request))
}

fn throttle_invocation(args: ThrottleArgs) -> Result<Invocation> {
    Ok(Invocation::Throttle(
        crate::commands::throttle::ThrottleRequest {
            session: args.session,
            interval: args.interval,
            off: args.off,
            flush: args.flush,
            json: args.json,
        },
    ))
}

fn whoami_invocation(args: WhoamiArgs) -> Result<Invocation> {
    Ok(Invocation::Whoami(crate::commands::whoami::WhoamiRequest {
        json: args.json,
    }))
}

fn usage_invocation(args: UsageArgs) -> Result<Invocation> {
    Ok(Invocation::Usage(crate::commands::usage::UsageRequest {
        since: args.since,
        top: args.top,
        by: args.by,
        json: args.json,
    }))
}

fn doctor_invocation(doctor: DoctorArgs) -> Result<Invocation> {
    Ok(Invocation::Doctor(crate::commands::doctor::DoctorRequest {
        json: doctor.json,
    }))
}

fn pin_invocation(args: PinArgs) -> Result<Invocation> {
    let action = match args.command {
        Some(PinSubcommand::Set) => crate::commands::pin::PinAction::Set,
        Some(PinSubcommand::Status { json }) => crate::commands::pin::PinAction::Status { json },
        Some(PinSubcommand::Clear) => crate::commands::pin::PinAction::Clear,
        None => crate::commands::pin::PinAction::Status { json: false },
    };
    Ok(Invocation::Pin(crate::commands::pin::PinRequest { action }))
}

fn release_update_invocation(
    channel: Option<crate::commands::release_update::Channel>,
) -> Result<Invocation> {
    Ok(Invocation::ReleaseUpdate(channel.unwrap_or_else(
        crate::commands::release_update::Channel::installed,
    )))
}

fn load_invocation(args: LoadArgs) -> Result<Invocation> {
    Ok(Invocation::Load(crate::commands::load::LoadRequest {
        json: args.json,
        local: args.local,
        memory_pressure: args.memory_pressure,
        agent_screen_recording: args.agent_screen_recording,
    }))
}

fn network_invocation(args: NetworkArgs) -> Result<Invocation> {
    Ok(Invocation::Network(match args.command {
        NetworkCommand::Invite(a) => NetworkRequest::Invite {
            label: a.label,
            coordinator_url: a.coordinator_url,
            no_qr: a.no_qr,
        },
        NetworkCommand::Join(a) => NetworkRequest::Join {
            url: a.url,
            new_key: a.new_key,
        },
        NetworkCommand::Status(a) => NetworkRequest::Status { json: a.json },
        NetworkCommand::Peers(a) => NetworkRequest::Peers { json: a.json },
        NetworkCommand::Kick(a) => NetworkRequest::Kick {
            machine_id: a.machine_id,
        },
        NetworkCommand::Update(a) => NetworkRequest::Update { target: a.target },
        NetworkCommand::RestartDaemon(a) => NetworkRequest::RestartDaemon { target: a.target },
        NetworkCommand::Leave => NetworkRequest::Leave,
    }))
}

fn artifacts_invocation(args: ArtifactsArgs) -> Result<Invocation> {
    Ok(Invocation::Artifacts(match args.command {
        ArtifactsCommand::Show(a) => ArtifactsRequest::Show {
            session: a.session,
            json: a.json,
        },
        ArtifactsCommand::Status(a) => ArtifactsRequest::Status {
            session: a.session,
            json: a.json,
        },
        ArtifactsCommand::Destinations(a) => ArtifactsRequest::Destinations { json: a.json },
        ArtifactsCommand::Sync(a) => {
            let kind = match a.kind.as_deref() {
                Some(raw) => match crate::artifacts::ArtifactKind::parse_syncable(raw) {
                    Some(kind) => Some(kind),
                    None => bail!(
                        "unknown artifact kind `{raw}`; use transformed, terminal, provider_raw, or summaries"
                    ),
                },
                None => None,
            };
            ArtifactsRequest::Sync {
                session: a.session,
                destination: a.destination,
                kind,
                dry_run: a.dry_run,
            }
        }
        ArtifactsCommand::FinalSync(a) => ArtifactsRequest::FinalSync { session: a.session },
        ArtifactsCommand::Narrow(a) => {
            let mut kinds = Vec::new();
            for raw in &a.kinds {
                let Some(kind) = crate::artifacts::ArtifactKind::parse_syncable(raw) else {
                    bail!(
                        "unknown artifact kind `{raw}`; use transformed, terminal, provider_raw, or summaries"
                    );
                };
                kinds.push(kind);
            }
            if kinds.is_empty() {
                kinds = vec![
                    crate::artifacts::ArtifactKind::Transformed,
                    crate::artifacts::ArtifactKind::Terminal,
                    crate::artifacts::ArtifactKind::ProviderRaw,
                    crate::artifacts::ArtifactKind::Summaries,
                ];
            }
            if a.reason.trim().is_empty() {
                bail!("--reason must say why sync is being narrowed");
            }
            ArtifactsRequest::Narrow {
                session: a.session,
                kinds,
                reason: a.reason,
            }
        }
        ArtifactsCommand::Backfill(a) => {
            let max_concurrency = if a.legacy_source.is_some() { 32 } else { 6 };
            if a.concurrency == 0 || a.concurrency > max_concurrency {
                bail!("artifact backfill concurrency must be between 1 and {max_concurrency}");
            }
            let mut kinds = Vec::new();
            for raw in &a.kinds {
                let Some(kind) = crate::artifacts::ArtifactKind::parse_syncable(raw) else {
                    bail!(
                        "unknown artifact kind `{raw}`; use transformed, terminal, provider_raw, or summaries"
                    );
                };
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            ArtifactsRequest::Backfill {
                destination: a.destination,
                kinds,
                concurrency: a.concurrency,
                force: a.force,
                dry_run: a.dry_run,
                scope: a.scope,
                history: a.history,
                legacy_source: a.legacy_source,
                delete_legacy: a.delete_legacy,
            }
        }
        ArtifactsCommand::IndexHistory(a) => {
            if a.concurrency == 0 || a.concurrency > 32 {
                bail!("index-history concurrency must be between 1 and 32");
            }
            ArtifactsRequest::IndexHistory {
                concurrency: a.concurrency,
                rebuild: a.rebuild,
                dry_run: a.dry_run,
            }
        }
    }))
}

fn window_run_request(args: WindowRunArgs) -> Result<crate::commands::window::WindowRequest> {
    let WindowRunArgs {
        kind,
        local,
        cores,
        narrow,
        hold_cores,
        queue_between_quiet_windows,
        no_cpu_pause,
        independent,
        service,
        wait,
        timeout,
        max,
        min_idle,
        max_gpu_busy,
        max_load_1m,
        profile,
        prepare,
        priority,
        memory_mib,
        scopes,
        boost_file,
        successor,
        command,
    } = args;
    let implicit_kind = kind.is_none();
    let kind = match kind {
        Some(kind) => kind,
        None => profile
            .as_deref()
            .map(crate::commands::window::configured_profile)
            .transpose()?
            .and_then(|profile| profile.window)
            .unwrap_or(crate::windows::WindowKind::Heavy),
    };
    Ok(crate::commands::window::WindowRequest::Run {
        kind,
        local,
        cores,
        narrow,
        no_cpu_pause,
        independent,
        service,
        wait: wait && (!implicit_kind || kind == crate::windows::WindowKind::Heavy),
        timeout,
        max,
        min_idle,
        max_gpu_busy,
        terms: crate::commands::window::GrantTerms {
            profile,
            prepare,
            priority,
            memory_mib,
            scopes,
            boost_file,
            successor,
            hold_cores,
            queue_between_quiet_windows,
            max_load_1m,
        },
        command,
    })
}

fn command_invocation(command: Command) -> Result<Invocation> {
    match command {
        Command::Session(args) => {
            let args = *args;
            match args.command {
                Some(command) => session_invocation(command),
                None => whoami_invocation(args.whoami),
            }
        }
        Command::Git { command } => git_invocation(command),
        Command::Worktree(args) => git_invocation(GitCommand::Worktree(args)),
        Command::App { command } => app_invocation(command),
        Command::InternalSession(run) => {
            let run = *run;
            let harness = match run.harness.as_deref() {
                Some(name) => match Harness::parse(name) {
                    Some(h) => Some(h),
                    None => bail!("unknown harness `{name}`"),
                },
                None => None,
            };
            if let Some(slug) = &run.slug {
                validate_explicit_slug_arg("--slug", slug)?;
            }
            let embedded_engine = run.embedded_engine;
            if embedded_engine == Some(EmbeddedEngine::Fx) && run.provider_route.is_none() {
                bail!("an embedded session requires a resolved provider route");
            }
            Ok(Invocation::Session(RunRequest {
                tier_authority: run.tier_authority,
                command: run.command,
                embedded_engine,
                provider_route: run.provider_route,
                cwd: run.cwd,
                config_cwd: run.config_cwd,
                config_revision: run.config_revision,
                harness,
                agent: run.agent,
                permissions: run.permissions,
                sidecars_off: run.no_sidecars,
                throttle_interval_ms: run
                    .throttle
                    .as_deref()
                    .map(crate::timeutil::parse_duration_ms)
                    .transpose()?,
                artifact_overrides: run.artifacts.to_overrides()?,
                adopt_session_id: run.adopt_session_id,
                session_id: run.session_id,
                parent_id: run.parent_id,
                spawner_id: run.spawner_id,
                slug: run.slug,
                startup_prompt_pending: run.startup_prompt_pending,
                finish_notice_muted: run.no_finish_notice,
                launch_token: run.launch_token,
            }))
        }
        Command::SessionChild {
            ready_socket,
            command,
        } => Ok(Invocation::SessionChild {
            ready_socket,
            command,
        }),
        Command::SpawnDelivery { id, file } => Ok(Invocation::SpawnDelivery { id, file }),
        Command::CleanupSession { id } => Ok(Invocation::CleanupSession(id)),
        Command::ResourceStop { resource } => Ok(Invocation::ResourceStop(resource)),
        Command::TaskSync(sync) => Ok(Invocation::TaskSync {
            git_dir: sync.git_dir,
            remote: sync.remote,
            global: sync.global,
            ids: sync.ids,
        }),
        Command::List(list) if list.history => {
            if list.machine.is_some() && list.scope.is_some() {
                bail!(
                    "--history reads one machine's archive or one scope, not both; drop --machine or --scope"
                );
            }
            let limit = match list.limit {
                Some(n) => n,
                None if list.since.is_some() && list.json => 0,
                None => 20,
            };
            Ok(Invocation::History(HistoryRequest {
                scope: list.scope,
                all_scopes: list.all,
                machine: list.machine,
                model: list.model,
                since: list.since,
                limit,
                json: list.json,
            }))
        }
        Command::List(list) => {
            if list.latest {
                Ok(Invocation::Latest)
            } else if list.all && list.ended {
                // every machine parses every archive it ever wrote; the relay times out first.
                bail!(
                    "tm list --all --ended reads every session archive on every machine and \
                     times out at the fleet relay before any machine answers. Pass a window \
                     instead: tm list --all --ended-since 24h (or 7d), or --machine <id> --ended \
                     for one machine's whole history."
                )
            } else {
                let children = list
                    .children
                    .map(|parent| {
                        anyhow::Ok(ChildrenRequest {
                            parent: children_parent(parent, "list")?,
                            subtree: list.subtree,
                            turns: list.turns.unwrap_or(0),
                            tools: list.tools,
                        })
                    })
                    .transpose()?;
                Ok(Invocation::List(ListRequest {
                    scope: list.scope,
                    all: list.all || children.is_some(),
                    include_exited: list.ended,
                    ended_since_ms: list
                        .ended_since
                        .as_deref()
                        .map(crate::timeutil::parse_duration_ms)
                        .transpose()?,
                    json: list.json,
                    wide: list.wide,
                    internal: list.internal,
                    machine: list.machine,
                    tags: list.tag,
                    waiting_on: list.waiting_on,
                    children,
                }))
            }
        }
        Command::Send(send) => {
            let mut words = send.words.into_iter();
            let children_recursive = send.children.as_ref().map(|_| send.subtree);
            let session = match send.children {
                Some(parent) => children_parent(parent, "send")?,
                None => words.next().context("tm send needs a target session")?,
            };
            let text: Vec<_> = words.collect();
            if send.stdin && !text.is_empty() {
                bail!("pass the message through stdin or as arguments");
            }
            if send.message.is_none() && !send.stdin && send.attach.is_empty() && text.is_empty() {
                bail!("tm send needs a message or an attachment");
            }
            let text = send.message.unwrap_or_else(|| text.join(" "));
            let source_session = send
                .service
                .map(|name| {
                    crate::service_sender::validate_name(&name)?;
                    Ok::<_, anyhow::Error>(format!("service:{name}"))
                })
                .transpose()?;
            Ok(Invocation::Send(SendRequest {
                session,
                children_recursive,
                machine: send.machine,
                text,
                enter: !send.no_enter,
                source_session,
                client_message_id: None,
                read_stdin: send.stdin,
                priority: if send.urgent {
                    crate::delivery::SendPriority::Urgent
                } else if send.priority {
                    crate::delivery::SendPriority::Priority
                } else {
                    crate::delivery::SendPriority::Regular
                },
                wake_cold: send.wake_cold,
                attachments: send.attach,
                unverified: send.unverified,
            }))
        }
        Command::ServiceToken { command } => Ok(Invocation::ServiceToken(command)),
        Command::Wait(args) => {
            if let Some(pid) = args.process_exit {
                return Ok(Invocation::Wait(
                    crate::commands::wait::WaitRequest::ProcessExit {
                        pid,
                        timeout_ms: args
                            .timeout
                            .as_deref()
                            .map(crate::timeutil::parse_duration_ms)
                            .transpose()?,
                    },
                ));
            }
            if let Some(job) = args.supervise {
                return Ok(Invocation::Wait(
                    crate::commands::wait::WaitRequest::Supervise { job },
                ));
            }
            if args.list {
                return Ok(Invocation::Wait(crate::commands::wait::WaitRequest::List {
                    json: args.json,
                    session: args.session.clone(),
                    all: args.all,
                    full: args.full,
                }));
            }
            if let Some(job) = args.cancel {
                return Ok(Invocation::Wait(
                    crate::commands::wait::WaitRequest::Cancel {
                        job,
                        json: args.json,
                    },
                ));
            }
            if let Some(job) = args.transfer {
                let Some(session) = args.session.clone() else {
                    anyhow::bail!("tm wait --transfer needs --session <successor>");
                };
                return Ok(Invocation::Wait(
                    crate::commands::wait::WaitRequest::Transfer {
                        job,
                        session,
                        json: args.json,
                    },
                ));
            }
            if let Some(session) = args.open {
                return Ok(Invocation::Wait(crate::commands::wait::WaitRequest::Open {
                    session,
                }));
            }
            if args.local && args.exec.is_none() && args.pid.is_none() {
                anyhow::bail!("--local only applies to --exec and --pid");
            }
            let reply = !args.reply.is_empty();
            let own_command =
                args.pid.is_none() && args.task.is_none() && args.board.is_none() && !reply;
            let route_execution_target = if args.exec.is_some() {
                Some(args.local)
            } else if args.pid.is_some() && !args.local {
                Some(false)
            } else {
                None
            };
            let mut timeout = args.timeout;
            let exec = if let Some(pid) = args.pid {
                Some(crate::commands::wait::process_watcher_command(pid)?)
            } else if let Some(task) = &args.task {
                Some(crate::commands::wait::task_watcher_command(task)?)
            } else if let Some(lane) = &args.board {
                Some(crate::commands::wait::board_watcher_command(
                    lane,
                    args.session.as_deref(),
                    args.done,
                    args.digest
                        .as_deref()
                        .context("--board requires --digest")?,
                    &mut timeout,
                    args.wall_timeout.as_deref(),
                )?)
            } else if args.reply.is_empty() {
                args.exec
            } else {
                Some(crate::commands::wait::reply_watcher_command(&args.reply)?)
            };
            if let Some(command) = exec {
                let label = args.label.or_else(|| {
                    if reply {
                        Some(format!("Reply from {}", args.reply.join(", ")))
                    } else if let Some(task) = args.task {
                        Some(format!("Task {task}"))
                    } else if args.board.is_some() {
                        Some("Task board update".into())
                    } else {
                        args.pid.map(|pid| format!("Process {pid}"))
                    }
                });
                return Ok(Invocation::Wait(
                    crate::commands::wait::WaitRequest::Start {
                        command,
                        pid: args.pid,
                        route_execution_target,
                        timeout,
                        wall_timeout: args.wall_timeout,
                        label,
                        session: args.session,
                        reply,
                        own_command,
                        rearm_on_reboot: args.rearm_on_reboot,
                        json: args.json,
                    },
                ));
            }
            if args.job.as_deref() == Some("cancel") {
                let Some(job) = args.target else {
                    anyhow::bail!("tm wait cancel needs a job id (e.g. tm wait cancel w-1234)");
                };
                return Ok(Invocation::Wait(
                    crate::commands::wait::WaitRequest::Cancel {
                        job,
                        json: args.json,
                    },
                ));
            }
            if let Some(extra) = args.target {
                anyhow::bail!("unexpected argument `{extra}`");
            }
            let Some(job) = args.job else {
                anyhow::bail!(
                    "tm wait needs --exec \"<command>\" or --reply <session> to start a wait, or a job id to read one"
                );
            };
            Ok(Invocation::Wait(
                crate::commands::wait::WaitRequest::Status {
                    job,
                    full: args.full,
                    json: args.json,
                },
            ))
        }
        Command::Attach(args) => Ok(Invocation::Attach(AttachRequest {
            session: args.session,
        })),
        Command::Show(args) => {
            // `tm show <launch-token>` resolves the launch: the session once
            // it exists, or the pending receipt while the target prepares.
            if let (None, Some(session)) = (&args.command, &args.session)
                && crate::launch_receipt::is_launch_token(session)
            {
                // the lookup reads only this machine's records; a silently
                // dropped --machine would report local absence as the target's.
                if let Some(machine) = &args.machine {
                    bail!(
                        "launch tokens are read from this machine's own records; run `tm run --machine {machine} --wait -- tm show launch-token {session}` to read {machine}"
                    );
                }
                return Ok(Invocation::LaunchToken(LaunchTokenRequest {
                    token: session.clone(),
                    repair: false,
                    as_record: true,
                }));
            }
            // a bare `tm show <session>` is the record projection.
            let command = match (args.command, args.session) {
                (Some(command), _) => command,
                (None, Some(session)) => ShowCommand::Record(StatusArgs {
                    session,
                    machine: args.machine,
                }),
                (None, None) => bail!(
                    "show needs a session: `tm show <session>` for the record, or one of record | context | turns | output | mail | changes | prompts"
                ),
            };
            match command {
                ShowCommand::Summary(args) => summary_invocation(args),
                ShowCommand::Tail(args) => tail_invocation(args),
                ShowCommand::LaunchToken { token, repair } => {
                    Ok(Invocation::LaunchToken(LaunchTokenRequest {
                        token,
                        repair,
                        as_record: false,
                    }))
                }
                ShowCommand::Record(a) => Ok(Invocation::Status(StatusRequest {
                    session: a.session,
                    machine: a.machine,
                })),
                ShowCommand::Context(a) => Ok(Invocation::Context(ContextRequest {
                    session: a.session,
                    machine: a.machine,
                    tail_lines: a.tail_lines,
                    since_seq: a.since_seq,
                    consumer: a.consumer,
                    advance: a.advance,
                    json: a.json,
                })),
                ShowCommand::Turns(a) => Ok(Invocation::Turns(TurnsRequest {
                    session: a.session,
                    machine: a.machine,
                    json: a.json,
                    final_output: a.final_output,
                    last: a.last,
                    since_ms: a
                        .since
                        .as_deref()
                        .map(|value| {
                            crate::timeutil::parse_since_cutoff_ms(value, crate::session::now_ms())
                        })
                        .transpose()?,
                    all: a.all,
                })),
                ShowCommand::Output(a) => Ok(Invocation::Output(OutputRequest {
                    session: a.session,
                    machine: a.machine,
                    json: a.json,
                })),
                ShowCommand::Mail(a) => Ok(Invocation::Mail(crate::commands::mail::MailRequest {
                    session: a.session,
                    all: a.all,
                    json: a.json,
                    history: a.history,
                })),
                ShowCommand::Changes(a) => Ok(Invocation::Changes(ChangesRequest {
                    session: a.session,
                    machine: a.machine,
                    json: a.json,
                    show_diff: a.show_diff,
                })),
                ShowCommand::Prompts(a) => Ok(Invocation::Prompts(PromptsRequest {
                    session: a.session.unwrap_or_else(|| "latest".to_string()),
                    machine: a.machine,
                    kind: if a.feedback {
                        PromptKind::Feedback
                    } else {
                        PromptKind::Prompts
                    },
                    substantive: a.substantive,
                    json: a.json,
                    all: a.all,
                })),
            }
        }
        Command::Search(args) => {
            let query = args.query.join(" ").trim().to_string();
            if query.is_empty() && !args.human {
                bail!("search needs a query");
            }
            Ok(Invocation::Search(SearchRequest {
                query,
                scope: args.scope,
                all_scopes: args.all,
                since: args.since,
                limit: args.limit,
                json: args.json,
                local_only: args.local,
                tracked_only: args.tracked_only,
                kinds: args.kind,
                human: args.human,
                include_self: args.include_self,
                exclude_session: None,
                per_session: args.per_session,
                machine: args.machine,
                all_machines: args.all_machines,
                tags: args.tag,
                waiting_on: args.waiting_on,
                archive: args.archive,
                session: None,
            }))
        }
        Command::Context(args) => Ok(Invocation::GlobalContext(GlobalContextRequest {
            git_lock_fd: args.git_lock_fd,
            source_commit: args.source_commit,
            source_repository: args.source_repository,
            command: match args.command {
                GlobalContextSubcommand::PreparePublication => {
                    GlobalContextCommand::PreparePublication
                }
                GlobalContextSubcommand::Status { all, json } => {
                    GlobalContextCommand::Status { all, json }
                }
                GlobalContextSubcommand::Diff { path } => GlobalContextCommand::Diff { path },
                GlobalContextSubcommand::Plan {
                    machine,
                    all,
                    json,
                    sets,
                } => GlobalContextCommand::Plan {
                    machine,
                    all,
                    json,
                    sets,
                },
                GlobalContextSubcommand::Skill(skill) => {
                    return Ok(Invocation::Skills(match skill.command {
                        SkillsCommand::List { cwd, json } => SkillsRequest::List { cwd, json },
                        SkillsCommand::Add {
                            cwd,
                            names,
                            yes,
                            dry_run,
                            overwrite_context,
                        } => SkillsRequest::Add {
                            cwd,
                            names,
                            yes,
                            dry_run,
                            overwrite_context,
                        },
                    }));
                }
                GlobalContextSubcommand::LocalConfig(command) => {
                    return local_config_invocation(command);
                }
                GlobalContextSubcommand::Check(check) => GlobalContextCommand::Check {
                    cwd: check.cwd,
                    json: check.json,
                    mode: ContextCheckMode::All,
                },
                GlobalContextSubcommand::Validate => GlobalContextCommand::Check {
                    cwd: None,
                    json: false,
                    mode: ContextCheckMode::Synced,
                },
                GlobalContextSubcommand::Import { file } => {
                    return Ok(Invocation::Config(
                        crate::config_engine::ConfigRequest::Import { file },
                    ));
                }
                GlobalContextSubcommand::Apply { sets } => GlobalContextCommand::Apply { sets },
                GlobalContextSubcommand::Adopt {
                    path,
                    machine,
                    recent,
                } => GlobalContextCommand::Adopt {
                    path,
                    machine,
                    recent,
                },
                GlobalContextSubcommand::Restore { path, from } => {
                    GlobalContextCommand::Restore { path, from }
                }
                GlobalContextSubcommand::Propose { path, message } => {
                    GlobalContextCommand::Propose { path, message }
                }
                GlobalContextSubcommand::Proposals { json } => {
                    GlobalContextCommand::Proposals { json }
                }
                GlobalContextSubcommand::Accept { id, force } => {
                    GlobalContextCommand::Accept { id, force }
                }
                GlobalContextSubcommand::Reject { id } => GlobalContextCommand::Reject { id },
                GlobalContextSubcommand::Publish { message } => {
                    GlobalContextCommand::Publish { message }
                }
                GlobalContextSubcommand::Pause { reason } => GlobalContextCommand::Pause { reason },
                GlobalContextSubcommand::Resume => GlobalContextCommand::Resume,
                GlobalContextSubcommand::Update => GlobalContextCommand::Update,
                GlobalContextSubcommand::Deploy {
                    machine,
                    all,
                    commit,
                    overwrite_target,
                    reviewed_sha256,
                } => GlobalContextCommand::Deploy {
                    machine,
                    all,
                    commit,
                    overwrite_target,
                    reviewed_sha256,
                },
                GlobalContextSubcommand::Authority { command } => match command {
                    GlobalContextAuthorityCommand::Transfer { to } => {
                        GlobalContextCommand::AuthorityTransfer { to }
                    }
                },
            },
        })),
        Command::Share(args) => {
            if args.command.is_some()
                && (args.question.is_some()
                    || !args.options.is_empty()
                    || args.thread.is_some()
                    || args.timeout != 0
                    || args.no_wait)
            {
                anyhow::bail!(
                    "question options create a share and cannot be used with a share subcommand"
                );
            }
            if args.watch {
                if args.command.is_some()
                    || args.target.is_some()
                    || args.session.is_some()
                    || args.title.is_some()
                    || args.message.is_some()
                    || args.question.is_some()
                    || !args.options.is_empty()
                    || args.thread.is_some()
                    || args.timeout != 0
                    || args.no_wait
                    || args.json
                {
                    anyhow::bail!("--watch is standalone; run `tm share --watch`");
                }
                Ok(Invocation::Share(ShareRequest::Watch))
            } else {
                Ok(Invocation::Share(match args.command {
                    Some(ShareCommand::List { limit, json }) => ShareRequest::List { limit, json },
                    Some(ShareCommand::Show { share_id, json }) => {
                        ShareRequest::Show { share_id, json }
                    }
                    Some(ShareCommand::Open { share_id }) => ShareRequest::Open { share_id },
                    Some(ShareCommand::Get { share_id }) => ShareRequest::Get { share_id },
                    None => ShareRequest::Create {
                        session: args.session,
                        target: args.target,
                        title: args.title,
                        message: args.message,
                        question: args.question,
                        options: args.options,
                        thread: args.thread,
                        timeout: args.timeout,
                        no_wait: args.no_wait,
                        json: args.json,
                    },
                }))
            }
        }
        Command::Task(args) => Ok(Invocation::Task(match args.command {
            TaskCommand::WatchRecord { id, dir, claimer } => {
                TaskRequest::WatchRecord { id, dir, claimer }
            }
            TaskCommand::Board {
                lane,
                json,
                peek,
                full,
            } => TaskRequest::Board {
                lane,
                json,
                peek,
                full,
            },
            TaskCommand::Inbox { lane, session } => TaskRequest::Inbox { lane, session },
            TaskCommand::WatchBoard {
                lane,
                reader,
                done,
                digest_ms,
            } => TaskRequest::WatchBoard {
                lane,
                reader,
                done,
                digest_ms,
            },
            TaskCommand::Slots(args) => TaskRequest::Slots(args),
            TaskCommand::ArchiveClosed => TaskRequest::ArchiveClosed,
            TaskCommand::CloudImport { global } => TaskRequest::CloudImport { global },
            TaskCommand::CloudExport { dir, keep_days } => {
                TaskRequest::CloudExport { dir, keep_days }
            }
            TaskCommand::LocalImport { snapshot, empty: _ } => {
                TaskRequest::LocalImport { snapshot }
            }
            TaskCommand::CloudWrites { paused, confirm } => {
                TaskRequest::CloudWrites { paused, confirm }
            }
            TaskCommand::Publish { id, json } => TaskRequest::Publish { id, json },
            TaskCommand::Create {
                title,
                body,
                status,
                assignees,
                labels,
                priority,
                placement,
                parent,
                blocked_by,
                global,
                json,
            } => TaskRequest::Create {
                title,
                body,
                status,
                assignees,
                labels,
                priority,
                placement,
                parent,
                blocked_by,
                global,
                json,
            },
            TaskCommand::List {
                status,
                ready,
                blocker,
                parent,
                assignee,
                labels,
                all_projects,
                all,
                global,
                limit,
                json,
                bodies,
                field_marks,
            } => TaskRequest::List {
                status,
                ready,
                blocker,
                parent,
                assignee,
                labels,
                all_projects,
                all,
                global,
                limit,
                output: match (json, bodies) {
                    (false, _) => TaskListOutput::Text,
                    (true, false) => TaskListOutput::Json,
                    (true, true) => TaskListOutput::JsonWithBodies,
                },
                field_marks,
            },
            TaskCommand::Show {
                id,
                json,
                all,
                full,
                no_notes,
            } => TaskRequest::Show {
                id,
                json,
                all,
                full,
                no_notes,
            },
            TaskCommand::Update(args) => {
                let TaskUpdateArgs {
                    ids,
                    title,
                    status,
                    owner_status,
                    placement,
                    park,
                    unpark,
                    body,
                    append,
                    note,
                    append_file,
                    priority,
                    assignees,
                    unassign,
                    labels,
                    remove_labels,
                    parent,
                    blocked_by,
                    remove_blockers,
                    claim,
                    release,
                    session,
                    json,
                } = *args;
                TaskRequest::Update {
                    ids,
                    title,
                    status,
                    owner_status,
                    placement,
                    slot_park: park.or_else(|| unpark.then(String::new)),
                    body,
                    append: match append_file {
                        Some(path) => Some(std::fs::read_to_string(&path).with_context(|| {
                            format!("read task append file {}", path.display())
                        })?),
                        None => append,
                    },
                    note,
                    priority,
                    assignees,
                    unassign,
                    labels,
                    remove_labels,
                    parent,
                    blocked_by,
                    remove_blockers,
                    claim,
                    release,
                    session,
                    json,
                }
            }
            TaskCommand::Link {
                id,
                sessions,
                commits,
                json,
            } => TaskRequest::Link {
                id,
                sessions,
                commits,
                json,
            },
            TaskCommand::Unlink { id, commits, json } => TaskRequest::Unlink { id, commits, json },
        })),
        Command::Workflow(args) => Ok(Invocation::Workflow(match args.command {
            WorkflowCommand::Schedules(args) => {
                return command_invocation(Command::ScheduledCommands(args));
            }
            WorkflowCommand::List { cwd, json } => {
                crate::commands::workflow::WorkflowRequest::List {
                    cwd: cwd.map_or_else(std::env::current_dir, Ok)?,
                    json,
                }
            }
            WorkflowCommand::Show {
                workflow,
                cwd,
                json,
            } => crate::commands::workflow::WorkflowRequest::Show {
                cwd: cwd.map_or_else(std::env::current_dir, Ok)?,
                workflow,
                json,
            },
            WorkflowCommand::Validate { cwd, json } => {
                crate::commands::workflow::WorkflowRequest::Validate {
                    cwd: cwd.map_or_else(std::env::current_dir, Ok)?,
                    json,
                }
            }
            WorkflowCommand::Stop { run, json } => {
                crate::commands::workflow::WorkflowRequest::Stop { run_id: run, json }
            }
        })),
        Command::Profile(args) => {
            let default_cwd = || std::env::current_dir();
            Ok(Invocation::Agent(match args.command {
                AgentCommand::Adopt {
                    name,
                    session,
                    json,
                } => crate::agents::AgentRequest::Adopt {
                    name,
                    session,
                    json,
                },
                AgentCommand::List { cwd, json } => crate::agents::AgentRequest::List {
                    cwd: cwd.map_or_else(default_cwd, Ok)?,
                    json,
                },
                AgentCommand::Show { name, cwd, json } => crate::agents::AgentRequest::Show {
                    cwd: cwd.map_or_else(default_cwd, Ok)?,
                    name,
                    json,
                },
                AgentCommand::Path { name, cwd, global } => crate::agents::AgentRequest::Path {
                    cwd: cwd.map_or_else(default_cwd, Ok)?,
                    name,
                    global,
                },
                AgentCommand::Edit { name, cwd, global } => crate::agents::AgentRequest::Edit {
                    cwd: cwd.map_or_else(default_cwd, Ok)?,
                    name,
                    global,
                },
                AgentCommand::Start { name, cwd } => crate::agents::AgentRequest::Start {
                    cwd: cwd.map_or_else(default_cwd, Ok)?,
                    name,
                },
                AgentCommand::Stop { name, cwd } => crate::agents::AgentRequest::Stop {
                    cwd: cwd.map_or_else(default_cwd, Ok)?,
                    name,
                },
                AgentCommand::Restart { name, cwd } => crate::agents::AgentRequest::Restart {
                    cwd: cwd.map_or_else(default_cwd, Ok)?,
                    name,
                },
                AgentCommand::Status { name, cwd, json } => crate::agents::AgentRequest::Status {
                    cwd: cwd.map_or_else(default_cwd, Ok)?,
                    name,
                    json,
                },
            }))
        }
        Command::Stop(args) => Ok(Invocation::Stop(
            crate::commands::control_verbs::StopRequest {
                reason: args.reason,
                target: control_target(args.session, args.scope, args.all),
                machine: args.machine,
                idle_headless: args.idle_headless,
                older_than: args.older_than,
                yes: args.yes,
                preserve_children: args.preserve_children,
                successor: args.successor,
                orphan_ok: args.orphan_ok,
            },
        )),
        Command::FinishNotice(args) => Ok(Invocation::FinishNotice(
            crate::commands::finish_notice::FinishNoticeRequest {
                session: args.session,
                off: args.off,
                on: args.on,
            },
        )),
        Command::CompactAt(args) => Ok(Invocation::CompactAt(
            crate::commands::compact_at::CompactAtRequest {
                session: args.session,
                tokens: args.tokens,
                json: args.json,
            },
        )),
        Command::Finish(args) => Ok(Invocation::Agent(crate::agents::AgentRequest::Finish {
            session: args.session,
            message: args.message,
            handoff: args.handoff,
            grace: args.grace,
            force: args.force,
        })),
        Command::Run(args) => {
            if let Some(invocation) = job_invocation(&args)? {
                return Ok(invocation);
            }
            if let Some(invocation) = run_shell_launcher(&args)? {
                return Ok(invocation);
            }
            let cwd_explicit = args.cwd.is_some();
            let cwd = args.cwd.unwrap_or(std::env::current_dir()?);
            let snapshot = crate::config_engine::runtime_snapshot(&cwd)
                .or_else(|_| crate::config_engine::runtime_global_snapshot())?;

            // `tm run <script> [key=value ...]` runs a script from the tree
            if let Some(name) = args.target.first()
                && args.runner.is_none()
                && args.group.is_none()
                && args.who.is_empty()
                && args.agent.is_none()
                && snapshot.resolve_workflow(name).is_some()
            {
                let set = args.target[1..]
                    .iter()
                    .map(|pair| {
                        pair.split_once('=')
                            .map(|(key, value)| (key.to_string(), value.to_string()))
                            .with_context(|| {
                                format!(
                                    "`{pair}` is not key=value; a script takes key=value arguments"
                                )
                            })
                    })
                    .collect::<Result<_>>()?;
                return Ok(Invocation::Workflow(
                    crate::commands::workflow::WorkflowRequest::Run {
                        cwd: Some(cwd),
                        workflow: name.clone(),
                        source_session: None,
                        composer_text: args.prompt,
                        set,
                        json: args.json,
                    },
                ));
            }

            if let Some(spec) = args.runner.as_deref()
                && crate::launch_shorthand::resolve_runner_spec(spec, &snapshot)
                    .is_ok_and(|parsed| parsed.runner.is_none() && parsed.group.is_some())
            {
                bail!("use --group {spec} to select a runner group");
            }
            let resolution = crate::launch_shorthand::resolve_launch_target(
                &args.target,
                args.machine.as_deref(),
                args.runner.is_some() || args.group.is_some() || !args.who.is_empty(),
                args.prompt.as_deref(),
                args.slug.as_deref(),
                &snapshot,
            )?;

            let machine = args.machine.or(resolution.machine);
            if args.here && machine.is_some() {
                bail!("run accepts either --here or a machine target, not both");
            }
            let cwd = if !cwd_explicit {
                if let Some(target) = machine.as_deref() {
                    crate::commands::spawn::resolve_project_cwd_for_machine(target, &cwd)?
                } else {
                    cwd
                }
            } else {
                cwd
            };
            let runner = args.runner.or(resolution.runner);
            let group = args.group.or(resolution.group);
            let prompt = args.prompt.or(resolution.prompt);
            if let Some(brief) = prompt.as_deref() {
                crate::tasks::check_body_size(
                    "launch brief",
                    brief,
                    "put the assignment in the task body and keep the brief short",
                )?;
            }
            let slug = args.slug.or(resolution.slug);
            // an unset shell variable in `--prompt "$brief"` starts an agent with no task.
            if prompt
                .as_deref()
                .is_some_and(|prompt| prompt.trim().is_empty())
            {
                bail!(
                    "run refuses an empty prompt; pass the brief, or omit --prompt for an interactive session"
                );
            }

            if let Some(slug) = &slug {
                validate_explicit_slug_arg("--slug", slug)?;
            }
            let mut options = parse_runner_options(args.options)?;
            for (k, v) in resolution.options {
                options.entry(k).or_insert(v);
            }
            if let Some(model) = args.model {
                if options.contains_key("model") && !options.get("model").is_some_and(|_| true) {
                    bail!("runner option `model` was provided more than once");
                }
                options.insert(
                    "model".to_string(),
                    crate::config_engine::OptionValue::String(model),
                );
            }
            let mut effort_level = None;
            if let Some(effort) = args.effort {
                let configured_levels = snapshot
                    .engine
                    .as_ref()
                    .map(|engine| engine.value.configured_effort_levels())
                    .unwrap_or_default();
                let is_general = configured_levels
                    .iter()
                    .any(|level| level.eq_ignore_ascii_case(&effort))
                    && !(effort.eq_ignore_ascii_case("max") && runner.is_some() && group.is_none());
                if is_general {
                    effort_level = Some(effort);
                } else {
                    options.insert(
                        "effort".to_string(),
                        crate::config_engine::OptionValue::String(effort),
                    );
                }
            }
            let permissions = args.permissions.or_else(|| {
                (args.who.is_empty() && args.agent.is_none() && group.is_none())
                    .then(|| "global:worker".to_string())
            });
            let wait_timeout = args
                .wait_timeout
                .as_deref()
                .map(crate::timeutil::parse_duration_ms)
                .transpose()?
                .map(std::time::Duration::from_millis);
            Ok(Invocation::Run(Box::new(
                crate::commands::spawn::SpawnRequest {
                    launch: crate::commands::spawn::LaunchSpec {
                        who: args.who,
                        selection: crate::model_selection::SelectionHints {
                            avoid: args.avoid,
                            private: args.private,
                            contributor: args.contributor,
                        },
                        compact_at: args.compact_at,
                        agent: args.agent,
                        permissions,
                        runner,
                        group,
                        options,
                        effort_level,
                        account: args.account,
                        account_strategy: args
                            .account_strategy
                            .as_deref()
                            .map(crate::accounts::AccountRoutingStrategy::parse)
                            .transpose()?,
                        account_pool: args.account_pool,
                        artifact_overrides: args.artifacts.to_overrides()?,
                        prompt_override: prompt,
                        tier_authority: args.tier_authority,
                        slug,
                        task: args.task,
                        worktree: args.worktree,
                        execution_target: args.execution_target,
                        no_hydrate: args.no_hydrate,
                        in_place: args.in_place,
                    },
                    finish_notice_muted: args.no_finish_notice,
                    spawner_id: None,
                    cwd: Some(cwd),
                    target_cwd: None,
                    cwd_implicit: false,
                    exec_explicit_cwd: false,
                    machine,
                    here: args.here,
                    parent_id: args.parent_id,
                    adopt_session_id: None,
                    kept_brief: None,
                    command: args.command,
                    inline_mode: args.inline_mode,
                    inline_capture_provider_raw: args.inline_capture_provider_raw,
                    sidecars_off: args.no_sidecars,
                    throttle_interval_ms: None,
                    lifecycle_managed: false,
                    dry_run: args.dry_run,
                    json: args.json,
                    quiet: args.quiet,
                    // a utility transport (a builder's `tm exec` relay) marks its
                    // launch hidden in the caller env, which an older tm ignores,
                    // so it stays off session lists like a `tm exec` job.
                    env: std::env::var_os(crate::session::ROSTER_HIDDEN_ENV)
                        .map(|_| {
                            std::collections::BTreeMap::from([(
                                crate::session::ROSTER_HIDDEN_ENV.to_string(),
                                "1".to_string(),
                            )])
                        })
                        .unwrap_or_default(),
                    stdin_b64: None,
                    pty_raw_output: false,
                    idle: false,
                    tier_via_named_agent: false,
                    wait: args.wait,
                    wait_timeout,
                    launch_account: None,
                    privilege_origin: None,
                    launch_token: None,
                },
            )))
        }
        Command::Source(args) => Ok(Invocation::Source(args)),
        Command::Exec(args) => {
            if let Some(timeout) = &args.timeout {
                crate::timeutil::parse_duration_ms(timeout)?;
            }
            let params = execution_params(args.params)?;
            Ok(Invocation::Exec(Box::new(
                crate::commands::execution::ExecRequest {
                    machine: args.machine.or(args.machine_positional),
                    pool: args.pool,
                    local: args.local,
                    cores: args.cores,
                    kind: args.kind,
                    params,
                    cwd: args.cwd,
                    local_command_timeout: args.timeout.clone(),
                    timeout: args.timeout,
                    permissions: args.permissions,
                    wait_stdin: args.wait_stdin,
                    command: args.command,
                },
            )))
        }
        Command::LandingCheck(args) => Ok(Invocation::LandingCheck(args)),
        Command::Account(args) => {
            use crate::commands::account::AccountRequest;
            Ok(Invocation::Account(match args.command {
                AccountCommand::Usage(args) => return usage_invocation(args),
                AccountCommand::Add {
                    provider,
                    account,
                    home,
                    config_dir,
                    make_default,
                } => AccountRequest::Add {
                    provider,
                    account,
                    home,
                    config_dir,
                    make_default,
                },
                AccountCommand::Login {
                    provider,
                    account,
                    oauth_token_stdin,
                } => AccountRequest::Login {
                    provider,
                    account,
                    oauth_token_stdin,
                },
                AccountCommand::Use { provider, account } => {
                    AccountRequest::Use { provider, account }
                }
                AccountCommand::Remove { provider, account } => {
                    AccountRequest::Remove { provider, account }
                }
                AccountCommand::Env { provider, selector } => {
                    AccountRequest::Env { provider, selector }
                }
                AccountCommand::Status {
                    provider,
                    account,
                    refresh,
                    json,
                } => AccountRequest::Status {
                    provider,
                    account,
                    refresh,
                    json,
                },
                AccountCommand::Pause {
                    provider,
                    account,
                    all,
                    local,
                    json,
                } => AccountRequest::SetStatus {
                    provider,
                    account,
                    status: "paused".to_string(),
                    all,
                    fleet: !local,
                    json,
                },
                AccountCommand::Unpause {
                    provider,
                    account,
                    all,
                    local,
                    json,
                } => AccountRequest::SetStatus {
                    provider,
                    account,
                    status: "unknown".to_string(),
                    all,
                    fleet: !local,
                    json,
                },
                AccountCommand::LoginAudit => AccountRequest::LoginAudit,
            }))
        }
        Command::Policy(args) => Ok(Invocation::Policy(match args.action {
            PolicyAction::List { topic, active } => {
                crate::fleet_policies::Request::List { topic, active }
            }
            PolicyAction::Append {
                topic,
                text,
                temporary,
            } => crate::fleet_policies::Request::Append {
                topic,
                text,
                kind: if temporary {
                    crate::fleet_policies::Kind::Temporary
                } else {
                    crate::fleet_policies::Kind::Standing
                },
            },
            PolicyAction::Edit { id, text } => crate::fleet_policies::Request::Edit { id, text },
            PolicyAction::Remove { id } => crate::fleet_policies::Request::Remove { id },
        })),
        Command::Cloud {
            command: DeploymentCloudCommand::Writer { command },
        } => Ok(Invocation::CloudWriter(match command {
            DeploymentWriterCommand::Status { json } => {
                crate::commands::cloud_writer::status(json)?
            }
            DeploymentWriterCommand::Reconcile { rollback } => {
                if rollback {
                    crate::supervisor::clear_failure(&crate::paths::state_dir()?, "cloud-writer")?;
                }
                crate::commands::cloud_writer::ensure_running()?;
                0
            }
        })),
        Command::Daemon(args) => {
            use crate::commands::daemon::DaemonRequest;
            Ok(Invocation::Daemon(match args.command {
                DaemonCommand::Mcp { http } => return Ok(Invocation::Mcp { http }),
                DaemonCommand::Check { expected_sha } => DaemonRequest::Check { expected_sha },
                DaemonCommand::Install { port, bind, token } => {
                    DaemonRequest::Install { port, bind, token }
                }
                DaemonCommand::Restart { promote } => DaemonRequest::Restart {
                    promote: promote
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|[staged, installed]| (staged.clone(), installed.clone()))
                        .collect(),
                },
                DaemonCommand::PromotionPreflight { json } => {
                    DaemonRequest::PromotionPreflight { json }
                }
                DaemonCommand::Wait { idle_timeout } => DaemonRequest::Wait { idle_timeout },
                DaemonCommand::RestartAfterDelay { millis } => {
                    DaemonRequest::RestartAfterDelay { millis }
                }
                DaemonCommand::FinishPeerUpdate {
                    expected_sha256,
                    previous_sha256,
                    expected_git_sha,
                    millis,
                } => DaemonRequest::FinishPeerUpdate {
                    expected_sha256,
                    previous_sha256,
                    expected_git_sha,
                    millis,
                },
                DaemonCommand::Status => DaemonRequest::Status,
                DaemonCommand::Logs { follow, lines } => DaemonRequest::Logs { follow, lines },
                DaemonCommand::Uninstall => DaemonRequest::Uninstall,
                DaemonCommand::Serve(args) => {
                    return Ok(Invocation::Serve(ServeRequest {
                        bind: args.bind,
                        port: args.port,
                        token: args.token,
                        isolated: args.isolated,
                    }));
                }
                DaemonCommand::Api(args) => {
                    return Ok(Invocation::ModelApi(ModelApiRequest {
                        bind: args.bind,
                        port: args.port,
                        config_cwd: args.config_cwd,
                        idle_timeout_seconds: args.idle_timeout_seconds,
                        turn_timeout_seconds: args.turn_timeout_seconds,
                        account: args.account,
                        account_strategy: args.account_strategy,
                        account_pool: args.account_pool,
                    }));
                }
                DaemonCommand::Tunnel { command } => {
                    use crate::commands::daemon_tunnel::TunnelRequest;
                    DaemonRequest::Tunnel(match command {
                        TunnelSubcommand::Start => TunnelRequest::Start,
                        TunnelSubcommand::Stop => TunnelRequest::Stop,
                        TunnelSubcommand::Run => TunnelRequest::Run,
                        TunnelSubcommand::Carrier => TunnelRequest::Carrier,
                        TunnelSubcommand::Proxy {
                            port,
                            target,
                            capability_target,
                        } => TunnelRequest::Proxy {
                            port,
                            target,
                            capability_target,
                        },
                        TunnelSubcommand::Status { json } => TunnelRequest::Status { json },
                        TunnelSubcommand::Setup { command: s } => TunnelRequest::Setup(match s {
                            TunnelSetupCommand::Pin { pin } => {
                                super::commands::daemon_tunnel::TunnelSetup::Pin { pin }
                            }
                            TunnelSetupCommand::Cloudflare {
                                cf_type,
                                domain,
                                account,
                                tunnel_name,
                                hostname,
                                tunnel_id,
                                credentials_file,
                            } => super::commands::daemon_tunnel::TunnelSetup::Cloudflare {
                                cf_type,
                                domain,
                                account,
                                tunnel_name,
                                hostname,
                                tunnel_id,
                                credentials_file,
                            },
                            TunnelSetupCommand::AutoStart { value } => {
                                super::commands::daemon_tunnel::TunnelSetup::AutoStart { value }
                            }
                            TunnelSetupCommand::PublicUrl { url } => {
                                super::commands::daemon_tunnel::TunnelSetup::PublicUrl { url }
                            }
                            TunnelSetupCommand::Show => {
                                super::commands::daemon_tunnel::TunnelSetup::Show
                            }
                        }),
                        TunnelSubcommand::Logs { follow, lines } => {
                            TunnelRequest::Logs { follow, lines }
                        }
                    })
                }
            }))
        }
        Command::Setup(args) => match args.command {
            Some(SetupCommand::Pin(args)) => pin_invocation(args),
            Some(SetupCommand::Permissions(args)) => Ok(Invocation::Permissions {
                grant: matches!(args.command, PermissionsCommand::Grant),
            }),
            Some(SetupCommand::Check(args)) => doctor_invocation(args),
            Some(SetupCommand::Update { channel }) => release_update_invocation(channel),
            None => Ok(Invocation::Setup { yes: args.yes }),
            Some(SetupCommand::Shell(args)) => Ok(Invocation::SetupShell(SetupShellRequest {
                shell: Some(args.shell),
                bin_dir: args.bin_dir,
                wrap: Some(args.wrap),
                daemon: Some(args.daemon),
                yes: args.yes,
                dry_run: args.dry_run,
            })),
            Some(SetupCommand::Git(args)) => Ok(Invocation::SetupGit(SetupGitRequest {
                repo: args.repo,
                remote: args.remote,
                uninstall: args.uninstall,
                force: args.force,
                yes: args.yes,
                dry_run: args.dry_run,
            })),
            Some(SetupCommand::Messenger(args)) => messenger_setup_invocation(args),
            Some(SetupCommand::Retention(args)) => Ok(Invocation::Retention(match args.command {
                RetentionCommand::Status { json } => {
                    crate::commands::retention::RetentionRequest::Status { json }
                }
                RetentionCommand::Plan { json } => {
                    crate::commands::retention::RetentionRequest::Plan { json }
                }
                RetentionCommand::Apply { plan_id, json } => {
                    crate::commands::retention::RetentionRequest::Apply { plan_id, json }
                }
            })),
        },
        Command::Window(args) => Ok(Invocation::Window(match args.command {
            WindowCommand::Enroll { pids } => {
                crate::commands::window::WindowRequest::Enroll { pids }
            }
            WindowCommand::Release => crate::commands::window::WindowRequest::Release,
            WindowCommand::Transferred { root_pid } => {
                crate::commands::window::WindowRequest::Transferred { root_pid }
            }
            WindowCommand::Ancestor { json } => {
                crate::commands::window::WindowRequest::Ancestor { json }
            }
            WindowCommand::Run(args) => window_run_request(*args)?,
            WindowCommand::Place(args) => window_place_request(args)?,
            WindowCommand::Status(args) => crate::commands::window::WindowRequest::Status {
                all: args.all,
                json: args.json,
            },
        })),
        Command::Machine(args) => Ok(Invocation::Machine(match args.command {
            MachineCommand::Network(args) => return network_invocation(args),
            MachineCommand::Artifacts(args) => {
                return artifacts_invocation(args);
            }
            MachineCommand::Load(args) => return load_invocation(args),
            MachineCommand::Disk { command } => {
                return Ok(Invocation::Disk(command));
            }
            MachineCommand::Place(args) => {
                return Ok(Invocation::Window(window_place_request(args)?));
            }
            MachineCommand::Windows(args) => {
                return Ok(Invocation::Window(
                    crate::commands::window::WindowRequest::Status {
                        all: args.all,
                        json: args.json,
                    },
                ));
            }
            MachineCommand::Grant { command } => {
                return Ok(Invocation::Window(match command {
                    MachineGrantCommand::Show { json } => {
                        crate::commands::window::WindowRequest::Ancestor { json }
                    }
                    MachineGrantCommand::Transferred { root_pid } => {
                        crate::commands::window::WindowRequest::Transferred { root_pid }
                    }
                    MachineGrantCommand::Release => crate::commands::window::WindowRequest::Release,
                    MachineGrantCommand::Enroll { pids } => {
                        crate::commands::window::WindowRequest::Enroll { pids }
                    }
                }));
            }
            MachineCommand::Show(show) => MachineRequest::Show { json: show.json },
            MachineCommand::List(list) => MachineRequest::List {
                json: list.json,
                launch_state: list.launch_state,
            },
            MachineCommand::Status { json } => MachineRequest::Status { json },
            MachineCommand::Policy(policy) => MachineRequest::Policy {
                machine: policy.machine,
                all: policy.all,
                json: policy.json,
            },
            MachineCommand::Set(set) => match (set.label, set.session_prefix) {
                (Some(label), None) => MachineRequest::SetLabel { label },
                (None, Some(prefix)) => MachineRequest::SetSessionPrefix { prefix },
                _ => unreachable!("clap requires exactly one machine setting"),
            },
            MachineCommand::Run(run) => MachineRequest::Run {
                script: run.script,
                machine: run.machine,
                all: run.all,
                args: run.args,
            },
        })),
        Command::ScheduledCommands(args) => Ok(Invocation::ScheduledCommands(match args.command {
            ScheduledCommandsCommand::List(list) => {
                ScheduledCommandsRequest::List { json: list.json }
            }
            ScheduledCommandsCommand::Run(run) => ScheduledCommandsRequest::Run { id: run.id },
        })),
        Command::DiskRefresh {
            force,
            continuation,
        } => Ok(Invocation::DiskRefresh {
            force,
            continuation,
        }),
        Command::Classify(args) => Ok(Invocation::Classify(args)),
    }
}

/// Map `interrupt`/`continue` targeting flags to a `Target`. An explicit
/// session id is most specific and wins; then `--all`; otherwise the scope
/// (an explicit `--scope`, or the cwd scope when both are absent).
fn control_target(
    session: Option<String>,
    scope: Option<String>,
    all: bool,
) -> crate::commands::control_verbs::Target {
    use crate::commands::control_verbs::Target;
    if let Some(s) = session {
        Target::Session(s)
    } else if all {
        Target::All
    } else {
        Target::Scope(scope)
    }
}

fn parse_artifact_sync_mode(raw: Option<&str>) -> Result<Option<ArtifactSyncMode>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mode = match raw.trim().to_ascii_lowercase().as_str() {
        "off" => ArtifactSyncMode::Off,
        "final" => ArtifactSyncMode::Final,
        "debounced" => ArtifactSyncMode::Debounced,
        other => bail!("unknown artifact sync mode `{other}`; use off, final, or debounced"),
    };
    Ok(Some(mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Invocation {
        let mut _guard = crate::test_env::EnvGuard::new();
        let _temp = if std::env::var_os("TM_HOME").is_none() {
            let dir = tempfile::tempdir().expect("temp TM_HOME");
            _guard.set_var("TM_HOME", dir.path());
            Some(dir)
        } else {
            None
        };
        parse_from(args).expect("parse should succeed")
    }

    #[test]
    fn task_append_file_preserves_text_and_refuses_ambiguous_or_unreadable_input() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("paragraph with spaces.md");
        let text = "  quoted ' café\nsecond line\n";
        std::fs::write(&path, text).unwrap();
        assert!(
            matches!(parse_from(&["tm", "task", "update", "t-1", "--append-file", path.to_str().unwrap()]).unwrap(),
            Invocation::Task(TaskRequest::Update { append: Some(value), .. }) if value == text)
        );
        for flag in ["--body", "--append"] {
            assert!(matches!(
                parse_from(&[
                    "tm",
                    "task",
                    "update",
                    "t-1",
                    "--append-file",
                    path.to_str().unwrap(),
                    flag,
                    "other"
                ])
                .unwrap(),
                Invocation::Exit(2)
            ));
        }
        std::fs::remove_file(&path).unwrap();
        let error = parse_from(&[
            "tm",
            "task",
            "update",
            "t-1",
            "--append-file",
            path.to_str().unwrap(),
        ])
        .err()
        .expect("an unreadable append file must fail before mutation");
        assert!(format!("{error:#}").contains("read task append file"));
    }

    #[test]
    fn tunnel_provisioning_refuses_api_tokens_in_process_arguments() {
        assert!(matches!(
            parse_from([
                "tm",
                "daemon",
                "tunnel",
                "setup",
                "cloudflare",
                "--api-token",
                "secret",
                "--domain",
                "example.com",
            ]),
            Ok(Invocation::Exit(2))
        ));
    }

    #[test]
    fn launch_arguments_refuse_ambiguous_identity_or_admission() {
        {
            for command in ["run", "_session"] {
                let base = ["tm", command, "--permissions", "global:test"];
                for parent in ["", " ", "\t", "\n"] {
                    let mut args = base.to_vec();
                    args.extend(["--parent-id", parent, "--", "/bin/true"]);
                    let error = Cli::try_parse_from(args)
                        .err()
                        .expect("a blank explicit parent must refuse before launch");
                    assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
                    assert!(error.to_string().contains("--parent-id"), "{error}");
                }
                let mut args = base.to_vec();
                args.extend(["--", "/bin/true"]);
                Cli::try_parse_from(args).expect("omitting the parent stays valid");
                let mut args = base.to_vec();
                args.extend(["--parent-id", "parent-worker", "--", "/bin/true"]);
                Cli::try_parse_from(args).expect("a nonblank parent stays valid");
            }
        }

        {
            for name in ["latest", "ab-session"] {
                assert!(parse_from(["tm", "session", "rename", "latest", name]).is_err());
                assert!(
                    parse_from([
                        "tm",
                        "run",
                        "--permissions",
                        "global:test",
                        "--slug",
                        name,
                        "--inline-mode",
                        "control",
                        "--inline-capture-provider-raw",
                        "true",
                        "--",
                        "codex",
                    ])
                    .is_err()
                );
            }
        }

        // Preserving children means reparenting a named session's sub-agents, so
        // there is no coherent meaning for a fleet-wide or bulk target: `--all`
        // would stop the very sessions it just rooted.
        {
            // a clap constraint failure is reported as a non-zero `Exit`, not an
            // `Err` — `parse_from` prints the usage error itself and only returns
            // `Err` for a parse arm's own `bail!`.
            for args in [
                vec!["tm", "stop", "--all", "--preserve-children"],
                vec![
                    "tm",
                    "stop",
                    "--scope",
                    "team-machine",
                    "--preserve-children",
                ],
                vec!["tm", "stop", "--idle-headless", "--preserve-children"],
                vec!["tm", "stop", "--preserve-children"],
            ] {
                assert!(
                    matches!(parse_from(args.clone()), Ok(Invocation::Exit(code)) if code != 0),
                    "{args:?} must be rejected"
                );
            }
        }

        {
            assert!(matches!(
                parse_args(&[
                    "tm",
                    "run",
                    "--window",
                    "heavy",
                    "--param",
                    "no_cpu_pause=true",
                    "--",
                    "true"
                ]),
                Invocation::Exit(2)
            ));
            let request = parse_args(&[
                "tm",
                "run",
                "--window",
                "heavy",
                "--here",
                "--param",
                "no_cpu_pause=true",
                "--",
                "true",
            ]);
            assert!(matches!(
                request,
                Invocation::Window(crate::commands::window::WindowRequest::Run {
                    no_cpu_pause: true,
                    local: true,
                    ..
                })
            ));
            let request = parse_args(&["tm", "run", "--window", "heavy", "--here", "--", "true"]);
            assert!(matches!(
                request,
                Invocation::Window(crate::commands::window::WindowRequest::Run {
                    no_cpu_pause: false,
                    ..
                })
            ));
        }
    }
}
