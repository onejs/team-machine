//! `tm session handoff` bundles a session's summary and recent activity and delivers it to another
//! agent as a prompt, over two channels: a durable handoff record (`mailbox::deliver`, the canonical
//! never-lost copy) and active injection (default) through the daemon's safe-send, so it never answers
//! the recipient's pending question or overwrites unsubmitted human input. `--passive` skips injection.

use std::io::{self, Write};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::authorization;
use crate::chunks::{self, ChunkLog};
use crate::delivery::SendDelivery;
use crate::harness_filter;
use crate::mailbox;
use crate::session;
use crate::terminal_engine as render;

#[derive(clap::Args, Debug, Clone)]
pub struct HandoffRequest {
    #[arg(
        value_name = "TO",
        help = "Recipient session id or alias that should resume the work (omit with --native)"
    )]
    pub to: Option<String>,
    #[arg(
        long,
        value_name = "FROM",
        help = "Source session id (default: TM_SESSION when invoked by an agent)"
    )]
    pub from: Option<String>,
    #[arg(
        short = 'm',
        long,
        value_name = "TEXT",
        help = "Extra context appended to the handoff prompt"
    )]
    pub message: Option<String>,
    #[arg(
        long,
        value_name = "N",
        default_value_t = 50,
        help = "How many denoised recent lines to include from the source PTY"
    )]
    pub lines: usize,
    #[arg(
        long,
        conflicts_with = "native",
        help = "Full fidelity: park the source's whole transcript in a durable file and point the recipient at it. With no recipient, also spawns the fresh session that receives it."
    )]
    pub full: bool,
    #[arg(
        long = "profile",
        value_name = "PROFILE",
        requires = "full",
        conflicts_with = "to",
        help = "Profile for the session --full spawns (default: the source session's profile)"
    )]
    pub agent: Option<String>,
    #[arg(
        long,
        conflicts_with = "native",
        help = "Record the durable handoff only; don't inject as a prompt into the recipient"
    )]
    pub passive: bool,
    #[arg(
        long,
        help = "Spawn a fresh session that resumes the original provider session (claude --resume or codex resume) and restores its uncommitted work, with the summary as the first message. Needs no recipient."
    )]
    pub native: bool,
    #[arg(
        long,
        help = "Stop the source session after the handoff is delivered (cascades to its sub-agents). Skipped when the handoff could not be delivered."
    )]
    pub stop_source: bool,
    #[arg(
        long,
        help = "Deliver even when the recipient has been idle over an hour and its prompt cache is cold"
    )]
    pub wake_cold: bool,
}

/// structured snapshot of a session's recent state for handing to another agent. fields are optional
/// because old or empty sessions may lack chunks, an anchored last turn, or a transcript.
#[derive(Debug, Clone)]
pub struct HandoffPayload {
    pub from_id: String,
    pub from_slug: Option<String>,
    pub from_harness: String,
    pub from_cwd: String,
    pub summary_headline: Option<String>,
    pub summary_body: Option<String>,
    pub last_turn: Vec<String>,
    pub tail: Vec<String>,
    /// oldest retained logical PTY offset when rotation removed earlier rows, so a partial tail never
    /// looks complete.
    pub pty_retained_start_offset: u64,
    /// the source session's `refs/recovery/<id>` WIP snapshot ref, when one exists in the source cwd's repo,
    /// so a recipient can restore the code state, not just the narrative.
    pub recovery_ref: Option<String>,
    /// full mode only: the file holding the source's complete denoised transcript and its row count. the
    /// prompt references the path rather than inlining it, so a long session does not burn the
    /// recipient's context window.
    pub transcript: Option<TranscriptExport>,
}

#[derive(Debug, Clone)]
pub struct TranscriptExport {
    pub path: String,
    pub rows: usize,
}

