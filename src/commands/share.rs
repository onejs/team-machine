//! Publish text or an attachment through `tm share`, with an optional question.
//!
//! `tm share open` with no id opens the local share folder in Finder. That
//! folder links captured local files and writes URL weblocs; it does not
//! download peer-hosted bodies until `tm share open <id>`.
//!
//! `tm share --watch` has no UI: it polls for new explicit shares, downloads
//! each through the same path as `tm share open <id>`, and opens it natively.

use std::collections::HashSet;
use std::process::Command;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::authorization;
use crate::cli::ShareRequest;
use crate::commands::federated::DaemonClient;
use crate::session;
use crate::share;
use crate::sites;

pub fn run(request: ShareRequest) -> Result<i32> {
    match request {
        ShareRequest::Create {
            session,
            target,
            title,
            message,
            question,
            options,
            thread,
            timeout,
            no_wait,
            json,
        } => create(ShareCreate {
            session,
            target,
            title,
            message,
            question,
            options,
            thread,
            timeout,
            no_wait,
            json,
        }),
        ShareRequest::List { limit, json } => list(limit, json),
        ShareRequest::Show { share_id, json } => show(share_id.as_deref(), json),
        ShareRequest::Open { share_id } => open(share_id.as_deref()),
        ShareRequest::Get { share_id } => get(&share_id),
        ShareRequest::Watch => watch(),
    }
}

const WATCH_INTERVAL: Duration = Duration::from_secs(1);

fn watch() -> Result<i32> {
    let rows = catalog();
    let mut seen: HashSet<String> = rows.iter().map(|row| row.share_id.clone()).collect();
    eprintln!("watching shares ({} already known)", seen.len());
    loop {
        thread::sleep(WATCH_INTERVAL);
        let rows = catalog();
        for id in unseen_share_ids(&seen, &rows) {
            seen.insert(id.clone());
            let Some(row) = rows.iter().find(|row| row.share_id == id) else {
                continue;
            };
            match open_row(row) {
                Ok(target) => eprintln!("opened {} -> {target}", row.title),
                Err(error) => eprintln!("failed {}: {error:#}", row.title),
            }
        }
    }
}

fn unseen_share_ids(seen: &HashSet<String>, rows: &[ShareRow]) -> Vec<String> {
    let mut fresh: Vec<String> = rows
        .iter()
        .filter(|row| !seen.contains(&row.share_id))
        .map(|row| row.share_id.clone())
        .collect();
    // catalog is newest-first; open in the order they arrived
    fresh.reverse();
    fresh
}

/// Resolve the target session: an explicit `--session`, else the calling
/// agent's own `$TM_SESSION`.
pub(crate) fn resolve_session(explicit: Option<String>) -> Result<String> {
    let id = match explicit {
        Some(id) => id,
        None => authorization::current_session().context(
            "no TM_SESSION in env — run inside a wrapped session or pass --session <id>",
        )?,
    };
    // attaching is operational: an old id names the agent, so the share
    // belongs to its current run rather than a retired one.
    crate::succession::current(&session::resolve_id(&id)?)
}

struct ShareCreate {
    session: Option<String>,
    target: Option<String>,
    title: Option<String>,
    message: Option<String>,
    question: Option<String>,
    options: Vec<String>,
    thread: Option<String>,
    timeout: u64,
    no_wait: bool,
    json: bool,
}

