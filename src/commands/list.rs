use super::truncate;
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::authorization;
use crate::chunks::SummaryPreview;
use crate::cli::ListRequest;
use crate::config_engine::OptionValue;
use crate::scope;
use crate::session::{self, ScopeFilter, SessionRecord};

const RECENTLY_CLOSED_WINDOW_MS: u64 = 30 * 60 * 1_000;
const RECENTLY_CLOSED_LIMIT: usize = 5_000;

/// How far back closed sessions are listed: `--ended-since` when given, else
/// the default recently-closed window.
fn closed_window_ms(request: &ListRequest) -> u64 {
    request.ended_since_ms.unwrap_or(RECENTLY_CLOSED_WINDOW_MS)
}

#[derive(Clone, Serialize)]
struct ListEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    tier_authority: Option<String>,
    id: String,
    is_current_session: bool,
    kind: String,
    agent: Option<String>,
    permissions: Option<String>,
    /// The session that spawned this one, if any — exposes the spawn tree so a
    /// manager/GUI can see (and `tm stop` can cascade) parent→child.
    parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow: Option<session::SessionWorkflow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow_session_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow_active_count: Option<usize>,
    pid: u32,
    state: String,
    headless: bool,
    awaiting_answer: bool,
    pending_question: Option<session::PendingQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_limit_wedge: Option<session::ProviderLimitWedge>,
    /// When the current unanswered question opened (ms). A watcher uses
    /// `now - awaiting_since_ms` to tell a stuck worker from a live dialogue.
    awaiting_since_ms: Option<u64>,
    /// Whether the owning socket is reachable now. `None` is unknown, not
    /// dead: a stale or incomplete cloud-writer projection must never
    /// serialize as `live: false` (which owner checks read as session death).
    /// `Some(true)` needs fresh or socket evidence; `Some(false)` needs an
    /// authoritative exit or a fresh lease confirming death.
    live: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    liveness: Option<crate::fleet::Liveness>,
    age_ms: u64,
    /// Milliseconds since the session last changed state or produced activity.
    active_ms: u64,
    started_at_ms: u64,
    last_state_change_ms: u64,
    exited_at_ms: Option<u64>,
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lifecycle_cause: Option<String>,
    scope: String,
    cwd: String,
    harness: String,
    /// The harness's own session id mapped to this Team Machine session
    /// (claude UUID, codex `threadId`, opencode `sessionID`), when known.
    harness_session_id: Option<String>,
    /// The model serving this session, when it can be determined.
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_ref: Option<String>,
    /// safe host label for a custom provider redirect. provider credentials
    /// and URL paths are intentionally never projected into list output.
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_backend: Option<String>,
    /// True backend provider resolved from the session's runner metadata
    /// (launch receipt, then runner presentation), not from harness branding.
    /// A Muse session launched through the `claude` harness reports `meta`
    /// here while `harness` stays `claude`.
    backend_provider: String,
    /// True backend model resolved from the session's runner metadata. This
    /// matches `model` whenever the runtime model has resolved, and falls
    /// back to the launch receipt's frozen runner option before that.
    #[serde(skip_serializing_if = "Option::is_none")]
    backend_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tokens_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_limit: Option<u64>,
    command: Vec<String>,
    /// the remote shell this session's commands run on, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_target: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    runner_options: BTreeMap<String, OptionValue>,
    machine_id: Option<String>,
    /// Human machine label ("primary-64") resolved from `machine_id` against the
    /// fleet machine list, so `--json` consumers do not have to join by hand.
    /// Only a fleet listing has that list, so a local `tm list --json` omits it.
    #[serde(skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
    #[serde(skip)]
    project_id: Option<String>,
    #[serde(skip)]
    project_name: Option<String>,
    wrapper_protocol_version: Option<u32>,
    wrapper_protocol_status: String,
    /// Build that owns this session's wrapper. `None` means the record predates
    /// build stamping.
    build_sha_short: Option<String>,
    build_dirty: bool,
    /// Stable human-friendly title derived from the session's prompts.
    title: Option<String>,
    /// compact stable handle for dense rows. falls back to the latest summary
    /// slug only for records that predate stable identity derivation.
    slug: Option<String>,
    summary_headline: Option<String>,
    latest_summary: Option<SummaryPreview>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pty_history_truncated: bool,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pty_retained_start_offset: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pty_history_reaped: Option<crate::retention::PtyReapedMarker>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct DaemonMachine {
    pub(crate) machine_id: String,
    pub(crate) label: String,
    pub(crate) online: bool,
    #[serde(default)]
    pub(crate) restarting: bool,
    #[serde(default)]
    pub(crate) last_seen_ms: u64,
    pub(crate) role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) projection_state: Option<crate::fleet::ProjectionState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) load: Option<RoutedLoad>,
}

/// The slice of a machine's load sample that carries its transports and window counts.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct RoutedLoad {
    #[serde(default)]
    pub(crate) routes: Option<crate::machine::RouteReport>,
    #[serde(default)]
    pub(crate) windows: Option<crate::machine::WindowSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agent_screen_recording: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sampled_at_ms: Option<u64>,
}

