use super::truncate;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::chunks::SummaryPreview;
use crate::cli::HistoryRequest;
use crate::external_codex;
use crate::scope;
use crate::session::{self, ScopeFilter};
use crate::timeutil;

#[derive(Serialize)]
struct HistoryEntry {
    session_id: String,
    is_current_session: bool,
    source: String,
    machine_id: Option<String>,
    state: String,
    harness: String,
    scope: String,
    cwd: String,
    started_at_ms: u64,
    started: String,
    ended_at_ms: Option<u64>,
    terminal_detached_at_ms: Option<u64>,
    #[serde(skip)]
    sort_at_ms: u64,
    ended: Option<String>,
    duration_ms: Option<u64>,
    exit_code: Option<i32>,
    native_session_id: Option<String>,
    title: Option<String>,
    summary_headline: Option<String>,
    latest_summary: Option<SummaryPreview>,
    pty_history_reaped: Option<crate::retention::PtyReapedMarker>,
    command: Vec<String>,
}

#[derive(Deserialize)]
struct DaemonSessionView {
    #[serde(flatten)]
    record: session::SessionRecord,
    live: bool,
}

#[derive(Deserialize)]
struct DaemonHistoryPage {
    snapshot: Option<String>,
    total: usize,
    sessions: Vec<DaemonSessionView>,
    next_offset: Option<usize>,
}

