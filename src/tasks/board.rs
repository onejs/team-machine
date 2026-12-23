use super::*;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write;
use std::sync::mpsc;

use crate::session::SessionRecord;
use notify::{RecursiveMode, Watcher};

fn reader_name(record: &SessionRecord) -> &str {
    record.slug.as_deref().unwrap_or(&record.id)
}

pub(crate) fn note_author(actor: &crate::authorization::Actor) -> Option<String> {
    (actor.kind == crate::authorization::ActorKind::AgentSession)
        .then(|| crate::session::load_record_readonly(&actor.id).ok())
        .flatten()
        .map(|record| reader_tag(reader_name(&record)))
}

fn reader_tag(reader: &str) -> String {
    crate::federation::sha256_hex(reader.as_bytes())
}

fn private_path(category: &str, key: impl Serialize) -> Result<PathBuf> {
    let dir = paths::state_dir()?.join("task-board").join(category);
    fs::create_dir_all(&dir)?;
    let hash = crate::federation::sha256_hex(&serde_json::to_vec(&key)?);
    Ok(dir.join(format!("{hash}.json")))
}

fn write_json(path: &Path, value: impl Serialize) -> Result<()> {
    paths::atomic_write_private(path, &serde_json::to_vec(&value)?)
}

#[derive(Deserialize, Serialize)]
enum InboxOverride {
    Lane(String),
    Off,
}

fn inbox_path(record: &SessionRecord) -> Result<PathBuf> {
    private_path("inbox", (&record.project_id, reader_name(record)))
}

pub(crate) fn inbox_task(record: &SessionRecord) -> Result<Option<String>> {
    Ok(match crate::paths::read_json_opt(&inbox_path(record)?)? {
        Some(InboxOverride::Lane(task)) => Some(task),
        Some(InboxOverride::Off) => None,
        None => crate::delivery::agent_inbox(record)?.and_then(|inbox| inbox.task),
    })
}

pub(crate) fn inherit_inbox_override(from: &SessionRecord, to: &SessionRecord) -> Result<()> {
    if from.project_id != to.project_id || reader_name(from) == reader_name(to) {
        return Ok(());
    }
    if let Some(value) = crate::paths::read_json_opt::<InboxOverride>(&inbox_path(from)?)? {
        let path = inbox_path(to)?;
        if crate::paths::read_json_opt::<InboxOverride>(&path)?.is_none() {
            write_json(&path, value)?;
        }
    }
    Ok(())
}

pub(crate) fn configure_inbox(lane: Option<String>, session: Option<String>) -> Result<i32> {
    let session = session
        .or_else(crate::authorization::current_session)
        .context("use --session outside a Team Machine session")?;
    let local = crate::session::resolve_local_id(&session)
        .is_ok_and(|id| crate::session::load_record(&id).is_ok());
    if lane.is_none() && !local {
        // the owner host holds the override and config; ask it through the daemon.
        let view: serde_json::Value =
            crate::commands::federated::DaemonClient::load_for_session(&session)?
                .get_json(&crate::commands::federated::session_path(&session, ""))?;
        let reader = view["slug"]
            .as_str()
            .or(view["id"].as_str())
            .unwrap_or(&session);
        match view["inbox_task"].as_str() {
            Some(task) => println!("{reader} records finish notices on {task}"),
            None => println!("{reader} receives finish notices as mail"),
        }
        return Ok(0);
    }
    let id = crate::succession::current(&crate::session::resolve_id(&session)?)?;
    crate::authorization::enforce_local(crate::authorization::Action::SessionControl, &id)?;
    let record = crate::session::load_record(&id)?;
    let path = inbox_path(&record)?;
    if let Some(lane) = lane {
        match lane.as_str() {
            "default" => match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
            "off" => write_json(&path, InboxOverride::Off)?,
            _ => {
                let (dir, id) = locate_for_read(crate::session::relaunch_cwd(&record), &lane)?;
                prime_cursor(&dir, &id, reader_name(&record))?;
                write_json(&path, InboxOverride::Lane(id))?;
            }
        }
    }
    match inbox_task(&record)? {
        Some(task) => println!("{} records finish notices on {task}", reader_name(&record)),
        None => println!("{} receives finish notices as mail", reader_name(&record)),
    }
    Ok(0)
}

pub(crate) fn is_blocker(body: &str, message_id: Option<&str>) -> bool {
    let marked = |message: &str| {
        message
            .trim_start()
            .get(.."blocker:".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("blocker:"))
    };
    marked(body)
        || (is_finish_notice(message_id)
            && body.split_once('\n').is_some_and(|(header, result)| {
                header.starts_with("[team-machine] ")
                    && (header.ends_with(" failed to start") || marked(result))
            }))
}

pub(crate) fn is_finish_notice(message_id: Option<&str>) -> bool {
    message_id.is_some_and(|id| id.starts_with("finish:") || id.starts_with("finish-withdrawn:"))
}

fn descendants(dir: &Path, lane: &str) -> Result<(Vec<TaskRecord>, BTreeSet<String>)> {
    let (mut result, terminal) = scan_subtree_indexed(dir, lane, false, true)?;
    dependency_statuses_with(&mut result, &terminal);
    Ok((result, terminal))
}

