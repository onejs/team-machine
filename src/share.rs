//! Share — file, folder, URL, and dev-server sharing across workspaces.
//!
//! Evolved from [`crate::sites`]: URL/dev-server sharing (the old "sites"
//! feature) is one kind of share item; file/folder and session cross-link
//! items are the others. The daemon builds a unified `/api/share` view from
//! site records, retained explicit shares, and workspace file listings.
//!
//! A share item is one of:
//! - `Url`, a dev server or external URL (a live site, via `tm share <port>`)
//! - `File` — a workspace file that can be previewed (markdown, image, code, html)
//! - `Folder` — a workspace directory, browseable by drilling in
//! - `Session` — a cross-link to a session's shared resources

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use image::{ImageDecoder, ImageFormat, ImageReader, metadata::Orientation};
use serde::{Deserialize, Serialize};

use crate::events;
use crate::paths;
use crate::projects::ProjectRecord;
use crate::session::SessionRecord;
use crate::sites::SiteRecord;

/// What kind of share item this is — drives the icon + viewer in the GUI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub enum ShareKind {
    /// A dev server or external URL (from the old sites feature).
    Url,
    /// A workspace file (markdown, image, code, html, etc.).
    File,
    /// A workspace directory, browseable.
    Folder,
    /// A session's shared context / cross-link.
    Session,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct ShareImageDimensions {
    pub width: u32,
    pub height: u32,
}

/// One share item shown in the Share grid (`/api/share` canonical shape).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShareItem {
    /// Row identity. Explicit shares include a per-event suffix so sharing the
    /// same target twice remains two events; implicit workspace rows stay path-stable.
    pub share_id: String,
    pub kind: ShareKind,
    /// The label shown in the grid.
    pub title: String,
    /// Subtitle / secondary info (file size, session, route).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// For File/Folder: the relative path within the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// For Url: the full URL (same as sites' `url`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// For File: detected MIME type for preview routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_dimensions: Option<ShareImageDimensions>,
    /// The workspace/project this belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// The session that owns this (for Url / Session items).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The machine holding the bytes. A share outlives its session, so this is
    /// what a read routes at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    /// Timestamp for recency sort.
    pub created_at_ms: u64,
    /// Explicit agent-created shares auto-open as mobile PiP when first seen.
    #[serde(default)]
    pub auto_open: bool,
}

/// Durable per-session share record created by `tm share`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExplicitShareRecord {
    pub share_id: String,
    pub kind: ShareKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// The sharing agent's own note (`tm share -m`). Rides as the inbox
    /// body; the subtitle stays the auto-derived secondary info.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// Display path. For project-local paths this is relative to the session
    /// cwd; for external explicit shares it is the absolute path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_dimensions: Option<ShareImageDimensions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub session_id: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    /// Canonical local path used by the daemon for on-demand file/folder reads.
    /// This stays server-side; clients use `/api/share/item/{id}/...`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    pub created_at_ms: u64,
    #[serde(default)]
    pub auto_open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_attachment: Option<PendingAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct PendingAttachment {
    id: String,
    uploaded_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<u64>,
}

/// File payload produced by the one explicit-share read path. Local HTTP
/// handlers and federated data requests both use this so path confinement,
/// MIME inference, and text redaction cannot drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareFileContent {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// bounded slice of a shared file. used by the federated share-view proxy so
/// peer-hosted binaries can cross the federation link incrementally instead of
/// as one giant base64 blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareFileChunk {
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub offset: u64,
    pub total_bytes: u64,
}

impl ExplicitShareRecord {
    pub(crate) fn is_markdown_attachment(&self) -> bool {
        // nonce zero is reserved for file shares keyed to a message.
        self.kind == ShareKind::File && self.share_id.ends_with("-0")
    }

    pub fn as_item(&self) -> ShareItem {
        ShareItem {
            share_id: self.share_id.clone(),
            kind: self.kind.clone(),
            title: self.title.clone(),
            subtitle: self.subtitle.clone(),
            path: self.path.clone(),
            url: self.url.clone(),
            mime_type: self.mime_type.clone(),
            image_dimensions: self.image_dimensions,
            project_id: self.project_id.clone(),
            session_id: Some(self.session_id.clone()),
            machine_id: self
                .machine_id
                .clone()
                .or_else(crate::machine::this_machine_id),
            created_at_ms: self.created_at_ms,
            auto_open: self.auto_open,
        }
    }
}

// ── workspace file scanner ──────────────────────────────────────────────

/// MIME type inference from file extension. Covers the preview types
/// the Share GUI knows how to render.
pub fn mime_from_extension(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("md") | Some("mdx") | Some("markdown") => "text/markdown",
        Some("html") | Some("htm") => "text/html",
        Some("js") => "text/javascript",
        Some("mjs") => "application/javascript",
        Some("ts") | Some("tsx") => "text/typescript",
        Some("jsx") => "text/javascript",
        Some("json") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("wasm") => "application/wasm",
        Some("woff") => "application/font-woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "application/font-sfnt",
        Some("css") => "text/css",
        Some("py") => "text/x-python",
        Some("rs") => "text/x-rust",
        Some("go") => "text/x-go",
        Some("rb") => "text/x-ruby",
        Some("java") => "text/x-java",
        Some("c") | Some("h") => "text/x-c",
        Some("cpp") | Some("hpp") | Some("cc") => "text/x-cpp",
        Some("yaml") | Some("yml") => "text/yaml",
        Some("toml") => "text/toml",
        Some("sh") | Some("bash") | Some("zsh") => "text/x-shellscript",
        Some("txt") | Some("log") => "text/plain",
        Some("csv") => "text/csv",
        Some("xml") => "text/xml",
        Some("swift") => "text/x-swift",
        Some("kt") | Some("kts") => "text/x-kotlin",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("mp4") => "video/mp4",
        Some("m4v") => "video/x-m4v",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Is this a source-code MIME that should be syntax-highlighted?
pub fn mime_is_code(mime: &str) -> bool {
    matches!(
        mime,
        "text/javascript"
            | "text/typescript"
            | "text/x-python"
            | "text/x-rust"
            | "text/x-go"
            | "text/x-ruby"
            | "text/x-java"
            | "text/x-c"
            | "text/x-cpp"
            | "text/x-shellscript"
            | "text/yaml"
            | "text/toml"
            | "application/json"
    )
}

/// Ignored directories when scanning workspaces for shareable files.
const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".next",
    "dist",
    "build",
    ".cache",
    ".expo",
    ".turbo",
    ".storybook",
    "coverage",
    ".nyc_output",
    ".swc",
    ".eslintcache",
    ".parcel-cache",
    ".yarn",
    ".pnp",
    ".pnp.js",
];

/// Resolve a project to a local root that is safe to enumerate implicitly.
///
/// The share catalog is polled by GUI clients, so this path must never turn a
/// broad session cwd such as `$HOME` into a recurring filesystem crawl. Exact
/// privacy roots are excluded, while repositories or session directories
/// nested beneath them remain available. Explicit `tm share <path>`
/// records use their separate, user-directed path and are unaffected.
pub fn implicit_workspace_root(project: &ProjectRecord, local_machine_id: &str) -> Option<PathBuf> {
    if project
        .machine_id
        .as_deref()
        .is_some_and(|machine_id| machine_id != local_machine_id)
    {
        return None;
    }
    let path = project.git_root.as_deref().unwrap_or(project.cwd.as_str());
    implicit_workspace_path_root(Path::new(path))
}

pub(crate) fn implicit_workspace_path_root(path: &Path) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    canonical_implicit_workspace_root(path, home.as_deref())
}

fn canonical_implicit_workspace_root(path: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let root = path.canonicalize().ok()?;
    if !root.is_dir() || root.parent().is_none() {
        return None;
    }
    let Some(home) = home.and_then(|home| home.canonicalize().ok()) else {
        return Some(root);
    };

    // Reject `$HOME` and its ancestors, plus the broad macOS privacy roots
    // whose contents trigger TCC prompts when a background daemon lists them.
    if home.starts_with(&root)
        || crate::paths::MACOS_PRIVATE_HOME_DIRS
            .iter()
            .any(|name| root == home.join(name))
    {
        return None;
    }
    Some(root)
}

/// Scan a directory whose children live under `relative_prefix` from the
/// workspace root.
pub fn scan_directory_with_prefix(dir: &Path, relative_prefix: &str) -> Result<Vec<ShareItem>> {
    let mut items = Vec::new();
    let mut entries: Vec<_> = match std::fs::read_dir(dir) {
        Ok(entries) => entries.flatten().collect(),
        Err(e) => {
            return Err(anyhow::anyhow!(
                "cannot read directory {}: {e}",
                dir.display()
            ));
        }
    };
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy().to_string();
        // Skip hidden files (dotfiles) and ignored dirs.
        if name_str.starts_with('.') || IGNORED_DIRS.contains(&name_str.as_str()) {
            continue;
        }
        let path = entry.path();
        // `DirEntry::metadata` follows symlinks. An implicit workspace listing
        // must stay inside its root, so skip symlinks and other special files
        // before reading metadata or descending for child counts.
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        let item_path = join_relative_path(relative_prefix, &name_str);

        if file_type.is_dir() {
            // Count non-ignored children for a "N items" subtitle.
            let child_count = count_visible_children(&path);
            let modified_ms = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            items.push(ShareItem {
                share_id: share_id_for_path("folder", None, &item_path),
                kind: ShareKind::Folder,
                title: name_str.clone(),
                subtitle: Some(format!(
                    "{child_count} item{}",
                    if child_count == 1 { "" } else { "s" }
                )),
                path: Some(item_path),
                url: None,
                mime_type: None,
                image_dimensions: None,
                project_id: None,
                session_id: None,
                machine_id: crate::machine::this_machine_id(),
                created_at_ms: modified_ms,
                auto_open: false,
            });
        } else if file_type.is_file() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let modified_ms = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let mime = mime_from_extension(&path);
            let size = metadata.len();
            let size_str = if size < 1024 {
                format!("{size} B")
            } else if size < 1024 * 1024 {
                format!("{:.1} KB", size as f64 / 1024.0)
            } else {
                format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
            };
            items.push(ShareItem {
                share_id: share_id_for_path("file", None, &item_path),
                kind: ShareKind::File,
                title: name_str.clone(),
                subtitle: Some(size_str),
                path: Some(item_path),
                url: None,
                mime_type: Some(mime.to_string()),
                image_dimensions: None,
                project_id: None,
                session_id: None,
                machine_id: crate::machine::this_machine_id(),
                created_at_ms: modified_ms,
                auto_open: false,
            });
        }
    }

    Ok(items)
}

pub fn scan_workspace_directory(
    dir: &Path,
    project_id: &str,
    relative_prefix: &str,
) -> Result<Vec<ShareItem>> {
    scan_directory_with_prefix(dir, relative_prefix).map(|items| {
        items
            .into_iter()
            .map(|item| scoped_workspace_item(item, project_id))
            .collect()
    })
}

fn join_relative_path(prefix: &str, name: &str) -> String {
    let prefix = prefix.trim_matches('/');
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

fn scoped_workspace_item(mut item: ShareItem, project_id: &str) -> ShareItem {
    item.project_id = Some(project_id.to_string());
    if matches!(item.kind, ShareKind::File | ShareKind::Folder)
        && let Some(path) = item.path.as_deref()
    {
        let kind = match item.kind {
            ShareKind::File => "file",
            ShareKind::Folder => "folder",
            _ => unreachable!(),
        };
        item.share_id = share_id_for_path(kind, Some(project_id), path);
    }
    item
}

fn share_id_for_path(kind: &str, project_id: Option<&str>, path: &str) -> String {
    match project_id {
        Some(project_id) => format!(
            "share-{kind}-{}-{}",
            share_id_component(project_id),
            share_id_component(path)
        ),
        None => format!("share-{kind}-{}", share_id_component(path)),
    }
}

fn share_id_component(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

fn count_visible_children(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let s = n.to_string_lossy();
            !s.starts_with('.') && !IGNORED_DIRS.contains(&s.as_ref())
        })
        .count()
}

// ── explicit agent shares ─────────────────────────────────────────────────

pub(crate) fn completed_share_retention_ms() -> Option<u64> {
    crate::config::Config::load()
        .ok()?
        .inbox
        .completed_share_retention_ms
}

static EXPLICIT_SHARE_LOCK: Mutex<()> = Mutex::new(());

