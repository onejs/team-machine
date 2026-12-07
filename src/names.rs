//! durable session slugs — the human-friendly, addressable ref for a session
//! id. A slug is either derived from a session's first prompt
//! (`testflight-ci-signing-fix`) or set explicitly at spawn via `--slug`, and
//! is the session's title + handle. It maps `<slug>` → session id in
//! `~/.team-machine/slugs.json` and is durable: archived sessions stay addressable
//! by the same slug. `session::resolve_id` consults it, so every command that
//! takes a session arg (`attach`, `send`, `tail`, …) understands the slug.
//!
//! the registry distinguishes current handles from historical aliases. Current
//! handles win an exact collision; every shadowed historical owner receives a
//! deterministic suffixed alias and remains addressable.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::paths;

/// Register a generated slug for `session_id`, returning the collision-free
/// slug that should be surfaced on the session record. Unlike explicit names,
/// generated slugs are durable: they keep exited sessions addressable.
pub fn register_slug(base_slug: &str, session_id: &str) -> Result<String> {
    paths::validate_session_id(session_id)?;
    let base = safe_generated_slug(base_slug)?;
    register_canonical_slug(&base, session_id, false, false)
}

/// register a user-chosen current slug and retain any previous slug as a
/// historical alias. Explicit names are strict: reserved query names and
/// canonical-id-like values are rejected instead of silently rewritten.
pub fn register_explicit_slug(slug: &str, session_id: &str) -> Result<String> {
    paths::validate_session_id(session_id)?;
    validate_explicit_slug(slug)?;
    register_canonical_slug(slug, session_id, true, false)
}

pub(crate) const EXACT_LAUNCH_SLUG_ENV: &str = "TM_EXACT_LAUNCH_SLUG";

pub(crate) fn register_launch_slug(slug: &str, session_id: &str) -> Result<String> {
    paths::validate_session_id(session_id)?;
    validate_explicit_slug(slug)?;
    register_canonical_slug(
        slug,
        session_id,
        true,
        std::env::var_os(EXACT_LAUNCH_SLUG_ENV).is_some(),
    )
}

fn launch_slug_lock_path(slug: &str) -> Result<PathBuf> {
    validate_explicit_slug(slug)?;
    Ok(paths::state_dir()?
        .join("launch-slugs")
        .join(format!("{slug}.lock")))
}

pub(crate) fn try_reserve_launch_slug(slug: &str) -> Result<Option<crate::session_id::FileLock>> {
    crate::session_id::FileLock::try_acquire(&launch_slug_lock_path(slug)?)
}

pub(crate) fn launch_slug_is_reserved(slug: &str) -> Result<bool> {
    let path = launch_slug_lock_path(slug)?;
    Ok(path.exists() && crate::session_id::FileLock::try_acquire(&path)?.is_none())
}

pub(crate) fn refuse_held_launch_slug(slug: &str) -> Result<()> {
    let path = slugs_path()?;
    if let Some(holder) = read_registry_cached(&path, false)?.current.get(slug)
        && !holder_has_ended(holder)
    {
        bail!(
            "slug `{slug}` is held by session `{holder}`; use another slug or `tm session respawn {holder}`"
        );
    }
    Ok(())
}

/// Explicit user-chosen slugs allow a single character (`--slug x` names an
/// identity); generated slugs keep the 2-character floor so prompt noise
/// (`a`, `I`) never becomes an address.
pub fn validate_explicit_slug(slug: &str) -> Result<()> {
    validate_slug_with_min(slug, 1)
}

