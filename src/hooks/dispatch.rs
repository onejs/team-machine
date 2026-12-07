use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use notify::{RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tm_policy::hooks::HookEvent;
use tokio::sync::broadcast;

use super::{HookEnvelope, events, runner};
use crate::home_layout::HOOK_SOCKET;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum FleetEvent {
    Share {
        id: String,
    },
    Answer {
        id: String,
    },
    Task {
        updated_at: u64,
        task: events::TaskUpdated,
    },
    Limit {
        observed_at: u64,
        limit: events::AccountLimited,
    },
    Pressure {
        sampled_at: u64,
        pressure: events::MachinePressure,
    },
}

pub(crate) fn available() -> bool {
    HOOK_SOCKET.path().is_ok_and(|path| path.exists())
}

pub(crate) fn publish(event: FleetEvent) {
    let Ok(path) = HOOK_SOCKET.path() else {
        return;
    };
    if !path.exists() {
        return;
    }
    let result = (|| -> Result<()> {
        let socket = UnixDatagram::unbound()?;
        socket.set_nonblocking(true)?;
        socket.send_to(&serde_json::to_vec(&event)?, path)?;
        Ok(())
    })();
    if let Err(error) = result {
        tracing::debug!("send event to hook dispatcher: {error:#}");
    }
}

fn fleet_envelope(event: FleetEvent) -> Result<HookEnvelope> {
    match event {
        FleetEvent::Share { id } => {
            let row = crate::share::find_explicit(&id).context("share is no longer available")?;
            let session = session(&row.session_id);
            HookEnvelope::new(
                HookEvent::ShareCreated,
                row.created_at_ms,
                session,
                events::ShareCreated {
                    share_id: row.share_id,
                    session_id: row.session_id,
                    kind: row.kind,
                    title: row.title,
                    caption: row.caption,
                    path: row.path,
                    url: row.url,
                },
            )
        }
        FleetEvent::Answer { id } => {
            let row = crate::inbox::load(&id)?;
            let answered_at = row.answered_at_ms.context("inbox item is pending")?;
            let answer = row.answer.context("inbox item has no answer")?;
            let session = row.session_id.as_deref().and_then(session);
            HookEnvelope::new(
                HookEvent::InboxAnswered,
                answered_at,
                session,
                events::InboxAnswered {
                    item_id: id,
                    session_id: row.session_id,
                    answer,
                },
            )
        }
        FleetEvent::Task { updated_at, task } => {
            HookEnvelope::new(HookEvent::TaskUpdated, updated_at, None, task)
        }
        FleetEvent::Limit { observed_at, limit } => {
            HookEnvelope::new(HookEvent::AccountLimited, observed_at, None, limit)
        }
        FleetEvent::Pressure {
            sampled_at,
            pressure,
        } => HookEnvelope::new(HookEvent::MachinePressure, sampled_at, None, pressure),
    }
}

fn session(id: &str) -> Option<events::HookSession> {
    let record = crate::session::load_record_readonly(id).ok()?;
    Some(events::HookSession::from(&record))
}

pub(crate) async fn run(
    machine: std::sync::Arc<crate::machine::Machine>,
    started_at: u64,
    transitions: broadcast::Sender<std::sync::Arc<HookEnvelope>>,
) {
    if let Err(error) = dispatch(machine, started_at, transitions).await {
        tracing::warn!("hook dispatcher stopped: {error:#}");
    }
}

struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn link_hook_socket(legacy: &Path, target: &Path) -> Result<()> {
    // live wrappers still send to the well-known address after a daemon roll.
    match fs::symlink_metadata(legacy) {
        Ok(metadata) if metadata.is_symlink() && fs::read_link(legacy)? == target => return Ok(()),
        Ok(metadata) if metadata.file_type().is_socket() => {
            match UnixDatagram::unbound()?.connect(legacy) {
                Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
                    fs::remove_file(legacy)?;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("probe legacy hook socket"),
                Ok(()) => anyhow::bail!("legacy hook socket is still live: {}", legacy.display()),
            }
        }
        Ok(_) => anyhow::bail!("unexpected file at hook socket path {}", legacy.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect legacy hook socket"),
    }
    symlink(target, legacy).context("link well-known hook socket address")
}

const MAX_PARALLEL: usize = 8;
const LIVE_LOG_POLL: std::time::Duration = std::time::Duration::from_secs(30);
const LIVE_LOG_WINDOW: std::time::Duration = std::time::Duration::from_secs(60 * 60);

#[derive(PartialEq, Eq, Hash)]
enum WatchPath {
    Log(PathBuf),
    LogsDir(PathBuf),
}

async fn dispatch(
    machine: std::sync::Arc<crate::machine::Machine>,
    started_at: u64,
    transitions: broadcast::Sender<std::sync::Arc<HookEnvelope>>,
) -> Result<()> {
    let path = HOOK_SOCKET.prepare()?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&path)?,
        Ok(_) => anyhow::bail!("unexpected file at hook socket path {}", path.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let socket = tokio::net::UnixDatagram::bind(&path)?;
    let socket_path = SocketPath(path);
    fs::set_permissions(&socket_path.0, fs::Permissions::from_mode(0o600))?;
    link_hook_socket(&HOOK_SOCKET.legacy_path()?, &HOOK_SOCKET.relative())?;

    let root = crate::paths::scopes_dir()?;
    let watched_root = root.clone();
    let (files_tx, mut files_rx) = tokio::sync::mpsc::channel(64);
    let mut watcher =
        notify::recommended_watcher(move |changed: notify::Result<notify::Event>| {
            let paths = match changed {
                Ok(event) if !event.need_rescan() => {
                    if event.kind.is_access() {
                        return;
                    }
                    let created = event.kind.is_create()
                        || matches!(
                            event.kind,
                            notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                        );
                    let paths: Vec<_> = event
                        .paths
                        .into_iter()
                        .filter_map(|path| {
                            // a new scope can already contain logs when its watch starts.
                            if created && path.parent() == Some(&watched_root) {
                                Some(WatchPath::LogsDir(path.join("logs")))
                            } else if created
                                && path.ends_with("logs")
                                && path.parent().and_then(Path::parent) == Some(&watched_root)
                            {
                                Some(WatchPath::LogsDir(path))
                            } else if is_log(&path) {
                                Some(WatchPath::Log(path))
                            } else {
                                None
                            }
                        })
                        .collect();
                    if paths.is_empty() {
                        return;
                    }
                    Some(paths)
                }
                _ => None,
            };
            let _ = files_tx.blocking_send(paths);
        })?;
    watch_scopes(&mut watcher, Some(&root), scope_dirs(&root)?)?;
    let (mut tail, initial) = Tail::new(started_at, &root)?;
    let mut buffer = [0; 16 * 1024];
    let (queue, pending) = tokio::sync::mpsc::channel(128);
    let receive = async {
        for path in initial {
            enqueue(&queue, &transitions, tail.read(&path, false).await);
        }
        // macos file notifications can miss appends to live logs.
        let mut poll = tokio::time::interval(LIVE_LOG_POLL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = poll.tick() => {
                    for path in tail.live.clone() {
                        enqueue(&queue, &transitions, tail.read(&path, true).await);
                    }
                }
                received = socket.recv(&mut buffer) => {
                    match serde_json::from_slice(&buffer[..received?]).map_err(anyhow::Error::from) {
                        Ok(event) => match tokio::task::spawn_blocking(move || fleet_envelope(event)).await? {
                            Ok(event) => enqueue(&queue, &transitions, vec![event]),
                            Err(error) => tracing::debug!("read fleet hook event: {error:#}"),
                        },
                        Err(error) => tracing::debug!("decode fleet hook event: {error:#}"),
                    }
                }
                Some(paths) = files_rx.recv() => {
                    let mut rescan = paths.is_none();
                    let mut changed: HashSet<_> = paths.into_iter().flatten().collect();
                    while let Ok(batch) = files_rx.try_recv() {
                        rescan |= batch.is_none();
                        changed.extend(batch.into_iter().flatten());
                    }
                    let mut paths = HashSet::new();
                    if rescan {
                        watch_scopes(&mut watcher, None, scope_dirs(&root)?)?;
                        paths.extend(log_paths(&root)?);
                    }
                    let new_scopes = changed.iter().filter_map(|path| match path {
                        WatchPath::LogsDir(dir) => dir.parent().map(Path::to_path_buf),
                        WatchPath::Log(_) => None,
                    });
                    watch_scopes(&mut watcher, None, new_scopes.collect::<Vec<_>>())?;
                    for path in changed {
                        match path {
                            WatchPath::Log(log) => { paths.insert(log); }
                            WatchPath::LogsDir(dir) if !rescan => paths.extend(log_paths_in(dir)),
                            WatchPath::LogsDir(_) => {}
                        }
                    }
                    for path in paths {
                        enqueue(&queue, &transitions, tail.read(&path, false).await);
                    }
                }
            }
        }
    };
    tokio::select! {
        result = receive => result,
        () = deliver_pending(pending, machine) => Ok(()),
    }
}

async fn deliver_pending(
    mut pending: tokio::sync::mpsc::Receiver<Vec<HookEnvelope>>,
    machine: std::sync::Arc<crate::machine::Machine>,
) {
    let mut workers = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = workers.join_next(), if !workers.is_empty() => {}
            batch = pending.recv(), if workers.len() < MAX_PARALLEL => {
                let Some(batch) = batch else {
                    break;
                };
                let machine = machine.clone();
                workers.spawn_blocking(move || {
                    if let Err(error) = deliver(&batch, &machine) {
                        tracing::warn!("dispatch hook events: {error:#}");
                    }
                });
            }
        }
    }
    while workers.join_next().await.is_some() {}
}