struct ExplicitShareFileLock {
    file: fs::File,
}

impl ExplicitShareFileLock {
    fn acquire() -> Result<Self> {
        let path = paths::shares_dir()?.join(".lock");
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&path)
            .with_context(|| format!("open share lock {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("lock shares at {}", path.display()));
            }
        }
        Ok(Self { file })
    }
}

impl Drop for ExplicitShareFileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

pub fn list_explicit_for_session(session_id: &str) -> Vec<ExplicitShareRecord> {
    read_explicit_for_session(session_id).unwrap_or_default()
}

pub(crate) fn read_explicit_for_session(session_id: &str) -> Result<Vec<ExplicitShareRecord>> {
    let mut records = read_session_share_records(session_id)?;
    records.retain(|record| record.pending_attachment.is_none());
    records.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then(a.share_id.cmp(&b.share_id))
    });
    Ok(records)
}

fn read_session_share_records(session_id: &str) -> Result<Vec<ExplicitShareRecord>> {
    let path = paths::share_record_path(session_id)?;
    Ok(read_share_records_at(&path)?.as_ref().clone())
}

fn read_share_records_at(path: &Path) -> Result<Arc<Vec<ExplicitShareRecord>>> {
    static RECORDS: crate::session::StampedMemo<
        crate::session::FileVersion,
        Arc<Vec<ExplicitShareRecord>>,
    > = crate::session::StampedMemo::new();
    let Some(stamp) =
        crate::session::file_version(path).with_context(|| format!("stat {}", path.display()))?
    else {
        return Ok(Arc::default());
    };
    RECORDS.get_or_read(path, stamp, || match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Arc::new)
            .with_context(|| format!("read {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Arc::default()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    })
}

/// Read the durable explicit-share surface without probing session sockets or
/// mutating it. The daemon's reconcile loop is the sole garbage-collection
/// owner, so file and range requests remain cheap and side-effect free.
pub fn read_all_explicit() -> Vec<ExplicitShareRecord> {
    with_all_explicit(|records| {
        records
            .iter()
            .filter(|record| record.pending_attachment.is_none())
            .cloned()
            .collect()
    })
}

/// every share file is replaced by rename, which moves the directory's mtime,
/// so one scan of the store serves every request until the generation changes.
fn with_all_explicit<R>(read: impl FnOnce(&[ExplicitShareRecord]) -> R) -> R {
    static SCAN: Mutex<Option<(u128, std::sync::Arc<Vec<ExplicitShareRecord>>)>> = Mutex::new(None);
    // read before the files so a write landing mid-scan is re-read.
    let generation = explicit_store_generation();
    let cached = SCAN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .filter(|(scanned, _)| Some(*scanned) == generation)
        .map(|(_, records)| records.clone());
    let records = match cached {
        Some(records) => records,
        None => {
            let records = std::sync::Arc::new(scan_all_explicit());
            if let Some(generation) = generation {
                *SCAN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some((generation, records.clone()));
            }
            records
        }
    };
    read(&records)
}

fn scan_all_explicit() -> Vec<ExplicitShareRecord> {
    let Ok(dir) = paths::shares_dir() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(records) = read_share_records_at(&path) {
            out.extend(records.iter().cloned());
        }
    }
    out.sort_by(|a, b| {
        a.session_id
            .cmp(&b.session_id)
            .then(a.created_at_ms.cmp(&b.created_at_ms))
            .then(a.share_id.cmp(&b.share_id))
    });
    out
}

/// Prune the durable explicit-share surface and return what remains. Only the
/// daemon reconcile loop calls this mutation path. Writers in other processes
/// take the same advisory lock before their read-modify-write transaction.
pub fn reconcile_explicit() -> Result<Vec<ExplicitShareRecord>> {
    reconcile_explicit_at(events::now_ms())
}

pub fn explicit_store_generation() -> Option<u128> {
    fs::metadata(paths::shares_dir().ok()?)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_nanos())
}

/// What this machine knows about the session a share belongs to.
///
/// `Unknown` is the case that matters. A share can name a session on another
/// machine (`tm share <file> --session <a peer's session>`), and this machine
/// holds no record for it, so liveness is unanswerable here. Reading that as
/// "exited" retired every url share addressed to a peer's session seconds
/// after it was made, while the session it named was alive.
#[derive(Clone, Copy)]
enum ShareOwnerState {
    Live,
    Exited { at_ms: u64 },
    Unknown,
}

fn reconcile_explicit_at(now_ms: u64) -> Result<Vec<ExplicitShareRecord>> {
    let retention_ms = completed_share_retention_ms();
    // an exited owner stays exited until a resume writes its live record
    // again, so its verdict holds while no live record exists. loading every
    // exited owner's archived record on each pass was most of a reconcile.
    static EXITED_OWNERS: std::sync::OnceLock<Mutex<HashMap<PathBuf, u64>>> =
        std::sync::OnceLock::new();
    let mut exited_owners = EXITED_OWNERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut owner_state: HashMap<String, ShareOwnerState> = HashMap::new();
    let mut session_records = HashMap::new();
    let all_records = with_all_explicit(<[ExplicitShareRecord]>::to_vec);
    let staged_sessions = all_records
        .iter()
        .filter(|record| record.pending_attachment.is_some())
        .map(|record| record.session_id.as_str())
        .collect::<HashSet<_>>();
    for record in &all_records {
        owner_state
            .entry(record.session_id.clone())
            .or_insert_with(|| {
                let live_path = paths::record_path(&record.session_id).ok();
                let archived = live_path.as_ref().is_some_and(|live| !live.exists());
                if let Some(live) = &live_path {
                    if !archived {
                        exited_owners.remove(live);
                    } else if !staged_sessions.contains(record.session_id.as_str())
                        && let Some(&at_ms) = exited_owners.get(live)
                    {
                        return ShareOwnerState::Exited { at_ms };
                    }
                }
                match crate::session::load_record(&record.session_id) {
                    Ok(session) => {
                        let live = !matches!(session.state, crate::state::State::Exited)
                            && crate::session::is_record_live(&session);
                        let exited_at_ms = session.exited_at_ms;
                        session_records.insert(record.session_id.clone(), session);
                        if live {
                            ShareOwnerState::Live
                        } else {
                            if archived && let (Some(live), Some(at_ms)) = (live_path, exited_at_ms)
                            {
                                exited_owners.insert(live, at_ms);
                            }
                            ShareOwnerState::Exited {
                                at_ms: exited_at_ms.unwrap_or(now_ms),
                            }
                        }
                    }
                    Err(_) => ShareOwnerState::Unknown,
                }
            });
    }
    exited_owners.retain(|live, _| {
        live.file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|session_id| owner_state.contains_key(session_id))
    });
    drop(exited_owners);

    let _process_guard = EXPLICIT_SHARE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _file_guard = ExplicitShareFileLock::acquire()?;
    let dir = paths::shares_dir()?;
    let entries = fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))?;
    let mut out = Vec::new();
    let mut to_publish = Vec::new();
    static FAILED_FILES: std::sync::OnceLock<Mutex<HashSet<PathBuf>>> = std::sync::OnceLock::new();
    let failed_files = FAILED_FILES.get_or_init(|| Mutex::new(HashSet::new()));

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let Ok(original_records) = read_share_records_at(&path) else {
            continue;
        };
        let mut records = original_records.as_ref().clone();
        let original_len = records.len();
        let mut published = Vec::new();
        let mut queued = HashSet::new();
        let mut can_expire_drafts = true;
        if let Some(session) = records
            .first()
            .and_then(|record| session_records.get(&record.session_id))
            && records
                .iter()
                .any(|record| record.pending_attachment.is_some())
        {
            match events::read_all_shared(&session.events_path) {
                Ok(event_log) => {
                    let mut sent = HashMap::new();
                    let mut projected_sends = HashMap::new();
                    for event in event_log.iter() {
                        match event {
                            events::Event::Send {
                                ts_ms,
                                text,
                                attachment_ids,
                                enter: true,
                                message_id,
                                ..
                            } => {
                                for id in attachment_ids {
                                    sent.entry(id.clone()).or_insert(*ts_ms);
                                }
                                if attachment_ids.is_empty()
                                    && text.contains("/attachments/att-")
                                    && let Some(id) = message_id
                                {
                                    projected_sends.insert(text.trim(), (*ts_ms, id.as_str()));
                                }
                            }
                            events::Event::Answer {
                                ts_ms,
                                text,
                                enter: true,
                                ..
                            }
                            | events::Event::Command {
                                ts_ms,
                                text,
                                enter: true,
                                ..
                            } if text.contains("/attachments/att-") => {
                                for (id, _) in attachment_references(text) {
                                    sent.entry(id.to_owned()).or_insert(*ts_ms);
                                }
                            }
                            events::Event::Activity {
                                ts_ms,
                                source,
                                activity:
                                    crate::activity::Activity::UserMessage {
                                        text, message_id, ..
                                    },
                                ..
                            } if !source.starts_with("team_machine_")
                                && text.contains("/attachments/att-") =>
                            {
                                let timeline_ts = projected_sends
                                    .get(text.trim())
                                    .filter(|(previous_ts, previous_id)| {
                                        ts_ms.saturating_sub(*previous_ts)
                                            < events::UserMessageDedup::WINDOW_MS
                                            && message_id.as_deref().is_none_or(|id| {
                                                !id.starts_with("local:") || id == *previous_id
                                            })
                                    })
                                    .map_or(*ts_ms, |(previous_ts, _)| *previous_ts);
                                for (id, _) in attachment_references(text) {
                                    sent.entry(id.to_owned()).or_insert(timeline_ts);
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Err(error) =
                        recover_held_attachment_sends(session, &event_log, &records, &mut sent)
                    {
                        tracing::warn!(session = %session.id, %error, "held attachment recovery deferred");
                        can_expire_drafts = false;
                    }
                    published = promote_attachments(&mut records, &sent);
                }
                Err(_) => can_expire_drafts = false,
            }
            if records.iter().any(|record| {
                record
                    .pending_attachment
                    .as_ref()
                    .and_then(|draft| draft.expires_at_ms)
                    .is_some_and(|expires| expires < now_ms)
            }) {
                let protected = crate::mailbox::read_unread(&session.scope, &session.id).and_then(
                    |mut mail| {
                        if let Some(exhausted) =
                            crate::mailbox::read_undeliverable(&session.scope, &session.id)?
                        {
                            mail.retain(|message| message.seq > exhausted.through_seq);
                        }
                        mail.extend(crate::mailbox::read_paused(&session.scope, &session.id)?);
                        Ok(mail)
                    },
                );
                match protected {
                    Ok(mail) => queued.extend(
                        mail.iter()
                            .filter(|message| message.body.contains("/attachments/att-"))
                            .flat_map(|message| attachment_references(&message.body))
                            .map(|(id, _)| id.to_owned()),
                    ),
                    Err(_) => can_expire_drafts = false,
                }
            }
        }
        let mut retired = Vec::new();
        records.retain(|record| {
            let Some(&owner) = owner_state.get(&record.session_id) else {
                // a writer added this owner after the unlocked liveness scan.
                // keep it until the next pass has an authoritative verdict.
                return true;
            };
            let keep = if let Some(draft) = &record.pending_attachment {
                !can_expire_drafts
                    || draft.expires_at_ms.is_none_or(|expires| now_ms <= expires)
                    || queued.contains(&draft.id)
            } else {
                match owner {
                    ShareOwnerState::Live => true,
                    // a url or a session cross-link is only meaningful while the
                    // thing it points at is running; a file keeps its bytes.
                    ShareOwnerState::Exited { at_ms } => match record.kind {
                        ShareKind::Url | ShareKind::Session => false,
                        ShareKind::File | ShareKind::Folder => {
                            retention_ms.is_none_or(|ms| now_ms.saturating_sub(at_ms) <= ms)
                        }
                    },
                    // not being able to see the owner is not proof it ended, so
                    // every kind rides the durable window from when it was shared.
                    ShareOwnerState::Unknown => retention_ms
                        .is_none_or(|ms| now_ms.saturating_sub(record.created_at_ms) <= ms),
                }
            };
            if !keep {
                retired.push((
                    record.share_id.clone(),
                    record
                        .pending_attachment
                        .as_ref()
                        .map(|draft| draft.id.clone()),
                ));
            }
            keep
        });
        if records.len() != original_len || !published.is_empty() {
            let update = if records.is_empty() {
                match fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
                }
            } else {
                write_shares_at(&path, &records)
            };
            if let Err(error) = update {
                let mut failed = failed_files
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if failed.insert(path.clone()) {
                    crate::tm_eprintln!("share reconcile skipped {}: {error:#}", path.display());
                }
                out.extend(original_records.iter().cloned());
                continue;
            }
        }
        failed_files
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&path);
        // Only once the registry write landed, so a failed write never leaves
        // a live record pointing at bytes that are already gone.
        for (share_id, pending_attachment) in retired {
            discard_share_blob(&share_id);
            if let Some(id) = pending_attachment {
                crate::serve::discard_staged_attachment(&id);
            }
        }
        to_publish.extend(
            published
                .into_iter()
                .filter(|record| records.iter().any(|kept| kept.share_id == record.share_id)),
        );
        out.extend(records);
    }
    drop(_file_guard);
    drop(_process_guard);
    for record in &to_publish {
        publish_share(record);
    }
    out.retain(|record| record.pending_attachment.is_none());
    out.sort_by(|a, b| {
        a.session_id
            .cmp(&b.session_id)
            .then(a.created_at_ms.cmp(&b.created_at_ms))
            .then(a.share_id.cmp(&b.share_id))
    });
    Ok(out)
}

