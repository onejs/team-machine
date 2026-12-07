//! Full-history search over the compact agent history in the retention
//! destination. `tm machine artifacts index-history` builds one contentless FTS index
//! of every `<session>/logs/events.jsonl.gz` there and stores it beside them
//! as `_index/archive-search.sqlite.gz`; `tm search --archive` fetches it when
//! the stored copy changed, queries it locally, and reads only the matching
//! lines back from the compact objects.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::thread;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params_from_iter};
use serde::Deserialize;

use super::{
    Matcher, NetworkSearchResponse, SearchHit, effective_scope, finalize_hits, fts_candidate,
    rank_weight, render_network_response, snippet,
};
use crate::activity::Activity;
use crate::cli::SearchRequest;
use crate::events::Event;
use crate::relevance::Relevance;
use crate::timeutil;

const INDEX_OBJECT: &str = "_index/archive-search.sqlite.gz";
const SESSION_SUFFIX: &str = "/logs/events.jsonl.gz";
const MAX_INDEXED_TEXT_BYTES: usize = 8 * 1024;
const CANDIDATE_ROWS: usize = 20_000;
const FETCH_THREADS: usize = 8;
const COMMIT_EVERY: usize = 200;
const PROGRESS_EVERY: usize = 2000;
const MAX_ERROR_LINES: usize = 20;

struct Archive {
    rclone: String,
    remote: String,
}

impl Archive {
    fn load() -> Result<Self> {
        let config = crate::config::Config::load()?;
        let sync = config.artifacts.sync;
        if !sync.enabled {
            bail!("artifact sync is disabled, so there is no history destination");
        }
        let destination = sync
            .destinations
            .get(&sync.default_destination)
            .context("history destination is not configured")?;
        Ok(Self {
            rclone: sync.rclone,
            remote: destination.remote.trim_end_matches('/').to_string(),
        })
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        let output = Command::new(&self.rclone)
            .args(args)
            .output()
            .with_context(|| format!("run {} {}", self.rclone, args.join(" ")))?;
        if !output.status.success() {
            bail!(
                "{} {} exited with {}: {}",
                self.rclone,
                args.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(output.stdout)
    }

    /// size and modification time of the stored index, `None` before the first build.
    fn index_stamp(&self) -> Result<Option<String>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Listed {
            size: u64,
            mod_time: String,
        }
        let target = format!("{}/{INDEX_OBJECT}", self.remote);
        let stdout = self
            .run(&["lsjson", "--no-mimetype", &target])
            .or_else(|error| {
                // a missing object is an empty listing for rclone; a missing
                // directory is an error, which also means no index yet.
                if format!("{error:#}").contains("directory not found") {
                    Ok(b"[]".to_vec())
                } else {
                    Err(error)
                }
            })?;
        let listed: Vec<Listed> = serde_json::from_slice(&stdout)?;
        Ok(listed
            .first()
            .map(|object| format!("{} {}", object.size, object.mod_time)))
    }

    /// make the local index match the stored one; returns whether one exists.
    fn fetch_index(&self, local: &Path) -> Result<bool> {
        let Some(stamp) = self.index_stamp()? else {
            return Ok(false);
        };
        let stamp_path = stamp_path(local);
        if local.exists() && std::fs::read_to_string(&stamp_path).is_ok_and(|have| have == stamp) {
            return Ok(true);
        }
        let partial = local.with_extension("partial");
        let mut cat = Command::new(&self.rclone)
            .args(["cat", &format!("{}/{INDEX_OBJECT}", self.remote)])
            .stdout(Stdio::piped())
            .spawn()
            .context("fetch archive search index")?;
        let mut decoder = flate2::read::GzDecoder::new(cat.stdout.take().context("index pipe")?);
        let copied = std::io::copy(&mut decoder, &mut std::fs::File::create(&partial)?);
        let status = cat.wait()?;
        if !status.success() {
            bail!("rclone cat {INDEX_OBJECT} exited with {status}");
        }
        copied.context("unpack archive search index")?;
        std::fs::rename(&partial, local)?;
        std::fs::write(&stamp_path, stamp)?;
        Ok(true)
    }

    fn store_index(&self, local: &Path) -> Result<()> {
        let packed = local.with_extension("sqlite.gz");
        let mut encoder = flate2::write::GzEncoder::new(
            std::fs::File::create(&packed)?,
            flate2::Compression::best(),
        );
        std::io::copy(&mut std::fs::File::open(local)?, &mut encoder)?;
        encoder.finish()?;
        let target = format!("{}/{INDEX_OBJECT}", self.remote);
        let uploaded = self.run(&[
            "copyto",
            &packed.to_string_lossy(),
            &target,
            "--retries",
            "3",
        ]);
        let size = std::fs::metadata(&packed)?.len();
        std::fs::remove_file(&packed)?;
        uploaded?;
        println!("archive index stored: {size} bytes gzip at {target}");
        std::fs::write(
            stamp_path(local),
            self.index_stamp()?.context("stored index is not listed")?,
        )?;
        Ok(())
    }

    /// decoded compact lines of one session, numbered over non-empty lines.
    fn session_events(&self, key: &str) -> Result<Vec<Event>> {
        let mut cat = Command::new(&self.rclone)
            .args([
                "cat",
                &format!("{}/{key}{SESSION_SUFFIX}", self.remote),
                "--retries",
                "2",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("read compact history {key}"))?;
        let events = decode(cat.stdout.take().context("history pipe")?);
        let status = cat.wait()?;
        if !status.success() {
            bail!("rclone cat {key} exited with {status}");
        }
        events.with_context(|| format!("decode compact history {key}"))
    }
}

fn stamp_path(local: &Path) -> PathBuf {
    local.with_extension("stamp")
}

fn local_index() -> Result<PathBuf> {
    let directory = crate::paths::state_dir()?.join("cache");
    std::fs::create_dir_all(&directory)?;
    Ok(directory.join("archive-search.sqlite"))
}

fn decode(gz: impl std::io::Read) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    for line in BufReader::new(flate2::read::GzDecoder::new(gz)).lines() {
        let line = line?;
        if !line.is_empty() {
            events.push(serde_json::from_str(&line)?);
        }
    }
    Ok(events)
}

/// the searchable text of one event; a send is a duplicate of the harness's
/// user turn when `delivered` holds its message id.
fn searchable<'a>(
    event: &'a Event,
    delivered: &HashSet<&str>,
) -> Option<(&'static str, u64, &'a str)> {
    match event {
        Event::Activity {
            ts_ms,
            activity: Activity::UserMessage { text, .. },
            ..
        } => Some(("user_message", *ts_ms, text)),
        Event::Activity {
            ts_ms,
            activity: Activity::AssistantMessage { text, .. },
            ..
        } => Some(("assistant_message", *ts_ms, text)),
        Event::Send {
            ts_ms,
            text,
            message_id,
            ..
        } if message_id
            .as_deref()
            .is_none_or(|id| !delivered.contains(id)) =>
        {
            Some(("send", *ts_ms, text))
        }
        _ => None,
    }
}