fn create(request: ShareCreate) -> Result<i32> {
    let ShareCreate {
        session,
        target,
        title,
        message,
        question,
        options,
        thread,
        timeout,
        no_wait,
        json,
    } = request;
    if message.as_deref().is_some_and(|m| m.trim().is_empty()) {
        bail!("--message is empty; pass the text to share or omit -m");
    }
    if let Some(question) = question {
        crate::commands::inbox::validate_new_question(&question)?;
        let mut payload = crate::inbox::InboxPayload::default();
        let mut session_id = None;
        let mut body = message.clone().unwrap_or_default();
        let mut question_session = None;
        if let Some(target) = target {
            let session_ref = resolve_session(session)?;
            let session_record = crate::commands::federated::resolve_session_record(&session_ref)
                .with_context(|| format!("resolve session `{session_ref}`"))?;
            let record = share::add_explicit_share_for_session(
                &session_record,
                &target,
                title.as_deref(),
                message.as_deref(),
                true,
            )?;
            expose_backing_site_for_localhost_url(&session_record.id, &record, title.as_deref())?;
            session_id = Some(record.session_id.clone());
            question_session = Some(session_record);
            if body.is_empty() {
                body = record.subtitle.clone().unwrap_or_default();
            }
            payload = crate::inbox::InboxPayload::for_attachment(&record);
            if record.kind == share::ShareKind::File
                && let Some(path) = record.source_path.as_deref()
                && let Ok(bytes) = std::fs::read(path)
            {
                payload.share_digest = Some(crate::crypto::sha256_hex(&bytes));
            }
        } else if session.is_some() {
            let resolved = resolve_session(session)?;
            question_session = crate::commands::federated::resolve_session_record(&resolved).ok();
            session_id = Some(resolved);
        } else if let Some(current) = authorization::current_session() {
            question_session = session::load_record_readonly(&current).ok();
        }
        if message.is_some()
            && let Some(ref session_record) = question_session
        {
            share::prepare_inbox_markdown_body(session_record, &mut body, &mut payload.images);
        }
        return crate::commands::inbox::run_question(
            crate::commands::inbox::AskRequest {
                question,
                options,
                thread,
                timeout_seconds: timeout,
                no_wait,
                json,
            },
            body,
            payload,
            session_id,
        );
    }
    let Some(target) = target else {
        if let Some(body) = message {
            let session_id = session.map(|id| resolve_session(Some(id))).transpose()?;
            return crate::commands::inbox::run_markdown_post(
                crate::commands::inbox::MarkdownPost {
                    title,
                    body: Some(body),
                    session_id,
                    auto_open: true,
                    thread: None,
                    key: None,
                    images: Vec::new(),
                    severity: None,
                    json,
                },
            );
        }
        let flag = [
            (session.is_some(), "--session"),
            (title.is_some(), "--title"),
            (json, "--json"),
        ]
        .into_iter()
        .find_map(|(used, flag)| used.then_some(flag));
        if let Some(flag) = flag {
            bail!(
                "{flag} requires a target, --message or --question. To share this turn's final reply, run `tm share` without arguments."
            );
        }
        let session = authorization::current_session().context(
            "Run `tm share` during a Team Machine conversation turn, or pass a target, --message or --question to share immediately.",
        )?;
        let record = session::load_record_readonly(&session)?;
        crate::inbox::request_final_share(&record)?;
        println!("Your final reply will be shared when this turn ends.");
        return Ok(0);
    };
    let session_ref = resolve_session(session)?;
    let session_record = crate::commands::federated::resolve_session_record(&session_ref)
        .with_context(|| format!("resolve session `{session_ref}`"))?;
    let record = share::add_explicit_share_for_session(
        &session_record,
        &target,
        title.as_deref(),
        message.as_deref(),
        true,
    )?;

    expose_backing_site_for_localhost_url(&session_record.id, &record, title.as_deref())?;
    post_to_inbox(&record, &session_record, true);

    if json {
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else {
        let target = record
            .url
            .as_deref()
            .or(record.path.as_deref())
            .unwrap_or(&target);
        let open = if record.auto_open {
            "opens as mobile PiP"
        } else {
            "attached"
        };
        println!(
            "shared {} -> {} ({session_ref}, {open})",
            record.title, target
        );
    }
    Ok(0)
}

fn recent_shares() -> Vec<share::ExplicitShareRecord> {
    let mut shares = share::read_all_explicit();
    shares.sort_by(|a, b| {
        b.created_at_ms
            .cmp(&a.created_at_ms)
            .then_with(|| b.share_id.cmp(&a.share_id))
    });
    shares
}

fn list(limit: usize, json: bool) -> Result<i32> {
    // The fleet view comes from the local daemon, which merges its local
    // shares with the fleet rows filed in its Zero store (cloud sync plus
    // federated pushes) and its retained peer shares. The CLI never connects
    // to the coordinator: when the daemon is down the list degrades to the
    // on-disk shares, same as before fleet listing existed.
    if json {
        let rows = catalog();
        let shown: Vec<_> = rows.into_iter().take(limit).collect();
        println!("{}", serde_json::to_string_pretty(&shown)?);
        return Ok(0);
    }
    let rows = catalog();
    let total = rows.len();
    if total == 0 {
        println!("no shares");
        return Ok(0);
    }
    let shown: Vec<_> = rows.into_iter().take(limit).collect();
    let now = crate::events::now_ms();
    for row in &shown {
        println!("{}  {}", format_row(row, now), row.share_id);
    }
    if total > shown.len() {
        println!(
            "showing {} of {total}, tm share open to browse the folder",
            shown.len()
        );
    } else if let Ok(dir) = share::share_library_path() {
        println!("folder: {}", dir.display());
    }
    Ok(0)
}

fn linked_inbox_item(share_id: &str) -> Option<crate::inbox::InboxItem> {
    crate::commands::inbox::fetch_item(share_id).ok().flatten()
}

fn attach_question_json(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    item: &crate::inbox::InboxItem,
) {
    obj.insert("question_id".to_string(), serde_json::json!(item.item_id));
    if !item.title.is_empty() {
        obj.insert("question".to_string(), serde_json::json!(item.title));
    }
    if let Some(answered_at_ms) = item.answered_at_ms {
        obj.insert(
            "answered_at_ms".to_string(),
            serde_json::json!(answered_at_ms),
        );
    }
    if let Some(answer) = item.answer.as_ref() {
        obj.insert("answer".to_string(), serde_json::json!(answer));
    }
    if let Some(answer_data) = item.answer_data.as_ref() {
        obj.insert("answer_data".to_string(), answer_data.clone());
    }
    if let Some(withdrawn) = item.withdrawn.as_ref() {
        obj.insert("withdrawn".to_string(), serde_json::json!(withdrawn));
    }
}

fn print_question_fields(item: &crate::inbox::InboxItem) {
    if !item.title.is_empty() {
        println!("question: {} ({})", item.title, item.item_id);
    } else {
        println!("question: {}", item.item_id);
    }
    if let Some(answer) = item.answer.as_deref() {
        println!("answered: {answer}");
    }
    if let Some(withdrawn) = item.withdrawn.as_deref() {
        println!("withdrawn: {withdrawn}");
    }
    if let Some(data) = item.answer_data.as_ref() {
        println!("answer_data: {data}");
    }
}

fn show(share_id: Option<&str>, json: bool) -> Result<i32> {
    let shares = recent_shares();
    if let Ok(record) = resolve_share(&shares, share_id) {
        let linked = linked_inbox_item(&record.share_id);
        if json {
            let mut value = serde_json::to_value(record)?;
            if let Some(item) = linked.as_ref()
                && let Some(obj) = value.as_object_mut()
            {
                attach_question_json(obj, item);
            }
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            println!("id:       {}", record.share_id);
            println!("kind:     {}", share_kind(&record.kind));
            println!("title:    {}", record.title);
            if let Some(caption) = record.caption.as_deref() {
                println!("caption:  {caption}");
            }
            println!("session:  {}", record.session_id);
            if let Some(project_id) = record.project_id.as_deref() {
                println!("project:  {project_id}");
            }
            println!("target:   {}", display_target(record));
            if let Some(mime_type) = record.mime_type.as_deref() {
                println!("type:     {mime_type}");
            }
            println!("created:  {}", record.created_at_ms);
            if let Some(item) = linked.as_ref() {
                print_question_fields(item);
            }
        }
        return Ok(0);
    }
    let rows = catalog();
    let Some(id) = share_id else {
        bail!("no shares");
    };
    if let Ok(row) = resolve_row(&rows, id) {
        let linked = linked_inbox_item(&row.share_id);
        if json {
            let mut value = serde_json::to_value(row)?;
            if let Some(item) = linked.as_ref()
                && let Some(obj) = value.as_object_mut()
            {
                attach_question_json(obj, item);
            }
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            println!("id:       {}", row.share_id);
            println!("kind:     {}", share_kind(&row.kind));
            println!("title:    {}", row.title);
            if let Some(ref session_id) = row.session_id {
                println!("session:  {session_id}");
            }
            println!("machine:  {}", row.machine);
            println!("location: {}", row.location);
            if let Some(ref size) = row.size {
                println!("size:     {size}");
            }
            if let Some(ref url) = row.url {
                println!("target:   {url}");
            } else if let Some(ref path) = row.path {
                println!("target:   {path}");
            }
            if let Some(ref mime) = row.mime_type {
                println!("type:     {mime}");
            }
            println!("created:  {}", row.created_at_ms);
            if let Some(item) = linked.as_ref() {
                print_question_fields(item);
            }
        }
        return Ok(0);
    }
    if let Some(item) = crate::commands::inbox::fetch_item(id)? {
        if json {
            println!("{}", serde_json::to_string_pretty(&item)?);
        } else {
            println!("id:       {}", item.item_id);
            println!("kind:     {}", item.kind.as_str());
            if !item.title.is_empty() {
                println!("question: {}", item.title);
            }
            if let Some(session_id) = item.session_id.as_deref() {
                println!("session:  {session_id}");
            }
            if let Some(share_id) = item
                .payload
                .as_ref()
                .and_then(|payload| payload.share_id.as_deref())
            {
                println!("share:    {share_id}");
            }
            if let Some(answer) = item.answer.as_deref() {
                println!("answered: {answer}");
            }
            if let Some(withdrawn) = item.withdrawn.as_deref() {
                println!("withdrawn: {withdrawn}");
            }
            if let Some(data) = item.answer_data.as_ref() {
                println!("answer_data: {data}");
            }
            if !item.body.is_empty() {
                println!("\n{}", item.body);
            }
        }
        return Ok(0);
    }
    resolve_row(&rows, id)?;
    Ok(0)
}

fn open(share_id: Option<&str>) -> Result<i32> {
    let Some(share_id) = share_id else {
        let dir = share::rebuild_share_library()?;
        open_target(&dir.to_string_lossy())?;
        println!("{}", dir.display());
        return Ok(0);
    };
    let target = fetch_share(share_id, true)?;
    println!("opened {share_id} -> {target}");
    Ok(0)
}

fn get(share_id: &str) -> Result<i32> {
    let target = fetch_share(share_id, false)?;
    println!("{target}");
    Ok(0)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ShareRow {
    pub share_id: String,
    pub kind: share::ShareKind,
    pub title: String,
    pub size: Option<String>,
    pub machine: String,
    pub location: &'static str,
    pub created_at_ms: u64,
    pub url: Option<String>,
    pub source_path: Option<String>,
    pub path: Option<String>,
    pub mime_type: Option<String>,
    pub session_id: Option<String>,
}

pub fn catalog() -> Vec<ShareRow> {
    let local = recent_shares();
    let local_sources: std::collections::HashMap<String, String> = local
        .iter()
        .filter_map(|record| {
            record
                .source_path
                .clone()
                .map(|path| (record.share_id.clone(), path))
        })
        .collect();
    let mut rows: Vec<ShareRow> = local.iter().map(row_from_local).collect();
    if let Ok(client) = DaemonClient::load()
        && let Ok(remote) = catalog_from_client(&client, &local_sources)
    {
        let mut known: HashSet<String> = rows.iter().map(|row| row.share_id.clone()).collect();
        for row in remote {
            if known.insert(row.share_id.clone()) {
                rows.push(row);
            }
        }
    }
    sort_rows(&mut rows);
    rows
}

fn catalog_from_client(
    client: &DaemonClient,
    local_sources: &std::collections::HashMap<String, String>,
) -> Result<Vec<ShareRow>> {
    let items: Vec<share::ShareItem> = client
        .get_json("/api/share")
        .context("read fleet share catalog")?;
    let machines: std::collections::HashMap<String, crate::commands::list::DaemonMachine> =
        crate::commands::list::known_machines(client)?
            .into_iter()
            .map(|machine| (machine.machine_id.clone(), machine))
            .collect();
    let local = crate::machine::Machine::load_or_init()?;
    let local_id = local.id().to_string();
    let local_label = local.label().to_string();
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for item in items {
        if !share::is_explicit_share_id(&item.share_id) || !seen.insert(item.share_id.clone()) {
            continue;
        }
        let is_local = item.machine_id.as_deref() == Some(&local_id);
        let machine = item
            .machine_id
            .as_deref()
            .and_then(|id| machines.get(id))
            .map(|machine| {
                if machine.online {
                    machine.label.clone()
                } else {
                    format!("{} (offline)", machine.label)
                }
            })
            .or_else(|| {
                item.machine_id
                    .as_deref()
                    .and_then(crate::commands::federated::label_for_machine_id)
            })
            .or(item.machine_id.clone())
            .unwrap_or_else(|| {
                if is_local {
                    local_label.clone()
                } else {
                    "unknown".to_string()
                }
            });
        let source_path = if is_local {
            local_sources.get(&item.share_id).cloned()
        } else {
            None
        };
        rows.push(ShareRow {
            share_id: item.share_id,
            kind: item.kind,
            title: item.title,
            size: item.subtitle.filter(|text| looks_like_size(text)),
            machine,
            location: if is_local { "local" } else { "remote" },
            created_at_ms: item.created_at_ms,
            url: item.url,
            source_path,
            path: item.path,
            mime_type: item.mime_type,
            session_id: item.session_id,
        });
    }
    Ok(rows)
}

fn sort_rows(rows: &mut [ShareRow]) {
    rows.sort_by(|a, b| {
        b.created_at_ms
            .cmp(&a.created_at_ms)
            .then_with(|| a.share_id.cmp(&b.share_id))
    });
}

pub fn format_row(row: &ShareRow, now_ms: u64) -> String {
    let age = crate::commands::format_age(now_ms.saturating_sub(row.created_at_ms));
    format!(
        "{age:<4} {:<6} {:<8} {:<10} {}",
        share_kind(&row.kind),
        row.size.as_deref().unwrap_or("-"),
        row.machine,
        row.title
    )
}

pub fn split_share_target(target: &str) -> (&str, Option<&str>) {
    if let Some((id, path)) = target.split_once(':') {
        return (id, Some(path));
    }
    if let Some((id, path)) = target.split_once('/') {
        return (id, Some(path));
    }
    (target, None)
}

pub fn fetch_share(target: &str, open_after: bool) -> Result<String> {
    let (share_id, child_path) = split_share_target(target);
    let rows = catalog();
    let row = resolve_row(&rows, share_id)?;
    let target_path = materialize_target(row, child_path)?;
    if open_after {
        open_target(&target_path)?;
    }
    // A person opening the share IS reading its inbox delivery; a plain fetch to
    // review it must not clear the unread pin. Best-effort: a fetch that
    // materialized fine must not fail because the receipt write did.
    if open_after && crate::authorization::current_session().is_none() {
        for item in crate::inbox::mark_read_by_share_id(&row.share_id).unwrap_or_default() {
            let _ = crate::inbox::queue_read_for_origin(&item);
        }
    }
    Ok(target_path)
}

fn row_from_local(record: &share::ExplicitShareRecord) -> ShareRow {
    let source_exists = record
        .source_path
        .as_deref()
        .is_some_and(|path| std::path::Path::new(path).exists());
    let machine = crate::machine::Machine::load_or_init()
        .map(|m| m.label().to_string())
        .unwrap_or_else(|_| "local".to_string());
    ShareRow {
        share_id: record.share_id.clone(),
        kind: record.kind.clone(),
        title: record.title.clone(),
        size: record.subtitle.clone().filter(|text| looks_like_size(text)),
        machine,
        location: if source_exists || record.url.is_some() {
            "local"
        } else {
            "missing"
        },
        created_at_ms: record.created_at_ms,
        url: record.url.clone(),
        source_path: record.source_path.clone(),
        path: record.path.clone(),
        mime_type: record.mime_type.clone(),
        session_id: Some(record.session_id.clone()),
    }
}

fn looks_like_size(text: &str) -> bool {
    text.ends_with(" B") || text.ends_with(" KB") || text.ends_with(" MB")
}

fn resolve_row<'a>(rows: &'a [ShareRow], share_id: &str) -> Result<&'a ShareRow> {
    if let Some(row) = rows.iter().find(|row| row.share_id == share_id) {
        return Ok(row);
    }
    let mut matches = rows.iter().filter(|row| row.share_id.starts_with(share_id));
    let Some(row) = matches.next() else {
        bail!("share not found: {share_id}");
    };
    if matches.next().is_some() {
        bail!("share id is ambiguous: {share_id}");
    }
    Ok(row)
}

