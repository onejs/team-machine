//! `tm origin <id>`, what created a session in one call.
//!
//! The session→origin inverse of `why` (commit→session) and `explain`
//! (line→session). It answers "find the prompt I gave it the goal": for a
//! session that was handed its task via `tm run` or a relayed
//! `tm send` `/goal …`, it prints
//!
//! 1. how the session launched (command, agent or permission binding, spawning parent),
//! 2. its **first inbound instruction** — the first message in its mailbox,
//!    envelope stripped, tagged with the session that relayed it,
//! 3. the **human turn behind it** — the actual user turn in the relaying
//!    session that triggered the relay, found by ranking that session's human
//!    turns against the instruction text (recency only breaks ties).
//! 4. the **most recent human turns** in the session itself — the CURRENT
//!    mandate. Genesis (1–3) answers "how did this session start"; for a
//!    long-lived orchestrator that first prompt is stale (hours old), and
//!    agents that ran `origin` to verify a *relayed* mandate saw only that
//!    stale turn and wrongly declined valid work. So origin also surfaces the
//!    latest owner turns by default (`-n`, 0 to omit).
//!
//! Before this, that took ~10 manual tool calls walking the spawn/relay tree;
//! the data was always on the record + in the mailbox.

use anyhow::Result;
use serde::Serialize;

use crate::activity::Activity;
use crate::cli::OriginRequest;
use crate::events::{self, Event};
use crate::mailbox;
use crate::relevance::Relevance;
use crate::session;
use crate::timeutil;
use crate::title;

#[derive(Serialize)]
struct Origin {
    session: String,
    harness: String,
    scope: String,
    binding: String,
    launch_command: String,
    started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    /// The first inbound instruction (mail), envelope stripped.
    #[serde(skip_serializing_if = "Option::is_none")]
    instruction: Option<Instruction>,
    /// The human turn in the relaying session that triggered the instruction.
    #[serde(skip_serializing_if = "Option::is_none")]
    human_turn: Option<HumanTurn>,
    /// The most recent human turns in the session itself (the current mandate),
    /// oldest-first. Empty when the session has no substantive human turns of
    /// its own (e.g. a worker driven purely by relayed mail) or when `-n 0`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    recent_turns: Vec<HumanTurn>,
    /// Termination attribution if the session has exited.
    #[serde(skip_serializing_if = "Option::is_none")]
    termination: Option<crate::events::TerminationAttribution>,
    /// Recent lifecycle / control actions recorded against this session.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    actions: Vec<ActionSummary>,
}

#[derive(Serialize)]
struct ActionSummary {
    ts: String,
    action: String,
    actor: String,
    cause: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct Instruction {
    /// The session that relayed this instruction via `send`. `None` when this
    /// is the session's own first prompt (a human-launched or spawn-preset
    /// start), not something another session relayed in.
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
    ts: String,
    text: String,
}

#[derive(Serialize)]
struct HumanTurn {
    session: String,
    seq: u64,
    ts: String,
    text: String,
}

pub fn run(request: OriginRequest) -> Result<i32> {
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());
    let record = session::load_record(&id).map_err(|err| {
        anyhow::anyhow!(
            "origin needs a Team Machine session record for `{id}` ({err:#}). \
             Native-only sessions (cx-…) carry no spawn/relay provenance."
        )
    })?;

    // The originating instruction comes from one of two places, in order:
    //   (a) the first inbound message (a relayed `/goal …` — the incident case),
    //   (b) this session's own first substantive prompt (a human-launched or
    //       spawn-preset start).
    // Whichever it is becomes the instruction shown; the relaying session
    // (message `from`, else the spawning `parent_id`) is what we walk back to
    // for the human turn behind it, querying it with the instruction text.
    let first_mail = mailbox::read_all(&record.scope, &record.id)?
        .into_iter()
        .next();
    // Read the target's own timeline once — used for both its genesis prompt
    // (when nothing was relayed in) and its most-recent human turns.
    let own_events = events::read_all_indexed(&record.events_path).unwrap_or_default();
    let own_prompt = own_first_instruction(&own_events);