fn register_canonical_slug(
    base: &str,
    session_id: &str,
    explicit: bool,
    exact: bool,
) -> Result<String> {
    let path = slugs_path()?;
    let _lock = NamesLock::acquire(&path.with_extension("lock"))?;
    // explicit claims run once per launch under the spawn silence watchdog.
    // each note follows completed work, so a stalled claim's last line names
    // the operation that did not finish (lock, read, holder checks, or one
    // step of the durable write).
    if explicit {
        crate::note!("names lock_held");
    }
    let shared = read_registry_shared(&path)?;
    if explicit {
        crate::note!("names registry_read");
    }
    let mut registry = (*shared).clone();
    let mut candidate = base.to_string();
    let mut attempt = 1usize;
    loop {
        match registry.current.get(&candidate).map(String::as_str) {
            Some(existing) if existing == session_id => break,
            // a live holder keeps its name until succession commits.
            Some(existing) if explicit && holder_has_ended(existing) => {
                let existing = existing.to_string();
                registry.current.remove(&candidate);
                add_historical_claim(&mut registry, &candidate, &existing);
                break;
            }
            Some(existing) if exact => {
                bail!(
                    "slug `{base}` is held by session `{existing}`; use another slug or `tm session respawn {existing}`"
                );
            }
            Some(_) => {
                attempt += 1;
                candidate = suffixed_slug(base, session_id, attempt);
            }
            None => break,
        }
    }

    let prior = registry
        .current
        .iter()
        .filter(|(slug, owner)| owner.as_str() == session_id && slug.as_str() != candidate)
        .map(|(slug, _)| slug.clone())
        .collect::<Vec<_>>();
    for slug in prior {
        registry.current.remove(&slug);
        add_historical_claim(&mut registry, &slug, session_id);
    }

    // a current handle deliberately shadows historical use of the same word.
    // preserve every displaced owner under a deterministic suffixed alias.
    if let Some(owners) = registry.historical.get(&candidate).cloned() {
        for owner in owners {
            ensure_suffixed_historical_alias(&mut registry, &candidate, &owner);
        }
    }
    registry
        .current
        .insert(candidate.clone(), session_id.to_string());
    if explicit {
        crate::note!("names claim_selected");
    }
    // re-registering a slug a session already holds is the common case (every
    // list of a record with unpersisted identity); rewriting the whole
    // registry for it made each `tm list` write gigabytes.
    if registry != *shared {
        write_registry_traced(&path, &registry, explicit)?;
    }
    Ok(candidate)
}

/// A holder whose record loads and whose control socket is gone. An unknown
/// record is treated as live, so a name is never taken on a guess.
fn holder_has_ended(session_id: &str) -> bool {
    crate::session::load_record(session_id)
        .is_ok_and(|record| !crate::session::is_record_live(&record))
}

/// Move `slug` from `predecessor` to its committed `successor`, so the agent
/// keeps the exact name it had before the handoff instead of picking up a
/// collision suffix while both runs were briefly live.
///
/// Only the proven pair moves: the registry must currently name the
/// predecessor (or already the successor, on replay). Any other holder keeps
/// the name, and the successor keeps the suffixed alias it claimed at launch.
/// Returns the exact slug when it moved, `None` when the predecessor held no
/// such slug to begin with.
pub fn transfer_slug_to_successor(
    slug: &str,
    predecessor: &str,
    successor: &str,
) -> Result<Option<String>> {
    validate_explicit_slug(slug)?;
    let path = slugs_path()?;
    let _lock = NamesLock::acquire(&path.with_extension("lock"))?;
    let shared = read_registry_shared(&path)?;
    let holder = shared.current.get(slug).map(String::as_str);
    match holder {
        Some(owner) if owner == successor => return Ok(Some(slug.to_string())),
        Some(owner) if owner == predecessor => {}
        _ => return Ok(None),
    }
    let mut registry = (*shared).clone();
    registry.current.remove(slug);
    add_historical_claim(&mut registry, slug, predecessor);
    ensure_suffixed_historical_alias(&mut registry, slug, predecessor);
    // the successor holds at most one current handle; retire the alias it
    // claimed while its predecessor was still live.
    let prior = registry
        .current
        .iter()
        .filter(|(_, owner)| owner.as_str() == successor)
        .map(|(slug, _)| slug.clone())
        .collect::<Vec<_>>();
    for prior in prior {
        registry.current.remove(&prior);
        add_historical_claim(&mut registry, &prior, successor);
    }
    if let Some(owners) = registry.historical.get(slug).cloned() {
        for owner in owners {
            ensure_suffixed_historical_alias(&mut registry, slug, &owner);
        }
    }
    registry
        .current
        .insert(slug.to_string(), successor.to_string());
    if registry != *shared {
        write_registry_traced(&path, &registry, true)?;
    }
    Ok(Some(slug.to_string()))
}