pub(crate) fn route_finish_notice(
    recipient: &SessionRecord,
    from: &str,
    from_slug: Option<&str>,
    body: &str,
    message_id: Option<&str>,
) -> Result<Option<String>> {
    if !is_finish_notice(message_id) || is_blocker(body, message_id) {
        return Ok(None);
    }
    let Some(lane) = inbox_task(recipient)? else {
        return Ok(None);
    };
    let cwd = crate::session::relaunch_cwd(recipient);
    let (dir, task) = locate_for_read(cwd, &lane)?;
    let sender = from.split('@').next().unwrap_or(from);
    let attribution = from_slug.unwrap_or(from);
    let body = crate::mailbox::strip_terminal_controls(body);
    let note = format!("From {attribution}\n\n{}", crate::redaction::redact(&body));
    let nonce = match message_id {
        Some(key) => crate::federation::sha256_hex(format!("{sender}\0{key}").as_bytes()),
        None => format!("{:032x}", rand::random::<u128>()),
    };
    let suffix = format!(":{nonce}:");
    anyhow::ensure!(
        materialize_lookup_task(&dir, &task)?,
        "task {task} disappeared"
    );
    mutate_record(&dir, &task, |record| {
        if record
            .extra
            .keys()
            .filter_map(|key| key.strip_prefix(TASK_NOTE_PREFIX))
            .chain(
                record
                    .field_marks
                    .keys()
                    .filter_map(|key| key.strip_prefix(TASK_NOTE_FLUSHED_PREFIX)),
            )
            .any(|id| id.contains(&suffix))
        {
            return Ok(false);
        }
        let key = format!(
            "{TASK_NOTE_PREFIX}{:020}{suffix}{}",
            now_ms(),
            notes::machine_tag()
        );
        record
            .extra
            .insert(key, serde_json::Value::String(note.clone()));
        Ok(true)
    })?;
    Ok(Some(task))
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Assigned,
    Blocked,
    Done,
    Needs,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Needs => "needs",
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct SeenTask {
    state: Option<(State, u64)>,
    notes: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    missing_notes: BTreeSet<String>,
}

type Cursor = BTreeMap<String, SeenTask>;

fn prime_cursor(dir: &Path, lane: &str, reader: &str) -> Result<()> {
    let path = private_path("readers", (lane, reader))?;
    let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    if !path.try_exists()? {
        let mut seen = observe(dir, lane, reader, &Cursor::new(), None)?.0;
        for task in seen.values_mut() {
            task.state = task.state.filter(|(state, _)| *state == State::Done);
            task.missing_notes.clear();
        }
        write_json(&path, seen)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct BoardChange {
    task: String,
    #[serde(skip)]
    urgent: bool,
    title: String,
    state: Option<State>,
    detail: Option<String>,
    notes: Vec<BoardNote>,
    #[serde(skip_serializing_if = "Option::is_none")]
    missing_notes: Option<notes::MissingTaskNotes>,
}

#[derive(Serialize)]
struct BoardNote {
    text: String,
    mentioned: bool,
}

struct BoardClaim {
    task: String,
    session: String,
}

fn note_ids(task: &TaskRecord) -> BTreeSet<String> {
    task.extra
        .keys()
        .filter_map(|key| key.strip_prefix(TASK_NOTE_PREFIX))
        .chain(
            task.field_marks
                .keys()
                .filter_map(|key| key.strip_prefix(TASK_NOTE_FLUSHED_PREFIX)),
        )
        .map(str::to_string)
        .collect()
}

fn dependency_blocked_mark(task: &TaskRecord, terminal: &BTreeSet<String>) -> Option<u64> {
    (task.status == TaskStatus::Blocked)
        .then(|| {
            task.blockers()
                .into_iter()
                .filter(|id| !terminal.contains(id))
                .map(|id| mark_of(task, &format!("blocker_added:{id}")))
                .max()
        })
        .flatten()
}

fn notable_state(
    task: &TaskRecord,
    dependency_blocked: Option<u64>,
    reader: &str,
    session: Option<&str>,
) -> Option<(State, u64)> {
    match task.status {
        TaskStatus::Done => return Some((State::Done, mark_of(task, MARK_STATUS))),
        TaskStatus::Canceled => return None,
        _ => {}
    }
    if let Some(report) = &task.owner_status {
        let state = match report.state {
            OwnerState::Blocked => Some(State::Blocked),
            OwnerState::Needs => Some(State::Needs),
            OwnerState::Landed => None,
        };
        if let Some(state) = state {
            if let Some(blocked_at) = dependency_blocked
                && (state == State::Blocked || blocked_at > report.updated_at)
            {
                return Some((State::Blocked, report.updated_at.max(blocked_at)));
            }
            return Some((state, report.updated_at));
        }
    }
    match task.status {
        TaskStatus::Blocked => Some((
            State::Blocked,
            dependency_blocked.unwrap_or_else(|| mark_of(task, MARK_STATUS)),
        )),
        TaskStatus::Open if task.claimed_by.is_none() => task
            .assignees
            .iter()
            .filter(|id| *id == reader || Some(id.as_str()) == session)
            .map(|id| mark_of(task, &format!("{MARK_ASSIGNED}{id}")))
            .max()
            .map(|at| (State::Assigned, at.max(mark_of(task, MARK_STATUS)))),
        _ => None,
    }
}

fn mentions(text: &str, reader: &str) -> bool {
    text.split('@').skip(1).any(|part| {
        part.strip_prefix(reader).is_some_and(|rest| {
            !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        })
    })
}

fn snapshot(dir: &Path, lane: &str) -> Result<(Vec<TaskRecord>, BTreeSet<String>)> {
    let (mut tasks, mut terminal) = descendants(dir, lane)?;
    let lane_task = load_record_for_read(dir, lane)?;
    if lane_task.status.is_terminal() {
        terminal.insert(lane_task.id.clone());
    }
    tasks.push(lane_task);
    Ok((tasks, terminal))
}

fn observe(
    dir: &Path,
    lane: &str,
    reader: &str,
    seen: &Cursor,
    ignore_author: Option<&str>,
) -> Result<(Cursor, Vec<BoardChange>, Vec<BoardClaim>)> {
    let mut next = Cursor::new();
    let mut changes = Vec::new();
    let mut claims = Vec::new();
    let session = std::env::var("TM_WAIT_SESSION")
        .ok()
        .or_else(crate::authorization::current_session);
    let (mut records, terminal) = snapshot(dir, lane)?;
    records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    let from_reader =
        |id: &str| ignore_author.is_some_and(|author| id.split(':').nth(3) == Some(author));
    let observations: Vec<_> = records
        .into_iter()
        .map(|task| {
            let previous = seen.get(&task.id);
            let dependency_blocked = dependency_blocked_mark(&task, &terminal);
            let state = notable_state(&task, dependency_blocked, reader, session.as_deref());
            let state_change = state.filter(|(kind, at)| {
                previous
                    .and_then(|p| p.state)
                    .is_none_or(|(prev_kind, prev_at)| *kind != prev_kind || *at > prev_at)
            });
            let mut ids = note_ids(&task);
            ids.retain(|id| !from_reader(id));
            let needs_log = ids
                .iter()
                .any(|id| previous.is_none_or(|entry| !entry.notes.contains(id)))
                || previous.is_some_and(|entry| !entry.missing_notes.is_empty())
                || (state_change.is_some() && !ids.is_empty());
            (
                task,
                state,
                state_change,
                dependency_blocked,
                ids,
                needs_log,
            )
        })
        .collect();
    let mut logs = notes::read_many(
        dir,
        observations
            .iter()
            .filter_map(|(task, _, _, _, _, needs_log)| needs_log.then_some(task)),
    )?;
    for (task, state, state_change, dependency_blocked, mut ids, _) in observations {
        let previous = seen.get(&task.id);
        let unread = |id: &String| previous.is_none_or(|entry| !entry.notes.contains(id));
        let mut missing_ids = BTreeSet::new();
        let (notes, missing_notes) = if let Some(log) = logs.remove(&task.id) {
            if log.missing.is_some() {
                missing_ids.extend(
                    ids.iter()
                        .filter(|id| !log.entries.contains_key(*id))
                        .cloned(),
                );
                ids.retain(|id| !missing_ids.contains(id) || !unread(id));
            }
            let notes: Vec<_> = log
                .entries
                .into_iter()
                // the row names only its newest flushed notes; an older one the log holds is history.
                .filter(|(id, _)| ids.contains(id) && unread(id))
                .map(|(_, text)| BoardNote {
                    mentioned: mentions(&text, reader),
                    text,
                })
                .collect();
            (notes, log.missing)
        } else {
            (Vec::new(), None)
        };
        if state_change.is_some() || !notes.is_empty() || missing_notes.is_some() {
            let detail = state_change.and_then(|(state, _)| {
                task.owner_status.as_ref().and_then(|report| {
                    matches!(
                        (state, report.state),
                        (State::Blocked, OwnerState::Blocked) | (State::Needs, OwnerState::Needs)
                    )
                    .then(|| report.text.clone())
                })
            });
            let urgent = state_change.is_some_and(|(state, _)| {
                state == State::Blocked
                    && (dependency_blocked.is_none()
                        || task.owner_status.as_ref().is_some_and(|report| {
                            report.state == OwnerState::Blocked
                                && previous.and_then(|entry| entry.state).is_none_or(
                                    |(kind, at)| kind != State::Blocked || report.updated_at > at,
                                )
                        }))
            }) || notes.iter().any(|note| is_blocker(&note.text, None));
            changes.push(BoardChange {
                task: task.id.clone(),
                urgent,
                title: task.title,
                state: state_change.map(|(state, _)| state),
                detail,
                notes,
                missing_notes,
            });
        }
        if let Some(session) = task.claimed_by
            && !task.status.is_terminal()
        {
            claims.push(BoardClaim {
                task: task.id.clone(),
                session,
            });
        }
        next.insert(
            task.id,
            SeenTask {
                state,
                notes: ids,
                missing_notes: missing_ids,
            },
        );
    }
    // the digest is size-capped, so what asks the reader to act leads it.
    changes.sort_by_key(|change| !change.asks_reader());
    Ok((next, changes, claims))
}

impl BoardChange {
    fn has_update(&self) -> bool {
        self.state.is_some() || !self.notes.is_empty()
    }

    fn asks_reader(&self) -> bool {
        matches!(
            self.state,
            Some(State::Assigned | State::Blocked | State::Needs)
        ) || self.notes.iter().any(|note| {
            note.mentioned
                || note.text.lines().any(|line| {
                    line.trim_start()
                        .get(.."blocker:".len())
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("blocker:"))
                })
        })
    }
}

pub(crate) fn reader(session: Option<&str>) -> Result<String> {
    let Some(session) = session
        .map(str::to_string)
        .or_else(crate::authorization::current_session)
    else {
        return Ok("local".into());
    };
    let record = crate::session::load_record(&crate::session::resolve_id(&session)?)?;
    Ok(reader_name(&record).to_string())
}

#[derive(Deserialize)]
struct BoardSession {
    id: String,
    slug: Option<String>,
    parent_id: Option<String>,
    state: crate::state::State,
    kind: crate::session::SessionKind,
    roster_hidden: Option<bool>,
    last_state_change_ms: u64,
    live: bool,
    liveness: Option<crate::fleet::Liveness>,
}

fn idle_workers(
    lane: &str,
    root: Option<&str>,
    claims: &[BoardClaim],
    pending: Option<crate::commands::tasks::PendingFleetSnapshot>,
) -> String {
    let root = claims
        .iter()
        .find(|claim| claim.task == lane)
        .map(|claim| claim.session.as_str())
        .or(root);
    let Some(root) = root else {
        return String::new();
    };
    let Some(idle_after_ms) = crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|snapshot| snapshot.engine.as_ref()?.value.tasks.idle_worker_ms)
    else {
        return String::new();
    };
    let snapshot = pending
        .unwrap_or_else(|| {
            crate::commands::tasks::start_fleet_sessions_within(Duration::from_secs(3))
        })
        .recv();
    idle_workers_with_snapshot(root, claims, snapshot, idle_after_ms)
}

fn idle_workers_with_snapshot(
    root: &str,
    claims: &[BoardClaim],
    snapshot: Option<serde_json::Value>,
    idle_after_ms: u64,
) -> String {
    let Some(snapshot) = snapshot else {
        return String::new();
    };
    let Some(rows) = snapshot["sessions"].as_array() else {
        return String::new();
    };
    let candidates = idle_worker_candidates(
        root,
        rows.iter()
            .filter_map(|row| BoardSession::deserialize(row).ok()),
        now_ms(),
        idle_after_ms,
    );
    render_idle_workers(confirm_idle_workers(candidates), claims, idle_after_ms)
}

fn idle_worker_candidates(
    root: &str,
    rows: impl IntoIterator<Item = BoardSession>,
    now: u64,
    idle_after_ms: u64,
) -> Vec<(BoardSession, u64)> {
    let mut rows: HashMap<_, _> = rows.into_iter().map(|row| (row.id.clone(), row)).collect();
    let edges: Vec<_> = rows
        .values()
        .map(|row| (row.id.as_str(), row.parent_id.as_deref()))
        .collect();
    crate::session::descendant_depths(root, &edges)
        .into_iter()
        .filter_map(|(id, _)| {
            let row = rows.remove(&id)?;
            let age = now.saturating_sub(row.last_state_change_ms);
            let live = match row.liveness.as_ref() {
                Some(liveness) => {
                    crate::commands::list::cloud_session_live(
                        Some(row.live),
                        Some(liveness),
                        row.state,
                    ) == Some(true)
                }
                None => row.live,
            };
            (live
                && row.state == crate::state::State::Idle
                && row.kind == crate::session::SessionKind::Worker
                && row.roster_hidden != Some(true)
                && row.last_state_change_ms > 0
                && age >= idle_after_ms)
                .then_some((row, age))
        })
        .collect()
}

fn confirm_idle_workers(candidates: Vec<(BoardSession, u64)>) -> Vec<(BoardSession, u64)> {
    if candidates.is_empty() {
        return candidates;
    }
    let budget = Duration::from_secs(3);
    let deadline = Instant::now() + budget;
    let Ok(client) =
        crate::commands::federated::DaemonClient::load_fleet_with_timeout(Some(budget))
    else {
        return Vec::new();
    };
    std::thread::scope(|scope| {
        let client = &client;
        let probes: Vec<_> = candidates
            .into_iter()
            .map(|candidate| {
                scope.spawn(move || {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    (!remaining.is_zero()
                        && crate::commands::wait::fleet_confirms_no_wait(
                            client,
                            &candidate.0.id,
                            remaining,
                        ))
                    .then_some(candidate)
                })
            })
            .collect();
        probes
            .into_iter()
            .filter_map(|probe| probe.join().ok().flatten())
            .collect()
    })
}

fn render_idle_workers(
    mut idle: Vec<(BoardSession, u64)>,
    claims: &[BoardClaim],
    idle_after_ms: u64,
) -> String {
    if idle.is_empty() {
        return String::new();
    }
    idle.sort_unstable_by(|(a, age_a), (b, age_b)| age_b.cmp(age_a).then_with(|| a.id.cmp(&b.id)));
    let mut output = format!("idle >= {}:\n", crate::commands::format_age(idle_after_ms));
    for (row, age) in idle {
        let slug = row.slug.as_deref().unwrap_or(&row.id);
        let duration = crate::commands::wait::format_duration_ms(age);
        let tasks = claims
            .iter()
            .filter(|claim| claim.session == row.id)
            .map(|claim| claim.task.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let tasks = if tasks.is_empty() {
            "unclaimed"
        } else {
            &tasks
        };
        let _ = writeln!(output, "  {slug} ({})  {duration}  {tasks}", row.id);
    }
    output
}

const BOARD_BYTES: usize = 4 * 1024;
const BOARD_NOTES_PER_TASK: usize = 3;
const BOARD_LINE_BYTES: usize = 160;

fn preview(text: &str) -> (String, bool) {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        if line.len() + word.len() > BOARD_LINE_BYTES {
            let end = BOARD_LINE_BYTES - '…'.len_utf8();
            line.truncate(line.floor_char_boundary(end.min(line.len())));
            line.push_str(&word[..word.floor_char_boundary(end - line.len())]);
            line.push('…');
            return (line, true);
        }
        line.push_str(word);
    }
    (line, false)
}

fn render(changes: &[BoardChange], reader: &str, full: bool) -> String {
    let mut output = String::new();
    if changes.iter().any(|change| change.missing_notes.is_some()) {
        output.push_str("Incomplete board.\n");
    }
    let total_notes = changes.iter().map(|row| row.notes.len()).sum::<usize>();
    let footer = |tasks, notes, shortened| {
        format!(
            "{tasks} task(s) and {notes} note(s) omitted, {shortened} note(s) shortened. Use --full --peek for unread changes or tm task show <id> --all for task history.\n"
        )
    };
    let limit = BOARD_BYTES - footer(changes.len(), total_notes, total_notes).len();
    let mut shown_tasks = 0;
    let mut shown_notes = 0;
    let mut shortened_notes = 0;
    for change in changes {
        let mut row = format!("{} ", change.task);
        if full {
            row.push_str(&change.title);
        } else {
            row.push_str(&preview(&change.title).0);
        }
        if let Some(state) = change.state {
            let _ = write!(row, " [{}]", state.label());
        }
        if let Some(detail) = &change.detail {
            row.push(' ');
            if full {
                row.push_str(detail);
            } else {
                row.push_str(&preview(detail).0);
            }
        }
        row.push('\n');
        if let Some(missing) = &change.missing_notes {
            let missing = missing.to_string();
            if full {
                let _ = writeln!(row, "  {missing}.");
            } else {
                let _ = writeln!(row, "  {}.", preview(&missing).0);
            }
        }
        let first_note = if full {
            0
        } else {
            change.notes.len().saturating_sub(BOARD_NOTES_PER_TASK)
        };
        let notes = &change.notes[first_note..];
        let mut shortened = 0;
        for note in notes {
            if full {
                if note.mentioned {
                    let _ = writeln!(row, "  Mentions @{reader}");
                }
                let _ = writeln!(row, "  {}", note.text.replace('\n', "\n  "));
            } else {
                let (line, clipped) = preview(&note.text);
                let mention = if note.mentioned { "[mention] " } else { "" };
                let _ = writeln!(row, "  {mention}{line}");
                shortened += usize::from(clipped);
            }
        }
        if !full && output.len() + row.len() > limit {
            break;
        }
        output.push_str(&row);
        shown_tasks += 1;
        shown_notes += notes.len();
        shortened_notes += shortened;
    }
    if shown_tasks != changes.len() || shown_notes != total_notes || shortened_notes != 0 {
        output.push_str(&footer(
            changes.len() - shown_tasks,
            total_notes - shown_notes,
            shortened_notes,
        ));
    }
    output
}

pub(crate) fn show(lane: &str, json: bool, peek: bool, full: bool) -> Result<i32> {
    paths::validate_task_id(lane)?;
    let pending_snapshot = (!json)
        .then(|| crate::commands::tasks::start_fleet_sessions_within(Duration::from_secs(3)));
    let (dir, lane) = locate_for_read(&std::env::current_dir()?, lane)?;
    let reader = reader(None)?;
    let path = private_path("readers", (&lane, &reader))?;
    let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    let seen = crate::paths::read_json_opt::<Cursor>(&path)?.unwrap_or_default();
    let (next, changes, claims) = observe(&dir, &lane, &reader, &seen, None)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&changes)?);
    } else if changes.is_empty() {
        println!("No new changes on {lane}.");
    } else {
        std::io::stdout().write_all(render(&changes, &reader, full).as_bytes())?;
    }
    if !peek {
        std::io::stdout().flush()?;
        write_json(&path, next)?;
    }
    drop(_lock);
    if !json {
        let root = crate::authorization::current_session();
        print!(
            "{}",
            idle_workers(&lane, root.as_deref(), &claims, pending_snapshot)
        );
    }
    if let Some(freshness) = sync_freshness_note(&dir) {
        eprintln!("{freshness}");
    }
    Ok(0)
}