    let (instruction, relay_session, trigger_ts) = match first_mail {
        Some(mail) => {
            let relay = real_session(&mail.from);
            let instruction = Instruction {
                from: Some(mail.from),
                seq: Some(mail.seq),
                ts: timeutil::format_timestamp_utc(mail.ts_ms),
                text: mail.body,
            };
            (Some(instruction), relay, mail.ts_ms)
        }
        None => {
            let instruction = own_prompt.as_ref().map(|(seq, ts_ms, text)| Instruction {
                from: None,
                seq: Some(*seq),
                ts: timeutil::format_timestamp_utc(*ts_ms),
                text: text.clone(),
            });
            (instruction, record.parent_id.clone(), record.started_at_ms)
        }
    };

    // The human turn behind it, in the relaying session. Query it with the
    // instruction text so the originating turn outranks a closer-in-time nudge.
    let query_text = instruction.as_ref().map(|i| i.text.as_str()).unwrap_or("");
    let human_turn = relay_session
        .as_deref()
        .and_then(|sid| resolve_human_turn(sid, query_text, trigger_ts));

    // The current mandate: the most recent substantive human turns in the
    // session's OWN timeline. This is what a verifier actually wants when a
    // long-lived session's genesis is stale.
    let recent_turns = recent_human_turns(&own_events, request.recent)
        .into_iter()
        .map(|(seq, ts_ms, text)| HumanTurn {
            session: record.id.clone(),
            seq,
            ts: timeutil::format_timestamp_utc(ts_ms),
            text,
        })
        .collect();

    let live = session::is_record_live(&record);
    let termination = if !live {
        events::read_termination_attribution(&record.events_path)
            .unwrap_or(None)
            .or_else(|| {
                Some(crate::events::TerminationAttribution::unknown_origin(
                    record.last_state_change_ms,
                ))
            })
    } else {
        None
    };
    let actions: Vec<ActionSummary> = events::read_actions(&record.events_path)
        .unwrap_or_default()
        .into_iter()
        .map(|row| ActionSummary {
            ts: timeutil::format_timestamp_utc(row.ts_ms),
            action: row.action.to_string(),
            actor: row.actor.to_string(),
            cause: row.cause.receipt_reason(),
            detail: row.detail,
        })
        .collect();

    let origin = Origin {
        session: record.id.clone(),
        harness: record.harness.as_str().to_string(),
        scope: record.scope.clone(),
        binding: record
            .agent
            .clone()
            .or_else(|| record.permissions.clone())
            .unwrap_or_else(|| "unbound".to_string()),
        launch_command: record.command.join(" "),
        started_at: timeutil::format_timestamp_utc(record.started_at_ms),
        parent_id: record.parent_id.clone(),
        instruction,
        human_turn,
        recent_turns,
        termination,
        actions,
    };

    if request.json {
        println!("{}", serde_json::to_string_pretty(&origin)?);
        return Ok(0);
    }
    print_origin(&origin);
    Ok(0)
}

/// A mail `from` that names an actual session (so it can be walked back).
/// Human-sent mail uses the sentinels `cli`/`user`, which have no session.
fn real_session(from: &str) -> Option<String> {
    (from.starts_with("ab-") || from.starts_with("cx-") || crate::session_id::parse(from).is_some())
        .then(|| from.to_string())
}

/// This session's own first substantive user prompt — the instruction shown
/// (and human-turn query) when no inbound mail relayed the task in. Returns
/// `(seq, ts_ms, text)`.
fn own_first_instruction(events: &[(u64, Event)]) -> Option<(u64, u64, String)> {
    events.iter().find_map(|(seq, event)| match event {
        Event::Activity {
            ts_ms,
            activity: Activity::UserMessage { text, .. },
            ..
        } if title::is_substantive(text) => Some((*seq, *ts_ms, text.clone())),
        _ => None,
    })
}