pub fn run(request: HistoryRequest) -> Result<i32> {
    let cwd = std::env::current_dir().ok();
    let implicit_project =
        request.machine.is_none() && !request.all_scopes && request.scope.is_none();
    let project_root = implicit_project
        .then(|| cwd.as_deref().map(scope::project_root))
        .flatten();
    let default_scope = cwd.as_deref().map(scope::project_name);
    let scope_filter = if request.all_scopes || request.machine.is_some() {
        None
    } else {
        request.scope.clone().or(default_scope)
    };
    let cutoff = request
        .since
        .as_deref()
        .map(|since| timeutil::parse_since_cutoff_ms(since, session::now_ms()))
        .transpose()?;
    let deadline = Some(std::time::Instant::now() + std::time::Duration::from_millis(1500));
    let codex_cutoff = cutoff.or_else(|| {
        (request.limit > 0).then(|| session::now_ms().saturating_sub(14 * 86_400 * 1000))
    });
    let claimed_native_ids =
        external_codex::claimed_native_ids_by_team_machine_id(codex_cutoff, deadline)?;
    let self_id = crate::authorization::current_session();
    let mut entries = Vec::new();
    let mut daemon_total = None;
    let mut daemon_entries = 0;

    let machine_id = request
        .machine
        .as_deref()
        .map(crate::commands::federated::resolve_machine_id)
        .transpose()?
        .flatten();
    if request.machine.is_some() && machine_id.is_none() {
        anyhow::bail!(
            "no federated machine matches `--machine {}`",
            request.machine.as_deref().unwrap_or_default()
        );
    }
    let used_daemon = if request.machine.is_some() || request.all_scopes {
        let client = crate::commands::federated::DaemonClient::load_fleet()?;
        let machines = if let Some(id) = machine_id.as_deref() {
            vec![(
                id.to_string(),
                request.machine.clone().unwrap_or_else(|| id.to_string()),
            )]
        } else {
            crate::commands::list::known_machines(&client)?
                .into_iter()
                .map(|machine| (machine.machine_id, machine.label))
                .collect()
        };
        let responses = std::thread::scope(|scope| {
            let handles = machines
                .iter()
                .map(|(id, _)| {
                    let client = &client;
                    let request = &request;
                    scope.spawn(move || daemon_history_records(client, id, request, cutoff))
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|handle| handle.join())
                .collect::<Vec<_>>()
        });
        let mut total = 0usize;
        for ((_, label), response) in machines.into_iter().zip(responses) {
            let (records, machine_total) = response
                .map_err(|_| anyhow::anyhow!("history for `{label}` failed"))?
                .with_context(|| format!("history for `{label}` is unavailable"))?;
            total = total.saturating_add(machine_total);
            for view in records {
                push_record_entry(
                    &mut entries,
                    view.record,
                    cutoff,
                    &claimed_native_ids,
                    self_id.as_deref(),
                    Some(view.live),
                );
            }
        }
        daemon_total = Some(total);
        daemon_entries = entries.len();
        true
    } else {
        false
    };

    if !used_daemon {
        let mut records = if let Some(cwd) = cwd.as_deref().filter(|_| implicit_project) {
            let mut records = session::list_project_records(cwd, false)?;
            records.extend(session::list_recent_project_exited_records(
                cwd,
                if request.limit == 0 {
                    usize::MAX
                } else {
                    request.limit
                },
                cutoff,
                |record| should_show_record(record, &request),
            )?);
            records
        } else {
            session::list_records(ScopeFilter {
                scope: scope_filter.as_deref(),
                all_scopes: request.all_scopes,
                include_exited: true,
            })?
        };
        for record in records.drain(..) {
            if !should_show_record(&record, &request) {
                continue;
            }
            push_record_entry(
                &mut entries,
                record,
                cutoff,
                &claimed_native_ids,
                self_id.as_deref(),
                None,
            );
        }
    }

    if request.machine.is_none() {
        for session in external_codex::list(external_codex::ListOptions {
            scope: scope_filter.as_deref(),
            all_scopes: request.all_scopes,
            project_root: project_root.as_deref(),
            since_ms: cutoff,
            limit: (request.limit > 0).then_some(request.limit),
            deadline,
        })? {
            if request.model.as_deref().is_some_and(|model| {
                !session
                    .model
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .contains(&model.to_ascii_lowercase())
            }) {
                continue;
            }
            entries.push(HistoryEntry {
                session_id: session.id,
                is_current_session: false,
                source: "codex_native".to_string(),
                machine_id: None,
                state: "external".to_string(),
                harness: "codex*".to_string(),
                scope: session.scope,
                cwd: session.cwd,
                started_at_ms: session.started_at_ms,
                started: timeutil::format_timestamp_utc(session.started_at_ms),
                ended_at_ms: Some(session.updated_at_ms),
                terminal_detached_at_ms: None,
                sort_at_ms: session.updated_at_ms,
                ended: Some(timeutil::format_timestamp_utc(session.updated_at_ms)),
                duration_ms: Some(session.updated_at_ms.saturating_sub(session.started_at_ms)),
                exit_code: None,
                native_session_id: session.native_id,
                title: session.title,
                summary_headline: None,
                latest_summary: None,
                pty_history_reaped: None,
                command: vec![format!("codex native log {}", session.path.display())],
            });
        }
    }

    // Closing a long-running session moments ago is more relevant here than
    // merely having launched it long ago. This makes `history` the natural
    // recently-closed surface without adding another command.
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.sort_at_ms));
    let total_count = daemon_total
        .map(|total| total.saturating_add(entries.len().saturating_sub(daemon_entries)))
        .unwrap_or(entries.len());
    if request.limit > 0 && entries.len() > request.limit {
        entries.truncate(request.limit);
    }

    if request.json {
        // the same envelope as `tm list --all --json`; a machine that cannot
        // answer fails the read above, so a printed listing is complete.
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "complete": true,
                "total": total_count,
                "sessions": entries,
            }))?
        );
        return Ok(0);
    }

    if let Some(machine) = request.machine.as_deref() {
        println!(
            "history machine: `{machine}` ({})",
            machine_id.as_deref().unwrap_or("unknown")
        );
    } else if !request.all_scopes {
        println!(
            "history {}: `{}`{} (use --all for every project)",
            if implicit_project { "project" } else { "scope" },
            scope_filter.as_deref().unwrap_or("unknown"),
            if implicit_project {
                " (worktrees included)"
            } else {
                ""
            }
        );
    }

    if entries.is_empty() {
        println!("no archived sessions");
        return Ok(0);
    }

    println!(
        "{:<18} {:<10} {:<7} {:<17} {:>8}  {:<12}  {:>5}  topic",
        "session", "state", "agent", "started", "ran", "scope", "code"
    );
    for entry in &entries {
        let dur = entry
            .duration_ms
            .map(format_age)
            .unwrap_or_else(|| "-".to_string());
        let code = entry
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".to_string());
        let title = entry_topic_title(entry);
        let title = label_with_self(&title, entry.is_current_session);
        let title = if entry.pty_history_reaped.is_some() {
            format!("[PTY:REAPED] {title}")
        } else {
            title
        };
        println!(
            "{:<18} {:<10} {:<7} {:<17} {:>8}  {:<12}  {:>5}  {}",
            entry.session_id,
            entry.state,
            truncate(&entry.harness, 7),
            entry.started,
            dur,
            truncate(&entry.scope, 12),
            code,
            one_line(&title),
        );
    }
    if total_count > entries.len() {
        println!(
            "\n(showing {} of {total_count} sessions; pass -n {total_count} or -n 0 for all)",
            entries.len()
        );
    }
    Ok(0)
}

use super::format_age;

