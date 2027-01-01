//! the owner's answer to an `approval` guard rule (`tm_policy::set_approver`).
//!
//! a firing rule posts the exact command as an inbox question the owner answers
//! from any app. `approvals/<session>.json` lists what a session asked, so a
//! rerun finds the answer again (the inbox keeps a settlement after it evicts
//! the row) and an allow-once is spent by the one run it admits.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tm_policy::{Approval, ApprovalAsk, ToolCall};

use crate::inbox::{self, ApprovalRequest, InboxKind, InboxPayload, InboxQuestionOption};

pub(crate) const ALLOW_ONCE: &str = "Allow once";
pub(crate) const ALLOW_SESSION: &str = "Allow for this session";
const DENY: &str = "Deny";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Asked {
    item: String,
    command: String,
    #[serde(default)]
    spent: bool,
    /// the tool call an allow-once admitted. a session process and a newer hook shim both judge a call, and the second must find the first's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    call: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Pending,
    Said(String),
    /// withdrawn or gone: the question no longer decides anything.
    Void,
}

pub(crate) fn decide(ask: &ApprovalAsk<'_>) -> Result<Approval> {
    let path = store(ask.principal)?;
    let _lock = tm_machine::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    let mut asked = read(&path)?;
    let decision = match next(&mut asked, ask.command, ask.call, answer_of) {
        Some(decision) => decision,
        None => {
            let item = post(ask)?;
            asked.push(Asked {
                item: item.clone(),
                command: ask.command.to_string(),
                spent: false,
                call: None,
            });
            Approval::Asked(item)
        }
    };
    tm_machine::paths::atomic_write_private(&path, &serde_json::to_vec(&asked)?)?;
    Ok(decision)
}

/// the questions about `command` that no run has used yet.
pub(crate) fn unspent(principal: &str, command: &str) -> Result<Vec<String>> {
    Ok(read(&store(principal)?)?
        .into_iter()
        .filter(|entry| entry.command == command.trim() && !entry.spent)
        .map(|entry| entry.item)
        .collect())
}

fn store(principal: &str) -> Result<PathBuf> {
    let dir = crate::paths::state_dir()?.join("approvals");
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let name: String = principal
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Ok(dir.join(format!("{name}.json")))
}

fn read(path: &Path) -> Result<Vec<Asked>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// `None` means nothing on record decides this command, so the owner is asked.
fn next(
    asked: &mut [Asked],
    command: &str,
    call: Option<&ToolCall>,
    answer: impl Fn(&str) -> Result<Answer>,
) -> Option<Approval> {
    for entry in asked.iter() {
        if matches!(answer(&entry.item), Ok(Answer::Said(said)) if said == ALLOW_SESSION) {
            return Some(Approval::Allowed);
        }
    }
    if let Some(call) = call
        && let Some(entry) = asked.iter_mut().find(|entry| {
            entry.command == command
                && entry.spent
                && entry
                    .call
                    .as_ref()
                    .map_or(call.handed.contains(&entry.item), |id| *id == call.id)
                && matches!(answer(&entry.item), Ok(Answer::Said(said)) if said == ALLOW_ONCE)
        })
    {
        entry.call = Some(call.id.clone());
        return Some(Approval::Allowed);
    }
    for entry in asked
        .iter_mut()
        .filter(|entry| entry.command == command && !entry.spent)
    {
        match answer(&entry.item) {
            Ok(Answer::Pending) => return Some(Approval::Asked(entry.item.clone())),
            Ok(Answer::Said(said)) if said == ALLOW_ONCE => {
                entry.spent = true;
                entry.call = call.map(|call| call.id.clone());
                return Some(Approval::Allowed);
            }
            Ok(Answer::Said(said)) if said == ALLOW_SESSION => return Some(Approval::Allowed),
            Ok(Answer::Said(said)) => {
                return Some(Approval::Refused {
                    item: entry.item.clone(),
                    answer: said,
                });
            }
            Ok(Answer::Void) | Err(_) => entry.spent = true,
        }
    }
    None
}

fn answer_of(item_id: &str) -> Result<Answer> {
    let Some(item) = inbox::load_item_or_settled(item_id)? else {
        return Ok(Answer::Void);
    };
    Ok(match (item.withdrawn, item.answer) {
        (Some(_), _) => Answer::Void,
        (None, Some(answer)) => Answer::Said(answer),
        (None, None) => Answer::Pending,
    })
}

fn post(ask: &ApprovalAsk<'_>) -> Result<String> {
    let host = tm_machine::machine::hostname()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let fence = "`".repeat(
        ask.command
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or(0)
            .max(2)
            + 1,
    );
    let body = format!(
        "{fence}sh\n{}\n{fence}\n\n{}\n\nIn `{}` on {host}.",
        ask.command,
        ask.reason,
        ask.cwd.display()
    );
    let item = inbox::post(inbox::NewInboxItem {
        kind: Some(InboxKind::Question),
        title: "Allow this command?".into(),
        body,
        session_id: Some(ask.principal.to_string()),
        payload: InboxPayload {
            options: [ALLOW_ONCE, ALLOW_SESSION, DENY]
                .map(|label| InboxQuestionOption {
                    label: label.into(),
                })
                .to_vec(),
            approval_request: Some(ApprovalRequest {
                command: ask.command.to_string(),
                cwd: ask.cwd.display().to_string(),
            }),
            ..InboxPayload::default()
        },
        ..inbox::NewInboxItem::default()
    })?;
    if crate::commands::inbox::publish_to_reader(&item)?
        == crate::commands::inbox::ReaderDelivery::Queued
    {
        eprintln!("queued {} for the owner's inbox", item.item_id);
    }
    crate::commands::inbox::deliver(&item)?;
    Ok(item.item_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_allow_once_admits_one_call_however_many_builds_judge_it() {
        let entry = |item: &str, spent| Asked {
            item: item.into(),
            command: "restart".into(),
            spent,
            call: None,
        };
        let call = |id: &str, handed: &[&str]| ToolCall {
            id: id.into(),
            handed: handed.iter().map(|item| item.to_string()).collect(),
        };
        let once = |_: &str| Ok(Answer::Said(ALLOW_ONCE.into()));
        let allowed = Some(Approval::Allowed);

        // both judges name the call
        let mut asked = vec![entry("i-1", false)];
        let (a, b) = (call("a", &[]), call("b", &[]));
        assert_eq!(next(&mut asked, "restart", Some(&a), once), allowed);
        assert_eq!(next(&mut asked, "restart", Some(&a), once), allowed);
        assert_eq!(next(&mut asked, "other", Some(&a), once), None);
        assert_eq!(next(&mut asked, "restart", Some(&b), once), None);

        // an older session process spent i-2 on call c without naming it; i-0 was spent before
        let mut asked = vec![entry("i-0", true), entry("i-2", true)];
        let (c, d) = (call("c", &["i-2"]), call("d", &["i-2"]));
        let gone = |_: &str| Ok(Answer::Void);
        assert_eq!(next(&mut asked, "restart", Some(&b), once), None);
        assert_eq!(next(&mut asked, "restart", Some(&c), gone), None);
        assert_eq!(next(&mut asked, "restart", Some(&c), once), allowed);
        assert_eq!(next(&mut asked, "restart", Some(&d), once), None);
    }
}