/// Unregister any current or historical slug claims held by `session_id`.
/// Used when a session fails to start, so its slug is immediately freed
/// for reuse rather than burned by a failed startup.
pub fn unregister_session_slugs(session_id: &str) -> Result<()> {
    paths::validate_session_id(session_id)?;
    let path = slugs_path()?;
    let _lock = NamesLock::acquire(&path.with_extension("lock"))?;
    let mut registry = read_registry(&path)?;
    registry.current.retain(|_, owner| owner != session_id);
    for owners in registry.historical.values_mut() {
        owners.retain(|owner| owner != session_id);
    }
    registry.historical.retain(|_, owners| !owners.is_empty());
    write_registry(&path, &registry)?;
    Ok(())
}

/// The alias `session_id` already holds for `base_slug`, claiming nothing.
///
/// The read-only counterpart of [`register_slug`]. `register_slug` answers
/// `base_slug` when it is free and a deterministic `<base>-<suffix>` when
/// another session already holds it, *and writes that answer down*. This
/// returns whichever of the two the registry already records, `None` when the
/// pair was never registered, and never creates or moves an entry.
///
/// That is what lets a rebuild of a derived read model project the same slug a
/// live read would while leaving the durable registry byte-identical. A
/// registry file that does not exist yet resolves to `None` without being
/// created, because acquiring the lock would itself write.
pub fn claimed_alias_for(session_id: &str, base_slug: &str) -> Option<String> {
    let base = safe_generated_slug(base_slug).ok()?;
    let path = paths::state_dir().ok()?.join("slugs.json");
    if !path.exists() {
        return None;
    }
    let registry = read_registry_cached(&path, false).ok()?;
    // a session holds at most one current handle — `register_canonical_slug`
    // retires the rest into historical aliases — so the only question is
    // whether the one it holds belongs to this base.
    let current = registry
        .current
        .iter()
        .find_map(|(slug, owner)| (owner == session_id).then(|| slug.clone()))?;
    (current == base || current.starts_with(&format!("{base}-"))).then_some(current)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlugResolution {
    pub session_id: String,
    pub current_slug: Option<String>,
    pub historical: bool,
}

/// Current slugs starting with `prefix`, as `(slug, session_id)` pairs ordered
/// by slug.
///
/// This registry IS the slug index, so a prefix lookup reads it directly. The
/// caller used to answer the same question by reading and parsing every durable
/// session record instead, which on a coordinator meant 44k files and made
/// `attach <slug>` cost seconds while `attach <id>` cost milliseconds — and the
/// gap widened with every session the machine had ever run.
pub fn resolve_slug_prefix(prefix: &str) -> Result<Vec<(String, String)>> {
    let path = slugs_path()?;
    let _lock = NamesLock::acquire(&path.with_extension("lock"))?;
    let registry = read_registry_shared(&path)?;
    Ok(registry
        .current
        .range(prefix.to_string()..)
        .take_while(|(slug, _)| slug.starts_with(prefix))
        .map(|(slug, session_id)| (slug.clone(), session_id.clone()))
        .collect())
}

/// resolve a slug with current-handle precedence. A historical collision with
/// no current owner is reported as ambiguous and names the stable suffixed
/// aliases rather than silently choosing whichever record happened to load.
pub fn resolve_slug(slug: &str) -> Result<Option<SlugResolution>> {
    if validate_generated_slug(slug).is_err() {
        return Ok(None);
    }
    let path = slugs_path()?;
    let _lock = NamesLock::acquire(&path.with_extension("lock"))?;
    let registry = read_registry_shared(&path)?;
    if let Some(session_id) = registry.current.get(slug) {
        return Ok(Some(SlugResolution {
            session_id: session_id.clone(),
            current_slug: Some(slug.to_string()),
            historical: false,
        }));
    }
    let Some(owners) = registry.historical.get(slug) else {
        return Ok(None);
    };
    if owners.len() > 1 {
        let alternatives = owners
            .iter()
            .map(|owner| {
                (2..=10_000)
                    .find_map(|attempt| {
                        let alias = suffixed_slug(slug, owner, attempt);
                        registry
                            .historical
                            .get(&alias)
                            .is_some_and(|alias_owners| alias_owners.contains(owner))
                            .then_some(alias)
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "slug registry is missing the disambiguated alias for `{slug}` owner `{owner}`"
                        )
                    })
            })
            .collect::<Result<Vec<_>>>()?
            .join(", ");
        bail!("historical slug `{slug}` is ambiguous; use one of: {alternatives}");
    }
    let session_id = owners[0].clone();
    let current_slug = registry
        .current
        .iter()
        .find_map(|(current, owner)| (owner == &session_id).then_some(current.clone()));
    Ok(Some(SlugResolution {
        session_id,
        current_slug,
        historical: true,
    }))
}

