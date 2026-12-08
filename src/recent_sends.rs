//! content-addressed duplicate suppression for `tm send`. client message ids are minted per
//! CLI invocation, so they dedupe only retries of one request; a harness or model re-running
//! the whole command carries a new id. this claims (sender, recipient, body) for a short
//! window so the re-run is told the words are already in the recipient's input.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};

/// covers observed resend loops (seconds for a harness re-run, minutes for an agent
/// re-sending a shorter report); a genuinely new instruction says something new.
pub const WINDOW_MS: u64 = 10 * 60_000;

/// a non-identical repeat says nothing new when its words appear in order inside the sender's
/// latest message. only bodies of at least this many words compare this way; short ones
/// must match exactly.
const NEAR_MIN_WORDS: usize = 8;

/// words whose removal flips a message's meaning ("t" is what `don't` splits into).
const NEGATIONS: &[&str] = &[
    "not", "no", "never", "t", "dont", "cannot", "nor", "without",
];

/// only keeps the directory small; [`WINDOW_MS`] alone decides what is a duplicate.
const SWEEP_AFTER_MS: u64 = 10 * WINDOW_MS;

pub struct Claim {
    path: PathBuf,
}

impl Claim {
    /// give the identity back when the send was not accepted (target offline or transport refused).
    pub fn release(self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub enum ClaimOutcome {
    Claimed(Claim),
    Duplicate { age_ms: u64, exact: bool },
}

fn words(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// every word of `text` appears in `earlier` in order and what it leaves out holds no negation.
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
    !remaining.any(|word| NEGATIONS.contains(&word.as_str()))
}

/// a claim file holds `<claimed at ms>\n<sender>\n<body>`; older claims hold only the stamp.
fn read_claim(path: &Path) -> Option<(u64, String, String)> {
    let raw = fs::read_to_string(path).ok()?;
    let mut parts = raw.splitn(3, '\n');
    let at_ms = parts.next()?.trim().parse::<u64>().ok()?;
    Some((at_ms, parts.next()?.to_string(), parts.next()?.to_string()))
}

fn dir_for(events_path: &Path) -> PathBuf {
    events_path.with_extension("recent-sends")
}

/// length-prefixed so a sender id ending in a body's opening bytes cannot collide.
fn fingerprint(from: &str, text: &str) -> String {
    crate::federation::sha256_hex(format!("{}\n{from}\n{text}", from.len()).as_bytes())
}

/// the claim is a create-exclusive file, so two identical racing sends cannot both win.
pub fn claim(events_path: &Path, from: &str, text: &str, now_ms: u64) -> Result<ClaimOutcome> {
    let dir = dir_for(events_path);
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    sweep(&dir);
    let name = fingerprint(from, text);
    let path = dir.join(&name);
    let stamp = format!("{now_ms}\n{from}\n{text}");
    // only the sender's latest message counts: repeating an earlier one after something else is new again.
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
                // a racing identical send won the claim between the scan and the create
                Some(at_ms)
                    if latest.is_none_or(|(latest_ms, _, _)| at_ms > latest_ms)
                        && now_ms.saturating_sub(at_ms) < WINDOW_MS =>
                {
                    Ok(ClaimOutcome::Duplicate {
                        age_ms: now_ms.saturating_sub(at_ms),
                        exact: true,
                    })
                }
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

/// reads no file contents: the claim write sets the entry's mtime.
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
            assert!(sent(
                "do not push the release branch to origin, tag it v2 later",
                7_000
            ));
            assert!(sent(
                "push the release branch to origin, tag it v2 later",
                8_000
            ));
            assert!(sent(
                "do not push the release branch to origin, tag it v2 later",
                9_000
            ));
            assert!(!sent(
                "do not push the release branch to origin, tag it v2 later",
                9_500
            ));
            assert!(sent(
                "please ship the new build to pro today and do not delay",
                10_000
            ));
            assert!(sent("please ship the new build to pro today", 11_000));
        }
    }
}