impl DaemonMachine {
    /// Why a connected machine is only partly reachable, when its report says so.
    pub(crate) fn degraded(&self) -> Option<&'static str> {
        if !self.online {
            return None;
        }
        self.load.as_ref()?.routes.as_ref()?.degraded()
    }

    pub(crate) fn status_label(&self) -> &'static str {
        if self.restarting {
            return "restarting";
        }
        if self.degraded().is_some() {
            return "degraded";
        }
        if self.role == "self" {
            return "online";
        }
        match self.projection_state {
            Some(crate::fleet::ProjectionState::Complete) => "fresh",
            Some(crate::fleet::ProjectionState::Stale) => "stale",
            Some(crate::fleet::ProjectionState::Missing) => "missing",
            None if self.online => "online",
            None => "unreachable",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct ListMachineStatus {
    machine_id: String,
    label: String,
    status: String,
    role: String,
    session_count: Option<usize>,
    /// The count is everything this view could see, not everything the machine
    /// has. Set for a peer counted out of a coordinator's bounded live session
    /// mirror, where the true count is at least this and possibly much larger.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    count_is_lower_bound: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
struct FleetListResponse {
    complete: bool,
    fleet: Value,
    machines: Vec<ListMachineStatus>,
    sessions: Vec<ListEntry>,
}

#[derive(Deserialize)]
struct CompleteMachineSessions {
    sessions: Vec<Value>,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

pub fn run(request: ListRequest) -> Result<i32> {
    run_with_children(request, children::print)
}

pub(crate) fn live_worker_children(parent: String, subtree: bool) -> Result<(Vec<String>, bool)> {
    let mut targets = (Vec::new(), false);
    run_with_children(
        ListRequest {
            all: true,
            children: Some(crate::cli::ChildrenRequest {
                parent,
                subtree,
                turns: 0,
                tools: false,
            }),
            ..ListRequest::default()
        },
        |entries, request, complete, _| {
            targets = (children::live_worker_ids(entries, request), complete);
            Ok(())
        },
    )?;
    Ok(targets)
}

fn run_with_children(
    request: ListRequest,
    children_output: impl FnOnce(&[ListEntry], &crate::cli::ChildrenRequest, bool, bool) -> Result<()>,
) -> Result<i32> {
    let now = session::now_ms();
    let actor = authorization::local_actor(now)?;
    if let Err(decision) = authorization::enforce(
        &actor,
        authorization::Action::FleetObserve,
        &authorization::Resource::Network,
        now,
    ) {
        if actor.kind == authorization::ActorKind::LocalCli
            && actor.grants.is_empty()
            && super::setup::needs_setup().unwrap_or(false)
        {
            bail!("Run `tm setup` before listing sessions on this machine.");
        }
        bail!(
            "actor `{}` cannot list fleet metadata: {}",
            actor.id,
            decision.reason
        );
    }
    // A participant resolves machine names from the signed projection. Its
    // local peer registry only contains the coordinator, so resolving first
    // would reject every other fleet machine before the projection sees it.
    //
    // The projection is also the only complete fleet-wide view, so a
    // coordinator reads it too. A coordinator's own peer session mirrors carry
    // live sessions only and stay deliberately small, so counting them
    // reported `online 0` for a peer running five sessions, with no hint the
    // view was partial, while every participant read the full projection. A
    // `--machine` listing on a coordinator still goes to that machine's
    // authoritative store, which holds more than the projection window.
    let participant = crate::federation::Network::load()?.is_some();
    let fleet_wide = request.all && request.machine.is_none();
    if crate::cloud_outbox::reads_fleet_projection()
        && (fleet_wide || (participant && request.machine.is_some()))
    {
        run_cloud_fleet_list(&request, request.machine.as_deref(), children_output)?;
        return Ok(0);
    }
    let machine = request
        .machine
        .as_deref()
        .map(resolve_machine_filter)
        .transpose()?;
    if request.all || request.machine.is_some() {
        run_daemon_list(&request, machine.as_ref(), children_output)?;
        return Ok(0);
    }

    let cwd = std::env::current_dir().ok();
    let project_root = cwd.as_deref().map(scope::project_root);
    let default_scope = cwd.as_deref().map(scope::project_name);
    let explicit_scope = request.scope.as_deref();
    // outside any git project the derived "project" is the bare directory
    // name (the home directory name from $HOME) and matches nothing, so an
    // unscoped `tm ls` there shows the whole machine instead of an empty
    // pseudo-project.
    let machine_wide =
        explicit_scope.is_none() && !cwd.as_deref().is_some_and(scope::in_git_project);
    let scope_filter = if machine_wide {
        None
    } else {
        request.scope.clone().or_else(|| default_scope.clone())
    };
    let mut all_records = list_records_for_display(
        explicit_scope,
        explicit_scope.is_none(),
        request.include_exited,
        closed_window_ms(&request),
        now,
    )?;
    let mut records = if explicit_scope.is_some() || machine_wide {
        all_records.clone()
    } else {
        all_records
            .iter()
            .filter(|record| {
                local_record_selected(
                    record,
                    explicit_scope,
                    machine_wide,
                    project_root.as_ref(),
                    default_scope.as_deref().unwrap_or(""),
                )
            })
            .cloned()
            .collect()
    };
    let self_id = authorization::current_session();
    records.retain(|record| display_record(record, &request));
    let scope_notice = if request.json {
        None
    } else if machine_wide {
        let machine = crate::machine::Machine::load_or_init()
            .map(|machine| machine.current_label())
            .unwrap_or_else(|_| "this machine".to_string());
        Some(format!(
            "showing every scope on {machine} (not inside a git project; --scope narrows, --all checks other machines)"
        ))
    } else {
        scope_filter.as_deref().map(|active_scope| {
            if explicit_scope.is_some() {
                all_records = list_records_for_display(
                    None,
                    true,
                    request.include_exited,
                    closed_window_ms(&request),
                    now,
                )
                .unwrap_or_default();
            }
            let mut hidden_scopes = std::collections::HashSet::new();
            let hidden_sessions = all_records
                .iter()
                .filter(|record| display_record(record, &request))
                .filter(|record| {
                    let selected = local_record_selected(
                        record,
                        explicit_scope,
                        machine_wide,
                        project_root.as_ref(),
                        active_scope,
                    );
                    if selected {
                        false
                    } else {
                        hidden_scopes.insert(record.scope.clone());
                        true
                    }
                })
                .count();
            let machine = crate::machine::Machine::load_or_init()
                .map(|machine| machine.current_label())
                .unwrap_or_else(|_| "this machine".to_string());
            scope_notice(
                if explicit_scope.is_some() {
                    "scope"
                } else {
                    "project"
                },
                active_scope,
                &machine,
                hidden_sessions,
                hidden_scopes.len(),
            )
        })
    };
    let mut entries: Vec<ListEntry> = records
        .iter()
        .map(|record| {
            let mut entry = list_entry(record, now, self_id.as_deref(), request.json);
            project_entry_for_actor(&actor, record, &mut entry);
            entry
        })
        .collect();
    retain_requested_window(
        &mut entries,
        request.include_exited,
        closed_window_ms(&request),
        now,
    );
    retain_preview_filter(&mut entries, &request);
    condense_workflow_entries(&mut entries, request.internal);
    sort_entries_for_list(&mut entries);

    if request.json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(0);
    }

    if let Some(notice) = scope_notice {
        println!("{notice}");
    }

    if entries.is_empty() {
        if let Some(scope) = scope_filter.as_deref() {
            println!(
                "no Team Machine sessions in {} `{scope}`",
                if explicit_scope.is_some() {
                    "scope"
                } else {
                    "project"
                }
            );
        } else {
            println!("no Team Machine sessions");
        }
        return Ok(0);
    }

    print_entries(&entries, request.wide, None, false);
    Ok(0)
}

fn list_records_for_display(
    scope: Option<&str>,
    all_scopes: bool,
    include_exited: bool,
    window_ms: u64,
    now: u64,
) -> Result<Vec<SessionRecord>> {
    let mut records = session::list_records(ScopeFilter {
        scope,
        all_scopes,
        include_exited,
    })?;
    if include_exited {
        return Ok(records);
    }

    records.extend(session::list_recent_exited_records(
        ScopeFilter {
            scope,
            all_scopes,
            include_exited: true,
        },
        RECENTLY_CLOSED_LIMIT,
        Some(now.saturating_sub(window_ms)),
    )?);

    // Finalization archives a record before removing its live snapshot. If a
    // list lands in that narrow overlap, keep the live copy and avoid rendering
    // the same session twice.
    let mut seen = std::collections::HashSet::new();
    records.retain(|record| seen.insert(record.id.clone()));
    Ok(records)
}

fn retain_requested_window(
    entries: &mut Vec<ListEntry>,
    include_exited: bool,
    window_ms: u64,
    now: u64,
) {
    if include_exited {
        return;
    }
    let cutoff = now.saturating_sub(window_ms);
    entries.retain(|entry| {
        entry.state != "exited"
            || entry
                .exited_at_ms
                .unwrap_or(entry.last_state_change_ms.max(entry.started_at_ms))
                >= cutoff
    });
}

/// Keep only entries whose summary preview satisfies the requested `--tag` /
/// `--waiting-on` filters. One predicate shared by the local, daemon, and
/// cloud paths so the three cannot disagree.
fn retain_preview_filter(entries: &mut Vec<ListEntry>, request: &ListRequest) {
    let want_tags = crate::chunks::normalize_tag_filter(&request.tags);
    let want_waiting = crate::chunks::normalize_waiting_filter(request.waiting_on.as_deref());
    if !want_tags.is_empty() || want_waiting.is_some() {
        entries.retain(|entry| {
            crate::chunks::preview_matches_filter(
                entry.latest_summary.as_ref(),
                &want_tags,
                want_waiting.as_deref(),
            )
        });
    }
}

/// authorizes against the listed record itself: reloading it by id walked
/// every scope directory for each archived session in the list.
fn project_entry_for_actor(
    actor: &authorization::Actor,
    record: &SessionRecord,
    entry: &mut ListEntry,
) {
    let resource =
        authorization::Resource::local_session_record(record, crate::machine::this_machine_id());
    if authorization::authorize(
        actor,
        authorization::Action::SessionContentRead,
        &resource,
        session::now_ms(),
    )
    .allowed
    {
        return;
    }
    entry.pending_question = None;
    entry.provider_limit_wedge = None;
    entry.cwd.clear();
    entry.harness_session_id = None;
    entry.provider_backend = None;
    entry.command.clear();
    entry.title = None;
    entry.slug = None;
    entry.summary_headline = None;
    entry.latest_summary = None;
    entry.lifecycle_cause = None;
}

/// Whether a record belongs in an unscoped local list. One predicate shared
/// by the row filter and the hidden-session count so the two cannot disagree.
fn local_record_selected(
    record: &SessionRecord,
    explicit_scope: Option<&str>,
    machine_wide: bool,
    project_root: Option<&PathBuf>,
    active_scope: &str,
) -> bool {
    if machine_wide {
        return true;
    }
    if let Some(explicit) = explicit_scope {
        return record.scope == explicit;
    }
    project_root.is_some_and(|root| {
        session::record_belongs_to_project(record, root.as_path(), active_scope)
    })
}

fn scope_notice(
    boundary: &str,
    scope: &str,
    machine: &str,
    hidden_sessions: usize,
    hidden_scopes: usize,
) -> String {
    if hidden_sessions == 0 {
        return format!(
            "showing {boundary} `{scope}`{}; no other sessions on {machine} (--all checks every scope and machine)",
            if boundary == "project" {
                " (worktrees included)"
            } else {
                ""
            }
        );
    }
    let session_word = if hidden_sessions == 1 {
        "session"
    } else {
        "sessions"
    };
    let scope_word = if hidden_scopes == 1 {
        "scope"
    } else {
        "scopes"
    };
    format!(
        "showing {boundary} `{scope}`{}; + {hidden_sessions} more {session_word} on {machine} in {hidden_scopes} other {scope_word} (--all)",
        if boundary == "project" {
            " (worktrees included)"
        } else {
            ""
        }
    )
}

/// A `--machine` filter resolved to a concrete federated machine.
struct MachineFilter {
    id: String,
    /// True when the query resolved to THIS machine, so records that predate
    /// machine stamping (`machine_id == None`, which means "this machine")
    /// still match.
    is_self: bool,
    /// Human label, used in the empty-result message.
    label: String,
}

/// Resolve a `--machine` query (machine id, label, hostname, or
/// `self`/`local`/`me`) to a concrete federated machine. Errors — listing the
/// known machines — when the query matches nothing or is ambiguous, so a typo
/// fails loudly instead of silently returning zero sessions.
fn resolve_machine_filter(query: &str) -> Result<MachineFilter> {
    let q = query.trim();
    let ql = q.to_ascii_lowercase();

    // (id, is_self, label, lowercased aliases)
    let mut candidates: Vec<(String, bool, String, Vec<String>)> = Vec::new();
    if let Ok(m) = crate::machine::Machine::load_or_init() {
        candidates.push((
            m.id().to_string(),
            true,
            m.label().to_string(),
            vec![
                m.label().to_ascii_lowercase(),
                m.hostname.to_ascii_lowercase(),
                "self".into(),
                "local".into(),
                "me".into(),
            ],
        ));
    }
    for peer in crate::federation::PeerRecord::load_all().unwrap_or_default() {
        candidates.push((
            peer.machine_id.clone(),
            false,
            peer.label.clone(),
            vec![peer.label.to_ascii_lowercase()],
        ));
    }
    if candidates.len() <= 1
        && let Ok(client) = crate::commands::federated::DaemonClient::load_fleet()
        && let Ok(machines) = known_machines(&client)
    {
        for machine in machines {
            if candidates
                .iter()
                .all(|candidate| candidate.0 != machine.machine_id)
            {
                candidates.push((
                    machine.machine_id,
                    machine.role == "self",
                    machine.label.clone(),
                    vec![machine.label.to_ascii_lowercase()],
                ));
            }
        }
    }

    let pick = |c: &(String, bool, String, Vec<String>)| MachineFilter {
        id: c.0.clone(),
        is_self: c.1,
        label: c.2.clone(),
    };
    let describe = |list: &[&(String, bool, String, Vec<String>)]| {
        list.iter()
            .map(|c| format!("{} ({})", c.2, c.0))
            .collect::<Vec<_>>()
            .join(", ")
    };

    // 1. exact machine id — the unambiguous form other commands (`send
    //    --machine`) already accept.
    if let Some(c) = candidates.iter().find(|c| c.0 == q) {
        return Ok(pick(c));
    }
    // 2. exact (case-insensitive) label / hostname / alias.
    let exact: Vec<_> = candidates
        .iter()
        .filter(|c| c.3.iter().any(|a| a == &ql))
        .collect();
    match exact.as_slice() {
        [only] => return Ok(pick(only)),
        [] => {}
        many => anyhow::bail!("`--machine {q}` is ambiguous; matches: {}", describe(many)),
    }
    // 3. unique case-insensitive substring on id or any alias.
    let fuzzy: Vec<_> = candidates
        .iter()
        .filter(|c| c.0.to_ascii_lowercase().contains(&ql) || c.3.iter().any(|a| a.contains(&ql)))
        .collect();
    match fuzzy.as_slice() {
        [only] => Ok(pick(only)),
        [] => anyhow::bail!(
            "no federated machine matches `--machine {q}`; known: {}",
            describe(&candidates.iter().collect::<Vec<_>>())
        ),
        many => anyhow::bail!("`--machine {q}` is ambiguous; matches: {}", describe(many)),
    }
}

fn machine_matches(record_machine_id: Option<&str>, filter: &MachineFilter) -> bool {
    match record_machine_id {
        Some(id) => id == filter.id,
        // a record with no machine_id predates stamping ⇒ it is a local session.
        None => filter.is_self,
    }
}

fn print_entries(
    entries: &[ListEntry],
    wide: bool,
    machines: Option<&[ListMachineStatus]>,
    group_by_project: bool,
) {
    let now = session::now_ms();
    if let Some(machines) = machines {
        if group_by_project {
            let sections = project_sections(entries)
                .into_iter()
                .filter(|(_, rows)| rows.iter().any(|entry| entry.state != "exited"));
            for (index, (project, rows)) in sections.enumerate() {
                if index > 0 {
                    println!();
                }
                print_section(&project, &rows, wide, machines, true);
            }
            print_recently_closed(entries, wide, machines, true, now);
            return;
        }
        let mut printed = std::collections::HashSet::new();
        for machine in machine_display_order(machines) {
            let rows = entries
                .iter()
                .filter(|entry| {
                    entry.machine_id.as_deref() == Some(machine.machine_id.as_str())
                        || (machine.role == "self" && entry.machine_id.is_none())
                })
                .collect::<Vec<_>>();
            if rows.is_empty() {
                continue;
            }
            printed.extend(rows.iter().map(|entry| entry.id.as_str()));
            print_section(&machine.label, &rows, wide, machines, false);
        }

        // a newer peer can surface a session before its machine metadata reaches
        // this daemon. keep those rows visible under their stable machine id.
        let mut unknown = std::collections::BTreeMap::<String, Vec<&ListEntry>>::new();
        for entry in entries {
            if !printed.contains(entry.id.as_str()) {
                unknown
                    .entry(
                        entry
                            .machine_id
                            .clone()
                            .unwrap_or_else(|| "local".to_string()),
                    )
                    .or_default()
                    .push(entry);
            }
        }
        for (label, rows) in unknown {
            print_section(&label, &rows, wide, machines, false);
        }
        print_recently_closed(entries, wide, machines, true, now);
        return;
    }

    let label = crate::machine::Machine::load_or_init()
        .map(|machine| machine.current_label())
        .unwrap_or_else(|_| "local".to_string());
    print_section(
        &label,
        &entries.iter().collect::<Vec<_>>(),
        wide,
        &[],
        false,
    );
    print_recently_closed(entries, wide, &[], false, now);
}

/// Scopes that name where the daemon runs rather than a project: the
/// login home directory's own name (whatever the account calls it) and the
/// literal `home`. Derived per call from the environment so any machine's
/// home identity is generic — no account name is compiled in.
fn is_home_scope(scope: &str) -> bool {
    if scope == "home" {
        return true;
    }
    home_scope_name().is_some_and(|home| scope == home)
}

fn home_scope_name() -> Option<String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| tm_machine::paths::login_home_dir().ok())?;
    home.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

fn project_sections(entries: &[ListEntry]) -> Vec<(String, Vec<&ListEntry>)> {
    let mut sections = std::collections::BTreeMap::<String, (String, Vec<&ListEntry>)>::new();
    let by_id = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<std::collections::HashMap<_, _>>();

    // Resolve an entry's project section by ascending parent_id links so
    // children stay grouped and visually nested under their parent's project.
    let section_label_for = |entry: &ListEntry| -> String {
        let mut current = entry;
        let mut seen = std::collections::HashSet::new();
        seen.insert(current.id.as_str());
        let mut preferred = None;

        loop {
            let label = if current.scope.starts_with("tmconv_")
                || current
                    .project_name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("tmconv_"))
            {
                "Model API".to_string()
            } else {
                current
                    .project_name
                    .as_deref()
                    .unwrap_or(&current.scope)
                    .to_string()
            };

            if !is_home_scope(&current.scope) {
                preferred = Some(label.clone());
            }

            if let Some(parent_id) = current.parent_id.as_deref()
                && let Some(parent) = by_id.get(parent_id)
                && seen.insert(parent.id.as_str())
            {
                current = parent;
                continue;
            }
            break;
        }

        preferred.unwrap_or_else(|| {
            if current.scope.starts_with("tmconv_")
                || current
                    .project_name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("tmconv_"))
            {
                "Model API".to_string()
            } else {
                current
                    .project_name
                    .as_deref()
                    .unwrap_or(&current.scope)
                    .to_string()
            }
        })
    };

    for entry in entries {
        let label = section_label_for(entry);
        sections
            .entry(label.to_ascii_lowercase())
            .or_insert_with(|| (label, Vec::new()))
            .1
            .push(entry);
    }
    sections.into_values().collect()
}

fn print_section(
    section_label: &str,
    entries: &[&ListEntry],
    wide: bool,
    machines: &[ListMachineStatus],
    show_machine: bool,
) {
    let active_entries: Vec<&ListEntry> = entries
        .iter()
        .copied()
        .filter(|e| e.state != "exited")
        .collect();
    if active_entries.is_empty() {
        return;
    }
    println!("── {} ──", one_line(section_label));
    print_rows_block(&active_entries, wide, machines, show_machine);
}

fn print_rows_block(
    entries: &[&ListEntry],
    wide: bool,
    machines: &[ListMachineStatus],
    show_machine: bool,
) {
    let rows = tree_rows(entries);
    let layout = (!wide).then(|| {
        NarrowLayout::new(
            &rows,
            terminal_width().saturating_sub(if show_machine { 17 } else { 0 }),
        )
    });
    print_header(wide, show_machine, layout.as_ref());
    print_rows(&rows, wide, machines, show_machine, layout.as_ref());
}

/// The one closed list, after every live section: agent sessions that ended in
/// the last ten minutes, newest first, at most ten. Shells are left out; an
/// older or longer tail is what `tm session resume` searches.
fn print_recently_closed(
    entries: &[ListEntry],
    wide: bool,
    machines: &[ListMachineStatus],
    show_machine: bool,
    now: u64,
) {
    let closed = recently_closed(entries, now);
    if closed.is_empty() {
        return;
    }
    println!();
    println!("── recently closed (tm session resume <id>) ──");
    print_rows_block(&closed, wide, machines, show_machine);
}

const RECENTLY_CLOSED_LIST_WINDOW_MS: u64 = 10 * 60 * 1_000;
const RECENTLY_CLOSED_LIST_LIMIT: usize = 10;