pub(crate) fn open_row(row: &ShareRow) -> Result<String> {
    let target = materialize_inner(row, true)?;
    open_target(&target)?;
    Ok(target)
}

pub(crate) fn materialize_target(row: &ShareRow, child_path: Option<&str>) -> Result<String> {
    materialize_target_inner(row, child_path, false)
}

fn materialize_inner(row: &ShareRow, quiet: bool) -> Result<String> {
    materialize_target_inner(row, None, quiet)
}

fn materialize_target_inner(
    row: &ShareRow,
    child_path: Option<&str>,
    quiet: bool,
) -> Result<String> {
    let clean_child = child_path
        .map(|p| p.trim_matches('/'))
        .filter(|p| !p.is_empty());
    match row.kind {
        share::ShareKind::Url => {
            if clean_child.is_some() {
                bail!("url share {} does not have child paths", row.share_id);
            }
            row.url
                .clone()
                .with_context(|| format!("share {} has no url", row.share_id))
        }
        share::ShareKind::Session => {
            bail!("session share {} is not a file", row.share_id)
        }
        share::ShareKind::File => {
            if clean_child.is_some() {
                bail!("file share {} does not have child paths", row.share_id);
            }
            if let Some(path) = row
                .source_path
                .as_deref()
                .filter(|path| std::path::Path::new(path).exists())
            {
                let linked = share::link_captured_file_into_library(
                    &row.share_id,
                    &row.title,
                    row.created_at_ms,
                    std::path::Path::new(path),
                )?;
                return Ok(linked.to_string_lossy().into_owned());
            }
            hydrate_remote_file(row, quiet)
        }
        share::ShareKind::Folder => {
            if let Some(source_path) = row
                .source_path
                .as_deref()
                .filter(|path| std::path::Path::new(path).exists())
            {
                let root_path = std::path::Path::new(source_path);
                let root_canon = root_path
                    .canonicalize()
                    .with_context(|| format!("resolve {}", source_path))?;
                if let Some(rel) = clean_child {
                    let target = root_canon.join(rel);
                    let canon = target
                        .canonicalize()
                        .with_context(|| format!("resolve {}", target.display()))?;
                    if !canon.starts_with(&root_canon) {
                        bail!("path resolves outside shared folder");
                    }
                    return Ok(canon.to_string_lossy().into_owned());
                } else {
                    return Ok(root_canon.to_string_lossy().into_owned());
                }
            }
            if let Some(rel) = clean_child {
                hydrate_remote_folder_child(row, rel, quiet)
            } else if let Ok(info) = crate::serve::ServeInfo::load() {
                let addr = info
                    .addr
                    .parse::<std::net::SocketAddr>()
                    .map(crate::serve::loopback_reachable_addr)
                    .unwrap_or_else(|_| "127.0.0.1:7777".parse().unwrap());
                let query = info
                    .token
                    .as_deref()
                    .map(|t| format!("?token={t}"))
                    .unwrap_or_default();
                Ok(format!(
                    "http://{addr}/api/share/item/{}/view{query}",
                    row.share_id
                ))
            } else {
                bail!(
                    "folder share {} lives on another machine; open it in the app",
                    row.share_id
                )
            }
        }
    }
}