pub fn find_explicit(share_id: &str) -> Option<ExplicitShareRecord> {
    if let Some((_, session_id, _)) = parse_explicit_share_id(share_id)
        && let Some(record) = find_explicit_for_session(&session_id, share_id)
    {
        return Some(record);
    }
    with_all_explicit(|shares| {
        shares
            .iter()
            .find(|share| share.share_id == share_id && share.pending_attachment.is_none())
            .cloned()
    })
}

pub(crate) fn find_explicit_for_file_read(share_id: &str) -> Option<ExplicitShareRecord> {
    let pending = parse_explicit_share_id(share_id)
        .and_then(|(_, session_id, _)| read_session_share_records(&session_id).ok())
        .and_then(|records| {
            records
                .into_iter()
                .find(|record| record.share_id == share_id && record.pending_attachment.is_some())
        });
    pending.or_else(|| find_explicit(share_id))
}

pub fn find_explicit_for_session(session_id: &str, share_id: &str) -> Option<ExplicitShareRecord> {
    list_explicit_for_session(session_id)
        .into_iter()
        .find(|share| share.share_id == share_id)
}

pub fn add_explicit_share_for_session(
    session: &SessionRecord,
    target: &str,
    title: Option<&str>,
    caption: Option<&str>,
    auto_open: bool,
) -> Result<ExplicitShareRecord> {
    add_share_record(session, target, title, caption, auto_open, None)
}

pub(crate) fn stage_attachment_share(
    session: &SessionRecord,
    path: &Path,
    title: Option<&str>,
    attachment_id: String,
) -> Result<ExplicitShareRecord> {
    add_share_record(
        session,
        &path.to_string_lossy(),
        title,
        None,
        false,
        Some(attachment_id),
    )
}

fn add_share_record(
    session: &SessionRecord,
    target: &str,
    title: Option<&str>,
    caption: Option<&str>,
    auto_open: bool,
    attachment_id: Option<String>,
) -> Result<ExplicitShareRecord> {
    let session_id = &session.id;
    let target = target.trim();
    if target.is_empty() {
        bail!("share target cannot be empty");
    }
    let expanded = localhost_url_for_port_target(target);
    let target = expanded.as_deref().unwrap_or(target);
    let mut path = if is_http_url(target) {
        None
    } else {
        Some(prepare_explicit_path(target, attachment_id.is_none())?)
    };
    let uploaded_at_ms = events::now_ms();
    if attachment_id.is_none()
        && let Some(prepared) = path.as_mut()
        && prepared.kind == ShareKind::File
        && mime_from_extension(&prepared.original) == "text/markdown"
    {
        prepared.rewritten_markdown =
            prepare_markdown_file_shares(session, &prepared.original, uploaded_at_ms)?;
    }

    let _guard = EXPLICIT_SHARE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _file_guard = ExplicitShareFileLock::acquire()?;
    let mut records = read_session_share_records(session_id)?;
    let created_at_ms = next_explicit_share_created_at(
        records.iter().map(|record| record.created_at_ms).max(),
        uploaded_at_ms,
    );
    let mut record = if let Some(path) = path {
        explicit_path_record(
            session,
            path,
            title,
            caption,
            auto_open,
            created_at_ms,
            None,
        )?
    } else {
        explicit_url_record(session, target, title, caption, auto_open, created_at_ms)?
    };
    record.pending_attachment = attachment_id.map(|id| PendingAttachment {
        id,
        uploaded_at_ms,
        expires_at_ms: completed_share_retention_ms().map(|ms| uploaded_at_ms.saturating_add(ms)),
    });

    records.push(record.clone());
    records.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then(a.share_id.cmp(&b.share_id))
    });
    write_session_shares(session_id, &records)?;
    if record.pending_attachment.is_none() {
        publish_share(&record);
    }
    Ok(record)
}

fn attachment_references(text: &str) -> impl Iterator<Item = (&str, &str)> {
    static ATTACHMENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"\[(?:image|file) [1-9][0-9]*\] /[^\r\n]*?/attachments/(att-[0-9a-f]{32}\.[a-z0-9]{1,10})(?:$|[\s,;:!?)\]}]|\.(?:[.\s]|$))",
        )
        .expect("attachment reference")
    });
    ATTACHMENT.captures_iter(text).map(|capture| {
        let id = capture.get(1).expect("attachment id");
        let reference = &text[capture.get(0).expect("attachment reference").start()..id.end()];
        (id.as_str(), reference)
    })
}

pub(crate) fn validate_attachment_send(session_id: &str, text: &str) -> Result<()> {
    if !text.contains("/attachments/att-") {
        return Ok(());
    }
    let ids = attachment_references(text)
        .map(|(id, _)| id)
        .collect::<HashSet<_>>();
    if ids.is_empty() {
        return Ok(());
    }
    let dir = paths::attachments_dir()?;
    let _guard = EXPLICIT_SHARE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _file_guard = ExplicitShareFileLock::acquire()?;
    for id in &ids {
        if !crate::serve::attachment_belongs_to_session(&dir, id, session_id) {
            bail!("Attachment is unavailable. Add it again in this chat.");
        }
    }
    let Some(retention_ms) = completed_share_retention_ms() else {
        return Ok(());
    };
    let now_ms = events::now_ms();
    let mut records = read_session_share_records(session_id)?;
    let mut changed = false;
    for draft in records
        .iter_mut()
        .filter_map(|record| record.pending_attachment.as_mut())
    {
        if ids.contains(draft.id.as_str())
            && draft
                .expires_at_ms
                .is_none_or(|expires| expires.saturating_sub(now_ms) < retention_ms / 2)
        {
            draft.expires_at_ms = Some(now_ms.saturating_add(retention_ms));
            changed = true;
        }
    }
    if changed {
        write_session_shares(session_id, &records)?;
    }
    Ok(())
}

pub(crate) fn staged_attachment_ids(text: &str) -> Vec<String> {
    if !text.contains("/attachments/att-") {
        return Vec::new();
    }
    attachment_references(text)
        .map(|(id, _)| id.to_owned())
        .collect()
}

pub(crate) fn attachment_references_missing_from<'a>(text: &'a str, preview: &str) -> Vec<&'a str> {
    if !text.contains("/attachments/att-") {
        return Vec::new();
    }
    let already_present = attachment_references(preview)
        .map(|(id, _)| id)
        .collect::<HashSet<_>>();
    attachment_references(text)
        .filter(|(id, _)| !already_present.contains(id))
        .map(|(_, reference)| reference)
        .collect()
}

/// image files a message references as staged `[image N]` attachments.
pub(crate) fn staged_image_paths(text: &str) -> Vec<PathBuf> {
    if !text.contains("/attachments/att-") {
        return Vec::new();
    }
    attachment_references(text)
        .filter_map(|(_, reference)| {
            let (_, path) = reference.strip_prefix("[image ")?.split_once("] ")?;
            Some(PathBuf::from(path))
        })
        .collect()
}

pub(crate) fn has_staged_attachment_reference(text: &str) -> bool {
    text.contains("/attachments/att-") && attachment_references(text).next().is_some()
}

fn recover_held_attachment_sends(
    session: &SessionRecord,
    log: &[events::Event],
    records: &[ExplicitShareRecord],
    sent: &mut HashMap<String, u64>,
) -> Result<()> {
    use crate::delivery::SendDelivery;
    use events::Event;

    let pending = records
        .iter()
        .filter_map(|record| record.pending_attachment.as_ref())
        .filter(|draft| !sent.contains_key(&draft.id))
        .map(|draft| (draft.id.as_str(), draft.uploaded_at_ms))
        .collect::<HashMap<_, _>>();
    let Some(&floor) = pending.values().min() else {
        return Ok(());
    };
    let mut held = HashMap::new();
    for event in log {
        match event {
            Event::SendOutcome {
                ts_ms,
                message_id,
                delivery,
            } if *ts_ms >= floor => {
                if matches!(
                    delivery,
                    SendDelivery::PendingStartup { .. }
                        | SendDelivery::PendingBusy { .. }
                        | SendDelivery::PendingQuestion { .. }
                        | SendDelivery::PendingHumanAttached { .. }
                        | SendDelivery::PendingProviderLimit { .. }
                        | SendDelivery::Paused { .. }
                        | SendDelivery::Throttled { .. }
                ) {
                    held.insert(message_id.as_str(), *ts_ms);
                } else {
                    held.remove(message_id.as_str());
                }
            }
            Event::Send {
                message_id: Some(id),
                ..
            } => {
                held.remove(id.as_str());
            }
            _ => {}
        }
    }
    if held.is_empty() {
        return Ok(());
    }
    let receipts = events::recorded_delivery_hashes(&session.events_path)?;
    for (ts_ms, message) in crate::mailbox::read_consumed_since(&session.scope, &session.id, floor)?
    {
        let Some(id) = message.client_message_id.as_deref() else {
            continue;
        };
        if !held
            .get(id)
            .is_some_and(|held_at| message.ts_ms <= *held_at && message.ts_ms <= ts_ms)
            || !receipts.contains(&crate::federation::sha256_hex(id.as_bytes()))
            || !message.body.contains("/attachments/att-")
        {
            continue;
        }
        let text = crate::mail_nudge::legacy_mail_nudge_payload(&message.body);
        let attachment_ids = attachment_references(&text)
            .filter_map(|(id, _)| {
                pending
                    .get(id)
                    .filter(|uploaded| **uploaded <= ts_ms && !sent.contains_key(id))
                    .map(|_| id.to_owned())
            })
            .collect::<Vec<_>>();
        if attachment_ids.is_empty() {
            continue;
        }
        // old nudge wrappers only stored the mailbox receipt. the consumed
        // row's mtime is already the durable delivery time used by throttling.
        events::append(
            &session.events_path,
            &Event::Send {
                ts_ms,
                text,
                enter: true,
                message_id: message.client_message_id,
                actor: None,
                attachment_ids: attachment_ids.clone(),
            },
        )?;
        sent.extend(attachment_ids.into_iter().map(|id| (id, ts_ms)));
    }
    Ok(())
}

fn promote_attachments(
    records: &mut [ExplicitShareRecord],
    sent: &HashMap<String, u64>,
) -> Vec<ExplicitShareRecord> {
    let mut published = Vec::new();
    for record in records {
        if let Some(draft) = &record.pending_attachment
            && let Some(&ts_ms) = sent.get(draft.id.as_str())
            && ts_ms >= draft.uploaded_at_ms
        {
            record.pending_attachment = None;
            record.created_at_ms = ts_ms;
            published.push(record.clone());
        }
    }
    published
}

pub(crate) fn publish_sent_attachments(
    session_id: &str,
    ts_ms: u64,
    attachment_ids: &[String],
) -> Result<()> {
    if attachment_ids.is_empty() {
        return Ok(());
    }
    let sent = attachment_ids
        .iter()
        .map(|id| (id.clone(), ts_ms))
        .collect::<HashMap<_, _>>();
    let published = {
        let _guard = EXPLICIT_SHARE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file_guard = ExplicitShareFileLock::acquire()?;
        let mut records = read_session_share_records(session_id)?;
        let published = promote_attachments(&mut records, &sent);
        if !published.is_empty() {
            write_session_shares(session_id, &records)?;
        }
        published
    };
    for record in &published {
        publish_share(record);
    }
    Ok(())
}