fn recently_closed(entries: &[ListEntry], now: u64) -> Vec<&ListEntry> {
    let cutoff = now.saturating_sub(RECENTLY_CLOSED_LIST_WINDOW_MS);
    let closed_at = |entry: &ListEntry| {
        entry
            .exited_at_ms
            .unwrap_or(entry.last_state_change_ms.max(entry.started_at_ms))
    };
    let mut closed = entries
        .iter()
        .filter(|entry| {
            entry.state == "exited" && entry.harness != "shell" && closed_at(entry) >= cutoff
        })
        .collect::<Vec<_>>();
    closed.sort_by_key(|entry| std::cmp::Reverse(closed_at(entry)));
    closed.truncate(RECENTLY_CLOSED_LIST_LIMIT);
    closed
}

fn print_rows(
    rows: &[TreeRow<'_>],
    wide: bool,
    machines: &[ListMachineStatus],
    show_machine: bool,
    layout: Option<&NarrowLayout>,
) {
    let now = session::now_ms();
    let color_enabled = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let color_machines = show_machine && color_enabled;
    for row in rows {
        let entry = row.entry;
        let is_exited = entry.state == "exited";
        let age = format_age(entry.age_ms);
        let active = format_age(entry.active_ms);
        let agent = agent_label(
            &entry.harness,
            entry.model.as_deref(),
            entry.provider_backend.as_deref(),
        );
        let asking = asking_age(entry, now);
        let label = if is_exited {
            entry.lifecycle_cause.as_deref().unwrap_or("origin unknown")
        } else {
            entry.summary_headline.as_deref().unwrap_or("—")
        }
        .to_string();
        let label = match (entry.tokens_used, entry.token_limit) {
            (Some(used), Some(limit)) => format!("[{used}/{limit} tokens] {label}"),
            (Some(used), None) => format!("[{used} tokens] {label}"),
            _ => label,
        };
        let label = label_with_self(&label, entry.is_current_session);
        let label = label_with_summary_tags(label, entry.latest_summary.as_ref());
        let label = label_with_pty_health(
            label,
            entry.pty_history_truncated,
            entry.pty_retained_start_offset,
            entry.pty_history_reaped.as_ref(),
        );
        let label = match entry.liveness.as_ref() {
            Some(liveness) if liveness.source == crate::fleet::LivenessSource::CloudLease => {
                let freshness = match liveness.state {
                    crate::fleet::LivenessState::Fresh => "fresh",
                    crate::fleet::LivenessState::Stale => "stale",
                    crate::fleet::LivenessState::Expired => "expired",
                    crate::fleet::LivenessState::Live | crate::fleet::LivenessState::Dead => {
                        "unknown"
                    }
                };
                let age = liveness
                    .age_ms
                    .map(format_age)
                    .map(|age| format!(" {age} ago"))
                    .unwrap_or_default();
                format!("{label}  [lease {freshness}{age}]")
            }
            _ => label,
        };
        let slug = row.slug();
        let machine = show_machine
            .then(|| machine_display(entry, machines))
            .map(|machine| {
                format!(
                    "{} ",
                    machine_label_cell(
                        &machine.id,
                        &machine.label,
                        16,
                        color_machines && !is_exited,
                    )
                )
            })
            .unwrap_or_default();
        let rendered = if wide {
            let pid_str = if is_exited || entry.pid == 0 {
                "-".to_string()
            } else {
                entry.pid.to_string()
            };
            format!(
                "{:<18} {:<18} {:<30} {:<10} {:<11} {:>7} {:<10} {:<8} {:<10} {:>6} {:>6}  {:<13}  {:<18}  {:<28}  {:<28}  {}",
                entry.id,
                // the recorded parent_id, shown even when the parent is outside
                // this listing, so an orphaned row is not mistaken for a root.
                entry.parent_id.as_deref().unwrap_or("-"),
                slug,
                entry.kind,
                binding_label(entry),
                pid_str,
                entry.state,
                asking,
                protocol_label(entry),
                active,
                age,
                wrapper_build_label(entry.build_sha_short.as_deref(), entry.build_dirty),
                agent,
                entry.scope,
                tildify(&entry.cwd),
                one_line(&label),
            )
        } else {
            let layout = layout.expect("narrow layout");
            layout.row(row, &asking, &age, &agent, &label)
        };
        let line = format!("{machine}{rendered}");
        if color_enabled && is_exited {
            println!("\x1b[90m{line}\x1b[0m");
        } else {
            println!("{line}");
        }
    }
}

struct MachineDisplay {
    id: String,
    label: String,
}

fn machine_display(entry: &ListEntry, machines: &[ListMachineStatus]) -> MachineDisplay {
    let machine = machines.iter().find(|machine| {
        entry.machine_id.as_deref() == Some(machine.machine_id.as_str())
            || (entry.machine_id.is_none() && machine.role == "self")
    });
    match machine {
        Some(machine) => MachineDisplay {
            id: machine.machine_id.clone(),
            label: machine.label.clone(),
        },
        None => {
            let id = entry
                .machine_id
                .clone()
                .unwrap_or_else(|| "local".to_string());
            MachineDisplay {
                label: id.clone(),
                id,
            }
        }
    }
}

fn stamp_machine_labels(entries: &mut [ListEntry], machines: &[ListMachineStatus]) {
    for entry in entries {
        let label = machine_display(entry, machines).label;
        entry.machine = Some(label);
    }
}

fn machine_label_cell(machine_id: &str, label: &str, width: usize, color: bool) -> String {
    let label = truncate(label, width);
    let padded = format!("{label:<width$}");
    if !color {
        return padded;
    }
    let (red, green, blue) = machine_rgb(machine_id);
    format!("\x1b[38;2;{red};{green};{blue}m{padded}\x1b[0m")
}

/// The terminal rendering of the mobile overview's `machineColor`: the same
/// stable machine-id hash and HSL values, converted to terminal RGB.
fn machine_rgb(machine_id: &str) -> (u8, u8, u8) {
    let hash = machine_id.bytes().fold(0_u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    let hue = f64::from(hash % 360);
    let saturation = 0.60;
    let lightness = 0.52;
    let chroma = (1.0 - (2.0_f64 * lightness - 1.0).abs()) * saturation;
    let x = chroma * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let (red, green, blue) = match hue as u16 {
        0..=59 => (chroma, x, 0.0),
        60..=119 => (x, chroma, 0.0),
        120..=179 => (0.0, chroma, x),
        180..=239 => (0.0, x, chroma),
        240..=299 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let offset = lightness - chroma / 2.0;
    (
        ((red + offset) * 255.0).round() as u8,
        ((green + offset) * 255.0).round() as u8,
        ((blue + offset) * 255.0).round() as u8,
    )
}

struct TreeRow<'a> {
    entry: &'a ListEntry,
    ancestor_has_next: Vec<bool>,
    is_last: bool,
}

impl TreeRow<'_> {
    fn slug(&self) -> String {
        let slug = self.entry.slug.as_deref().and_then(nonempty).unwrap_or("-");
        if self.ancestor_has_next.is_empty() {
            return slug.to_string();
        }
        let mut prefix = String::new();
        for has_next in &self.ancestor_has_next[..self.ancestor_has_next.len() - 1] {
            prefix.push_str(if *has_next { "│ " } else { "  " });
        }
        prefix.push_str(if self.is_last { "└─ " } else { "├─ " });
        format!("{prefix}{slug}")
    }
}

fn tree_rows<'a>(entries: &[&'a ListEntry]) -> Vec<TreeRow<'a>> {
    let by_id = entries
        .iter()
        .map(|entry| (entry.id.as_str(), *entry))
        .collect::<std::collections::HashMap<_, _>>();
    let mut children = std::collections::HashMap::<&str, Vec<&ListEntry>>::new();
    let mut roots = Vec::new();

    for entry in entries {
        match entry.parent_id.as_deref() {
            Some(parent_id) if parent_id != entry.id && by_id.contains_key(parent_id) => {
                children.entry(parent_id).or_default().push(entry);
            }
            _ => roots.push(*entry),
        }
    }
    roots.sort_by_key(|entry| std::cmp::Reverse(entry.started_at_ms));
    for siblings in children.values_mut() {
        siblings.sort_by_key(|entry| std::cmp::Reverse(entry.started_at_ms));
    }

    fn append<'a>(
        entry: &'a ListEntry,
        ancestor_has_next: Vec<bool>,
        is_last: bool,
        children: &std::collections::HashMap<&str, Vec<&'a ListEntry>>,
        visited: &mut std::collections::HashSet<&'a str>,
        rows: &mut Vec<TreeRow<'a>>,
    ) {
        if !visited.insert(entry.id.as_str()) {
            return;
        }
        rows.push(TreeRow {
            entry,
            ancestor_has_next: ancestor_has_next.clone(),
            is_last,
        });
        if let Some(descendants) = children.get(entry.id.as_str()) {
            let child_count = descendants.len();
            for (index, child) in descendants.iter().enumerate() {
                let child_is_last = index + 1 == child_count;
                let mut child_ancestors = ancestor_has_next.clone();
                child_ancestors.push(!child_is_last);
                append(
                    child,
                    child_ancestors,
                    child_is_last,
                    children,
                    visited,
                    rows,
                );
            }
        }
    }

    let mut rows = Vec::with_capacity(entries.len());
    let mut visited = std::collections::HashSet::with_capacity(entries.len());
    for root in roots {
        append(root, Vec::new(), true, &children, &mut visited, &mut rows);
    }

    // malformed historical records can contain parent cycles. keep every row
    // visible by treating the newest unvisited member of each cycle as a root.
    for entry in entries {
        append(entry, Vec::new(), true, &children, &mut visited, &mut rows);
    }
    rows
}

struct NarrowLayout {
    terminal: usize,
    id: usize,
    slug: usize,
    state: usize,
    ask: usize,
    age: usize,
    active: usize,
    agent: usize,
}