#[cfg(test)]
pub fn lookup_slug(slug: &str) -> Result<Option<String>> {
    Ok(resolve_slug(slug)?.map(|resolved| resolved.session_id))
}

fn slugs_path() -> Result<PathBuf> {
    let dir = paths::state_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir.join("slugs.json"))
}

fn is_reserved_slug(slug: &str) -> bool {
    matches!(slug, "latest" | "all")
}

fn safe_generated_slug(base_slug: &str) -> Result<String> {
    let mut slug = base_slug.trim().to_ascii_lowercase();
    if is_reserved_slug(&slug) {
        slug.push_str("-session");
    }
    if slug.starts_with("ab-") || crate::session_id::parse(&slug).is_some() {
        slug = format!("s-{slug}");
    }
    validate_generated_slug(&slug)?;
    Ok(slug)
}

fn validate_generated_slug(slug: &str) -> Result<()> {
    validate_slug_with_min(slug, 2)
}

fn validate_slug_with_min(slug: &str, min: usize) -> Result<()> {
    if slug.len() < min || slug.len() > 40 {
        bail!("slug must be {min}..=40 characters");
    }
    if slug.starts_with("ab-") {
        bail!("slug must not start with `ab-`");
    }
    if crate::session_id::parse(slug).is_some() {
        bail!("slug must not look like a compact session id");
    }
    if is_reserved_slug(slug) {
        bail!("slug `{slug}` is reserved");
    }
    if !slug
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        bail!("slug may only contain lowercase letters, digits, and `-`");
    }
    Ok(())
}

