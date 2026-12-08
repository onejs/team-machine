//! `tm --_debug=canary` proves the coordination substrate end to end with zero-model-cost sessions
//! against the selected daemon. Chat cases run under the run directory's own `canary-agent` executable:
//! production refuses chat to shells, and a non-shell name detects as a chat-capable `Other` harness
//! whose wrapper records each submitted line. A last case proves a real shell still refuses.
//!
//! Stages: 1 spawn prompt (the first prompt reaches the child as a submitted line). 2 headless round
//! trip (A→B through the daemon's real `/send`, B replies with the stock CLI; the exact text reaches the
//! child process, with correct attribution, exactly once). 3 attached delivery (a shell in a real PTY,
//! interactive and keyboard quiet: a daemon send must be submitted and reach the child, which headless
//! paths cannot show). 4 queued mail (the durable-mailbox path of a held send, submitted later by the
//! recipient's idle nudge, with its own exactly-once contract). 5 isolation (a bystander never
//! addressed receives nothing, so "delivered" means "delivered there").
//!
//! Exit codes: 0 pass; 1 a stage failed (stage, delivery status and evidence paths are printed); 2 the
//! canary could not run at all (daemon unreachable).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine as _;

use crate::commands::federated::{DaemonClient, session_path};
use crate::commands::spawn::SpawnRequest;
use crate::session;

pub struct CanaryRequest {
    pub timeout_secs: u64,
    pub keep: bool,
    pub json: bool,
    pub permissions: String,
    /// write the permission sets and principal this canary needs into a throwaway state directory first.
    pub seed_fixture: bool,
}

const POLL: Duration = Duration::from_millis(150);
const CHAT_AGENT: &str = "canary-agent";

/// what the canary's own spawned sessions must be able to do: session B answers the ping with `tm send`
/// to its sibling A, so the reply needs a scope reaching a session B has no relationship to.
const CANARY_SESSION_GRANTS: &[(&str, &str)] = &[("session.send", "network")];

/// what the canary's caller must be able to do: spawn the shells, send to them over the daemon's real
/// route, read their state back, and stop them.
const CANARY_CALLER_GRANTS: &[(&str, &str)] = &[
    ("session.spawn", "network"),
    ("session.send", "network"),
    ("session.control", "network"),
    ("session.stop", "network"),
    ("session.content.read", "network"),
    ("fleet.observe", "network"),
];

fn permission_set(grants: &[(&str, &str)]) -> serde_json::Value {
    let grants: Vec<_> = grants
        .iter()
        .map(|(action, scope)| serde_json::json!({ "action": action, "scope": scope }))
        .collect();
    serde_json::json!({ "grants": grants })
}

/// write the minimal configuration this canary needs into a disposable home. an empty configuration is
/// deliberately valid and inert, so a fresh deploy smoke-test home has no permission set for the canary's
/// sessions. the fixture is written by the command that knows which grants it exercises, only on request,
/// and is refused outside a throwaway directory.
fn seed_fixture(permissions: &str) -> Result<()> {
    let home = std::env::var_os("TM_HOME")
        .context("--seed-fixture requires an explicit temporary TM_HOME")?;
    crate::serve::require_disposable_state_home(Path::new(&home), "--seed-fixture")?;
    let home = crate::paths::config_dir()?;
    let session_set = permissions
        .strip_prefix("global:")
        .unwrap_or(permissions)
        .to_string();
    if session_set.is_empty() {
        anyhow::bail!("--seed-fixture needs a permission set name to write");
    }
    let sets = serde_json::json!({
        session_set: permission_set(CANARY_SESSION_GRANTS),
        "canary-caller": permission_set(CANARY_CALLER_GRANTS),
    });
    let fleet = home.join("fleet.ts");
    anyhow::ensure!(
        !fleet.exists(),
        "--seed-fixture writes {} and found one there",
        fleet.display()
    );
    std::fs::create_dir_all(home.join("principals")).context("create fixture principals")?;
    std::fs::write(
        &fleet,
        format!(
            "import {{ defineFleet }} from 'team-machine'\n\nexport default defineFleet({{ permissions: {sets} }})\n"
        ),
    )
    .context("write fixture fleet")?;
    std::fs::write(
        home.join("principals/local-cli.yaml"),
        "schema: 1\nkind: local_cli\npermissions: global:canary-caller\n",
    )
    .context("write fixture local CLI principal")?;
    // the canary is two callers wearing one hat: it spawns and stops in process (the local CLI principal)
    // and sends over the daemon's real HTTP route (the `daemon-client@<machine>` service principal).
    // seeding only the first ends in a 403 on the send.
    let machine_id = crate::machine::Machine::load_or_init()
        .context("resolve fixture machine identity")?
        .id;
    std::fs::write(
        home.join("principals/daemon-client.yaml"),
        format!(
            "schema: 1\nkind: service\nsubject: daemon-client@{machine_id}\npermissions: global:canary-caller\n"
        ),
    )
    .context("write fixture daemon client principal")?;
    Ok(())
}