impl NarrowLayout {
    fn new(entries: &[TreeRow<'_>], terminal: usize) -> Self {
        let mut layout = Self {
            terminal: terminal.max(60),
            id: column_width(
                entries.iter().map(|row| row.entry.id.as_str()),
                "id",
                usize::MAX,
            ),
            slug: column_width(entries.iter().map(TreeRow::slug), "slug", 40),
            state: column_width(
                entries.iter().map(|row| state_label(&row.entry.state)),
                "state",
                5,
            ),
            ask: 4,
            age: 4,
            active: 6,
            agent: 18,
        };

        let mut overflow = layout
            .prefix_width()
            .saturating_add(8)
            .saturating_sub(layout.terminal);
        shrink_width(&mut layout.agent, 8, &mut overflow);
        shrink_width(&mut layout.slug, 18, &mut overflow);
        // the id is never shrunk: it is what every command and grep takes, and
        // `r455…` matched nothing (r45223 had to reach for --wide).
        shrink_width(&mut layout.state, 4, &mut overflow);
        shrink_width(&mut layout.ask, 3, &mut overflow);
        shrink_width(&mut layout.slug, 4, &mut overflow);
        shrink_width(&mut layout.age, 3, &mut overflow);
        layout
    }

    fn prefix_width(&self) -> usize {
        self.id + self.slug + self.state + self.ask + self.age + self.active + self.agent + 9
    }

    fn headline_width(&self) -> usize {
        self.terminal
            .saturating_sub(self.prefix_width())
            .clamp(1, 36)
    }

    fn header(&self) -> String {
        self.format_row(
            "id",
            "slug",
            "state",
            "ask",
            "active",
            "age",
            "agent(model)",
            "headline",
        )
    }

    fn row(&self, row: &TreeRow<'_>, asking: &str, age: &str, agent: &str, label: &str) -> String {
        let entry = row.entry;
        let active = format_age(entry.active_ms);
        self.format_row(
            &entry.id,
            &row.slug(),
            state_label(&entry.state),
            asking,
            &active,
            age,
            agent,
            &one_line(label),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn format_row(
        &self,
        id: &str,
        slug: &str,
        state: &str,
        ask: &str,
        active: &str,
        age: &str,
        agent: &str,
        headline: &str,
    ) -> String {
        let id = truncate(id, self.id);
        let slug = truncate(slug, self.slug);
        let state = truncate(state, self.state);
        let ask = truncate(ask, self.ask);
        let age = truncate(age, self.age);
        let active = truncate(active, self.active);
        let agent = truncate(agent, self.agent);
        let headline = truncate(headline, self.headline_width());
        let leading = format!(
            "{id:<id_width$} {slug:<slug_width$} ",
            id_width = self.id,
            slug_width = self.slug,
        );
        format!(
            "{leading}{state:<state_width$} {ask:<ask_width$} {active:>active_width$} {age:>age_width$}  {agent:<agent_width$}  {headline}",
            state_width = self.state,
            ask_width = self.ask,
            age_width = self.age,
            active_width = self.active,
            agent_width = self.agent,
        )
    }
}

fn column_width<S: AsRef<str>>(values: impl Iterator<Item = S>, header: &str, cap: usize) -> usize {
    values
        .map(|value| UnicodeWidthStr::width(value.as_ref()))
        .chain(std::iter::once(UnicodeWidthStr::width(header)))
        .max()
        .unwrap_or(header.len())
        .min(cap)
}

fn shrink_width(width: &mut usize, minimum: usize, overflow: &mut usize) {
    let reduction = width.saturating_sub(minimum).min(*overflow);
    *width -= reduction;
    *overflow -= reduction;
}

fn terminal_width() -> usize {
    crossterm::terminal::size()
        .map(|(columns, _)| columns as usize)
        .unwrap_or(120)
}

fn state_label(state: &str) -> &str {
    match state {
        "running" => "run",
        "thinking" => "think",
        "tool_call" => "tool",
        "limit_wedged" => "limit",
        "errored" => "error",
        "exited" => "exit",
        other => other,
    }
}

fn binding_label(entry: &ListEntry) -> &str {
    entry
        .agent
        .as_deref()
        .or(entry.permissions.as_deref())
        .unwrap_or("unbound")
}

fn machine_display_order(machines: &[ListMachineStatus]) -> Vec<&ListMachineStatus> {
    let mut ordered = machines.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|machine| (machine.role != "self", machine.label.to_ascii_lowercase()));
    ordered
}

fn asking_age(entry: &ListEntry, now: u64) -> String {
    if !entry.awaiting_answer {
        return String::new();
    }
    entry
        .awaiting_since_ms
        .map(|since| format_age(now.saturating_sub(since)))
        .unwrap_or_else(|| "yes".to_string())
}

fn protocol_label(entry: &ListEntry) -> String {
    if entry.kind == "workflow" || entry.state == "exited" {
        return "-".to_string();
    }
    match (
        entry.wrapper_protocol_version,
        entry.wrapper_protocol_status.as_str(),
    ) {
        (Some(version), "current") => format!("v{version}:ok"),
        (Some(version), "legacy_compatible") => format!("v{version}:legacy"),
        (Some(version), _) => format!("v{version}:bad"),
        (None, _) => "?:unver".to_string(),
    }
}

fn label_with_pty_health(
    label: String,
    truncated: bool,
    retained_start: u64,
    reaped: Option<&crate::retention::PtyReapedMarker>,
) -> String {
    if let Some(marker) = reaped {
        match marker.state {
            crate::retention::ReapedMarkerState::Complete => format!("{label}  [PTY:REAPED]"),
            crate::retention::ReapedMarkerState::Prepared => {
                format!("{label}  [PTY:REAP-INCOMPLETE]")
            }
            crate::retention::ReapedMarkerState::Error => {
                format!("{label}  [PTY:REAPER-ERROR]")
            }
        }
    } else if truncated {
        format!("{label}  [PTY:TRUNCATED@{retained_start}]")
    } else {
        label
    }
}

fn print_header(wide: bool, show_machine: bool, layout: Option<&NarrowLayout>) {
    let machine = if show_machine {
        format!("{:<16} ", "machine")
    } else {
        String::new()
    };
    if wide {
        println!(
            "{machine}{:<18} {:<18} {:<30} {:<10} {:<11} {:>7} {:<10} {:<8} {:<10} {:>6} {:>6}  {:<13}  {:<18}  {:<28}  {:<28}  headline",
            "session",
            "parent",
            "slug",
            "type",
            "role",
            "pid",
            "state",
            "asking",
            "protocol",
            "active",
            "age",
            "build",
            "agent(model)",
            "scope",
            "cwd",
        );
    } else {
        let layout = layout.expect("narrow layout");
        println!("{machine}{}", layout.header());
    }
}

fn wrapper_build_label(sha: Option<&str>, dirty: bool) -> String {
    let mut label = sha.unwrap_or("?").to_string();
    if dirty {
        label.push('*');
    }
    truncate(&label, 13)
}

/// Render a path with the home dir as `~` for the human-readable column (the
/// `--json` output keeps the raw cwd). Uses the universal macOS/Linux home
/// layouts so it's also correct for remote sessions whose cwd lives on another
/// machine — matching the GUI's `displayPath()`.
fn tildify(path: &str) -> String {
    for prefix in ["/Users/", "/home/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            return match rest.find('/') {
                Some(slash) => format!("~/{}", &rest[slash + 1..]),
                None => "~".to_string(),
            };
        }
    }
    if path == "/var/root" || path == "/root" {
        return "~".to_string();
    }
    path.to_string()
}

/// `claude gpt-5.5` when a model is known, else just the harness. The model
/// id is shortened to its most distinctive tail so it fits the column (e.g.
/// `claude-opus-4-8` → `opus-4-8`).
fn agent_label(harness: &str, model: Option<&str>, provider_backend: Option<&str>) -> String {
    if model == Some("unknown")
        && let Some(provider_backend) = provider_backend
    {
        return format!("{harness} unknown via {provider_backend}");
    }
    match model.map(short_model) {
        Some(model) if !model.is_empty() => format!("{harness} {model}"),
        _ => harness.to_string(),
    }
}

/// Compact a model id for the narrow `agent` column. `claude-…` ids drop the
/// vendor prefix; `gpt-…`/everything else is kept as-is.
fn short_model(model: &str) -> String {
    model.strip_prefix("claude-").unwrap_or(model).to_string()
}

/// whether a record should appear in `list` output given the request flags.
/// roster-hidden jobs (peer `tm exec` shells, canaries) are machinery, shown
/// only with `--internal`.
fn display_record(record: &SessionRecord, request: &ListRequest) -> bool {
    request.internal || record.roster_hidden != Some(true)
}

/// Append the summary topic tags (and a `·<waiting>` qualifier) to a row
/// label as a compact `#mobile #design` suffix, so the searchable tags are
/// visible in the plain list. Untagged sessions get nothing, keeping legacy
/// rows clean.
fn label_with_summary_tags(label: String, summary: Option<&SummaryPreview>) -> String {
    let Some(summary) = summary else {
        return label;
    };
    if summary.tags.is_empty() && summary.waiting_on.is_empty() {
        return label;
    }
    let mut suffix = summary
        .tags
        .iter()
        .map(|tag| format!("#{tag}"))
        .collect::<Vec<_>>()
        .join(" ");
    if !summary.waiting_on.is_empty() {
        if !suffix.is_empty() {
            suffix.push(' ');
        }
        suffix.push('·');
        suffix.push_str(&summary.waiting_on);
    }
    format!("{label}  {suffix}")
}

fn sort_entries_for_list(entries: &mut [ListEntry]) {
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.started_at_ms));
}

/// Replace a workflow's implementation sessions with one presentation row.
/// The durable sessions remain independently addressable through `--internal`;
/// this projection only changes the default roster shape.
fn condense_workflow_entries(entries: &mut Vec<ListEntry>, show_internal: bool) {
    if show_internal {
        return;
    }

    let mut visible = Vec::with_capacity(entries.len());
    let mut groups = std::collections::BTreeMap::<(Option<String>, String), Vec<ListEntry>>::new();
    for entry in entries.drain(..) {
        let Some(workflow) = entry.workflow.as_ref() else {
            visible.push(entry);
            continue;
        };
        groups
            .entry((entry.machine_id.clone(), workflow.run_id.clone()))
            .or_default()
            .push(entry);
    }

    for (_, members) in groups {
        let Some(mut row) = members
            .iter()
            .max_by_key(|entry| entry.started_at_ms)
            .cloned()
        else {
            continue;
        };
        let workflow = row.workflow.clone().expect("workflow group member");
        let session_count = members.len();
        let active_count = members
            .iter()
            .filter(|entry| entry.live == Some(true) && entry.state != "exited")
            .count();
        let unknown_count = members
            .iter()
            .filter(|entry| entry.live.is_none() && entry.state != "exited")
            .count();
        let asking_count = members.iter().filter(|entry| entry.awaiting_answer).count();
        let any_busy = members.iter().any(|entry| {
            entry.live == Some(true)
                && matches!(entry.state.as_str(), "running" | "thinking" | "tool_call")
        });
        let any_limit = members
            .iter()
            .any(|entry| entry.live == Some(true) && entry.state == "limit_wedged");

        row.id = workflow.run_id.clone();
        row.is_current_session = false;
        row.kind = "workflow".to_string();
        row.agent = Some(workflow.workflow_id.clone());
        row.permissions = None;
        row.parent_id = workflow.owner_session_id.clone();
        row.pid = 0;
        row.state = if any_limit {
            "limit_wedged"
        } else if any_busy {
            "running"
        } else if active_count > 0 {
            "idle"
        } else if unknown_count > 0 {
            "stale"
        } else {
            "exited"
        }
        .to_string();
        row.headless = true;
        row.awaiting_answer = asking_count > 0;
        row.pending_question = None;
        row.provider_limit_wedge = None;
        row.awaiting_since_ms = members
            .iter()
            .filter_map(|entry| entry.awaiting_since_ms)
            .min();
        row.live = if active_count > 0 {
            Some(true)
        } else if unknown_count > 0 {
            None
        } else {
            Some(false)
        };
        row.age_ms = members.iter().map(|entry| entry.age_ms).max().unwrap_or(0);
        row.active_ms = members
            .iter()
            .map(|entry| entry.active_ms)
            .min()
            .unwrap_or(0);
        row.started_at_ms = members
            .iter()
            .map(|entry| entry.started_at_ms)
            .min()
            .unwrap_or(row.started_at_ms);
        row.last_state_change_ms = members
            .iter()
            .map(|entry| entry.last_state_change_ms)
            .max()
            .unwrap_or(row.last_state_change_ms);
        row.exited_at_ms = (active_count == 0 && unknown_count == 0)
            .then(|| members.iter().filter_map(|entry| entry.exited_at_ms).max())
            .flatten();
        row.exit_code = None;
        row.harness = "workflow".to_string();
        row.harness_session_id = None;
        row.model = None;
        row.provider_backend = None;
        row.backend_provider = "workflow".to_string();
        row.backend_model = None;
        row.command.clear();
        row.runner_options.clear();
        row.wrapper_protocol_version = None;
        row.wrapper_protocol_status = "virtual".to_string();
        row.build_sha_short = None;
        row.build_dirty = false;
        row.title = Some(workflow.title.clone());
        row.slug = Some(workflow.title.clone());
        if (workflow.owner_session_id.is_none() && workflow.workflow_id.starts_with("internal:"))
            || row.scope.starts_with("tmconv_")
            || row
                .project_name
                .as_deref()
                .is_some_and(|name| name.starts_with("tmconv_"))
        {
            row.project_name = Some(workflow.title.clone());
            row.scope = workflow.title.clone();
        }
        row.summary_headline = Some(format!(
            "{} internal {} · {} active{}",
            session_count,
            if session_count == 1 {
                "session"
            } else {
                "sessions"
            },
            active_count,
            if asking_count > 0 {
                format!(" · {asking_count} asking")
            } else {
                String::new()
            }
        ));
        row.latest_summary = None;
        row.pty_history_truncated = false;
        row.pty_retained_start_offset = 0;
        row.pty_history_reaped = None;
        row.workflow_session_count = Some(session_count);
        row.workflow_active_count = Some(active_count);
        visible.push(row);
    }
    *entries = visible;
}

/// build a display entry from an already-enriched record. both the local path
/// (which enriches first) and the daemon path route through this projection, so
/// a new field is added once.
fn build_entry(record: &SessionRecord, now: u64, live: bool, self_id: Option<&str>) -> ListEntry {
    let latest_summary = record.latest_summary.clone();
    let slug = display_slug(record.slug.as_deref(), latest_summary.as_ref());
    let summary_headline = latest_summary
        .as_ref()
        .map(|preview| preview.headline.clone());
    let provider_backend = record
        .provider_env
        .get("ANTHROPIC_BASE_URL")
        .map(String::as_str)
        .map(str::trim)
        .filter(|base_url| !base_url.is_empty() && !session::is_anthropic_base_url(base_url))
        .map(|base_url| {
            reqwest::Url::parse(base_url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_string))
                .unwrap_or_else(|| "custom-provider".to_string())
        });
    ListEntry {
        tokens_used: record
            .launch_receipt
            .as_ref()
            .and_then(|receipt| receipt.usage)
            .map(crate::activity::ModelUsage::fresh_tokens),
        token_limit: record
            .launch_receipt
            .as_ref()
            .and_then(|receipt| receipt.budget)
            .map(|budget| budget.session_tokens),
        id: record.id.clone(),
        is_current_session: self_id == Some(record.id.as_str()),
        kind: record.kind.as_str().to_string(),
        agent: record.agent.clone(),
        permissions: record.permissions.clone(),
        tier_authority: record.tier_authority.clone(),
        parent_id: record.parent_id.clone(),
        workflow: record.workflow_for_display(),
        workflow_session_count: None,
        workflow_active_count: None,
        pid: record.pid,
        state: record.state.as_str().to_string(),
        headless: record.headless,
        awaiting_answer: record.awaiting_answer,
        pending_question: record.pending_question.clone(),
        provider_limit_wedge: record.provider_limit_wedge.clone(),
        awaiting_since_ms: record.awaiting_since_ms,
        live: Some(live),
        liveness: Some(crate::fleet::Liveness::local(live, now)),
        age_ms: now.saturating_sub(record.started_at_ms),
        // `active` reports work, not state-machine churn. `last_state_change_ms`
        // moves on every TUI repaint and idle/running flip (a native session's
        // spinner alone moved it every ~1.5s), so it showed a parked session as
        // freshly active. The newest tool or assistant evidence is the honest
        // signal; fall back to the state stamp only when the record has none.
        active_ms: now.saturating_sub(
            record
                .last_action_ts_ms
                .into_iter()
                .chain(record.last_agent_message_ts_ms)
                .max()
                .unwrap_or_else(|| record.last_state_change_ms.max(record.started_at_ms))
                .max(record.started_at_ms),
        ),
        started_at_ms: record.started_at_ms,
        last_state_change_ms: record.last_state_change_ms,
        exited_at_ms: record.exited_at_ms,
        exit_code: record.exit_code,
        lifecycle_cause: (!live && record.machine_id == crate::machine::this_machine_id()).then(
            || {
                crate::events::read_receipts(&record.events_path)
                    .ok()
                    .and_then(|r| r.termination)
                    .unwrap_or_else(|| {
                        crate::events::TerminationAttribution::unknown_origin(
                            record.last_state_change_ms,
                        )
                    })
                    .summary()
            },
        ),
        scope: record.scope.clone(),
        cwd: record.cwd.clone(),
        harness: record.harness.as_str().to_string(),
        harness_session_id: record.harness_session_id.clone(),
        model: record.model.clone(),
        account_ref: record
            .launch_receipt
            .as_ref()
            .and_then(|receipt| receipt.account_ref.clone()),
        provider_backend,
        backend_provider: session::backend_provider(record),
        backend_model: session::backend_model(record),
        command: record.command.clone(),
        execution_target: record
            .execution_target
            .as_ref()
            .map(|binding| binding.id.clone()),
        runner_options: record.runner_options.clone(),
        machine_id: record.machine_id.clone(),
        machine: None,
        project_id: record.project_id.clone(),
        project_name: None,
        wrapper_protocol_version: record.wrapper_protocol_version,
        wrapper_protocol_status: session::wrapper_protocol_compatibility(record)
            .as_str()
            .to_string(),
        build_sha_short: record.build_sha_short.clone(),
        build_dirty: record.build_dirty,
        title: record.title.clone(),
        slug,
        summary_headline,
        latest_summary,
        pty_history_truncated: record.pty_history_truncated,
        pty_retained_start_offset: record.pty_retained_start_offset,
        pty_history_reaped: record.pty_history_reaped.clone(),
    }
}

