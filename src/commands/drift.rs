use std::collections::HashSet;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::cli::DriftRequest;
use crate::drift::{DriftSnapshot, WorktreeDrift};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MachineDriftError {
    pub machine_id: String,
    pub label: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetDriftResponse {
    pub complete: bool,
    pub queried_machines: Vec<String>,
    pub snapshots: Vec<DriftSnapshot>,
    pub errors: Vec<MachineDriftError>,
}

/// How long a machine-bound request waits for the owner's whole-machine scan.
/// It stays under the CLI's 120s client timeout so a slow owner comes back as
/// an incomplete receipt instead of a transport error with no output.
pub const OWNER_BUDGET: std::time::Duration = std::time::Duration::from_secs(90);

pub fn owner_budget_message() -> String {
    format!(
        "owner drift scan did not finish within {}s; status unknown. The scan covers every worktree on the owner; run `tm git drift --path <worktree>` on the owner for one worktree",
        OWNER_BUDGET.as_secs()
    )
}

pub fn run(request: DriftRequest) -> Result<i32> {
    // keep stdout a single response, including for --json.
    crate::worktree_lifecycle::report_phases_with(|phase| eprintln!("drift: {phase}..."));
    let mut response = if request.machine.is_some() || request.all_machines {
        let client = crate::commands::federated::DaemonClient::load_fleet()?;
        client.post_json::<_, FleetDriftResponse>("/api/drift", &request)?
    } else {
        let snapshot =
            crate::drift::scan_local_cached(&request.paths, request.path_limit, request.refresh)?;
        FleetDriftResponse {
            complete: snapshot.complete,
            queried_machines: vec![snapshot.machine_id.clone()],
            snapshots: vec![snapshot],
            errors: Vec::new(),
        }
    };
    filter_project(&mut response, request.project.as_deref());
    let drift_present = response
        .snapshots
        .iter()
        .flat_map(|snapshot| &snapshot.rows)
        .any(WorktreeDrift::has_drift);
    if request.json {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        render_text(&response, request.include_clean, &mut out)?;
    }
    Ok(if request.check && (!response.complete || drift_present) {
        1
    } else {
        0
    })
}

fn filter_project(response: &mut FleetDriftResponse, query: Option<&str>) {
    let Some(query) = query.map(str::trim).filter(|query| !query.is_empty()) else {
        return;
    };
    let query = query.to_ascii_lowercase();
    for snapshot in &mut response.snapshots {
        snapshot.rows.retain(|row| {
            row.project_id.to_ascii_lowercase().contains(&query)
                || row.project_name.to_ascii_lowercase().contains(&query)
                || row.path.to_ascii_lowercase().contains(&query)
        });
        snapshot.errors.retain(|error| {
            error
                .project_id
                .as_deref()
                .is_some_and(|id| id.to_ascii_lowercase().contains(&query))
                || error.path.to_ascii_lowercase().contains(&query)
        });
        snapshot.project_count = snapshot
            .rows
            .iter()
            .map(|row| row.project_id.as_str())
            .collect::<HashSet<_>>()
            .len();
        snapshot.worktree_count = snapshot.rows.len().saturating_add(snapshot.errors.len());
        snapshot.drifted_count = snapshot.rows.iter().filter(|row| row.has_drift()).count();
        snapshot.orphaned_count = snapshot.rows.iter().filter(|row| row.orphaned).count();
        snapshot.shared_count = snapshot.rows.iter().filter(|row| row.shared).count();
        snapshot.paths_truncated_count = snapshot
            .rows
            .iter()
            .filter(|row| row.paths_truncated)
            .count();
    }
}

fn render_text(
    response: &FleetDriftResponse,
    include_clean: bool,
    out: &mut impl std::io::Write,
) -> std::io::Result<()> {
    writeln!(
        out,
        "Git drift: {} machine(s){}",
        response.queried_machines.len(),
        if response.complete {
            ""
        } else {
            " [DRIFT:INCOMPLETE]"
        }
    )?;
    for snapshot in &response.snapshots {
        writeln!(
            out,
            "{} ({}) — {} worktree(s), {} drifted, {} ORPHANED, {} SHARED; scan_id={} computed={}",
            snapshot.machine_label,
            snapshot.machine_id,
            snapshot.worktree_count,
            snapshot.drifted_count,
            snapshot.orphaned_count,
            snapshot.shared_count,
            snapshot.scan_id,
            crate::timeutil::format_timestamp_utc(snapshot.computed_at_ms),
        )?;
        for row in snapshot
            .rows
            .iter()
            .filter(|row| include_clean || row.has_drift())
        {
            render_row(row, out)?;
        }
        for error in &snapshot.errors {
            writeln!(out, "  [DRIFT:INCOMPLETE] {} — {}", error.path, error.error)?;
        }
    }
    for error in &response.errors {
        writeln!(
            out,
            "[DRIFT:INCOMPLETE] {} ({}) — {}",
            error.label, error.machine_id, error.error
        )?;
    }
    Ok(())
}

/// Render a count that drift could not establish as `unknown` rather than
/// leaking `None`/`Some(0)`. This is the tool an agent reads before deleting a
/// worktree, so "unknown" has to say so in words — `Some(0)` invites reading a
/// real zero, and a bare `None` reads like nothing rather than like a gap.
fn count_or_unknown(count: Option<u32>) -> String {
    count.map_or_else(|| "unknown".to_string(), |count| count.to_string())
}

fn render_row(row: &WorktreeDrift, out: &mut impl std::io::Write) -> std::io::Result<()> {
    let mut flags = Vec::new();
    if row.orphaned {
        flags.push("ORPHANED");
    }
    if row.shared {
        flags.push("SHARED");
    }
    if row.dirty.conflicted > 0 {
        flags.push("CONFLICT");
    }
    if row.diverged {
        flags.push("DIVERGED");
    }
    if row.detached_head {
        flags.push("DETACHED");
    }
    if row.upstream.is_none() {
        flags.push("NO-UPSTREAM");
    }
    if row.paths_truncated {
        flags.push("PATHS-TRUNCATED");
    }
    // Without a reachable remote there is no evidence for "clean", and this
    // listing is what gets read before a worktree is deleted.
    if !row.publication_verified() {
        flags.push("UNVERIFIED-PUBLICATION");
    }
    let flags = if flags.is_empty() {
        "clean".to_string()
    } else {
        flags.join(",")
    };
    writeln!(
        out,
        "  [{}] {} :: {} @ {} — dirty={} (staged={} unstaged={} untracked={} conflict={}); ahead={} behind={}; unpublished={}; owners={}",
        flags,
        row.project_name,
        row.path,
        row.branch.as_deref().unwrap_or("DETACHED"),
        row.dirty.total,
        row.dirty.staged,
        row.dirty.unstaged,
        row.dirty.untracked,
        row.dirty.conflicted,
        count_or_unknown(row.ahead),
        count_or_unknown(row.behind),
        row.unpublished_local_commits
            .map_or_else(|| "unverified".to_string(), |count| count.to_string()),
        if row.live_owner_session_ids.is_empty() {
            "none".to_string()
        } else {
            row.live_owner_session_ids.join(",")
        },
    )?;
    for file in &row.files {
        writeln!(
            out,
            "      {}{} {}",
            file.index_status, file.worktree_status, file.path
        )?;
    }
    Ok(())
}
