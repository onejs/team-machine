use std::io::{self, Write};

use anyhow::Result;
use serde::Serialize;

use crate::activity::Activity;
use crate::cli::{PromptKind, PromptsRequest};
use crate::events::{self, Event};
use crate::external_codex;
use crate::session;
use crate::timeutil;

/// Text output is a bounded summary; `--all` and `--json` print everything.
const DEFAULT_PROMPTS: usize = 10;
const DEFAULT_PROMPT_CHARS: usize = 800;

#[derive(Serialize)]
struct PromptEntry {
    session_id: String,
    source: String,
    harness: String,
    seq: u64,
    ts_ms: u64,
    ts: String,
    kind: String,
    substantive: bool,
    /// When this turn is a `/goal …` (or other instruction) relayed via
    /// `tm send` (or surfaced by the idle nudge), the session that relayed
    /// it. The `[team-machine] …` relay envelope is stripped from `text` and
    /// surfaced here instead, so the payload reads as the instruction it is.
    /// `None` for ordinary turns.
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    text: String,
}

pub fn run(request: PromptsRequest) -> Result<i32> {
    let id = session::resolve_id(&request.session).unwrap_or_else(|_| request.session.clone());
    // An explicit native Codex id has a direct filename lookup. Use it
    // before the daemon like `tm show summary` does: team-machine session ids
    // never carry the `cx-` prefix, so this cannot shadow a live record,
    // and it keeps a local archive read from paying a peer round trip.
    if request.machine.is_none()
        && id.starts_with("cx-")
        && let Some(session) = external_codex::find(&id)?
    {
        return emit(&request, external_codex_entries(&session, request.kind));
    }
    let entries = match session::load_record(&id) {
        Ok(record) => {
            if request.machine.is_some() {
                let local_view = serde_json::to_value(&record)?;
                crate::commands::federated::ensure_machine(
                    &local_view,
                    request.machine.as_deref(),
                )?;
            }
            let events = events::read_all_indexed(&record.events_path)?;
            team_machine_entries(&record.id, record.harness.as_str(), &events, request.kind)
        }
        Err(local_err) => crate::commands::federated::remote_or_local_archive(
            fetch_remote_entries(&id, request.machine.as_deref(), request.kind),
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
                    && let Some(session) = external_codex::find(&id)?
                {
                    return Ok(external_codex_entries(&session, request.kind));
                }
                Err(remote_err)
            },
        )?,
    };
    emit(&request, entries)
}

fn fetch_remote_entries(
    id: &str,
    machine: Option<&str>,
    kind: PromptKind,
) -> Result<Vec<PromptEntry>> {
    let client = crate::commands::federated::DaemonClient::load_for_session(id)?;
    let session_view =
        crate::commands::federated::get_session_view_with_client(&client, id, machine)?;
    let harness = session_view
        .get("harness")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let turns = collect_turn_pages(|offset| {
        client.get_json(&format!(
            "{}?offset={offset}&limit={PROMPT_PAGE_TURNS}&user_messages_only=true",
            crate::commands::federated::session_path(id, "turns")
        ))
    })?;
    Ok(projected_turn_entries(id, harness, &turns, kind))
}

/// Turns per remote page. The owner drops tool and assistant rows before
/// answering, so a page is a few hundred bytes per turn plus prompt text and
/// stays far under the capability body cap that the whole turn list can pass.
const PROMPT_PAGE_TURNS: usize = 2000;

/// Walk the owner's turn windows oldest first until a short page. Any page
/// error fails the read; a partial list is never returned as success. Turn
/// ids are unique within a session, so a page that repeats an earlier turn
/// means the owner ignored the window and the walk would never end.
fn collect_turn_pages(
    mut fetch: impl FnMut(usize) -> Result<Vec<crate::turns::Turn>>,
) -> Result<Vec<crate::turns::Turn>> {
    let mut turns = Vec::new();
    let mut seen = std::collections::HashSet::new();
    loop {
        let page = fetch(turns.len())?;
        // an owner built before windows answers the whole list for every page
        anyhow::ensure!(
            page.len() <= PROMPT_PAGE_TURNS
                && page.iter().all(|turn| seen.insert(turn.turn_id.clone())),
            "owner ignored the {PROMPT_PAGE_TURNS} turn page window; it predates paged turn reads"
        );
        let last_page = page.len() < PROMPT_PAGE_TURNS;
        turns.extend(page);
        if last_page {
            return Ok(turns);
        }
    }
}

