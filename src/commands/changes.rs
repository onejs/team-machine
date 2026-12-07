//! `tm show changes <session>`, the per-tool file mutations in a
//! session, the structured evidence M2 attributes commits from.

use std::io::{self, Write};

use anyhow::Result;

use crate::cli::ChangesRequest;
use crate::events::read_all;
use crate::session;
use crate::turns::collect_changes;

pub fn run(request: ChangesRequest) -> Result<i32> {
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());
    let (record_id, changes) = match session::load_record(&id) {
        Ok(record) => {
            if request.machine.is_some() {
                let local_view = serde_json::to_value(&record)?;
                crate::commands::federated::ensure_machine(
                    &local_view,
                    request.machine.as_deref(),
                )?;
            }
            let events = read_all(&record.events_path)?;
            (record.id, collect_changes(&events))
        }
        Err(local_err) => {
            let client = crate::commands::federated::DaemonClient::load_for_session(&id)?;
            let view = crate::commands::federated::session_lookup_context(
                crate::commands::federated::get_session_view_with_client(
                    &client,
                    &id,
                    request.machine.as_deref(),
                ),
                &id,
                Some(&local_err),
            )?;
            let path = crate::commands::federated::session_path(&id, "changes");
            let mut changes: Vec<crate::turns::Change> = client.get_json(&path)?;
            if request.show_diff {
                let diff_path = crate::commands::federated::session_path(&id, "diff?scope=session");
                let set: crate::turns::ChangeSet = client.get_json(&diff_path)?;
                for change in &mut changes {
                    if change.diff.is_some() {
                        continue;
                    }
                    if let Some(file) = set.files.iter().find(|file| file.path == change.path) {
                        change.diff = file.patch.clone();
                    }
                }
            }
            let record_id = view
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&id)
                .to_string();
            (record_id, changes)
        }
    };

    if request.json {
        let json = serde_json::to_string_pretty(&changes)?;
        println!("{json}");
        return Ok(0);
    }

    let mut out = io::stdout().lock();
    writeln!(
        out,
        "## session {} — {} file change(s)",
        record_id,
        changes.len()
    )?;
    for change in &changes {
        let op = format!("{:?}", change.op).to_ascii_lowercase();
        let adds = change
            .additions
            .map(|a| format!("+{a}"))
            .unwrap_or_default();
        let dels = change
            .deletions
            .map(|d| format!("-{d}"))
            .unwrap_or_default();
        let turn = change.turn_id.as_deref().unwrap_or("-");
        writeln!(
            out,
            "{op:<8} {path:<40} {adds:>5} {dels:>5}  {turn}  [{source} {conf:?}]",
            path = change.path,
            source = change.source,
            conf = change.confidence,
        )?;
        if request.show_diff
            && let Some(diff) = &change.diff
        {
            for line in diff.lines() {
                writeln!(out, "    {line}")?;
            }
            writeln!(out)?;
        }
    }
    out.flush()?;
    Ok(0)
}