fn daemon_history_records(
    client: &crate::commands::federated::DaemonClient,
    machine_id: &str,
    request: &HistoryRequest,
    cutoff: Option<u64>,
) -> Result<(Vec<DaemonSessionView>, usize)> {
    let path = crate::commands::federated::machine_sessions_path(
        crate::commands::federated::MachineSessionsQuery {
            machine_id,
            ended: true,
            recent_exited: 0,
            recent_exited_since_ms: None,
            kind: "worker",
            since_ms: cutoff,
            limit: None,
            model: request.model.as_deref(),
            session: None,
            closed_only: false,
        },
    )?;
    let base = format!(
        "http://team-machine.invalid{}",
        path.replacen("/sessions?", "/history-page?", 1)
    );
    let mut records = Vec::new();
    let mut snapshot = None;
    let mut offset = 0usize;
    let mut total = None;
    loop {
        let mut url = reqwest::Url::parse(&base)?;
        let page_size = if request.limit == 0 {
            128
        } else {
            request.limit.saturating_sub(records.len()).min(128)
        };
        {
            let mut params = url.query_pairs_mut();
            params.append_pair("page_size", &page_size.to_string());
            params.append_pair("keep_snapshot", "true");
            if request.limit > 0 {
                params.append_pair("max_results", &request.limit.to_string());
            }
            params.append_pair("offset", &offset.to_string());
            if let Some(id) = snapshot.as_deref() {
                params.append_pair("snapshot", id);
            }
        }
        let path = format!("{}?{}", url.path(), url.query().unwrap_or_default());
        let page: DaemonHistoryPage =
            client.get_json_with_timeout(&path, std::time::Duration::from_secs(8))?;
        if total.is_some_and(|previous| previous != page.total) {
            anyhow::bail!("history snapshot changed between pages");
        }
        total = Some(page.total);
        let received = page.sessions.len();
        records.extend(page.sessions);
        if request.limit > 0 && records.len() >= request.limit {
            break;
        }
        match page.next_offset {
            Some(next) if next == offset + received && received > 0 => {
                offset = next;
                snapshot = Some(page.snapshot.context("history page omitted its snapshot")?);
            }
            None if records.len() == page.total => break,
            _ => anyhow::bail!("history page is incomplete"),
        }
    }
    Ok((records, total.unwrap_or(0)))
}

fn should_show_record(record: &session::SessionRecord, request: &HistoryRequest) -> bool {
    request.model.as_deref().is_none_or(|model| {
        record
            .model
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .contains(&model.to_ascii_lowercase())
    })
}

fn push_record_entry(
    entries: &mut Vec<HistoryEntry>,
    mut record: session::SessionRecord,
    cutoff: Option<u64>,
    claimed_native_ids: &std::collections::BTreeMap<String, String>,
    self_id: Option<&str>,
    owner_live: Option<bool>,
) {
    if cutoff.is_some_and(|cutoff| record_window_end(&record) < cutoff) {
        return;
    }
    let live = if let Some(live) = owner_live {
        live
    } else {
        session::enrich_latest_summary_read_only(&mut record);
        session::enrich_derived_from_events(&mut record);
        session::enrich_pty_retention(&mut record);
        session::is_record_live(&record)
    };
    let state = match (record.terminal_detached_at_ms, live) {
        (Some(_), true) => "detached".to_string(),
        (Some(_), false) => "closed".to_string(),
        _ => record.state.as_str().to_string(),
    };
    let latest_summary = record.latest_summary.clone();
    let summary_headline = latest_summary
        .as_ref()
        .map(|preview| preview.headline.clone());
    let native_session_id = record
        .harness_session_id
        .clone()
        .or_else(|| claimed_native_ids.get(&record.id).cloned());
    let duration_ms = match (record.exited_at_ms, record.started_at_ms) {
        (Some(end), start) if end >= start => Some(end - start),
        _ => None,
    };
    entries.push(HistoryEntry {
        session_id: record.id.clone(),
        is_current_session: self_id == Some(record.id.as_str()),
        source: "team-machine".to_string(),
        machine_id: record.machine_id.clone(),
        state,
        harness: record.harness.as_str().to_string(),
        scope: record.scope.clone(),
        cwd: record.cwd.clone(),
        started_at_ms: record.started_at_ms,
        started: timeutil::format_timestamp_utc(record.started_at_ms),
        ended_at_ms: record.exited_at_ms,
        terminal_detached_at_ms: record.terminal_detached_at_ms,
        sort_at_ms: record
            .terminal_detached_at_ms
            .or(record.exited_at_ms)
            .unwrap_or(record.last_state_change_ms.max(record.started_at_ms)),
        ended: record.exited_at_ms.map(timeutil::format_timestamp_utc),
        duration_ms,
        exit_code: record.exit_code,
        native_session_id,
        title: record.title.clone(),
        summary_headline,
        latest_summary,
        pty_history_reaped: record.pty_history_reaped.clone(),
        command: record.command.clone(),
    });
}

fn entry_topic_title(entry: &HistoryEntry) -> String {
    entry
        .title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
        .or(entry.summary_headline.as_deref())
        .map(str::to_string)
        .unwrap_or_else(|| crate::title::fallback_session_title(&entry.harness, &entry.session_id))
}

fn label_with_self(label: &str, is_current_session: bool) -> String {
    if is_current_session {
        format!("Your session - {label}")
    } else {
        label.to_string()
    }
}

fn one_line(value: &str) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate(&collapsed, 80)
}

fn record_window_end(record: &session::SessionRecord) -> u64 {
    record
        .exited_at_ms
        .unwrap_or(record.last_state_change_ms.max(record.started_at_ms))
}