#[derive(Deserialize)]
struct CloudFleetListResponse {
    fleet: Value,
    truncated: bool,
    machines: Vec<DaemonMachine>,
    sessions: Vec<Value>,
    projects: Vec<crate::projects::ProjectRecord>,
}

fn assign_project_names(entries: &mut [ListEntry], projects: &[crate::projects::ProjectRecord]) {
    let names = projects
        .iter()
        .map(|project| (project.project_id.as_str(), project.name.as_str()))
        .collect::<std::collections::HashMap<_, _>>();
    for entry in entries {
        entry.project_name = entry
            .project_id
            .as_deref()
            .and_then(|project_id| names.get(project_id).copied())
            .or_else(|| {
                projects
                    .iter()
                    .find(|project| {
                        project.machine_id == entry.machine_id
                            && entry.cwd.starts_with(&project.cwd)
                    })
                    .map(|project| project.name.as_str())
            })
            .map(str::to_string);
    }
}

fn run_cloud_fleet_list(
    request: &ListRequest,
    machine: Option<&str>,
    children_output: impl FnOnce(&[ListEntry], &crate::cli::ChildrenRequest, bool, bool) -> Result<()>,
) -> Result<()> {
    let client = crate::commands::federated::DaemonClient::load()?;
    let mut url = reqwest::Url::parse("http://team-machine.invalid/api/fleet/snapshot")?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair(
            "ended",
            if request.include_exited {
                "true"
            } else {
                "false"
            },
        );
        if !request.include_exited {
            query.append_pair("recent_exited", &RECENTLY_CLOSED_LIMIT.to_string());
            query.append_pair(
                "recent_exited_since_ms",
                &session::now_ms()
                    .saturating_sub(closed_window_ms(request))
                    .to_string(),
            );
        }
        query.append_pair("kind", "worker");
        if let Some(machine) = machine {
            // local aliases name the caller, not a label in the fleet projection.
            let target = match machine.trim().to_ascii_lowercase().as_str() {
                "self" | "local" | "me" => crate::machine::Machine::load_or_init()?.id().to_owned(),
                _ => machine.to_owned(),
            };
            query.append_pair("machine", &target);
        }
        if let Some(scope) = request.scope.as_deref() {
            query.append_pair("scope", scope);
        }
    }
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_string(),
    };
    let response: CloudFleetListResponse = client.get_json(&path)?;
    let self_id = authorization::current_session();
    let mut entries = Vec::new();
    for value in response.sessions {
        let record: SessionRecord = serde_json::from_value(value.clone())?;
        if !display_record(&record, request) {
            continue;
        }
        let wire_live = value.get("live").and_then(Value::as_bool);
        let liveness: Option<crate::fleet::Liveness> = value
            .get("liveness")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?;
        let mut entry = build_entry(
            &record,
            session::now_ms(),
            wire_live.unwrap_or(false),
            self_id.as_deref(),
        );
        entry.liveness = liveness;
        if let Some(cause) = value.get("lifecycle_cause").and_then(Value::as_str) {
            entry.lifecycle_cause = Some(cause.to_string());
        }
        entry.live = cloud_session_live(wire_live, entry.liveness.as_ref(), record.state);
        apply_cloud_lease_state(&mut entry);
        entries.push(entry);
    }
    retain_requested_window(
        &mut entries,
        request.include_exited,
        closed_window_ms(request),
        session::now_ms(),
    );
    assign_project_names(&mut entries, &response.projects);
    retain_preview_filter(&mut entries, request);
    condense_workflow_entries(&mut entries, request.internal);
    sort_entries_for_list(&mut entries);

    let completeness: Vec<crate::fleet::MachineCompleteness> = response
        .fleet
        .get("machines")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    let complete = response
        .fleet
        .get("complete")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let writer_ready = response
        .fleet
        .get("writer")
        .and_then(|writer| writer.get("ready"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let engine = crate::config_engine::runtime_global_engine()?;
    let mut machines = response
        .machines
        .into_iter()
        .map(|machine| {
            let projection = completeness
                .iter()
                .find(|row| row.machine_id == machine.machine_id);
            let state = projection
                .map(|row| row.state)
                .unwrap_or(crate::fleet::ProjectionState::Missing);
            let is_self = machine.role == "self";
            // a machine configured without a cloud writer (a build host) is
            // watched through federation; its missing rows are not a fault.
            let writer_off = !engine
                .machine_policy(&machine.machine_id, &machine.label)
                .cloud_writer;
            let machine_entries = || {
                entries.iter().filter(|entry| {
                    entry.machine_id.as_deref() == Some(machine.machine_id.as_str())
                })
            };
            let observed = machine_entries().count();
            let settled = machine_entries()
                .filter(|entry| entry.live.is_some())
                .count();
            let session_count = projection_session_count(state, observed, settled);
            let newest_peer_row_age = (!is_self)
                .then(|| {
                    entries
                        .iter()
                        .filter(|entry| {
                            entry.machine_id.as_deref() == Some(machine.machine_id.as_str())
                        })
                        .map(|entry| {
                            let mut ts = entry.started_at_ms.max(entry.last_state_change_ms);
                            if let Some(exited) = entry.exited_at_ms {
                                ts = ts.max(exited);
                            }
                            if let Some(summary) = &entry.latest_summary {
                                ts = ts.max(summary.ts_ms);
                            }
                            if let Some(awaiting) = entry.awaiting_since_ms {
                                ts = ts.max(awaiting);
                            }
                            ts
                        })
                        .max()
                        .map(|newest_ts| session::now_ms().saturating_sub(newest_ts))
                })
                .flatten();
            let status = if machine.restarting {
                "restarting".to_string()
            } else if writer_off {
                "off".to_string()
            } else {
                cloud_peer_machine_status(&machine.role, writer_ready, state, newest_peer_row_age)
            };
            ListMachineStatus {
                machine_id: machine.machine_id,
                label: machine.label,
                status,
                role: machine.role,
                session_count,
                // A machine whose projection is fresh carries its whole
                // window, so its count is the count. A frozen window reports
                // no count; staleness still rides in `status`/`error`.
                count_is_lower_bound: false,
                error: if writer_off {
                    None
                } else if is_self && !writer_ready {
                    Some("this machine is not publishing".to_string())
                } else if !is_self
                    && matches!(
                        state,
                        crate::fleet::ProjectionState::Complete
                            | crate::fleet::ProjectionState::Stale
                    )
                    && newest_peer_row_age.is_some_and(|age| age > RECENTLY_CLOSED_WINDOW_MS)
                {
                    Some(format!(
                        "newest peer row is stale ({})",
                        crate::commands::format_age(newest_peer_row_age.unwrap())
                    ))
                } else {
                    match state {
                        crate::fleet::ProjectionState::Complete => None,
                        crate::fleet::ProjectionState::Stale => {
                            Some("writer projection is stale".to_string())
                        }
                        crate::fleet::ProjectionState::Missing => {
                            Some("no projection rows".to_string())
                        }
                    }
                },
            }
        })
        .collect::<Vec<_>>();
    machines.sort_by(|left, right| left.label.cmp(&right.label));

    if let Some(children) = &request.children {
        stamp_machine_labels(&mut entries, &machines);
        return children_output(&entries, children, complete, request.json);
    }
    if request.json {
        stamp_machine_labels(&mut entries, &machines);
        println!(
            "{}",
            serde_json::to_string_pretty(&FleetListResponse {
                complete,
                fleet: response.fleet,
                machines,
                sessions: entries,
            })?
        );
        return Ok(());
    }
    if !complete {
        let reasons = completeness
            .iter()
            .filter(|row| row.state != crate::fleet::ProjectionState::Complete)
            .map(|row| {
                format!(
                    "{} ({})",
                    row.machine_id,
                    match row.state {
                        crate::fleet::ProjectionState::Missing => "no projection rows",
                        crate::fleet::ProjectionState::Stale => "writer stale",
                        crate::fleet::ProjectionState::Complete => "complete",
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        println!("fleet view incomplete: {reasons}");
    }
    if !writer_ready {
        println!("this machine is not publishing to the cloud fleet projection");
    }
    if response.truncated {
        println!("fleet view truncated at the bounded projection window");
    }
    println!("{:<16} {:<12} {:>8}  role", "machine", "status", "sessions");
    for machine in machine_display_order(&machines) {
        println!(
            "{:<16} {:<12} {:>8}  {}",
            truncate(&machine.label, 16),
            machine.status,
            machine
                .session_count
                .map(|count| count.to_string())
                .unwrap_or_else(|| "-".to_string()),
            machine.role,
        );
    }
    if entries.is_empty() {
        println!();
        println!("no Team Machine sessions");
        return Ok(());
    }
    println!();
    print_entries(
        &entries,
        request.wide,
        Some(&machines),
        request.all && machine.is_none(),
    );
    Ok(())
}

/// A machine whose every projected row has unknown liveness has no session
/// count to give this view: an expired cloud lease freezes the row at whatever
/// it claimed when last observed, and the count cannot tell that from a live
/// session. Meadow-16's nine expired rows read as nine sessions against its
/// eight-session cap while its owner reported two live. Unknown is neither
/// zero nor the row count, so report no count until fresh evidence arrives.
fn projection_session_count(
    state: crate::fleet::ProjectionState,
    observed: usize,
    settled: usize,
) -> Option<usize> {
    if matches!(state, crate::fleet::ProjectionState::Missing) || (observed > 0 && settled == 0) {
        None
    } else {
        Some(observed)
    }
}

fn cloud_peer_machine_status(
    role: &str,
    writer_ready: bool,
    state: crate::fleet::ProjectionState,
    newest_peer_row_age: Option<u64>,
) -> String {
    match (role, writer_ready, state) {
        ("self", false, _) => "not-publishing".to_string(),
        ("self", true, _) => "local".to_string(),
        (_, _, crate::fleet::ProjectionState::Complete) => {
            if let Some(age) = newest_peer_row_age
                && age > RECENTLY_CLOSED_WINDOW_MS
            {
                format!("stale {}", crate::commands::format_age(age))
            } else {
                "fresh".to_string()
            }
        }
        (_, _, crate::fleet::ProjectionState::Stale) => {
            if let Some(age) = newest_peer_row_age
                && age > RECENTLY_CLOSED_WINDOW_MS
            {
                format!("stale {}", crate::commands::format_age(age))
            } else {
                "stale".to_string()
            }
        }
        (_, _, crate::fleet::ProjectionState::Missing) => "missing".to_string(),
    }
}

/// Authoritative liveness for one cloud-fleet row. `Some` only on evidence
/// that settles it; `None` while the writer is stale or incomplete, never a
/// manufactured verdict either way. This mirrors the holder predicate in
/// worktree_lifecycle: live only on fresh/socket evidence saying live, dead
/// only on an authoritative exit or a fresh lease confirming death.
pub(crate) fn cloud_session_live(
    wire_live: Option<bool>,
    liveness: Option<&crate::fleet::Liveness>,
    state: crate::state::State,
) -> Option<bool> {
    // An authoritative exit is still an exit under any lease.
    if matches!(state, crate::state::State::Exited) {
        return Some(false);
    }
    let liveness = liveness?;
    // Local socket rows carry their own probe; the cloud lease never
    // overrides them.
    if !matches!(liveness.source, crate::fleet::LivenessSource::CloudLease) {
        return wire_live;
    }
    match liveness.state {
        // A stale or expired lease says nothing about the session: the row is
        // frozen at whatever it claimed when last observed.
        crate::fleet::LivenessState::Stale | crate::fleet::LivenessState::Expired => None,
        // A fresh lease confirms what the row says, live or dead.
        crate::fleet::LivenessState::Fresh | crate::fleet::LivenessState::Live => wire_live,
        // A dead lease confirms death but never buries a row that still
        // claims to be live; conflicting evidence stays unknown.
        crate::fleet::LivenessState::Dead => match wire_live {
            Some(false) => Some(false),
            _ => None,
        },
    }
}

/// A cloud row whose lease is stale or expired is liveness-unknown, so it
/// must not render as a live session — and, symmetrically, must not render
/// as a dead one either (`live: false` is what owner checks read as session
/// death). The state column used to say `run` while the only staleness
/// signal hid in a headline suffix the narrow layout truncates past 36
/// columns (day-old primary-128 rows shown live, 2026-09-16). Exited rows keep
/// their state and their `Some(false)` — a stale exit is still an exit.
/// Errored rows keep their state (the outcome stays visible) but their
/// reachability still goes unknown: the process may sit at its prompt.
/// An expired lease renders as `stale`, never `expired`: the lease bucket
/// is about the writer's projection (route age past its horizon), not the
/// session, and a live peer's sessions briefly lease-expire whenever its
/// writer stalls (t-mv7top3o-1fxb0). The lease detail stays in `liveness`.
fn apply_cloud_lease_state(entry: &mut ListEntry) {
    // A terminal exit survives a stale lease: a frozen subscription that
    // exited is still exited, and clobbering it with `stale` would hide the
    // outcome.
    if entry.state == "exited" {
        return;
    }
    let Some(liveness) = entry.liveness.as_ref() else {
        return;
    };
    if !matches!(liveness.source, crate::fleet::LivenessSource::CloudLease) {
        return;
    }
    match liveness.state {
        crate::fleet::LivenessState::Stale | crate::fleet::LivenessState::Expired => {
            if entry.state != "errored" {
                entry.state = "stale".to_string();
            }
            entry.live = None;
        }
        crate::fleet::LivenessState::Fresh
        | crate::fleet::LivenessState::Live
        | crate::fleet::LivenessState::Dead => {}
    }
}

fn list_entry(
    record: &SessionRecord,
    now: u64,
    self_id: Option<&str>,
    include_live_cause: bool,
) -> ListEntry {
    let mut record = record.clone();
    if matches!(record.state, crate::state::State::Exited) {
        session::enrich_session_list_from_events(&mut record);
    } else {
        session::enrich_pending_question_from_events(&mut record);
        session::enrich_derived_from_events(&mut record);
    }
    if let Err(error) = session::enrich_usage(&mut record) {
        tracing::warn!(session_id = record.id, "resolve session usage: {error:#}");
    }
    session::enrich_latest_summary(&mut record);
    session::enrich_pty_retention(&mut record);
    let live = session::is_record_live(&record);
    let mut entry = build_entry(&record, now, live, self_id);
    if include_live_cause && live {
        entry.lifecycle_cause = crate::events::read_cause_history(&record.events_path)
            .ok()
            .flatten()
            .and_then(|history| history.display_cause().map(|receipt| receipt.summary()));
    }
    entry
}

const COORDINATOR_UNREACHABLE: &str = "the coordinator is unreachable, so only this machine is shown; other machines were not asked and their sessions are unknown";

pub(crate) fn complete_machine_session_rows(
    client: &crate::commands::federated::DaemonClient,
    machines: &[DaemonMachine],
    kind: &str,
    recent_exited: usize,
    recent_exited_since_ms: Option<u64>,
) -> Vec<Result<Vec<Value>>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = machines
            .iter()
            .map(|machine| {
                scope.spawn(move || {
                    let path = crate::commands::federated::machine_sessions_path(
                        crate::commands::federated::MachineSessionsQuery {
                            machine_id: &machine.machine_id,
                            ended: false,
                            recent_exited,
                            recent_exited_since_ms,
                            kind,
                            since_ms: None,
                            limit: None,
                            model: None,
                            session: None,
                            closed_only: false,
                        },
                    )?;
                    let path = path.replacen("/sessions?", "/sessions-complete?", 1);
                    client
                        .get_json_with_timeout::<CompleteMachineSessions>(
                            &path,
                            std::time::Duration::from_secs(8),
                        )
                        .map(|response| response.sessions)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("session query failed")))
            })
            .collect()
    })
}

struct DaemonListInputs {
    machines: Vec<DaemonMachine>,
    projects: Vec<crate::projects::ProjectRecord>,
    sessions: Vec<Value>,
    machine_archive_available: bool,
    availability: std::collections::HashMap<String, Option<String>>,
}

fn fetch_daemon_list_inputs_with(
    direct_sessions: bool,
    fetch_machines: impl FnOnce() -> Result<Vec<DaemonMachine>> + Send,
    fetch_projects: impl FnOnce() -> Result<Vec<crate::projects::ProjectRecord>> + Send,
    fetch_sessions: impl FnOnce() -> Result<(Vec<Value>, bool)> + Send,
    fetch_complete: impl FnOnce(&[DaemonMachine]) -> Vec<Result<Vec<Value>>>,
) -> Result<DaemonListInputs> {
    let (machines, projects, direct, complete) = std::thread::scope(|scope| {
        let machines = scope.spawn(fetch_machines);
        let projects = scope.spawn(fetch_projects);
        let direct = direct_sessions.then(|| scope.spawn(fetch_sessions));
        let machines = machines
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("machine query failed")));
        let complete = if direct.is_none() {
            machines
                .as_ref()
                .map_or_else(|_| Vec::new(), |machines| fetch_complete(machines))
        } else {
            Vec::new()
        };
        let projects = projects
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("project query failed")));
        let direct = direct.map(|handle| {
            handle
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("session query failed")))
        });
        (machines, projects, direct, complete)
    });
    let machines = machines?;
    let projects = projects?;
    let mut availability = std::collections::HashMap::new();
    let (sessions, machine_archive_available) = if let Some(direct) = direct {
        direct?
    } else {
        let mut sessions = Vec::new();
        for (candidate, response) in machines.iter().zip(complete) {
            match response {
                Ok(mut rows) => {
                    availability.insert(candidate.machine_id.clone(), None);
                    sessions.append(&mut rows);
                }
                Err(error) => {
                    availability.insert(candidate.machine_id.clone(), Some(format!("{error:#}")));
                }
            }
        }
        (sessions, true)
    };
    Ok(DaemonListInputs {
        machines,
        projects,
        sessions,
        machine_archive_available,
        availability,
    })
}