impl HandoffPayload {
    pub fn render(&self, message: Option<&str>) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "[handoff from Team Machine session {} ({}) @ {}]\n\n",
            crate::control::team_machine_source_ref_with_slug(
                &self.from_id,
                self.from_slug.as_deref(),
            ),
            self.from_harness,
            self.from_cwd,
        ));
        out.push_str("Resume the work in progress on this session. The summary and recent activity below describe what was happening.\n\n");

        if self.pty_retained_start_offset > 0 {
            out.push_str(&format!(
                "WARNING: terminal history before logical byte offset {} was rotated; the transcript excerpts below are explicitly partial.\n\n",
                self.pty_retained_start_offset
            ));
        }

        if let Some(headline) = &self.summary_headline {
            out.push_str("## summary\n");
            out.push_str(headline);
            out.push('\n');
            if let Some(body) = &self.summary_body {
                out.push('\n');
                out.push_str(body);
                if !body.ends_with('\n') {
                    out.push('\n');
                }
            }
            out.push('\n');
        }

        if !self.last_turn.is_empty() {
            out.push_str("## last turn\n");
            for line in &self.last_turn {
                out.push_str(line);
                out.push('\n');
            }
            out.push('\n');
        }

        if !self.tail.is_empty() {
            out.push_str(&format!(
                "## recent activity (last {} lines)\n",
                self.tail.len()
            ));
            for line in &self.tail {
                out.push_str(line);
                out.push('\n');
            }
            out.push('\n');
        }

        if let Some(transcript) = &self.transcript {
            out.push_str("## full transcript\n");
            out.push_str(&format!(
                "The source session's complete denoised transcript ({rows} lines) is at `{path}`. \
                 The excerpts above are only the tail — read that file for anything you need from \
                 earlier in the session.\n\n",
                rows = transcript.rows,
                path = transcript.path,
            ));
        }

        if let Some(recovery_ref) = &self.recovery_ref {
            out.push_str("## uncommitted work\n");
            out.push_str(&format!(
                "The source session's uncommitted working-tree changes are snapshotted at git ref `{recovery_ref}` in {cwd}. \
                 Restore them with `git checkout {recovery_ref} -- .` (run from the repo root) before continuing.\n\n",
                cwd = self.from_cwd,
            ));
        }

        if let Some(msg) = message
            && !msg.trim().is_empty()
        {
            out.push_str("## additional context\n");
            out.push_str(msg.trim());
            out.push_str("\n\n");
        }

        out.push_str("Please continue this work.");
        out
    }
}

pub fn build_payload(session_id: &str, lines: usize, full: bool) -> Result<HandoffPayload> {
    let record = session::load_record(session_id)?;

    let (summary_headline, summary_body) = read_latest_chunk(&record.scope, &record.id)?;

    let retained = crate::transcript::read_retained(&record.pty_log_path).ok();
    let pty_retained_start_offset = retained
        .as_ref()
        .map(|range| range.retained_start)
        .unwrap_or(0);
    let (last_turn, tail, transcript) = if let Some(range) = retained {
        let rendered = render::render_inferred(&range.bytes);
        let all = rendered.all_rows();
        let filtered = harness_filter::filter_rows(record.harness, &all);
        let cleaned = render::dedupe(&filtered);
        let cleaned = collapse_blanks(&cleaned);

        let last_turn = extract_last_turn(&cleaned).unwrap_or_default();
        let start = cleaned.len().saturating_sub(lines);
        let tail: Vec<String> = cleaned[start..].to_vec();
        // full mode exports the whole history to disk; the prompt still carries the tail inline so the
        // recipient starts oriented without reading the file first.
        let transcript = full
            .then(|| export_transcript(&record, &cleaned))
            .transpose()?;
        (last_turn, tail, transcript)
    } else {
        let transcript = full.then(|| export_transcript(&record, &[])).transpose()?;
        (Vec::new(), Vec::new(), transcript)
    };

    let recovery_ref = existing_recovery_ref(&record.cwd, &record.id)?;

    Ok(HandoffPayload {
        from_id: record.id.clone(),
        from_slug: record.slug.clone(),
        from_harness: record.harness.as_str().to_string(),
        from_cwd: record.cwd.clone(),
        summary_headline,
        summary_body,
        last_turn,
        tail,
        pty_retained_start_offset,
        recovery_ref,
        transcript,
    })
}

/// write the source's whole history to a durable file under the scope's artifacts dir, one per
/// handoff (timestamped) so a later handoff never overwrites an earlier reading copy. two sources,
/// since neither alone is the history: every rolling-summary chunk (the durable narrative, and for a
/// repaint-heavy harness like codex the only readable record of early work) and the denoised PTY rows
/// still retained (verbatim recent detail the summary compressed away).
fn export_transcript(record: &session::SessionRecord, rows: &[String]) -> Result<TranscriptExport> {
    let dir = crate::paths::scope_handoffs_dir(&record.scope)?;
    let stamp = session::now_ms();
    let path = dir.join(format!("{}-{stamp}.md", record.id));

    let chunks = chunks::chunks_path(&record.scope, &record.id)
        .and_then(ChunkLog::open)
        .and_then(|log| log.read_all())
        .unwrap_or_default();

    let mut out = String::new();
    out.push_str(&format!(
        "# transcript — Team Machine session {} ({}) @ {}\n\n",
        record.id,
        record.harness.as_str(),
        record.cwd,
    ));

    let mut exported = 0usize;
    if !chunks.is_empty() {
        out.push_str(&format!(
            "## session narrative ({} rolling summaries, oldest first)\n\n",
            chunks.len()
        ));
        for chunk in &chunks {
            out.push_str(&format!(
                "### #{:04} — {}\n\n",
                chunk.seq,
                crate::timeutil::format_timestamp_utc(chunk.ts_ms),
            ));
            let body = chunk.body.trim();
            if body.is_empty() {
                out.push_str(chunk.headline.trim());
            } else {
                out.push_str(body);
            }
            out.push_str("\n\n");
        }
        exported += chunks.len();
    }

    if !rows.is_empty() {
        out.push_str(&format!(
            "## retained terminal transcript ({} lines)\n\n",
            rows.len()
        ));
        for row in rows {
            out.push_str(row);
            out.push('\n');
        }
        exported += rows.len();
    }

    std::fs::write(&path, out)
        .with_context(|| format!("write handoff transcript to {}", path.display()))?;
    Ok(TranscriptExport {
        path: path.to_string_lossy().into_owned(),
        rows: exported,
    })
}

