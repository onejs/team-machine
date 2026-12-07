//! `tm show turns <session>`, the W1a user-visible deliverable: a
//! session's conversation turns with the activity grouped under each.

use super::truncate_one_line as truncate;
use std::io::{self, Write};

use anyhow::Result;

use crate::activity::Activity;
use crate::cli::TurnsRequest;
use crate::events::read_all;
use crate::external_codex::ExternalCodexSession;
use crate::session;
use crate::turns::{Turn, build_turns};

#[derive(Default, serde::Deserialize)]
struct FinishAttribution {
    finished_at_ms: Option<u64>,
    lifecycle_cause: Option<String>,
    finish_result: Option<String>,
    exit_code: Option<i32>,
}

impl FinishAttribution {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        if self.finished_at_ms.is_none() {
            return Ok(());
        }
        write!(out, "session finished")?;
        if let Some(cause) = &self.lifecycle_cause {
            write!(out, " · {}", truncate(cause, 240))?;
        }
        if let Some(code) = self.exit_code {
            write!(out, " · process exit code {code}")?;
        }
        writeln!(out)?;
        if let Some(result) = &self.finish_result {
            writeln!(out, "finish result · {}", truncate(result, 240))?;
        }
        Ok(())
    }
}

pub fn run(request: TurnsRequest) -> Result<i32> {
    let (record_id, turns, remote_trimmed, finish) = load(&request)?;
    render(&request, &record_id, turns, remote_trimmed, &finish)
}

/// The last `last` turns of a session on any machine, the open one included
/// with whatever it has produced so far.
pub(crate) fn recent(session: &str, last: usize) -> Result<Vec<Turn>> {
    let request = TurnsRequest {
        session: session.to_string(),
        machine: None,
        json: true,
        final_output: false,
        last: Some(last),
        since_ms: None,
        all: false,
    };
    let mut turns = load(&request)?.1;
    crate::turns::TurnsWindow {
        last: Some(last),
        ..Default::default()
    }
    .apply(&mut turns);
    Ok(turns)
}

fn load(request: &TurnsRequest) -> Result<(String, Vec<Turn>, bool, FinishAttribution)> {
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());
    // An explicit native Codex id has a direct filename lookup. Use it
    // before the daemon like `tm show summary` does: team-machine session ids
    // never carry the `cx-` prefix, so this cannot shadow a live record,
    // and it keeps a local archive read from paying a peer round trip.
    if request.machine.is_none()
        && id.starts_with("cx-")
        && let Some(external) = crate::external_codex::find(&id)?
    {
        let turns = external_turns(&external);
        return Ok((external.id, turns, false, FinishAttribution::default()));
    }
    Ok(match session::load_record(&id) {
        Ok(record) => {
            if request.machine.is_some() {
                let local_view = serde_json::to_value(&record)?;
                crate::commands::federated::ensure_machine(
                    &local_view,
                    request.machine.as_deref(),
                )?;
            }
            let events = read_all(&record.events_path)?;
            let lifecycle_cause =
                if record.finished_at_ms.is_some() && !request.json && !request.final_output {
                    crate::events::read_cause_history(&record.events_path)?.and_then(|history| {
                        history.display_cause().map(|receipt| receipt.summary())
                    })
                } else {
                    None
                };
            let finish = FinishAttribution {
                finished_at_ms: record.finished_at_ms,
                lifecycle_cause,
                exit_code: record.exit_code,
                finish_result: record.finish_result,
            };
            (record.id, build_turns(&events), false, finish)
        }
        Err(local_err) => crate::commands::federated::remote_or_local_archive(
            fetch_remote_turns(&id, request),
            |remote_err| {
                let remote_err = crate::commands::federated::session_lookup_error(
                    remote_err,
                    &id,
                    Some(&local_err),
                );
                // The daemon only knows team-machine records. A miss falls
                // through to the native archive like `tm show summary` does, so a
                // `cx-` id the fast path above missed (or a bare native id)
                // still resolves. An explicit machine stays authoritative.
                if request.machine.is_none()
                    && let Some(external) = crate::external_codex::find(&id)?
                {
                    return Ok((
                        external.id.clone(),
                        external_turns(&external),
                        false,
                        FinishAttribution::default(),
                    ));
                }
                Err(remote_err)
            },
        )?,
    })
}