fn emit(request: &PromptsRequest, entries: Vec<PromptEntry>) -> Result<i32> {
    let entries: Vec<PromptEntry> = entries
        .into_iter()
        .filter(|entry| !request.substantive || entry.substantive)
        .collect();

    if request.json {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &entries)?;
        writeln!(stdout)?;
        stdout.flush()?;
        return Ok(0);
    }

    let mut stdout = io::stdout().lock();
    if entries.is_empty() {
        writeln!(stdout, "no user turns")?;
        stdout.flush()?;
        return Ok(0);
    }
    let total = entries.len();
    let shown = if request.all {
        total
    } else {
        total.min(DEFAULT_PROMPTS)
    };
    let mut shortened = 0;
    for mut entry in entries.into_iter().skip(total - shown) {
        if !request.all && entry.text.chars().count() > DEFAULT_PROMPT_CHARS {
            let kept: String = entry.text.chars().take(DEFAULT_PROMPT_CHARS).collect();
            let hidden = entry.text.chars().count() - DEFAULT_PROMPT_CHARS;
            entry.text = format!("{}… [+{hidden} chars]", kept.trim_end());
            shortened += 1;
        }
        let origin = entry
            .origin
            .as_deref()
            .map(|from| format!(" (relayed from {from})"))
            .unwrap_or_default();
        writeln!(
            stdout,
            "## {} #{} {} {}{}\n{}",
            entry.ts,
            entry.seq,
            entry.harness,
            entry.kind,
            origin,
            entry.text.trim_end()
        )?;
    }
    if shown < total || shortened > 0 {
        writeln!(
            stdout,
            "\nshowing newest {shown} of {total} turns, {shortened} shortened; --all for everything verbatim, --json for machines, or pipe to sed -n"
        )?;
    }
    stdout.flush()?;
    Ok(0)
}

fn projected_turn_entries(
    session_id: &str,
    harness: &str,
    turns: &[crate::turns::Turn],
    kind: PromptKind,
) -> Vec<PromptEntry> {
    if !matches!(kind, PromptKind::Prompts) {
        return Vec::new();
    }
    turns
        .iter()
        .flat_map(|turn| &turn.activities)
        .filter_map(|activity| match &activity.activity {
            Activity::UserMessage { text, .. } => Some(prompt_entry(
                session_id,
                "team-machine",
                harness,
                activity.ts_ms,
                activity.ts_ms,
                &activity.source,
                text,
            )),
            _ => None,
        })
        .collect()
}

fn team_machine_entries(
    session_id: &str,
    harness: &str,
    events: &[(u64, Event)],
    kind: PromptKind,
) -> Vec<PromptEntry> {
    let mut out = Vec::new();
    for (seq, event) in events {
        match event {
            Event::Activity {
                ts_ms,
                source,
                activity: Activity::UserMessage { text, .. },
                ..
            } if matches!(kind, PromptKind::Prompts) => out.push(prompt_entry(
                session_id,
                "team-machine",
                harness,
                *seq,
                *ts_ms,
                source,
                text,
            )),
            Event::Send { ts_ms, text, .. } if matches!(kind, PromptKind::Feedback) => {
                out.push(prompt_entry(
                    session_id,
                    "team-machine",
                    harness,
                    *seq,
                    *ts_ms,
                    "send",
                    text,
                ))
            }
            Event::Command { ts_ms, text, .. } if matches!(kind, PromptKind::Feedback) => {
                out.push(prompt_entry(
                    session_id,
                    "team-machine",
                    harness,
                    *seq,
                    *ts_ms,
                    "command",
                    text,
                ))
            }
            Event::Answer { ts_ms, text, .. } if matches!(kind, PromptKind::Feedback) => {
                out.push(prompt_entry(
                    session_id,
                    "team-machine",
                    harness,
                    *seq,
                    *ts_ms,
                    "answer",
                    text,
                ))
            }
            _ => {}
        }
    }
    out
}