fn run_daemon_list(
    request: &ListRequest,
    machine: Option<&MachineFilter>,
    children_output: impl FnOnce(&[ListEntry], &crate::cli::ChildrenRequest, bool, bool) -> Result<()>,
) -> Result<()> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    // a paired participant whose coordinator link failed answers from its own
    // daemon, which knows no other machine: its machine list is only itself, so
    // membership of the fleet is unknown, not "every listed machine is online".
    let coordinator_unreachable = machine.is_none()
        && client.is_local_daemon()
        && crate::federation::Network::load()?.is_some();
    let kind = "worker";
    // Ask only for the window this command actually renders. Without it the
    // owner sorted every archive it had ever written and parsed up to
    // `RECENTLY_CLOSED_LIMIT` of them, and `retain_requested_window` then threw
    // all but the newest thirty minutes away.
    let recent_exited = if request.include_exited {
        0
    } else {
        RECENTLY_CLOSED_LIMIT
    };
    let recent_exited_since_ms =
        (recent_exited > 0).then(|| session::now_ms().saturating_sub(closed_window_ms(request)));
    let path = match machine {
        Some(machine) if !machine.is_self => crate::commands::federated::machine_sessions_path(
            crate::commands::federated::MachineSessionsQuery {
                machine_id: &machine.id,
                ended: request.include_exited,
                recent_exited,
                recent_exited_since_ms,
                kind,
                since_ms: None,
                limit: None,
                model: None,
                session: None,
                closed_only: false,
            },
        )?,
        _ => {
            let mut path = format!(
                "/api/sessions?all=true&ended={}&recent_exited={recent_exited}&kind={kind}",
                request.include_exited,
            );
            if let Some(since_ms) = recent_exited_since_ms {
                path.push_str(&format!("&recent_exited_since_ms={since_ms}"));
            }
            path
        }
    };
    let direct_sessions = machine.is_some() || request.include_exited;
    let DaemonListInputs {
        machines: daemon_machines,
        projects,
        sessions: values,
        machine_archive_available,
        mut availability,
    } = fetch_daemon_list_inputs_with(
        direct_sessions,
        || known_machines(&client),
        || client.get_json("/api/projects"),
        || match machine {
            Some(machine) if !machine.is_self => match client.get_json_if_available(&path)? {
                Some(values) => Ok((values, true)),
                None => Ok((Vec::new(), false)),
            },
            _ => Ok((client.get_json(&path)?, true)),
        },
        |machines| {
            complete_machine_session_rows(
                &client,
                machines,
                kind,
                usize::MAX,
                recent_exited_since_ms,
            )
        },
    )?;
    let self_id = authorization::current_session();
    let mut entries = Vec::new();
    for value in values {
        let record: SessionRecord = serde_json::from_value(value.clone())?;
        if !display_record(&record, request) {
            continue;
        }
        if let Some(machine) = machine
            && !machine_matches(record.machine_id.as_deref(), machine)
        {
            continue;
        }
        // `--scope` combines with `--all` and `--machine` (exact match, the
        // same semantics the server applies to its scope query). Without
        // this `--machine X --scope S` silently showed every scope on X.
        if let Some(scope) = request.scope.as_deref()
            && record.scope != scope
        {
            continue;
        }
        let live = value
            .get("live")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| session::is_record_live(&record));
        let mut entry = build_entry(&record, session::now_ms(), live, self_id.as_deref());
        entry.lifecycle_cause = value
            .get("lifecycle_cause")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(entry.lifecycle_cause);
        entries.push(entry);
    }
    if machine.is_none() && !request.include_exited {
        let mut positions: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut unique: Vec<ListEntry> = Vec::with_capacity(entries.len());
        for entry in entries.drain(..) {
            if let Some(&index) = positions.get(&entry.id) {
                let previous = &mut unique[index];
                if previous.live == Some(true)
                    && entry.live == Some(true)
                    && previous.machine_id != entry.machine_id
                {
                    let error = format!("session `{}` is live on multiple machines", entry.id);
                    for machine_id in [&previous.machine_id, &entry.machine_id]
                        .into_iter()
                        .flatten()
                    {
                        availability.insert(machine_id.clone(), Some(error.clone()));
                    }
                }
                if entry.live == Some(true) && previous.live != Some(true)
                    || entry.live == previous.live && entry.exited_at_ms > previous.exited_at_ms
                {
                    *previous = entry;
                }
            } else {
                positions.insert(entry.id.clone(), unique.len());
                unique.push(entry);
            }
        }
        entries = unique;
    }
    retain_requested_window(
        &mut entries,
        request.include_exited,
        closed_window_ms(request),
        session::now_ms(),
    );
    assign_project_names(&mut entries, &projects);
    retain_preview_filter(&mut entries, request);
    condense_workflow_entries(&mut entries, request.internal);
    sort_entries_for_list(&mut entries);

    let mut machines = daemon_machines
        .into_iter()
        .filter(|candidate| {
            machine
                .map(|filter| candidate.machine_id == filter.id)
                .unwrap_or(true)
        })
        .map(|candidate| {
            let error = availability.get(&candidate.machine_id).cloned().flatten();
            let mut status = machine_list_status(
                candidate,
                &entries,
                (machine_archive_available || machine.is_none()) && error.is_none(),
                // Full archive listings still use the bounded live mirror.
                machine.is_none() && request.include_exited,
            );
            if error.is_some() {
                status.error = error;
            }
            status
        })
        .collect::<Vec<_>>();
    if let Some(machine) = machine
        && machines.is_empty()
    {
        anyhow::bail!(
            "machine `{}` ({}) is known on disk but missing from the running daemon's machine list",
            machine.label,
            machine.id
        );
    }
    machines.sort_by(|left, right| left.label.cmp(&right.label));
    // Without the cloud projection this view is only as complete as the rows
    // the answering daemon holds, and a peer counted out of its live mirror is
    // a floor, not a count. Both make the fleet view partial.
    let complete = !coordinator_unreachable
        && machines
            .iter()
            .all(|machine| machine.status == "online" && !machine.count_is_lower_bound);

    if let Some(children) = &request.children {
        stamp_machine_labels(&mut entries, &machines);
        return children_output(&entries, children, complete, request.json);
    }
    if request.json {
        stamp_machine_labels(&mut entries, &machines);
        println!(
            "{}",
            serde_json::to_string_pretty(&FleetListResponse {
                complete,
                fleet: serde_json::json!({
                    "complete": complete,
                    "membership_source": "local_daemon",
                    "machines": [],
                    "error": coordinator_unreachable.then_some(COORDINATOR_UNREACHABLE),
                }),
                machines,
                sessions: entries,
            })?
        );
        return Ok(());
    }

    if coordinator_unreachable {
        println!("fleet view incomplete: {COORDINATOR_UNREACHABLE}");
    }
    let mirrored = machines
        .iter()
        .filter(|machine| machine.count_is_lower_bound)
        .map(|machine| machine.label.as_str())
        .collect::<Vec<_>>();
    if !mirrored.is_empty() {
        println!(
            "fleet view incomplete: peer counts come from this daemon's bounded live mirror, so `+` means at least and `-` means not observed ({}); `--machine <name>` asks that machine directly",
            mirrored.join(", "),
        );
    }
    for machine in machines
        .iter()
        .filter(|machine| machine.status == "unavailable" || machine.status == "unreachable")
    {
        println!(
            "fleet view incomplete: {}: {}",
            machine.label,
            machine.error.as_deref().unwrap_or("unavailable")
        );
    }
    println!("{:<16} {:<12} {:>8}  role", "machine", "status", "sessions");
    for machine in machine_display_order(&machines) {
        println!(
            "{:<16} {:<12} {:>8}  {}",
            truncate(&machine.label, 16),
            machine.status,
            machine
                .session_count
                .map(|count| if machine.count_is_lower_bound {
                    format!("{count}+")
                } else {
                    count.to_string()
                })
                .unwrap_or_else(|| "-".to_string()),
            machine.role,
        );
    }

    if entries.is_empty() {
        println!();
        match machine {
            Some(machine)
                if machines
                    .iter()
                    .any(|status| status.machine_id == machine.id && status.status != "online") =>
            {
                let status = machines
                    .iter()
                    .find(|status| status.machine_id == machine.id)
                    .expect("selected machine status");
                println!(
                    "sessions unavailable: machine `{}`: {}",
                    machine.label,
                    status.error.as_deref().unwrap_or("unknown error")
                )
            }
            Some(machine) => {
                println!("no Team Machine sessions on machine `{}`", machine.label)
            }
            None => println!("no Team Machine sessions"),
        }
        return Ok(());
    }
    println!();
    print_entries(
        &entries,
        request.wide,
        Some(&machines),
        request.all && machine.is_none(),
    );
    Ok(())
}