/// The turn count text output keeps: `--last`, else the default unless `--all`.
/// Machine readable output stays complete unless `--last` is given.
fn turn_limit(request: &TurnsRequest) -> Option<usize> {
    match request.last {
        Some(last) => Some(last),
        None if request.final_output
            || request.json
            || request.all
            || request.since_ms.is_some() =>
        {
            None
        }
        None => Some(DEFAULT_TURNS),
    }
}

/// Returns whether the owner trimmed the list, which leaves the total unknown.
fn fetch_remote_turns(
    id: &str,
    request: &TurnsRequest,
) -> Result<(String, Vec<Turn>, bool, FinishAttribution)> {
    let client = crate::commands::federated::DaemonClient::load_for_session_with_reconnect(
        id,
        std::time::Duration::from_secs(17),
    )?;
    let view = if request.json && !request.final_output && request.machine.is_none() {
        None
    } else {
        Some(crate::commands::federated::get_session_view_with_client(
            &client,
            id,
            request.machine.as_deref(),
        )?)
    };
    let mut path = crate::commands::federated::session_path(id, "turns");
    let limit = turn_limit(request);
    let mut query = Vec::new();
    if let Some(limit) = limit {
        query.push(format!("last={limit}"));
    }
    if let Some(since_ms) = request.since_ms {
        query.push(format!("since_ms={since_ms}"));
    }
    if !query.is_empty() {
        path.push('?');
        path.push_str(&query.join("&"));
    }
    let turns: Vec<Turn> = client.get_json(&path)?;
    // an older owner ignores `last` and answers the whole list, so the total is known
    let trimmed = limit.is_some_and(|limit| turns.len() == limit);
    let record_id = view
        .as_ref()
        .and_then(|view| view.get("id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(id)
        .to_string();
    let finish = view
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    Ok((record_id, turns, trimmed, finish))
}

/// Project a native Codex archive session into turns through the same
/// [`build_turns`] fold team-machine sessions use, so `show turns` groups
/// identically no matter which store the session came from. Each
/// `user_message` opens a turn; a `turn_end` closes it. Native rows carry
/// no turn bracketing of their own.
fn external_turns(session: &ExternalCodexSession) -> Vec<Turn> {
    use crate::events::{Confidence, Event, TurnStatus, TurnTrigger};
    const SOURCE: &str = "codex_native";
    let mut events = Vec::new();
    let mut counter = 0u32;
    let mut open: Option<String> = None;
    // Whether the open turn already holds a row. A second `user_message`
    // rotates the turn; the first row of a turn never closes it.
    let mut open_has_row = false;
    for entry in &session.entries {
        match entry.kind.as_str() {
            "user_message" => {
                if open_has_row && let Some(turn_id) = open.take() {
                    // A new prompt is not proof the old turn finished
                    // cleanly; mirror the tracker's rotation status.
                    events.push(Event::TurnEnd {
                        ts_ms: entry.ts_ms,
                        turn_id,
                        status: TurnStatus::Unknown,
                        source: SOURCE.to_string(),
                        error: None,
                    });
                }
                if open.is_none() {
                    counter += 1;
                    let turn_id = format!("turn-{}-{counter}", session.id);
                    events.push(Event::TurnStart {
                        ts_ms: entry.ts_ms,
                        turn_id: turn_id.clone(),
                        native_turn_id: None,
                        trigger: TurnTrigger::UserPrompt,
                        source: SOURCE.to_string(),
                    });
                    open = Some(turn_id);
                }
                events.push(Event::Activity {
                    ts_ms: entry.ts_ms,
                    turn_id: open.clone(),
                    source: SOURCE.to_string(),
                    confidence: Confidence::Exact,
                    activity: Activity::UserMessage {
                        text: entry.text.clone(),
                        session_id: None,
                        message_id: None,
                    },
                });
                open_has_row = true;
            }
            "turn_end" => {
                if let Some(turn_id) = open.take() {
                    events.push(Event::TurnEnd {
                        ts_ms: entry.ts_ms,
                        turn_id,
                        status: TurnStatus::Completed,
                        source: SOURCE.to_string(),
                        error: None,
                    });
                }
                open_has_row = false;
            }
            "assistant_message" | "tool_call" => {
                if open.is_none() {
                    // Leading rows before any user message still belong to a
                    // turn; nothing observed what opened it.
                    counter += 1;
                    let turn_id = format!("turn-{}-{counter}", session.id);
                    events.push(Event::TurnStart {
                        ts_ms: entry.ts_ms,
                        turn_id: turn_id.clone(),
                        native_turn_id: None,
                        trigger: TurnTrigger::Unknown,
                        source: SOURCE.to_string(),
                    });
                    open = Some(turn_id);
                }
                let activity = if entry.kind == "tool_call" {
                    // Native tool rows serialize as `{name}: {args}`.
                    let (tool, args) = entry
                        .text
                        .split_once(": ")
                        .unwrap_or((entry.text.as_str(), ""));
                    Activity::ToolCall {
                        call_id: None,
                        tool: tool.to_string(),
                        args_preview: args.to_string(),
                        // Archive rows are completed calls by construction.
                        status: crate::activity::ToolStatus::Done,
                        result: None,
                    }
                } else {
                    Activity::AssistantMessage {
                        text: entry.text.clone(),
                        model: session.model.clone(),
                        effort: None,
                    }
                };
                events.push(Event::Activity {
                    ts_ms: entry.ts_ms,
                    turn_id: open.clone(),
                    source: SOURCE.to_string(),
                    confidence: Confidence::Exact,
                    activity,
                });
                open_has_row = true;
            }
            _ => {}
        }
    }
    build_turns(&events)
}

/// Text output is a bounded summary: the newest turns, each with its newest
/// activity rows. `--all` lifts both bounds; `--last N` sets the turn count.
/// Machine readable output (`--json`, `--final`) stays complete unless
/// `--last` is given.
const DEFAULT_TURNS: usize = 10;
const DEFAULT_ROWS_PER_TURN: usize = 5;

fn render(
    request: &TurnsRequest,
    record_id: &str,
    mut turns: Vec<Turn>,
    remote_trimmed: bool,
    finish: &FinishAttribution,
) -> Result<i32> {
    let total = turns.len();
    crate::turns::TurnsWindow {
        last: turn_limit(request),
        since_ms: request.since_ms,
        ..Default::default()
    }
    .apply(&mut turns);
    let turns = turns.as_slice();
    let total = if request.since_ms.is_some() {
        turns.len()
    } else {
        total
    };
    if request.final_output {
        let final_output = crate::turns::extract_final_output(record_id, turns);
        if request.json {
            let json = serde_json::to_string_pretty(&final_output)?;
            println!("{json}");
            return Ok(0);
        }
        // a final taken from an older turn, or from a turn still in flight, reads as
        // the session's latest answer unless the note says otherwise. with no
        // message in scope stdout stays empty, so the open-turn and empty cases
        // get a note too instead of exiting silent.
        let newest = turns.last();
        match (&final_output, newest) {
            (Some(output), Some(newest)) => {
                let from_newest = output.turn_id == newest.turn_id;
                if newest.status.is_none() {
                    let turn = newest.turn_id.as_deref().unwrap_or("unnumbered");
                    if from_newest {
                        eprintln!(
                            "note: turn {turn} is still open; this message is from inside it"
                        );
                    } else {
                        eprintln!(
                            "note: turn {turn} is still open; this final is from turn {}",
                            output.turn_id.as_deref().unwrap_or("unnumbered")
                        );
                    }
                } else if !from_newest {
                    eprintln!(
                        "note: newest turn has no message; this final is from turn {}",
                        output.turn_id.as_deref().unwrap_or("unnumbered")
                    );
                }
            }
            (None, Some(newest)) => {
                let turn = newest.turn_id.as_deref().unwrap_or("unnumbered");
                if newest.status.is_none() {
                    eprintln!("note: turn {turn} is still open; it has no message yet");
                } else if turns.len() < total || remote_trimmed {
                    eprintln!(
                        "note: no message in the newest {} turn(s); older turns were not searched",
                        turns.len()
                    );
                } else {
                    eprintln!("note: no turn has a message; this session has no final");
                }
            }
            (None, None) => {
                eprintln!("note: session has no turns yet");
            }
            // unreachable: the output is drawn from these turns.
            (Some(_), None) => {}
        }
        if let Some(output) = final_output {
            let mut out = io::stdout().lock();
            write!(out, "{}", output.text)?;
            if !output.text.ends_with('\n') {
                writeln!(out)?;
            }
            out.flush()?;
        }
        return Ok(0);
    }

    if request.json {
        let json = serde_json::to_string_pretty(turns)?;
        println!("{json}");
        return Ok(0);
    }

    let mut out = io::stdout().lock();
    if remote_trimmed {
        writeln!(out, "## session {record_id} — newest {total} turn(s)")?;
    } else {
        writeln!(out, "## session {record_id} — {total} turn(s)")?;
    }
    finish.write(&mut out)?;
    let row_limit = if request.all || request.since_ms.is_some() {
        usize::MAX
    } else {
        DEFAULT_ROWS_PER_TURN
    };
    let mut rows_hidden = 0;
    for turn in turns {
        writeln!(out)?;
        write_turn_header(&mut out, turn)?;
        let hidden = turn.activities.len().saturating_sub(row_limit);
        rows_hidden += hidden;
        if hidden > 0 {
            writeln!(out, "    … {hidden} earlier activity row(s) hidden")?;
        }
        for row in &turn.activities[hidden..] {
            writeln!(out, "    {}", summarize_activity(&row.activity))?;
        }
    }
    if remote_trimmed {
        writeln!(
            out,
            "\nshowing the newest {total} turns, {rows_hidden} activity rows hidden; older turns, if any, were not fetched; --all for everything, --last N for more turns, or pipe to sed -n"
        )?;
    } else if turns.len() < total || rows_hidden > 0 {
        writeln!(
            out,
            "\nshowing newest {} of {total} turns, {rows_hidden} activity rows hidden; --all for everything, --last N for more turns, or pipe to sed -n",
            turns.len()
        )?;
    }
    out.flush()?;
    Ok(0)
}

fn write_turn_header(out: &mut impl Write, turn: &Turn) -> io::Result<()> {
    let id = turn.turn_id.as_deref().unwrap_or("(untracked)");
    let trigger = turn
        .trigger
        .map(|t| format!("{t:?}").to_ascii_lowercase())
        .unwrap_or_else(|| "-".to_string());
    let status = turn
        .status
        .map(|s| format!("{s:?}").to_ascii_lowercase())
        .unwrap_or_else(|| "running".to_string());
    write!(out, "turn {id}  [{trigger} → {status}]")?;
    if let Some(native) = &turn.native_turn_id {
        write!(out, "  (native: {native})")?;
    }
    writeln!(out, "  ·  {} activity row(s)", turn.activities.len())?;
    if let Some(error) = &turn.error {
        writeln!(out, "    error: {error}")?;
    }
    Ok(())
}

/// A one-line summary of an activity row for the human view.
fn summarize_activity(activity: &Activity) -> String {
    match activity {
        Activity::ToolCall {
            call_id: _,
            tool,
            args_preview,
            status,
            result,
        } => {
            let status = format!("{status:?}").to_ascii_lowercase();
            let outcome = match result {
                Some(crate::activity::ToolResult::Ok { .. }) => " (ok)",
                Some(crate::activity::ToolResult::Error { .. }) => " (error)",
                None => "",
            };
            format!("• tool_call {status} {tool}: {args_preview}{outcome}")
        }
        Activity::AssistantMessage { text, .. } => {
            format!("• assistant: {}", truncate(text, 120))
        }
        Activity::ModelUsage { usage, .. } => format!(
            "• usage: {} input ({} cached), {} output ({} reasoning)",
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.output_tokens,
            usage.reasoning_output_tokens
        ),
        Activity::Question {
            prompt, options, ..
        } => {
            let opts = options
                .as_ref()
                .map(|o| {
                    let labels = o
                        .iter()
                        .map(|option| option.label.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(" [{labels}]")
                })
                .unwrap_or_default();
            format!("• question: {}{opts}", truncate(prompt, 100))
        }
        Activity::UserMessage { text, .. } => {
            format!("• user: {}", truncate(text, 120))
        }
        Activity::FileChange {
            path,
            change,
            additions,
            deletions,
            ..
        } => {
            let op = format!("{change:?}").to_ascii_lowercase();
            let adds = additions.map(|a| format!("+{a}")).unwrap_or_default();
            let dels = deletions.map(|d| format!("-{d}")).unwrap_or_default();
            format!("• file_change {op} {path} {adds} {dels}")
        }
        Activity::SessionDiff { files, .. } => {
            format!("• session_diff ({} file(s))", files.len())
        }
        Activity::AccountQuotaRefusal { message } => {
            format!("• account_quota_refusal {}", truncate(message, 120))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{TurnStatus, TurnTrigger};
    use crate::external_codex::ExternalCodexEntry;

    fn entry(seq: u64, kind: &str, text: &str) -> ExternalCodexEntry {
        ExternalCodexEntry {
            seq,
            ts_ms: seq * 1000,
            kind: kind.to_string(),
            text: text.to_string(),
        }
    }

    fn external(entries: Vec<ExternalCodexEntry>) -> ExternalCodexSession {
        ExternalCodexSession {
            id: "cx-test".to_string(),
            native_id: None,
            path: std::path::PathBuf::from("/tmp/cx-test.jsonl"),
            cwd: "/tmp".to_string(),
            scope: "test".to_string(),
            started_at_ms: 0,
            updated_at_ms: 0,
            model: Some("gpt-test".to_string()),
            title: None,
            claimed_team_machine_id: None,
            entries,
        }
    }

    #[test]
    fn native_turn_parser_groups_rows_and_preserves_leading_events() {
        {
            let session = external(vec![
                entry(1, "user_message", "first prompt"),
                entry(2, "assistant_message", "working on it"),
                entry(3, "tool_call", "exec: ls -la"),
                entry(4, "user_message", "second prompt"),
                entry(5, "assistant_message", "done"),
                entry(6, "turn_end", "task complete"),
            ]);
            let turns = external_turns(&session);
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[0].trigger, Some(TurnTrigger::UserPrompt));
            // rotating on a new prompt is not proof the old turn finished.
            assert_eq!(turns[0].status, Some(TurnStatus::Unknown));
            assert_eq!(turns[0].activities.len(), 3);
            assert_eq!(turns[1].trigger, Some(TurnTrigger::UserPrompt));
            assert_eq!(turns[1].status, Some(TurnStatus::Completed));
            assert_eq!(turns[1].activities.len(), 2);
            // native tool rows parse into tool + args preview.
            match &turns[0].activities[2].activity {
                Activity::ToolCall {
                    tool,
                    args_preview,
                    status,
                    ..
                } => {
                    assert_eq!(tool, "exec");
                    assert_eq!(args_preview, "ls -la");
                    assert_eq!(*status, crate::activity::ToolStatus::Done);
                }
                other => panic!("expected tool call, got {other:?}"),
            }
        }

        {
            let session = external(vec![
                entry(1, "assistant_message", "resumed context"),
                entry(2, "user_message", "continue"),
            ]);
            let turns = external_turns(&session);
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[0].trigger, Some(TurnTrigger::Unknown));
            assert_eq!(turns[0].activities.len(), 1);
            assert_eq!(turns[1].trigger, Some(TurnTrigger::UserPrompt));
            // no close signal in the log: the trailing turn stays honestly open.
            assert_eq!(turns[1].status, None);
        }
    }
}