/// the `refs/recovery/<id>` ref name if it already exists in `cwd`'s repo (the daemon snapshots one
/// when it reaps a session). native-thread handoff (`--native`) creates one on demand via
/// [`crate::recovery::preserve_worktree`] when the source is live with uncommitted work.
fn existing_recovery_ref(cwd: &str, id: &str) -> Result<Option<String>> {
    Ok(crate::recovery::existing_ref(cwd, id)?.map(|(refname, _)| refname))
}

pub fn run(request: HandoffRequest) -> Result<i32> {
    let from_id = match request.from.clone() {
        Some(id) => session::resolve_id(&id)?,
        None => authorization::current_session().ok_or_else(|| {
            anyhow::anyhow!(
                "no source session — pass --from <id> or run inside an agent so TM_SESSION is set"
            )
        })?,
    };

    if request.native {
        let code = run_native(&from_id, &request)?;
        stop_source_if_requested(&from_id, &request)?;
        return Ok(code);
    }

    // `--full` with no recipient spawns the session that receives it: hand a whole session to a fresh
    // agent, e.g. when the current account is out of credits.
    if request.full && request.to.is_none() {
        let code = run_full_spawn(&from_id, &request)?;
        stop_source_if_requested(&from_id, &request)?;
        return Ok(code);
    }

    let to = request.to.clone().ok_or_else(|| {
        anyhow::anyhow!(
            "handoff needs a recipient session. Pass `tm session handoff <to>`, or omit it with \
             `--full` (spawn a fresh session and hand it the whole transcript) or `--native` \
             (resume the source harness's own thread in a fresh session)"
        )
    })?;
    let to_id = if matches!(to.as_str(), "root" | "/root") {
        let live_records = session::list_records(session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })?;
        session::resolve_root_id(&from_id, &live_records)?
    } else {
        session::resolve_id(&to).unwrap_or_else(|_| to.clone())
    };
    // a recipient id or slug that handed off still names the same agent; the
    // handoff mail belongs to its current run.
    let to_id = crate::succession::current(&to_id)?;
    if to_id == from_id {
        anyhow::bail!(
            "handoff source and destination are the same session ({from_id}) — pick a different recipient"
        );
    }
    let recipient = resolve_recipient(&to_id)?;

    let payload = build_payload(&from_id, request.lines, request.full)?;
    let rendered = payload.render(request.message.as_deref());

    let mut stdout = io::stdout().lock();
    writeln!(stdout, "handoff → {to_id}")?;
    writeln!(stdout, "  from:      {from_id}")?;
    writeln!(stdout, "  summary:   {}", summary_label(&payload))?;
    writeln!(stdout, "  tail:      {} lines", payload.tail.len())?;
    if let Some(transcript) = &payload.transcript {
        writeln!(
            stdout,
            "  transcript: {} lines → {}",
            transcript.rows, transcript.path
        )?;
    }
    writeln!(stdout, "  payload:   {} bytes", rendered.len())?;

    // the handoff becomes durable mail only when it is not submitted live: the idle mail nudge submits
    // pending mail and the daemon's send path already stores a held send as pending mail, so writing it
    // here too delivered an injected handoff twice. `--stop-source` must fire only when the work
    // reached the recipient: every branch falling back to "durable record only" leaves it undelivered,
    // and stopping the source then would kill the one session holding the context.
    if request.passive {
        record_handoff_mail(&mut stdout, &recipient, &from_id, &rendered)?;
        writeln!(stdout, "  mode:      passive — durable handoff record only")?;
        warn_source_kept(&mut stdout, &request, "the handoff was passive")?;
        return Ok(0);
    }

    if !recipient.live {
        record_handoff_mail(&mut stdout, &recipient, &from_id, &rendered)?;
        writeln!(
            stdout,
            "  mode:      recipient offline — durable handoff record only"
        )?;
        warn_source_kept(&mut stdout, &request, "the recipient is offline")?;
        return Ok(0);
    }

    if payload_is_essentially_empty(&payload) {
        // active inject would only submit "Resume the work. Please continue." with no context and burn a
        // model turn: fall back to passive so a human can decide whether to retry.
        record_handoff_mail(&mut stdout, &recipient, &from_id, &rendered)?;
        writeln!(
            stdout,
            "  mode:      passive — source has no summary/turn/tail to hand off"
        )?;
        warn_source_kept(&mut stdout, &request, "there was nothing to hand off")?;
        return Ok(0);
    }

    let message_id = format!("handoff:{}", crate::federation::random_hex(16));
    let delivered = match inject_handoff(
        &recipient,
        &from_id,
        &rendered,
        request.wake_cold,
        Some(&message_id),
    ) {
        Ok(SendDelivery::Delivered) => {
            writeln!(stdout, "  mode:      active — injected into {to_id}")?;
            true
        }
        Ok(delivery @ SendDelivery::ColdTarget { .. }) => {
            writeln!(stdout, "  mode:      {}", delivery.human_line(&to_id))?;
            warn_source_kept(&mut stdout, &request, "the recipient's cache is cold")?;
            return Ok(1);
        }
        Ok(delivery @ SendDelivery::Offline { .. }) => {
            record_handoff_mail(&mut stdout, &recipient, &from_id, &rendered)?;
            writeln!(stdout, "  mode:      {}", delivery.human_line(&to_id))?;
            false
        }
        Ok(delivery) => {
            writeln!(
                stdout,
                "  mode:      held — {}",
                delivery.human_line(&to_id)
            )?;
            false
        }
        Err(error) => {
            record_handoff_mail(&mut stdout, &recipient, &from_id, &rendered)?;
            writeln!(
                stdout,
                "  mode:      injection failed ({error:#}) — durable handoff is the record"
            )?;
            false
        }
    };

    if delivered {
        drop(stdout);
        stop_source_if_requested(&from_id, &request)?;
    } else {
        warn_source_kept(&mut stdout, &request, "the handoff was not delivered")?;
    }

    Ok(0)
}