fn suffixed_slug(base: &str, session_id: &str, attempt: usize) -> String {
    let mut suffix = session_id
        .rsplit('-')
        .find(|part| !part.is_empty())
        .unwrap_or(session_id)
        .to_string();
    if attempt > 2 {
        suffix.push('-');
        suffix.push_str(&attempt.to_string());
    }
    let max_base = 40usize.saturating_sub(suffix.len() + 1).max(1);
    let mut stem = base.chars().take(max_base).collect::<String>();
    stem = stem.trim_end_matches('-').to_string();
    if stem.is_empty() {
        stem = "session".to_string();
    }
    format!("{stem}-{suffix}")
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct SlugRegistry {
    current: BTreeMap<String, String>,
    historical: BTreeMap<String, Vec<String>>,
}

fn add_historical_claim(registry: &mut SlugRegistry, slug: &str, session_id: &str) {
    let owners = registry.historical.entry(slug.to_string()).or_default();
    if !owners.iter().any(|owner| owner == session_id) {
        owners.push(session_id.to_string());
        owners.sort();
    }
    if owners.len() > 1 {
        for owner in owners.clone() {
            ensure_suffixed_historical_alias(registry, slug, &owner);
        }
    }
}

fn ensure_suffixed_historical_alias(registry: &mut SlugRegistry, base: &str, session_id: &str) {
    let mut attempt = 2;
    loop {
        let candidate = suffixed_slug(base, session_id, attempt);
        let current_conflict = registry
            .current
            .get(&candidate)
            .is_some_and(|owner| owner != session_id);
        let history_conflict = registry
            .historical
            .get(&candidate)
            .is_some_and(|owners| owners.iter().any(|owner| owner != session_id));
        if !current_conflict && !history_conflict {
            let owners = registry.historical.entry(candidate).or_default();
            if !owners.iter().any(|owner| owner == session_id) {
                owners.push(session_id.to_string());
            }
            return;
        }
        attempt += 1;
    }
}

/// The parsed registry for read-only lookups, reused while the file is
/// unchanged.
///
/// Every session reference that is not a canonical id resolves through here,
/// and the registry holds every slug the machine ever issued (over a megabyte
/// on a busy coordinator), so reparsing it per call made a client polling a
/// slug cost a full JSON parse per request. The key includes the inode:
/// [`write_registry`] always renames a fresh file into place, so any write is a
/// miss even inside one mtime tick. Writers still read fresh under the lock.
fn read_registry_shared(path: &std::path::Path) -> Result<std::sync::Arc<SlugRegistry>> {
    read_registry_cached(path, true)
}

/// The shared cache behind [`read_registry_shared`]. `persist_migration` is
/// false for read-only callers (a list rebuild derives an alias per exited
/// session and must never write); they hold no lock, so they key the entry on
/// the pre-read fingerprint: a write racing the read changes the file's inode
/// and can only cost a miss, never pin stale rows under the new fingerprint.
fn read_registry_cached(
    path: &std::path::Path,
    persist_migration: bool,
) -> Result<std::sync::Arc<SlugRegistry>> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex, OnceLock};

    type Fingerprint = (u64, u64, i64, i64);
    type Entry = (PathBuf, Fingerprint, Arc<SlugRegistry>);
    static CACHE: OnceLock<Mutex<Option<Entry>>> = OnceLock::new();
    let fingerprint = match fs::metadata(path) {
        Ok(meta) => Some((meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
    };
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Some(fingerprint) = fingerprint
        && let Some((cached_path, cached_fingerprint, registry)) =
            cache.lock().expect("slug registry cache poisoned").as_ref()
        && cached_path == path
        && *cached_fingerprint == fingerprint
    {
        return Ok(Arc::clone(registry));
    }
    let registry = Arc::new(read_registry_with_migration(path, persist_migration)?);
    // a migration rewrites the file, so re-stat rather than keying on the
    // pre-read fingerprint. Those callers hold `NamesLock`, which every writer
    // also takes, so nothing else can replace the file between the read and
    // here.
    let fingerprint = if persist_migration {
        fs::metadata(path)
            .ok()
            .map(|meta| (meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec()))
    } else {
        fingerprint
    };
    if let Some(fingerprint) = fingerprint {
        *cache.lock().expect("slug registry cache poisoned") =
            Some((path.to_path_buf(), fingerprint, Arc::clone(&registry)));
    }
    Ok(registry)
}

fn read_registry(path: &std::path::Path) -> Result<SlugRegistry> {
    read_registry_with_migration(path, true)
}

fn read_registry_with_migration(
    path: &std::path::Path,
    persist_migration: bool,
) -> Result<SlugRegistry> {
    match fs::read(path) {
        Ok(bytes) if bytes.trim_ascii().is_empty() => Ok(SlugRegistry::default()),
        Ok(bytes) => {
            if let Ok(registry) = serde_json::from_slice::<SlugRegistry>(&bytes) {
                return Ok(registry);
            }
            // v1 was a flat slug -> session map. a promoted summary slug was
            // persisted on the record, so use that direct lookup to distinguish
            // its prior alias without scanning the session archive. Records
            // without a persisted slug keep their sole v1 claim as current.
            let legacy = serde_json::from_slice::<BTreeMap<String, String>>(&bytes)
                .with_context(|| format!("parse names registry {}", path.display()))?;
            let mut registry = SlugRegistry::default();
            for (slug, session_id) in legacy {
                match crate::session::load_record(&session_id)
                    .ok()
                    .and_then(|record| record.slug)
                {
                    Some(current) if current != slug => {
                        add_historical_claim(&mut registry, &slug, &session_id);
                    }
                    _ => {
                        registry.current.insert(slug, session_id);
                    }
                }
            }
            if persist_migration {
                write_registry(path, &registry)?;
            }
            Ok(registry)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(SlugRegistry::default()),
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

fn write_registry(path: &std::path::Path, registry: &SlugRegistry) -> Result<()> {
    write_registry_traced(path, registry, false)
}

/// `trace` reports each completed durable step (see `register_canonical_slug`).
fn write_registry_traced(
    path: &std::path::Path,
    registry: &SlugRegistry,
    trace: bool,
) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("names path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let tmp = parent.join(".names.json.tmp");
    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp)
            .with_context(|| format!("open tmp {}", tmp.display()))?;
        let body = serde_json::to_vec_pretty(registry).context("serialize names registry")?;
        f.write_all(&body)
            .with_context(|| format!("write {}", tmp.display()))?;
    }
    if trace {
        crate::note!("names registry_file_synced");
    }
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    if trace {
        crate::note!("names registry_renamed");
    }
    Ok(())
}

struct NamesLock(File);

impl NamesLock {
    fn acquire(path: &std::path::Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("lock {}", path.display()));
            }
        }
        Ok(Self(file))
    }
}