fn hydrate_remote_folder_child(row: &ShareRow, rel_path: &str, quiet: bool) -> Result<String> {
    let dir = crate::paths::share_blob_dir(&row.share_id)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let base_canon = dir
        .canonicalize()
        .with_context(|| format!("resolve {}", dir.display()))?;
    let clean = rel_path.trim_matches('/');
    let target = base_canon.join(clean);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let parent_canon = target
        .parent()
        .unwrap_or(&base_canon)
        .canonicalize()
        .with_context(|| format!("resolve parent for {}", target.display()))?;
    if !parent_canon.starts_with(&base_canon) {
        bail!("path resolves outside download directory");
    }
    if target.exists()
        && std::fs::metadata(&target)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
    {
        return Ok(target.to_string_lossy().into_owned());
    }
    let client =
        DaemonClient::load_fleet().context("no running daemon found to fetch remote share")?;
    let title = format!("{}:{}", row.title, clean);
    client.download_to_with_progress(
        &format!(
            "/api/share/item/{}/view/{}",
            row.share_id,
            crate::url_encoding::encode_path(clean)
        ),
        &target,
        |copied, total| {
            if !quiet {
                print_download_progress(&title, copied, total);
            }
        },
    )?;
    if !quiet {
        finish_download_progress();
    }
    Ok(target.to_string_lossy().into_owned())
}