fn record_handoff_mail(
    stdout: &mut impl Write,
    recipient: &HandoffRecipient,
    from_id: &str,
    rendered: &str,
) -> Result<()> {
    let mail = deliver_handoff_mail(recipient, from_id, rendered, None)?;
    match mail {
        mailbox::SessionMailDelivery::Mail(message) => {
            writeln!(stdout, "  mail:      #{}", message.seq)?;
        }
        mailbox::SessionMailDelivery::Note { task } => {
            writeln!(stdout, "  task:      {task}")?;
        }
    }
    Ok(())
}

fn stop_source_if_requested(from_id: &str, request: &HandoffRequest) -> Result<()> {
    if !request.stop_source {
        return Ok(());
    }
    crate::commands::control_verbs::stop(from_id)
        .with_context(|| format!("stop handoff source {from_id}"))?;
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "  source:    stopped {from_id}")?;
    Ok(())
}

fn warn_source_kept(
    stdout: &mut impl Write,
    request: &HandoffRequest,
    reason: &str,
) -> io::Result<()> {
    if !request.stop_source {
        return Ok(());
    }
    writeln!(
        stdout,
        "  source:    kept alive — {reason}, so --stop-source was skipped"
    )
}

/// where a handoff's recipient runs: the source's own working tree. deliberately not
/// `config_resolution_cwd`: the recipient inherits the source's uncommitted work, and a session's
/// scope, working tree and managed-worktree lock are keyed to the directory the harness runs in.
fn handoff_cwd(record: &session::SessionRecord) -> Option<std::path::PathBuf> {
    Some(crate::session::relaunch_cwd(record).to_path_buf())
}