fn enqueue(
    queue: &tokio::sync::mpsc::Sender<Vec<HookEnvelope>>,
    transitions: &broadcast::Sender<std::sync::Arc<HookEnvelope>>,
    batch: Vec<HookEnvelope>,
) {
    if batch.is_empty() {
        return;
    }
    if transitions.receiver_count() > 0 {
        for event in &batch {
            if let Some(name) = event.standing_transition() {
                let mut transition = event.clone();
                transition.event = name;
                let _ = transitions.send(std::sync::Arc::new(transition));
            }
        }
    }
    if let Err(error) = queue.try_send(batch) {
        tracing::warn!(
            events = error.into_inner().len(),
            "hook dispatcher queue is full"
        );
    }
}

fn deliver(batch: &[HookEnvelope], machine: &crate::machine::Machine) -> Result<()> {
    let Some(first) = batch.first() else {
        return Ok(());
    };
    let session_cwd = first.session.as_ref().map(|s| Path::new(&s.cwd));
    let project_root = match (first.event, first.payload["project"].as_str()) {
        (HookEvent::TaskUpdated, Some(id)) if id != "global" => {
            crate::projects::configured_projects(Some(machine.id()))
                .into_iter()
                .find(|project| project.project_id == id)
                .and_then(|project| project.git_root)
        }
        _ => None,
    };
    let cwd = session_cwd.or_else(|| project_root.as_deref().map(Path::new));
    let snapshot = match cwd {
        Some(cwd) => crate::config_engine::runtime_snapshot(cwd)?,
        None => crate::config_engine::runtime_global_snapshot()?,
    };
    let home = crate::paths::login_home_dir()?;
    let label = machine.current_label();
    for event in batch {
        let transition = event.standing_transition();
        for hook in &snapshot.hooks {
            if (hook.value.event == event.event || Some(hook.value.event) == transition)
                && runner::options(&hook.value)
                    .is_some_and(|options| runner::machine_matches(options, machine.id(), &label))
            {
                let base = match hook.scope {
                    crate::config_engine::ConfigScope::Project => cwd,
                    crate::config_engine::ConfigScope::Global => session_cwd,
                };
                let mut input = event.clone();
                input.event = hook.value.event;
                runner::execute(&hook.value, input, base.unwrap_or(&home), None, false);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn runtime_layout_keeps_legacy_hook_senders_connected() {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let legacy = directory.path().join("hooks.sock");
        let target = HOOK_SOCKET.relative();
        let path = directory.path().join(&target);
        fs::create_dir(path.parent().unwrap()).unwrap();
        let current = UnixDatagram::bind(&path).unwrap();
        let old = UnixDatagram::bind(&legacy).unwrap();
        assert!(link_hook_socket(&legacy, &target).is_err());
        drop(old);
        link_hook_socket(&legacy, &target).unwrap();
        link_hook_socket(&legacy, &target).unwrap();

        current.set_nonblocking(true).unwrap();
        UnixDatagram::unbound()
            .unwrap()
            .send_to(b"event", legacy)
            .unwrap();
        let mut message = [0; 5];
        assert_eq!(current.recv(&mut message).unwrap(), message.len());
        assert_eq!(&message, b"event");
    }

    #[test]
    fn task_hooks_use_the_matching_project() {
        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        let config = home.join("config");
        std::fs::create_dir_all(&config).unwrap();
        let machine = crate::machine::Machine::load_or_init().unwrap();
        let repos = [home.join("first"), home.join("second")];
        for repo in &repos {
            let project_config = repo.join(".team-machine");
            std::fs::create_dir_all(&project_config).unwrap();
            assert!(
                Command::new("git")
                    .current_dir(repo)
                    .args(["init", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(
                Command::new("git")
                    .current_dir(repo)
                    .args([
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.com",
                        "-c",
                        "core.hooksPath=/dev/null",
                        "-c",
                        "commit.gpgsign=false",
                        "commit",
                        "--allow-empty",
                        "-qm",
                    ])
                    .arg(repo.file_name().unwrap())
                    .status()
                    .unwrap()
                    .success()
            );
            crate::config_engine::trust_repository_for_tests(repo);
            std::fs::create_dir_all(project_config.join("events")).unwrap();
            std::fs::write(
                project_config.join("events/task-updated.ts"),
                "import { defineEvent } from 'team-machine'\nimport { appendFileSync } from 'node:fs'\nexport default defineEvent(() => { appendFileSync('hook-result', 'project\\n') })\n",
            )
            .unwrap();
        }
        let mut engine = crate::config_engine::EngineFile::default();
        engine.projects.roots = repos.to_vec();
        std::fs::write(
            config.join("engine.yaml"),
            serde_yaml::to_string(&engine).unwrap(),
        )
        .unwrap();
        std::fs::write(
            config.join("hooks.yaml"),
            "hooks:\n- id: global-task\n  on: task.updated\n  run: [/bin/sh, -c, 'pwd >> \"$TM_HOME/global-hook-result\"']\n",
        )
        .unwrap();
        crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
        let project = crate::projects::ProjectRecord::derive(&repos[0], Some(machine.id()));
        let configured = crate::projects::configured_projects(Some(machine.id()));
        assert!(
            configured
                .iter()
                .any(|row| row.project_id == project.project_id && row.git_root.is_some()),
            "configured project {} missing git_root: {configured:?}",
            project.project_id
        );
        for id in [project.project_id.as_str(), "global"] {
            let event = HookEnvelope::new(
                HookEvent::TaskUpdated,
                crate::events::now_ms(),
                None,
                events::TaskUpdated {
                    id: "t-fixture".into(),
                    project: id.into(),
                    status: crate::tasks::TaskStatus::Open,
                    claimed_by: None,
                    version: None,
                },
            )
            .unwrap();
            deliver(&[event], &machine).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(repos[0].join("hook-result")).unwrap(),
            "project\n"
        );
        assert!(!repos[1].join("hook-result").exists());
        let login_home = crate::paths::login_home_dir().unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("global-hook-result")).unwrap(),
            format!("{0}\n{0}\n", login_home.display())
        );
    }
}

fn is_log(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".events.jsonl"))
}

fn scope_dirs(root: &Path) -> Result<Vec<PathBuf>> {
    Ok(std::fs::read_dir(root)?
        .flatten()
        .map(|scope| scope.path())
        .filter(|scope| scope.is_dir())
        .collect())
}

/// watches only what is read: the root for new scopes, each scope for a new
/// logs dir, and each logs dir. a recursive watch costs one inotify watch per
/// directory under every scope's mailbox, artifacts and sessions.
fn watch_scopes(
    watcher: &mut notify::RecommendedWatcher,
    root: Option<&Path>,
    scopes: Vec<PathBuf>,
) -> Result<()> {
    let mut paths = watcher.paths_mut();
    if let Some(root) = root {
        paths.add(root, RecursiveMode::NonRecursive)?;
    }
    for scope in scopes {
        let logs = scope.join("logs");
        for dir in [&scope, &logs] {
            // a scope can be removed, or have no logs dir yet, before its watch starts.
            if let Err(error) = paths.add(dir, RecursiveMode::NonRecursive) {
                tracing::debug!("watch {}: {error}", dir.display());
            }
        }
    }
    paths.commit()?;
    Ok(())
}

fn log_paths(root: &Path) -> Result<Vec<PathBuf>> {
    Ok(std::fs::read_dir(root)?
        .flatten()
        .flat_map(|scope| log_paths_in(scope.path().join("logs")))
        .collect())
}

fn log_paths_in(dir: PathBuf) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|log| log.path())
        .filter(|log| is_log(log))
}