fn modified_time(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
}

fn load_watch_cursor(
    readers_path: &Path,
    reported_path: &Path,
    initial: Option<&Cursor>,
) -> Result<Cursor> {
    let current = crate::paths::read_json_opt::<Cursor>(readers_path)?;
    let mut seen = crate::paths::read_json_opt::<Cursor>(reported_path)?.unwrap_or_default();
    let state_source = match (modified_time(readers_path), modified_time(reported_path)) {
        (Some(read_at), Some(reported_at)) if read_at > reported_at => std::cmp::Ordering::Greater,
        (Some(read_at), Some(reported_at)) if reported_at > read_at => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        _ => std::cmp::Ordering::Equal,
    };
    if let Some(current) = current.as_ref().or(initial) {
        for (id, read) in current {
            let entry = seen.entry(id.clone()).or_default();
            entry.state = match state_source {
                std::cmp::Ordering::Greater => read.state,
                std::cmp::Ordering::Less => entry.state,
                std::cmp::Ordering::Equal => entry
                    .state
                    .into_iter()
                    .chain(read.state)
                    .max_by_key(|(_, at)| *at),
            };
            entry.notes.extend(read.notes.iter().cloned());
            entry
                .missing_notes
                .extend(read.missing_notes.iter().cloned());
        }
    }
    Ok(seen)
}