pub fn run(request: CanaryRequest) -> Result<i32> {
    if request.seed_fixture
        && let Err(error) = seed_fixture(&request.permissions)
    {
        report_env_failure(&request, &format!("seed fixture: {error:#}"));
        return Ok(2);
    }
    // reaching the daemon is a precondition, not a finding: this failure is exit 2.
    let client = match DaemonClient::load() {
        Ok(client) => client,
        Err(error) => {
            report_env_failure(&request, &format!("daemon unreachable: {error:#}"));
            return Ok(2);
        }
    };

    let deadline = Instant::now() + Duration::from_secs(request.timeout_secs);
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        crate::events::now_ms() % 1_000_000
    );
    let dir = crate::paths::state_dir()?.join(format!("canary/{nonce}"));
    std::fs::create_dir_all(&dir).context("create canary work dir")?;

    let mut run = CanaryRun {
        client,
        dir: dir.clone(),
        nonce,
        deadline,
        stages: Vec::new(),
        sessions: Arc::default(),
        permissions: request.permissions.clone(),
    };
    if !request.keep {
        stop_sessions_on_signal(dir.clone(), Arc::clone(&run.sessions))?;
    }
    let outcome = run.execute();
    let sessions = run
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    if !request.keep {
        for id in &sessions {
            stop_canary_session(&dir, id);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    let (ok, error) = match &outcome {
        Ok(()) => (true, None),
        Err(error) => (false, Some(format!("{error:#}"))),
    };
    if request.json {
        let stages: Vec<_> = run
            .stages
            .iter()
            .map(|(name, ms)| serde_json::json!({ "stage": name, "ms": ms }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": ok,
                "stages": stages,
                "error": error,
                "sessions": sessions,
                "evidence_dir": if request.keep { Some(dir.display().to_string()) } else { None },
            }))?
        );
    } else {
        for (name, ms) in &run.stages {
            println!("[canary] {name} ({ms}ms)");
        }
        match &error {
            None => println!(
                "[canary] PASS — spawn prompt, send, receive, attribution, exactly-once, attached submit, legacy wrapper, shell refusal"
            ),
            Some(error) => {
                println!("[canary] FAIL — {error}");
                if request.keep {
                    println!("[canary] evidence kept in {}", dir.display());
                } else {
                    println!("[canary] re-run with --keep to preserve sessions and evidence");
                }
            }
        }
    }
    Ok(if ok { 0 } else { 1 })
}

/// a live-looking interactive session record for the legacy-wrapper fixture, deliberately unversioned
/// (no wrapper protocol marker) like every real pre-contract wrapper.
fn legacy_fixture_record(
    id: &str,
    scope: &str,
    cwd: &Path,
    socket_path: &Path,
) -> crate::session::SessionRecord {
    let now = crate::events::now_ms();
    crate::session::SessionRecord {
        execution_target: None,
        tier_authority: None,
        compact_at_override: None,
        compact_at: None,
        successor_id: None,
        successor_request_id: None,
        successor_committed_at_ms: None,
        provider_threads: Default::default(),
        id: id.to_string(),
        machine_id: None,
        project_id: None,
        worktree_id: None,
        wrapper_pid: None,
        pid: 0,
        command: vec!["canary-legacy-fixture".into()],
        cwd: cwd.display().to_string(),
        scope: scope.to_string(),
        harness: crate::harness::Harness::Other,
        kind: crate::session::SessionKind::Worker,
        headless: false,
        wrapper_protocol_version: None,
        build_sha_short: None,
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
        roster_hidden: Some(true),
        team_run_id: None,
        parent_id: None,
        spawner_id: None,
        has_launched_worker: false,
        workflow: None,
        sidecars_off: true,
        throttle_interval_ms: None,
        chat_controls: Default::default(),
        state: crate::state::State::Idle,
        input_ready_at_ms: Some(now),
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
        started_at_ms: now,
        last_state_change_ms: now,
        socket_path: socket_path.to_path_buf(),
        pty_log_path: cwd.join("legacy-fixture.pty.log"),
        pty_attempt_start_offset: 0,
        pty_retained_start_offset: 0,
        pty_history_truncated: false,
        pty_history_reaped: None,
        pause: None,
        pty_raw_output: false,
        command_streams: false,
        command_exit_observed_at_ms: None,
        events_path: cwd.join("legacy-fixture.events.jsonl"),
        summary_path: cwd.join("legacy-fixture.md"),
        exited_at_ms: None,
        terminal_detached_at_ms: None,
        exit_code: None,
        exit_reason: None,
        startup_failed: false,
        claude_config_dir: None,
        provider_env: Default::default(),
        launch_account: None,
        finished_at_ms: None,
        finish_grace_ms: None,
        finish_backstop: false,
        finish_notified_at_ms: None,
        finish_notice_muted: false,
        finish_result: None,
        finish_refusal: None,
        launch_token: None,
    }
}

