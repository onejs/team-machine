//! `tm origin <id>`: genesis provenance plus recent human turns for long-lived sessions.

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
    #[serde(skip_serializing_if = "Option::is_none")]
    instruction: Option<Instruction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    human_turn: Option<HumanTurn>,
    /// oldest-first; empty when omitted (`-n 0`) or no substantive turns exist
    #[serde(skip_serializing_if = "Vec::is_empty")]
    recent_turns: Vec<HumanTurn>,
    #[serde(skip_serializing_if = "Option::is_none")]
    termination: Option<crate::events::TerminationAttribution>,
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
    /// None when originating from the session's own first prompt rather than relayed mail.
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

    let first_mail = mailbox::read_all(&record.scope, &record.id)?
        .into_iter()
        .next();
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

    // query with instruction text so the originating turn outranks a closer nudge
    let query_text = instruction.as_ref().map(|i| i.text.as_str()).unwrap_or("");
    let human_turn = relay_session
        .as_deref()
        .and_then(|sid| resolve_human_turn(sid, query_text, trigger_ts));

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

/// returns None for human-sent sentinels (`cli`/`user`) that have no session
fn real_session(from: &str) -> Option<String> {
    (from.starts_with("ab-") || from.starts_with("cx-") || crate::session_id::parse(from).is_some())
        .then(|| from.to_string())
}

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

/// oldest-first; drops injected mail, nudges, and persona blocks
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
    if turns.len() > n {
        turns.drain(0..turns.len() - n);
    }
    turns
}

/// ranks substantive turns before `before_ts` by relevance to `query`;
/// recency only breaks ties so closer follow-up nudges do not win
fn resolve_human_turn(session_id: &str, query: &str, before_ts: u64) -> Option<HumanTurn> {
    let record = session::load_record(session_id).ok()?;
    let events = events::read_all_indexed(&record.events_path).ok()?;
    let relevance = Relevance::new(query);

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
            Some(from) => {
                let seq = inst.seq.map(|s| format!("#{s} ")).unwrap_or_default();
                println!(
                    "originating instruction — mail {seq}from {from} ({}):",
                    inst.ts
                );
                print_indented(&inst.text);
            }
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
        None if origin
            .instruction
            .as_ref()
            .is_some_and(|i| i.from.is_none()) =>
        {
            println!("(human-launched — the first instruction above is the human turn.)");
        }
        None => println!("human turn behind it — not resolved."),
    }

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
            let events = vec![
                user_turn(1, 1_000, "fix codex model resolution"),
                user_turn(2, 2_000, "ok"),
                user_turn(3, 3_000, "now audit the origin command mis-attribution"),
                user_turn(4, 4_000, "and design delegation tokens as a doc"),
            ];

            let recent = recent_human_turns(&events, 2);
            assert_eq!(recent.len(), 2);
            assert_eq!(recent[0].0, 3);
            assert_eq!(recent[1].0, 4);
            assert!(recent[1].2.contains("delegation tokens"));

            assert!(recent_human_turns(&events, 0).is_empty());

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
