//! Content-addressed duplicate suppression for `tm send`.
//!
//! Every send already carries a `client_message_id`, and both the wrapper
//! (`control::handle_stream`) and the daemon (`serve::safe_send_inner`) refuse a
//! message whose id they have already delivered. That identity is minted fresh
//! per CLI invocation (`main.rs`), so it identifies one attempt, not one
//! message: it dedupes a retry of a single in-flight request and nothing else.
//!
//! What actually reaches a recipient twice is the whole `tm send` command run
//! again — a harness retrying the tool call, or a model re-issuing it because it
//! could not tell a queued delivery from a failed one. Each run carries a new
//! id, so every id-keyed check waves both copies through. On 2026-08-26 r1141
//! put a byte-identical 1501-character report into r504 twice, 11.7s apart, and
//! each copy cost r504 a full turn.
//!
//! The identity that survives a re-run is the message itself: who sent it, who
//! it is for, and what it says. This module claims that identity for a short
//! window so the second run is told the words are already in the recipient's
//! input instead of putting them there again.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};

/// How long one (sender, recipient, body) stays claimed.
///
/// Covers the resend loops actually observed: 11.7s for a harness re-running
/// the command, 35s for a model re-issuing it, and a few minutes for an agent
/// that re-sends a shorter version of a report because it hid the first
/// send's output (s937 to the coordinator, 16s apart; nags repeated minutes
/// apart). A genuinely new instruction says something new, so it still lands.
pub const WINDOW_MS: u64 = 10 * 60_000;

/// A repeat that is not byte-identical is one that says nothing new: its
/// words appear, in order, inside the sender's latest message. Only bodies of
/// at least this many words are compared this way; short ones must match
/// exactly, so "done" twice is not taken for a restated report.
const NEAR_MIN_WORDS: usize = 8;

/// Words whose removal flips a message's meaning, so a body that drops one
/// from the latest message is new ("t" is what `don't` splits into).
const NEGATIONS: &[&str] = &[
    "not", "no", "never", "t", "dont", "cannot", "nor", "without",
];

/// Claims older than this are swept on the next claim. [`WINDOW_MS`] alone
/// decides what counts as a duplicate; this only keeps the directory small.
const SWEEP_AFTER_MS: u64 = 10 * WINDOW_MS;

/// A claim this caller owns. Held for exactly as long as the system owns the
/// message; [`Claim::release`] hands the identity back when it does not.
pub struct Claim {
    path: PathBuf,
}

impl Claim {
    /// Give the identity back so the sender can send the same words again
    /// immediately. Called when the send was not accepted — the target was
    /// offline, or its transport refused the write.
    pub fn release(self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub enum ClaimOutcome {
    /// This caller owns the delivery.
    Claimed(Claim),
    /// The same sender's message with these words (or a longer message containing them) was
    /// accepted this recently, and this one must not be delivered.
    Duplicate { age_ms: u64, exact: bool },
}

fn words(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Does `text` say nothing `earlier` did not: every word of it appears in
/// `earlier` in the same order, and what it leaves out holds no negation. A
/// changed number, an added word, or a dropped "not" is new information.
fn says_nothing_new(text: &str, earlier: &str) -> bool {
    let (text, earlier) = (words(text), words(earlier));
    if text.len() < NEAR_MIN_WORDS {
        return false;
    }
    let mut remaining = earlier.iter();
    for word in &text {
        loop {
            let Some(next) = remaining.next() else {
                return false;
            };
            if next == word {
                break;
            }
            if NEGATIONS.contains(&next.as_str()) {
                return false;
            }
        }
    }
    // the words after the last match are left out too
    !remaining.any(|word| NEGATIONS.contains(&word.as_str()))
}

/// A claim file holds `<claimed at ms>\n<sender>\n<body>`; older claims hold
/// only the stamp and take part in exact matching alone.
fn read_claim(path: &Path) -> Option<(u64, String, String)> {
    let raw = fs::read_to_string(path).ok()?;
    let mut parts = raw.splitn(3, '\n');
    let at_ms = parts.next()?.trim().parse::<u64>().ok()?;
    Some((at_ms, parts.next()?.to_string(), parts.next()?.to_string()))
}

fn dir_for(events_path: &Path) -> PathBuf {
    events_path.with_extension("recent-sends")
}

/// Length-prefixed so a sender id that ends in the opening bytes of a body
/// cannot collide with a different split of the same bytes.
fn fingerprint(from: &str, text: &str) -> String {
    crate::federation::sha256_hex(format!("{}\n{from}\n{text}", from.len()).as_bytes())
}

/// Claim the right to deliver `(from, text)` into the session that owns
/// `events_path`.
///
/// The claim is a create-exclusive file, so two identical sends racing each
/// other cannot both win it.
pub fn claim(events_path: &Path, from: &str, text: &str, now_ms: u64) -> Result<ClaimOutcome> {
    let dir = dir_for(events_path);
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    sweep(&dir);
    let name = fingerprint(from, text);
    let path = dir.join(&name);
    let stamp = format!("{now_ms}\n{from}\n{text}");
    // only the sender's latest message counts: once they have said something
    // else, repeating an earlier message (a correction reverted) is new again
    let latest = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| read_claim(&entry.path()))
        .filter(|(at_ms, sender, _)| sender == from && now_ms.saturating_sub(*at_ms) < WINDOW_MS)
        .max_by_key(|(at_ms, _, _)| *at_ms);
    if let Some((at_ms, _, body)) = &latest {
        let age_ms = now_ms.saturating_sub(*at_ms);
        if body == text {
            return Ok(ClaimOutcome::Duplicate {
                age_ms,
                exact: true,
            });
        }
        if says_nothing_new(text, body) {
            return Ok(ClaimOutcome::Duplicate {
                age_ms,
                exact: false,
            });
        }
    }
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            file.write_all(stamp.as_bytes())
                .with_context(|| format!("write {}", path.display()))?;
            Ok(ClaimOutcome::Claimed(Claim { path }))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let claimed_at_ms = fs::read_to_string(&path)
                .ok()
                .and_then(|raw| raw.lines().next()?.trim().parse::<u64>().ok());
            match claimed_at_ms {
                // a racing identical send won the claim between the scan and
                // the create
                Some(at_ms)
                    if latest.is_none_or(|(latest_ms, _, _)| at_ms > latest_ms)
                        && now_ms.saturating_sub(at_ms) < WINDOW_MS =>
                {
                    Ok(ClaimOutcome::Duplicate {
                        age_ms: now_ms.saturating_sub(at_ms),
                        exact: true,
                    })
                }
                // The previous claim has aged out, is unreadable, or the sender
                // has said something else since, so this send owns the
                // identity now and takes the claim over.
                _ => {
                    fs::write(&path, &stamp)
                        .with_context(|| format!("write {}", path.display()))?;
                    Ok(ClaimOutcome::Claimed(Claim { path }))
                }
            }
        }
        Err(error) => Err(error).with_context(|| format!("claim {}", path.display())),
    }
}