fn hydrate_remote_file(row: &ShareRow, quiet: bool) -> Result<String> {
    let file_name = row
        .path
        .as_deref()
        .and_then(|path| std::path::Path::new(path).file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("share.bin");
    let dir = crate::paths::share_blob_dir(&row.share_id)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let stored = dir.join(file_name);
    if let Some(existing) = share::nonempty_blob_file(&dir) {
        let linked = share::link_captured_file_into_library(
            &row.share_id,
            &row.title,
            row.created_at_ms,
            &existing,
        )?;
        return Ok(linked.to_string_lossy().into_owned());
    }
    let client =
        DaemonClient::load_fleet().context("no running daemon found to fetch remote share")?;
    let title = row.title.clone();
    client.download_to_with_progress(
        &format!("/api/share/item/{}/view", row.share_id),
        &stored,
        |copied, total| {
            if !quiet {
                print_download_progress(&title, copied, total);
            }
        },
    )?;
    if !quiet {
        finish_download_progress();
    }
    let linked = share::link_captured_file_into_library(
        &row.share_id,
        &row.title,
        row.created_at_ms,
        &stored,
    )?;
    Ok(linked.to_string_lossy().into_owned())
}

fn print_download_progress(title: &str, copied: u64, total: Option<u64>) {
    use std::io::{IsTerminal, Write};
    // a `\r` line only redraws in a terminal; piped, each chunk became a new
    // line (a 161MB download wrote 43k tokens of progress in its first second).
    if !std::io::stderr().is_terminal() {
        return;
    }
    let done = share::size_label(copied);
    let line = match total.filter(|total| *total > 0) {
        Some(total) => {
            let pct = (copied.saturating_mul(100) / total).min(100);
            format!("\r{title}  {done} / {}  {pct}%", share::size_label(total))
        }
        None => format!("\r{title}  {done}"),
    };
    let mut err = std::io::stderr();
    let _ = write!(err, "{line}");
    let _ = err.flush();
}

fn finish_download_progress() {
    use std::io::IsTerminal;
    if std::io::stderr().is_terminal() {
        eprintln!();
    }
}

#[cfg(test)]
fn resolve_remote_share<'a>(
    items: &'a [share::ShareItem],
    share_id: &str,
) -> Result<&'a share::ShareItem> {
    let explicit: Vec<_> = items
        .iter()
        .filter(|item| share::is_explicit_share_id(&item.share_id))
        .collect();
    if let Some(item) = explicit.iter().find(|item| item.share_id == share_id) {
        return Ok(item);
    }
    let mut matches = explicit
        .into_iter()
        .filter(|item| item.share_id.starts_with(share_id));
    let Some(item) = matches.next() else {
        bail!("share not found: {share_id}");
    };
    if matches.next().is_some() {
        bail!("share id is ambiguous: {share_id}");
    }
    Ok(item)
}