fn delivered_ids(events: &[Event]) -> HashSet<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Activity {
                activity:
                    Activity::UserMessage {
                        message_id: Some(id),
                        ..
                    },
                ..
            } => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

struct IndexedSession {
    key: String,
    size: u64,
    harness: String,
    cwd: String,
    scope: String,
    started_ms: u64,
    /// (line, ts_ms, kind, text)
    documents: Vec<(usize, u64, &'static str, String)>,
}

fn index_session(archive: &Archive, key: &str, size: u64) -> Result<IndexedSession> {
    let events = archive.session_events(key)?;
    let delivered = delivered_ids(&events);
    let mut session = IndexedSession {
        key: key.to_string(),
        size,
        harness: String::new(),
        cwd: String::new(),
        scope: String::new(),
        started_ms: 0,
        documents: Vec::new(),
    };
    for (line, event) in events.iter().enumerate() {
        if let Event::SessionStart {
            ts_ms,
            cwd,
            scope,
            harness,
            ..
        } = event
            && session.harness.is_empty()
        {
            session.harness = harness.clone();
            session.cwd = cwd.clone();
            session.scope = scope.clone();
            session.started_ms = *ts_ms;
        }
        if let Some((kind, ts_ms, text)) = searchable(event, &delivered) {
            let mut end = text.len().min(MAX_INDEXED_TEXT_BYTES);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            session
                .documents
                .push((line, ts_ms, kind, text[..end].to_string()));
        }
    }
    Ok(session)
}

fn open_index(path: &Path) -> Result<Connection> {
    let connection = Connection::open(path)?;
    // the file is uploaded whole, so keep it a single file with no journal.
    connection.pragma_update(None, "journal_mode", "DELETE")?;
    connection.pragma_update(None, "synchronous", "OFF")?;
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS session (
             id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE, size INTEGER NOT NULL,
             harness TEXT NOT NULL, cwd TEXT NOT NULL, scope TEXT NOT NULL, started_ms INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS document (
             id INTEGER PRIMARY KEY, session INTEGER NOT NULL, line INTEGER NOT NULL,
             ts_ms INTEGER NOT NULL, kind TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS document_session ON document(session);
         CREATE VIRTUAL TABLE IF NOT EXISTS archive_fts USING fts5(text, content='', tokenize='unicode61');",
    )?;
    Ok(connection)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    path: String,
    size: u64,
}

/// `tm machine artifacts index-history`: add every stored compact session the index
/// has not seen, then store the index beside the history.
pub(crate) fn build(concurrency: usize, rebuild: bool, dry_run: bool) -> Result<i32> {
    let archive = Archive::load()?;
    let path = local_index()?;
    if rebuild {
        for stale in [&path, &stamp_path(&path)] {
            let _ = std::fs::remove_file(stale);
        }
    } else {
        archive.fetch_index(&path)?;
    }
    let mut connection = open_index(&path)?;

    let listing = archive.run(&[
        "lsjson",
        "-R",
        "--files-only",
        "--fast-list",
        "--no-mimetype",
        "--no-modtime",
        &archive.remote,
    ])?;
    let listed: Vec<Listed> = serde_json::from_slice(&listing).context("parse history listing")?;
    let indexed: HashSet<String> = connection
        .prepare("SELECT key FROM session")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let pending: VecDeque<(String, u64)> = listed
        .into_iter()
        .filter_map(|object| {
            let key = object.path.strip_suffix(SESSION_SUFFIX)?.to_string();
            (!indexed.contains(&key)).then_some((key, object.size))
        })
        .collect();
    let total = pending.len();
    println!(
        "archive index: {} session(s) indexed, {total} new in {}{}",
        indexed.len(),
        archive.remote,
        if dry_run { " [dry-run]" } else { "" }
    );
    if dry_run || total == 0 {
        return Ok(0);
    }

    let queue = Mutex::new(pending);
    let (sender, receiver) = mpsc::channel::<(String, Result<IndexedSession>)>();
    let mut errors = Vec::new();
    let (mut done, mut documents, mut failed) = (0usize, 0usize, 0usize);
    thread::scope(|threads| -> Result<()> {
        for _ in 0..concurrency.min(total) {
            let sender = sender.clone();
            threads.spawn(|| {
                let sender = sender;
                // pop in its own statement: a `while let` scrutinee would hold
                // the queue lock through the download and serialize every worker
                loop {
                    let Some((key, size)) = queue.lock().expect("index queue poisoned").pop_front()
                    else {
                        break;
                    };
                    let result = index_session(&archive, &key, size);
                    if sender.send((key, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        let mut transaction = connection.transaction()?;
        for (key, result) in receiver {
            done += 1;
            match result {
                Ok(session) => {
                    transaction.execute(
                        "INSERT INTO session (key, size, harness, cwd, scope, started_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        rusqlite::params![session.key, session.size, session.harness, session.cwd, session.scope, session.started_ms],
                    )?;
                    let session_id = transaction.last_insert_rowid();
                    for (line, ts_ms, kind, text) in &session.documents {
                        transaction.execute(
                            "INSERT INTO document (session, line, ts_ms, kind) VALUES (?1, ?2, ?3, ?4)",
                            rusqlite::params![session_id, line, ts_ms, kind],
                        )?;
                        transaction.execute(
                            "INSERT INTO archive_fts (rowid, text) VALUES (?1, ?2)",
                            rusqlite::params![transaction.last_insert_rowid(), text],
                        )?;
                    }
                    documents += session.documents.len();
                }
                Err(error) => {
                    failed += 1;
                    if errors.len() < MAX_ERROR_LINES {
                        errors.push(format!("{key}: {error:#}"));
                    }
                }
            }
            if done.is_multiple_of(COMMIT_EVERY) {
                transaction.commit()?;
                transaction = connection.transaction()?;
            }
            if done.is_multiple_of(PROGRESS_EVERY) {
                println!("archive index progress: {done}/{total}");
            }
        }
        transaction.commit()?;
        Ok(())
    })?;
    connection.execute_batch("VACUUM")?;
    drop(connection);
    println!(
        "archive index: indexed {} session(s), {documents} document(s), failed {failed}",
        done - failed
    );
    for error in &errors {
        println!("  - {error}");
    }
    archive.store_index(&path)?;
    Ok(i32::from(failed > 0))
}

struct Candidate {
    key: String,
    harness: String,
    cwd: String,
    scope: String,
    line: usize,
    ts_ms: u64,
    kind: String,
}

/// `tm search --archive`: query the archive index and read the matching
/// lines back from their compact objects.
pub(super) fn run(request: &SearchRequest) -> Result<i32> {
    let archive = Archive::load()?;
    let path = local_index()?;
    if !archive.fetch_index(&path)? {
        bail!("no archive search index is stored yet; run `tm machine artifacts index-history`");
    }
    let connection =
        Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let candidate = fts_candidate(&request.query)
        .context("archive search needs plain terms of two or more characters, or a re: pattern with literal words")?;
    let scope = effective_scope(request);
    let cutoff = request
        .since
        .as_deref()
        .map(|since| timeutil::parse_since_cutoff_ms(since, crate::session::now_ms()))
        .transpose()?;

    let mut sql = String::from(
        "SELECT s.key, s.harness, s.cwd, s.scope, d.line, d.ts_ms, d.kind
         FROM archive_fts JOIN document d ON d.id = archive_fts.rowid JOIN session s ON s.id = d.session
         WHERE archive_fts MATCH ?",
    );
    let mut values = vec![candidate];
    if let Some(scope) = &scope {
        sql.push_str(" AND s.scope = ?");
        values.push(scope.clone());
    }
    if let Some(cutoff) = cutoff {
        sql.push_str(&format!(" AND d.ts_ms >= {cutoff}"));
    }
    if !request.kinds.is_empty() {
        let marks = vec!["?"; request.kinds.len()].join(",");
        sql.push_str(&format!(" AND d.kind IN ({marks})"));
        values.extend(request.kinds.iter().cloned());
    }
    sql.push_str(&format!(" ORDER BY rank LIMIT {CANDIDATE_ROWS}"));
    let rows: Vec<Candidate> = connection
        .prepare(&sql)?
        .query_map(params_from_iter(values), |row| {
            Ok(Candidate {
                key: row.get(0)?,
                harness: row.get(1)?,
                cwd: row.get(2)?,
                scope: row.get(3)?,
                line: row.get(4)?,
                ts_ms: row.get(5)?,
                kind: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    // read back only what the final page can show: the per-session cap first,
    // then twice the limit to absorb candidates the matcher rejects.
    let mut per_session: HashMap<&str, usize> = HashMap::new();
    let wanted: Vec<&Candidate> = rows
        .iter()
        .filter(|row| {
            let count = per_session.entry(row.key.as_str()).or_insert(0);
            *count += 1;
            request.per_session == 0 || *count <= request.per_session
        })
        .take(request.limit * 2)
        .collect();
    let mut by_session: BTreeMap<&str, Vec<&Candidate>> = BTreeMap::new();
    for row in &wanted {
        by_session.entry(row.key.as_str()).or_default().push(row);
    }

    let matcher = Matcher::new(&request.query);
    let relevance = Relevance::new(&request.query);
    let queue = Mutex::new(by_session.into_iter().collect::<VecDeque<_>>());
    let hits = Mutex::new(Vec::new());
    let errors = Mutex::new(Vec::new());
    thread::scope(|threads| {
        for _ in 0..FETCH_THREADS {
            threads.spawn(|| {
                loop {
                    let Some((key, rows)) = queue.lock().expect("read queue poisoned").pop_front()
                    else {
                        break;
                    };
                    let events = match archive.session_events(key) {
                        Ok(events) => events,
                        Err(error) => {
                            errors
                                .lock()
                                .expect("errors poisoned")
                                .push(format!("{key}: {error:#}"));
                            continue;
                        }
                    };
                    let delivered = HashSet::new();
                    for row in rows {
                        let Some((kind, _, text)) = events
                            .get(row.line)
                            .and_then(|event| searchable(event, &delivered))
                        else {
                            continue;
                        };
                        if !matcher.is_match(text) {
                            continue;
                        }
                        let is_human = matches!(kind, "user_message" | "send");
                        let machine = key.split('/').next().unwrap_or_default();
                        hits.lock().expect("hits poisoned").push(SearchHit {
                            machine_id: machine.to_string(),
                            session_id: key.rsplit('/').next().unwrap_or(key).to_string(),
                            source: "archive".to_string(),
                            harness: row.harness.clone(),
                            scope: row.scope.clone(),
                            cwd: row.cwd.clone(),
                            title: None,
                            ts_ms: row.ts_ms,
                            ts: timeutil::format_timestamp_utc(row.ts_ms),
                            kind: row.kind.clone(),
                            seq: Some(row.line as u64),
                            text: snippet(text, &matcher),
                            score: relevance.score(text) + rank_weight(kind, is_human),
                            is_human,
                            origin: None,
                        });
                    }
                }
            });
        }
    });
    let mut hits = hits.into_inner().expect("hits poisoned");
    let dropped = finalize_hits(request, &mut hits);
    let errors = errors.into_inner().expect("errors poisoned");
    for error in &errors {
        eprintln!("[SEARCH:INCOMPLETE] archive {error}");
    }
    render_network_response(
        NetworkSearchResponse {
            complete: errors.is_empty() && rows.len() < CANDIDATE_ROWS,
            scope,
            all_scopes: request.all_scopes,
            queried_machines: vec!["archive".to_string()],
            errors: Vec::new(),
            corpus_issue_count: 0,
            corpus_issues: Vec::new(),
            expected_absent_pty_count: 0,
            pty_reaped_count: 0,
            quarantined_session_count: 0,
            quarantined_sessions: Vec::new(),
            capped: dropped > 0,
            dropped_at_limit: dropped,
            hits,
        },
        request.json,
    )
}
