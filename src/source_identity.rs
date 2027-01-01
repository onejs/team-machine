//! consumer of the land-queue source-identity chain. some landers rewrite history on publish: the authored commit stays as an object but is no longer a main ancestor while its rewritten copy lands. `refs/land-queue/source-identity` is the one durable record of those original-to-landed pairs; the reader mirrors the publisher's `specs/land-queue/source-identity.md` and `scripts/lib/land-identity.ts`. every Team Machine reader (task commit membership, `why`/notes attribution, `land` script preservation) goes through this module.
//! rules shared with the landing squad:
//! - the chain is the only authority: an `Original-Commit` trailer or copied note is readable provenance, never membership, green-carry or byte-exact evidence on its own.
//! - reads are batched (one `rev-list` and one `cat-file --batch` per chunk) and cached in-process and on disk with incremental extension; no per-SHA spawns or full-history scans.
//! - missing, conflicting, cyclic or unreadable identity fails closed: the caller keeps its plain answer, never a guessed mapping.
//! - a broken root (the oldest record read still names a previous record we cannot see) is refused in cold reads and in structurally valid caches.
//! - mappings apply only up to the newest publication whose `main` is an ancestor of (or equal to) the selected tip, and only when the landed commit is itself an ancestor of that tip. each contributing record counts only when its own `main` sits behind the tip and its `previousMain` behind its `main`, matching the owning proof reader.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// The one durable identity ref. Team Machine reads it; only the owning
/// lander writes it.
pub const SOURCE_IDENTITY_REF: &str = "refs/land-queue/source-identity";
/// Record file inside each identity commit.
pub const SOURCE_IDENTITY_FILE: &str = "land-source-identity.json";
/// Record schema this consumer understands.
pub const SOURCE_IDENTITY_SCHEMA: &str = "land-source-identity@1";
/// On-disk cache schema (same shape as the writer's cache file).
const SOURCE_IDENTITY_CACHE_SCHEMA: &str = "land-source-identity-cache@1";

/// Commits read per `rev-list` chunk and per batched `cat-file` call.
const CHUNK: usize = 2048;

type FetchRecordBlobs<'a> = dyn Fn(&[String]) -> Result<()> + 'a;

#[derive(Debug)]
struct RecordFetchError;

impl std::fmt::Display for RecordFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("fetch source identity records")
    }
}

impl std::error::Error for RecordFetchError {}