fn resolve_share<'a>(
    shares: &'a [share::ExplicitShareRecord],
    share_id: Option<&str>,
) -> Result<&'a share::ExplicitShareRecord> {
    let Some(share_id) = share_id else {
        return shares.first().context("no shares");
    };
    if let Some(record) = shares.iter().find(|record| record.share_id == share_id) {
        return Ok(record);
    }
    let mut matches = shares
        .iter()
        .filter(|record| record.share_id.starts_with(share_id));
    let Some(record) = matches.next() else {
        bail!("share not found: {share_id}");
    };
    if matches.next().is_some() {
        bail!("share id is ambiguous: {share_id}");
    }
    Ok(record)
}

fn display_target(record: &share::ExplicitShareRecord) -> &str {
    record
        .url
        .as_deref()
        .or(record.source_path.as_deref())
        .or(record.path.as_deref())
        .unwrap_or("-")
}

fn share_kind(kind: &share::ShareKind) -> &'static str {
    match kind {
        share::ShareKind::Url => "url",
        share::ShareKind::File => "file",
        share::ShareKind::Folder => "folder",
        share::ShareKind::Session => "session",
    }
}

pub(crate) fn open_target(target: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(target_os = "linux")]
    let mut command = Command::new("xdg-open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", ""]);
        command
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    bail!("opening shares is unsupported on this platform");

    let status = command
        .arg(target)
        .status()
        .with_context(|| format!("open {target}"))?;
    if !status.success() {
        bail!("opener exited with {status}");
    }
    Ok(())
}