/// full-fidelity handoff into a fresh session: export the whole transcript, snapshot uncommitted work,
/// and spawn a new agent whose first prompt is that handoff. unlike `--native` it needs no harness
/// resume, so it can hand a claude session to codex or to another account of the same harness.
fn run_full_spawn(from_id: &str, request: &HandoffRequest) -> Result<i32> {
    let record = session::load_record(from_id)?;

    let recovery_ref =
        match crate::recovery::preserve_worktree(&record.cwd, &record.id, "handoff --full", true) {
            crate::recovery::PreserveOutcome::Clean => None,
            crate::recovery::PreserveOutcome::Preserved { refname, .. } => Some(refname),
            crate::recovery::PreserveOutcome::Error { error } => {
                anyhow::bail!("[RECOVERY:ERROR] full handoff refused: {error}")
            }
        };

    let mut payload = build_payload(from_id, request.lines, true)?;
    if recovery_ref.is_some() {
        payload.recovery_ref = recovery_ref.clone();
    }
    let rendered = payload.render(request.message.as_deref());

    let requested_agent = request
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|agent| !agent.is_empty())
        .map(str::to_string);
    let preserve_runner = requested_agent.is_none() && record.runner.is_some();
    let agent = requested_agent.or_else(|| record.agent.clone());
    if agent.is_none() && !preserve_runner {
        anyhow::bail!(
            "session `{}` has no canonical agent or runner binding; select an agent before handing it off",
            record.id
        );
    }

    let cwd = handoff_cwd(&record);
    let mut spawn_request = crate::commands::spawn::SpawnRequest {
        launch: crate::commands::spawn::LaunchSpec {
            compact_at: record.compact_at_override,
            permissions: record.relaunch_permission_override(),
            agent: agent.clone(),
            runner: preserve_runner.then(|| record.runner.clone()).flatten(),
            options: if preserve_runner {
                record.runner_options.clone()
            } else {
                std::collections::BTreeMap::new()
            },
            account: crate::commands::respawn::launch_account_name(&record),
            artifact_overrides: crate::config::ArtifactConfigOverrides::default(),
            prompt_override: Some(rendered.clone()),
            slug: Some(crate::title::handoff_slug(
                record.slug.as_deref(),
                &record.id,
            )),
            execution_target: record
                .execution_target
                .as_ref()
                .map(|target| target.id.clone()),
            ..Default::default()
        },
        finish_notice_muted: record.finish_notice_muted,
        spawner_id: None,
        cwd,
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        machine: None,
        here: false,
        parent_id: crate::authorization::current_session(),
        adopt_session_id: None,
        kept_brief: None,
        command: Vec::new(),
        inline_mode: None,
        inline_capture_provider_raw: None,
        sidecars_off: record.sidecars_off,
        throttle_interval_ms: None,
        lifecycle_managed: record.lifecycle_managed,
        dry_run: false,
        json: false,
        quiet: false,
        env: std::collections::BTreeMap::new(),
        stdin_b64: None,
        pty_raw_output: false,
        idle: false,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account: record.launch_account.clone(),
        privilege_origin: None,
        launch_token: None,
    };
    if preserve_runner {
        crate::commands::respawn::upgrade_inherited_model(&mut spawn_request)?;
    }
    // resolve first: that turns `agent: "codex"` into a command line and pins the routed launch account.
    let mut spawn_request = crate::commands::spawn::resolved_spawn_request(&spawn_request)
        .context("resolve the full-handoff spawn")?;
    if preserve_runner {
        spawn_request.set_effort_provenance(
            record
                .launch_receipt
                .as_ref()
                .and_then(|receipt| receipt.effort_is_explicit),
        )?;
    }
    let new_id = crate::commands::spawn::spawn_detached(&spawn_request)
        .context("spawn the full-handoff session")?;

    let mut stdout = io::stdout().lock();
    writeln!(stdout, "handoff (full) → {new_id}")?;
    writeln!(
        stdout,
        "  from:      {from_id} ({})",
        record.harness.as_str()
    )?;
    writeln!(
        stdout,
        "  agent:     {}",
        agent.as_deref().unwrap_or("inline")
    )?;
    writeln!(stdout, "  cwd:       {}", record.cwd)?;
    writeln!(stdout, "  summary:   {}", summary_label(&payload))?;
    match &payload.transcript {
        Some(transcript) => writeln!(
            stdout,
            "  transcript: {} lines → {}",
            transcript.rows, transcript.path
        )?,
        None => writeln!(stdout, "  transcript: none (no retained PTY history)")?,
    }
    match &recovery_ref {
        Some(refname) => writeln!(stdout, "  wip:       snapshotted at {refname}")?,
        None => writeln!(stdout, "  wip:       none (clean tree or not a git repo)")?,
    }
    writeln!(stdout, "  payload:   {} bytes", rendered.len())?;
    Ok(0)
}