fn external_codex_entries(
    session: &external_codex::ExternalCodexSession,
    kind: PromptKind,
) -> Vec<PromptEntry> {
    if !matches!(kind, PromptKind::Prompts) {
        return Vec::new();
    }
    session
        .entries
        .iter()
        .filter(|entry| entry.kind == "user_message")
        .map(|entry| {
            prompt_entry(
                &session.id,
                "codex_native",
                "codex",
                entry.seq,
                entry.ts_ms,
                "user_message",
                &entry.text,
            )
        })
        .collect()
}

fn prompt_entry(
    session_id: &str,
    source: &str,
    harness: &str,
    seq: u64,
    ts_ms: u64,
    kind: &str,
    text: &str,
) -> PromptEntry {
    // A relayed instruction (`/goal …` via `tm send`, or surfaced by the
    // idle nudge) arrives wrapped in a `[team-machine] …` relay envelope. Strip it
    // for display and tag the origin; judge substance on the RAW text so the
    // retrieval predicate (not the titling one) decides — a relayed `/goal` is
    // substantive, a bare nudge is not. This is the incident fix: `--substantive`
    // must keep the relayed goal it used to drop.
    let (display, origin) = match crate::title::strip_relay_envelope(text) {
        Some(mail) => (mail.payload.to_string(), Some(mail.from.to_string())),
        None => (text.to_string(), None),
    };
    PromptEntry {
        session_id: session_id.to_string(),
        source: source.to_string(),
        harness: harness.to_string(),
        seq,
        ts_ms,
        ts: timeutil::format_timestamp_utc(ts_ms),
        kind: kind.to_string(),
        substantive: crate::title::is_substantive_for_retrieval(text),
        origin,
        text: display,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(id: usize) -> crate::turns::Turn {
        crate::turns::Turn {
            turn_id: Some(format!("t{id}")),
            native_turn_id: None,
            trigger: None,
            status: None,
            started_ms: None,
            ended_ms: None,
            error: None,
            activities: Vec::new(),
        }
    }

    #[test]
    fn prompt_history_pages_are_complete_and_stop_at_the_owner_boundary() {
        {
            let total = PROMPT_PAGE_TURNS * 2 + 7;
            let mut offsets = Vec::new();
            let turns = collect_turn_pages(|offset| {
                offsets.push(offset);
                Ok((offset..total.min(offset + PROMPT_PAGE_TURNS))
                    .map(turn)
                    .collect())
            })
            .expect("every page answers");

            assert_eq!(offsets, [0, PROMPT_PAGE_TURNS, PROMPT_PAGE_TURNS * 2]);
            assert_eq!(turns.len(), total);
            assert!(
                turns
                    .iter()
                    .enumerate()
                    .all(|(i, t)| t.turn_id.as_deref() == Some(&format!("t{i}")))
            );
        }

        {
            let error = collect_turn_pages(|offset| {
                if offset == 0 {
                    Ok((0..PROMPT_PAGE_TURNS).map(turn).collect())
                } else {
                    Err(anyhow::anyhow!("remote turns read failed"))
                }
            })
            .expect_err("a failed second page must fail the read");

            assert!(format!("{error:#}").contains("remote turns read failed"));
        }

        {
            // an older owner answers the whole list for every page; a list of exactly
            // one page length is never oversized and never short
            let mut calls = 0;
            let error = collect_turn_pages(|_| {
                calls += 1;
                anyhow::ensure!(calls <= 4, "walk did not stop after {calls} requests");
                Ok((0..PROMPT_PAGE_TURNS).map(turn).collect())
            })
            .expect_err("a repeated page means the owner ignored the window");

            assert!(format!("{error:#}").contains("predates paged turn reads"));
            assert_eq!(calls, 2);
        }
    }
}