/// A share is addressed to the user, so it belongs in the inbox next to the
/// updates and questions from the same agent. The PiP card still opens; this is
/// the durable record of it, and it is what makes a share still findable after
/// the card is dismissed.
///
/// Best-effort on purpose: a share that published fine must not fail because
/// the inbox write did, and the failure is worth seeing rather than swallowing.
pub(crate) fn post_to_inbox(
    record: &share::ExplicitShareRecord,
    session_record: &crate::session::SessionRecord,
    capture_local_markdown: bool,
) {
    let thread_title = session_record
        .title
        .as_deref()
        .or(session_record.slug.as_deref())
        .map(|label| {
            if label != session_record.id {
                format!("{label} ({})", session_record.id)
            } else {
                label.to_string()
            }
        });
    let mut body = record
        .caption
        .clone()
        .filter(|caption| !caption.trim().is_empty())
        .or(record.subtitle.clone())
        .unwrap_or_default();
    let mut images = Vec::new();
    if capture_local_markdown && record.caption.is_some() {
        share::prepare_inbox_markdown_body(session_record, &mut body, &mut images);
    }
    let item = match crate::inbox::post(crate::inbox::NewInboxItem {
        kind: Some(crate::inbox::InboxKind::Share),
        title: record.title.clone(),
        body,
        session_id: Some(record.session_id.clone()),
        project_id: record.project_id.clone(),
        thread_title,
        payload: crate::inbox::InboxPayload {
            images,
            ..crate::inbox::InboxPayload::for_attachment(record)
        },
        ..crate::inbox::NewInboxItem::default()
    }) {
        Ok(item) => item,
        Err(error) => {
            eprintln!("shared, but the inbox record failed: {error:#}");
            return;
        }
    };

    // The inbox row is what the app shows, and the app reads one inbox on one
    // machine. A share made on a participant whose row never leaves this
    // machine is a share the user never sees, however well the bytes
    // themselves federate.
    crate::commands::inbox::publish_or_warn(&item);
}