/// native-thread mode: re-enter the source's own harness thread in a fresh session and restore its
/// uncommitted work, with the rolling summary as a kicker. the model gets its real transcript via the
/// harness's own `--resume`. single-operator; no recipient is involved.
fn run_native(from_id: &str, request: &HandoffRequest) -> Result<i32> {
    let record = session::load_record(from_id)?;
    anyhow::ensure!(
        record.harness != crate::harness::Harness::Fx,
        "fx stores its conversation under the original Team Machine session. Use `tm session resume {from_id}` to reopen it."
    );

    let native_id = record
        .harness_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "session `{from_id}` carries no harness-native session id, so its thread can't be \
                 resumed natively (harness `{}` may not expose one). Hand off the summary instead: \
                 `tm session handoff <to> --from {from_id}`.",
                record.harness.as_str()
            )
        })?;

    let argv = crate::commands::resume::harness_resume_argv(record.harness, native_id).ok_or_else(
        || {
            anyhow::anyhow!(
                "harness `{}` has no native resume command; hand off the summary instead",
                record.harness.as_str()
            )
        },
    )?;
    let command: Vec<String> = argv
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();

    // snapshot the source's uncommitted work now into refs/recovery/<id>, even if the source is live
    // (the daemon only snapshots on reap). idempotent.
    let recovery =
        crate::recovery::preserve_worktree(&record.cwd, &record.id, "handoff --native", true);
    let recovery_ref = match recovery {
        crate::recovery::PreserveOutcome::Clean => None,
        crate::recovery::PreserveOutcome::Preserved { refname, .. } => Some(refname),
        crate::recovery::PreserveOutcome::Error { error } => {
            anyhow::bail!("[RECOVERY:ERROR] native handoff refused: {error}")
        }
    };

    // the kicker the resumed thread reads first: the rolling summary plus a directive to restore the WIP.
    // the native transcript already carries the history.
    let payload = build_payload(from_id, request.lines, false)?;
    let kicker = render_native_kicker(
        &payload,
        recovery_ref.as_deref(),
        request.message.as_deref(),
    );

    let cwd = handoff_cwd(&record);
    let mut command = command;
    let runner = if let Some(runner) = record.runner.clone() {
        if command.is_empty() {
            anyhow::bail!("native handoff command is empty");
        }
        command.remove(0);
        Some(runner)
    } else {
        anyhow::bail!(
            "session `{}` has no captured canonical runner; native handoff is unavailable",
            record.id
        );
    };
    let mut spawn_request = crate::commands::spawn::SpawnRequest {
        launch: crate::commands::spawn::LaunchSpec {
            compact_at: record.compact_at_override,
            agent: record.agent.clone(),
            permissions: record.relaunch_permission_override(),
            runner,
            options: record.runner_options.clone(),
            account: crate::commands::respawn::launch_account_name(&record),
            artifact_overrides: crate::config::ArtifactConfigOverrides::default(),
            prompt_override: Some(kicker),
            slug: Some(crate::title::handoff_slug(
                record.slug.as_deref(),
                &record.id,
            )),
            execution_target: record
                .execution_target
                .as_ref()
                .map(|target| target.id.clone()),
            ..Default::default()
        },
        finish_notice_muted: record.finish_notice_muted,
        spawner_id: None,
        cwd,
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        machine: None,
        here: false,
        parent_id: crate::authorization::current_session(),
        adopt_session_id: None,
        kept_brief: None,
        command,
        inline_mode: None,
        inline_capture_provider_raw: None,
        sidecars_off: record.sidecars_off,
        throttle_interval_ms: None,
        lifecycle_managed: record.lifecycle_managed,
        dry_run: false,
        json: false,
        quiet: false,
        env: std::collections::BTreeMap::new(),
        stdin_b64: None,
        pty_raw_output: false,
        idle: false,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account: record.launch_account.clone(),
        privilege_origin: None,
        launch_token: None,
    };
    crate::commands::respawn::upgrade_inherited_model(&mut spawn_request)?;
    let mut spawn_request = crate::commands::spawn::resolved_spawn_request(&spawn_request)
        .context("resolve the native-handoff spawn")?;
    spawn_request.set_effort_provenance(
        record
            .launch_receipt
            .as_ref()
            .and_then(|receipt| receipt.effort_is_explicit),
    )?;
    // muse holds its native session log under an exclusive pid-checked lock; handing off while any
    // process holds the source thread parks the replacement in the interactive resume picker. stop the
    // source first through the shared respawn pre-stop path, whatever tm's recorded state: an errored or
    // socket-dead source can still own a live holder.
    let pre_stopped_native =
        if crate::commands::respawn::resume_needs_pre_stop(record.harness, true) {
            crate::commands::control_verbs::stop(from_id)
                .with_context(|| format!("stop handoff source {from_id}"))?;
            crate::commands::respawn::ensure_no_muse_holder(from_id, record.harness, true)?;
            crate::commands::respawn::wait_for_muse_teardown(from_id, record.harness, true)?;
            true
        } else {
            false
        };
    let new_id = crate::commands::spawn::spawn_detached(&spawn_request)
        .context("spawn the native-resume session")?;

    let mut stdout = io::stdout().lock();
    writeln!(stdout, "handoff (native) → {new_id}")?;
    writeln!(
        stdout,
        "  from:      {from_id} ({})",
        record.harness.as_str()
    )?;
    writeln!(
        stdout,
        "  thread:    {} --resume {native_id}",
        record.harness.as_str()
    )?;
    writeln!(stdout, "  cwd:       {}", record.cwd)?;
    if pre_stopped_native {
        writeln!(
            stdout,
            "  source:    stopped {from_id} to release its native thread"
        )?;
    }
    match &recovery_ref {
        Some(refname) => writeln!(stdout, "  wip:       restored from {refname}")?,
        None => writeln!(stdout, "  wip:       none (clean tree or not a git repo)")?,
    }
    writeln!(stdout, "  summary:   {}", summary_label(&payload))?;

    // restore the WIP into the working tree after the spawn launches; idempotent when the source shares
    // the cwd.
    if let Some(refname) = &recovery_ref
        && let Err(error) = restore_recovery_wip(&record.cwd, refname)
    {
        writeln!(
            stdout,
            "  warn:      WIP restore failed ({error:#}); the resumed session can restore it with `git checkout {refname} -- .`"
        )?;
    }

    Ok(0)
}

/// restore a `refs/recovery/<id>` WIP snapshot into `cwd`'s working tree, the inverse of
/// [`crate::recovery::preserve_worktree`]: `git checkout <ref> -- .` writes every snapshot path without
/// moving HEAD or any branch. the error carries git's stderr so the caller can surface a manual fallback.
fn restore_recovery_wip(cwd: &str, recovery_ref: &str) -> Result<()> {
    if cwd.is_empty() {
        anyhow::bail!("no cwd to restore into");
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["checkout", recovery_ref, "--", "."])
        .output()
        .with_context(|| format!("run git checkout {recovery_ref}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git checkout {recovery_ref} -- . failed: {}", stderr.trim());
    }
    Ok(())
}