/// Drop long-dead claims. Reads no file contents: the claim write sets the
/// entry's mtime, which is all this needs.
fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age.as_millis() as u64 >= SWEEP_AFTER_MS {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events_path(dir: &Path) -> PathBuf {
        dir.join("ab-target.events.jsonl")
    }

    #[test]
    fn recent_sends_deduplicate_only_equivalent_input() {
        {
            let home = tempfile::tempdir().expect("home");
            let events = events_path(home.path());
            assert!(matches!(
                claim(&events, "ab-sender", "the report", 1_000).unwrap(),
                ClaimOutcome::Claimed(_)
            ));
            let ClaimOutcome::Duplicate {
                age_ms,
                exact: true,
            } = claim(&events, "ab-sender", "the report", 12_700).unwrap()
            else {
                panic!("an identical resend 11.7s later must be a duplicate");
            };
            assert_eq!(age_ms, 11_700);
        }

        {
            let home = tempfile::tempdir().expect("home");
            let events = events_path(home.path());
            let sent = |text: &str, at: u64| {
                matches!(
                    claim(&events, "s937", text, at).unwrap(),
                    ClaimOutcome::Claimed(_)
                )
            };
            assert!(sent(
                "s937 status disk on stowe-64 now 41 GiB free after the salvage run finished",
                1_000
            ));
            assert!(sent(
                "s937 status disk on stowe-64 now 8 GiB free after the salvage run finished",
                2_000
            ));
            assert!(sent(
                "build 1 of 3 done tests green on compute-64 and primary-64",
                3_000
            ));
            assert!(sent(
                "build 2 of 3 done tests green on compute-64 and primary-64",
                4_000
            ));
            assert!(sent(
                "push the release branch to origin and tag it v2",
                5_000
            ));
            assert!(sent(
                "do not push the release branch to origin or tag it v2",
                6_000
            ));
            // dropping the negation from the latest message reverses it
            assert!(sent(
                "do not push the release branch to origin, tag it v2 later",
                7_000
            ));
            assert!(sent(
                "push the release branch to origin, tag it v2 later",
                8_000
            ));
            // an exact repeat of an earlier message, after something else was
            // said, is the sender changing their mind back
            assert!(sent(
                "do not push the release branch to origin, tag it v2 later",
                9_000
            ));
            assert!(!sent(
                "do not push the release branch to origin, tag it v2 later",
                9_500
            ));
            // a negation dropped from the end
            assert!(sent(
                "please ship the new build to pro today and do not delay",
                10_000
            ));
            assert!(sent("please ship the new build to pro today", 11_000));
        }
    }
}
