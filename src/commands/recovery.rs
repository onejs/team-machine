//! CLI commands for Team Machine recovery and supported primary reconciliation.

use std::path::PathBuf;

use anyhow::Result;

use crate::recovery::{self, PrimaryReconcileOutcome};

#[derive(clap::Args, Debug, Clone)]
pub struct RecoveryReconcileRequest {
    #[arg(long, help = "Directory of the repository (defaults to current dir)")]
    pub cwd: Option<PathBuf>,
    #[arg(long, help = "Existing verified archive ref containing exact variants")]
    pub r#ref: Option<String>,
    #[arg(long, help = "Reason for reconciliation")]
    pub reason: Option<String>,
    #[arg(long, help = "Print result as JSON")]
    pub json: bool,
    #[arg(num_args = 0.., help = "Specific paths to reconcile")]
    pub paths: Vec<String>,
}

#[derive(clap::Args, Debug, Clone)]
pub struct RecoveryPreserveRequest {
    #[arg(long, help = "Directory of the repository (defaults to current dir)")]
    pub cwd: Option<PathBuf>,
    #[arg(long, help = "Session id or label")]
    pub session: Option<String>,
    #[arg(long, help = "Reason for preservation")]
    pub reason: Option<String>,
    #[arg(long, help = "Print result as JSON")]
    pub json: bool,
}

#[derive(clap::Subcommand, Debug, Clone)]
pub enum RecoveryRequest {
    #[command(about = "Archive-first reconciliation of stale primary checkout paths")]
    Reconcile(RecoveryReconcileRequest),
    #[command(about = "Archive uncommitted primary checkout paths to a recovery ref")]
    Preserve(RecoveryPreserveRequest),
    #[command(about = "Restore sessions interrupted by the last reboot")]
    Reboot {
        #[arg(long, help = "List candidates without restoring them")]
        list: bool,
        #[arg(long, help = "Print result as JSON")]
        json: bool,
    },
}

pub fn run(request: RecoveryRequest) -> Result<i32> {
    match request {
        RecoveryRequest::Reconcile(req) => run_reconcile(req),
        RecoveryRequest::Preserve(req) => run_preserve(req),
        RecoveryRequest::Reboot { list, json } => run_reboot(list, json),
    }
}

fn run_reboot(list: bool, json: bool) -> Result<i32> {
    let snapshot = crate::reboot_recovery::snapshot()?;
    let mut rows = Vec::new();
    let mut failures = false;
    for id in &snapshot.shutdown.alive_ids {
        let result = (|| -> Result<(String, Option<String>)> {
            let record = crate::session::load_record_readonly(id)?;
            if let Some(successor) = record.successor_id.as_deref().filter(|id| !id.is_empty()) {
                return Ok(("already replaced".to_string(), Some(successor.to_string())));
            }
            if crate::session::is_record_live_fresh(&record)
                || crate::session::record_session_leader_is_live(&record)
                || crate::process_env::session_has_live_process(&record.id)
            {
                return Ok(("already running".to_string(), None));
            }
            let action = crate::reboot_recovery::action(&snapshot, &record)?;
            let label = match action {
                crate::reboot_recovery::RebootAction::Resume => "resume",
                crate::reboot_recovery::RebootAction::ReplaceIdle => "replace idle",
            };
            if list {
                return Ok((label.to_string(), None));
            }
            let result =
                crate::commands::respawn::restore_after_reboot(&record, &snapshot, action)?;
            Ok((label.to_string(), Some(result.new_id)))
        })();
        let (status, successor) = match result {
            Ok(value) => value,
            Err(error) => {
                failures = true;
                (format!("not restored: {error:#}"), None)
            }
        };
        if !json {
            if let Some(successor) = &successor {
                println!("{id}: {status} → {successor}");
            } else {
                println!("{id}: {status}");
            }
        }
        rows.push(serde_json::json!({"id": id, "status": status, "successor": successor}));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    }
    Ok(i32::from(failures))
}

fn run_reconcile(request: RecoveryReconcileRequest) -> Result<i32> {
    let cwd = request
        .cwd
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let caller_session = std::env::var("TM_SESSION").unwrap_or_else(|_| "cli".to_string());
    let reason = request
        .reason
        .unwrap_or_else(|| "primary checkout reconciliation".to_string());

    let outcome = recovery::reconcile_primary_variants(
        &cwd,
        &request.paths,
        &caller_session,
        &reason,
        request.r#ref.as_deref(),
    );

    match outcome {
        PrimaryReconcileOutcome::Reconciled(manifest) => {
            if request.json {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                println!(
                    "Reconciled {} path(s) to HEAD ({})\nArchive ref: {}\nArchive commit: {}",
                    manifest.paths.len(),
                    &manifest.head[..manifest.head.len().min(9)],
                    manifest.archive_ref,
                    &manifest.archive_commit[..manifest.archive_commit.len().min(9)]
                );
                for p in &manifest.paths {
                    println!(
                        "  - {} (blob: {}, authors: {:?})",
                        p.path,
                        &p.working_blob[..p.working_blob.len().min(9)],
                        p.authors
                    );
                }
            }
            Ok(0)
        }
        PrimaryReconcileOutcome::Rejected { reason } => {
            if request.json {
                let val = serde_json::json!({
                    "status": "rejected",
                    "reason": reason,
                });
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                eprintln!("Reconciliation rejected: {reason}");
            }
            Ok(1)
        }
        PrimaryReconcileOutcome::RaceDetected {
            path,
            expected_sha256,
            actual_sha256,
        } => {
            if request.json {
                let val = serde_json::json!({
                    "status": "race_detected",
                    "path": path,
                    "expected_sha256": expected_sha256,
                    "actual_sha256": actual_sha256,
                });
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                eprintln!(
                    "Pre-mutation race detected on `{path}`: expected sha256 {expected_sha256}, actual {actual_sha256}. Originals kept untouched."
                );
            }
            Ok(2)
        }
        PrimaryReconcileOutcome::Error { error } => {
            if request.json {
                let val = serde_json::json!({
                    "status": "error",
                    "error": error,
                });
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                eprintln!("Reconciliation error: {error}");
            }
            Ok(3)
        }
    }
}

fn run_preserve(request: RecoveryPreserveRequest) -> Result<i32> {
    let cwd = request
        .cwd
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let session = request
        .session
        .unwrap_or_else(|| std::env::var("TM_SESSION").unwrap_or_else(|_| "cli".to_string()));
    let reason = request
        .reason
        .unwrap_or_else(|| "manual preservation".to_string());

    let outcome = recovery::preserve_worktree(&cwd.to_string_lossy(), &session, &reason, false);

    match outcome {
        recovery::PreserveOutcome::Preserved {
            refname,
            commit,
            files,
            bytes,
        } => {
            if request.json {
                let val = serde_json::json!({
                    "status": "preserved",
                    "ref": refname,
                    "commit": commit,
                    "files": files,
                    "bytes": bytes,
                });
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("Preserved {files} file(s) ({bytes} bytes) to {refname} ({commit})");
            }
            Ok(0)
        }
        recovery::PreserveOutcome::Clean => {
            if request.json {
                let val = serde_json::json!({ "status": "clean" });
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("Worktree is clean; nothing to preserve.");
            }
            Ok(0)
        }
        recovery::PreserveOutcome::Error { error } => {
            if request.json {
                let val = serde_json::json!({
                    "status": "error",
                    "error": error,
                });
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                eprintln!("Preservation error: {error}");
            }
            Ok(1)
        }
    }
}