fn publish_share(record: &ExplicitShareRecord) {
    crate::hooks::publish(crate::hooks::FleetEvent::Share {
        id: record.share_id.clone(),
    });
    if let Err(error) = link_share_into_library(record) {
        crate::tm_eprintln!("share library link skipped: {error:#}");
    }
}

pub(crate) fn prepare_message_shares<'a>(
    session: &SessionRecord,
    seq: u64,
    ts_ms: u64,
    body: &'a str,
) -> (std::borrow::Cow<'a, str>, Vec<ExplicitShareRecord>) {
    prepare_markdown_shares(
        session,
        Path::new(&session.cwd),
        &format!("{}:{seq}", session.id),
        ts_ms,
        body,
    )
}

pub(crate) fn prepare_markdown_shares<'a>(
    session: &SessionRecord,
    base_dir: &Path,
    identity_prefix: &str,
    ts_ms: u64,
    body: &'a str,
) -> (std::borrow::Cow<'a, str>, Vec<ExplicitShareRecord>) {
    use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

    let mut parser = Parser::new(body).into_offset_iter();
    let mut output = String::new();
    let mut shares = Vec::new();
    let mut offset = 0;
    let (mut image_index, mut link_index) = (0, 0);
    let fallback_cwd = Path::new(&session.cwd);
    while let Some((event, range)) = parser.next() {
        let (image, link_type, dest) = match event {
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                ..
            }) => (true, link_type, dest_url),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            }) => (false, link_type, dest_url),
            _ => continue,
        };
        if dest.starts_with("http://") || dest.starts_with("https://") {
            continue;
        }
        let identity = if image {
            let identity = format!("{identity_prefix}:{image_index}");
            image_index += 1;
            identity
        } else {
            let identity = format!("{identity_prefix}:link:{link_index}");
            link_index += 1;
            identity
        };
        let record = if let Some(id) = dest.strip_prefix("tm-share://") {
            find_explicit_for_session(&session.id, id).or_else(|| find_explicit(id))
        } else if let Some(path) = markdown_share_path(base_dir, fallback_cwd, &dest) {
            match capture_markdown_file(session, &path, &identity, ts_ms) {
                Ok(record) => record,
                Err(error) => {
                    tracing::warn!(
                        session_id = session.id,
                        "Markdown attachment unavailable: {error:#}"
                    );
                    None
                }
            }
        } else {
            None
        };
        let Some(record) = record else {
            continue;
        };
        let label_start = range.start + if image { 2 } else { 1 };
        let mut label_end = label_start;
        for (event, content_range) in parser.by_ref() {
            if matches!(
                (&event, image),
                (Event::End(TagEnd::Link), false) | (Event::End(TagEnd::Image), true)
            ) && content_range == range
            {
                break;
            }
            label_end = label_end.max(content_range.end);
        }
        let label = if link_type == LinkType::Autolink {
            &body[label_start..range.end - 1]
        } else {
            let label_end = label_end + body[label_end..range.end].find(']').unwrap_or_default();
            &body[label_start..label_end]
        };
        output.push_str(&body[offset..range.start]);
        offset = range.end;
        if record
            .mime_type
            .as_deref()
            .is_some_and(|mime| mime.starts_with("image/"))
        {
            output.push('!');
        }
        output.push_str(&format!("[{label}](tm-share://{})", record.share_id));
        shares.push(record);
    }
    if offset == 0 {
        return (std::borrow::Cow::Borrowed(body), shares);
    }
    output.push_str(&body[offset..]);
    (std::borrow::Cow::Owned(output), shares)
}

fn prepare_markdown_file_shares(
    session: &SessionRecord,
    file_path: &Path,
    ts_ms: u64,
) -> Result<Option<String>> {
    let Ok(text) = fs::read_to_string(file_path) else {
        return Ok(None);
    };
    let has_jsx_image = text.contains("<Image");
    if !has_jsx_image && !crate::projection::has_markdown_attachment_candidate(&text) {
        return Ok(None);
    }
    let base_dir = file_path
        .parent()
        .unwrap_or_else(|| Path::new(&session.cwd));
    let identity_prefix = format!("{}:md:{ts_ms}:{:016x}", session.id, rand::random::<u64>());
    let (prepared, _) = prepare_markdown_shares(session, base_dir, &identity_prefix, ts_ms, &text);
    let changed = matches!(prepared, std::borrow::Cow::Owned(_));
    let mut text = prepared.into_owned();
    let jsx_changed = has_jsx_image
        && rewrite_jsx_image_sources(session, base_dir, &identity_prefix, ts_ms, &mut text)?;
    Ok((changed || jsx_changed).then_some(text))
}

// <Image src="rel.png" /> becomes <Image shareId="..." />; the app's Image takes only shareId.
fn rewrite_jsx_image_sources(
    session: &SessionRecord,
    base_dir: &Path,
    identity_prefix: &str,
    ts_ms: u64,
    text: &mut String,
) -> Result<bool> {
    static IMAGE_SRC: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(<Image\b[^>]*?)\bsrc=(?:"([^"]*)"|'([^']*)')"#)
            .expect("jsx image regex")
    });
    let mut output = String::with_capacity(text.len());
    let mut changed = false;
    let mut index = 0;
    // even segments between ``` fences are prose; odd ones are code and stay literal.
    for (segment_index, segment) in text.split("```").enumerate() {
        if segment_index > 0 {
            output.push_str("```");
        }
        if segment_index % 2 == 1 {
            output.push_str(segment);
            continue;
        }
        let mut last = 0;
        for captures in IMAGE_SRC.captures_iter(segment) {
            let whole = captures.get(0).expect("whole match");
            let src = captures
                .get(2)
                .or_else(|| captures.get(3))
                .map_or("", |m| m.as_str());
            if src.is_empty() || src.contains("://") || src.starts_with("data:") {
                continue;
            }
            let record = if let Some(id) = src.strip_prefix("tm-share://") {
                find_explicit_for_session(&session.id, id).or_else(|| find_explicit(id))
            } else {
                let Some(path) = markdown_share_path(base_dir, Path::new(&session.cwd), src) else {
                    bail!("<Image src=\"{src}\"> is not a local file path");
                };
                if !path.is_file() {
                    bail!("<Image src=\"{src}\">: {} does not exist", path.display());
                }
                let identity = format!("{identity_prefix}:jsx:{index}");
                capture_markdown_file(session, &path, &identity, ts_ms)?
            };
            index += 1;
            let Some(record) = record else {
                bail!("<Image src=\"{src}\"> could not be shared as an image");
            };
            if !record
                .mime_type
                .as_deref()
                .is_some_and(|mime| mime.starts_with("image/"))
            {
                bail!("<Image src=\"{src}\"> is not an image file");
            }
            output.push_str(&segment[last..whole.start()]);
            output.push_str(&captures[1]);
            output.push_str(&format!("shareId=\"{}\"", record.share_id));
            last = whole.end();
            changed = true;
        }
        output.push_str(&segment[last..]);
    }
    *text = output;
    Ok(changed)
}

pub(crate) fn prepare_inbox_markdown_body(
    session: &SessionRecord,
    body: &mut String,
    images: &mut Vec<crate::inbox::InboxImageRef>,
) {
    if !crate::projection::has_markdown_attachment_candidate(body) {
        return;
    }
    let ts_ms = events::now_ms();
    let identity_prefix = format!(
        "{}:inbox:{ts_ms}:{:016x}",
        session.id,
        rand::random::<u64>()
    );
    let (prepared, shares) = prepare_markdown_shares(
        session,
        Path::new(&session.cwd),
        &identity_prefix,
        ts_ms,
        body,
    );
    if let std::borrow::Cow::Owned(rewritten) = prepared {
        *body = rewritten;
    }
    for share in shares {
        if images.len() >= crate::inbox::MAX_IMAGES {
            break;
        }
        if share
            .mime_type
            .as_deref()
            .is_some_and(|mime| mime.starts_with("image/"))
            && !images
                .iter()
                .any(|existing| existing.share_id == share.share_id)
        {
            images.push(crate::inbox::InboxImageRef {
                share_id: share.share_id,
                mime_type: share.mime_type,
            });
        }
    }
}

fn markdown_share_path(base_dir: &Path, fallback_cwd: &Path, dest: &str) -> Option<PathBuf> {
    let resolve_line_suffix = |path: PathBuf| {
        // codex links to a source line with a :line suffix.
        if let Some((file, line)) = path.to_str().and_then(|path| path.rsplit_once(':'))
            && !line.is_empty()
            && line.bytes().all(|byte| byte.is_ascii_digit())
            && !path.is_file()
        {
            return PathBuf::from(file);
        }
        path
    };
    if dest.starts_with("file://") {
        let path = reqwest::Url::parse(dest).ok()?.to_file_path().ok()?;
        return Some(resolve_line_suffix(path));
    }
    if dest.starts_with(['#', '?']) || dest.starts_with("//") || dest.contains("://") {
        return None;
    }
    let (path, suffix) = dest.split_once(':').unwrap_or((dest, ""));
    if path.is_empty() || (path != dest && !suffix.bytes().all(|byte| byte.is_ascii_digit())) {
        return None;
    }
    let decoded = crate::url_encoding::decode(dest, false)?;
    let expanded = paths::expand_home(&decoded);
    let primary = resolve_line_suffix(base_dir.join(&expanded));
    if primary.is_file() || base_dir == fallback_cwd {
        return Some(primary);
    }
    let fallback = resolve_line_suffix(fallback_cwd.join(&expanded));
    if fallback.is_file() {
        return Some(fallback);
    }
    Some(primary)
}

// a stable id lets chat and inbox projection share the same captured bytes.
fn capture_markdown_file(
    session: &SessionRecord,
    target: &Path,
    identity: &str,
    created_at_ms: u64,
) -> Result<Option<ExplicitShareRecord>> {
    capture_markdown_share(session, identity, created_at_ms, false, || {
        if !target.is_file() {
            return Ok(None);
        }
        let path = prepare_explicit_path(&target.to_string_lossy(), true)?;
        Ok((path.kind == ShareKind::File).then_some(path))
    })
}

pub(crate) fn capture_reply_markdown(
    session: &SessionRecord,
    seq: u64,
    created_at_ms: u64,
    markdown: String,
) -> Result<ExplicitShareRecord> {
    capture_markdown_share(
        session,
        &format!("reply:{seq}"),
        created_at_ms,
        true,
        || {
            Ok(Some(PreparedSharePath {
                original: PathBuf::from("reply.md"),
                kind: ShareKind::File,
                size: markdown.len() as u64,
                video: None,
                rewritten_markdown: Some(markdown),
            }))
        },
    )?
    .context("capture shared reply")
}

fn capture_markdown_share(
    session: &SessionRecord,
    identity: &str,
    created_at_ms: u64,
    auto_open: bool,
    prepare: impl FnOnce() -> Result<Option<PreparedSharePath>>,
) -> Result<Option<ExplicitShareRecord>> {
    let share_id = explicit_share_id("file", &session.id, identity, created_at_ms, 0);
    if let Some(record) = find_explicit_for_session(&session.id, &share_id) {
        return Ok(Some(record));
    }
    let Some(path) = prepare()? else {
        return Ok(None);
    };
    let _guard = EXPLICIT_SHARE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _file_guard = ExplicitShareFileLock::acquire()?;
    let mut records = read_session_share_records(&session.id)?;
    if let Some(record) = records.iter().find(|record| record.share_id == share_id) {
        return Ok(Some(record.clone()));
    }
    let record = explicit_path_record(
        session,
        path,
        None,
        None,
        auto_open,
        created_at_ms,
        Some(share_id),
    )?;
    records.push(record.clone());
    records.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then(a.share_id.cmp(&b.share_id))
    });
    write_session_shares(&session.id, &records)?;
    if let Err(error) = link_share_into_library(&record) {
        crate::tm_eprintln!("share library link skipped: {error:#}");
    }
    Ok(Some(record))
}

pub fn explicit_source_path(record: &ExplicitShareRecord) -> Result<PathBuf> {
    let Some(path) = record.source_path.as_deref() else {
        bail!("share {} has no local source path", record.share_id);
    };
    Ok(PathBuf::from(path))
}