pub(crate) fn watch(lane: &str, reader: &str, done: usize, digest_ms: u64) -> Result<i32> {
    anyhow::ensure!(digest_ms > 0, "board digest interval must be positive");
    let (dir, lane) = locate_for_read(&std::env::current_dir()?, lane)?;
    let deadline = std::env::var("TM_WAIT_DEADLINE_MS")
        .context("board watcher must run under tm wait")?
        .parse::<u64>()?;
    // the deadline is independent of board reads, which can stall on a loaded host.
    // hold `finish` so expiry cannot race digest publication.
    let finish = Arc::new(Mutex::new(()));
    let expiry = Arc::clone(&finish);
    let expired_lane = lane.clone();
    std::thread::Builder::new()
        .name("board-deadline".into())
        .spawn(move || {
            loop {
                let remaining = deadline.saturating_sub(now_ms()).saturating_sub(1_000);
                if remaining == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(remaining));
            }
            let _finish = expiry.lock();
            println!("no new board changes on {expired_lane} before the deadline");
            std::process::exit(124);
        })?;
    let path = private_path("readers", (&lane, reader))?;
    let reported_path = private_path("reported", (&lane, reader))?;
    let author = reader_tag(reader);
    let root = std::env::var("TM_WAIT_SESSION").ok().or_else(|| {
        (reader != "local")
            .then(|| crate::session::resolve_local_id(reader).ok())
            .flatten()
    });
    let (events, changes_ready) = mpsc::sync_channel(1);
    let cursor_path = path.clone();
    // the task dir holds every task of the project and takes fleet-wide writes
    // many times a minute, and a pass costs seconds, so only this lane's own
    // files wake one; a task new to the lane shows at the next digest.
    let lane_tasks = Arc::new(std::sync::RwLock::new(BTreeSet::<String>::new()));
    let watched = Arc::clone(&lane_tasks);
    let mut watcher =
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
            Ok(event)
                if !matches!(event.kind, notify::EventKind::Access(_))
                    && event.paths.iter().any(|path| {
                        *path == cursor_path
                            || path.extension().is_some_and(|ext| ext == "md")
                                && path.file_stem().and_then(|stem| stem.to_str()).is_some_and(
                                    |stem| watched.read().is_ok_and(|ids| ids.contains(stem)),
                                )
                    }) =>
            {
                let _ = events.try_send(());
            }
            Err(error) => tracing::warn!("task board watch: {error}"),
            _ => {}
        })?;
    watcher.watch(&dir, RecursiveMode::NonRecursive)?;
    watcher.watch(
        path.parent().context("reader state directory")?,
        RecursiveMode::NonRecursive,
    )?;
    let initial = match (
        crate::paths::read_json_opt::<Cursor>(&path)?,
        crate::paths::read_json_opt::<Cursor>(&reported_path)?,
    ) {
        (None, None) => Some(observe(&dir, &lane, reader, &Cursor::new(), Some(&author))?.0),
        _ => None,
    };
    let digest = Duration::from_millis(digest_ms);
    let mut next_digest = Instant::now()
        .checked_add(digest)
        .context("board digest interval is too large")?;
    loop {
        let now = Instant::now();
        let due = now >= next_digest;
        if due {
            next_digest = now + digest;
        }
        {
            let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
            let seen = load_watch_cursor(&path, &reported_path, initial.as_ref())?;
            let (observed, mut changes, claims) =
                observe(&dir, &lane, reader, &seen, Some(&author))?;
            if let Ok(mut ids) = lane_tasks.write() {
                *ids = observed.keys().cloned().collect();
            }
            let wake = board_wake_due(&changes, due, done);
            let idle = if due || wake {
                idle_workers(&lane, root.as_deref(), &claims, None)
            } else {
                String::new()
            };
            if wake || !idle.is_empty() {
                let _finish = finish.lock();
                write_json(&reported_path, observed)?;
                changes.retain(BoardChange::has_update);
                print!("{}", render(&changes, reader, false));
                print!("{idle}");
                return Ok(0);
            }
        }
        match changes_ready.recv_timeout(next_digest.saturating_duration_since(Instant::now())) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("task board watcher closed"),
        }
    }
}