/// first Team Machine session id visible in raw PTY output: interactive wrappers print it inside the
/// styled status badge, headless ones in the `[team-machine] session <id>` handshake.
fn session_id_in_screen(screen: &str, mut accepts: impl FnMut(&str) -> bool) -> Option<String> {
    screen
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
        .filter(|token| crate::session_id::is_canonical(token))
        .find(|token| accepts(token))
        .map(str::to_string)
}

fn report_env_failure(request: &CanaryRequest, message: &str) {
    if request.json {
        println!(
            "{}",
            serde_json::json!({ "ok": false, "environment_error": message })
        );
    } else {
        println!("[canary] cannot run: {message}");
    }
}

/// the time left for a session to become ready. a budget the earlier stages already spent says so, since
/// the session was never waited on.
fn ready_budget(deadline: Instant, id: &str) -> Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(
        !remaining.is_zero(),
        "canary time budget was spent before session {id} could be waited on for input readiness"
    );
    Ok(remaining)
}

struct CanaryRun {
    client: DaemonClient,
    dir: PathBuf,
    nonce: String,
    deadline: Instant,
    stages: Vec<(&'static str, u128)>,
    sessions: Arc<Mutex<Vec<String>>>,
    permissions: String,
}

/// the canary's sessions are detached workers in their own process sessions, so a signal ending the
/// canary (e.g. an expired `tm exec` deadline) never reaches them: stop them first or they outlive it.
fn stop_sessions_on_signal(dir: PathBuf, sessions: Arc<Mutex<Vec<String>>>) -> Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP])
        .context("watch canary termination signals")?;
    std::thread::spawn(move || {
        let Some(signal) = signals.forever().next() else {
            return;
        };
        let ids = sessions.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for id in &ids {
            stop_canary_session(&dir, id);
        }
        let _ = std::fs::remove_dir_all(&dir);
        std::process::exit(128 + signal);
    });
    Ok(())
}

fn stop_canary_session(dir: &Path, id: &str) {
    if crate::commands::control_verbs::stop(id).is_ok() {
        return;
    }
    let Ok(record) = session::load_record(id) else {
        return;
    };
    let cwd = std::fs::canonicalize(&record.cwd).unwrap_or_else(|_| PathBuf::from(&record.cwd));
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if record.pid != 0
        && cwd.starts_with(dir)
        && let Ok(pid) = i32::try_from(record.pid)
    {
        // safety: the record's cwd proves this is a child of this exact
        // disposable canary run, never an unrelated session.
        unsafe {
            let _ = libc::kill(pid, libc::SIGTERM);
        }
    }
}

impl CanaryRun {
    fn execute(&mut self) -> Result<()> {
        let ping = format!("canary-ping-{}", self.nonce);
        let pong = format!("canary-pong-{}", self.nonce);
        let a_log = self.dir.join("a.log");
        let b_log = self.dir.join("b.log");
        let abus = std::env::current_exe().context("resolve current Team Machine binary")?;

        // A only logs what its shell receives; B logs and replies to the ping once. `read` sees exactly the
        // bytes the wrapper injects, so these logs prove the child process got the message.
        let logger = r#"while IFS= read -r line; do printf '%s\n' "$line" >> "$CANARY_OUT"; done"#;
        let responder = r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> "$CANARY_OUT"
  case "$line" in
    *"$CANARY_PING"*)
      if [ ! -e "$CANARY_OUT.sent" ]; then
        : > "$CANARY_OUT.sent"
        "$CANARY_ABUS" send "$CANARY_REPLY_TARGET" -m "$CANARY_REPLY_TEXT" || true
      fi
      ;;
  esac
done"#;