/// The most recent `n` substantive human turns in a session's own timeline,
/// oldest-first (so they read top-to-bottom like a transcript tail). Filters
/// the same way as genesis (`is_substantive` drops injected mail, nudges, and
/// persona blocks), so this surfaces the owner's real recent turns — the
/// current mandate. `n == 0` returns empty.
fn recent_human_turns(events: &[(u64, Event)], n: usize) -> Vec<(u64, u64, String)> {
    if n == 0 {
        return Vec::new();
    }
    let mut turns: Vec<(u64, u64, String)> = events
        .iter()
        .filter_map(|(seq, event)| match event {
            Event::Activity {
                ts_ms,
                activity: Activity::UserMessage { text, .. },
                ..
            } if title::is_substantive(text) => Some((*seq, *ts_ms, text.clone())),
            _ => None,
        })
        .collect();
    // keep only the last `n`, preserving chronological (oldest-first) order.
    if turns.len() > n {
        turns.drain(0..turns.len() - n);
    }
    turns
}

/// The human turn in `session_id` that best matches `query` (the relayed
/// instruction). Ranks genuine human turns — `is_substantive` drops injected
/// mail, persona blocks, and nudges — by relevance to the instruction, with a
/// strong preference for turns at or before the relay (`before_ts`), and uses
/// recency only to break ties. This is why the originating "build an RPG" turn
/// wins over a later "redo it" nudge that sits closer to the relay in time.
fn resolve_human_turn(session_id: &str, query: &str, before_ts: u64) -> Option<HumanTurn> {
    let record = session::load_record(session_id).ok()?;
    let events = events::read_all_indexed(&record.events_path).ok()?;
    let relevance = Relevance::new(query);

    // Rank by (happened at/before the relay, relevance to the instruction,
    // recency) — picking the max. The "before" gate keeps a later, unrelated
    // turn from winning on recency; relevance then surfaces the originating
    // instruction over a closer-in-time follow-up nudge.
    let mut best: Option<((u64, u32, u64), u64, String)> = None;
    for (seq, event) in events {
        let (ts_ms, text) = match event {
            Event::Activity {
                ts_ms,
                activity: Activity::UserMessage { text, .. },
                ..
            } => (ts_ms, text),
            _ => continue,
        };
        if !title::is_substantive(&text) {
            continue;
        }
        let key = (u64::from(ts_ms <= before_ts), relevance.score(&text), ts_ms);
        if best.as_ref().is_none_or(|(bkey, _, _)| key > *bkey) {
            best = Some((key, seq, text));
        }
    }

    best.map(|((_, _, ts_ms), seq, text)| HumanTurn {
        session: session_id.to_string(),
        seq,
        ts: timeutil::format_timestamp_utc(ts_ms),
        text,
    })
}