/// the kicker prompt the natively-resumed thread reads first: the rolling summary, a WIP-restore
/// directive (when a snapshot exists) and the operator's note.
fn render_native_kicker(
    payload: &HandoffPayload,
    recovery_ref: Option<&str>,
    message: Option<&str>,
) -> String {
    let mut out = String::from(
        "[resumed via tm session handoff --native, this is a continuation of your own thread]\n\n\
         You have your full conversation history above. Pick the work back up where it left off.\n\n",
    );
    if let Some(headline) = &payload.summary_headline {
        out.push_str("## where things stood\n");
        out.push_str(headline);
        out.push('\n');
        if let Some(body) = &payload.summary_body {
            out.push('\n');
            out.push_str(body);
            if !body.ends_with('\n') {
                out.push('\n');
            }
        }
        out.push('\n');
    }
    if let Some(refname) = recovery_ref {
        out.push_str(&format!(
            "## uncommitted work\nYour uncommitted working-tree changes were snapshotted at git ref `{refname}` and have been restored into the working tree. If anything is missing, run `git checkout {refname} -- .` from the repo root.\n\n"
        ));
    }
    if let Some(msg) = message.map(str::trim).filter(|m| !m.is_empty()) {
        out.push_str("## additional context\n");
        out.push_str(msg);
        out.push_str("\n\n");
    }
    out.push_str("Please continue this work.");
    out
}

pub(crate) struct HandoffRecipient {
    pub(crate) id: String,
    pub(crate) live: bool,
    pub(crate) finishing: bool,
    pub(crate) remote: bool,
}

pub(crate) fn resolve_recipient(id: &str) -> Result<HandoffRecipient> {
    match session::load_record(id) {
        Ok(record) => Ok(HandoffRecipient {
            id: record.id.clone(),
            live: session::is_record_live(&record),
            finishing: record.finished_at_ms.is_some(),
            remote: false,
        }),
        Err(local_err) => {
            let view = crate::commands::federated::session_lookup_context(
                crate::commands::federated::get_session_view(id, None),
                id,
                Some(&local_err),
            )?;
            Ok(HandoffRecipient {
                id: id.to_string(),
                live: view.get("live").and_then(Value::as_bool).unwrap_or(false),
                finishing: view.get("finished_at_ms").is_some_and(|at| !at.is_null()),
                remote: true,
            })
        }
    }
}

/// durable half of a session-to-session delivery (the live half is [`inject_handoff`]), shared by
/// handoff and finish so a child notifies its parent through one path.
pub(crate) fn deliver_handoff_mail(
    recipient: &HandoffRecipient,
    from_id: &str,
    rendered: &str,
    client_message_id: Option<&str>,
) -> Result<mailbox::SessionMailDelivery> {
    deliver_notice(
        recipient,
        from_id,
        rendered,
        client_message_id,
        mailbox::NoticeDelivery::Normal,
    )
}

pub(crate) fn deliver_notice(
    recipient: &HandoffRecipient,
    from_id: &str,
    rendered: &str,
    client_message_id: Option<&str>,
    notice: mailbox::NoticeDelivery,
) -> Result<mailbox::SessionMailDelivery> {
    if recipient.remote {
        let path = crate::commands::federated::session_path(&recipient.id, "mail/send");
        return crate::commands::federated::DaemonClient::load_for_session(&recipient.id)?
            .post_json(
                &path,
                &serde_json::json!({
                    "from": from_id,
                    "body": rendered,
                    "notify": false,
                    "client_message_id": client_message_id,
                    "notice": notice,
                }),
            );
    }
    let record = session::load_record(&recipient.id)?;
    mailbox::deliver_session_mail(&record, from_id, rendered, client_message_id, notice)
}

pub(crate) fn inject_handoff(
    recipient: &HandoffRecipient,
    from_id: &str,
    rendered: &str,
    wake_cold: bool,
    client_message_id: Option<&str>,
) -> Result<SendDelivery> {
    // route through the daemon's safe-send path (local or federated) so a handoff never answers a
    // pending question or overwrites unsubmitted human input; a held delivery comes back as durable
    // pending mail written by that path.
    let path = crate::commands::federated::session_path(&recipient.id, "send");
    crate::commands::federated::DaemonClient::load_for_session(&recipient.id)?.post_json(
        &path,
        &serde_json::json!({
            "text": rendered,
            "enter": true,
            "source_session": from_id,
            "wake_cold": wake_cold,
            "client_message_id": client_message_id,
        }),
    )
}

fn read_latest_chunk(scope: &str, id: &str) -> Result<(Option<String>, Option<String>)> {
    let chunks_path = chunks::chunks_path(scope, id)?;
    if !chunks_path.exists() {
        return Ok((None, None));
    }
    let log = ChunkLog::open(chunks_path)?;
    let all = log.read_all()?;
    let real: Vec<&chunks::SummaryChunk> = all.iter().filter(|c| !is_noop_chunk(c)).collect();
    let Some(latest) = real.last() else {
        return Ok((None, None));
    };
    let headline = latest.headline.trim();
    let headline_opt = (!headline.is_empty()).then(|| headline.to_string());
    let body = latest.render_markdown();
    let body_trimmed = !body.trim().is_empty();
    Ok((headline_opt, body_trimmed.then_some(body)))
}