        let agent = self.dir.join(CHAT_AGENT);
        std::fs::write(&agent, "#!/bin/bash\nexec /bin/bash -c \"$1\"\n")
            .and_then(|()| {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))
            })
            .with_context(|| format!("write chat fixture {}", agent.display()))?;

        let stage = Instant::now();
        let spawn_prompt = format!("canary-spawn-prompt-{}", self.nonce);
        let spawn_prompt_log = self.dir.join("spawn-prompt.log");
        self.spawn_with_prompt(
            "canary-spawn-prompt",
            self.chat_command(logger),
            &[("CANARY_OUT", spawn_prompt_log.display().to_string())],
            Some(spawn_prompt.clone()),
        )?;
        self.wait_for_line(&spawn_prompt_log, &spawn_prompt)
            .context("spawn --prompt returned without submitting its first turn to the child")?;
        self.stage("spawn first prompt submitted to the child process", stage);

        let stage = Instant::now();
        let bystander_log = self.dir.join("bystander.log");
        let a_id = self.spawn_chat(
            "canary-a",
            logger,
            &[("CANARY_OUT", a_log.display().to_string())],
        )?;
        let b_id = self.spawn_chat(
            "canary-b",
            responder,
            &[
                ("CANARY_OUT", b_log.display().to_string()),
                ("CANARY_PING", ping.clone()),
                ("CANARY_ABUS", abus.display().to_string()),
                ("CANARY_REPLY_TARGET", a_id.clone()),
                ("CANARY_REPLY_TEXT", pong.clone()),
            ],
        )?;
        // a bystander nobody addresses, so "delivered" can be checked to mean "delivered there and nowhere else".
        let bystander_id = self.spawn_chat(
            "canary-bystander",
            logger,
            &[("CANARY_OUT", bystander_log.display().to_string())],
        )?;
        self.wait_ready(&a_id)?;
        self.wait_ready(&b_id)?;
        self.wait_ready(&bystander_id)?;
        self.stage("spawned 3 chat sessions reached input readiness", stage);

        // the real client path: POST /send on the daemon with a minted client_message_id, so the exactly-once
        // contract is testable end to end.
        let stage = Instant::now();
        let source = crate::authorization::current_session()
            .unwrap_or_else(|| format!("canary@{}", std::process::id()));
        let delivery: crate::delivery::SendDelivery = self.client.post_json(
            &session_path(&b_id, "send"),
            &serde_json::json!({
                "text": ping,
                "enter": true,
                "source_session": source,
                "client_message_id": format!("canary:{}:ping", self.nonce),
            }),
        )?;
        let status = serde_json::to_string(&delivery).unwrap_or_default();
        self.wait_for_line(&b_log, &ping).with_context(|| {
            format!("ping never reached B's child process (delivery status was {status})")
        })?;
        self.stage("ping delivered to the target child process", stage);

        let stage = Instant::now();
        self.wait_for_line(&a_log, &pong)
            .context("pong from B never reached A's child process")?;
        let expected_attribution = format!("agent mail from {b_id}");
        let a_text = std::fs::read_to_string(&a_log).unwrap_or_default();
        anyhow::ensure!(
            a_text.contains(&expected_attribution),
            "pong arrived without agent attribution: expected `{expected_attribution}` in {}",
            a_log.display()
        );
        self.stage("pong received with correct agent attribution", stage);

        let stage = Instant::now();
        let b_text = std::fs::read_to_string(&b_log).unwrap_or_default();
        let ping_copies = b_text.matches(&ping).count();
        let pong_copies = a_text.matches(&pong).count();
        anyhow::ensure!(
            ping_copies == 1 && pong_copies == 1,
            "duplicate delivery: ping arrived {ping_copies}x, pong {pong_copies}x (evidence: {}, {})",
            b_log.display(),
            a_log.display()
        );
        self.stage("exactly-once delivery in both directions", stage);

        let queued = self.queued_mail_case(&a_id, &a_log)?;
        self.isolation_case(
            &[
                (b_id.as_str(), b_log.as_path(), vec![ping.as_str()]),
                (a_id.as_str(), a_log.as_path(), vec![pong.as_str(), &queued]),
            ],
            (bystander_id.as_str(), bystander_log.as_path()),
        )?;

        self.attached_case(&abus, logger)?;
        self.legacy_wrapper_case()?;
        self.shell_refusal_case()?;
        Ok(())
    }

    fn shell_refusal_case(&mut self) -> Result<()> {
        let stage = Instant::now();
        let log = self.dir.join("shell.log");
        let text = format!("canary-shell-chat-{}", self.nonce);
        let probe = format!("canary-shell-probe-{}", self.nonce);
        let fence = format!("canary-shell-fence-{}", self.nonce);
        let logger = r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> "$CANARY_OUT"
  if [ "$line" = "$CANARY_FENCE" ]; then break; fi
done"#;
        let id = self.spawn_with_prompt(
            "canary-shell",
            vec!["bash".into(), "-c".into(), logger.into()],
            &[
                ("CANARY_OUT", log.display().to_string()),
                ("CANARY_FENCE", fence.clone()),
            ],
            None,
        )?;
        self.wait_ready(&id)?;
        let input = |line: &str| -> Result<()> {
            let _: serde_json::Value = self.client.post_json(
                &session_path(&id, "input"),
                &serde_json::json!({
                    "bytes_b64": base64::engine::general_purpose::STANDARD
                        .encode(format!("{line}\r")),
                }),
            )?;
            Ok(())
        };
        input(&probe)?;
        self.wait_for_line(&log, &probe)
            .context("shell logger did not receive its terminal-input positive control")?;
        let refused = self
            .client
            .post_json::<_, crate::delivery::SendDelivery>(
                &session_path(&id, "send"),
                &serde_json::json!({
                    "text": text,
                    "enter": true,
                    "source_session": crate::authorization::current_session()
                        .unwrap_or_else(|| format!("canary@{}", std::process::id())),
                    "client_message_id": format!("canary:{}:shell", self.nonce),
                }),
            )
            .map(|delivery| serde_json::to_string(&delivery).unwrap_or_default());
        anyhow::ensure!(
            refused.as_ref().is_err_and(
                |error| format!("{error:#}").contains("shell sessions do not accept chat")
            ),
            "shell session {id} did not refuse chat: {refused:?}"
        );
        input(&fence)?;
        self.wait_for_line(&log, &fence)
            .context("shell logger did not process its final terminal-input fence")?;
        let body = std::fs::read_to_string(&log).context("read fenced shell evidence")?;
        let leaked = body.contains(&text);
        anyhow::ensure!(
            !leaked,
            "refused chat still reached shell {id} ({})",
            log.display()
        );
        self.stage(
            "shell session refuses chat and its child sees nothing",
            stage,
        );
        Ok(())
    }

    /// the durable-mailbox delivery path. a send held back for any reason is written to the recipient's
    /// mailbox by the daemon and submitted later by its own idle nudge: a second delivery path with the
    /// same obligations as a live send (submitted to the child, exactly once) plus a third: the durable row
    /// may be consumed only once submission is real, or a swallowed Enter loses the message with no row left.
    /// `mailbox::deliver` is the exact call the daemon's hold path makes, so this drives the real queue.
    fn queued_mail_case(&mut self, id: &str, log: &Path) -> Result<String> {
        let stage = Instant::now();
        let scope = crate::scope::resolve(&self.dir);
        let text = format!("canary-queued-{}", self.nonce);
        crate::mailbox::deliver(&scope, "canary", id, &text, None, None)
            .context("write the pending-delivery row the daemon's hold path writes")?;

        self.wait_for_line(log, &text).with_context(|| {
            format!(
                "queued mail was never SUBMITTED to {id}'s child process — the idle nudge \
                 either never fired or inserted the text without submitting it"
            )
        })?;

        loop {
            let unread = crate::mailbox::read_unread(&scope, id)
                .with_context(|| format!("read pending mail for {id}"))?;
            if !unread.iter().any(|message| message.body == text) {
                break;
            }
            self.tick(|| {
                format!("submitted mail is still pending for {id} — it will be delivered again")
            })?;
        }
        let copies = std::fs::read_to_string(log)
            .unwrap_or_default()
            .matches(&text)
            .count();
        anyhow::ensure!(
            copies == 1,
            "duplicate queued delivery: message arrived {copies}x (evidence: {})",
            log.display()
        );

        let all = crate::mailbox::read_all(&scope, id)
            .with_context(|| format!("read retained mail for {id}"))?;
        anyhow::ensure!(
            all.iter().any(|message| message.body == text),
            "consumed mail vanished from {id}'s durable store instead of being retained as evidence"
        );
        self.stage(
            "queued mail submitted to the child exactly once, then consumed",
            stage,
        );
        Ok(text)
    }

    /// nothing addressed to one session may surface in another. every text in `addressed` is checked
    /// against every other session's child log and durable mailbox, covering both delivery paths: a message
    /// reaching a session it was not addressed to makes the recipient act on someone else's instruction.
    fn isolation_case(
        &mut self,
        addressed: &[(&str, &Path, Vec<&str>)],
        bystander: (&str, &Path),
    ) -> Result<()> {
        let stage = Instant::now();
        let (bystander_id, bystander_log) = bystander;
        let mut inboxes: Vec<(&str, &Path)> =
            addressed.iter().map(|(id, log, _)| (*id, *log)).collect();
        inboxes.push(bystander);

        for (owner, _, texts) in addressed {
            for text in texts {
                for (other, other_log) in &inboxes {
                    if other == owner {
                        continue;
                    }
                    let leaked = std::fs::read_to_string(other_log)
                        .map(|body| body.contains(*text))
                        .unwrap_or(false);
                    anyhow::ensure!(
                        !leaked,
                        "FANOUT: text addressed to {owner} also reached {other} \
                         (`{text}` found in {})",
                        other_log.display()
                    );
                }
            }
        }

        // the bystander was addressed by nothing, so its mailbox must be empty too.
        let scope = crate::scope::resolve(&self.dir);
        let unread = crate::mailbox::read_unread(&scope, bystander_id).unwrap_or_default();
        anyhow::ensure!(
            unread.is_empty(),
            "FANOUT: unaddressed bystander {bystander_id} has {} queued message(s): {:?}",
            unread.len(),
            unread.iter().map(|m| m.body.as_str()).collect::<Vec<_>>()
        );
        // positive control: an empty bystander log proves isolation only if that log would have captured a
        // message it was sent, so address it now through the same daemon path and require arrival.
        let probe = format!("canary-bystander-probe-{}", self.nonce);
        let delivery: crate::delivery::SendDelivery = self.client.post_json(
            &session_path(bystander_id, "send"),
            &serde_json::json!({
                "text": probe,
                "enter": true,
                "source_session": crate::authorization::current_session()
                    .unwrap_or_else(|| format!("canary@{}", std::process::id())),
                "client_message_id": format!("canary:{}:bystander", self.nonce),
            }),
        )?;
        let status = serde_json::to_string(&delivery).unwrap_or_default();
        self.wait_for_line(bystander_log, &probe).with_context(|| {
            format!(
                "bystander {bystander_id} could not receive a message it WAS addressed \
                 (delivery status {status}) — every isolation assertion above was vacuous"
            )
        })?;
        self.stage(
            "no message reached a session it was not addressed to (bystander proven receptive)",
            stage,
        );
        Ok(())
    }

    /// the mixed-version axis: a live session whose wrapper predates the submit contract. legacy wrappers
    /// are unversioned and answer a send with the frozen v1 literal `inserted`. the daemon must map that to
    /// an honest non-delivered `Inserted` status, never a 5xx that drops the message and never a pending
    /// row (the text already sits in the legacy composer, so queueing would deliver twice). the fixture
    /// speaks the legacy protocol as raw data on its own socket, so no control.rs refactor can silently
    /// update the snapshot.
    fn legacy_wrapper_case(&mut self) -> Result<()> {
        use std::io::{BufRead, BufReader, Write};

        let stage = Instant::now();
        let id = format!("ab-canary-legacy-{}", self.nonce);
        let scope = crate::scope::resolve(&self.dir);
        let socket_path = crate::paths::socket_path(&id)?;
        let _ = std::fs::remove_file(&socket_path);
        let listener = std::os::unix::net::UnixListener::bind(&socket_path)
            .context("bind legacy fixture socket")?;
        let fixture = std::thread::spawn(move || {
            // liveness probes and other verbs get "ok"; a send gets the pinned legacy reply. the thread parks in
            // accept() until the canary exits (unlinking the socket does not wake it), bounded by the CLI's lifetime.
            while let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let kind = serde_json::from_str::<serde_json::Value>(line.trim())
                    .ok()
                    .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_string));
                let reply: &[u8] = if kind.as_deref() == Some("send") {
                    b"inserted\n"
                } else {
                    b"ok\n"
                };
                let _ = reader.get_mut().write_all(reply);
            }
        });

        let mut record = legacy_fixture_record(&id, &scope, &self.dir, &socket_path);
        record.pid = std::process::id();
        session::write_record(&record).context("write legacy fixture record")?;

        let outcome = (|| -> Result<()> {
            let text = format!("canary-legacy-{}", self.nonce);
            let delivery: crate::delivery::SendDelivery = self.client.post_json(
                &session_path(&id, "send"),
                &serde_json::json!({
                    "text": text,
                    "enter": true,
                    "source_session": crate::authorization::current_session()
                        .unwrap_or_else(|| format!("canary@{}", std::process::id())),
                    "client_message_id": format!("canary:{}:legacy", self.nonce),
                }),
            )?;
            anyhow::ensure!(
                matches!(delivery, crate::delivery::SendDelivery::Inserted { .. }),
                "legacy `inserted` reply must map to an honest Inserted status, got {}",
                serde_json::to_string(&delivery).unwrap_or_default()
            );
            let queued = crate::mailbox::read_unread(&scope, &id).unwrap_or_default();
            anyhow::ensure!(
                queued.is_empty(),
                "legacy insert must not also queue pending mail (the composer already \
                 holds the text; a mailbox row would deliver it twice) — found {} row(s)",
                queued.len()
            );
            Ok(())
        })();

        let _ = std::fs::remove_file(&socket_path);
        let _ = crate::paths::record_path(&id).map(std::fs::remove_file);
        drop(fixture);

        outcome?;
        self.stage(
            "legacy (unversioned) wrapper reply maps to Inserted, no 5xx, no double-queue",
            stage,
        );
        Ok(())
    }

    /// the interactive axis: a session with a real controlling TTY and no human typing must still have a
    /// daemon send submitted: text inserted without Enter never reaches the child's `read`, and this stage
    /// times out.
    fn attached_case(&mut self, abus: &Path, logger: &str) -> Result<()> {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};

        let stage = Instant::now();
        let log = self.dir.join("attached.log");
        let text = format!("canary-attached-{}", self.nonce);
        let slug = format!("canary-att-{}", self.nonce);

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("open canary pty")?;
        // this stage drives the foreground wrapper directly, so it states the permission set `run` would pass.
        let mut command = CommandBuilder::from_argv(vec![
            abus.as_os_str().to_owned(),
            "_session".into(),
            "--slug".into(),
            slug.clone().into(),
            "--permissions".into(),
            self.permissions.clone().into(),
            "--".into(),
            self.dir.join(CHAT_AGENT).into(),
            logger.into(),
        ]);
        command.cwd(&self.dir);
        command.env("CANARY_OUT", log.as_os_str());
        command.env("TERM", "xterm-256color");
        // a zero-model-cost shell fixture must not inherit the caller's runner or provider-account
        // attribution: a rate-limited agent launching a deploy would make the shell look wedged.
        for key in crate::commands::spawn::LAUNCH_METADATA_ENV_KEYS {
            command.env_remove(key);
        }
        command.env(crate::session::ROSTER_HIDDEN_ENV, "1");
        for key in [
            crate::accounts::LAUNCH_ACCOUNT_ENV,
            "TM_CODEX_ACCOUNT",
            "TM_CODEX_HOME",
            "CODEX_HOME",
            "TM_CLAUDE_ACCOUNT",
            "TM_CLAUDE_CONFIG",
            "CLAUDE_CONFIG_DIR",
        ] {
            command.env_remove(key);
        }
        let mut child = pair
            .slave
            .spawn_command(command)
            .context("spawn interactive canary session")?;
        drop(pair.slave);
        // drain the PTY so the wrapper never blocks on a full buffer, keeping a bounded copy: an interactive
        // wrapper announces itself with the status badge carrying the session id, which beats guessing from the
        // latest-session pointer while other sessions become live in parallel.
        let mut reader = pair
            .master
            .try_clone_reader()
            .context("clone canary pty reader")?;
        let screen: std::sync::Arc<std::sync::Mutex<Vec<u8>>> = Default::default();
        let drain_screen = std::sync::Arc::clone(&screen);
        let drain = std::thread::spawn(move || {
            let mut sink = [0u8; 4096];
            while let Ok(count) = reader.read(&mut sink) {
                if count == 0 {
                    break;
                }
                let mut captured = drain_screen.lock().expect("canary screen lock");
                if captured.len() < 256 * 1024 {
                    captured.extend_from_slice(&sink[..count]);
                }
            }
        });

        let id = loop {
            let announced = {
                let captured = screen.lock().expect("canary screen lock");
                session_id_in_screen(&String::from_utf8_lossy(&captured), |id| {
                    session::load_record(id).is_ok_and(|record| session::is_record_live(&record))
                })
            };
            if let Some(id) = announced
                && let Ok(record) = session::load_record(&id)
                && session::is_record_live(&record)
            {
                anyhow::ensure!(
                    !record.headless,
                    "PTY-wrapped canary session recorded as headless — the attached case would prove nothing"
                );
                break id;
            }
            self.tick(|| format!("interactive session `{slug}` never became live"))?;
        };
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(id.clone());
        self.wait_ready(&id)?;

        let delivery: crate::delivery::SendDelivery = self.client.post_json(
            &session_path(&id, "send"),
            &serde_json::json!({
                "text": text,
                "enter": true,
                "source_session": crate::authorization::current_session()
                    .unwrap_or_else(|| format!("canary@{}", std::process::id())),
                "client_message_id": format!("canary:{}:attached", self.nonce),
            }),
        )?;
        let status = serde_json::to_string(&delivery).unwrap_or_default();
        self.wait_for_line(&log, &text).with_context(|| {
            format!(
                "attached (headless=false) send was never SUBMITTED to the child — text inserted \
                 without Enter or held (delivery status was {status})"
            )
        })?;
        let copies = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches(&text)
            .count();
        anyhow::ensure!(
            copies == 1,
            "duplicate attached delivery: message arrived {copies}x (evidence: {})",
            log.display()
        );
        self.stage(
            "attached (headless=false) send submitted exactly once",
            stage,
        );

        stop_canary_session(&self.dir, &id);
        let _ = child.wait();
        drop(pair.master);
        let _ = drain.join();
        Ok(())
    }

    fn chat_command(&self, script: &str) -> Vec<String> {
        vec![
            self.dir.join(CHAT_AGENT).display().to_string(),
            script.to_string(),
        ]
    }

    fn spawn_chat(&mut self, label: &str, script: &str, env: &[(&str, String)]) -> Result<String> {
        self.spawn_with_prompt(label, self.chat_command(script), env, None)
    }

    fn spawn_with_prompt(
        &mut self,
        label: &str,
        command: Vec<String>,
        env: &[(&str, String)],
        prompt: Option<String>,
    ) -> Result<String> {
        let request = SpawnRequest {
            launch: crate::commands::spawn::LaunchSpec {
                permissions: Some(self.permissions.clone()),
                prompt_override: prompt,
                ..Default::default()
            },
            finish_notice_muted: false,
            spawner_id: None,
            cwd: Some(self.dir.clone()),
            target_cwd: None,
            cwd_implicit: false,
            exec_explicit_cwd: false,
            machine: None,
            here: false,
            parent_id: crate::authorization::current_session(),
            adopt_session_id: None,
            kept_brief: None,
            command,
            inline_mode: Some(crate::config_engine::RunnerMode::Terminal),
            inline_capture_provider_raw: Some(false),
            sidecars_off: true,
            throttle_interval_ms: None,
            lifecycle_managed: false,
            dry_run: false,
            json: false,
            quiet: true,
            env: env
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .chain([(
                    crate::session::ROSTER_HIDDEN_ENV.to_string(),
                    "1".to_string(),
                )])
                .collect(),
            stdin_b64: None,
            pty_raw_output: false,
            idle: false,
            tier_via_named_agent: false,
            wait: false,
            wait_timeout: None,
            launch_account: None,
            privilege_origin: None,
            launch_token: None,
        };
        let resolve = || -> Result<SpawnRequest> {
            let mut resolved = crate::commands::spawn::resolved_spawn_request(&request)
                .with_context(|| format!("resolve {label}"))?;
            resolved.env.insert(
                crate::commands::spawn::FIRST_PROMPT_ACTOR_ENV.to_string(),
                serde_json::to_string(&crate::events::ActionActor::system("canary"))?,
            );
            Ok(resolved)
        };
        let resolved = resolve()?;
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let id =
            crate::commands::spawn::relaunch_on_revision_change(resolved, resolve, |request| {
                anyhow::ensure!(
                    Instant::now() < self.deadline,
                    "canary deadline reached before spawning {label}"
                );
                crate::commands::spawn::spawn_detached(request)
            })
            .with_context(|| format!("spawn {label}"))?;
        sessions.push(id.clone());
        Ok(id)
    }

    fn wait_ready(&self, id: &str) -> Result<()> {
        let remaining = ready_budget(self.deadline, id)?;
        crate::commands::spawn::wait_for_ready(id, remaining)
            .with_context(|| format!("canary worker {id} was not send-ready"))?;
        anyhow::ensure!(
            Instant::now() <= self.deadline,
            "canary worker {id} became ready only after the canary deadline"
        );
        Ok(())
    }

    fn wait_for_line(&self, log: &Path, needle: &str) -> Result<()> {
        loop {
            if std::fs::read_to_string(log)
                .map(|text| text.contains(needle))
                .unwrap_or(false)
            {
                return Ok(());
            }
            self.tick(|| {
                format!(
                    "timed out waiting for `{needle}` in {} (file {})",
                    log.display(),
                    if log.exists() { "exists" } else { "missing" }
                )
            })?;
        }
    }

    fn tick(&self, timeout_message: impl Fn() -> String) -> Result<()> {
        anyhow::ensure!(Instant::now() < self.deadline, "{}", timeout_message());
        std::thread::sleep(POLL);
        std::io::stdout().flush().ok();
        Ok(())
    }

    fn stage(&mut self, name: &'static str, started: Instant) {
        self.stages.push((name, started.elapsed().as_millis()));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{CANARY_CALLER_GRANTS, CANARY_SESSION_GRANTS};

    #[test]
    fn canary_setup_requires_owned_state_and_narrow_grants() {
        // the fixture writes only where the caller asked and only into a throwaway directory, so no command
        // that finds a real state directory empty can invent authority for it.
        {
            let error =
                crate::serve::require_disposable_state_home(Path::new("/"), "--seed-fixture")
                    .expect_err("a directory outside the temp root must be refused");
            assert!(
                error.to_string().contains("system temporary directory"),
                "{error}"
            );

            let disposable = tempfile::tempdir_in(std::env::temp_dir()).expect("disposable home");
            crate::serve::require_disposable_state_home(disposable.path(), "--seed-fixture")
                .expect("a directory beneath the temp root is a fixture");
            assert!(
                crate::serve::require_disposable_state_home(
                    &std::env::temp_dir(),
                    "--seed-fixture"
                )
                .is_err(),
                "the shared temp root itself is not a disposable home"
            );
        }

        {
            for &(action, scope) in CANARY_SESSION_GRANTS.iter().chain(CANARY_CALLER_GRANTS) {
                action
                    .parse::<crate::authorization::Action>()
                    .unwrap_or_else(|error| panic!("{action}: {error}"));
                assert_eq!(scope, "network", "{action}");
            }
            let caller: std::collections::BTreeSet<_> = CANARY_CALLER_GRANTS.iter().collect();
            for grant in CANARY_SESSION_GRANTS {
                assert!(
                    caller.contains(grant),
                    "the caller delegates the session set, so it must hold {grant:?}"
                );
            }
            assert!(
                !CANARY_SESSION_GRANTS.contains(&("session.spawn", "network")),
                "canary sessions never spawn; granting it would hide a real spawn regression"
            );
        }
    }
}