fn print_origin(origin: &Origin) {
    println!(
        "## origin {}  ({} {} · scope {})",
        origin.session, origin.harness, origin.binding, origin.scope
    );
    println!(
        "launched: {}  (started {})",
        origin.launch_command, origin.started_at
    );
    if let Some(parent) = &origin.parent_id {
        println!("spawned by: {parent}");
    }
    println!();

    match &origin.instruction {
        Some(inst) => match &inst.from {
            // a relayed `/goal …` — another session sent it in
            Some(from) => {
                let seq = inst.seq.map(|s| format!("#{s} ")).unwrap_or_default();
                println!(
                    "originating instruction — mail {seq}from {from} ({}):",
                    inst.ts
                );
                print_indented(&inst.text);
            }
            // the session's own first prompt (human-launched or spawn-preset)
            None => {
                println!("first instruction (its own first prompt · {}):", inst.ts);
                print_indented(&inst.text);
            }
        },
        None => println!("no inbound mail and no captured prompt for this session."),
    }
    println!();

    match &origin.human_turn {
        Some(turn) => {
            println!("human turn behind it — {} ({}):", turn.session, turn.ts);
            println!("  [PARENT_CONTEXT START: {}]", turn.session);
            print_indented(&turn.text);
            println!("  [PARENT_CONTEXT END: {}]", turn.session);
        }
        // a human-launched session's first prompt above already IS the human
        // turn; there's nothing further to walk back to.
        None if origin
            .instruction
            .as_ref()
            .is_some_and(|i| i.from.is_none()) =>
        {
            println!("(human-launched — the first instruction above is the human turn.)");
        }
        None => println!("human turn behind it — not resolved."),
    }

    // The current mandate: the session's most recent human turns. This is what
    // a verifier reads to confirm a *relayed* instruction is owner-backed and
    // current, rather than trusting the (possibly stale) genesis above.
    if !origin.recent_turns.is_empty() {
        println!();
        let n = origin.recent_turns.len();
        let label = if n == 1 {
            "most recent human turn".to_string()
        } else {
            format!("{n} most recent human turns")
        };
        println!("{label} in {} (its current mandate):", origin.session);
        for turn in &origin.recent_turns {
            println!("  · #{} ({}):", turn.seq, turn.ts);
            for line in turn.text.trim_end().lines() {
                println!("    {line}");
            }
        }
    }

    if let Some(term) = &origin.termination {
        println!();
        println!(
            "termination: {} by {} ({})",
            term.action,
            term.actor,
            term.cause.receipt_reason()
        );
    }

    if !origin.actions.is_empty() {
        println!();
        println!("action history:");
        for act in &origin.actions {
            println!(
                "  · {} [{}] by {} — {}",
                act.ts, act.action, act.actor, act.cause
            );
        }
    }
}

/// Print a (possibly multi-line) body indented under its header, so the
/// instruction reads as a block, not a wall.
fn print_indented(text: &str) {
    for line in text.trim_end().lines() {
        println!("  {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_turn(seq: u64, ts_ms: u64, text: &str) -> (u64, Event) {
        (
            seq,
            Event::Activity {
                ts_ms,
                turn_id: None,
                source: "user".to_string(),
                confidence: crate::events::Confidence::Exact,
                activity: Activity::UserMessage {
                    text: text.to_string(),
                    session_id: None,
                    message_id: None,
                },
            },
        )
    }

    #[test]
    fn recent_human_turns_preserve_order_and_exclude_machinery() {
        {
            // a realistic long-lived orchestrator: an old genesis prompt, an
            // injected nudge (dropped), then the real recent owner mandate.
            let events = vec![
                user_turn(1, 1_000, "fix codex model resolution"),
                user_turn(2, 2_000, "ok"), // too short → not substantive
                user_turn(3, 3_000, "now audit the origin command mis-attribution"),
                user_turn(4, 4_000, "and design delegation tokens as a doc"),
            ];

            let recent = recent_human_turns(&events, 2);
            // last 2 substantive turns, oldest-first — NOT the stale genesis (#1).
            assert_eq!(recent.len(), 2);
            assert_eq!(recent[0].0, 3);
            assert_eq!(recent[1].0, 4);
            assert!(recent[1].2.contains("delegation tokens"));

            // n == 0 omits the section entirely.
            assert!(recent_human_turns(&events, 0).is_empty());

            // asking for more than exist yields all substantive turns.
            let all = recent_human_turns(&events, 99);
            assert_eq!(
                all.len(),
                3,
                "the 1-char 'ok' turn is filtered as non-substantive"
            );
            assert_eq!(all[0].0, 1);
        }

        {
            let events = vec![
                user_turn(1, 1_000, "initial task instructions"),
                user_turn(
                    2,
                    2_000,
                    "[tm wait] job w-500d finished with exit 1 in 57s.",
                ),
                user_turn(
                    3,
                    3_000,
                    "This session is being continued from a previous conversation that ran out of context.",
                ),
            ];
            let recent = recent_human_turns(&events, 5);
            assert_eq!(recent.len(), 1);
            assert_eq!(recent[0].0, 1);
        }
    }
}