pub(crate) fn known_machines(
    client: &crate::commands::federated::DaemonClient,
) -> Result<Vec<DaemonMachine>> {
    known_machines_with_timeout(client, None)
}

pub(crate) fn known_machines_with_timeout(
    client: &crate::commands::federated::DaemonClient,
    timeout: Option<std::time::Duration>,
) -> Result<Vec<DaemonMachine>> {
    let mut daemon_machines: Vec<DaemonMachine> = match timeout {
        Some(timeout) => client.get_json_with_timeout("/api/machines", timeout)?,
        None => client.get_json("/api/machines")?,
    };
    // `role` describes the machine RELATIVE TO THE DAEMON THAT ANSWERED, and on a
    // participant that daemon is the coordinator (`DaemonClient::load_fleet`), which
    // reports itself as "self". Every reader below means "the machine this CLI is
    // running on" instead: it picks the row rendered `local`, sorts it first, and
    // attributes sessions carrying no machine_id stamp to it. Taking the responder's
    // word for that showed the coordinator as `self` on every participant and filed
    // this machine's own unstamped sessions under the coordinator. Re-derive it from
    // the local machine identity, which is the only authority on who we are.
    let local_machine_id = crate::machine::Machine::load_or_init()?.id().to_string();
    for machine in &mut daemon_machines {
        machine.role = if machine.machine_id == local_machine_id {
            "self"
        } else {
            "peer"
        }
        .to_string();
    }
    if !crate::cloud_outbox::reads_fleet_projection() {
        for peer in crate::federation::PeerRecord::load_all()? {
            if daemon_machines
                .iter()
                .all(|machine| machine.machine_id != peer.machine_id)
            {
                daemon_machines.push(DaemonMachine {
                    machine_id: peer.machine_id,
                    label: peer.label,
                    restarting: false,
                    online: false,
                    last_seen_ms: 0,
                    role: "peer".to_string(),
                    projection_state: None,
                    load: None,
                });
            }
        }
    }
    Ok(daemon_machines)
}

pub(crate) fn known_machines_for_spawn(
    client: &crate::commands::federated::DaemonClient,
    timeout: Option<std::time::Duration>,
) -> Result<Vec<DaemonMachine>> {
    let mut machines = known_machines_with_timeout(client, timeout)?;
    // A route-only participant has signed membership but no replicated fleet
    // rows; labels are still needed to enforce the target's launch policy.
    if client.is_local_daemon()
        && !crate::cloud_outbox::reads_fleet_projection()
        && crate::commands::cloud_writer::command_transport_available()
        && crate::federation::Network::load()?.is_some()
        && let Some(membership) = crate::cloud_fleet::local_verified_membership()?
    {
        for member in membership.snapshot.machines {
            if member.state != crate::cloud_fleet::FleetMembershipState::Active {
                continue;
            }
            let id = member.encryption_key.machine_id;
            if machines.iter().any(|machine| machine.machine_id == id) {
                continue;
            }
            let label = crate::fleet::machine_label(None, &id);
            if label == id {
                continue;
            }
            machines.push(DaemonMachine {
                machine_id: id,
                label,
                online: false,
                restarting: false,
                last_seen_ms: 0,
                role: "peer".to_string(),
                projection_state: Some(crate::fleet::ProjectionState::Missing),
                load: None,
            });
        }
    }
    Ok(machines)
}

/// `mirrored_peer`: this listing counted the machine's sessions out of the
/// answering daemon's live federation mirror rather than out of its own store.
/// The mirror carries live sessions only and stays deliberately small, so a
/// count taken from it is a floor. Reporting it as `online <n>` read as the
/// whole truth and sent the coordinator stopping sessions that were never in
/// the mirror; a mirrored peer says `mirror` and counts `<n>+`, and a peer the
/// mirror never mentioned counts nothing at all rather than zero.
fn machine_list_status(
    candidate: DaemonMachine,
    entries: &[ListEntry],
    archive_available: bool,
    mirrored_peer: bool,
) -> ListMachineStatus {
    let available = candidate.online && archive_available;
    let mirrored = mirrored_peer && candidate.role != "self" && available;
    let observed = entries
        .iter()
        .filter(|entry| entry.machine_id.as_deref() == Some(&candidate.machine_id))
        .count();
    let session_count = match (available, mirrored) {
        (false, _) => None,
        // no mirror rows at all is no evidence, and "0" is the one answer that
        // reads as evidence of absence.
        (true, true) if observed == 0 => None,
        (true, _) => Some(observed),
    };
    ListMachineStatus {
        machine_id: candidate.machine_id,
        label: candidate.label,
        status: if !candidate.online {
            "unreachable"
        } else if !archive_available {
            "unavailable"
        } else if mirrored {
            "mirror"
        } else {
            "online"
        }
        .to_string(),
        role: candidate.role,
        session_count,
        count_is_lower_bound: mirrored,
        error: if !candidate.online {
            Some("machine is not connected to this daemon".to_string())
        } else if !archive_available {
            Some("machine session archive is unavailable".to_string())
        } else if mirrored && observed == 0 {
            Some(
                "this machine's sessions are not in the live mirror; its real count is unknown here"
                    .to_string(),
            )
        } else if mirrored {
            Some("counted from the live mirror; the real count is at least this".to_string())
        } else {
            None
        },
    }
}

fn one_line(value: &str) -> String {
    let single: String = value
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = collapse_whitespace(&single);
    truncate(&collapsed, 72)
}

fn display_slug(
    stable_slug: Option<&str>,
    latest_summary: Option<&SummaryPreview>,
) -> Option<String> {
    stable_slug
        .and_then(nonempty)
        .or_else(|| latest_summary.and_then(|summary| nonempty(summary.slug.as_str())))
        .map(str::to_string)
}