pub fn resolve_explicit_child_path(
    record: &ExplicitShareRecord,
    relative_path: Option<&str>,
) -> Result<PathBuf> {
    let root = explicit_source_path(record)?;
    let root_metadata = fs::symlink_metadata(&root)
        .with_context(|| format!("stat shared root {}", root.display()))?;
    if root_metadata.file_type().is_symlink() {
        bail!("shared root was replaced by a symbolic link");
    }
    let root_canon = root
        .canonicalize()
        .with_context(|| format!("resolve {}", root.display()))?;
    if root_canon != root {
        bail!("shared root no longer resolves to its recorded path");
    }
    match record.kind {
        ShareKind::File => {
            if relative_path.is_some_and(|path| !path.trim_matches('/').is_empty()) {
                bail!("file share {} does not have child paths", record.share_id);
            }
            Ok(root_canon)
        }
        ShareKind::Folder => {
            let rel = relative_path.unwrap_or("").trim_matches('/');
            let target = if rel.is_empty() {
                root_canon.clone()
            } else {
                root_canon.join(rel)
            };
            let canon = target
                .canonicalize()
                .with_context(|| format!("resolve {}", target.display()))?;
            if !canon.starts_with(&root_canon) {
                bail!("path resolves outside shared folder");
            }
            Ok(canon)
        }
        ShareKind::Url | ShareKind::Session => {
            bail!("share {} is not file-backed", record.share_id)
        }
    }
}

pub fn read_explicit_file(
    record: &ExplicitShareRecord,
    relative_path: Option<&str>,
) -> Result<ShareFileContent> {
    let file_path = resolve_explicit_child_path(record, relative_path)?;
    if file_path.is_dir() {
        bail!("share {} path is a folder", record.share_id);
    }
    let mime_type = mime_from_extension(&file_path).to_string();
    let bytes = fs::read(&file_path).with_context(|| format!("read {}", file_path.display()))?;
    let bytes = if mime_type.starts_with("text/") || mime_type == "application/json" {
        crate::redaction::redact(&String::from_utf8_lossy(&bytes)).into_bytes()
    } else {
        bytes
    };
    Ok(ShareFileContent { mime_type, bytes })
}

pub fn read_explicit_file_chunk(
    record: &ExplicitShareRecord,
    relative_path: Option<&str>,
    offset: u64,
    max_bytes: usize,
) -> Result<ShareFileChunk> {
    let file_path = resolve_explicit_child_path(record, relative_path)?;
    if file_path.is_dir() {
        bail!("share {} path is a folder", record.share_id);
    }
    let mime_type = mime_from_extension(&file_path).to_string();

    // text/json still go through whole-file redaction before slicing so a
    // secret straddling a chunk boundary cannot leak across federation.
    if mime_type.starts_with("text/") || mime_type == "application/json" {
        let content = read_explicit_file(record, relative_path)?;
        let total_bytes = content.bytes.len() as u64;
        let start = offset.min(total_bytes) as usize;
        let end = start.saturating_add(max_bytes).min(content.bytes.len());
        return Ok(ShareFileChunk {
            mime_type: content.mime_type,
            bytes: content.bytes[start..end].to_vec(),
            offset: start as u64,
            total_bytes,
        });
    }

    let mut file =
        fs::File::open(&file_path).with_context(|| format!("read {}", file_path.display()))?;
    let total_bytes = file
        .metadata()
        .with_context(|| format!("stat {}", file_path.display()))?
        .len();
    let start = offset.min(total_bytes);
    file.seek(SeekFrom::Start(start))
        .with_context(|| format!("seek {}", file_path.display()))?;
    let to_read = ((total_bytes - start) as usize).min(max_bytes);
    let mut bytes = vec![0u8; to_read];
    if to_read > 0 {
        file.read_exact(&mut bytes)
            .with_context(|| format!("read {}", file_path.display()))?;
    }
    Ok(ShareFileChunk {
        mime_type,
        bytes,
        offset: start,
        total_bytes,
    })
}

pub fn scan_explicit_folder(
    record: &ExplicitShareRecord,
    relative_prefix: &str,
) -> Result<Vec<ShareItem>> {
    if record.kind != ShareKind::Folder {
        bail!("share {} is not a folder", record.share_id);
    }
    let root = resolve_explicit_child_path(record, Some(relative_prefix))?;
    let mut items = scan_directory_with_prefix(&root, relative_prefix)?;
    for item in &mut items {
        item.project_id = record.project_id.clone();
        item.session_id = Some(record.session_id.clone());
        item.auto_open = false;
    }
    Ok(items)
}

fn explicit_url_record(
    session: &SessionRecord,
    url: &str,
    title: Option<&str>,
    caption: Option<&str>,
    auto_open: bool,
    created_at_ms: u64,
) -> Result<ExplicitShareRecord> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("parse URL {url}"))?;
    let host = parsed.host_str().unwrap_or("URL");
    let title = title
        .map(str::to_string)
        .unwrap_or_else(|| host.trim_start_matches("www.").to_string());
    Ok(ExplicitShareRecord {
        pending_attachment: None,
        share_id: explicit_share_id(
            "url",
            &session.id,
            parsed.as_str(),
            created_at_ms,
            rand::random(),
        ),
        kind: ShareKind::Url,
        title,
        subtitle: Some(parsed.as_str().to_string()),
        caption: caption.map(str::to_string),
        path: None,
        url: Some(parsed.as_str().to_string()),
        mime_type: None,
        image_dimensions: None,
        project_id: session.project_id.clone(),
        session_id: session.id.clone(),
        scope: session.scope.clone(),
        machine_id: crate::machine::this_machine_id().or_else(|| session.machine_id.clone()),
        source_path: None,
        created_at_ms,
        auto_open,
    })
}

/// The share inbox is for people. Raw json, logs and archives are agent data;
/// they belong in `tm finish --handoff` or the task body. Prepared plaintext
/// (.txt, .md), images, video and PDFs stay shareable.
fn reject_raw_data_file(path: &Path) -> Result<()> {
    const RAW_DATA_EXTENSIONS: &[&str] = &[
        "json", "jsonl", "ndjson", "log", "zip", "tar", "tgz", "gz", "bz2", "xz", "zst", "7z",
    ];
    let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
        return Ok(());
    };
    let extension = extension.to_ascii_lowercase();
    if RAW_DATA_EXTENSIONS.contains(&extension.as_str()) {
        bail!(
            "{} is raw data (.{extension}), not for the human share inbox; put agent data in `tm finish --handoff` or the task body, or share a prepared .md/.txt summary, image or video",
            path.display()
        );
    }
    Ok(())
}

struct PreparedSharePath {
    original: PathBuf,
    kind: ShareKind,
    size: u64,
    video: Option<(tempfile::TempDir, PathBuf)>,
    rewritten_markdown: Option<String>,
}

fn prepare_explicit_path(target: &str, prepare_video: bool) -> Result<PreparedSharePath> {
    let expanded = paths::expand_home(target);
    let input = PathBuf::from(expanded);
    let abs = if input.is_absolute() {
        input
    } else {
        std::env::current_dir()
            .context("read current directory")?
            .join(input)
    };
    let canon = abs
        .canonicalize()
        .with_context(|| format!("resolve {}", abs.display()))?;
    let metadata = fs::metadata(&canon).with_context(|| format!("stat {}", canon.display()))?;
    let kind = if metadata.is_dir() {
        ShareKind::Folder
    } else if metadata.is_file() {
        ShareKind::File
    } else {
        bail!("{} is neither a file nor a folder", canon.display());
    };
    if kind == ShareKind::File {
        // check the name the agent typed as well as the resolved one, so a
        // symlink named like a report cannot hide a log or json target.
        reject_raw_data_file(&abs)?;
        reject_raw_data_file(&canon)?;
    }
    let mime = mime_from_extension(&canon);
    let video = if prepare_video && kind == ShareKind::File && mime.starts_with("video/") {
        prepare_share_video(&canon, mime)?
    } else {
        None
    };
    let size = match &video {
        Some((_, path)) => fs::metadata(path)?.len(),
        None => metadata.len(),
    };
    Ok(PreparedSharePath {
        original: canon,
        kind,
        size,
        video,
        rewritten_markdown: None,
    })
}

fn prepare_share_video(input: &Path, mime: &str) -> Result<Option<(tempfile::TempDir, PathBuf)>> {
    use crate::commands::workflow::{ScriptRunOptions, run_bun_module};

    let script = crate::scripts::defaults_dir()?.join("lib/prepare-video.ts");
    let work = tempfile::tempdir_in(crate::home_layout::scratch_dir()?)?;
    let cwd = std::env::current_dir().context("read current directory")?;
    let output = run_bun_module(
        &script,
        None,
        serde_json::json!({ "input": input, "mimeType": mime, "outputDir": work.path() }),
        &ScriptRunOptions {
            cwd: &cwd,
            timeout: std::time::Duration::from_secs(300),
            env: &Default::default(),
            background: false,
            clean_schedule_env: false,
            scheduled_id: None,
            hook_id: None,
            hook_event: None,
            session_id: None,
        },
        None,
    )?;
    let name: Option<PathBuf> = serde_json::from_value(
        output
            .result
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("prepare video {} for sharing", input.display()))?,
    )?;
    let Some(name) = name else {
        return Ok(None);
    };
    anyhow::ensure!(
        name.file_name() == Some(name.as_os_str()),
        "share video script must return a file name"
    );
    let path = work.path().join(name);
    let output = fs::symlink_metadata(&path).context("read prepared share video")?;
    anyhow::ensure!(
        output.is_file() && output.len() > 0 && mime_from_extension(&path).starts_with("video/"),
        "share video script must produce a nonempty video file"
    );
    Ok(Some((work, path)))
}

fn explicit_path_record(
    session: &SessionRecord,
    path: PreparedSharePath,
    title: Option<&str>,
    caption: Option<&str>,
    auto_open: bool,
    created_at_ms: u64,
    stable_id: Option<String>,
) -> Result<ExplicitShareRecord> {
    let PreparedSharePath {
        original,
        kind,
        size,
        video,
        rewritten_markdown,
    } = path;
    let content = video.as_ref().map_or(original.as_path(), |(_, path)| path);
    let size = rewritten_markdown
        .as_deref()
        .map_or(size, |markdown| markdown.len() as u64);
    let display_path = match video.as_ref() {
        Some((_, path)) => display_path_for_session(
            session,
            &original.with_file_name(path.file_name().context("share has no file name")?),
        ),
        None => display_path_for_session(session, &original),
    };
    let fallback_title = content
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(display_path.as_str())
        .to_string();
    let subtitle = match kind {
        ShareKind::Folder => {
            let child_count = count_visible_children(&original);
            Some(format!(
                "{child_count} item{}",
                if child_count == 1 { "" } else { "s" }
            ))
        }
        ShareKind::File => Some(size_label(size)),
        ShareKind::Url | ShareKind::Session => None,
    };
    let mime_type = if kind == ShareKind::File {
        Some(mime_from_extension(content).to_string())
    } else {
        None
    };
    let share_id = stable_id.unwrap_or_else(|| {
        explicit_share_id(
            match kind {
                ShareKind::File => "file",
                ShareKind::Folder => "folder",
                ShareKind::Url | ShareKind::Session => unreachable!(),
            },
            &session.id,
            &original.to_string_lossy(),
            created_at_ms,
            rand::random::<u64>().max(1),
        )
    });
    // A file share is an artifact, so take its bytes now. Recording only the
    // path made the share depend on a file the sharing agent is free to delete
    // the moment its run ends, and most of them are: screenshots and reports
    // written into a scratch or `test-results` directory that the next run
    // wipes. A folder share stays a pointer because browsing one is a read of
    // a live tree.
    let source_path = match kind {
        ShareKind::File => match rewritten_markdown.as_deref() {
            Some(markdown) => capture_share_blob_bytes(&share_id, content, markdown.as_bytes())?,
            None => capture_share_blob(&share_id, content)?,
        },
        _ => original,
    };
    let image_dimensions = mime_type
        .as_deref()
        .filter(|mime| mime.starts_with("image/"))
        .and_then(|_| read_image_dimensions(&source_path));
    Ok(ExplicitShareRecord {
        pending_attachment: None,
        share_id,
        kind,
        title: title.map(str::to_string).unwrap_or(fallback_title),
        subtitle,
        caption: caption.map(str::to_string),
        path: Some(display_path),
        url: None,
        mime_type,
        image_dimensions,
        project_id: session.project_id.clone(),
        session_id: session.id.clone(),
        scope: session.scope.clone(),
        machine_id: crate::machine::this_machine_id().or_else(|| session.machine_id.clone()),
        source_path: Some(source_path.to_string_lossy().into_owned()),
        created_at_ms,
        auto_open,
    })
}

