//! global context command implementation.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::cli::{GlobalContextCommand, GlobalContextRequest};
use crate::global_context;

fn context_sets(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn run(request: GlobalContextRequest) -> Result<i32> {
    if request.source_commit.is_some()
        && !matches!(
            request.command,
            GlobalContextCommand::PreparePublication
                | GlobalContextCommand::Status { .. }
                | GlobalContextCommand::Plan { .. }
                | GlobalContextCommand::Check { .. }
                | GlobalContextCommand::Publish { .. }
                | GlobalContextCommand::Deploy { .. }
                | GlobalContextCommand::Propose { .. }
                | GlobalContextCommand::Adopt {
                    machine: Some(_),
                    ..
                }
        )
    {
        bail!("pinned context delivery cannot mutate source files");
    }
    let _delivery = global_context::DeliverySource::enter(
        request.git_lock_fd,
        request.source_commit.as_deref(),
        request.source_repository.as_deref(),
    )?;
    match request.command {
        GlobalContextCommand::PreparePublication => {
            println!("{}", global_context::prepare_delivery_publication()?);
            Ok(0)
        }
        GlobalContextCommand::Status { all, json } => {
            let statuses = if all {
                let local = global_context::status(None)?;
                if let Ok(client) = crate::commands::federated::DaemonClient::load_fleet()
                    && let Ok(machines) = client.get_json::<Vec<FleetMachine>>("/api/machines")
                {
                    fleet_context_statuses(machines, local, |machine| {
                        peer_context_status(&client, machine)
                    })
                } else {
                    global_context::known_machine_ids()?
                        .into_iter()
                        .map(|machine| global_context::status(Some(&machine)))
                        .collect::<Result<Vec<_>>>()?
                }
            } else {
                vec![global_context::status(None)?]
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&statuses)?);
            } else {
                for status in statuses {
                    println!("machine {}", status.machine_id);
                    println!("state     {}", status.state);
                    println!("source    {}", status.source);
                    println!(
                        "desired   {}",
                        status.desired.as_deref().unwrap_or("(none)")
                    );
                    println!(
                        "applied   {}",
                        status.applied.as_deref().unwrap_or("(none)")
                    );
                    for path in &status.paths {
                        println!("path      {path}");
                    }
                    if let Some(detail) = status.detail {
                        println!("detail    {detail}");
                    }
                    if all {
                        println!();
                    }
                }
                if let Ok(Some(pause)) = global_context::pause_state() {
                    match pause.reason {
                        Some(reason) => println!("paused    yes ({reason})"),
                        None => println!("paused    yes"),
                    }
                }
            }
            Ok(0)
        }
        GlobalContextCommand::Diff { path } => {
            let text = global_context::diff(path.as_deref())?;
            if text.is_empty() {
                println!("context is clean");
            } else {
                print!("{text}");
            }
            Ok(0)
        }
        GlobalContextCommand::Plan {
            machine,
            all,
            json,
            sets,
        } => {
            let local_machine = crate::machine::Machine::load_or_init()?.id().to_string();
            let rows = match () {
                () if all => {
                    let mut rows = Vec::new();
                    for target in context_machine_ids()? {
                        if target == local_machine {
                            rows.extend(
                                global_context::plan(Some(&target))?
                                    .into_iter()
                                    .map(|row| format!("{target}\t{row}")),
                            );
                        } else {
                            let snapshot = global_context::validate_context(Some(&target))?;
                            rows.push(format!(
                                "deploy\t{}\t{} files\t{}",
                                target,
                                snapshot.files_len(),
                                snapshot.desired.commit
                            ));
                        }
                    }
                    rows
                }
                () => {
                    let target = resolve_machine(machine.as_deref())?;
                    if target == local_machine {
                        let sets = sets.as_deref().map(context_sets);
                        global_context::plan_selected(Some(&target), sets.as_deref())?
                    } else {
                        let snapshot = global_context::validate_context(Some(&target))?;
                        vec![format!(
                            "deploy\t{}\t{} files\t{}",
                            target,
                            snapshot.files_len(),
                            snapshot.desired.commit
                        )]
                    }
                }
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if rows.is_empty() {
                println!("context plan is empty");
            } else {
                for row in rows {
                    println!("{row}");
                }
            }
            Ok(0)
        }
        GlobalContextCommand::Check { cwd, json, mode } => {
            crate::config_engine::check_context(cwd, json, mode)
        }
        GlobalContextCommand::Apply { sets } => {
            let sets = sets.as_deref().map(context_sets);
            let applied = global_context::apply_selected(None, &[], sets.as_deref())?;
            let _ = crate::commands::cloud_writer::ensure_running();
            crate::sync::writer::bump_cloud_lifecycle_generation();
            println!("applied context {}", applied.commit);
            Ok(0)
        }
        GlobalContextCommand::Adopt {
            path,
            machine,
            recent,
        } => {
            if let Some(machine) = machine {
                let target = resolve_machine(Some(&machine))?;
                let local_machine = crate::machine::Machine::load_or_init()?.id().to_string();
                let proposal = if target == local_machine {
                    global_context::proposal_for_target(&path.to_string_lossy())?
                } else {
                    let client = crate::commands::federated::DaemonClient::load_fleet()?;
                    let response: MachineActionResponse = client.post_json(
                        &format!("/api/machines/{target}/context-proposal"),
                        &ContextTargetBody {
                            target: path.to_string_lossy().to_string(),
                        },
                    )?;
                    let proposal: global_context::ContextProposal =
                        serde_json::from_value(response.payload)?;
                    if proposal.peer_machine_id != target {
                        bail!("context proposal came from the wrong machine");
                    }
                    proposal
                };
                global_context::store_proposal(&proposal)?;
                if request.source_commit.is_some() {
                    eprintln!(
                        "kept {} from {target} as proposal {} for review; pinned delivery never edits the writer checkout",
                        path.display(),
                        proposal.id
                    );
                    return Ok(3);
                }
                let live = proposal.modified_at_ms.is_some_and(|at| {
                    crate::session::now_ms().saturating_sub(at)
                        < global_context::RECENT_EDIT.as_millis() as u64
                });
                if recent && !live {
                    eprintln!(
                        "kept {} from {target} as proposal {} for review: edited over a day ago or at an unknown time",
                        path.display(),
                        proposal.id
                    );
                    return Ok(3);
                }
                let result = global_context::accept_proposal(&proposal.id, false);
                match result {
                    Err(error) if recent => {
                        // a failed validation deletes the stored proposal; the
                        // edit must stay preserved before any overwrite.
                        global_context::store_proposal(&proposal)?;
                        eprintln!(
                            "kept {} from {target} as proposal {} for review: {error:#}",
                            path.display(),
                            proposal.id
                        );
                        return Ok(3);
                    }
                    Err(error) => {
                        let _ = global_context::reject_proposal(&proposal.id);
                        return Err(error);
                    }
                    Ok(_) => {}
                }
            } else {
                global_context::adopt(&path)?;
            }
            println!("adopted {} into the context repository", path.display());
            Ok(0)
        }
        GlobalContextCommand::Restore { path, from } => {
            global_context::restore(&path, &from)?;
            println!("restored {} from {from}", path.display());
            Ok(0)
        }
        GlobalContextCommand::Propose { path, message } => {
            let (proposal, file, writer_machine) =
                global_context::create_proposal(&path, message.as_deref())?;
            println!("preserved proposal at {}", file.display());
            let local_machine = crate::machine::Machine::load_or_init()?.id().to_string();
            if writer_machine == local_machine {
                println!("stored proposal {} locally", proposal.id);
                if let Ok(client) = crate::commands::federated::DaemonClient::load_fleet() {
                    let _ = client.post_json::<_, ContextProposeResponse>(
                        "/api/context/propose",
                        &ContextProposeBody {
                            machine_id: writer_machine,
                            proposal,
                        },
                    );
                }
            } else {
                let delivered = (|| -> Result<String> {
                    let client = crate::commands::federated::DaemonClient::load_fleet()?;
                    let response: ContextProposeResponse = client.post_json(
                        "/api/context/propose",
                        &ContextProposeBody {
                            machine_id: writer_machine.clone(),
                            proposal,
                        },
                    )?;
                    Ok(response.id)
                })();
                match delivered {
                    Ok(id) => {
                        println!("delivered proposal {id} to writer {writer_machine}");
                    }
                    Err(error) => {
                        eprintln!(
                            "failed to deliver proposal to writer {writer_machine}: {error:#}; proposal remains local at {}",
                            file.display()
                        );
                    }
                }
            }
            Ok(0)
        }
        GlobalContextCommand::Proposals { json } => {
            let views = global_context::list_proposals_view()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&views)?);
            } else if views.is_empty() {
                println!("no proposals pending");
            } else {
                println!(
                    "{:<32} {:<12} {:<30} {:<26} {:<14} {:<10} STATUS",
                    "ID", "PEER", "PROPOSER", "PATH", "BASED ON", "AGE"
                );
                for v in &views {
                    let proposer_str = v
                        .proposer
                        .as_ref()
                        .map(global_context::ProposalProposer::display_label)
                        .unwrap_or_else(|| "-".to_string());
                    let note_str = v
                        .note
                        .as_deref()
                        .map(|n| format!(" ({n})"))
                        .unwrap_or_default();
                    println!(
                        "{:<32} {:<12} {:<30} {:<26} {:<14} {:<10} {}{}",
                        v.id,
                        v.peer,
                        proposer_str,
                        v.path,
                        v.based_on_commit,
                        v.age,
                        v.status,
                        note_str
                    );
                }
            }
            Ok(0)
        }
        GlobalContextCommand::Accept { id, force } => {
            let outcome = global_context::accept_proposal(&id, force)?;
            println!(
                "accepted proposal {} into {}",
                outcome.id, outcome.source_path
            );
            println!("Next: run `tm context publish` then `tm context deploy`");
            Ok(0)
        }
        GlobalContextCommand::Reject { id } => {
            let rejected_id = global_context::reject_proposal(&id)?;
            println!("rejected and deleted proposal {rejected_id}");
            Ok(0)
        }
        GlobalContextCommand::Publish { message } => {
            let commit = global_context::publish_with_message(message.as_deref())?;
            println!("published context {commit}");
            Ok(0)
        }
        GlobalContextCommand::Pause { reason } => {
            let state = global_context::pause(reason.as_deref())?;
            match state.reason {
                Some(reason) => println!("paused context deploys and notices ({reason})"),
                None => println!("paused context deploys and notices"),
            }
            Ok(0)
        }
        GlobalContextCommand::Resume => {
            if global_context::resume()? {
                println!(
                    "resumed context deploys and notices; run `tm context deploy --all` to push held changes"
                );
            } else {
                println!("context deploys are already active");
            }
            Ok(0)
        }
        GlobalContextCommand::Update => {
            let commit = global_context::update()?;
            println!("updated context to {commit}");
            Ok(0)
        }
        GlobalContextCommand::Deploy {
            machine,
            all,
            commit,
            overwrite_target,
            reviewed_sha256,
        } => {
            if let Some(pause) = global_context::pause_state()? {
                let reason = pause
                    .reason
                    .map(|reason| format!(" ({reason})"))
                    .unwrap_or_default();
                bail!(
                    "context deploys are paused{reason}; run `tm context resume` before deploying"
                );
            }
            if commit.is_some() && (machine.is_none() || all) {
                bail!("context deploy --commit requires exactly one --machine");
            }
            if !overwrite_target.is_empty() && (machine.is_none() || all || commit.is_some()) {
                bail!("reviewed overwrite requires exactly one --machine and no --commit");
            }
            if overwrite_target.len() != reviewed_sha256.len() {
                bail!(
                    "each --overwrite-target needs exactly one --reviewed-sha256, in the same order"
                );
            }
            let approved_by =
                std::env::var("USER").unwrap_or_else(|_| "unknown-local-user".to_string());
            let reviews: Vec<global_context::ReviewedOverwrite> = overwrite_target
                .into_iter()
                .zip(reviewed_sha256)
                .map(
                    |(target, observed_sha256)| global_context::ReviewedOverwrite {
                        target: target.trim_matches('\'').trim_matches('"').to_string(),
                        observed_sha256: observed_sha256
                            .trim_matches('\'')
                            .trim_matches('"')
                            .to_string(),
                        approved_by: approved_by.clone(),
                        authenticated_as: None,
                    },
                )
                .collect();
            // bundles are built from the writer's checkout. a peer without one
            // only knows itself, so --all used to print one missing-repo error
            // and leave every other machine where it was (t-mvwh6m2x).
            if commit.is_none() && !global_context::context_repo()?.is_dir() {
                let writer = global_context::credential_writer()
                    .map(|writer| format!(" `{writer}`"))
                    .unwrap_or_default();
                bail!(
                    "this machine has no context checkout, so it cannot build bundles; run `tm context deploy` on the context writer{writer}"
                );
            }
            let local_machine = crate::machine::Machine::load_or_init()?.id().to_string();
            let targets = if all {
                context_machine_ids()?
            } else {
                vec![resolve_machine(machine.as_deref())?]
            };
            let daemon_client = if targets.iter().any(|target| target != &local_machine) {
                crate::commands::federated::DaemonClient::load_fleet().ok()
            } else {
                None
            };
            let mut online = std::collections::BTreeSet::from([local_machine.clone()]);
            // a failed machines read means we could not ask, not that every
            // peer is offline, so it surfaces instead of skipping the target.
            if let Some(client) = daemon_client.as_ref() {
                let machines = client
                    .get_json::<Vec<FleetMachine>>("/api/machines")
                    .context("could not read machine liveness; peers were not judged offline")?;
                online.extend(
                    machines
                        .into_iter()
                        .filter(|machine| machine.online)
                        .map(|machine| machine.machine_id),
                );
            }
            let dirty = if commit.is_none() {
                global_context::is_source_dirty().unwrap_or(false)
            } else {
                false
            };
            let format_deployed = |commit: &str| -> String {
                if dirty {
                    format!("{commit} with uncommitted changes")
                } else {
                    commit.to_string()
                }
            };
            let mut errors = Vec::new();
            let mut forbidden = false;
            for target in targets {
                let result = (|| -> Result<()> {
                    let stored = commit
                        .as_deref()
                        .map(|commit| global_context::stored_bundle_for(&target, commit))
                        .transpose()?;
                    if target == local_machine {
                        if !reviews.is_empty() {
                            match global_context::apply_with_review(Some(&target), &[]) {
                                Ok(applied) => {
                                    let _ = crate::commands::cloud_writer::ensure_running();
                                    crate::sync::writer::bump_cloud_lifecycle_generation();
                                    println!(
                                        "deployed context {} on {} (no drift to overwrite)",
                                        format_deployed(&applied.commit),
                                        target
                                    );
                                    return Ok(());
                                }
                                // both reviewable conflicts continue to the reviewed apply.
                                Err(error)
                                    if format!("{error:#}").contains("target drifted:")
                                        || format!("{error:#}")
                                            .contains("conflict: unowned destination exists:") =>
                                {
                                    eprintln!("{error:#}");
                                }
                                Err(error) => return Err(error),
                            }
                        }
                        let applied = match stored.as_ref() {
                            Some(bundle) => global_context::apply_stored_bundle(bundle)?,
                            None => global_context::apply_with_review(Some(&target), &reviews)?,
                        };
                        let _ = crate::commands::cloud_writer::ensure_running();
                        crate::sync::writer::bump_cloud_lifecycle_generation();
                        println!(
                            "deployed context {} on {}",
                            format_deployed(&applied.commit),
                            target
                        );
                        return Ok(());
                    }
                    let bundle = match stored {
                        Some(bundle) => {
                            global_context::record_bundle_desired(&bundle)?;
                            bundle
                        }
                        None => global_context::bundle_for(Some(&target))?,
                    };
                    if !online.contains(&target) {
                        if !reviews.is_empty() {
                            bail!(
                                "machine is offline; reviewed overwrite requires a live peer to verify the drift hash"
                            );
                        }
                        println!(
                            "skipped offline machine {}: context {} pending; no targets were applied",
                            target,
                            format_deployed(&bundle.commit)
                        );
                        global_context::store_pending_bundle(&bundle)?;
                        return Ok(());
                    }
                    if reviews.is_empty() {
                        global_context::store_pending_bundle(&bundle)?;
                    }
                    let client = daemon_client
                        .as_ref()
                        .context("remote context deployment requires a running daemon")?;
                    if !reviews.is_empty() {
                        match client.post_json_with_timeout::<_, ContextDeployResponse>(
                            "/api/context/deploy",
                            &ContextDeployBody {
                                machine_id: target.clone(),
                                bundle: bundle.clone(),
                                reviews: Vec::new(),
                            },
                            std::time::Duration::from_secs(250),
                        ) {
                            Ok(response) => {
                                global_context::clear_pending_bundle_if(&bundle)?;
                                println!(
                                    "deployed context {} on {} (no drift to overwrite)",
                                    format_deployed(&response.applied.commit),
                                    target
                                );
                                return Ok(());
                            }
                            Err(error)
                                if format!("{error:#}").contains("target drifted:")
                                    || format!("{error:#}")
                                        .contains("conflict: unowned destination exists:") =>
                            {
                                eprintln!("{error:#}");
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    // a previous delivery may use one ack window before this one.
                    let response: ContextDeployResponse = match client.post_json_with_timeout(
                        "/api/context/deploy",
                        &ContextDeployBody {
                            machine_id: target.clone(),
                            bundle: bundle.clone(),
                            reviews: reviews.clone(),
                        },
                        std::time::Duration::from_secs(250),
                    ) {
                        Ok(response) => response,
                        // a slow or saturated peer never answered. its bundle is
                        // stored pending (for unreviewed deploys) and lands on its
                        // next connect or publish, so it lags without failing the
                        // fleet deploy.
                        Err(error)
                            if reviews.is_empty()
                                && (crate::commands::federated::daemon_rejection_status(
                                    &error,
                                ) == Some(504)
                                    || error.chain().any(|cause| {
                                        cause
                                            .downcast_ref::<reqwest::Error>()
                                            .is_some_and(reqwest::Error::is_timeout)
                                    })) =>
                        {
                            println!(
                                "lagging machine {}: context {} pending; {error:#}",
                                target,
                                format_deployed(&bundle.commit)
                            );
                            return Ok(());
                        }
                        Err(error) => return Err(error),
                    };
                    global_context::clear_pending_bundle_if(&bundle)?;
                    println!(
                        "deployed context {} on {}",
                        format_deployed(&response.applied.commit),
                        target
                    );
                    Ok(())
                })();
                if let Err(error) = result {
                    forbidden |=
                        crate::commands::federated::daemon_rejection_status(&error) == Some(403);
                    errors.push(format!("{target}: {error:#}"));
                }
            }
            if !errors.is_empty() {
                // peers grant policy.write to manager sessions only.
                let hint = if forbidden {
                    "; this session lacks policy.write on those peers: run it as a manager, `tm run --machine <context writer> --permissions global:manager --in-place -- tm context deploy --all`"
                } else {
                    ""
                };
                bail!(
                    "one or more context deployments failed: {}{hint}",
                    errors.join("; ")
                );
            }
            Ok(0)
        }
        GlobalContextCommand::AuthorityTransfer { to } => {
            let commit = global_context::authority_transfer(&to)?;
            println!("transferred context writer to {to} in {commit}");
            Ok(0)
        }
    }
}

fn context_machine_ids() -> Result<Vec<String>> {
    let mut targets = global_context::known_machine_ids()?;
    targets.extend(
        crate::federation::PeerRecord::load_all()?
            .into_iter()
            .map(|peer| peer.machine_id),
    );
    targets.sort();
    targets.dedup();
    Ok(targets)
}

#[derive(Debug, Deserialize)]
struct FleetMachine {
    machine_id: String,
    online: bool,
}

/// ask a peer's owner what managed context it actually has. the cloud machine
/// row no longer carries context (`machine.context_status` is a retired
/// column), so the owner answering through the fleet route is the one source.
pub(crate) fn peer_context_status(
    client: &crate::commands::federated::DaemonClient,
    machine_id: &str,
) -> Result<global_context::ContextStatus> {
    let response: serde_json::Value =
        client.get_json(&format!("/api/machines/{machine_id}/context-state"))?;
    let payload = response
        .get("payload")
        .cloned()
        .context("context-state response has no payload")?;
    Ok(serde_json::from_value(payload)?)
}

fn fleet_context_statuses(
    machines: Vec<FleetMachine>,
    local: global_context::ContextStatus,
    mut read_peer: impl FnMut(&str) -> Result<global_context::ContextStatus>,
) -> Vec<global_context::ContextStatus> {
    let local_machine = local.machine_id.clone();
    machines
        .into_iter()
        .map(|machine| {
            if machine.machine_id == local_machine {
                return local.clone();
            }
            if !machine.online {
                return unavailable_context_status(
                    machine.machine_id,
                    "peer-offline",
                    Some("the peer is not connected, so its owner cannot answer".to_string()),
                );
            }
            match read_peer(&machine.machine_id) {
                Ok(status) if status.machine_id == machine.machine_id => status,
                Ok(status) => unavailable_context_status(
                    machine.machine_id,
                    "peer-unavailable",
                    Some(format!("the owner answered for `{}`", status.machine_id)),
                ),
                Err(error) => unavailable_context_status(
                    machine.machine_id,
                    "peer-unavailable",
                    Some(format!("{error:#}")),
                ),
            }
        })
        .collect()
}

fn unavailable_context_status(
    machine_id: String,
    state: &str,
    detail: Option<String>,
) -> global_context::ContextStatus {
    global_context::ContextStatus {
        state: state.to_string(),
        source: "fleet-owner".to_string(),
        desired: None,
        applied: None,
        machine_id,
        selected_sets: Vec::new(),
        paths: Vec::new(),
        detail,
    }
}

#[derive(Serialize)]
struct ContextDeployBody {
    machine_id: String,
    bundle: global_context::ContextBundle,
    reviews: Vec<global_context::ReviewedOverwrite>,
}

#[derive(Serialize)]
struct ContextTargetBody {
    target: String,
}

#[derive(Deserialize)]
struct MachineActionResponse {
    payload: serde_json::Value,
}

#[derive(Deserialize)]
struct ContextDeployResponse {
    applied: global_context::AppliedState,
}

#[derive(Serialize)]
struct ContextProposeBody {
    machine_id: String,
    proposal: global_context::ContextProposal,
}

#[derive(Deserialize)]
struct ContextProposeResponse {
    id: String,
}

fn resolve_machine(machine: Option<&str>) -> Result<String> {
    let local = crate::machine::Machine::load_or_init()?.id().to_string();
    let Some(machine) = machine else {
        return Ok(local);
    };
    crate::commands::federated::resolve_machine_id(machine)?
        .with_context(|| format!("unknown context deployment machine `{machine}`"))
}

#[cfg(test)]
mod tests {
    use super::{FleetMachine, fleet_context_statuses};
    use crate::global_context::ContextStatus;

    fn status(machine_id: &str, state: &str) -> ContextStatus {
        ContextStatus {
            state: state.to_string(),
            source: "authenticated-bundle".to_string(),
            desired: Some("abc123".to_string()),
            applied: Some("abc123".to_string()),
            machine_id: machine_id.to_string(),
            selected_sets: vec!["base".to_string()],
            paths: Vec::new(),
            detail: None,
        }
    }

    #[test]
    fn fleet_context_status_asks_each_online_owner() {
        let mut asked = Vec::new();
        let statuses = fleet_context_statuses(
            vec![
                FleetMachine {
                    machine_id: "mc-self".to_string(),
                    online: true,
                },
                FleetMachine {
                    machine_id: "mc-peer".to_string(),
                    online: true,
                },
                FleetMachine {
                    machine_id: "mc-down".to_string(),
                    online: false,
                },
                FleetMachine {
                    machine_id: "mc-failing".to_string(),
                    online: true,
                },
            ],
            status("mc-self", "target-drift"),
            |machine| {
                asked.push(machine.to_string());
                match machine {
                    "mc-peer" => Ok(status("mc-peer", "clean")),
                    _ => anyhow::bail!("no connected peer `{machine}`"),
                }
            },
        );

        assert_eq!(asked, ["mc-peer", "mc-failing"]);
        assert_eq!(statuses[0].state, "target-drift");
        assert_eq!(statuses[1].state, "clean");
        assert_eq!(statuses[1].applied.as_deref(), Some("abc123"));
        assert_eq!(statuses[2].state, "peer-offline");
        assert_eq!(statuses[3].state, "peer-unavailable");
        assert!(
            statuses[3]
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("no connected peer"))
        );
    }
}