fn is_sha40(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_sha40(value: &str, name: &str) -> Result<Box<str>> {
    if is_sha40(value) {
        Ok(value.into())
    } else {
        bail!("source identity {name} must be a full commit sha")
    }
}

fn validate_optional_sha40(value: Option<String>, name: &str) -> Result<Option<Box<str>>> {
    match value {
        None => Ok(None),
        Some(sha) => validate_sha40(&sha, name).map(Some),
    }
}

#[derive(serde::Deserialize)]
struct RawPair {
    original: String,
    landed: String,
    kind: String,
}

#[derive(serde::Deserialize)]
struct RawChecked {
    base: String,
    head: String,
}

#[derive(serde::Deserialize)]
struct RawTicket {
    ticket: String,
    #[serde(default)]
    source: Option<String>,
    status: String,
    mode: String,
    #[serde(default)]
    landed: Option<String>,
    pairs: Vec<RawPair>,
    #[serde(default)]
    checked: Option<RawChecked>,
    #[serde(default)]
    receipt: Option<String>,
}

#[derive(serde::Deserialize)]
struct RawPublication {
    schema: String,
    at: String,
    #[serde(default)]
    previous: Option<String>,
    #[serde(rename = "previousMain")]
    previous_main: String,
    main: String,
    retained: Vec<String>,
    tickets: Vec<RawTicket>,
}

fn validate_pair(raw: RawPair, index: usize) -> Result<IdentityPair> {
    let kind = match raw.kind.as_str() {
        "ancestry" => "ancestry",
        "squash" => "squash",
        "content" => "content",
        "replay" => "replay",
        _ => bail!("identity pair {index}.kind is not a landing mode"),
    };
    Ok(IdentityPair {
        original: validate_sha40(&raw.original, &format!("pair {index}.original"))?,
        landed: validate_sha40(&raw.landed, &format!("pair {index}.landed"))?,
        kind,
    })
}

fn validate_checked(raw: Option<RawChecked>) -> Result<Option<IdentityChecked>> {
    match raw {
        None => Ok(None),
        Some(checked) => Ok(Some(IdentityChecked {
            base: validate_sha40(&checked.base, "checked.base")?,
            head: validate_sha40(&checked.head, "checked.head")?,
        })),
    }
}

fn validate_ticket(raw: RawTicket, index: usize) -> Result<IdentityTicket> {
    let status = match raw.status.as_str() {
        "landed" => "landed",
        "refused" => "refused",
        _ => bail!("identity ticket {index}.status is invalid"),
    };
    let mode = match raw.mode.as_str() {
        "refused" => "refused",
        "ancestry" => "ancestry",
        "fast-forward" => "fast-forward",
        "squash" => "squash",
        "merge" => "merge",
        "content" => "content",
        "replay" => "replay",
        _ => bail!("identity ticket {index}.mode is invalid"),
    };
    let mut pairs = Vec::with_capacity(raw.pairs.len());
    for (pair_index, pair) in raw.pairs.into_iter().enumerate() {
        pairs.push(validate_pair(pair, pair_index)?);
    }
    {
        let mut seen: HashMap<&str, &str> = HashMap::with_capacity(pairs.len());
        for parsed in &pairs {
            if let Some(&previous) = seen.get(&*parsed.original)
                && previous != &*parsed.landed
            {
                bail!(
                    "identity ticket {index} maps {} to both {previous} and {}",
                    parsed.original,
                    parsed.landed
                );
            }
            seen.insert(&parsed.original, &parsed.landed);
        }
    }
    if status == "landed" && pairs.is_empty() {
        bail!("landed identity ticket {index} has no pairs");
    }
    if status == "refused" && !pairs.is_empty() {
        bail!("refused identity ticket {index} must not carry pairs");
    }
    let landed = validate_optional_sha40(raw.landed, &format!("ticket {index}.landed"))?;
    if status == "landed" && landed.is_none() {
        bail!("landed identity ticket {index} has no landed commit");
    }
    let source = validate_optional_sha40(raw.source, &format!("ticket {index}.source"))?;
    if status == "landed" && source.is_none() {
        bail!("landed identity ticket {index} has no source");
    }
    if raw.ticket.is_empty() {
        bail!("identity ticket {index}.ticket must be a non-empty string");
    }
    Ok(IdentityTicket {
        ticket: raw.ticket.into_boxed_str(),
        source,
        status,
        mode,
        landed,
        pairs: pairs.into_boxed_slice(),
        checked: validate_checked(raw.checked)?,
        receipt: validate_optional_sha40(raw.receipt, &format!("ticket {index}.receipt"))?,
    })
}

fn validate_publication(raw: RawPublication) -> Result<IdentityPublication> {
    if raw.schema != SOURCE_IDENTITY_SCHEMA {
        bail!("source identity schema is not recognized");
    }
    if raw.at.is_empty() {
        bail!("source identity time is invalid");
    }
    let previous = validate_optional_sha40(raw.previous, "identity previous")?;
    let mut retained = Vec::with_capacity(raw.retained.len());
    for (index, sha) in raw.retained.into_iter().enumerate() {
        retained.push(validate_sha40(&sha, &format!("retained {index}"))?);
    }
    let mut tickets = Vec::with_capacity(raw.tickets.len());
    for (index, ticket) in raw.tickets.into_iter().enumerate() {
        tickets.push(validate_ticket(ticket, index)?);
    }
    {
        let mut seen_tickets = HashSet::with_capacity(tickets.len());
        for parsed in &tickets {
            if !seen_tickets.insert(&*parsed.ticket) {
                bail!("duplicate identity ticket {}", parsed.ticket);
            }
        }
    }
    Ok(IdentityPublication {
        at: raw.at.into_boxed_str(),
        previous,
        previous_main: validate_sha40(&raw.previous_main, "identity previousMain")?,
        main: validate_sha40(&raw.main, "identity main")?,
        retained: retained.into_boxed_slice(),
        tickets: tickets.into_boxed_slice(),
    })
}

/// Validate one record body exactly like the owning reader: schema, shas,
/// ticket rules, intra-publication conflicts. Anything else fails closed.
fn read_publication(raw: &str) -> Result<IdentityPublication> {
    let parsed: RawPublication =
        serde_json::from_str(raw).context("source identity record is not valid")?;
    validate_publication(parsed)
}

fn verify_chain(entries: &[Entry]) -> Result<()> {
    for window in entries.windows(2) {
        if window[1].publication.previous.as_deref() != Some(&*window[0].sha) {
            bail!(
                "source identity chain is broken at {}",
                &window[1].sha[..10.min(window[1].sha.len())]
            );
        }
    }
    Ok(())
}

/// refuses a truncated chain: a cold walk that stops before the root (oldest record still names a previous record) is broken, not partial.
fn verify_root(entries: &[Entry]) -> Result<()> {
    match entries.first() {
        Some(oldest) if oldest.publication.previous.is_none() => Ok(()),
        Some(oldest) => bail!(
            "source identity chain is truncated at {}",
            &oldest.sha[..10.min(oldest.sha.len())]
        ),
        None => bail!("source identity chain is empty"),
    }
}

/// refuses a cache whose newest record is older than its head: a rooted but truncated cache that retains the current head must reload, mirroring the owning reader, which requires the newest entry to equal the loaded head.
fn verify_head(entries: &[Entry], head: &str) -> Result<()> {
    match entries.last() {
        Some(newest) if &*newest.sha == head => Ok(()),
        Some(newest) => bail!(
            "source identity head {} is newer than its newest cached record {}",
            &head[..10.min(head.len())],
            &newest.sha[..10.min(newest.sha.len())]
        ),
        None => bail!("source identity chain is empty"),
    }
}

/// Memoized `merge-base --is-ancestor` answers per process: identity records
/// and landing terminals repeat across lookups, so one spawn answers them all.
type AncestorMemo = Mutex<HashMap<(String, String, String), bool>>;

fn ancestor_memo() -> &'static AncestorMemo {
    static MEMO: OnceLock<AncestorMemo> = OnceLock::new();
    MEMO.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `merge-base --is-ancestor` with a same-commit shortcut and a per-process
/// memo. An unreadable graph is an error, never a silent exclusion: callers
/// fail closed on it.
fn is_ancestor_cached(repo: &Path, ancestor: &str, tip: &str) -> Result<bool> {
    if ancestor == tip {
        return Ok(true);
    }
    let key = (
        repo.display().to_string(),
        ancestor.to_string(),
        tip.to_string(),
    );
    if let Some(hit) = ancestor_memo()
        .lock()
        .expect("ancestor memo")
        .get(&key)
        .copied()
    {
        return Ok(hit);
    }
    let found = is_ancestor(repo, ancestor, tip)?;
    let mut memo = ancestor_memo().lock().expect("ancestor memo");
    if memo.len() >= ANCESTOR_MEMO_MAX {
        memo.clear();
    }
    memo.insert(key, found);
    Ok(found)
}

const ANCESTOR_MEMO_MAX: usize = 16_384;
const PROCESS_CACHE_MAX: usize = 8;
const REPO_SHAPE_CACHE_MAX: usize = 256;
const CUTOFF_CACHE_MAX: usize = 256;
const REFUSAL_CACHE_MAX: usize = 64;

/// whether one publication may contribute mappings for a checkout tip: a record counts only when its published main sits behind the tip, and a counted record whose previous main sits outside its own main is refused. graph errors refuse; unreadable ancestry never silently excludes.
fn record_authority(repo: &Path, entry: &Entry, tip: &str) -> RecordAuthority {
    let publication = &entry.publication;
    let main_selected = if &*publication.main == tip {
        true
    } else {
        match is_ancestor_cached(repo, &publication.main, tip) {
            Ok(selected) => selected,
            Err(_) => return RecordAuthority::Refused,
        }
    };
    if !main_selected {
        return RecordAuthority::Excluded;
    }
    let built_on = if publication.previous_main == publication.main {
        true
    } else {
        match is_ancestor_cached(repo, &publication.previous_main, &publication.main) {
            Ok(built) => built,
            Err(_) => return RecordAuthority::Refused,
        }
    };
    if built_on {
        RecordAuthority::Included
    } else {
        RecordAuthority::Refused
    }
}

fn git_env(cmd: &mut Command) {
    cmd.env("LC_ALL", "C");
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
}

/// One `rev-list --first-parent` chunk, newest first. `exclude` prunes the
/// walk where a cached prefix already holds.
fn rev_list_chunk(repo: &Path, next: &str, exclude: Option<&str>) -> Result<Vec<String>> {
    let mut cmd = tm_machine::git::command("git");
    git_env(&mut cmd);
    cmd.arg("-C").arg(repo).arg("--no-optional-locks").args([
        "rev-list",
        "--first-parent",
        &format!("--max-count={CHUNK}"),
        next,
    ]);
    if let Some(base) = exclude {
        cmd.arg(format!("^{base}"));
    }
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("spawn git rev-list in {}", repo.display()))?;
    if !out.status.success() {
        bail!(
            "git rev-list failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

pub(crate) fn batch_git(repo: &Path, args: &[&str], input: &[String]) -> Result<Vec<u8>> {
    let mut child = Command::new("git");
    git_env(&mut child);
    let mut child = child
        .arg("-C")
        .arg(repo)
        .arg("--no-optional-locks")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawn git {} in {}", args[0], repo.display()))?;
    let input = input.join("\n") + "\n";
    let mut stdin = child.stdin.take().context("git batch stdin")?;
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child.wait_with_output().context("wait for git batch")?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("git batch stdin writer failed"))?
        .context("write git batch input")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

fn batch_shapes(repo: &Path, names: &[String]) -> Result<Vec<Option<String>>> {
    // batch output is `<sha> <type> <size>\n<content>\n` per object, or
    // `<name> missing\n` for an unreadable one.
    let mut found = Vec::with_capacity(names.len());
    let mut at = 0usize;
    let bytes = batch_git(repo, &["cat-file", "--batch"], names)?;
    for _ in names {
        let newline = bytes
            .iter()
            .skip(at)
            .position(|b| *b == b'\n')
            .map(|pos| at + pos);
        let Some(end) = newline else {
            bail!("truncated source identity batch read");
        };
        let header = String::from_utf8_lossy(&bytes[at..end]);
        at = end + 1;
        if header.ends_with(" missing") || header.ends_with(" ambiguous") {
            found.push(None);
            continue;
        }
        let size: usize = header
            .split(' ')
            .nth(2)
            .and_then(|s| s.parse().ok())
            .with_context(|| format!("unparseable cat-file header {header:?}"))?;
        let content = bytes
            .get(at..at + size)
            .context("truncated source identity batch content")?;
        found.push(Some(
            String::from_utf8(content.to_vec()).context("source identity record is not UTF-8")?,
        ));
        at += size + 1;
    }
    Ok(found)
}

fn missing_record_blobs(repo: &Path, commits: &[String]) -> Result<Vec<String>> {
    // raw diffs reveal the record blob IDs without reading any blob contents.
    let diffs = batch_git(
        repo,
        &[
            "diff-tree",
            "--stdin",
            "--root",
            "-m",
            "--no-commit-id",
            "--no-renames",
            "--raw",
            "--no-abbrev",
            "-r",
            "--",
            SOURCE_IDENTITY_FILE,
        ],
        commits,
    )?;
    let blobs: HashSet<_> = std::str::from_utf8(&diffs)?
        .lines()
        .filter(|line| line.starts_with(':'))
        .filter_map(|line| line.split_ascii_whitespace().nth(3))
        .filter(|sha| is_sha40(sha) && sha.bytes().any(|digit| digit != b'0'))
        .map(str::to_string)
        .collect();
    if blobs.is_empty() {
        return Ok(Vec::new());
    }
    let blobs: Vec<_> = blobs.into_iter().collect();
    let checked = batch_git(repo, &["cat-file", "--batch-check"], &blobs)?;
    Ok(std::str::from_utf8(&checked)?
        .lines()
        .filter_map(|line| line.strip_suffix(" missing"))
        .filter(|sha| is_sha40(sha))
        .map(str::to_owned)
        .collect())
}

fn fetch_record_blobs(repo: &Path, missing: &[String], deadline: Instant) -> Result<()> {
    for chunk in missing.chunks(CHUNK) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("fetching source identity record blobs timed out");
        }
        let mut cmd = tm_machine::git::command("git");
        git_env(&mut cmd);
        cmd.arg("-C")
            .arg(repo)
            .args([
                "-c",
                "fetch.negotiationAlgorithm=noop",
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--refmap=",
                "--recurse-submodules=no",
                "origin",
            ])
            .args(chunk)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = crate::session_resources::run_command_with_timeout(cmd, remaining)?;
        if !out.status.success() {
            bail!(
                "fetch source identity record blobs: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    Ok(())
}

/// Read identity commits newest-first, stopping at the cached prefix or root.
fn read_segment(
    repo: &Path,
    head: &str,
    cached_head: Option<&str>,
    fetch_blobs: Option<&FetchRecordBlobs<'_>>,
) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut next: Option<String> = Some(head.to_string());
    while let Some(current) = next {
        let lines = rev_list_chunk(repo, &current, cached_head)?;
        if lines.is_empty() {
            break;
        }
        let names: Vec<String> = lines
            .iter()
            .map(|sha| format!("{sha}:{SOURCE_IDENTITY_FILE}"))
            .collect();
        let mut contents = batch_shapes(repo, &names)?;
        let mut hydrated = false;
        for (index, sha) in lines.iter().enumerate() {
            if contents[index].is_none()
                && !hydrated
                && let Some(fetch_blobs) = fetch_blobs
            {
                let missing = missing_record_blobs(repo, &lines)?;
                if !missing.is_empty() {
                    fetch_blobs(&missing).context(RecordFetchError)?;
                }
                contents = batch_shapes(repo, &names)?;
                hydrated = true;
            }
            let body = contents[index]
                .as_deref()
                .with_context(|| format!("missing source identity record {sha}"))?;
            let publication = read_publication(body)
                .with_context(|| format!("unreadable source identity record {sha}"))?;
            let root = publication.previous.is_none();
            out.push(Entry {
                sha: sha.as_str().into(),
                publication,
            });
            if root {
                return Ok(out);
            }
        }
        next = out
            .last()
            .and_then(|entry| entry.publication.previous.as_deref())
            .filter(|previous| Some(*previous) != cached_head)
            .map(str::to_string);
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordAuthority {
    Included,
    Excluded,
    Refused,
}

/// The validated identity of one authored commit.
#[derive(Debug, Clone)]
pub struct OriginalIdentity {
    pub original: String,
    pub landed: String,
    pub kind: String,
    /// rewritten commits this original stood at before its newest landing.
    pub aliases: Vec<String>,
    pub ticket: String,
    /// the identity publication that recorded this mapping.
    pub record: String,
}

/// validated chain with both lookup directions. successive records fold into aliases: an original resolves through every later rewrite to its newest landed commit. lookups walk records newest-first with a per-record authority check, so one implementation serves the structural unit tests and the checkout-scoped readers.
#[derive(Debug, Clone)]
pub struct SourceIdentityIndex {
    head: Box<str>,
    entries: Box<[Entry]>,
}

impl SourceIdentityIndex {
    /// `entries` arrive oldest-first; later publications overwrite earlier
    /// mappings for the same original, matching the owning reader. Within one
    /// publication, the original on main takes precedence over a replay.
    /// Disagreeing rewrites and alias cycles refuse the chain.
    fn build(head: String, entries: Vec<Entry>) -> Result<Self> {
        verify_chain(&entries)?;
        {
            let mut direct: HashMap<&str, (&str, &str)> = HashMap::new();
            for entry in &entries {
                for ticket in &entry.publication.tickets {
                    for pair in &ticket.pairs {
                        if let Some(&(landed, record)) = direct.get(&*pair.original)
                            && landed != &*pair.landed
                            && record == &*entry.sha
                        {
                            if landed == &*pair.original {
                                continue;
                            }
                            if pair.landed != pair.original {
                                bail!(
                                    "conflicting identity for {} in {}",
                                    pair.original,
                                    &entry.sha[..10.min(entry.sha.len())]
                                );
                            }
                        }
                        direct.insert(&pair.original, (&pair.landed, &entry.sha));
                    }
                }
            }
            for &original in direct.keys() {
                let mut terminal = direct[original].0;
                let mut seen = HashSet::from([original]);
                while let Some(&(landed, _)) = direct.get(terminal) {
                    if landed == terminal {
                        break;
                    }
                    if !seen.insert(landed) {
                        bail!("cyclic source identity for {original}");
                    }
                    terminal = landed;
                }
            }
        }
        Ok(Self {
            head: head.into_boxed_str(),
            entries: entries.into_boxed_slice(),
        })
    }

    /// Structural lookup for unit tests: every record contributes, every
    /// terminal counts. Checkout-scoped readers use the free functions below.
    #[cfg(test)]
    pub fn resolve_original(&self, original: &str) -> Option<OriginalIdentity> {
        walk_original(
            &self.entries,
            original,
            &|_| RecordAuthority::Included,
            &|_| true,
        )
    }

    /// Structural lookup for unit tests; see `resolve_original`.
    #[cfg(test)]
    pub fn landed_originals(&self, landed: &str) -> Vec<OriginalIdentity> {
        collect_landed(
            &self.entries,
            landed,
            &|_| RecordAuthority::Included,
            &|_| true,
        )
    }
}

/// Newest publication naming `original`, preferring ancestry within it.
fn find_hop<'a>(
    entries: &'a [Entry],
    original: &str,
    authority: &dyn Fn(&Entry) -> RecordAuthority,
) -> Result<Option<(&'a Entry, &'a IdentityTicket, &'a IdentityPair)>> {
    for entry in entries.iter().rev() {
        let Some((ticket, pair)) = entry
            .publication
            .tickets
            .iter()
            .flat_map(|ticket| ticket.pairs.iter().map(move |pair| (ticket, pair)))
            .filter(|(_, pair)| &*pair.original == original)
            .max_by_key(|(_, pair)| &*pair.landed == original)
        else {
            continue;
        };
        match authority(entry) {
            RecordAuthority::Included => return Ok(Some((entry, ticket, pair))),
            RecordAuthority::Excluded => continue,
            RecordAuthority::Refused => {
                bail!(
                    "source identity record {} is not built on its main",
                    &entry.sha[..10.min(entry.sha.len())]
                )
            }
        }
    }
    Ok(None)
}

/// Follow an original through every later rewrite to its newest landing.
/// Newest-selected wins per hop; the ticket and record come from the first
/// hop, the kind from the last, matching the owning proof reader.
fn walk_original(
    entries: &[Entry],
    original: &str,
    authority: &dyn Fn(&Entry) -> RecordAuthority,
    terminal_ok: &dyn Fn(&str) -> bool,
) -> Option<OriginalIdentity> {
    if !is_sha40(original) {
        return None;
    }
    let mut current = original.to_string();
    let mut first: Option<(String, String)> = None;
    let mut kind = String::new();
    let mut landings: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::from([original.to_string()]);
    loop {
        let Ok(hop) = find_hop(entries, &current, authority) else {
            return None;
        };
        let Some((entry, ticket, pair)) = hop else {
            break;
        };
        if first.is_none() {
            first = Some((ticket.ticket.to_string(), entry.sha.to_string()));
        }
        kind = pair.kind.to_string();
        if pair.landed.as_ref() == current {
            landings.push(current.clone());
            break;
        }
        if !seen.insert(pair.landed.to_string()) {
            return None;
        }
        landings.push(pair.landed.to_string());
        current = pair.landed.to_string();
    }
    let (ticket, record) = first?;
    let terminal = landings.pop()?;
    if !terminal_ok(&terminal) {
        return None;
    }
    Some(OriginalIdentity {
        original: original.to_string(),
        landed: terminal,
        kind,
        aliases: landings,
        ticket,
        record,
    })
}

/// Every authored identity touching `landed`: newest landings, intermediate
/// rewrite aliases, the original itself, and each included ticket carrier.
/// A refused record on a candidate's own path drops that candidate; other
/// candidates still answer.
fn collect_landed<'a>(
    entries: &'a [Entry],
    landed: &str,
    authority: &dyn Fn(&Entry) -> RecordAuthority,
    terminal_ok: &dyn Fn(&str) -> bool,
) -> Vec<OriginalIdentity> {
    let mut authorities: HashMap<&str, RecordAuthority> = HashMap::new();
    let mut authorized = |entry: &'a Entry| {
        *authorities
            .entry(&entry.sha)
            .or_insert_with(|| authority(entry))
    };
    // seed originals from included records, newest-first for determinism.
    let mut seeds: Vec<&str> = Vec::new();
    let mut seen_seed: HashSet<&str> = HashSet::new();
    let mut carriers: Vec<(&str, &str)> = Vec::new();
    for entry in entries.iter().rev() {
        if authorized(entry) != RecordAuthority::Included {
            continue;
        }
        for ticket in &entry.publication.tickets {
            if let Some(carrier) = ticket.landed.as_deref() {
                for pair in &ticket.pairs {
                    carriers.push((carrier, &pair.original));
                }
            }
            for pair in &ticket.pairs {
                for seed in [&*pair.original, &*pair.landed] {
                    if seen_seed.insert(seed) {
                        seeds.push(seed);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut seen_original: HashSet<String> = HashSet::new();
    for seed in seeds {
        let Some(found) = walk_original(entries, seed, authority, terminal_ok) else {
            continue;
        };
        if !seen_original.insert(found.original.clone()) {
            continue;
        }
        let touches = found.landed == landed
            || found.aliases.iter().any(|alias| alias == landed)
            || found.original == landed;
        let carried = carriers
            .iter()
            .any(|&(carrier, original)| carrier == landed && original == found.original);
        if touches || carried {
            out.push(found);
        }
    }
    out
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct IdentityPair {
    pub original: Box<str>,
    pub landed: Box<str>,
    pub kind: &'static str,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct IdentityChecked {
    pub base: Box<str>,
    pub head: Box<str>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct IdentityTicket {
    pub ticket: Box<str>,
    pub source: Option<Box<str>>,
    pub status: &'static str,
    pub mode: &'static str,
    pub landed: Option<Box<str>>,
    pub pairs: Box<[IdentityPair]>,
    pub checked: Option<IdentityChecked>,
    pub receipt: Option<Box<str>>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct IdentityPublication {
    pub at: Box<str>,
    pub previous: Option<Box<str>>,
    #[serde(rename = "previousMain")]
    pub previous_main: Box<str>,
    pub main: Box<str>,
    pub retained: Box<[Box<str>]>,
    pub tickets: Box<[IdentityTicket]>,
}

#[derive(Debug, Clone)]
struct Entry {
    sha: Box<str>,
    publication: IdentityPublication,
}

/// The identity head: the exact ref, never HEAD or a guess. `None` when this
/// repository has no identity chain to consume.
fn identity_head_uncached(repo: &Path) -> Option<String> {
    let out = crate::git::git_output(repo, &["rev-parse", "--verify", SOURCE_IDENTITY_REF]).ok()?;
    if !out.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&out.stdout).trim().to_string();
    head.lines()
        .next()
        .map(str::to_string)
        .filter(|s| is_sha40(s))
}

/// The checkout identity is scoped to: `origin/main`, else local `main`.
/// `None` fails closed (no tip, no mapping claims).
fn selected_tip_uncached(repo: &Path) -> Option<String> {
    for tip_ref in ["origin/main^{commit}", "main^{commit}"] {
        let Ok(out) = crate::git::git_output(repo, &["rev-parse", "--verify", tip_ref]) else {
            continue;
        };
        if out.status.success() {
            let tip = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if is_sha40(&tip) {
                return Some(tip);
            }
        }
    }
    None
}

fn common_dir(repo: &Path) -> Option<String> {
    crate::git::git_output(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()
    .filter(|out| out.status.success())
    .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    .filter(|s| !s.is_empty())
}

fn is_ancestor(repo: &Path, ancestor: &str, tip: &str) -> Result<bool> {
    let mut cmd = tm_machine::git::command("git");
    git_env(&mut cmd);
    let out = cmd
        .arg("-C")
        .arg(repo)
        .arg("--no-optional-locks")
        .args(["merge-base", "--is-ancestor", ancestor, tip])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("spawn git merge-base in {}", repo.display()))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "git merge-base failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

fn process_cache() -> &'static Mutex<HashMap<String, std::sync::Arc<SourceIdentityIndex>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, std::sync::Arc<SourceIdentityIndex>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// (identity head, selected tip) per repository path.
type RepoShape = (Option<String>, Option<String>);

/// per-repo answers that cannot change under a one-shot CLI invocation (`tm task show`, `tm git why`, the `land` script); a long-lived caller that moves refs mid-process must not reuse these.
fn repo_shape_cache() -> &'static Mutex<HashMap<String, RepoShape>> {
    static CACHE: OnceLock<Mutex<HashMap<String, RepoShape>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// (identity head, selected tip) for `repo`, computing each at most once per
/// process. `None` head means no identity ref; `None` tip fails closed.
fn head_and_tip(repo: &Path) -> (Option<String>, Option<String>) {
    let key = repo.display().to_string();
    if let Some(hit) = repo_shape_cache()
        .lock()
        .expect("source identity shape cache")
        .get(&key)
        .cloned()
    {
        return hit;
    }
    let shaped = (identity_head_uncached(repo), selected_tip_uncached(repo));
    let mut cache = repo_shape_cache()
        .lock()
        .expect("source identity shape cache");
    if cache.len() >= REPO_SHAPE_CACHE_MAX {
        cache.clear();
    }
    cache.insert(key, shaped.clone());
    shaped
}

/// Cutoff per (graph, chain head, tip).
type CutoffKey = (PathBuf, String, String);

/// Newest publication index at or behind `tip`, memoized per chain and tip.
fn cutoff_cache() -> &'static Mutex<HashMap<CutoffKey, Option<usize>>> {
    static CACHE: OnceLock<Mutex<HashMap<CutoffKey, Option<usize>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_file(common: &str) -> Option<PathBuf> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    common.hash(&mut hasher);
    let name = format!("source-identity-{:016x}.json", hasher.finish());
    crate::paths::state_dir()
        .ok()
        .map(|dir| dir.join("cache").join(name))
}

/// newest publication index at or behind `tip`, so a future publication never counts as membership in an earlier main; memoized per chain head and tip, so the common case costs one spawn per process.
fn cutoff_for_tip(repo: &Path, head: &str, entries: &[Entry], tip: &str) -> Option<usize> {
    let key = (repo.to_path_buf(), head.to_string(), tip.to_string());
    if let Some(hit) = cutoff_cache()
        .lock()
        .expect("source identity cutoff cache")
        .get(&key)
        .copied()
    {
        return hit;
    }
    let mut cutoff = None;
    for (index, entry) in entries.iter().enumerate().rev() {
        if &*entry.publication.main == tip {
            cutoff = Some(index);
            break;
        }
        if is_ancestor(repo, &entry.publication.main, tip).unwrap_or(false) {
            cutoff = Some(index);
            break;
        }
    }
    let mut cache = cutoff_cache().lock().expect("source identity cutoff cache");
    if cache.len() >= CUTOFF_CACHE_MAX {
        cache.clear();
    }
    cache.insert(key, cutoff);
    cutoff
}

/// full chain at `head`, reusing the on-disk cache incrementally when it connects, else reading whole; every path revalidates the chain and root and discards a cache that does not verify. shared by refcount so a 200-commit `task show` resolves against one loaded chain. structural failures after a complete read are shared; I/O failures can be retried.
fn load_full(
    repo: &Path,
    head: &str,
    fetch_blobs: Option<&FetchRecordBlobs<'_>>,
) -> Result<std::sync::Arc<SourceIdentityIndex>> {
    let common = common_dir(repo).unwrap_or_else(|| repo.display().to_string());
    let key = format!("{common}\0{head}");
    if let Some(refusal) = refusal_cache()
        .lock()
        .expect("source identity refusal cache")
        .get(&key)
    {
        bail!("{refusal}");
    }
    load_full_uncached(repo, head, &common, key, fetch_blobs)
}

fn refusal_cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn store_process_cache(common: &str, shared: std::sync::Arc<SourceIdentityIndex>) {
    let mut cache = process_cache().lock().expect("source identity cache");
    if cache.len() >= PROCESS_CACHE_MAX && !cache.contains_key(common) {
        cache.clear();
    }
    cache.insert(common.to_string(), shared);
}

fn load_full_uncached(
    repo: &Path,
    head: &str,
    common: &str,
    refusal_key: String,
    fetch_blobs: Option<&FetchRecordBlobs<'_>>,
) -> Result<std::sync::Arc<SourceIdentityIndex>> {
    // key by repository common dir (not head) so advancing source-identity refs
    // replace the previous snapshot in place instead of leaking one full index per landing.
    let cached = process_cache()
        .lock()
        .expect("source identity cache")
        .get(common)
        .cloned();
    if let Some(hit) = cached {
        if &*hit.head == head {
            return Ok(hit);
        }
        // extend the verified in-memory prefix directly when head moved forward,
        // avoiding a 20+ MB disk reread on every landing.
        let segment = match read_segment(repo, head, Some(&hit.head), fetch_blobs) {
            Ok(segment) => Some(segment),
            Err(error) if error.is::<RecordFetchError>() => return Err(error),
            Err(_) => None,
        };
        if let Some(segment) = segment
            && segment
                .last()
                .and_then(|oldest| oldest.publication.previous.as_deref())
                == Some(&*hit.head)
        {
            let mut combined = Vec::with_capacity(hit.entries.len() + segment.len());
            combined.extend(hit.entries.iter().cloned());
            combined.extend(segment.into_iter().rev());
            if verify_chain(&combined).is_ok()
                && verify_root(&combined).is_ok()
                && let Ok(index) = SourceIdentityIndex::build(head.to_string(), combined)
            {
                write_cache(common, &index);
                let shared = std::sync::Arc::new(index);
                store_process_cache(common, shared.clone());
                return Ok(shared);
            }
        }
    }
    if let Some(index) = read_cached(repo, head, fetch_blobs)? {
        let shared = std::sync::Arc::new(index);
        store_process_cache(common, shared.clone());
        return Ok(shared);
    }
    let mut entries = read_segment(repo, head, None, fetch_blobs)?;
    entries.reverse();
    verify_root(&entries)?;
    let index = match SourceIdentityIndex::build(head.to_string(), entries) {
        Ok(index) => index,
        Err(error) => {
            let mut refusals = refusal_cache()
                .lock()
                .expect("source identity refusal cache");
            if refusals.len() >= REFUSAL_CACHE_MAX {
                refusals.clear();
            }
            refusals.insert(refusal_key, format!("{error:#}"));
            return Err(error);
        }
    };
    write_cache(common, &index);
    let shared = std::sync::Arc::new(index);
    store_process_cache(common, shared.clone());
    Ok(shared)
}

#[derive(serde::Deserialize)]
struct RawCacheEntry {
    sha: String,
    publication: RawPublication,
}

#[derive(serde::Deserialize)]
struct RawCacheFile {
    schema: String,
    head: String,
    entries: Vec<RawCacheEntry>,
}

/// Read the on-disk cache: exact head, every record revalidated, chain and
/// root reverified, then extended by one segment when the head moved. `Ok(None)`
/// means no usable cache (absent, stale, or refusing), never a partial index.
fn read_cached(
    repo: &Path,
    head: &str,
    fetch_blobs: Option<&FetchRecordBlobs<'_>>,
) -> Result<Option<SourceIdentityIndex>> {
    let common = common_dir(repo).unwrap_or_else(|| repo.display().to_string());
    let Some(path) = cache_file(&common) else {
        return Ok(None);
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    let parsed: RawCacheFile = match serde_json::from_slice(&bytes) {
        Ok(parsed) => parsed,
        Err(_) => return Ok(None),
    };
    if parsed.schema != SOURCE_IDENTITY_CACHE_SCHEMA {
        return Ok(None);
    }
    let cached_head = parsed.head;
    let mut entries = Vec::with_capacity(parsed.entries.len());
    for raw in parsed.entries {
        if !is_sha40(&raw.sha) {
            return Ok(None);
        }
        let publication = match validate_publication(raw.publication) {
            Ok(publication) => publication,
            Err(_) => return Ok(None),
        };
        entries.push(Entry {
            sha: raw.sha.into_boxed_str(),
            publication,
        });
    }
    if verify_chain(&entries).is_err() || verify_root(&entries).is_err() {
        return Ok(None);
    }
    // a rooted cache that retains the head but ends at an older publication
    // answers from incomplete history unless it reloads; the head-moved path
    // below extends instead, so only the equal-head hit needs this check.
    if cached_head == head {
        if verify_head(&entries, head).is_err() {
            return Ok(None);
        }
        let index = match SourceIdentityIndex::build(head.to_string(), entries) {
            Ok(index) => index,
            Err(_) => return Ok(None),
        };
        return Ok(Some(index));
    }
    // head moved: the cached prefix only holds when the new segment connects.
    let segment = match read_segment(repo, head, Some(&cached_head), fetch_blobs) {
        Ok(segment) => segment,
        Err(error) if error.is::<RecordFetchError>() => return Err(error),
        Err(_) => return Ok(None),
    };
    let Some(oldest) = segment.last() else {
        return Ok(None);
    };
    if oldest.publication.previous.as_deref() != Some(cached_head.as_str()) {
        return Ok(None);
    }
    // cached prefix is oldest-first; the new segment arrives newest-first.
    let mut combined = entries;
    combined.extend(segment.into_iter().rev());
    if verify_chain(&combined).is_err() || verify_root(&combined).is_err() {
        return Ok(None);
    }
    let index = match SourceIdentityIndex::build(head.to_string(), combined) {
        Ok(index) => index,
        Err(_) => return Ok(None),
    };
    write_cache(&common, &index);
    Ok(Some(index))
}

/// borrowed view of one publication with `schema` included so `write_cache`
/// serializes directly without building intermediate `serde_json::Value` DOMs.
#[derive(serde::Serialize)]
struct PublicationRef<'a> {
    schema: &'static str,
    at: &'a str,
    previous: Option<&'a str>,
    #[serde(rename = "previousMain")]
    previous_main: &'a str,
    main: &'a str,
    retained: &'a [Box<str>],
    tickets: &'a [IdentityTicket],
}

#[derive(serde::Serialize)]
struct CacheEntryRef<'a> {
    sha: &'a str,
    publication: PublicationRef<'a>,
}

#[derive(serde::Serialize)]
struct CacheFileRef<'a> {
    schema: &'static str,
    head: &'a str,
    entries: Vec<CacheEntryRef<'a>>,
}

fn cache_entry_ref(entry: &Entry) -> CacheEntryRef<'_> {
    CacheEntryRef {
        sha: &entry.sha,
        publication: PublicationRef {
            schema: SOURCE_IDENTITY_SCHEMA,
            at: &entry.publication.at,
            previous: entry.publication.previous.as_deref(),
            previous_main: &entry.publication.previous_main,
            main: &entry.publication.main,
            retained: &entry.publication.retained,
            tickets: &entry.publication.tickets,
        },
    }
}

/// Best-effort cache write; a failure only costs the next read.
fn write_cache(common: &str, index: &SourceIdentityIndex) {
    let Some(path) = cache_file(common) else {
        return;
    };
    let payload = CacheFileRef {
        schema: SOURCE_IDENTITY_CACHE_SCHEMA,
        head: &index.head,
        entries: index.entries.iter().map(cache_entry_ref).collect(),
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = crate::paths::atomic_write_private(&path, &bytes);
    }
}

/// the crate's scoped view: the full chain, the newest-publication cutoff at or behind the checkout tip, and the tip. `None` fails closed (no ref, unreadable chain, broken root, no tip, or no publication behind the tip). lookups also require each contributing record's own main behind the tip.
fn scoped_view(repo: &Path) -> Option<(std::sync::Arc<SourceIdentityIndex>, usize, String)> {
    let (head, tip) = head_and_tip(repo);
    let (head, tip) = (head?, tip?);
    let (full, cutoff) = scoped_chain(repo, &head, &tip, None)?;
    Some((full, cutoff, tip))
}

fn scoped_chain(
    repo: &Path,
    head: &str,
    tip: &str,
    fetch_blobs: Option<&FetchRecordBlobs<'_>>,
) -> Option<(std::sync::Arc<SourceIdentityIndex>, usize)> {
    scoped_chain_from(repo, repo, head, tip, fetch_blobs)
        .ok()
        .flatten()
}

fn scoped_chain_from(
    ledger: &Path,
    main: &Path,
    head: &str,
    tip: &str,
    fetch_blobs: Option<&FetchRecordBlobs<'_>>,
) -> Result<Option<(std::sync::Arc<SourceIdentityIndex>, usize)>> {
    if !is_sha40(head) || !is_sha40(tip) {
        return Ok(None);
    }
    let full = match load_full(ledger, head, fetch_blobs) {
        Ok(full) => full,
        Err(error) if error.is::<RecordFetchError>() => return Err(error),
        Err(_) => return Ok(None),
    };
    Ok(cutoff_for_tip(main, head, &full.entries, tip).map(|cutoff| (full, cutoff)))
}

/// Resolve an authored commit to its newest landed copy, scoped to the
/// checkout's selected tip. `None` means unknown or refused: the caller keeps
/// its plain answer, never a guessed mapping.
pub fn resolve_original(repo: &Path, original: &str) -> Option<OriginalIdentity> {
    if !is_sha40(original) {
        return None;
    }
    let (full, cutoff, tip) = scoped_view(repo)?;
    resolve_scoped_original(repo, &full.entries[..=cutoff], &tip, original)
}

/// Resolve a batch of authored commits against one scoped view of the ledger.
pub fn resolve_originals(repo: &Path, originals: &[&str]) -> HashMap<String, OriginalIdentity> {
    let mut out = HashMap::new();
    let valid: Vec<&str> = originals
        .iter()
        .copied()
        .filter(|original| is_sha40(original))
        .collect();
    if valid.is_empty() {
        return out;
    }
    let Some((full, cutoff, tip)) = scoped_view(repo) else {
        return out;
    };
    let entries = &full.entries[..=cutoff];
    for original in valid {
        if let Some(identity) = resolve_scoped_original(repo, entries, &tip, original) {
            out.insert(original.to_string(), identity);
        }
    }
    out
}

/// Filter a batch of source commits against an explicitly fetched ledger and tip.
pub fn landed_sources<'a>(
    repo: &Path,
    head: &str,
    tip: &str,
    originals: &'a [String],
) -> Vec<&'a str> {
    let deadline = Instant::now() + Duration::from_secs(50);
    let fetch_blobs = |missing: &[String]| fetch_record_blobs(repo, missing, deadline);
    let Some((full, cutoff)) = scoped_chain(repo, head, tip, Some(&fetch_blobs)) else {
        return Vec::new();
    };
    let entries = &full.entries[..=cutoff];
    originals
        .iter()
        .map(String::as_str)
        .filter(|original| resolve_scoped_original(repo, entries, tip, original).is_some())
        .collect()
}

fn resolve_scoped_original(
    repo: &Path,
    entries: &[Entry],
    tip: &str,
    original: &str,
) -> Option<OriginalIdentity> {
    walk_original(
        entries,
        original,
        &|entry| record_authority(repo, entry, tip),
        // the resolved landing only counts when it is actually behind the tip.
        &|landed| landed == tip || is_ancestor_cached(repo, landed, tip).unwrap_or(false),
    )
}

/// Resolve a landed (or intermediate alias, or original) commit to the
/// authored identities it carries, scoped the same way. Empty means unknown
/// or refused.
pub fn resolve_landed(repo: &Path, landed: &str) -> Vec<OriginalIdentity> {
    if !is_sha40(landed) {
        return Vec::new();
    }
    let Some((full, cutoff, tip)) = scoped_view(repo) else {
        return Vec::new();
    };
    collect_landed(
        &full.entries[..=cutoff],
        landed,
        &|entry| record_authority(repo, entry, &tip),
        // keep only identities whose newest landing sits behind the tip.
        &|terminal| terminal == tip || is_ancestor_cached(repo, terminal, &tip).unwrap_or(false),
    )
}

/// publication clocks for a bounded history read at an explicit remote tip: committer dates survive some landing rewrites, so they are not publication times. reuses the validated ledger reader; a repository without an authoritative record keeps its Git dates.
pub(crate) fn publication_times(
    ledger: &Path,
    main: &Path,
    head: &str,
    tip: &str,
    landed: &[&str],
    since_ms: Option<u64>,
    fetch_blobs: &FetchRecordBlobs<'_>,
) -> Result<HashMap<String, u64>> {
    let mut times = HashMap::new();
    let Some((full, cutoff)) = scoped_chain_from(ledger, main, head, tip, Some(fetch_blobs))?
    else {
        return Ok(times);
    };
    let mut remaining: HashSet<&str> = landed.iter().copied().collect();
    if let Some(window_start_ms) = since_ms {
        for entry in &full.entries[..=cutoff] {
            let Ok(at) = chrono::DateTime::parse_from_rfc3339(&entry.publication.at) else {
                continue;
            };
            let Ok(ms) = u64::try_from(at.timestamp_millis()) else {
                continue;
            };
            if ms < window_start_ms {
                continue;
            }
            for pair in entry
                .publication
                .tickets
                .iter()
                .flat_map(|ticket| &ticket.pairs)
            {
                remaining.insert(&pair.landed);
            }
        }
    }
    // a later ticket may carry an already published commit again. retain the
    // first authoritative publication rather than moving its clock forward.
    for entry in &full.entries[..=cutoff] {
        if remaining.is_empty() {
            break;
        }
        let matches: Vec<_> = entry
            .publication
            .tickets
            .iter()
            .flat_map(|ticket| &ticket.pairs)
            .filter(|pair| remaining.contains(&*pair.landed))
            .collect();
        if matches.is_empty() {
            continue;
        }
        match record_authority(main, entry, tip) {
            RecordAuthority::Excluded => continue,
            RecordAuthority::Refused => return Ok(HashMap::new()),
            RecordAuthority::Included => {}
        }
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(&entry.publication.at) else {
            return Ok(HashMap::new());
        };
        let Ok(ms) = u64::try_from(at.timestamp_millis()) else {
            return Ok(HashMap::new());
        };
        for pair in matches {
            if remaining.remove(&*pair.landed) {
                times.insert(pair.landed.to_string(), ms);
            }
        }
    }
    Ok(times)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(fill: char) -> String {
        std::iter::repeat_n(fill, 40).collect()
    }

    fn pair(original: &str, landed: &str, kind: &str) -> serde_json::Value {
        serde_json::json!({"original": original, "landed": landed, "kind": kind})
    }

    fn ticket(
        ticket: &str,
        pairs: Vec<serde_json::Value>,
        landed: Option<&str>,
    ) -> serde_json::Value {
        serde_json::json!({
            "ticket": ticket,
            "source": sha('1'),
            "status": "landed",
            "mode": "replay",
            "landed": landed,
            "pairs": pairs,
        })
    }

    fn record(
        at: &str,
        previous: Option<&str>,
        previous_main: &str,
        main: &str,
        tickets: Vec<serde_json::Value>,
    ) -> String {
        serde_json::json!({
            "schema": SOURCE_IDENTITY_SCHEMA,
            "at": at,
            "previous": previous,
            "previousMain": previous_main,
            "main": main,
            "retained": [],
            "tickets": tickets,
        })
        .to_string()
    }

    fn entry(fill: char, body: &str) -> Entry {
        Entry {
            sha: sha(fill).into_boxed_str(),
            publication: read_publication(body).expect("test record parses"),
        }
    }

    #[test]
    fn source_ancestry_validates_and_preserves_the_canonical_publication() {
        {
            let temp = tempfile::tempdir().unwrap();
            let repo = temp.path();
            let git = |args: &[&str]| {
                let output = Command::new("git")
                    .arg("-C")
                    .arg(repo)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "test")
                    .env("GIT_AUTHOR_EMAIL", "test@example.com")
                    .env("GIT_COMMITTER_NAME", "test")
                    .env("GIT_COMMITTER_EMAIL", "test@example.com")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                String::from_utf8(output.stdout).unwrap().trim().to_string()
            };
            git(&["init", "-q"]);
            std::fs::write(
                repo.join(SOURCE_IDENTITY_FILE),
                record("2026-10-29T00:00:00Z", None, &sha('a'), &sha('b'), vec![]),
            )
            .unwrap();
            git(&["add", SOURCE_IDENTITY_FILE]);
            git(&["commit", "-qm", "identity"]);
            let head = git(&["rev-parse", "HEAD"]);
            let object = repo.join(".git/objects").join(&head[..2]).join(&head[2..]);
            let saved = repo.join("saved-object");
            std::fs::rename(&object, &saved).unwrap();
            assert!(load_full(repo, &head, None).is_err());
            std::fs::rename(saved, object).unwrap();
            assert!(load_full(repo, &head, None).is_ok());
        }

        {
            let body = record(
                "2026-10-29T00:00:00Z",
                None,
                &sha('a'),
                &sha('b'),
                vec![ticket(
                    "t-1",
                    vec![pair(&sha('1'), &sha('1'), "ancestry")],
                    Some(&sha('1')),
                )],
            );
            let publication = read_publication(&body).expect("parses");
            assert_eq!(&*publication.main, sha('b'));
            assert_eq!(publication.tickets.len(), 1);
            let index =
                SourceIdentityIndex::build(sha('9'), vec![entry('9', &body)]).expect("builds");
            assert_eq!(index.entries.len(), 1);
            let identity = index.resolve_original(&sha('1')).expect("resolves");
            assert_eq!(identity.landed, sha('1'));
            assert!(identity.aliases.is_empty());
        }

        {
            let body = record(
                "2026-10-29T00:00:00Z",
                None,
                &sha('a'),
                &sha('b'),
                vec![ticket(
                    "t-1",
                    vec![
                        pair(&sha('1'), &sha('2'), "replay"),
                        pair(&sha('1'), &sha('3'), "replay"),
                    ],
                    Some(&sha('2')),
                )],
            );
            assert!(read_publication(&body).is_err());
        }

        {
            let first = record(
                "2026-10-29T00:00:00Z",
                None,
                &sha('a'),
                &sha('b'),
                vec![ticket(
                    "t-1",
                    vec![pair(&sha('1'), &sha('1'), "ancestry")],
                    Some(&sha('1')),
                )],
            );
            let second = record(
                "2026-10-29T01:00:00Z",
                Some(&sha('0')),
                &sha('b'),
                &sha('c'),
                vec![ticket(
                    "t-2",
                    vec![pair(&sha('2'), &sha('2'), "ancestry")],
                    Some(&sha('2')),
                )],
            );
            let entries = vec![entry('8', &first), entry('9', &second)];
            assert!(SourceIdentityIndex::build(sha('9'), entries).is_err());
        }

        {
            let first = record(
                "2026-10-29T00:00:00Z",
                None,
                &sha('a'),
                &sha('b'),
                vec![ticket(
                    "t-1",
                    vec![pair(&sha('1'), &sha('2'), "replay")],
                    Some(&sha('2')),
                )],
            );
            let second = record(
                "2026-10-29T01:00:00Z",
                Some(&sha('8')),
                &sha('b'),
                &sha('c'),
                vec![ticket(
                    "t-1",
                    vec![pair(&sha('2'), &sha('3'), "replay")],
                    Some(&sha('3')),
                )],
            );
            let index =
                SourceIdentityIndex::build(sha('9'), vec![entry('8', &first), entry('9', &second)])
                    .expect("builds");
            let identity = index.resolve_original(&sha('1')).expect("resolves");
            assert_eq!(identity.landed, sha('3'));
            assert_eq!(identity.aliases, vec![sha('2')]);
            assert_eq!(identity.kind, "replay");
            // the intermediate alias answers too.
            let landed = index.landed_originals(&sha('2'));
            assert!(landed.iter().any(|item| item.original == sha('1')));
        }

        {
            let body = record(
                "2026-10-29T00:00:00Z",
                None,
                &sha('a'),
                &sha('b'),
                vec![ticket(
                    "t-1",
                    vec![pair(&sha('1'), &sha('1'), "ancestry")],
                    Some(&sha('1')),
                )],
            );
            let entry = entry('9', &body);
            let cached = cache_entry_ref(&entry);
            // without the schema the revalidation below always fails, the cache
            // never hits, and every lookup falls back to a cold read.
            let serialized =
                serde_json::to_string(&cached.publication).expect("cached record serializes");
            read_publication(&serialized).expect("cached record revalidates");
        }

        {
            let temp = tempfile::tempdir().unwrap();
            let repo = temp.path();
            let git = |args: &[&str]| {
                let output = Command::new("git")
                    .arg("-C")
                    .arg(repo)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "test")
                    .env("GIT_AUTHOR_EMAIL", "test@example.com")
                    .env("GIT_COMMITTER_NAME", "test")
                    .env("GIT_COMMITTER_EMAIL", "test@example.com")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                String::from_utf8(output.stdout).unwrap().trim().to_string()
            };
            git(&["init", "-q"]);
            std::fs::write(
                repo.join(SOURCE_IDENTITY_FILE),
                record(
                    "2026-10-29T00:00:00Z",
                    None,
                    &sha('a'),
                    &sha('b'),
                    vec![ticket(
                        "t-1",
                        vec![pair(&sha('1'), &sha('2'), "replay")],
                        Some(&sha('2')),
                    )],
                ),
            )
            .unwrap();
            git(&["add", SOURCE_IDENTITY_FILE]);
            git(&["commit", "-qm", "identity-1"]);
            let head1 = git(&["rev-parse", "HEAD"]);
            let first = load_full(repo, &head1, None).expect("loads head1");
            assert_eq!(first.entries.len(), 1);

            std::fs::write(
                repo.join(SOURCE_IDENTITY_FILE),
                record(
                    "2026-10-29T01:00:00Z",
                    Some(&head1),
                    &sha('b'),
                    &sha('c'),
                    vec![ticket(
                        "t-2",
                        vec![pair(&sha('3'), &sha('4'), "replay")],
                        Some(&sha('4')),
                    )],
                ),
            )
            .unwrap();
            git(&["add", SOURCE_IDENTITY_FILE]);
            git(&["commit", "-qm", "identity-2"]);
            let head2 = git(&["rev-parse", "HEAD"]);
            let second = load_full(repo, &head2, None).expect("extends to head2");
            assert_eq!(second.entries.len(), 2);
            assert_eq!(&*second.head, head2);
            let common = common_dir(repo).unwrap();
            let cache = process_cache().lock().unwrap();
            assert_eq!(
                cache.keys().filter(|k| k.starts_with(&common)).count(),
                1,
                "process cache must replace old head in place instead of leaking per landing"
            );
            assert_eq!(&*cache.get(&common).unwrap().head, head2);
        }

        {
            let off = record(
                "2026-10-29T00:00:00Z",
                None,
                &sha('a'),
                &sha('b'),
                vec![ticket(
                    "t-off",
                    vec![pair(&sha('1'), &sha('d'), "replay")],
                    Some(&sha('d')),
                )],
            );
            let ok = record(
                "2026-10-29T01:00:00Z",
                Some(&sha('8')),
                &sha('b'),
                &sha('c'),
                vec![ticket(
                    "t-ok",
                    vec![pair(&sha('1'), &sha('2'), "replay")],
                    Some(&sha('2')),
                )],
            );
            let entries = vec![entry('8', &off), entry('9', &ok)];
            let authority = |entry: &Entry| {
                if &*entry.sha == sha('8') {
                    RecordAuthority::Excluded
                } else {
                    RecordAuthority::Included
                }
            };
            // the off-history record yields to the newer included rewrite.
            let identity =
                walk_original(&entries, &sha('1'), &authority, &|_| true).expect("resolves");
            assert_eq!(identity.landed, sha('2'));
            assert_eq!(identity.ticket, "t-ok");
            assert_eq!(identity.record, sha('9'));
            // an original mapped only off-history stays unknown.
            let only_off = record(
                "2026-10-29T00:00:00Z",
                None,
                &sha('a'),
                &sha('b'),
                vec![ticket(
                    "t-off",
                    vec![pair(&sha('3'), &sha('d'), "replay")],
                    Some(&sha('d')),
                )],
            );
            let entries = vec![entry('8', &only_off), entry('9', &ok)];
            assert!(walk_original(&entries, &sha('3'), &authority, &|_| true).is_none());
            assert!(collect_landed(&entries, &sha('d'), &authority, &|_| true).is_empty());
        }
    }
}