fn read_image_dimensions(path: &Path) -> Option<ShareImageDimensions> {
    let reader = ImageReader::open(path).ok()?;
    let (width, height, orientation) = if reader.format() == Some(ImageFormat::Jpeg) {
        // image's jpeg decoder buffers the entire file, even for metadata.
        let mut decoder = zune_jpeg::JpegDecoder::new(reader.into_inner());
        decoder.decode_headers().ok()?;
        let (width, height) = decoder.dimensions()?;
        let orientation = decoder
            .exif()
            .and_then(|exif| Orientation::from_exif_chunk(exif))
            .unwrap_or(Orientation::NoTransforms);
        (
            u32::try_from(width).ok()?,
            u32::try_from(height).ok()?,
            orientation,
        )
    } else {
        let mut decoder = reader.into_decoder().ok()?;
        let (width, height) = decoder.dimensions();
        (width, height, decoder.orientation().ok()?)
    };
    if width == 0 || height == 0 {
        return None;
    }
    let (width, height) = match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    };
    Some(ShareImageDimensions { width, height })
}

/// Copy a shared file into the daemon-owned blob store and return the stored
/// path. The original file name is kept so MIME inference and the download
/// name stay the same as the source. On APFS this is a clone, so it costs
/// close to nothing until the source changes or goes away.
fn capture_share_blob(share_id: &str, source: &Path) -> Result<PathBuf> {
    let file_name = source
        .file_name()
        .with_context(|| format!("{} has no file name", source.display()))?;
    let dir = paths::share_blob_dir(share_id)?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let stored = dir.join(file_name);
    fs::copy(source, &stored)
        .with_context(|| format!("capture {} for share {share_id}", source.display()))?;
    stored
        .canonicalize()
        .with_context(|| format!("resolve {}", stored.display()))
}

fn capture_share_blob_bytes(share_id: &str, source: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let file_name = source
        .file_name()
        .with_context(|| format!("{} has no file name", source.display()))?;
    let dir = paths::share_blob_dir(share_id)?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let stored = dir.join(file_name);
    fs::write(&stored, bytes)
        .with_context(|| format!("capture {} for share {share_id}", source.display()))?;
    stored
        .canonicalize()
        .with_context(|| format!("resolve {}", stored.display()))
}

/// Delete a share's captured bytes. Called when the reconcile loop retires the
/// record, so the store follows the same 30-day retention as the registry.
fn discard_share_blob(share_id: &str) {
    unlink_share_from_library(share_id);
    let Ok(dir) = paths::share_blob_dir(share_id) else {
        return;
    };
    if let Err(error) = fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::tm_eprintln!("share blob cleanup skipped {}: {error}", dir.display());
    }
}

/// The stored bytes file in a blob dir, if any. Dotfiles and partial downloads
/// are never the payload, an empty file is a failed capture rather than
/// content, and a real file name wins over the `share.bin` fallback so MIME
/// inference and the download name match the source.
pub(crate) fn nonempty_blob_file(dir: &Path) -> Option<PathBuf> {
    let mut fallback = None;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries {
        let path = entry.ok()?.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.starts_with('.') || name.ends_with(".tmp") || name.ends_with(".part") {
            continue;
        }
        if fs::metadata(&path).ok()?.len() == 0 {
            continue;
        }
        if name != "share.bin" {
            return Some(path);
        }
        fallback = Some(path);
    }
    fallback
}

/// What the serving daemon records next to bytes it hydrated from a peer. The
/// federation mirror normally supplies all of this, but the hydrated fallback
/// runs exactly when the mirror has no entry, so the blob carries what that
/// branch needs to authorize and type the response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct HydratedShareOwner {
    pub session_id: String,
    pub mime_type: String,
}

const HYDRATED_OWNER_FILE: &str = ".owner.json";

/// Bytes for a remote share this daemon fetched through federation and kept.
/// `session_id`/`mime_type` are `None` for blobs `tm share get` wrote before
/// the sidecar existed; those still serve while the mirror is up (it carries
/// the same metadata) but cannot authorize a mirror-miss fallback.
pub(crate) struct HydratedShareBytes {
    pub bytes: Vec<u8>,
    pub mime_type: Option<String>,
    pub session_id: Option<String>,
}

/// File name for hydrated root bytes: the advertised base name when it has
/// one, so inference and the download name match the source. Same layout
/// `tm share get` writes, so either path can serve the other's bytes.
pub(crate) fn hydrated_blob_file_name(item_path: Option<&str>) -> String {
    item_path
        .and_then(|path| Path::new(path).file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("share.bin")
        .to_string()
}

/// Keep a copy of a remote share's bytes after a successful federation fetch,
/// so later views survive the owning peer going slow or offline. The write is
/// atomic: readers only ever see complete bytes. Only file shares hydrate;
/// folders stay live-tree reads and never take this path.
pub(crate) fn store_hydrated_share_blob(
    share_id: &str,
    item_path: Option<&str>,
    mime_type: &str,
    session_id: &str,
    bytes: &[u8],
) -> Result<()> {
    let dir = paths::share_blob_dir(share_id)?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let staging = dir.join(format!(
        ".tmp-{}-{:x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::write(&staging, bytes)
        .with_context(|| format!("stage hydrated bytes for share {share_id}"))?;
    let stored = dir.join(hydrated_blob_file_name(item_path));
    fs::rename(&staging, &stored)
        .with_context(|| format!("store hydrated bytes for share {share_id}"))?;
    // One payload per dir: a differently-named sibling (e.g. `share.bin` from
    // `tm share get`) would otherwise rot next to the canonical file.
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path == stored || !path.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            let _ = fs::remove_file(&path);
        }
    }
    let owner = HydratedShareOwner {
        session_id: session_id.to_string(),
        mime_type: mime_type.to_string(),
    };
    fs::write(
        dir.join(HYDRATED_OWNER_FILE),
        serde_json::to_vec(&owner).context("encode hydrated share owner")?,
    )
    .with_context(|| format!("store hydrated owner for share {share_id}"))?;
    Ok(())
}

/// Read back bytes `store_hydrated_share_blob` (or `tm share get`) kept. A
/// copy expires with the owner's own retention window; every served read
/// re-arms the configured idle window.
pub(crate) fn read_hydrated_share_blob(share_id: &str) -> Option<HydratedShareBytes> {
    let dir = paths::share_blob_dir(share_id).ok()?;
    let file = nonempty_blob_file(&dir)?;
    if let Some(retention_ms) = completed_share_retention_ms()
        && fs::metadata(&file)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > std::time::Duration::from_millis(retention_ms))
    {
        let _ = fs::remove_file(&file);
        if nonempty_blob_file(&dir).is_none() {
            let _ = fs::remove_file(dir.join(HYDRATED_OWNER_FILE));
        }
        return None;
    }
    let _ = fs::File::open(&file).and_then(|open| open.set_modified(SystemTime::now()));
    let bytes = fs::read(&file).ok()?;
    let owner: Option<HydratedShareOwner> = fs::read(dir.join(HYDRATED_OWNER_FILE))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok());
    Some(HydratedShareBytes {
        bytes,
        mime_type: owner.as_ref().map(|meta| meta.mime_type.clone()),
        session_id: owner.map(|meta| meta.session_id),
    })
}

const LIBRARY_INDEX_FILE: &str = ".index.json";

#[derive(Debug, Default, Serialize, Deserialize)]
struct LibraryIndex {
    #[serde(default)]
    files: BTreeMap<String, String>,
}

/// Rebuild the Finder library from local explicit shares and return its path.
/// Local file shares are linked (no extra copy). URL shares become `.webloc`
/// files. Remote bodies are not downloaded.
pub fn rebuild_share_library() -> Result<PathBuf> {
    let shares = read_all_explicit();
    rebuild_share_library_from(&shares)
}

pub fn share_library_path() -> Result<PathBuf> {
    paths::share_library_dir()
}

fn rebuild_share_library_from(shares: &[ExplicitShareRecord]) -> Result<PathBuf> {
    let dir = paths::share_library_dir()?;
    update_library_index(&dir, |index| {
        rebuild_library_index(&dir, index, shares);
        Ok(())
    })?;
    Ok(dir)
}

fn rebuild_library_index(dir: &Path, index: &mut LibraryIndex, shares: &[ExplicitShareRecord]) {
    let keep: HashSet<&str> = shares.iter().map(|share| share.share_id.as_str()).collect();
    let stale: Vec<String> = index
        .files
        .keys()
        .filter(|share_id| !keep.contains(share_id.as_str()))
        .cloned()
        .collect();
    for share_id in stale {
        remove_library_file(dir, index, &share_id);
    }
    for share in shares {
        if matches!(share.kind, ShareKind::Session) {
            continue;
        }
        if let Err(error) = link_share_into_library_at(dir, index, share) {
            crate::tm_eprintln!("share library skipped {}: {error:#}", share.share_id);
        }
    }
}

fn link_share_into_library(record: &ExplicitShareRecord) -> Result<PathBuf> {
    let dir = paths::share_library_dir()?;
    update_library_index(&dir, |index| {
        link_share_into_library_at(&dir, index, record)
    })
}

/// Put a captured file into the Finder library under `share_id`. Remote
/// hydrates use this after the bytes land in the blob store.
pub fn link_captured_file_into_library(
    share_id: &str,
    title: &str,
    created_at_ms: u64,
    source: &Path,
) -> Result<PathBuf> {
    let record = ExplicitShareRecord {
        pending_attachment: None,
        share_id: share_id.to_string(),
        kind: ShareKind::File,
        title: title.to_string(),
        subtitle: None,
        caption: None,
        path: source
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string),
        url: None,
        mime_type: None,
        image_dimensions: None,
        project_id: None,
        session_id: String::new(),
        scope: String::new(),
        machine_id: None,
        source_path: Some(source.to_string_lossy().into_owned()),
        created_at_ms,
        auto_open: false,
    };
    link_share_into_library(&record)
}

fn unlink_share_from_library(share_id: &str) {
    let Ok(dir) = paths::share_library_dir() else {
        return;
    };
    if let Err(error) = update_library_index(&dir, |index| {
        remove_library_file(&dir, index, share_id);
        Ok(())
    }) {
        crate::tm_eprintln!("share library index skipped: {error:#}");
    }
}

fn link_share_into_library_at(
    dir: &Path,
    index: &mut LibraryIndex,
    record: &ExplicitShareRecord,
) -> Result<PathBuf> {
    if let Some(existing) = index.files.get(&record.share_id) {
        let path = dir.join(existing);
        if library_entry_matches(record, &path) {
            return Ok(path);
        }
        remove_library_file(dir, index, &record.share_id);
    }
    let name = unique_library_filename(dir, record);
    let dest = dir.join(&name);
    match record.kind {
        ShareKind::File => link_local_file(record, &dest)?,
        ShareKind::Folder => link_local_folder(record, &dest)?,
        ShareKind::Url => {
            let url = record.url.as_deref().context("url share has no url")?;
            write_webloc(&dest, url)?;
        }
        ShareKind::Session => {
            bail!("session shares are not copied into the library");
        }
    }
    set_library_mtime(&dest, record.created_at_ms);
    index.files.insert(record.share_id.clone(), name);
    Ok(dest)
}

fn library_entry_matches(record: &ExplicitShareRecord, path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    match record.kind {
        ShareKind::File => {
            let Some(source) = record.source_path.as_deref() else {
                return false;
            };
            same_file(Path::new(source), path)
        }
        ShareKind::Folder => meta.file_type().is_symlink(),
        ShareKind::Url => {
            meta.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("webloc")
        }
        ShareKind::Session => false,
    }
}

fn same_file(left: &Path, right: &Path) -> bool {
    let Ok(left_meta) = fs::metadata(left) else {
        return false;
    };
    let Ok(right_meta) = fs::metadata(right) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        left_meta.dev() == right_meta.dev() && left_meta.ino() == right_meta.ino()
    }
    #[cfg(not(unix))]
    {
        left_meta.len() == right_meta.len()
            && left_meta.modified().ok() == right_meta.modified().ok()
    }
}