impl Drop for NamesLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            unsafe {
                libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_home<F: FnOnce()>(test: F) {
        with_home_path(|_| test());
    }

    fn with_home_path<F: FnOnce(&std::path::Path)>(test: F) {
        crate::test_env::with_temp_team_machine_home(test);
    }

    #[test]
    fn slug_claims_keep_durable_identity_and_reject_reserved_names() {
        {
            with_home(|| {
                let first = register_slug("testflight-ci-signing-fix", "ab-old-11111").unwrap();
                let second = register_slug("testflight-ci-signing-fix", "ab-new-22222").unwrap();
                assert_eq!(first, "testflight-ci-signing-fix");
                assert_eq!(second, "testflight-ci-signing-fix-22222");
                assert_eq!(
                    lookup_slug("testflight-ci-signing-fix").unwrap().as_deref(),
                    Some("ab-old-11111")
                );
                assert_eq!(
                    lookup_slug("testflight-ci-signing-fix-22222")
                        .unwrap()
                        .as_deref(),
                    Some("ab-new-22222")
                );
            });
        }

        {
            with_home(|| {
                let record = |id: &str, agent: Option<&str>| {
                    let mut record: crate::session::SessionRecord =
                    serde_json::from_value(serde_json::json!({
                        "id": id, "pid": std::process::id(), "command": ["codex"],
                        "cwd": "/tmp/proj", "scope": "rsi", "harness": "codex",
                        "started_at_ms": 1700000000000u64,
                        "socket_path": "/tmp/canonicalized.sock", "pty_log_path": "/tmp/ab.pty.log",
                        "events_path": "/tmp/ab.events.jsonl", "summary_path": "/tmp/ab.md"
                    }))
                    .expect("record");
                    record.agent = agent.map(str::to_string);
                    crate::session::write_record(&record).expect("write record");
                    // load_record answers this canonical path; binding it before
                    // any load keeps a cached probe miss from outliving the bind.
                    crate::paths::socket_path(id).unwrap()
                };
                let old = record("ab-old-11111", Some("global:rsi"));
                record("ab-new-22222", Some("global:rsi"));
                let other = record("ab-other-33333", None);
                // answer every liveness probe the way a session wrapper does.
                for socket in [&old, &other] {
                    let listener = std::os::unix::net::UnixListener::bind(socket).expect("bind");
                    std::thread::spawn(move || {
                        for mut stream in listener.incoming().flatten() {
                            let mut probe = [0u8; 256];
                            let _ = std::io::Read::read(&mut stream, &mut probe);
                            let _ = std::io::Write::write_all(&mut stream, b"ok\n");
                        }
                    });
                }
                assert!(crate::session::is_record_live(
                    &crate::session::load_record("ab-old-11111").unwrap()
                ));
                assert_eq!(
                    register_explicit_slug("rsi", "ab-old-11111").unwrap(),
                    "rsi"
                );

                // an unrelated session asking for the name stays suffixed.
                assert_eq!(
                    register_explicit_slug("rsi", "ab-other-33333").unwrap(),
                    "rsi-33333"
                );
                assert_eq!(
                    register_explicit_slug("rsi", "ab-new-22222").unwrap(),
                    "rsi-22222"
                );
                assert_eq!(lookup_slug("rsi").unwrap().as_deref(), Some("ab-old-11111"));
                assert_eq!(
                    transfer_slug_to_successor("rsi", "ab-old-11111", "ab-new-22222")
                        .unwrap()
                        .as_deref(),
                    Some("rsi")
                );
                assert_eq!(lookup_slug("rsi").unwrap().as_deref(), Some("ab-new-22222"));
                assert_eq!(
                    lookup_slug("rsi-11111").unwrap().as_deref(),
                    Some("ab-old-11111")
                );
            });
        }

        {
            with_home(|| {
                let ended: crate::session::SessionRecord = serde_json::from_str(
                    r#"{
                    "id": "ab-old-11111",
                    "pid": 4242,
                    "command": ["claude"],
                    "cwd": "/tmp/proj",
                    "scope": "proj",
                    "harness": "claude",
                    "started_at_ms": 1700000000000,
                    "socket_path": "/tmp/tm-names-test-no-listener.sock",
                    "pty_log_path": "/tmp/ab.pty.log",
                    "events_path": "/tmp/ab.events.jsonl",
                    "summary_path": "/tmp/ab.md"
                }"#,
                )
                .expect("record");
                crate::session::write_record(&ended).expect("write record");
                assert_eq!(
                    register_explicit_slug("fleet-sync", "ab-old-11111").unwrap(),
                    "fleet-sync"
                );

                assert_eq!(
                    register_explicit_slug("fleet-sync", "ab-new-22222").unwrap(),
                    "fleet-sync"
                );
                assert_eq!(
                    lookup_slug("fleet-sync").unwrap().as_deref(),
                    Some("ab-new-22222")
                );
                assert_eq!(
                    lookup_slug("fleet-sync-11111").unwrap().as_deref(),
                    Some("ab-old-11111")
                );
            });
        }

        {
            with_home(|| {
                assert!(register_explicit_slug("latest", "ab-new-12345").is_err());
                assert!(register_explicit_slug("all", "ab-new-12345").is_err());
                assert_eq!(
                    register_explicit_slug("coordinator", "ab-new-12345").unwrap(),
                    "coordinator"
                );
                assert_eq!(
                    register_explicit_slug("manager", "ab-new-23456").unwrap(),
                    "manager"
                );
                assert!(register_explicit_slug("ab-something", "ab-new-12345").is_err());
                assert!(register_explicit_slug("p000", "ab-new-12345").is_err());
            });
        }
    }
}