struct Tail {
    started_at: u64,
    offsets: HashMap<PathBuf, (u64, u64)>,
    /// logs written within `LIVE_LOG_WINDOW`, checked on every poll tick
    live: HashSet<PathBuf>,
}

impl Tail {
    fn new(started_at: u64, root: &Path) -> Result<(Self, Vec<PathBuf>)> {
        let mut offsets = HashMap::new();
        let mut live = HashSet::new();
        let mut fresh = Vec::new();
        let startup = std::time::UNIX_EPOCH + std::time::Duration::from_millis(started_at);
        for log in log_paths(root)? {
            if let Ok(meta) = std::fs::metadata(&log) {
                if let Ok(modified) = meta.modified()
                    && modified < startup
                {
                    if modified.elapsed().unwrap_or_default() < LIVE_LOG_WINDOW {
                        live.insert(log.clone());
                    }
                    offsets.insert(log, (meta.ino(), meta.len()));
                } else {
                    fresh.push(log);
                }
            }
        }
        Ok((
            Self {
                started_at,
                offsets,
                live,
            },
            fresh,
        ))
    }

    async fn read(&mut self, path: &Path, recent_only: bool) -> Vec<HookEnvelope> {
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".events.jsonl"))
        else {
            return Vec::new();
        };
        let Ok(meta) = tokio::fs::metadata(path).await else {
            self.offsets.remove(path);
            self.live.remove(path);
            return Vec::new();
        };
        if recent_only
            && !meta
                .modified()
                .is_ok_and(|modified| modified.elapsed().unwrap_or_default() < LIVE_LOG_WINDOW)
        {
            self.live.remove(path);
            return Vec::new();
        }
        let offset = self
            .offsets
            .get(path)
            .filter(|(inode, _)| *inode == meta.ino())
            .map_or(0, |(_, offset)| *offset);
        if offset == meta.len() {
            return Vec::new();
        }
        let rows = crate::serve::read_new_event_rows(path, offset, 0, |line| {
            serde_json::from_str::<crate::events::Event>(line)
                .ok()
                .filter(|event| event.ts_ms() >= self.started_at)
        })
        .await;
        let Some((next, _, rows)) = rows else {
            return Vec::new();
        };
        let id = id.to_owned();
        let Ok(Some(session)) = tokio::task::spawn_blocking(move || session(&id)).await else {
            // the wrapper can write its start before its record. only commit
            // the cursor once the record is available to supply its identity.
            return Vec::new();
        };
        self.offsets.insert(path.to_path_buf(), (meta.ino(), next));
        self.live.insert(path.to_path_buf());
        rows.into_iter()
            .filter_map(|(_, event)| HookEnvelope::from_event(&event, &session).ok().flatten())
            .collect()
    }
}