fn link_local_file(record: &ExplicitShareRecord, dest: &Path) -> Result<()> {
    let source = explicit_source_path(record)?;
    if dest.exists() {
        fs::remove_file(dest).with_context(|| format!("replace {}", dest.display()))?;
    }
    match fs::hard_link(&source, dest) {
        Ok(()) => Ok(()),
        Err(_) => {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&source, dest)
                    .with_context(|| format!("link {} -> {}", dest.display(), source.display()))
            }
            #[cfg(not(unix))]
            {
                fs::copy(&source, dest)
                    .map(|_| ())
                    .with_context(|| format!("copy {} -> {}", source.display(), dest.display()))
            }
        }
    }
}

fn link_local_folder(record: &ExplicitShareRecord, dest: &Path) -> Result<()> {
    let source = explicit_source_path(record)?;
    if dest.symlink_metadata().is_ok() {
        fs::remove_file(dest).or_else(|_| fs::remove_dir(dest)).ok();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&source, dest)
            .with_context(|| format!("link {} -> {}", dest.display(), source.display()))
    }
    #[cfg(not(unix))]
    {
        bail!("folder library links are unsupported on this platform")
    }
}

fn write_webloc(path: &Path, url: &str) -> Result<()> {
    let escaped = xml_escape(url);
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>URL</key>
	<string>{escaped}</string>
</dict>
</plist>
"#
    );
    fs::write(path, body).with_context(|| format!("write {}", path.display()))
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn set_library_mtime(path: &Path, created_at_ms: u64) {
    let time = UNIX_EPOCH + Duration::from_millis(created_at_ms);
    if let Ok(file) = fs::File::open(path) {
        let _ = file.set_modified(time);
    }
}

fn unique_library_filename(dir: &Path, record: &ExplicitShareRecord) -> String {
    let mut name = library_filename(record);
    if !dir.join(&name).exists() {
        return name;
    }
    let (stem, ext) = split_filename_ext(&name);
    let suffix = share_id_suffix(&record.share_id);
    name = if ext.is_empty() {
        format!("{stem} {suffix}")
    } else {
        format!("{stem} {suffix}.{ext}")
    };
    name
}

fn library_filename(record: &ExplicitShareRecord) -> String {
    let stamp = library_stamp(record.created_at_ms);
    let base = match record.kind {
        ShareKind::Url => format!("{}.webloc", sanitize_library_component(&record.title)),
        ShareKind::File | ShareKind::Folder | ShareKind::Session => record
            .source_path
            .as_deref()
            .and_then(|path| Path::new(path).file_name())
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(sanitize_library_component)
            .unwrap_or_else(|| sanitize_library_component(&record.title)),
    };
    format!("{stamp} {base}")
}

fn library_stamp(created_at_ms: u64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(created_at_ms as i64)
        .single()
        .map(|time| time.format("%Y-%m-%d %H%M%S").to_string())
        .unwrap_or_else(|| created_at_ms.to_string())
}

fn sanitize_library_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '/' | '\\' | ':' | '\n' | '\r' | '\0') {
            out.push('-');
        } else {
            out.push(ch);
        }
        if out.len() >= 80 {
            break;
        }
    }
    let trimmed = out.trim().trim_matches('.');
    if trimmed.is_empty() {
        "share".to_string()
    } else {
        trimmed.to_string()
    }
}

fn split_filename_ext(name: &str) -> (String, String) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && !ext.contains(' ') => {
            (stem.to_string(), ext.to_string())
        }
        _ => (name.to_string(), String::new()),
    }
}

fn share_id_suffix(share_id: &str) -> String {
    share_id
        .rsplit('-')
        .next()
        .filter(|part| part.len() >= 4)
        .map(|part| part.chars().take(8).collect())
        .unwrap_or_else(|| share_id.chars().rev().take(8).collect())
}

fn remove_library_file(dir: &Path, index: &mut LibraryIndex, share_id: &str) {
    if let Some(name) = index.files.remove(share_id) {
        let path = dir.join(name);
        if path.symlink_metadata().is_ok() {
            let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir(&path));
        }
    }
}

fn read_library_index(dir: &Path) -> LibraryIndex {
    let path = dir.join(LIBRARY_INDEX_FILE);
    fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Read, change, and write the library index under an exclusive lock.
/// Concurrent `tm get`/share calls each rewrote it through one shared temp
/// name, so one rename lost its file (os error 2) and the other's changes
/// could vanish between read and write.
fn update_library_index<T>(
    dir: &Path,
    change: impl FnOnce(&mut LibraryIndex) -> Result<T>,
) -> Result<T> {
    let lock_path = dir.join(".index.lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    crate::accounts::lock_exclusive(&lock)
        .with_context(|| format!("lock {}", lock_path.display()))?;
    let mut index = read_library_index(dir);
    let result = change(&mut index)?;
    write_library_index(dir, &index)?;
    Ok(result)
}

fn write_library_index(dir: &Path, index: &LibraryIndex) -> Result<()> {
    let path = dir.join(LIBRARY_INDEX_FILE);
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(index).context("serialize share library index")?;
    fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("rename into {}", path.display()))
}

/// Parse the kind, session ID, and timestamp from an explicit share ID.
/// Returns `Some((kind, session_id, created_at_ms))` if valid.
pub fn parse_explicit_share_id(share_id: &str) -> Option<(ShareKind, String, u64)> {
    let mut parts = share_id.rsplitn(4, '-');
    let nonce = parts.next()?;
    let time = parts.next()?;
    let hash = parts.next()?;
    let rest = parts.next()?;
    if !is_lower_hex(nonce) || !is_lower_hex(time) || !is_lower_hex(hash) {
        return None;
    }
    let (kind, session_id) = if let Some(session_id) = rest.strip_prefix("share-file-") {
        (ShareKind::File, session_id)
    } else if let Some(session_id) = rest.strip_prefix("share-folder-") {
        (ShareKind::Folder, session_id)
    } else if let Some(session_id) = rest.strip_prefix("share-url-") {
        (ShareKind::Url, session_id)
    } else {
        let session_id = rest.strip_prefix("share-session-")?;
        (ShareKind::Session, session_id)
    };
    if session_id.is_empty() {
        return None;
    }
    let created_at_ms = u64::from_str_radix(time, 16).ok()?;
    Some((kind, session_id.to_string(), created_at_ms))
}

/// Explicit `tm share` ids carry a trailing hash, timestamp, and nonce. Derived
/// workspace, site, and session rows in `/api/share` do not.
pub fn is_explicit_share_id(share_id: &str) -> bool {
    parse_explicit_share_id(share_id).is_some()
}

fn is_lower_hex(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn display_path_for_session(session: &SessionRecord, canon: &Path) -> String {
    let cwd = Path::new(&session.cwd);
    if let Ok(cwd_canon) = cwd.canonicalize()
        && let Ok(rel) = canon.strip_prefix(&cwd_canon)
    {
        let rel = rel.to_string_lossy();
        if !rel.is_empty() {
            return rel.to_string();
        }
    }
    canon.to_string_lossy().into_owned()
}

fn is_http_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

fn localhost_url_for_port_target(target: &str) -> Option<String> {
    if Path::new(target).exists() {
        return None;
    }
    parse_share_port(target).map(|port| {
        // an https-only dev server answers nothing in plaintext, so probe the
        // scheme instead of guessing http: the share URL feeds both the phone
        // and the backing site's proxy dial.
        let scheme = if crate::local_servers::speaks_tls(port) {
            "https"
        } else {
            "http"
        };
        format!("{scheme}://localhost:{port}")
    })
}

fn parse_share_port(target: &str) -> Option<u16> {
    let target = target.trim();
    if let Some(port) = parse_bare_port(target) {
        return Some(port);
    }
    if let Some(rest) = target.strip_prefix(':') {
        return parse_bare_port(rest);
    }
    for prefix in ["localhost:", "127.0.0.1:"] {
        if let Some(rest) = target.strip_prefix(prefix)
            && !rest.contains('/')
            && !rest.contains('?')
        {
            return parse_bare_port(rest);
        }
    }
    None
}

fn parse_bare_port(value: &str) -> Option<u16> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port: u16 = value.parse().ok()?;
    (port > 0).then_some(port)
}

pub(crate) fn size_label(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    }
}

fn explicit_share_id(
    kind: &str,
    session_id: &str,
    value: &str,
    created_at_ms: u64,
    event_nonce: u64,
) -> String {
    format!(
        "share-{kind}-{}-{}-{created_at_ms:x}-{event_nonce:x}",
        share_id_component(session_id),
        stable_hash_hex(value)
    )
}

fn next_explicit_share_created_at(latest: Option<u64>, now: u64) -> u64 {
    latest
        .map(|timestamp| timestamp.saturating_add(1))
        .unwrap_or(now)
        .max(now)
}

fn stable_hash_hex(value: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in value.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn write_session_shares(session_id: &str, shares: &[ExplicitShareRecord]) -> Result<()> {
    let path = paths::share_record_path(session_id)?;
    write_shares_at(&path, shares)
}

fn write_shares_at(path: &Path, shares: &[ExplicitShareRecord]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(shares).context("serialize shares")?;
    fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("rename into {}", path.display()))?;
    Ok(())
}