fn nonempty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn label_with_self(label: &str, is_current_session: bool) -> String {
    if is_current_session {
        format!("Your session - {label}")
    } else {
        label.to_string()
    }
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_space = false;
    for ch in input.chars() {
        if ch == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
            out.push(' ');
        } else {
            last_space = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

use super::format_age;

mod children;

#[cfg(test)]
mod tests {
    use super::{
        DaemonMachine, build_entry, list_entry, machine_list_status, project_entry_for_actor,
    };
    use crate::chunks::SummaryPreview;

    use crate::session::{self, SessionKind};

    fn test_record(id: &str, kind: SessionKind) -> session::SessionRecord {
        let mut record: session::SessionRecord = serde_json::from_str(&format!(
            r#"{{
                "id": "{id}",
                "pid": 1,
                "command": ["claude"],
                "cwd": "/tmp/proj",
                "scope": "proj",
                "harness": "claude",
                "state": "running",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "socket_path": "/tmp/{id}.sock",
                "pty_log_path": "/tmp/{id}.pty.log",
                "events_path": "/tmp/{id}.events.jsonl",
                "summary_path": "/tmp/{id}.md"
            }}"#
        ))
        .expect("record");
        record.kind = kind;
        record
    }

    #[test]
    fn list_projection_distinguishes_authority_and_exposes_backend_without_secrets() {
        {
            let mut record = test_record("p-sibling", SessionKind::Worker);
            record.title = Some("private task".to_string());
            record.slug = Some("private-task".to_string());
            record.harness_session_id = Some("provider-secret-id".to_string());
            record.latest_summary = Some(SummaryPreview {
                headline: "private summary".to_string(),
                ..Default::default()
            });
            let now = crate::session::now_ms();
            let mut entry = build_entry(&record, now, true, None);
            let actor = crate::authorization::Actor {
                reply_source_session: None,
                claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
                permission_profile: None,
                large_model: false,
                kind: crate::authorization::ActorKind::AgentSession,
                id: "p-worker".to_string(),
                grants: Vec::new(),
                issued_at_ms: now,
                expires_at_ms: now + 1_000,
                machine_id: None,
                project_id: None,
                parent_id: Some("p-parent".to_string()),
                team_run_id: None,
            };

            project_entry_for_actor(&actor, &record, &mut entry);

            assert_eq!(entry.id, "p-sibling");
            assert_eq!(entry.state, "running");
            assert!(entry.agent.is_none());
            assert!(entry.permissions.is_none());
            assert!(entry.command.is_empty());
            assert!(entry.cwd.is_empty());
            assert!(entry.title.is_none());
            assert!(entry.slug.is_none());
            assert!(entry.harness_session_id.is_none());
            assert!(entry.latest_summary.is_none());
        }

        {
            use crate::authorization::{Actor, ActorKind};
            use crate::commands::session_settings::{
                self, SessionSettings, SessionSettingsRequest,
            };
            use crate::config_engine::OptionValue;
            use crate::control::ControlMessage;
            use serde_json::json;
            use std::io::{BufRead, BufReader, Write};
            use std::os::unix::net::{UnixListener, UnixStream};

            let (_env, home) = crate::test_env::EnvGuard::isolated_home();
            let runners = home.join("config/runners");
            std::fs::create_dir(&runners).unwrap();
            std::fs::write(
                runners.join("fixture.yaml"),
                r#"schema: 1
adapter: codex
command: [codex]
mode: control
capture_provider_raw: false
presentation: { label: Fixture }
options:
  service-tier:
    type: enum
    label: Service tier
    values:
      - { value: default, label: Default }
      - { value: fast, label: Fast }
      - { value: ultrafast, label: Ultrafast }
"#,
            )
            .unwrap();
            let now = session::now_ms();
            let actor = Actor::unprivileged(ActorKind::LocalCli, "fixture", now);
            let mut record = test_record("s123", SessionKind::Worker);
            record.harness = crate::harness::Harness::Codex;
            record.command = vec![
                "codex".into(),
                "-c".into(),
                r#"service_tier="default""#.into(),
            ];
            record.cwd = home.path().display().to_string();
            record.wrapper_protocol_version = Some(session::WRAPPER_PROTOCOL_LIVE_SETTINGS);
            let paths = crate::paths::session_record_paths(&record.scope, &record.id).unwrap();
            record.socket_path = paths.socket;
            record.pty_log_path = paths.pty_log;
            record.events_path = paths.events;
            record.summary_path = paths.summary;
            record
                .runner_options
                .insert("service-tier".into(), OptionValue::String("default".into()));
            session::write_record(&record).unwrap();

            let listener = UnixListener::bind(&record.socket_path).unwrap();
            let control = std::thread::spawn(move || {
                let mut updates = Vec::new();
                for stream in listener.incoming() {
                    let mut stream = BufReader::new(stream.unwrap());
                    let mut line = String::new();
                    if stream.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                    if let ControlMessage::UpdateSettings { service_tier, .. } =
                        serde_json::from_str(&line).unwrap()
                    {
                        updates.push(service_tier.unwrap());
                    }
                    stream.get_mut().write_all(b"ok\n").unwrap();
                }
                updates
            });

            for (previous, tier) in [("default", "fast"), ("fast", "ultrafast")] {
                session_settings::apply(
                    &record.id,
                    SessionSettings::Runner(SessionSettingsRequest {
                        runner: "fixture".into(),
                        options: [("service-tier".into(), OptionValue::String(tier.into()))].into(),
                    }),
                    &actor,
                )
                .unwrap();
                let current = session::load_record(&record.id).unwrap();
                let row = serde_json::to_value(list_entry(&current, now, None, true)).unwrap();
                assert_eq!(row["live"], true);
                assert_eq!(row["runner_options"], json!({ "service-tier": tier }));
                assert_eq!(row["command"], json!(record.command));
                let cause = row["lifecycle_cause"].as_str().unwrap();
                assert!(
                    cause.contains(&format!("service-tier {previous} -> {tier}")),
                    "{cause}"
                );
            }

            drop(UnixStream::connect(&record.socket_path).unwrap());
            assert_eq!(control.join().unwrap(), ["fast", "ultrafast"]);
        }

        {
            // native Claude keeps its genuine identity.
            let mut native = test_record("p-native", SessionKind::Worker);
            native.model = Some("claude-opus-4-8".into());
            let native = build_entry(&native, 100, true, None);
            assert_eq!(native.backend_provider, "claude");
            assert_eq!(native.backend_model.as_deref(), Some("claude-opus-4-8"));
            assert!(
                serde_json::to_value(&native)
                    .unwrap()
                    .get("account_ref")
                    .is_none()
            );

            // Muse through the Claude harness reports its configured backend.
            let mut muse = test_record("p-muse", SessionKind::Worker);
            muse.model = Some("muse-spark-1.3-contributor".into());
            muse.runner = Some("muse".into());
            muse.runner_schema = Some(backend_test_schema("meta", "Muse"));
            let mut receipt = backend_test_receipt("meta", "muse", "muse-spark-1.3-contributor");
            receipt.account_ref = Some("studio".into());
            muse.launch_receipt = Some(receipt);
            let muse = build_entry(&muse, 100, true, None);
            assert_eq!(muse.harness, "claude");
            assert_eq!(muse.backend_provider, "meta");
            assert_eq!(
                serde_json::to_value(&muse).unwrap()["account_ref"],
                "studio"
            );
            assert_eq!(
                muse.backend_model.as_deref(),
                Some("muse-spark-1.3-contributor")
            );

            // DeepSeek through its Claude-compatible endpoint reports DeepSeek.
            let mut ds = test_record("p-ds", SessionKind::Worker);
            ds.model = Some("deepseek-v4-flash".into());
            ds.runner = Some("claudedsf".into());
            ds.runner_schema = Some(backend_test_schema("deepseek", "DeepSeek"));
            ds.launch_receipt = Some(backend_test_receipt(
                "deepseek",
                "claudedsf",
                "deepseek-v4-flash",
            ));
            let ds = build_entry(&ds, 100, true, None);
            assert_eq!(ds.backend_provider, "deepseek");
            assert_eq!(ds.backend_model.as_deref(), Some("deepseek-v4-flash"));

            // mismatch control: harness branding alone cannot tell the redirected
            // sessions apart from native Claude, but the backend fields can.
            assert_eq!(muse.harness, native.harness);
            assert_ne!(muse.backend_provider, native.backend_provider);
            assert_ne!(ds.backend_provider, native.backend_provider);

            // backend identity carries no secrets.
            let json = serde_json::to_string(&ds).expect("serialize list entry");
            assert!(!json.contains("never-render-this-secret"), "{json}");
        }

        {
            let entry = |id: &str, machine_id: &str| {
                let mut entry = build_entry(&test_record(id, SessionKind::Worker), 100, true, None);
                entry.machine_id = Some(machine_id.into());
                entry
            };
            let entries = vec![
                entry("ab-one", "mc-air"),
                entry("ab-two", "mc-air"),
                entry("ab-self", "mc-local"),
            ];
            let peer = |machine_id: &str| DaemonMachine {
                machine_id: machine_id.into(),
                label: machine_id.into(),
                restarting: false,
                online: true,
                last_seen_ms: 0,
                role: "peer".into(),
                projection_state: None,
                load: None,
            };

            // fleet-wide: a peer's rows came out of the bounded live mirror, so the
            // count is a floor and an empty mirror is no evidence at all.
            let mirrored = machine_list_status(peer("mc-air"), &entries, true, true);
            assert_eq!(mirrored.status, "mirror");
            assert_eq!(mirrored.session_count, Some(2));
            assert!(mirrored.count_is_lower_bound);
            let unobserved = machine_list_status(peer("mc-quiet"), &entries, true, true);
            assert_eq!(unobserved.status, "mirror");
            assert_eq!(unobserved.session_count, None);
            assert!(unobserved.error.is_some());

            // `--machine` asks the owner, whose own store is authoritative.
            let asked = machine_list_status(peer("mc-air"), &entries, true, false);
            assert_eq!(asked.status, "online");
            assert_eq!(asked.session_count, Some(2));
            assert!(!asked.count_is_lower_bound);

            // this machine's own rows are never mirrored, empty or not.
            let local = machine_list_status(
                DaemonMachine {
                    machine_id: "mc-local".into(),
                    label: "primary-128".into(),
                    restarting: false,
                    online: true,
                    last_seen_ms: 0,
                    role: "self".into(),
                    projection_state: None,
                    load: None,
                },
                &entries,
                true,
                true,
            );
            assert_eq!(local.status, "online");
            assert_eq!(local.session_count, Some(1));
            assert!(!local.count_is_lower_bound);
        }

        {
            use crate::fleet::{Liveness, LivenessSource, LivenessState};

            fn leased_entry(state: &str, lease: LivenessState) -> super::ListEntry {
                let record = test_record("ab-stale", SessionKind::Worker);
                let mut entry = build_entry(&record, 100, true, None);
                entry.state = state.to_string();
                entry.liveness = Some(Liveness {
                    source: LivenessSource::CloudLease,
                    state: lease,
                    observed_at_ms: Some(50),
                    age_ms: Some(50),
                    interval_ms: None,
                    projection_complete: false,
                });
                entry
            }

            let mut stale = leased_entry("running", LivenessState::Stale);
            super::apply_cloud_lease_state(&mut stale);
            assert_eq!(stale.state, "stale");
            // a stale writer row is unknown, never dead: owner checks read
            // `live: false` as session death.
            assert_eq!(stale.live, None);
            // unknown stays explicit on the wire (`null`), never false.
            assert!(serde_json::to_value(&stale).expect("entry json")["live"].is_null());

            // an expired lease is still just a stalled writer: same stale
            // rendering as above, never session `expired` (t-mv7top3o-1fxb0).
            let mut expired = leased_entry("idle", LivenessState::Expired);
            super::apply_cloud_lease_state(&mut expired);
            assert_eq!(expired.state, "stale");
            assert_eq!(expired.live, None);

            // an errored outcome stays visible, but reachability still goes
            // unknown under a stale lease: the process may sit at its prompt.
            let mut errored = leased_entry("errored", LivenessState::Stale);
            super::apply_cloud_lease_state(&mut errored);
            assert_eq!(errored.state, "errored");
            assert_eq!(errored.live, None);

            let mut fresh = leased_entry("running", LivenessState::Fresh);
            super::apply_cloud_lease_state(&mut fresh);
            assert_eq!(fresh.state, "running");
            assert_eq!(fresh.live, Some(true));

            // a stale exit is still an exit.
            let mut exited = leased_entry("exited", LivenessState::Expired);
            super::apply_cloud_lease_state(&mut exited);
            assert_eq!(exited.state, "exited");

            // local socket rows and rows without lease evidence are untouched.
            let mut local = leased_entry("running", LivenessState::Stale);
            local.liveness.as_mut().expect("liveness").source = LivenessSource::LocalSocket;
            super::apply_cloud_lease_state(&mut local);
            assert_eq!(local.state, "running");
            assert_eq!(local.live, Some(true));

            let record = test_record("ab-live", SessionKind::Worker);
            let mut no_lease = build_entry(&record, 100, true, None);
            no_lease.liveness = None;
            super::apply_cloud_lease_state(&mut no_lease);
            assert_eq!(no_lease.state, "running");
        }

        {
            use crate::fleet::{Liveness, LivenessSource, LivenessState};

            fn lease(state: LivenessState) -> Liveness {
                Liveness {
                    source: LivenessSource::CloudLease,
                    state,
                    observed_at_ms: Some(50),
                    age_ms: Some(50),
                    interval_ms: None,
                    projection_complete: false,
                }
            }

            use crate::state::State::{Exited, Running};

            // stale and expired leases are unknown whatever the wire flag says.
            for wire in [Some(true), Some(false), None] {
                assert_eq!(
                    super::cloud_session_live(wire, Some(&lease(LivenessState::Stale)), Running),
                    None,
                    "stale lease with wire {wire:?} must be unknown"
                );
                assert_eq!(
                    super::cloud_session_live(wire, Some(&lease(LivenessState::Expired)), Running),
                    None,
                    "expired lease with wire {wire:?} must be unknown"
                );
            }

            // a fresh lease confirms the row: live stays live, dead stays dead.
            assert_eq!(
                super::cloud_session_live(Some(true), Some(&lease(LivenessState::Fresh)), Running),
                Some(true)
            );
            assert_eq!(
                super::cloud_session_live(Some(false), Some(&lease(LivenessState::Fresh)), Running),
                Some(false)
            );
            // fresh evidence with nothing on the wire stays unknown, not dead.
            assert_eq!(
                super::cloud_session_live(None, Some(&lease(LivenessState::Fresh)), Running),
                None
            );

            // a dead lease confirms death but never buries a live row.
            assert_eq!(
                super::cloud_session_live(Some(false), Some(&lease(LivenessState::Dead)), Running),
                Some(false)
            );
            assert_eq!(
                super::cloud_session_live(Some(true), Some(&lease(LivenessState::Dead)), Running),
                None
            );

            // an authoritative exit is dead under any lease.
            for lease_state in [
                LivenessState::Fresh,
                LivenessState::Stale,
                LivenessState::Expired,
                LivenessState::Dead,
            ] {
                assert_eq!(
                    super::cloud_session_live(Some(true), Some(&lease(lease_state)), Exited),
                    Some(false),
                    "exited record with {lease_state:?} lease must stay dead"
                );
            }

            // no lease evidence at all is unknown, never false.
            assert_eq!(super::cloud_session_live(Some(false), None, Running), None);
            assert_eq!(super::cloud_session_live(None, None, Running), None);
            // ...but an exit without lease evidence is still an exit.
            assert_eq!(
                super::cloud_session_live(Some(true), None, Exited),
                Some(false)
            );

            // local socket truth passes through untouched.
            let local = Liveness {
                source: LivenessSource::LocalSocket,
                ..lease(LivenessState::Stale)
            };
            assert_eq!(
                super::cloud_session_live(Some(true), Some(&local), Running),
                Some(true)
            );
            assert_eq!(
                super::cloud_session_live(Some(false), Some(&local), Running),
                Some(false)
            );
        }

        {
            let machine_a: DaemonMachine = serde_json::from_value(serde_json::json!({
                "machine_id": "mc-a",
                "label": "alpha",
                "online": true,
                "role": "peer"
            }))
            .unwrap();
            let machine_b: DaemonMachine = serde_json::from_value(serde_json::json!({
                "machine_id": "mc-b",
                "label": "beta",
                "online": false,
                "role": "peer"
            }))
            .unwrap();

            let (tx, rx) = std::sync::mpsc::channel();
            let super::DaemonListInputs {
                machines,
                projects,
                sessions: values,
                machine_archive_available: archive_ok,
                availability,
            } = super::fetch_daemon_list_inputs_with(
                false,
                || Ok(vec![machine_a.clone(), machine_b.clone()]),
                move || {
                    rx.recv_timeout(std::time::Duration::from_secs(2))?;
                    Ok(Vec::new())
                },
                || unreachable!("direct sessions closure not called"),
                |machines| {
                    tx.send(()).unwrap();
                    assert_eq!(machines.len(), 2);
                    vec![
                        Ok(vec![serde_json::json!({"id": "s1"})]),
                        Err(anyhow::anyhow!("peer offline")),
                    ]
                },
            )
            .unwrap();
            assert_eq!(machines.len(), 2);
            assert!(projects.is_empty());
            assert!(archive_ok);
            assert_eq!(values, vec![serde_json::json!({"id": "s1"})]);
            assert_eq!(availability.get("mc-a"), Some(&None));
            assert!(
                availability
                    .get("mc-b")
                    .and_then(|v| v.as_ref())
                    .is_some_and(|msg| msg.contains("peer offline"))
            );

            let super::DaemonListInputs {
                machines,
                sessions: values,
                machine_archive_available: archive_ok,
                availability,
                ..
            } = super::fetch_daemon_list_inputs_with(
                true,
                || Ok(vec![machine_a]),
                || Ok(Vec::new()),
                || Ok((vec![serde_json::json!({"id": "s2"})], true)),
                |_| unreachable!("complete machine closure not called"),
            )
            .unwrap();
            assert_eq!(machines.len(), 1);
            assert_eq!(values, vec![serde_json::json!({"id": "s2"})]);
            assert!(archive_ok);
            assert!(availability.is_empty());
        }
    }

    fn backend_test_receipt(
        provider_id: &str,
        runner_id: &str,
        model: &str,
    ) -> crate::config_engine::LaunchReceipt {
        crate::config_engine::LaunchReceipt {
            lane_task: None,
            task_id: None,
            compact_at: None,
            schema: 1,
            route_id: format!("route-{runner_id}"),
            machine_id: "mc-test".to_string(),
            project_id: None,
            catalog_revision: "rev".to_string(),
            capability_revision: "rev".to_string(),
            harness_descriptor_revision: "rev".to_string(),
            provider_id: provider_id.to_string(),
            runner_id: runner_id.to_string(),
            harness: "claude".to_string(),
            transport_kind: "pty".to_string(),
            account_ref: None,
            permission_set: None,
            model_permission_floor: None,
            model: Some(model.to_string()),
            effort: None,
            reasoning: None,
            compaction: None,
            mode: "control".to_string(),
            sandbox: None,
            mcp_policy: None,
            attachment_policy: None,
            support_snapshot: std::collections::BTreeMap::new(),
            descriptor_hash: "rev".to_string(),
            resolved_at_ms: 1,
            usage: None,
            cost_usd: None,
            budget: None,
            runner_group: None,
            selection: None,
            contributor_repo: None,
            effort_is_explicit: None,
        }
    }

    fn backend_test_schema(
        provider: &str,
        label: &str,
    ) -> crate::config_engine::ResolvedRunnerSchema {
        crate::config_engine::ResolvedRunnerSchema {
            presentation: crate::config_engine::RunnerPresentation {
                provider: Some(provider.to_string()),
                label: label.to_string(),
                description: None,
                icon: None,
                create_session: true,
            },
            options: std::collections::BTreeMap::new(),
        }
    }
}