fn board_wake_due(changes: &[BoardChange], digest_due: bool, done: usize) -> bool {
    (digest_due && changes.iter().any(BoardChange::has_update))
        || changes.iter().any(|row| row.urgent)
        || (done > 0
            && changes
                .iter()
                .filter(|row| row.state == Some(State::Done))
                .count()
                >= done)
}

#[cfg(test)]
mod tests {
    const TEST_IDLE_WORKER_MS: u64 = 3_000_000;
    use super::*;

    #[test]
    fn task_board_wakes_only_for_the_current_readiness_and_owner() {
        {
            let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
            let dir = tempfile::tempdir().unwrap();
            let mut lane: TaskRecord =
                serde_json::from_value(serde_json::json!({"id": "t-lane", "title": "lane"}))
                    .unwrap();
            let note_id = "00000000000000000201:1:fixture";
            let text = "build checked on both platforms";
            let pending = format!("{TASK_NOTE_PREFIX}{note_id}");
            lane.extra.insert(pending.clone(), text.into());
            write_record(dir.path(), &lane).unwrap();
            let (_, reported, _) =
                observe(dir.path(), &lane.id, "lead", &Cursor::new(), None).unwrap();
            assert!(board_wake_due(&reported, true, 0));

            lane.extra.remove(&pending);
            lane.field_marks
                .insert(format!("{TASK_NOTE_FLUSHED_PREFIX}{note_id}"), 201);
            write_record(dir.path(), &lane).unwrap();

            let (seen, changes, _) =
                observe(dir.path(), &lane.id, "lead", &Cursor::new(), None).unwrap();
            assert_eq!(changes[0].missing_notes.as_ref().unwrap().count, 1);
            assert!(!board_wake_due(&changes, true, 0));
            assert!(!seen[&lane.id].notes.contains(note_id));
            assert!(render(&reported, "lead", false).contains(text));

            let archive = dir.path().join("task-logs");
            fs::create_dir_all(&archive).unwrap();
            write_json(
                &archive.join("t-lane.json"),
                BTreeMap::from([(note_id, text)]),
            )
            .unwrap();

            let (seen, changes, _) = observe(dir.path(), &lane.id, "lead", &seen, None).unwrap();
            assert_eq!(changes[0].notes[0].text, text);
            assert!(board_wake_due(&changes, true, 0));
            assert!(seen[&lane.id].notes.contains(note_id));

            write_json(
                &archive.join("t-lane.json"),
                BTreeMap::from([
                    (note_id, text),
                    ("00000000000000000100:0:fixture", "blocker: old"),
                ]),
            )
            .unwrap();
            lane.extra.insert(
                format!("{TASK_NOTE_PREFIX}00000000000000000300:2:fixture"),
                "next".into(),
            );
            write_record(dir.path(), &lane).unwrap();

            let (_, changes, _) = observe(dir.path(), &lane.id, "lead", &seen, None).unwrap();
            assert_eq!(changes[0].notes.len(), 1);
            assert_eq!(changes[0].notes[0].text, "next");
        }

        {
            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            let record: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "s1", "slug": "worker", "parent_id": "s2", "pid": 1, "command": [],
                "cwd": home.path(), "scope": "project", "started_at_ms": 1,
                "socket_path": "unused.sock", "pty_log_path": "unused.pty",
                "events_path": "unused.events", "summary_path": "unused.md",
            }))
            .unwrap();
            write_json(
                &inbox_path(&record).unwrap(),
                InboxOverride::Lane("t-lane".into()),
            )
            .unwrap();

            assert_eq!(inbox_task(&record).unwrap().as_deref(), Some("t-lane"));
            assert_eq!(crate::commands::spawn::recorded_lane_task(&record), None);
        }

        {
            use crate::session::SessionKind;
            use crate::state::State;

            let now = TEST_IDLE_WORKER_MS + 10_000;
            let row = |id: &str, parent: &str, idle_ms, state, live| BoardSession {
                id: id.to_owned(),
                slug: Some(format!("worker-{id}")),
                parent_id: Some(parent.to_owned()),
                state,
                kind: SessionKind::Worker,
                roster_hidden: None,
                last_state_change_ms: now - idle_ms,
                live,
                liveness: None,
            };
            let mut stale = row("stale", "lead", TEST_IDLE_WORKER_MS, State::Idle, true);
            stale.liveness = Some(crate::fleet::Liveness {
                source: crate::fleet::LivenessSource::CloudLease,
                state: crate::fleet::LivenessState::Stale,
                ..crate::fleet::Liveness::local(true, now)
            });
            let rows = [
                row("working", "lead", TEST_IDLE_WORKER_MS, State::Running, true),
                row("nested", "working", TEST_IDLE_WORKER_MS, State::Idle, true),
                row("recent", "lead", TEST_IDLE_WORKER_MS - 1, State::Idle, true),
                row("dead", "lead", TEST_IDLE_WORKER_MS, State::Idle, false),
                row("outside", "other", TEST_IDLE_WORKER_MS, State::Idle, true),
                stale,
            ];
            let claims = [BoardClaim {
                task: "t-current".to_owned(),
                session: "nested".to_owned(),
            }];
            let idle = idle_worker_candidates("lead", rows, now, TEST_IDLE_WORKER_MS);
            assert_eq!(
                render_idle_workers(idle, &claims, TEST_IDLE_WORKER_MS),
                "idle >= 50m:\n  worker-nested (nested)  50m00s  t-current\n"
            );
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
            let dir = tempfile::tempdir().unwrap();
            let make = |id: &str, parent: Option<&str>| {
                let mut record: TaskRecord =
                    serde_json::from_value(serde_json::json!({"id": id, "title": id})).unwrap();
                record.parent_id = parent.map(str::to_string);
                write_record(dir.path(), &record).unwrap();
                record
            };
            let lane = make("t-lane", None);
            let blocker_a = make("t-blocker-a", Some(&lane.id));
            let blocker_b = make("t-blocker-b", Some(&lane.id));
            let mut child = make("t-child", Some(&lane.id));
            child.assignees.push("worker".into());
            child.status = TaskStatus::InProgress;
            child.field_marks.insert(MARK_STATUS.into(), 100);
            child
                .field_marks
                .insert(format!("blocker_added:{}", blocker_a.id), 200);
            write_record(dir.path(), &child).unwrap();

            let (seen, changes, _) =
                observe(dir.path(), &lane.id, "lead", &Cursor::new(), None).unwrap();
            let blocked_row = changes.iter().find(|row| row.task == child.id).unwrap();
            assert_eq!(blocked_row.state, Some(State::Blocked));
            assert!(!board_wake_due(&changes, false, 0));
            assert!(board_wake_due(&changes, true, 0));
            assert_eq!(seen[&child.id].state, Some((State::Blocked, 200)));

            let mut urgent = child.clone();
            urgent.extra.insert(
                format!("{TASK_NOTE_PREFIX}00000000000000000201:1:fixture"),
                serde_json::Value::String("Blocker: needs a decision".into()),
            );
            write_record(dir.path(), &urgent).unwrap();
            let (_, changes, _) = observe(dir.path(), &lane.id, "lead", &seen, None).unwrap();
            assert!(board_wake_due(&changes, false, 0));
            write_record(dir.path(), &child).unwrap();

            // Releasing a claim bumps MARK_STATUS (status reverts InProgress -> Open) while
            // dependency_statuses still resolves the task as Blocked on the same blocker.
            let mut released = load_record_for_read(dir.path(), &child.id).unwrap();
            released.status = TaskStatus::Open;
            released.field_marks.insert(MARK_STATUS.into(), 300);
            write_record(dir.path(), &released).unwrap();

            let (after_release, changes, _) =
                observe(dir.path(), &lane.id, "lead", &seen, None).unwrap();
            assert!(
                !changes
                    .iter()
                    .any(|row| row.task == child.id && row.state.is_some()),
                "releasing a claim on an already-blocked task must not re-wake: {:?}",
                changes
                    .iter()
                    .map(|c| (&c.task, c.state))
                    .collect::<Vec<_>>()
            );
            assert_eq!(after_release[&child.id].state, Some((State::Blocked, 200)));

            // Pre-fix persisted cursor holding a newer MARK_STATUS timestamp also suppresses re-wake.
            let mut legacy_seen = seen.clone();
            legacy_seen.get_mut(&child.id).unwrap().state = Some((State::Blocked, 300));
            let (_, changes, _) =
                observe(dir.path(), &lane.id, "lead", &legacy_seen, None).unwrap();
            assert!(
                !changes
                    .iter()
                    .any(|row| row.task == child.id && row.state.is_some())
            );

            // A new dependency edge appears in the digest with its own timestamp.
            let mut with_second = load_record_for_read(dir.path(), &child.id).unwrap();
            with_second
                .field_marks
                .insert(format!("blocker_added:{}", blocker_b.id), 400);
            write_record(dir.path(), &with_second).unwrap();
            let (seen_second, changes, _) =
                observe(dir.path(), &lane.id, "lead", &after_release, None).unwrap();
            let second_row = changes.iter().find(|row| row.task == child.id).unwrap();
            assert_eq!(second_row.state, Some(State::Blocked));
            assert!(!board_wake_due(&changes, false, 0));
            assert_eq!(seen_second[&child.id].state, Some((State::Blocked, 400)));

            // Resolving one of two blockers while the first stays open does not re-wake.
            let mut done_b = load_record_for_read(dir.path(), &blocker_b.id).unwrap();
            done_b.status = TaskStatus::Done;
            done_b.field_marks.insert(MARK_STATUS.into(), 500);
            write_record(dir.path(), &done_b).unwrap();
            let (seen_partial, changes, _) =
                observe(dir.path(), &lane.id, "lead", &seen_second, None).unwrap();
            assert!(
                !changes
                    .iter()
                    .any(|row| row.task == child.id && row.state.is_some())
            );
            assert_eq!(seen_partial[&child.id].state, Some((State::Blocked, 200)));

            // Unblocking followed by a newer readers cursor clears the prior Blocked state.
            let mut done_a = load_record_for_read(dir.path(), &blocker_a.id).unwrap();
            done_a.status = TaskStatus::Done;
            done_a.field_marks.insert(MARK_STATUS.into(), 600);
            write_record(dir.path(), &done_a).unwrap();
            let (unblocked, _, _) =
                observe(dir.path(), &lane.id, "lead", &seen_partial, None).unwrap();
            assert_eq!(unblocked[&child.id].state, None);

            let readers_path = private_path("readers", (&lane.id, "lead")).unwrap();
            let reported_path = private_path("reported", (&lane.id, "lead")).unwrap();
            write_json(&reported_path, &seen_partial).unwrap();
            write_json(&readers_path, &unblocked).unwrap();
            for (path, seconds) in [(&reported_path, 1000), (&readers_path, 2000)] {
                fs::File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
                    .unwrap();
            }
            let merged = load_watch_cursor(&readers_path, &reported_path, None).unwrap();
            assert_eq!(merged[&child.id].state, None);
            let (seen, changes, _) =
                observe(dir.path(), &lane.id, "worker", &merged, None).unwrap();
            assert_eq!(changes[0].state, Some(State::Assigned));
            assert!(!board_wake_due(&changes, false, 0));
            assert!(board_wake_due(&changes, true, 0));
            let (_, repeated, _) = observe(dir.path(), &lane.id, "worker", &seen, None).unwrap();
            assert!(repeated.is_empty());
        }
    }
}