/// Build the unified `/api/share` view: site URLs + workspace files +
/// live sessions.
///
/// `workspace_cwds` maps `project_id → cwd` for projects whose files should
/// be included (typically the "current" workspace and any session-bound ones).
/// `sessions` are live records shown as cross-link session share items.
pub fn build_share_view(
    sites: &[SiteRecord],
    explicit_shares: &[ExplicitShareRecord],
    workspace_cwds: &[(String, PathBuf)], // (project_id, cwd)
    sessions: &[SessionRecord],
    _now_ms: u64,
) -> Vec<ShareItem> {
    let mut items = Vec::new();
    let mut explicit_url_keys = HashSet::new();

    // 1. Explicit agent shares created by `tm share`.
    for share in explicit_shares {
        if share.kind == ShareKind::Url
            && let Some(url) = share.url.as_deref()
        {
            explicit_url_keys.insert(format!("{}\0{}", share.session_id, url));
        }
        items.push(share.as_item());
    }

    // 2. Sites as URL share items. When `tm share <localhost-url>`
    // registered a backing site for proxying, prefer the explicit share item
    // and suppress this derived duplicate.
    for site in sites {
        if explicit_url_keys.contains(&format!("{}\0{}", site.session_id, site.url)) {
            continue;
        }
        items.push(ShareItem {
            share_id: format!("share-url-{}", site.site_id),
            kind: ShareKind::Url,
            title: site.title.clone(),
            subtitle: Some(site.url.clone()),
            path: None,
            url: Some(site.url.clone()),
            mime_type: None,
            image_dimensions: None,
            project_id: site.project_id.clone(),
            session_id: Some(site.session_id.clone()),
            machine_id: site
                .machine_id
                .clone()
                .or_else(crate::machine::this_machine_id),
            created_at_ms: site.exposed_at_ms,
            auto_open: false,
        });
    }

    // 3. Workspace files (shallow — top-level items only; folders are
    //    navigated into via `/api/share/workspace/{project_id}?path=...`).
    for (project_id, cwd) in workspace_cwds {
        let Ok(scanned) = scan_workspace_directory(cwd, project_id, "") else {
            continue;
        };
        items.extend(scanned);
    }

    // 4. Live sessions as Session share items.
    for session in sessions {
        let title = session.title.as_deref().unwrap_or(&session.id).to_string();
        items.push(ShareItem {
            share_id: format!("share-session-{}", session.id),
            kind: ShareKind::Session,
            title,
            subtitle: Some(format!(
                "{} · {}",
                session.harness.as_str(),
                session.command.join(" ")
            )),
            path: None,
            url: None,
            mime_type: None,
            image_dimensions: None,
            project_id: session.project_id.clone(),
            session_id: Some(session.id.clone()),
            machine_id: session
                .machine_id
                .clone()
                .or_else(crate::machine::this_machine_id),
            created_at_ms: session.started_at_ms,
            auto_open: false,
        });
    }

    // Sort by kind group, then case-insensitive title.
    items.sort_by(|a, b| {
        let ak = a.kind_sort_key();
        let bk = b.kind_sort_key();
        ak.cmp(&bk)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    items
}

impl ShareItem {
    fn kind_sort_key(&self) -> u8 {
        match self.kind {
            ShareKind::Url => 0,
            ShareKind::Session => 1,
            ShareKind::Folder => 2,
            ShareKind::File => 3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_exited_session(home: &Path, session_id: &str, exited_at_ms: u64) -> Result<()> {
        let path = crate::paths::archived_record_path("team-machine", session_id)?;
        fs::create_dir_all(path.parent().expect("archive parent"))?;
        fs::write(
            path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": session_id,
                "pid": 999_999,
                "command": ["codex"],
                "cwd": home,
                "scope": "team-machine",
                "harness": "codex",
                "state": "exited",
                "started_at_ms": 1,
                "last_state_change_ms": exited_at_ms,
                "socket_path": "/tmp/ended.sock",
                "pty_log_path": "/tmp/ended.pty",
                "events_path": "/tmp/ended.events.jsonl",
                "summary_path": "/tmp/ended.md",
                "exited_at_ms": exited_at_ms,
            }))?,
        )?;
        Ok(())
    }

    #[test]
    fn share_library_links_captured_files_without_copying_bytes() -> Result<()> {
        let (_env, dir) = crate::test_env::EnvGuard::temp_state_home();
        let result = (|| -> Result<()> {
            let session_id = "ab-share-library";
            write_exited_session(&dir, session_id, events::now_ms())?;
            let source_path = dir.join("shot.webp");
            image::RgbImage::new(64, 32).save(&source_path)?;
            let record = add_explicit_share_for_session(
                &crate::session::load_record(session_id)?,
                &source_path.to_string_lossy(),
                Some("shot"),
                Some("look at this"),
                false,
            )?;
            assert_eq!(record.caption.as_deref(), Some("look at this"));
            let dimensions = Some(ShareImageDimensions {
                width: 64,
                height: 32,
            });
            assert_eq!(
                list_explicit_for_session(session_id)[0].image_dimensions,
                dimensions
            );
            assert_eq!(record.as_item().image_dimensions, dimensions);
            let library = rebuild_share_library()?;
            let linked = fs::read_dir(&library)?
                .flatten()
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with("shot.webp"))
                })
                .context("library file")?;
            assert_eq!(fs::read(&linked)?, fs::read(&source_path)?);
            assert!(same_file(
                Path::new(record.source_path.as_ref().unwrap()),
                &linked
            ));
            Ok(())
        })();
        result
    }

    /// `tm share <url> --session <a session on another machine>` writes a
    /// record this machine cannot resolve a session for. It used to be retired
    /// on the next reconcile pass, seconds after it was made.
    #[cfg(unix)]
    #[test]
    fn share_for_an_unresolvable_session_is_not_retired() -> Result<()> {
        let (_env, _dir) = crate::test_env::EnvGuard::temp_state_home();
        let retention_ms = 2_592_000_000;
        let config = crate::paths::config_dir()?;
        fs::create_dir_all(&config)?;
        fs::write(
            config.join("defaults.yaml"),
            format!("inbox: {{completed_share_retention_ms: {retention_ms}}}\n"),
        )?;
        let result = (|| -> Result<_> {
            let now_ms = events::now_ms();
            let peer_session = "ab-peer-session";
            let fresh = ExplicitShareRecord {
                pending_attachment: None,
                share_id: "share-url-ab-peer-live".into(),
                kind: ShareKind::Url,
                title: "peer dev server".into(),
                subtitle: None,
                caption: None,
                path: None,
                url: Some("http://localhost:4280".into()),
                mime_type: None,
                image_dimensions: None,
                project_id: None,
                session_id: peer_session.into(),
                scope: "team-machine".into(),
                machine_id: Some("mc-local".into()),
                source_path: None,
                created_at_ms: now_ms - 1_000,
                auto_open: true,
            };
            let mut ancient = fresh.clone();
            ancient.share_id = "share-url-ab-peer-ancient".into();
            ancient.created_at_ms = now_ms - retention_ms - 1;
            write_session_shares(peer_session, &[ancient, fresh.clone()])?;
            let visible = reconcile_explicit_at(now_ms)?;
            assert_eq!(read_explicit_for_session(peer_session)?, visible);
            Ok((fresh, visible))
        })();
        let (fresh, visible) = result?;
        assert_eq!(
            visible,
            vec![fresh],
            "a url share addressed to a session this machine cannot see must \
             survive, and one past the durable window must not"
        );
        Ok(())
    }

    #[test]
    fn share_reads_confine_private_paths_and_exclude_raw_data() {
        {
            let root = tempfile::tempdir().expect("root");
            let home = root.path().join("Users").join("test");
            let project = home.join("src").join("project");
            let state = home.join(".team-machine").join("coordinator");
            for path in [
                &home,
                &home.join("Library"),
                &home.join("Pictures"),
                &project,
                &state,
            ] {
                std::fs::create_dir_all(path).expect("create root fixture");
            }

            assert!(canonical_implicit_workspace_root(&home, Some(&home)).is_none());
            assert!(
                canonical_implicit_workspace_root(home.parent().unwrap(), Some(&home)).is_none()
            );
            assert!(
                canonical_implicit_workspace_root(&home.join("Library"), Some(&home)).is_none()
            );
            assert!(
                canonical_implicit_workspace_root(&home.join("Pictures"), Some(&home)).is_none()
            );
            assert_eq!(
                canonical_implicit_workspace_root(&project, Some(&home)),
                project.canonicalize().ok()
            );
            assert_eq!(
                canonical_implicit_workspace_root(&state, Some(&home)),
                state.canonicalize().ok()
            );
        }

        {
            let dir = tempfile::tempdir().expect("tempdir");
            // `add_explicit_share` records the canonicalized source path, and the
            // reader refuses a root that no longer resolves to what was recorded.
            // A macOS temp dir sits under a symlinked `/var`, so a fixture that
            // stores the raw path is not a record production could ever write.
            let shared = dir.path().join("shared");
            std::fs::create_dir(&shared).expect("shared dir");
            let shared = shared.canonicalize().expect("canonical shared dir");
            std::fs::write(shared.join("proof.md"), "# participant proof\n").expect("proof");
            std::fs::write(dir.path().join("secret.md"), "outside\n").expect("secret");
            let record = ExplicitShareRecord {
                pending_attachment: None,
                share_id: "share-folder-ab-peer-proof".into(),
                kind: ShareKind::Folder,
                title: "proof".into(),
                subtitle: None,
                caption: None,
                path: Some("shared".into()),
                url: None,
                mime_type: None,
                image_dimensions: None,
                project_id: Some("proj-peer".into()),
                session_id: "ab-peer".into(),
                scope: "peer".into(),
                machine_id: Some("mc-peer".into()),
                source_path: Some(shared.to_string_lossy().into_owned()),
                created_at_ms: 1,
                auto_open: true,
            };

            let content = read_explicit_file(&record, Some("proof.md")).expect("read child");
            assert_eq!(content.mime_type, "text/markdown");
            assert_eq!(content.bytes, b"# participant proof\n");

            let error = read_explicit_file(&record, Some("../secret.md")).unwrap_err();
            assert!(error.to_string().contains("outside shared folder"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn implicit_directory_scan_does_not_follow_symlinks() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("root");
        let workspace = root.path().join("workspace");
        let outside = root.path().join("outside");
        std::fs::create_dir(&workspace).expect("workspace");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::write(outside.join("private.txt"), "private").expect("private file");
        symlink(&outside, workspace.join("linked-private")).expect("directory symlink");
        symlink(
            outside.join("private.txt"),
            workspace.join("linked-private.txt"),
        )
        .expect("file symlink");

        let items = scan_directory_with_prefix(&workspace, "").expect("scan workspace");
        assert!(items.is_empty());
    }

    fn with_temp_home<T>(run: impl FnOnce() -> T) -> T {
        let (_env, _dir) = crate::test_env::EnvGuard::temp_state_home();
        let result = run();
        result
    }

    #[test]
    fn raw_data_files_are_rejected_for_any_case_and_symlink_name() -> Result<()> {
        for name in [
            "a.json",
            "A.JSON",
            "run.log",
            "evidence.tar.gz",
            "x.Zip",
            "e.jsonl",
        ] {
            assert!(reject_raw_data_file(Path::new(name)).is_err(), "{name}");
        }
        for name in [
            "notes.md",
            "notes.txt",
            "shot.png",
            "demo.mp4",
            "r.pdf",
            "noext",
        ] {
            assert!(reject_raw_data_file(Path::new(name)).is_ok(), "{name}");
        }
        Ok(())
    }

    #[test]
    fn explicit_markdown_share_captures_local_images_and_rewrites_links() -> Result<()> {
        with_temp_home(|| {
            let work = tempfile::tempdir()?;
            let session_dir = work.path().join("repo");
            let doc_dir = work.path().join("notes");
            let visuals_dir = doc_dir.join("visuals");
            fs::create_dir_all(&session_dir)?;
            fs::create_dir_all(&visuals_dir)?;

            // valid 1x1 PNG so image dimension extraction runs too
            let mut png = Vec::new();
            image::RgbaImage::from_pixel(2, 3, image::Rgba([255, 0, 0, 255]))
                .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)?;
            let abs_img = work.path().join("abs-capture.png");
            let rel_img = visuals_dir.join("rel-capture.png");
            fs::write(&abs_img, &png)?;
            fs::write(&rel_img, &png)?;

            let md_path = doc_dir.join("update.md");
            fs::write(
                &md_path,
                format!(
                    "# Update\n\n![Abs capture]({})\n\n![Rel capture](visuals/rel-capture.png)\n\n![Remote](https://example.com/a.png)\n",
                    abs_img.display()
                ),
            )?;

            let session: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "s-md-test",
                "pid": 999_999,
                "command": ["codex"],
                "cwd": session_dir,
                "scope": "test",
                "harness": "codex",
                "state": "idle",
                "started_at_ms": 1,
                "last_state_change_ms": 1,
                "socket_path": "/tmp/md-test.sock",
                "pty_log_path": "/tmp/md-test.pty",
                "events_path": "/tmp/md-test.events.jsonl",
                "summary_path": "/tmp/md-test.md",
            }))?;

            let caption = format!("See ![Inline]({})", abs_img.display());
            let shared = add_explicit_share_for_session(
                &session,
                &md_path.to_string_lossy(),
                Some("Visual update"),
                Some(&caption),
                true,
            )?;

            crate::commands::share::post_to_inbox(&shared, &session, true);
            let inbox_item = crate::inbox::list()
                .into_iter()
                .next()
                .context("missing share delivery")?;
            let payload = inbox_item.payload.context("missing share payload")?;
            assert_eq!(payload.share_id.as_deref(), Some(shared.share_id.as_str()));
            let inbox_images = payload.images;
            assert_eq!(inbox_images.len(), 1);
            assert_eq!(
                inbox_item.body,
                format!("See ![Inline](tm-share://{})", inbox_images[0].share_id)
            );

            // remove original sources to prove both the markdown and images were captured into share-blobs
            fs::remove_file(&abs_img)?;
            fs::remove_file(&rel_img)?;
            fs::remove_file(&md_path)?;

            let content = read_explicit_file(&shared, None)?;
            assert_eq!(content.mime_type, "text/markdown");
            let body = String::from_utf8(content.bytes)?;
            assert!(
                !body.contains(&abs_img.to_string_lossy().to_string()),
                "raw absolute path should be rewritten: {body}"
            );
            assert!(
                !body.contains("visuals/rel-capture.png"),
                "relative image path should be rewritten: {body}"
            );
            assert!(body.contains("![Remote](https://example.com/a.png)"));

            let session_shares = list_explicit_for_session(&session.id);
            let child_images: Vec<_> = session_shares
                .iter()
                .filter(|record| record.is_markdown_attachment())
                .collect();
            assert_eq!(
                child_images.len(),
                3,
                "expected two file-share images plus one inbox image"
            );
            let mut matched_in_doc = 0;
            for child in &child_images {
                if body.contains(&format!("(tm-share://{})", child.share_id)) {
                    matched_in_doc += 1;
                }
                assert_eq!(child.mime_type.as_deref(), Some("image/png"));
                assert_eq!(
                    child.image_dimensions,
                    Some(ShareImageDimensions {
                        width: 2,
                        height: 3
                    })
                );
                let bytes = read_explicit_file(child, None)?;
                assert_eq!(bytes.bytes, png);
            }
            assert_eq!(
                matched_in_doc, 2,
                "rewritten markdown should reference both captured images: {body}"
            );
            Ok(())
        })
    }
}