fn is_noop_chunk(c: &chunks::SummaryChunk) -> bool {
    let h = c.headline.trim();
    if h.is_empty() || h.eq_ignore_ascii_case("(no notable activity)") {
        return c.current_state.iter().all(|s| s.trim().is_empty())
            && c.new_activity.iter().all(|s| s.trim().is_empty())
            && c.notes.as_deref().map(str::trim).unwrap_or("").is_empty();
    }
    false
}

fn extract_last_turn(rows: &[String]) -> Option<Vec<String>> {
    let anchor_idx = rows
        .iter()
        .rposition(|r| r.trim_start().starts_with("⏺ "))?;
    Some(rows[anchor_idx..].to_vec())
}

fn collapse_blanks(rows: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(rows.len());
    let mut last_blank = true;
    for row in rows {
        let blank = row.trim().is_empty();
        if blank {
            if last_blank {
                continue;
            }
            out.push(String::new());
            last_blank = true;
        } else {
            out.push(row.clone());
            last_blank = false;
        }
    }
    while out.last().map(|s| s.trim().is_empty()).unwrap_or(false) {
        out.pop();
    }
    out
}

/// true when the source has nothing to hand off (no summary, anchored last turn or transcript):
/// actively submitting the bare resume directive would burn a model turn.
fn payload_is_essentially_empty(payload: &HandoffPayload) -> bool {
    payload.summary_headline.is_none()
        && payload.summary_body.is_none()
        && payload.last_turn.is_empty()
        && payload.tail.is_empty()
}

fn summary_label(payload: &HandoffPayload) -> String {
    match &payload.summary_headline {
        Some(headline) => {
            let trimmed: String = headline.chars().take(80).collect();
            if headline.chars().count() > 80 {
                format!("{trimmed}…")
            } else {
                trimmed
            }
        }
        None => "(no rolling summary yet)".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "team-machine-handoff-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    fn temp_repo(tag: &str) -> std::path::PathBuf {
        let dir = temp_path(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        git(&["config", "user.email", "test@team-machine.local"]);
        git(&["config", "user.name", "Team Machine Test"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("tracked.txt"), "original\n").unwrap();
        git(&["add", "tracked.txt"]);
        assert!(git(&["commit", "-qm", "base"]).status.success());
        dir
    }

    fn git_in(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
    }

    #[test]
    fn shared_recovery_then_restore_round_trips_tracked_and_untracked() {
        let dir = temp_repo("roundtrip");

        std::fs::write(dir.join("tracked.txt"), "WORK IN PROGRESS\n").unwrap();
        std::fs::write(dir.join("untracked.txt"), "new file\n").unwrap();

        let cwd = dir.to_string_lossy().into_owned();
        let outcome = crate::recovery::preserve_worktree(&cwd, "ab-rt", "handoff --native", true);
        let crate::recovery::PreserveOutcome::Preserved { refname, .. } = outcome else {
            panic!("snapshot the live WIP: {outcome:?}");
        };
        assert_eq!(refname, "refs/recovery/ab-rt");

        let status =
            String::from_utf8_lossy(&git_in(&dir, &["status", "--porcelain"]).stdout).into_owned();
        assert!(status.contains(" M tracked.txt"), "{status:?}");
        assert!(status.contains("?? untracked.txt"), "{status:?}");

        std::fs::write(dir.join("tracked.txt"), "original\n").unwrap();
        std::fs::remove_file(dir.join("untracked.txt")).unwrap();
        assert!(
            git_in(&dir, &["status", "--porcelain"]).stdout.is_empty(),
            "tree should be clean before restore"
        );

        restore_recovery_wip(&cwd, &refname).expect("restore the snapshot");
        assert_eq!(
            std::fs::read_to_string(dir.join("tracked.txt")).unwrap(),
            "WORK IN PROGRESS\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("untracked.txt")).unwrap(),
            "new file\n"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_recovery_on_clean_tree_falls_back_to_existing_ref() {
        let dir = temp_repo("clean");
        let cwd = dir.to_string_lossy().into_owned();

        assert_eq!(
            crate::recovery::preserve_worktree(&cwd, "ab-clean", "handoff --native", true),
            crate::recovery::PreserveOutcome::Clean
        );

        let head = String::from_utf8_lossy(&git_in(&dir, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        git_in(&dir, &["update-ref", "refs/recovery/ab-clean", &head]);
        assert!(matches!(
            crate::recovery::preserve_worktree(&cwd, "ab-clean", "handoff --native", true),
            crate::recovery::PreserveOutcome::Preserved { refname, files: 0, bytes: 0, .. }
                if refname == "refs/recovery/ab-clean"
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