fn expose_backing_site_for_localhost_url(
    session_id: &str,
    record: &share::ExplicitShareRecord,
    title: Option<&str>,
) -> Result<()> {
    if record.kind != share::ShareKind::Url {
        return Ok(());
    }
    let Some(url) = record.url.as_deref() else {
        return Ok(());
    };
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return Ok(());
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return Ok(());
    }
    let Some(host) = parsed.host_str() else {
        return Ok(());
    };
    if !sites::is_loopback_host(host) {
        return Ok(());
    }
    let Some(port) = parsed.port_or_known_default() else {
        return Ok(());
    };
    let title = title.or(Some(record.title.as_str()));
    let _ = sites::expose(session_id, host, port, parsed.scheme(), title)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_cli_delivers_text_and_standalone_questions() {
        let mut env = crate::test_env::EnvGuard::new();
        let _home = env.set_isolated_home();
        let markdown = "# Status\n\nThe build passed.";
        let text = ["tm", "share", "--message", markdown];
        let question = [
            "tm",
            "share",
            "--question",
            "Ship the build?",
            "--option",
            "Ship",
            "--no-wait",
        ];
        for args in [text.as_slice(), text.as_slice(), question.as_slice()] {
            let crate::cli::Invocation::Share(request) =
                crate::cli::parse_from(args.iter().copied()).unwrap()
            else {
                panic!("expected a share invocation");
            };
            assert_eq!(run(request).unwrap(), 0);
        }
        let rows = crate::inbox::list();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter()
                .filter(|item| item.body == markdown
                    && item
                        .payload
                        .as_ref()
                        .is_some_and(|payload| payload.auto_open == Some(true)))
                .count(),
            2
        );
        let question = rows
            .iter()
            .find(|item| item.has_pending_decision())
            .unwrap();
        assert_eq!(question.title, "Ship the build?");
        let payload = question.payload.as_ref().unwrap();
        assert_eq!(payload.options[0].label, "Ship");
        assert_eq!(payload.awaiting_answer, Some(false));
        assert_eq!(payload.share_id, None);
    }

    fn record(id: &str, created_at_ms: u64) -> share::ExplicitShareRecord {
        share::ExplicitShareRecord {
            pending_attachment: None,
            share_id: id.into(),
            kind: share::ShareKind::File,
            title: id.into(),
            subtitle: None,
            caption: None,
            path: Some(format!("{id}.webp")),
            url: None,
            mime_type: Some("image/webp".into()),
            image_dimensions: None,
            project_id: Some("project-test".into()),
            session_id: "session-test".into(),
            scope: "test".into(),
            machine_id: None,
            source_path: Some(format!("/tmp/{id}.webp")),
            created_at_ms,
            auto_open: false,
        }
    }

    #[test]
    fn share_selectors_resolve_only_exact_safe_targets() {
        {
            let shares = vec![record("share-file-new", 2), record("share-file-old", 1)];
            assert_eq!(
                resolve_share(&shares, None).unwrap().share_id,
                "share-file-new"
            );
            assert_eq!(
                resolve_share(&shares, Some("share-file-old"))
                    .unwrap()
                    .share_id,
                "share-file-old"
            );
            assert!(resolve_share(&shares, Some("share-file-n")).is_ok());
            assert!(resolve_share(&shares, Some("share-file")).is_err());
            assert!(resolve_share(&shares, Some("missing")).is_err());
        }

        {
            let items = vec![
                share_item("share-file-ab-one-aaaaaaaaaaaaaaaa-1-1"),
                share_item("share-file-ab-one-bbbbbbbbbbbbbbbb-1-2"),
                share_item("share-file-team-machine-README.md"),
            ];
            assert_eq!(
                resolve_remote_share(&items, "share-file-ab-one-aaaaaaaaaaaaaaaa-1-1")
                    .unwrap()
                    .share_id,
                "share-file-ab-one-aaaaaaaaaaaaaaaa-1-1"
            );
            assert!(resolve_remote_share(&items, "share-file-ab-one-aaaaaaaaaaaaaaaa-1").is_ok());
            assert!(resolve_remote_share(&items, "share-file-ab-one").is_err());
            assert!(resolve_remote_share(&items, "share-file-team-machine-README.md").is_err());
        }

        {
            let temp = tempfile::tempdir().unwrap();
            let folder = temp.path();
            std::fs::write(folder.join("index.html"), b"<h1>hi</h1>").unwrap();
            std::fs::create_dir(folder.join("sub")).unwrap();
            std::fs::write(folder.join("sub").join("page.html"), b"sub").unwrap();

            let row = ShareRow {
                share_id: "share-folder-test".into(),
                kind: share::ShareKind::Folder,
                title: "test".into(),
                size: None,
                machine: "local".into(),
                location: "local",
                created_at_ms: 1,
                url: None,
                source_path: Some(folder.to_string_lossy().into_owned()),
                path: None,
                mime_type: None,
                session_id: None,
            };

            // Root folder
            let root = materialize_target(&row, None).unwrap();
            assert_eq!(root, folder.canonicalize().unwrap().to_string_lossy());

            // Child file index.html
            let index = materialize_target(&row, Some("index.html")).unwrap();
            assert_eq!(
                index,
                folder
                    .join("index.html")
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
            );

            // Nested child
            let sub = materialize_target(&row, Some("sub/page.html")).unwrap();
            assert_eq!(
                sub,
                folder
                    .join("sub/page.html")
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
            );

            // Path traversal outside folder must fail
            assert!(materialize_target(&row, Some("../outside.txt")).is_err());
            assert!(materialize_target(&row, Some("sub/../../outside.txt")).is_err());
        }
    }

    fn share_item(id: &str) -> share::ShareItem {
        share::ShareItem {
            share_id: id.into(),
            kind: share::ShareKind::File,
            title: id.into(),
            subtitle: Some("12 KB".into()),
            path: Some(format!("{id}.webp")),
            url: None,
            mime_type: Some("image/webp".into()),
            image_dimensions: None,
            project_id: None,
            session_id: Some("session-test".into()),
            machine_id: None,
            created_at_ms: 1,
            auto_open: false,
        }
    }
}
