use super::*;

// --- sites (manual and auto-exposed browsable dev servers — src/sites.rs) ---

/// `GET /api/sites` — browsable dev servers exposed by live sessions or
/// auto-exposed from configured common dev ports. Distinct from
/// `/api/local-servers`, which is raw machine-wide discovery.
#[utoipa::path(get, path = "/api/sites", tag = "projects",
    responses((status = 200, body = Vec<crate::sites::SiteRecord>)))]
pub(super) async fn sites_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<Vec<SiteRecord>>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    Ok(axum::Json(state.sites.read().await.clone()))
}

fn owned_site_keep_ids(sites: &[SiteRecord], source_id: &str) -> Vec<String> {
    let mut keep: Vec<String> = sites
        .iter()
        .filter(|site| {
            site.machine_id
                .as_deref()
                .is_none_or(|owner| owner == source_id)
        })
        .map(|site| site.site_id.clone())
        .collect();
    keep.sort();
    keep.dedup();
    keep
}

async fn mirror_sites_to_sync(
    writer: &crate::sync::writer::SyncWriter,
    sites: &[SiteRecord],
    source_id: &str,
) {
    let keep = owned_site_keep_ids(sites, source_id);
    for s in sites {
        let origin = format!("{}://{}:{}", s.scheme, s.host, s.port);
        let owner = s.machine_id.as_deref().unwrap_or(source_id);
        writer
            .write_site_upsert(crate::sync::writer::SiteUpsert {
                site_id: &s.site_id,
                session_id: Some(s.session_id.as_str()),
                machine_id: Some(owner),
                name: &s.title,
                url: &s.url,
                origin: &origin,
                status: "active",
                created_at_ms: s.exposed_at_ms,
            })
            .await;
    }
    writer.write_sites_prune_owned(source_id, &keep).await;
}

// --- share catalog: unified grid of sites + workspace files ---

/// `GET /api/share` — the mobile share grid: sites as url items, workspace files
/// and folders from active projects, plus live sessions.
#[utoipa::path(get, path = "/api/share", tag = "share",
    responses((status = 200, body = Vec<ShareItem>)))]
pub(super) async fn share_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<Vec<ShareItem>>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::Network,
    )?;
    let sites = state.sites.read().await.clone();
    let explicit_shares = tokio::task::spawn_blocking(share::read_all_explicit)
        .await
        .unwrap_or_default();
    let projects = combined_projects(&state).await;

    let workspace_cwds: Vec<(String, std::path::PathBuf)> = projects
        .iter()
        .filter_map(|project| {
            share::implicit_workspace_root(project, state.machine.id())
                .map(|root| (project.project_id.clone(), root))
        })
        .take(5)
        .collect();

    let live_records: Vec<crate::session::SessionRecord> =
        crate::session::list_records(crate::session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })
        .unwrap_or_default()
        .into_iter()
        .filter(crate::session::is_record_live)
        .collect();

    let mut items = share::build_share_view(
        &sites,
        &explicit_shares,
        &workspace_cwds,
        &live_records,
        events::now_ms(),
    );
    let mut known: HashSet<String> = items.iter().map(|item| item.share_id.clone()).collect();
    for (mut item, peer_machine) in remote_share_items(&state).await {
        if item.machine_id.is_none() {
            item.machine_id = Some(peer_machine);
        }
        if known.insert(item.share_id.clone()) {
            items.push(item);
        }
    }
    // Fleet rows filed in the local Zero store: this machine's own published
    // shares plus whatever the cloud sync and federated pushes filed from
    // other machines. This is what lets a participant serve the fleet view
    // from its local daemon with no coordinator connection.
    for mut item in state.sync_writer.read_share_items().await {
        if item.machine_id.is_none() {
            item.machine_id = Some(state.machine.id().to_string());
        }
        if known.insert(item.share_id.clone()) {
            items.push(item);
        }
    }
    items.sort_by(|a, b| {
        b.created_at_ms
            .cmp(&a.created_at_ms)
            .then(a.title.cmp(&b.title))
            .then(a.share_id.cmp(&b.share_id))
    });
    Ok(axum::Json(items))
}

pub(super) fn disconnected_share_retention_ms() -> Option<u64> {
    crate::config_engine::runtime_global_snapshot()
        .ok()?
        .engine
        .as_ref()?
        .value
        .network
        .disconnected_share_retention_ms
}

/// A peer's last-known explicit shares, kept across disconnects so the share
/// list reflects what the fleet shared rather than which links happen to be
/// up this second. `disconnected_at_ms` is memory-only: on boot every loaded
/// entry starts its grace from then, and a live peer's ShareSync clears it.
#[derive(Debug, Clone)]
pub(super) struct RetainedPeerShares {
    pub(super) shares: HashMap<String, ShareItem>,
    pub(super) updated_at_ms: u64,
    pub(super) disconnected_at_ms: Option<u64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct RetainedPeerSharesFile {
    version: u32,
    machine_id: String,
    updated_at_ms: u64,
    shares: HashMap<String, ShareItem>,
}

const RETAINED_PEER_SHARES_FILE_VERSION: u32 = 1;

pub(super) fn retained_peer_shares_expired(
    entry: &RetainedPeerShares,
    now_ms: u64,
    retention_ms: Option<u64>,
) -> bool {
    entry
        .disconnected_at_ms
        .zip(retention_ms)
        .is_some_and(|(at, retention)| now_ms.saturating_sub(at) > retention)
}

/// Load every retained snapshot. Missing/corrupt/unversioned files are skipped:
/// the peer re-pushes a fresh ShareSync within seconds of connecting.
pub(super) fn load_retained_peer_shares(now_ms: u64) -> HashMap<String, RetainedPeerShares> {
    let Ok(dir) = crate::paths::peers_dir() else {
        return HashMap::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default();
        if !name.ends_with(".shares") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(file) = serde_json::from_slice::<RetainedPeerSharesFile>(&bytes) else {
            continue;
        };
        if file.version != RETAINED_PEER_SHARES_FILE_VERSION {
            continue;
        }
        out.insert(
            file.machine_id.clone(),
            RetainedPeerShares {
                shares: file.shares,
                updated_at_ms: file.updated_at_ms,
                disconnected_at_ms: Some(now_ms),
            },
        );
    }
    out
}

/// callers resolve `path` before any deferred write: `peer_shares_path` reads
/// `TM_HOME`, and a blocking-pool task that resolves it later follows whatever
/// state dir is current then.
pub(super) fn save_retained_peer_shares(
    path: anyhow::Result<std::path::PathBuf>,
    machine_id: &str,
    shares: &HashMap<String, ShareItem>,
    updated_at_ms: u64,
) {
    let path = match path {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!("retained shares save skipped for {machine_id}: {error:#}");
            return;
        }
    };
    let file = RetainedPeerSharesFile {
        version: RETAINED_PEER_SHARES_FILE_VERSION,
        machine_id: machine_id.to_string(),
        updated_at_ms,
        shares: shares.clone(),
    };
    let json = match serde_json::to_vec(&file) {
        Ok(json) => json,
        Err(error) => {
            tracing::warn!("retained shares serialize skipped for {machine_id}: {error:#}");
            return;
        }
    };
    let tmp = path.with_extension("json.tmp");
    if let Err(error) = std::fs::write(&tmp, json).and_then(|()| std::fs::rename(&tmp, &path)) {
        tracing::warn!("retained shares save skipped for {machine_id}: {error:#}");
    }
}

fn delete_retained_peer_shares_file(machine_id: &str, path: anyhow::Result<std::path::PathBuf>) {
    let Ok(path) = path else {
        return;
    };
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::warn!("retained shares delete skipped for {machine_id}: {error:#}"),
    }
}

/// Record a connected peer's snapshot. Writes disk only when the set actually
/// changed: snapshots arrive every few seconds per peer.
pub(super) async fn retain_connected_peer_shares(
    state: &AppState,
    machine_id: &str,
    shares: &HashMap<String, ShareItem>,
    now_ms: u64,
) {
    let changed = {
        let mut retained = state.retained_peer_shares.write().await;
        let changed = match retained.get_mut(machine_id) {
            Some(entry) if entry.shares == *shares && entry.disconnected_at_ms.is_none() => false,
            Some(entry) => {
                entry.shares.clone_from(shares);
                entry.updated_at_ms = now_ms;
                entry.disconnected_at_ms = None;
                true
            }
            None => {
                retained.insert(
                    machine_id.to_string(),
                    RetainedPeerShares {
                        shares: shares.clone(),
                        updated_at_ms: now_ms,
                        disconnected_at_ms: None,
                    },
                );
                true
            }
        };
        if changed {
            state
                .share_generation
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        changed
    };
    if changed {
        let path = crate::paths::peer_shares_path(machine_id);
        let machine_id = machine_id.to_string();
        let shares = shares.clone();
        tokio::task::spawn_blocking(move || {
            save_retained_peer_shares(path, &machine_id, &shares, now_ms);
        });
    }
}

/// A peer (re)connected: its live ShareSync is authoritative again, so any
/// disconnect stamp lifts. The snapshot itself refreshes when the sync lands.
pub(super) async fn clear_retained_peer_shares_disconnected(state: &AppState, machine_id: &str) {
    if let Some(entry) = state.retained_peer_shares.write().await.get_mut(machine_id) {
        entry.disconnected_at_ms = None;
        state
            .share_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A peer disconnected: its last-known shares stay, stamped from now so the
/// grace TTL runs from this drop rather than from the last snapshot.
pub(super) async fn mark_retained_peer_shares_disconnected(
    state: &AppState,
    machine_id: &str,
    now_ms: u64,
) {
    if let Some(entry) = state.retained_peer_shares.write().await.get_mut(machine_id) {
        entry.disconnected_at_ms = Some(now_ms);
        state
            .share_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Every peer's shares — live plus last-known for disconnected peers inside
/// their grace — each paired with the machine that holds its bytes. Callers
/// that project into Zero need the owner: it is what lets a client route the
/// read at the machine instead of at the share's session.
pub(super) async fn remote_share_items(state: &AppState) -> Vec<(ShareItem, String)> {
    let peers: Vec<Arc<PeerFanout>> = state.peers.read().await.values().cloned().collect();
    let mut items = Vec::new();
    let mut live_ids = std::collections::HashSet::new();
    for peer in peers {
        for item in peer.shares.read().await.values().cloned() {
            live_ids.insert(item.share_id.clone());
            items.push((item, peer.machine_id.clone()));
        }
    }
    let now_ms = crate::session::now_ms();
    let retention_ms = tokio::task::spawn_blocking(disconnected_share_retention_ms)
        .await
        .ok()
        .flatten();
    let mut expired = Vec::new();
    {
        let retained = state.retained_peer_shares.read().await;
        for (machine_id, entry) in retained.iter() {
            if retained_peer_shares_expired(entry, now_ms, retention_ms) {
                expired.push(machine_id.clone());
                continue;
            }
            for item in entry.shares.values() {
                if !live_ids.contains(&item.share_id) {
                    items.push((item.clone(), machine_id.clone()));
                }
            }
        }
    }
    if !expired.is_empty() {
        {
            let mut retained = state.retained_peer_shares.write().await;
            for machine_id in &expired {
                let remove = retained
                    .get(machine_id)
                    .is_some_and(|entry| retained_peer_shares_expired(entry, now_ms, retention_ms));
                if remove {
                    retained.remove(machine_id);
                    state
                        .share_generation
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        let expired: Vec<_> = expired
            .into_iter()
            .map(|machine_id| {
                let path = crate::paths::peer_shares_path(&machine_id);
                (machine_id, path)
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            for (machine_id, path) in expired {
                delete_retained_peer_shares_file(&machine_id, path);
            }
        });
    }
    items
}

/// The fleet share view this daemon pushes to connected peers: explicit
/// file/folder/url shares only (the `ShareSync` scope, mirroring its receipt
/// filter), each stamped with its owning machine, sorted for a stable change
/// comparison.
pub(super) fn share_snapshot_view(
    projection: &[(ShareItem, Option<String>)],
    local_machine_id: &str,
) -> Vec<ShareItem> {
    let mut snapshot: Vec<ShareItem> = projection
        .iter()
        .filter(|(item, _)| {
            crate::share::is_explicit_share_id(&item.share_id)
                && !matches!(item.kind, crate::share::ShareKind::Session)
        })
        .map(|(item, owner)| {
            let mut item = item.clone();
            if item.machine_id.is_none() {
                item.machine_id = owner.clone().or_else(|| Some(local_machine_id.to_string()));
            }
            item
        })
        .collect();
    snapshot.sort_by(|a, b| a.share_id.cmp(&b.share_id));
    snapshot
}

pub(super) async fn push_share_snapshot(
    state: &AppState,
    snapshot: Vec<ShareItem>,
    last_snapshot: &mut Option<Vec<ShareItem>>,
    connecting_peers: &HashSet<String>,
) {
    let changed = last_snapshot.as_ref() != Some(&snapshot);
    if !changed && connecting_peers.is_empty() {
        return;
    }
    let peers: Vec<Arc<PeerFanout>> = state
        .peers
        .read()
        .await
        .values()
        .filter(|peer| {
            peer.supports_share_snapshot()
                && (changed || connecting_peers.contains(&peer.machine_id))
        })
        .cloned()
        .collect();
    for peer in peers {
        if peer
            .outbound
            .send(FedServerMsg::ShareSnapshot {
                machine_id: state.machine.id().to_string(),
                shares: snapshot.clone(),
            })
            .await
            .is_err()
        {
            tracing::warn!(
                peer = %peer.machine_id,
                "federation: failed to queue share snapshot"
            );
        }
    }
    if changed {
        *last_snapshot = Some(snapshot);
    }
}

async fn remote_share_owner(
    state: &AppState,
    share_id: &str,
) -> Option<(Arc<PeerFanout>, ShareItem)> {
    let peers: Vec<Arc<PeerFanout>> = state.peers.read().await.values().cloned().collect();
    for peer in peers {
        let item = peer.shares.read().await.get(share_id).cloned();
        if let Some(item) = item {
            return Some((peer, item));
        }
    }
    let retained = state.retained_peer_shares.read().await;
    for (machine_id, entry) in retained.iter() {
        if let Some(item) = entry.shares.get(share_id)
            && let Some(peer) = state.peers.read().await.get(machine_id).cloned()
            && peer.is_online()
        {
            return Some((peer, item.clone()));
        }
    }
    if let Some((kind, session_id, created_at_ms)) = crate::share::parse_explicit_share_id(share_id)
        && let Ok(peer) = peer_for_session(state, &session_id).await
    {
        let item = ShareItem {
            share_id: share_id.to_string(),
            kind,
            title: share_id.to_string(),
            subtitle: None,
            path: None,
            url: None,
            mime_type: None,
            image_dimensions: None,
            project_id: None,
            session_id: Some(session_id),
            machine_id: Some(peer.machine_id.clone()),
            created_at_ms,
            auto_open: true,
        };
        return Some((peer, item));
    }
    None
}

#[derive(serde::Deserialize)]
pub(super) struct ShareWorkspaceQuery {
    /// optional subdirectory, workspace-relative.
    pub(super) path: Option<String>,
}

enum WorkspaceProject {
    Local(ProjectRecord),
    Remote(String),
}

async fn workspace_project(
    state: &AppState,
    project_id: &str,
) -> Result<WorkspaceProject, ApiError> {
    // route-only peers are in the coordinator's inventory even when they do not publish project rows.
    if let Some(project) = combined_projects(state)
        .await
        .into_iter()
        .find(|project| project.project_id == project_id)
    {
        return Ok(match project.machine_id.as_deref() {
            Some(owner) if owner != state.machine_id.as_ref() => {
                WorkspaceProject::Remote(owner.to_string())
            }
            _ => WorkspaceProject::Local(project),
        });
    }
    projected_resource_owner(state, "projects", "project_id", project_id)
        .await?
        .filter(|owner| owner != state.machine_id.as_ref())
        .map(WorkspaceProject::Remote)
        .ok_or_else(|| ApiError::not_found(format!("project {project_id}")))
}

/// `GET /api/share/workspace/{project_id}` — list files and folders in a
/// workspace, optionally below `?path=<rel>`.
pub(super) async fn share_workspace_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::Path(project_id): axum::extract::Path<String>,
    axum::extract::Query(query): axum::extract::Query<ShareWorkspaceQuery>,
) -> Result<axum::Json<Vec<ShareItem>>, ApiError> {
    let project = match workspace_project(&state, &project_id).await? {
        WorkspaceProject::Local(project) => project,
        WorkspaceProject::Remote(machine_id) => {
            require_actor(
                &actor,
                crate::authorization::Action::WorkspaceRead,
                &crate::authorization::Resource::project(&project_id, Some(machine_id.clone())),
            )?;
            let body = fetch_remote_target(
                &state,
                crate::fleet::CapabilityTarget {
                    machine_id,
                    session_id: None,
                },
                crate::fleet::CapabilityFetchKind::ProjectShare,
                serde_json::json!({
                    "resource_id": project_id,
                    "path": query.path,
                }),
                crate::fleet::MAX_FETCH_BODY_BYTES,
            )
            .await?;
            return Ok(axum::Json(redact_response(body)?));
        }
    };
    require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::project(&project_id, Some(state.machine_id.to_string())),
    )?;

    let ws = share::implicit_workspace_root(&project, state.machine.id()).ok_or_else(|| {
        ApiError::forbidden(format!(
            "project {project_id} is not a local, narrowly scoped workspace"
        ))
    })?;
    let relative_prefix = query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let scan_root = match relative_prefix {
        None => ws.clone(),
        Some(relative_prefix) => {
            let resolved = ws.join(relative_prefix);
            let canon = resolved.canonicalize().map_err(|_| {
                ApiError::forbidden(format!("cannot resolve path {relative_prefix}"))
            })?;
            let ws_canon = ws
                .canonicalize()
                .map_err(|_| ApiError::internal("cannot canonicalize workspace root"))?;
            if !canon.starts_with(&ws_canon) {
                return Err(ApiError::forbidden(format!(
                    "path {relative_prefix} resolves outside workspace"
                )));
            }
            if !canon.is_dir() {
                return Err(ApiError::bad_request(format!(
                    "path {relative_prefix} is not a directory"
                )));
            }
            canon
        }
    };
    let items =
        share::scan_workspace_directory(&scan_root, &project_id, relative_prefix.unwrap_or(""))
            .map_err(|e| ApiError::internal(format!("scan {project_id}: {e}")))?;

    Ok(axum::Json(items))
}

#[derive(serde::Deserialize)]
pub(super) struct ShareBrowseQuery {
    pub(super) path: Option<String>,
    pub(super) format: Option<String>,
}

pub(super) async fn share_item_browse_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::Path(share_id): axum::extract::Path<String>,
    OriginalUri(uri): OriginalUri,
    axum::extract::Query(query): axum::extract::Query<ShareBrowseQuery>,
    headers: HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let local_record = tokio::task::spawn_blocking({
        let share_id = share_id.clone();
        move || share::find_explicit(&share_id)
    })
    .await
    .unwrap_or_default();
    let folder_path = query.path.as_deref().unwrap_or("").trim_matches('/');
    let (title, items) = if let Some(record) = local_record {
        require_actor(
            &actor,
            crate::authorization::Action::SessionContentRead,
            &session_authorization_resource(&state, &record.session_id).await,
        )?;
        if record.kind != share::ShareKind::Folder {
            return Err(ApiError::bad_request(format!(
                "share {share_id} is not a folder"
            )));
        }
        let items = share::scan_explicit_folder(&record, folder_path)
            .map_err(|e| ApiError::forbidden(format!("browse {share_id}: {e}")))?;
        (record.title, items)
    } else {
        match remote_share_owner(&state, &share_id).await {
            None => {
                let response = fetch_cloud_share(&state, &actor, &share_id, "browse", folder_path)
                    .await?
                    .map(require_success_status)
                    .ok_or_else(|| ApiError::not_found(format!("share {share_id}")))??;
                let items = serde_json::from_slice::<Vec<ShareItem>>(&response.body)
                    .map_err(ApiError::from_serde)?;
                (share_id.clone(), items)
            }
            Some((peer, item)) => {
                if item.kind != share::ShareKind::Folder {
                    return Err(ApiError::bad_request(format!(
                        "share {share_id} is not a folder"
                    )));
                }
                let session_id = item.session_id.as_deref().ok_or_else(|| {
                    ApiError::internal(format!("remote share {share_id} has no owning session"))
                })?;
                require_actor(
                    &actor,
                    crate::authorization::Action::SessionContentRead,
                    &session_authorization_resource(&state, session_id).await,
                )?;
                let payload = route_share_data_request(
                    &state,
                    &actor,
                    &peer.machine_id,
                    session_id,
                    DataRequestKind::ShareBrowse,
                    serde_json::json!({"share_id": share_id.clone(), "path": folder_path}),
                )
                .await
                .map_err(|err| {
                    err.api(
                        StatusCode::BAD_GATEWAY,
                        &format!("browse remote share {share_id}"),
                    )
                })?;
                let items = serde_json::from_value::<Vec<ShareItem>>(payload)
                    .map_err(|e| ApiError::internal(format!("decode remote share listing: {e}")))?;
                (item.title, items)
            }
        }
    };
    if query.format.as_deref() == Some("json") {
        let resp = axum::Json(items).into_response();
        if share_view_marks_read(&actor) {
            note_share_viewed(&state, &share_id).await;
        }
        return Ok(attach_share_auth_cookie(resp, &state, &headers));
    }

    let auth_query = preserved_share_auth_query(uri.query());
    let mut html = String::new();
    html.push_str("<!doctype html><html><head><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><style>");
    html.push_str("body{margin:0;font:15px -apple-system,BlinkMacSystemFont,system-ui,sans-serif;background:#fff;color:#18181b}header{position:sticky;top:0;background:#111827;color:#fff;padding:14px 16px;font-weight:700}main{padding:8px 0}a{display:block;padding:12px 16px;color:#111827;text-decoration:none;border-bottom:1px solid #ececef}small{display:block;color:#71717a;margin-top:3px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.empty{padding:40px 16px;color:#71717a;text-align:center}");
    html.push_str("</style></head><body>");
    html.push_str("<header>");
    html.push_str(&escape_html(&title));
    if !folder_path.is_empty() {
        html.push_str(" / ");
        html.push_str(&escape_html(folder_path));
    }
    html.push_str("</header><main>");
    if items.is_empty() {
        html.push_str("<div class=\"empty\">This folder is empty</div>");
    } else {
        for item in items {
            let label = match item.kind {
                share::ShareKind::Folder => format!("{}/", item.title),
                _ => item.title.clone(),
            };
            let href = match item.kind {
                share::ShareKind::Folder => format!(
                    "/api/share/item/{}/browse?path={}{}",
                    crate::url_encoding::encode(&share_id, true),
                    crate::url_encoding::encode_path(item.path.as_deref().unwrap_or("")),
                    auth_query
                ),
                share::ShareKind::File => format!(
                    "/api/share/item/{}/view/{}{}",
                    crate::url_encoding::encode(&share_id, true),
                    crate::url_encoding::encode_path(item.path.as_deref().unwrap_or("")),
                    auth_query_to_suffix(&auth_query)
                ),
                share::ShareKind::Url | share::ShareKind::Session => "#".to_string(),
            };
            html.push_str("<a href=\"");
            html.push_str(&escape_html(&href));
            html.push_str("\">");
            html.push_str(&escape_html(&label));
            if let Some(subtitle) = item.subtitle {
                html.push_str("<small>");
                html.push_str(&escape_html(&subtitle));
                html.push_str("</small>");
            }
            html.push_str("</a>");
        }
    }
    html.push_str("</main></body></html>");
    let resp = Html(html).into_response();
    if share_view_marks_read(&actor) {
        note_share_viewed(&state, &share_id).await;
    }
    Ok(attach_share_auth_cookie(resp, &state, &headers))
}

pub(super) async fn share_item_view_root_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::Path(share_id): axum::extract::Path<String>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let range_header = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let response = share_item_view_response(
        &state,
        &actor,
        share_id.clone(),
        None,
        range_header,
        &headers,
        uri.query(),
    )
    .await?;
    if share_view_marks_read(&actor) {
        note_share_viewed(&state, &share_id).await;
    }
    Ok(response)
}

pub(super) async fn share_item_view_child_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::Path((share_id, path)): axum::extract::Path<(String, String)>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let range_header = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let response = share_item_view_response(
        &state,
        &actor,
        share_id.clone(),
        Some(path),
        range_header,
        &headers,
        uri.query(),
    )
    .await?;
    // child assets (every file of a folder share, every video Range chunk)
    // never mark: the root view opening the share already reported the read.
    Ok(response)
}

async fn share_item_view_response(
    state: &AppState,
    actor: &crate::authorization::Actor,
    share_id: String,
    relative_path: Option<String>,
    range_header: Option<String>,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Result<axum::response::Response, ApiError> {
    let local_record = tokio::task::spawn_blocking({
        let share_id = share_id.clone();
        move || share::find_explicit_for_file_read(&share_id)
    })
    .await
    .unwrap_or_default();
    if let Some(record) = local_record {
        require_actor(
            actor,
            crate::authorization::Action::SessionContentRead,
            &session_authorization_resource(state, &record.session_id).await,
        )?;
        if record.kind == share::ShareKind::Folder {
            let child_target =
                share::resolve_explicit_child_path(&record, relative_path.as_deref());
            if let Ok(ref target) = child_target
                && target.is_dir()
            {
                let auth_query = preserved_share_auth_query(query);
                let suffix = auth_query_to_suffix(&auth_query);
                let location = if target.join("index.html").is_file() {
                    let child = match relative_path.as_deref() {
                        None | Some("") => "index.html".to_string(),
                        Some(p) => format!("{}/index.html", p.trim_matches('/')),
                    };
                    format!(
                        "/api/share/item/{}/view/{}{}",
                        crate::url_encoding::encode(&share_id, true),
                        crate::url_encoding::encode_path(&child),
                        suffix
                    )
                } else {
                    let clean = relative_path.as_deref().unwrap_or("").trim_matches('/');
                    let path_part = if clean.is_empty() {
                        String::new()
                    } else {
                        format!("path={}", crate::url_encoding::encode_path(clean))
                    };
                    let query_part = if path_part.is_empty() {
                        auth_query_to_suffix(&auth_query)
                    } else if auth_query.is_empty() {
                        format!("?{path_part}")
                    } else {
                        format!("?{path_part}{auth_query}")
                    };
                    format!(
                        "/api/share/item/{}/browse{}",
                        crate::url_encoding::encode(&share_id, true),
                        query_part
                    )
                };
                let resp = (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(header::LOCATION, location)],
                )
                    .into_response();
                return Ok(attach_share_auth_cookie(resp, state, headers));
            }
        }
        let content = tokio::task::spawn_blocking(move || {
            share::read_explicit_file(&record, relative_path.as_deref())
        })
        .await
        .map_err(|e| ApiError::internal(format!("read share {share_id}: {e}")))?
        .map_err(|e| ApiError::forbidden(format!("view {share_id}: {e}")))?;
        return Ok(attach_share_auth_cookie(
            share_content_response(content, range_header),
            state,
            headers,
        ));
    }

    let (peer, item) = match remote_share_owner(state, &share_id).await {
        Some(found) => found,
        // The mirror only reflects currently-connected peers. A copy hydrated
        // by an earlier successful fetch still serves.
        None => {
            if let Some(response) = fetch_cloud_share(
                state,
                actor,
                &share_id,
                "view",
                relative_path.as_deref().unwrap_or(""),
            )
            .await?
            {
                if let Some(location) = response.location.as_deref()
                    && (300..400).contains(&response.status)
                {
                    // the owner's folder views redirect to a local-relative
                    // page, which this daemon serves through the same lane.
                    let resp = (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, location.to_string())],
                    )
                        .into_response();
                    return Ok(attach_share_auth_cookie(resp, state, headers));
                }
                let response = require_success_status(response)?;
                return Ok(attach_share_auth_cookie(
                    share_content_response(
                        share::ShareFileContent {
                            mime_type: response.content_type,
                            bytes: response.body,
                        },
                        range_header,
                    ),
                    state,
                    headers,
                ));
            }
            return serve_hydrated_share_or_not_found(
                state,
                actor,
                &share_id,
                relative_path.as_deref(),
                range_header,
                headers,
            )
            .await;
        }
    };
    if !peer.is_online() {
        if let Some(response) = hydrated_file_fallback(
            state,
            &share_id,
            &item,
            relative_path.as_deref(),
            range_header.clone(),
            headers,
        )
        .await
        {
            return Ok(response);
        }
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: format!("peer machine {} is currently offline", peer.machine_id),
        });
    }
    let session_id = item.session_id.as_deref().ok_or_else(|| {
        ApiError::internal(format!("remote share {share_id} has no owning session"))
    })?;
    require_actor(
        actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(state, session_id).await,
    )?;
    // the first chunk is fetched where the request starts. a player's
    // `bytes=0-1` probe and its seek to a trailing moov box used to pull 2 MB
    // from offset 0 off the owner before the range was even read.
    let (first_offset, first_len) = range_header
        .as_deref()
        .and_then(remote_range_fetch_window)
        .unwrap_or((0, REMOTE_SHARE_CHUNK_BYTES));
    let first_chunk = match fetch_remote_share_chunk(
        state,
        actor,
        &peer.machine_id,
        session_id,
        &share_id,
        relative_path.as_deref(),
        first_offset,
        first_len,
    )
    .await
    {
        Ok(chunk) => chunk,
        Err(error) => {
            if let Some(response) = hydrated_file_fallback(
                state,
                &share_id,
                &item,
                relative_path.as_deref(),
                range_header.clone(),
                headers,
            )
            .await
            {
                return Ok(response);
            }
            return Err(error);
        }
    };
    // a start at or past the end comes back empty and answers 416 below.
    if first_chunk.bytes.is_empty() && first_chunk.offset < first_chunk.total_bytes {
        return Err(ApiError::internal(format!(
            "remote share {share_id} returned an empty first chunk"
        )));
    }
    if let Some(ref range_str) = range_header {
        if let Some((start, end)) = parse_range_header(range_str, first_chunk.total_bytes) {
            return Ok(attach_share_auth_cookie(
                remote_share_stream_response(
                    state.clone(),
                    actor.clone(),
                    peer.machine_id.clone(),
                    session_id.to_string(),
                    share_id,
                    relative_path,
                    first_chunk,
                    Some((start, end)),
                ),
                state,
                headers,
            ));
        }
        let headers_resp = [
            (
                header::CONTENT_RANGE,
                format!("bytes */{}", first_chunk.total_bytes),
            ),
            (header::CONTENT_TYPE, first_chunk.mime_type),
        ];
        return Ok(attach_share_auth_cookie(
            (StatusCode::RANGE_NOT_SATISFIABLE, headers_resp, Vec::new()).into_response(),
            state,
            headers,
        ));
    }

    let view_is_root_file = item.kind == share::ShareKind::File
        && relative_path
            .as_deref()
            .map(|path| path.trim_matches('/').is_empty())
            .unwrap_or(true);
    if view_is_root_file && first_chunk.total_bytes > 0 {
        if first_chunk.bytes.len() as u64 == first_chunk.total_bytes {
            let stored = tokio::task::spawn_blocking({
                let share_id = share_id.to_string();
                let path = item.path.clone();
                let mime_type = first_chunk.mime_type.clone();
                let session_id = session_id.to_string();
                let bytes = first_chunk.bytes.clone();
                move || {
                    share::store_hydrated_share_blob(
                        &share_id,
                        path.as_deref(),
                        &mime_type,
                        &session_id,
                        &bytes,
                    )
                }
            })
            .await;
            if matches!(stored, Ok(Ok(()))) {
                tracing::debug!(
                    share_id,
                    bytes = first_chunk.bytes.len(),
                    "hydrated remote share bytes in single chunk"
                );
            }
            return Ok(attach_share_auth_cookie(
                share_content_response(
                    share::ShareFileContent {
                        mime_type: first_chunk.mime_type,
                        bytes: first_chunk.bytes,
                    },
                    None,
                ),
                state,
                headers,
            ));
        } else {
            return Ok(attach_share_auth_cookie(
                remote_share_stream_response(
                    state.clone(),
                    actor.clone(),
                    peer.machine_id.clone(),
                    session_id.to_string(),
                    share_id,
                    relative_path,
                    first_chunk,
                    None,
                ),
                state,
                headers,
            ));
        }
    }

    Ok(attach_share_auth_cookie(
        remote_share_stream_response(
            state.clone(),
            actor.clone(),
            peer.machine_id.clone(),
            session_id.to_string(),
            share_id,
            relative_path,
            first_chunk,
            None,
        ),
        state,
        headers,
    ))
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct FederatedShareChunk {
    pub(super) mime_type: String,
    pub(super) bytes_b64: String,
    #[serde(default)]
    pub(super) offset: u64,
    #[serde(default)]
    pub(super) total_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct DecodedFederatedShareChunk {
    pub(super) mime_type: String,
    pub(super) bytes: Vec<u8>,
    pub(super) offset: u64,
    pub(super) total_bytes: u64,
}

struct RemoteShareStreamState {
    state: AppState,
    actor: crate::authorization::Actor,
    machine_id: String,
    session_id: String,
    share_id: String,
    relative_path: Option<String>,
    next_offset: u64,
    end_offset: u64,
    pending: Option<Bytes>,
}

/// Send a share read to the machine that holds the artifact. The owning
/// session may live elsewhere (an explicit `--session` on another machine), so
/// the session id only carries authorization, never the route. The peer is
/// re-resolved per attempt so a reconnect does not pin a dead link.
async fn route_share_data_request(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    session_id: &str,
    kind: DataRequestKind,
    params: Json,
) -> Result<Json, RemoteDataError> {
    retry_remote_data_request(|| async {
        // same identical-read cap as session-routed federated reads, so a slow
        // holder cannot accumulate pending share requests up to the timeout.
        let key = federated_data_inflight_key(session_id, kind, &params);
        let _inflight =
            try_acquire_remote_data_slot(&state.remote_data_inflight, key).ok_or_else(|| {
                RemoteDataError::transport(format!(
                    "remote {kind:?} for {session_id} busy: at in-flight cap; retry"
                ))
            })?;
        let peer = state.peers.read().await.get(machine_id).cloned();
        let Some(peer) = peer.filter(|peer| peer.is_online()) else {
            return Err(RemoteDataError::transport(format!(
                "share machine {machine_id} is offline"
            )));
        };
        peer_data_request(&peer, actor, session_id, kind, params.clone()).await
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_remote_share_chunk(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: &str,
    session_id: &str,
    share_id: &str,
    relative_path: Option<&str>,
    offset: u64,
    max_bytes: usize,
) -> Result<DecodedFederatedShareChunk, ApiError> {
    let payload = route_share_data_request(
        state,
        actor,
        machine_id,
        session_id,
        DataRequestKind::ShareView,
        serde_json::json!({
            "share_id": share_id,
            "path": relative_path,
            "offset": offset,
            "max_bytes": max_bytes.max(1),
        }),
    )
    .await
    .map_err(|err| {
        err.api(
            StatusCode::BAD_GATEWAY,
            &format!("view remote share {share_id}"),
        )
    })?;
    decode_federated_share_chunk(payload)
}

/// Serve previously-hydrated bytes for a remote file share whose live fetch
/// failed or whose peer is offline. Returns `None` when there is nothing
/// usable, in which case the caller returns its original error. The caller
/// authorized this read before fetching, so no second check is needed.
/// Non-file shares and folder children never hydrate and always fall through.
async fn hydrated_file_fallback(
    state: &AppState,
    share_id: &str,
    item: &share::ShareItem,
    relative_path: Option<&str>,
    range_header: Option<String>,
    headers: &HeaderMap,
) -> Option<axum::response::Response> {
    if item.kind != share::ShareKind::File {
        return None;
    }
    if !relative_path.unwrap_or("").trim_matches('/').is_empty() {
        return None;
    }
    let blob = tokio::task::spawn_blocking({
        let share_id = share_id.to_string();
        move || share::read_hydrated_share_blob(&share_id)
    })
    .await
    .ok()??;
    tracing::debug!(share_id, "serving remote share from hydrated bytes");
    let mime_type = item
        .mime_type
        .clone()
        .or(blob.mime_type)
        .unwrap_or_else(|| "application/octet-stream".to_string());
    Some(attach_share_auth_cookie(
        share_content_response(
            share::ShareFileContent {
                mime_type,
                bytes: blob.bytes,
            },
            range_header,
        ),
        state,
        headers,
    ))
}

/// Serve hydrated bytes when the federation mirror has no entry at all (peer
/// disconnected or never mirrored). Fails closed without the stored owning
/// session: bytes without an authorization context are not served.
/// Read a share the owner serves under `/api/share/item/{id}` over the cloud
/// capability lane, for a coordinator holding no peer link to the owner.
/// `None` when this machine owns the share or no verified route reaches the
/// owner, so the caller falls through to its own not-found path. The status
/// is unjudged: a folder view answers 307 with the page to open instead.
pub(super) async fn fetch_cloud_share(
    state: &AppState,
    actor: &crate::authorization::Actor,
    share_id: &str,
    mode: &str,
    path: &str,
) -> Result<Option<crate::fleet::CapabilityFetchResponse>, ApiError> {
    let Some((_, session_id, _)) = share::parse_explicit_share_id(share_id) else {
        return Ok(None);
    };
    let Ok(target) = remote_capability_target(state, &session_id).await else {
        return Ok(None);
    };
    require_actor(
        actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(state, &session_id).await,
    )?;
    let mut args = serde_json::json!({ "resource_id": share_id, "mode": mode });
    let path = path.trim_matches('/');
    if !path.is_empty() {
        args["path"] = path.into();
    }
    fetch_remote_answer(
        state,
        crate::fleet::CapabilityTarget {
            machine_id: target.machine_id,
            session_id: None,
        },
        crate::fleet::CapabilityFetchKind::Share,
        args,
        crate::fleet::MAX_FETCH_BODY_BYTES,
        crate::session::now_ms().saturating_add(30_000),
        None,
    )
    .await
    .map(Some)
}

async fn serve_hydrated_share_or_not_found(
    state: &AppState,
    actor: &crate::authorization::Actor,
    share_id: &str,
    relative_path: Option<&str>,
    range_header: Option<String>,
    headers: &HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    if !relative_path.unwrap_or("").trim_matches('/').is_empty() {
        return Err(ApiError::not_found(format!("share {share_id}")));
    }
    let blob = tokio::task::spawn_blocking({
        let share_id = share_id.to_string();
        move || share::read_hydrated_share_blob(&share_id)
    })
    .await
    .map_err(|e| ApiError::internal(format!("read hydrated share {share_id}: {e}")))?
    .ok_or_else(|| ApiError::not_found(format!("share {share_id}")))?;
    let (session_id, mime_type) = match (blob.session_id, blob.mime_type) {
        (Some(session_id), Some(mime_type)) => (session_id, mime_type),
        _ => return Err(ApiError::not_found(format!("share {share_id}"))),
    };
    require_actor(
        actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(state, &session_id).await,
    )?;
    Ok(attach_share_auth_cookie(
        share_content_response(
            share::ShareFileContent {
                mime_type,
                bytes: blob.bytes,
            },
            range_header,
        ),
        state,
        headers,
    ))
}

pub(super) fn decode_federated_share_chunk(
    payload: serde_json::Value,
) -> Result<DecodedFederatedShareChunk, ApiError> {
    let wire = serde_json::from_value::<FederatedShareChunk>(payload)
        .map_err(|e| ApiError::internal(format!("decode remote share chunk: {e}")))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(wire.bytes_b64.as_bytes())
        .map_err(|e| ApiError::internal(format!("decode remote share chunk bytes: {e}")))?;
    let total_bytes = wire.total_bytes.unwrap_or(bytes.len() as u64);
    Ok(DecodedFederatedShareChunk {
        mime_type: wire.mime_type,
        bytes,
        offset: wire.offset,
        total_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn remote_share_stream_response(
    state: AppState,
    actor: crate::authorization::Actor,
    machine_id: String,
    session_id: String,
    share_id: String,
    relative_path: Option<String>,
    first_chunk: DecodedFederatedShareChunk,
    range: Option<(u64, u64)>,
) -> axum::response::Response {
    let total_bytes = first_chunk.total_bytes;
    let mime_type = first_chunk.mime_type.clone();
    if total_bytes == 0 {
        let mut response = axum::response::Response::new(Body::empty());
        *response.status_mut() = StatusCode::OK;
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&mime_type)
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
        );
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        return response;
    }
    let (status, start_offset, end_offset) = match range {
        Some((start, end)) => (StatusCode::PARTIAL_CONTENT, start, end + 1),
        None => (StatusCode::OK, 0, total_bytes),
    };
    let first_chunk_end = first_chunk
        .offset
        .saturating_add(first_chunk.bytes.len() as u64);
    let pending = if start_offset >= first_chunk.offset && start_offset < first_chunk_end {
        let start = (start_offset - first_chunk.offset) as usize;
        let take = (end_offset - start_offset) as usize;
        Some(Bytes::copy_from_slice(
            &first_chunk.bytes[start..first_chunk.bytes.len().min(start + take)],
        ))
    } else {
        None
    };
    let next_offset = start_offset + pending.as_ref().map_or(0, |bytes| bytes.len() as u64);
    let stream = futures::stream::unfold(
        RemoteShareStreamState {
            state,
            actor,
            machine_id,
            session_id,
            share_id,
            relative_path,
            next_offset,
            end_offset,
            pending,
        },
        |mut state| async move {
            if let Some(chunk) = state.pending.take() {
                return Some((Ok::<Bytes, std::io::Error>(chunk), state));
            }
            if state.next_offset >= state.end_offset {
                return None;
            }
            let remaining = (state.end_offset - state.next_offset) as usize;
            match fetch_remote_share_chunk(
                &state.state,
                &state.actor,
                &state.machine_id,
                &state.session_id,
                &state.share_id,
                state.relative_path.as_deref(),
                state.next_offset,
                remaining.min(REMOTE_SHARE_CHUNK_BYTES),
            )
            .await
            {
                Ok(chunk) => {
                    if chunk.offset != state.next_offset {
                        return Some((
                            Err(std::io::Error::other(format!(
                                "remote share {} returned offset {} for requested {}",
                                state.share_id, chunk.offset, state.next_offset
                            ))),
                            state,
                        ));
                    }
                    if chunk.bytes.is_empty() {
                        return Some((
                            Err(std::io::Error::other(format!(
                                "remote share {} returned an empty chunk at offset {}",
                                state.share_id, state.next_offset
                            ))),
                            state,
                        ));
                    }
                    let take = chunk.bytes.len().min(remaining);
                    state.next_offset = state.next_offset.saturating_add(take as u64);
                    Some((Ok(Bytes::copy_from_slice(&chunk.bytes[..take])), state))
                }
                Err(error) => Some((Err(std::io::Error::other(error.message)), state)),
            }
        },
    );
    let mut response = axum::response::Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some((start, end)) = range
        && let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total_bytes}"))
    {
        headers.insert(header::CONTENT_RANGE, value);
    }
    if let Ok(length) = HeaderValue::from_str(&(end_offset - start_offset).to_string()) {
        headers.insert(header::CONTENT_LENGTH, length);
    }
    response
}

fn share_content_response(
    content: share::ShareFileContent,
    range_header: Option<String>,
) -> axum::response::Response {
    let total = content.bytes.len() as u64;
    if total == 0 {
        let headers = [
            (header::CONTENT_TYPE, content.mime_type),
            (header::ACCEPT_RANGES, "bytes".to_string()),
        ];
        return (headers, content.bytes).into_response();
    }
    if let Some(ref range_str) = range_header {
        if let Some((start, end)) = parse_range_header(range_str, total) {
            let slice = &content.bytes[start as usize..=end as usize];
            let headers = [
                (header::CONTENT_TYPE, content.mime_type),
                (
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total}"),
                ),
                (header::ACCEPT_RANGES, "bytes".to_string()),
            ];
            return (StatusCode::PARTIAL_CONTENT, headers, slice.to_vec()).into_response();
        }
        // Unsatisifable range — return 416 Range Not Satisfiable
        let headers = [
            (header::CONTENT_RANGE, format!("bytes */{total}")),
            (header::CONTENT_TYPE, content.mime_type),
        ];
        return (StatusCode::RANGE_NOT_SATISFIABLE, headers, Vec::new()).into_response();
    }
    // No Range header — full file with Accept-Ranges
    let headers = [
        (header::CONTENT_TYPE, content.mime_type),
        (header::ACCEPT_RANGES, "bytes".to_string()),
    ];
    (headers, content.bytes).into_response()
}

/// Parse a `bytes=<start>-<end>` Range header value.
/// Returns `Some((start_inclusive, end_inclusive))` or `None` for unsatisfiable ranges.
/// Where and how much to fetch first for an explicit `bytes=N-` or `bytes=N-M`
/// range, before the total size is known. A suffix range needs the total, so
/// it returns `None` and the caller fetches from the start.
pub(super) fn remote_range_fetch_window(value: &str) -> Option<(u64, usize)> {
    let range_spec = value.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (start, end) = range_spec.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let len = match end.trim() {
        "" => REMOTE_SHARE_CHUNK_BYTES,
        end => {
            let end: u64 = end.parse().ok()?;
            if end < start {
                return None;
            }
            // `bytes=0-<u64::MAX>` is a valid header, so the span saturates.
            (end - start)
                .saturating_add(1)
                .min(REMOTE_SHARE_CHUNK_BYTES as u64) as usize
        }
    };
    Some((start, len))
}

pub(super) fn parse_range_header(value: &str, total: u64) -> Option<(u64, u64)> {
    let stripped = value.strip_prefix("bytes=")?;
    // Only handle the first range (spec allows multiple; single is the common case)
    let range_spec = stripped.split(',').next()?.trim();
    if range_spec.is_empty() {
        return None;
    }
    // Suffix range: `bytes=-N` (last N bytes)
    if let Some(suffix_str) = range_spec.strip_prefix('-') {
        let suffix: u64 = suffix_str.trim().parse().ok()?;
        if suffix == 0 || suffix > total {
            return None;
        }
        return Some((total - suffix, total - 1));
    }
    let mut parts = range_spec.splitn(2, '-');
    let start: u64 = parts.next()?.trim().parse().ok()?;
    let end_str = parts.next()?.trim();
    if end_str.is_empty() {
        // Open-ended: `bytes=N-` (from N to end)
        if start >= total {
            return None;
        }
        return Some((start, total - 1));
    }
    let end: u64 = end_str.parse().ok()?;
    if start > end || start >= total {
        return None;
    }
    Some((start, end.min(total - 1)))
}

#[derive(serde::Deserialize)]
pub(super) struct ShareViewQuery {
    /// optional project id; when provided, the path is project-root-relative.
    pub(super) project_id: Option<String>,
    // only an explicit source-file request can select source-aware redaction.
    pub(super) content: Option<String>,
    worktree_id: Option<String>,
    #[serde(default)]
    preview: bool,
}

/// `GET /api/share/view/{*path}` — serve a workspace file for inline preview.
pub(super) async fn share_view_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::Path(path): axum::extract::Path<String>,
    axum::extract::Query(query): axum::extract::Query<ShareViewQuery>,
    headers: HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let source_file = query.content.as_deref() == Some("source");
    let tree = query.content.as_deref() == Some("tree");
    if query.preview && !source_file {
        return Err(ApiError::bad_request("preview requires source content"));
    }
    if (source_file || tree || query.worktree_id.is_some()) && query.project_id.is_none() {
        return Err(ApiError::bad_request(
            "source, tree and worktree reads require project_id",
        ));
    }
    let range_header = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let file_path = if let Some(project_id) = query.project_id.as_deref() {
        let mut worktree_hint = query.worktree_id.as_deref();
        if let Some(worktree_id) = query.worktree_id.as_deref()
            && let Some(machine_id) =
                projected_resource_owner(&state, "worktrees", "worktree_id", worktree_id).await?
            && machine_id != state.machine_id.as_ref()
        {
            // route live remote worktrees to the machine that holds them, and
            // fall back to the project's primary checkout if the worktree or
            // file is gone there.
            if let Ok(response) = fetch_remote_workspace_view(
                &state,
                &actor,
                machine_id,
                project_id,
                &path,
                query.content.as_deref(),
                Some(worktree_id),
                query.preview,
            )
            .await
            {
                return Ok(response);
            }
            worktree_hint = None;
        }
        let project = match workspace_project(&state, project_id).await? {
            WorkspaceProject::Local(project) => project,
            WorkspaceProject::Remote(machine_id) => {
                return fetch_remote_workspace_view(
                    &state,
                    &actor,
                    machine_id,
                    project_id,
                    &path,
                    query.content.as_deref(),
                    worktree_hint,
                    query.preview,
                )
                .await;
            }
        };
        require_actor(
            &actor,
            crate::authorization::Action::WorkspaceRead,
            &crate::authorization::Resource::project(
                project_id,
                Some(state.machine_id.to_string()),
            ),
        )?;
        let mut resolved = None;
        if let Some(worktree_id) = worktree_hint {
            let sessions = gather_live_sessions(&state, SessionKindFilter::Worker).await;
            if let Some(worktree) = crate::worktrees::find_worktree(
                worktree_id,
                std::slice::from_ref(&project),
                &sessions,
            )
            .filter(|worktree| {
                !worktree.worktree_deleted
                    && worktree
                        .machine_id
                        .as_deref()
                        .is_none_or(|id| id == state.machine.id())
            }) {
                require_actor(
                    &actor,
                    crate::authorization::Action::WorkspaceRead,
                    &crate::authorization::Resource::worktree(
                        worktree_id,
                        Some(project_id.to_string()),
                        Some(state.machine.id().to_string()),
                    ),
                )?;
                if let Some(ws) = share::implicit_workspace_path_root(FsPath::new(
                    worktree.git_root.as_deref().unwrap_or(&worktree.path),
                )) {
                    resolved = resolve_workspace_file(&ws, &path)?;
                }
            }
        }
        if let Some(canon) = resolved {
            canon
        } else {
            let ws =
                share::implicit_workspace_root(&project, state.machine.id()).ok_or_else(|| {
                    ApiError::forbidden(format!(
                        "project {project_id} is not a local, narrowly scoped workspace"
                    ))
                })?;
            resolve_workspace_file(&ws, &path)?
                .ok_or_else(|| ApiError::not_found(format!("cannot resolve path {path}")))?
        }
    } else {
        require_actor(
            &actor,
            crate::authorization::Action::WorkspaceRead,
            &crate::authorization::Resource::machine(state.machine_id.as_ref()),
        )?;
        let cleaned = path
            .strip_prefix('/')
            .unwrap_or(&path)
            .replace("..", "")
            .replace("~", "");
        let mut resolved = None;
        for project in combined_projects(&state).await {
            let Some(ws) = share::implicit_workspace_root(&project, state.machine.id()) else {
                continue;
            };
            let candidate = ws.join(&cleaned);
            let Ok(canon) = candidate.canonicalize() else {
                continue;
            };
            if canon.is_file() && canon.starts_with(&ws) {
                resolved = Some(canon);
                break;
            }
        }
        resolved
            .ok_or_else(|| ApiError::not_found(format!("file {path} not found in any workspace")))?
    };

    if tree {
        let entries = tokio::task::spawn_blocking(move || workspace_tree(&file_path))
            .await
            .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))??;
        return Ok(axum::Json(serde_json::json!({ "entries": entries })).into_response());
    }
    share_file_response(file_path, range_header, source_file, query.preview).await
}

fn resolve_workspace_file(ws: &FsPath, path: &str) -> Result<Option<PathBuf>, ApiError> {
    let Ok(canon) = ws.join(path).canonicalize() else {
        return Ok(None);
    };
    if !canon.starts_with(ws) {
        return Err(ApiError::forbidden(format!(
            "path {path} resolves outside workspace"
        )));
    }
    Ok(Some(canon))
}

#[allow(clippy::too_many_arguments)]
async fn fetch_remote_workspace_view(
    state: &AppState,
    actor: &crate::authorization::Actor,
    machine_id: String,
    project_id: &str,
    path: &str,
    content: Option<&str>,
    worktree_id: Option<&str>,
    preview: bool,
) -> Result<axum::response::Response, ApiError> {
    require_actor(
        actor,
        crate::authorization::Action::WorkspaceRead,
        &crate::authorization::Resource::project(project_id, Some(machine_id.clone())),
    )?;
    if let Some(worktree_id) = worktree_id {
        require_actor(
            actor,
            crate::authorization::Action::WorkspaceRead,
            &crate::authorization::Resource::worktree(
                worktree_id,
                Some(project_id.to_string()),
                Some(machine_id.clone()),
            ),
        )?;
    }
    let mut args =
        serde_json::json!({ "project_id": project_id, "path": path, "content": content });
    if let Some(worktree_id) = worktree_id {
        args["worktree_id"] = serde_json::json!(worktree_id);
    }
    if preview {
        args["preview"] = serde_json::json!(true);
    }
    let response = fetch_remote_body(
        state,
        crate::fleet::CapabilityTarget {
            machine_id,
            session_id: None,
        },
        crate::fleet::CapabilityFetchKind::WorkspaceFile,
        args,
        // redaction markers can outgrow the secrets they replace.
        if preview {
            4 * WORKSPACE_PREVIEW_BYTES as usize
        } else {
            crate::fleet::MAX_FETCH_BODY_BYTES
        },
        crate::session::now_ms().saturating_add(30_000),
        None,
    )
    .await?;
    let mut output_headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&response.content_type) {
        output_headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&response.body.len().to_string()) {
        output_headers.insert(header::CONTENT_LENGTH, value);
    }
    Ok((StatusCode::OK, output_headers, response.body).into_response())
}

/// The direct children of a workspace directory that git tracks or would
/// track, folders first, so a browser never lists ignored build output.
fn workspace_tree(dir: &FsPath) -> Result<Vec<serde_json::Value>, ApiError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            ".",
        ])
        .output()
        .map_err(|e| ApiError::internal(format!("git ls-files: {e}")))?;
    if !output.status.success() {
        return Err(ApiError::bad_request(format!(
            "{} is not a git checkout directory",
            dir.display()
        )));
    }
    let mut dirs = std::collections::BTreeSet::new();
    let mut files = std::collections::BTreeSet::new();
    for path in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = String::from_utf8_lossy(path);
        match path.split_once('/') {
            Some((name, _)) => dirs.insert(name.to_string()),
            None => files.insert(path.into_owned()),
        };
    }
    let mut entries: Vec<serde_json::Value> = dirs
        .into_iter()
        .map(|name| serde_json::json!({ "name": name, "dir": true }))
        .collect();
    entries.extend(files.into_iter().map(|name| {
        let size = fs::metadata(dir.join(&name)).map(|meta| meta.len()).ok();
        serde_json::json!({ "name": name, "dir": false, "size": size })
    }));
    Ok(entries)
}

const WORKSPACE_PREVIEW_BYTES: u64 = 2048;
const WORKSPACE_PREVIEW_LINES: usize = 10;

/// the first lines of a source file for a chat card: a cut multibyte
/// character at the byte cap is dropped, and a key block whose end falls past
/// the cut is dropped whole so its body never escapes redaction.
fn source_preview(bytes: &[u8]) -> Option<String> {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    if text.contains('\0') {
        return None;
    }
    let mut text: String = text
        .split_inclusive('\n')
        .take(WORKSPACE_PREVIEW_LINES)
        .collect();
    if let Some(begin) = text.rfind("-----BEGIN ")
        && !text[begin..].contains("-----END ")
    {
        text.truncate(begin);
    }
    Some(crate::redaction::redact_source_file(&text))
}

async fn share_file_response(
    file_path: PathBuf,
    range_header: Option<String>,
    source_file: bool,
    preview: bool,
) -> Result<axum::response::Response, ApiError> {
    use tokio::io::AsyncReadExt;
    let mime = share::mime_from_extension(&file_path);
    if source_file && !file_path.is_file() {
        return Err(ApiError::not_found("source path is not a regular file"));
    }
    let read_error =
        |e: std::io::Error| ApiError::not_found(format!("read {}: {e}", file_path.display()));
    let body = if source_file && preview {
        let mut head = Vec::with_capacity(WORKSPACE_PREVIEW_BYTES as usize);
        tokio::fs::File::open(&file_path)
            .await
            .map_err(read_error)?
            .take(WORKSPACE_PREVIEW_BYTES)
            .read_to_end(&mut head)
            .await
            .map_err(read_error)?;
        head
    } else {
        tokio::fs::read(&file_path).await.map_err(read_error)?
    };

    let body = if source_file && preview {
        source_preview(&body)
            .ok_or_else(|| ApiError::bad_request("source file must be UTF-8 text"))?
            .into_bytes()
    } else if source_file {
        let text = std::str::from_utf8(&body)
            .ok()
            .filter(|text| !text.contains('\0'))
            .ok_or_else(|| ApiError::bad_request("source file must be UTF-8 text"))?;
        crate::redaction::redact_source_file(text).into_bytes()
    } else if mime.starts_with("text/") || mime == "application/json" {
        let s = String::from_utf8_lossy(&body);
        crate::redaction::redact(&s).into_bytes()
    } else {
        body
    };

    let content = share::ShareFileContent {
        mime_type: mime.to_string(),
        bytes: body,
    };
    Ok(share_content_response(content, range_header))
}

fn preserved_share_auth_query(raw_query: Option<&str>) -> String {
    let Some(raw_query) = raw_query else {
        return String::new();
    };
    let kept: Vec<&str> = raw_query
        .split('&')
        .filter(|part| {
            part.starts_with("token=")
                || part.starts_with("access_token=")
                || part.starts_with("agentbus_pin=")
        })
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("&{}", kept.join("&"))
    }
}

fn auth_query_to_suffix(auth_query: &str) -> String {
    if let Some(rest) = auth_query.strip_prefix('&') {
        format!("?{rest}")
    } else {
        auth_query.to_string()
    }
}

fn attach_share_auth_cookie(
    response: axum::response::Response,
    state: &AppState,
    headers: &HeaderMap,
) -> axum::response::Response {
    attach_share_auth_cookie_token(response, state.token.as_deref(), headers)
}

fn attach_share_auth_cookie_token(
    mut response: axum::response::Response,
    token: Option<&str>,
    headers: &HeaderMap,
) -> axum::response::Response {
    if let Some(token) = token
        && token_from_cookie(headers).is_none()
        && let Ok(value) = HeaderValue::from_str(&format!(
            "ab_proxy={token}; Path=/api/share/; HttpOnly; SameSite=Lax"
        ))
    {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(super) async fn zero_health_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::response::Response, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    Ok(match state.sync_engine.health().await {
        Ok(()) => match state.sync_engine.health_payload() {
            Ok(payload) => axum::Json(payload).into_response(),
            Err(error) => (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({
                    "ok": false,
                    "error": error.to_string(),
                })),
            )
                .into_response(),
        },
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({
                "ok": false,
                "error": error.to_string(),
            })),
        )
            .into_response(),
    })
}

/// Shared HTTP client for the site reverse-proxy. Redirects are *not* followed —
/// we pass 3xx responses through to the WebView after rewriting `Location` to
/// stay on the proxy origin (see [`rewrite_proxy_location`]).
fn site_proxy_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // every upstream this client dials is a loopback dev server (the
            // only site producers are the loopback-gated sites::expose and the
            // localhost auto-sites), and dev TLS is self-signed or local-CA,
            // never a public chain. without this an https site 502s on cert
            // verification and the phone paints nothing. loopback bytes never
            // leave the machine, so there is no network attacker to verify
            // against.
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// `ANY /api/sites/{site_id}/proxy/{*path}` — reverse-proxy a live site through
/// the daemon origin.
///
/// Why this exists: a site's canonical URL is `http://localhost:<port>` (the dev
/// server on the daemon machine). The simulator and desktop share that loopback,
/// but on a **real device** `localhost` is the phone — so the raw URL is a dead
/// white box (W9 review / SITE findings). The app instead points its WebView at
/// `<daemon>/api/sites/<id>/proxy/`, which the daemon (already reachable from the
/// phone, with the bearer) reverse-proxies to the site's loopback port.
///
/// Auth rides the daemon's normal bearer: the initial navigation carries
/// `?token=`, and we set a path-scoped `ab_proxy` cookie so the page's own
/// subresource requests authenticate (see [`auth_middleware`] / [`token_from_cookie`]).
///
/// Real dev servers (One/Vite) are made to work end-to-end by four cooperating
/// layers, each covering what the others can't (see [`rewrite_proxied_html`]):
///   1. content-type sniff — Vite/One omit a content-type on the SSR document, so
///      GETs without one are buffered and sniffed ([`looks_like_html`]) and the
///      HTML is still rewritten (otherwise the whole page streamed verbatim and
///      every root-absolute URL escaped to the daemon origin).
///   2. static rewrite — root-absolute URLs in HTML attributes, inline `style`,
///      `<style>` and proxied CSS bodies are re-pointed at the proxy.
///   3. import map (with an identity entry so already-proxied specifiers aren't
///      double-prefixed) — absolute ES-module specifiers resolve through the proxy.
///   4. a runtime shim ([`runtime_interceptor_script`]) — re-points URLs the app
///      builds at runtime (`fetch`/XHR, element src/href, CSS-in-JS) and strips
///      the proxy prefix from `location.pathname` so client-side routers render
///      the same route the server did (a path-prefixed pathname matches none).
///
/// Out of scope: dev-server HMR websockets (the page renders; use the Reload
/// control instead of live reload), and assets a *Web Worker* loads with
/// root-absolute URLs — the shim runs on the main thread only, so a Skia/stowe
/// engine fetching from a worker still resolves against the worker's origin.
pub(super) async fn site_proxy_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let Some((site_id, upstream_path)) = parse_site_proxy_path(uri.path()) else {
        return proxy_plain(StatusCode::NOT_FOUND, "not a site proxy path");
    };
    let site = {
        let sites = state.sites.read().await;
        sites.iter().find(|s| s.site_id == site_id).cloned()
    };
    let Some(site) = site else {
        return proxy_plain(
            StatusCode::NOT_FOUND,
            "no such live site (the session may have ended)",
        );
    };
    if let Err(error) = require_actor(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &session_authorization_resource(&state, &site.session_id).await,
    ) {
        return error.into_response();
    }

    let proxy_base = format!("/api/sites/{site_id}/proxy");
    let query = strip_auth_query(uri.query());
    let upstream_url = format!(
        "{}://{}:{}{}{}",
        site.scheme,
        site.host,
        site.port,
        upstream_path,
        query.map(|q| format!("?{q}")).unwrap_or_default(),
    );

    let reqwest_method = match reqwest::Method::from_bytes(method.as_str().as_bytes()) {
        Ok(m) => m,
        Err(_) => return proxy_plain(StatusCode::BAD_REQUEST, "bad method"),
    };
    let mut builder = site_proxy_client().request(reqwest_method, &upstream_url);
    let upstream_origin = format!("{}://{}:{}", site.scheme, site.host, site.port);
    for (name, value) in &headers {
        if should_skip_proxy_request_header(name.as_str()) {
            continue;
        }
        if name == header::ORIGIN {
            builder = builder.header(header::ORIGIN, &upstream_origin);
            continue;
        }
        if name == header::REFERER {
            builder = builder.header(header::REFERER, &upstream_url);
            continue;
        }
        if name == header::COOKIE {
            if let Some(filtered) = strip_proxy_cookie(value.to_str().unwrap_or("")) {
                builder = builder.header(header::COOKIE, filtered);
            }
            continue;
        }
        builder = builder.header(name, value);
    }
    if !body.is_empty() {
        builder = builder.body(body);
    }

    let response = match builder.send().await {
        Ok(response) => response,
        Err(err) => {
            return proxy_plain(
                StatusCode::BAD_GATEWAY,
                &format!(
                    "site unreachable at {}://{}:{} — {err}",
                    site.scheme, site.host, site.port
                ),
            );
        }
    };

    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    // Capture the upstream headers up front: `response.bytes()` consumes the
    // response, so we can't read headers afterwards.
    let upstream_headers = response.headers().clone();
    let content_type = upstream_headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let content_type_lower = content_type.to_ascii_lowercase();
    let is_html_ct = method == Method::GET && content_type_lower.contains("text/html");
    // CSS is buffered + rewritten too: a stylesheet's `url(/asset)` references are
    // root-absolute and bypass `<base>` just like the HTML's, so they must be
    // re-pointed at the proxy (SITE-ABS).
    let is_css = method == Method::GET && content_type_lower.contains("text/css");
    // Vite/One serve the SSR document with NO content-type at all (verified on the
    // real sites). Without a type the document was streamed verbatim and every
    // root-absolute URL escaped to the daemon origin → 401. Buffer GETs that lack
    // a content-type so we can sniff for an HTML document and still rewrite it.
    let maybe_doc = method == Method::GET && content_type.trim().is_empty();
    let buffer = is_html_ct || is_css || maybe_doc;

    // Buffered (rewritable/sniffable) bodies are read before building the response
    // so we can recompute content-length / content-type and sniff the type.
    // Everything else keeps the streaming response. `response` is consumed by
    // exactly one branch so it stays valid for whichever path runs.
    let (buffered, stream_response) = if buffer {
        match response.bytes().await {
            Ok(bytes) => (Some(bytes), None),
            Err(err) => {
                return proxy_plain(
                    StatusCode::BAD_GATEWAY,
                    &format!("body read failed — {err}"),
                );
            }
        }
    } else {
        (None, Some(response))
    };
    let is_html = is_html_ct
        || buffered
            .as_ref()
            .is_some_and(|bytes| maybe_doc && looks_like_html(bytes));

    let mut out = axum::response::Response::builder().status(status);
    for (name, value) in &upstream_headers {
        if should_skip_proxy_response_header(name.as_str()) {
            continue;
        }
        // content-length is recomputed for any buffered body.
        if buffer && name == header::CONTENT_LENGTH {
            continue;
        }
        // content-type is re-set below for rewritten HTML/CSS (with a charset).
        if (is_html || is_css) && name == header::CONTENT_TYPE {
            continue;
        }
        if name == header::LOCATION {
            if let Ok(loc) = value.to_str() {
                out = out.header(
                    header::LOCATION,
                    rewrite_proxy_location(loc, &site, &proxy_base),
                );
            }
            continue;
        }
        out = out.header(name, value);
    }
    // Set the auth cookie once (first request that lacks it), so the page's
    // subresources reach the proxy authenticated. Skip when the daemon has no
    // token (loopback dev) — nothing to authenticate.
    if let Some(token) = state.token.as_deref()
        && token_from_cookie(&headers).is_none()
    {
        out = out.header(
            header::SET_COOKIE,
            format!("ab_proxy={token}; Path={proxy_base}; HttpOnly; SameSite=Lax"),
        );
    }

    match buffered {
        // HTML: re-point every root-absolute URL (attributes, <style> url(), import
        // map, runtime shim). Declare the charset so WKWebView doesn't fall back to
        // Latin-1 and render mojibake (SITE-2).
        Some(bytes) if is_html => {
            let text = String::from_utf8_lossy(&bytes);
            let rewritten = rewrite_proxied_html(&text, &proxy_base);
            out = out.header(
                header::CONTENT_TYPE,
                ensure_charset(&content_type, "text/html"),
            );
            out.body(Body::from(rewritten)).unwrap_or_else(|_| {
                proxy_plain(StatusCode::INTERNAL_SERVER_ERROR, "proxy build failed")
            })
        }
        // CSS: re-point url()/@import references that bypass relative resolution.
        Some(bytes) if is_css => {
            let text = String::from_utf8_lossy(&bytes);
            let rewritten = rewrite_css_urls(&text, &proxy_base);
            out = out.header(
                header::CONTENT_TYPE,
                ensure_charset(&content_type, "text/css"),
            );
            out.body(Body::from(rewritten)).unwrap_or_else(|_| {
                proxy_plain(StatusCode::INTERNAL_SERVER_ERROR, "proxy build failed")
            })
        }
        // Buffered to sniff but not an HTML/CSS document — emit unchanged.
        Some(bytes) => out.body(Body::from(bytes)).unwrap_or_else(|_| {
            proxy_plain(StatusCode::INTERNAL_SERVER_ERROR, "proxy build failed")
        }),
        // Everything else streams straight through.
        None => {
            let response = stream_response.expect("non-buffered response is kept for streaming");
            out.body(Body::from_stream(response.bytes_stream()))
                .unwrap_or_else(|_| {
                    proxy_plain(StatusCode::INTERNAL_SERVER_ERROR, "proxy build failed")
                })
        }
    }
}

fn proxy_plain(status: StatusCode, message: &str) -> axum::response::Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        message.to_string(),
    )
        .into_response()
}

/// Split a proxy request path into `(site_id, upstream_path)`. The site id has
/// no `/`, so the first `/proxy` segment is the boundary; the remainder is the
/// origin-form path forwarded upstream (`/` when proxying the site root).
fn parse_site_proxy_path(path: &str) -> Option<(String, String)> {
    let after = path.strip_prefix("/api/sites/")?;
    let (site_id, tail) = after.split_once("/proxy")?;
    if site_id.is_empty() || site_id.contains('/') {
        return None;
    }
    // tail is "" (bare `/proxy`) or must be a real sub-path beginning with `/`.
    if !tail.is_empty() && !tail.starts_with('/') {
        return None;
    }
    let upstream = if tail.is_empty() {
        "/".to_string()
    } else {
        tail.to_string()
    };
    Some((site_id.to_string(), upstream))
}

/// Drop the daemon auth params (`token`/`access_token`) from a query string so
/// the daemon bearer is never forwarded to the proxied dev server.
fn strip_auth_query(query: Option<&str>) -> Option<String> {
    let query = query?;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|part| {
            let key = part.split_once('=').map(|(k, _)| k).unwrap_or(part);
            key != "token" && key != "access_token"
        })
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("&"))
    }
}

/// strip daemon credentials and preserve the preview site's cookies.
fn strip_proxy_cookie(cookie: &str) -> Option<String> {
    let kept: Vec<&str> = cookie
        .split(';')
        .map(str::trim)
        .filter(|part| {
            !part.is_empty()
                && !part.starts_with("ab_proxy=")
                && !part.starts_with(crate::web_assets::COOKIE_PREFIX)
        })
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("; "))
    }
}

/// Rewrite a `Location` redirect so it stays on the proxy origin: strip the
/// site's own loopback origin or prefix a root-relative path with the proxy
/// base. Relative and foreign-origin locations pass through unchanged.
fn rewrite_proxy_location(location: &str, site: &SiteRecord, proxy_base: &str) -> String {
    for scheme in ["http", "https"] {
        for host in [site.host.as_str(), "localhost", "127.0.0.1"] {
            let origin = format!("{scheme}://{host}:{}", site.port);
            if let Some(rest) = location.strip_prefix(&origin) {
                let rest = if rest.is_empty() { "/" } else { rest };
                return format!("{proxy_base}{rest}");
            }
        }
    }
    if location.starts_with('/') {
        return format!("{proxy_base}{location}");
    }
    location.to_string()
}

/// Rewrite a proxied HTML document so every asset it references loads back
/// through the proxy. Built SPAs (and the Team Machine GUI itself) hard-code
/// *root-absolute* URLs (`/assets/index-abc.js`) that resolve against the
/// document origin and so hit the daemon root, not the site (SITE-ABS). Two
/// transforms cover it:
///   1. rewrite root-absolute URLs in element attributes (`src`/`href`/…) and in
///      `<style>`/`url(/…)` to `{proxy_base}/…` — `<script>` *bodies* are left
///      verbatim so JS like `el.href = "/x"` is never mistaken for markup, but a
///      `<script src>` attribute on the tag itself is still rewritten;
///   2. inject an import map (`"/" → "{proxy_base}/"`) so a dev server's absolute
///      ES-module specifiers (`import "/src/main.tsx"`) resolve through the proxy
///      without rewriting JS bytes.
///
/// No `<base>` is injected: the document is always loaded under the proxy path
/// with a trailing slash, so *relative* URLs already resolve back through the
/// proxy at the correct directory depth (a fixed `<base>` would mis-resolve them
/// on deep paths). Out of scope (like HMR — use Reload): absolute URLs a script
/// *fetches at runtime* (`fetch("/api/…")`), which no static rewrite can see.
fn rewrite_proxied_html(html: &str, proxy_base: &str) -> String {
    let body = rewrite_html_segments(html, proxy_base);

    // Runtime URL interceptor: the static rewrite + import map only cover URLs in
    // the initial HTML and static ES-module specifiers. Real apps build URLs at
    // runtime — React-rendered `<img src="/…">`, `fetch("/…")`, CSS-in-JS
    // `url(/…)` — that resolve against the document ORIGIN (the daemon) and 401
    // instead of reaching the site. This shim runs before any app code and
    // re-points root-absolute URLs back through the proxy (SITE-RUNTIME).
    let shim = runtime_interceptor_script(proxy_base);

    // A page that ships its own import map owns module resolution; keep theirs but
    // still install the runtime shim.
    let inject = if body.to_ascii_lowercase().contains("importmap") {
        shim
    } else {
        // Import map so absolute ES-module specifiers (`import "/src/x"`) resolve
        // through the proxy. The identity entry (`{proxy_base}/` → itself) is the
        // longest-prefix match for URLs the app already built under the proxy base
        // (One derives its base from `location.pathname`), so those are NOT
        // re-prefixed — without it the catch-all `/`→base rule, whose normalized
        // key is the origin root, double-prefixes them into
        // `…/proxy/api/sites/…/proxy/src/x` (SITE-IMPORTMAP).
        let import_map = format!(
            "<script type=\"importmap\">{{\"imports\":{{\"/\":\"{proxy_base}/\",\"{proxy_base}/\":\"{proxy_base}/\"}}}}</script>"
        );
        format!("{import_map}{shim}")
    };
    let lower = body.to_ascii_lowercase();
    let insert_at =
        anchor_insert_pos(&lower, "<head").or_else(|| anchor_insert_pos(&lower, "<html"));
    match insert_at {
        Some(pos) => {
            let mut out = String::with_capacity(body.len() + inject.len());
            out.push_str(&body[..pos]);
            out.push_str(&inject);
            out.push_str(&body[pos..]);
            out
        }
        None => format!("{inject}{body}"),
    }
}

/// Client-side shim injected at the top of every proxied HTML document. It
/// re-points **runtime-built** root-absolute URLs (`/x` → `{proxy_base}/x`) that
/// the static HTML/CSS rewrite and import map cannot see: `fetch`/`XHR` calls,
/// dynamically created/assigned element `src`/`href`/`srcset`, and CSS `url()`
/// added through the CSSOM or runtime `<style>` injection. Already-proxied,
/// protocol-relative (`//`), and external URLs are left untouched. same-origin
/// absolute URLs and URL objects use the same proxy path as root-relative URLs.
fn runtime_interceptor_script(proxy_base: &str) -> String {
    // `__PROXY_BASE__` is the only substitution; the site id is `[A-Za-z0-9-]` so
    // it embeds safely inside the JS string literal.
    const JS: &str = r#"<script>(function(){
var B="__PROXY_BASE__",S=B+"/",O=location.origin;
// SPA routing: client routers read location.pathname to pick the route. Under a
// path-prefix proxy that pathname carries the proxy base (`/api/sites/<id>/proxy/…`),
// which matches no route, so the client renders an empty/not-found tree over the
// (correct) server-rendered one. Strip the prefix before any app code runs so the
// router sees the same path the server rendered (`/…`); every outgoing request is
// re-prefixed below, so the app safely lives in this virtual root (SITE-ROUTE).
try{var lp=location.pathname;if(lp===B||lp.indexOf(S)===0){var rest=lp.slice(B.length)||"/";var q=location.search.replace(/[?&]token=[^&]*/g,"");if(q.charAt(0)==="&")q="?"+q.slice(1);history.replaceState(history.state,"",rest+q+location.hash);}}catch(e){}
function rw(u){
  if(u&&typeof u.href==="string"&&typeof u.pathname==="string")u=u.href;
  if(typeof u!=="string"||u.length===0)return u;
  var original=u;
  if(u.charCodeAt(0)===47){
    if(u.charCodeAt(1)===47)return u;          // protocol-relative "//"
  }else{
    if(u.indexOf(O)!==0)return u;
    var next=u.charCodeAt(O.length);
    if(u.length!==O.length&&next!==47&&next!==63&&next!==35)return u;
    u=u.slice(O.length);
    if(u.charCodeAt(0)!==47)u="/"+u;
  }
  if(u===B||u.indexOf(S)===0)return original;  // already proxied
  return B+u;
}
function rwss(v){
  if(typeof v!=="string")return v;
  return v.split(",").map(function(p){p=p.trim();var i=p.search(/\s/);return i<0?rw(p):rw(p.slice(0,i))+p.slice(i);}).join(", ");
}
function rwcss(s){
  if(typeof s!=="string"||s.indexOf("url(/")<0&&s.indexOf("@import")<0)return s;
  return s.replace(/url\(\s*(['"]?)(\/[^\/'"][^'")]*)\1\s*\)/g,function(m,q,u){return "url("+q+rw(u)+q+")";})
          .replace(/@import\s+(['"])(\/[^\/][^'"]*)\1/g,function(m,q,u){return "@import "+q+rw(u)+q;});
}
var f=window.fetch;
// request bodies remain caller-owned; only GET/HEAD Request objects are rewritten.
if(f)window.fetch=function(i,o){try{if(typeof i==="string"||i&&typeof i.href==="string"&&typeof i.pathname==="string")i=rw(i);else if(i&&typeof i.url==="string"){var n=rw(i.url);if(n!==i.url&&(i.method==="GET"||i.method==="HEAD"))i=new Request(n,i);}}catch(e){}return f.call(this,i,o);};
var xo=XMLHttpRequest.prototype.open;
XMLHttpRequest.prototype.open=function(){if(arguments.length>1)arguments[1]=rw(arguments[1]);return xo.apply(this,arguments);};
function pp(P,k,ss){if(!P)return;var d=Object.getOwnPropertyDescriptor(P,k);if(!d||!d.set)return;Object.defineProperty(P,k,{configurable:true,enumerable:d.enumerable,get:d.get,set:function(v){d.set.call(this,(ss?rwss:rw)(String(v)));}});}
pp(window.HTMLImageElement&&HTMLImageElement.prototype,"src");
pp(window.HTMLImageElement&&HTMLImageElement.prototype,"srcset",true);
pp(window.HTMLScriptElement&&HTMLScriptElement.prototype,"src");
pp(window.HTMLLinkElement&&HTMLLinkElement.prototype,"href");
pp(window.HTMLMediaElement&&HTMLMediaElement.prototype,"src");
pp(window.HTMLSourceElement&&HTMLSourceElement.prototype,"src");
pp(window.HTMLSourceElement&&HTMLSourceElement.prototype,"srcset",true);
pp(window.HTMLIFrameElement&&HTMLIFrameElement.prototype,"src");
pp(window.HTMLEmbedElement&&HTMLEmbedElement.prototype,"src");
pp(window.HTMLObjectElement&&HTMLObjectElement.prototype,"data");
pp(window.HTMLTrackElement&&HTMLTrackElement.prototype,"src");
var sa=Element.prototype.setAttribute;
Element.prototype.setAttribute=function(n,v){var k=(""+n).toLowerCase();if(k==="src"||k==="href"||k==="poster"||k==="action"||k==="formaction"||k==="data"||k==="background"||k==="xlink:href")v=rw(""+v);else if(k==="srcset")v=rwss(""+v);return sa.call(this,n,v);};
var sn=Element.prototype.setAttributeNS;
Element.prototype.setAttributeNS=function(ns,n,v){var k=(""+n).toLowerCase();if(k==="href"||k==="src")v=rw(""+v);return sn.call(this,ns,n,v);};
var ir=window.CSSStyleSheet&&CSSStyleSheet.prototype.insertRule;
if(ir)CSSStyleSheet.prototype.insertRule=function(r,i){return ir.call(this,rwcss(r),i);};
var rs=window.CSSStyleSheet&&CSSStyleSheet.prototype.replaceSync;
if(rs)CSSStyleSheet.prototype.replaceSync=function(t){return rs.call(this,rwcss(t));};
var sp=window.CSSStyleDeclaration&&CSSStyleDeclaration.prototype.setProperty;
if(sp)CSSStyleDeclaration.prototype.setProperty=function(p,v,pr){return sp.call(this,p,rwcss(v),pr);};
var ct=window.CSSStyleDeclaration&&Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype,"cssText");
if(ct&&ct.set)Object.defineProperty(CSSStyleDeclaration.prototype,"cssText",{configurable:true,get:ct.get,set:function(v){ct.set.call(this,rwcss(""+v));}});
try{var mo=new MutationObserver(function(ms){for(var a=0;a<ms.length;a++){var nn=ms[a].addedNodes;for(var b=0;b<nn.length;b++){var nd=nn[b];if(nd.nodeType===1&&nd.tagName==="STYLE"&&nd.textContent&&nd.textContent.indexOf("url(/")>-1){var t=rwcss(nd.textContent);if(t!==nd.textContent)nd.textContent=t;}}}});mo.observe(document.documentElement||document,{childList:true,subtree:true});}catch(e){}
})();</script>"#;
    JS.replace("__PROXY_BASE__", proxy_base)
}

/// Sniff whether a body with no usable content-type is an HTML document. Only
/// consulted when the upstream omitted a content-type on a GET (the One/Vite SSR
/// document), so it stays conservative: just the document start.
fn looks_like_html(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(512)];
    let text = String::from_utf8_lossy(head);
    let trimmed = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("<!doctype html")
        || lower.starts_with("<html")
        || lower.starts_with("<!doctype")
}

/// Ensure a content-type carries `charset=utf-8` (falling back to `default_type`
/// when the upstream omitted the type entirely). Used for re-emitted HTML/CSS.
fn ensure_charset(original: &str, default_type: &str) -> String {
    let base = if original.trim().is_empty() {
        default_type
    } else {
        original
    };
    if base.to_ascii_lowercase().contains("charset") {
        base.to_string()
    } else {
        format!("{base}; charset=utf-8")
    }
}

/// Walk an HTML document segment by segment, rewriting attribute URLs in markup
/// and `url()` inside `<style>` bodies, while leaving `<script>` bodies verbatim
/// (their opening-tag `src` attribute is still rewritten). ASCII-lowercasing
/// preserves byte offsets, so the lowercased scan indexes the original safely.
fn rewrite_html_segments(html: &str, proxy_base: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + 128);
    let mut i = 0usize;
    while i < html.len() {
        let next_script = lower[i..].find("<script").map(|p| i + p);
        let next_style = lower[i..].find("<style").map(|p| i + p);
        let next = match (next_script, next_style) {
            (Some(a), Some(b)) => Some((a.min(b), a <= b)),
            (Some(a), None) => Some((a, true)),
            (None, Some(b)) => Some((b, false)),
            (None, None) => None,
        };
        let Some((tag_start, is_script)) = next else {
            out.push_str(&rewrite_attr_urls(&html[i..], proxy_base));
            break;
        };
        // markup up to the tag: rewrite attribute URLs.
        out.push_str(&rewrite_attr_urls(&html[i..tag_start], proxy_base));
        // the opening tag itself (`<script src="/x.js">`) — rewrite its attrs.
        let open_end = match lower[tag_start..].find('>') {
            Some(g) => tag_start + g + 1,
            None => html.len(),
        };
        out.push_str(&rewrite_attr_urls(&html[tag_start..open_end], proxy_base));
        if open_end >= html.len() {
            break;
        }
        // the element body, up to (not including) the closing tag.
        let close = if is_script { "</script" } else { "</style" };
        let body_end = lower[open_end..]
            .find(close)
            .map(|rel| open_end + rel)
            .unwrap_or(html.len());
        let body = &html[open_end..body_end];
        if is_script {
            out.push_str(body); // never touch JS source
        } else {
            out.push_str(&rewrite_css_urls(body, proxy_base));
        }
        // the closing tag is plain markup handled on the next loop iteration.
        i = body_end;
    }
    out
}

/// Re-point a single URL value at the proxy: root-absolute paths (`/x`) gain the
/// proxy base; protocol-relative (`//cdn`), absolute (`http://`), and relative
/// (handled by `<base>`) URLs pass through.
fn rewrite_absolute_url(value: &str, proxy_base: &str) -> String {
    if value.starts_with('/') && !value.starts_with("//") {
        format!("{proxy_base}{value}")
    } else {
        value.to_string()
    }
}

/// Rewrite a `srcset` (`url descriptor, url descriptor, …`), re-pointing each
/// candidate's URL while keeping its width/density descriptor.
fn rewrite_srcset(value: &str, proxy_base: &str) -> String {
    value
        .split(',')
        .map(|candidate| {
            let candidate = candidate.trim();
            match candidate.split_once(char::is_whitespace) {
                Some((url, descriptor)) => {
                    format!(
                        "{} {}",
                        rewrite_absolute_url(url, proxy_base),
                        descriptor.trim()
                    )
                }
                None => rewrite_absolute_url(candidate, proxy_base),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Rewrite root-absolute URLs in the quoted values of URL-bearing HTML
/// attributes (`src`, `href`, `srcset`, …) to ride through the proxy. Inline
/// `style="…"` attributes carry CSS `url(/…)` (e.g. React-rendered
/// `background-image`), so those are run through the CSS rewriter too (SITE-STYLE).
fn rewrite_attr_urls(segment: &str, proxy_base: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)\b(src|href|srcset|poster|action|formaction|manifest|background|cite|data)(\s*=\s*)("|')([^"']*)("|')"#,
        )
        .unwrap()
    });
    let urls = re.replace_all(segment, |caps: &regex::Captures| {
        let name = &caps[1];
        let eq = &caps[2];
        let open = &caps[3];
        let value = &caps[4];
        let close = &caps[5];
        let rewritten = if name.eq_ignore_ascii_case("srcset") {
            rewrite_srcset(value, proxy_base)
        } else {
            rewrite_absolute_url(value, proxy_base)
        };
        format!("{name}{eq}{open}{rewritten}{close}")
    });
    rewrite_inline_style_attrs(&urls, proxy_base)
}

/// Rewrite CSS `url(/…)` inside inline `style="…"` / `style='…'` attributes. The
/// regex crate has no backreferences, so the two quote styles are handled by two
/// passes, each excluding its own quote from the value (well-formed HTML can't
/// embed the surrounding quote unescaped).
fn rewrite_inline_style_attrs(segment: &str, proxy_base: &str) -> String {
    static DQ: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static SQ: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let dq = DQ.get_or_init(|| regex::Regex::new(r#"(?i)\bstyle(\s*=\s*)"([^"]*)""#).unwrap());
    let sq = SQ.get_or_init(|| regex::Regex::new(r#"(?i)\bstyle(\s*=\s*)'([^']*)'"#).unwrap());
    // skip the work entirely when there's no candidate url() in a style attr.
    if !segment.contains("url(") {
        return segment.to_string();
    }
    let step = dq.replace_all(segment, |caps: &regex::Captures| {
        format!(
            "style{}\"{}\"",
            &caps[1],
            rewrite_css_urls(&caps[2], proxy_base)
        )
    });
    sq.replace_all(&step, |caps: &regex::Captures| {
        format!(
            "style{}'{}'",
            &caps[1],
            rewrite_css_urls(&caps[2], proxy_base)
        )
    })
    .into_owned()
}

/// Rewrite root-absolute URLs in CSS — `url(/x)` references and `@import "/x"`
/// statements — to ride through the proxy. Applied to `<style>` blocks and to
/// proxied stylesheet responses.
fn rewrite_css_urls(css: &str, proxy_base: &str) -> String {
    static URL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static IMPORT_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // Match through the path only (not the closing quote/paren), so the tail is
    // preserved verbatim. The regex crate has no lookahead, so `//cdn` is matched
    // here but left unchanged by `rewrite_absolute_url`.
    let url_re =
        URL_RE.get_or_init(|| regex::Regex::new(r#"(?i)url\(\s*("|'|)(/[^"')]*)"#).unwrap());
    let import_re =
        IMPORT_RE.get_or_init(|| regex::Regex::new(r#"(?i)@import\s+("|')(/[^"']*)"#).unwrap());
    let step1 = url_re.replace_all(css, |caps: &regex::Captures| {
        format!(
            "url({}{}",
            &caps[1],
            rewrite_absolute_url(&caps[2], proxy_base)
        )
    });
    import_re
        .replace_all(&step1, |caps: &regex::Captures| {
            format!(
                "@import {}{}",
                &caps[1],
                rewrite_absolute_url(&caps[2], proxy_base)
            )
        })
        .into_owned()
}

/// Byte offset just past the closing `>` of the first `tag_open` element in the
/// lowercased HTML, if any.
fn anchor_insert_pos(lower_html: &str, tag_open: &str) -> Option<usize> {
    let start = lower_html.find(tag_open)?;
    let gt = lower_html[start..].find('>')?;
    Some(start + gt + 1)
}

/// Request headers we never forward upstream: hop-by-hop (reuse the tunnel's
/// list), the host (reqwest sets it from the upstream URL), `accept-encoding`
/// (force identity so HTML `<base>` injection is byte-safe), and `authorization`
/// and internal actor/federation credentials (which must not reach the app).
fn should_skip_proxy_request_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    should_skip_tunnel_header(&lower)
        || lower.starts_with("x-team-machine-")
        || lower.starts_with("x-agentbus-")
        || matches!(
            lower.as_str(),
            "host"
                | "accept-encoding"
                | "authorization"
                | "proxy-authorization"
                | "sec-websocket-protocol"
        )
}

/// Response headers we drop: hop-by-hop and the framing controls that no longer
/// apply once we've re-streamed the body.
fn should_skip_proxy_response_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    should_skip_tunnel_header(&lower) || matches!(lower.as_str(), "content-encoding")
}

#[cfg(test)]
mod site_proxy_tests {
    use super::{parse_cloud_site_proxy_request, should_skip_proxy_request_header};
    use axum::body::Bytes;

    fn cloud_envelope(metadata: serde_json::Value, body: &[u8]) -> Bytes {
        let metadata = serde_json::to_vec(&metadata).unwrap();
        let mut envelope = Vec::with_capacity(4 + metadata.len() + body.len());
        envelope.extend_from_slice(&(metadata.len() as u32).to_be_bytes());
        envelope.extend_from_slice(&metadata);
        envelope.extend_from_slice(body);
        Bytes::from(envelope)
    }

    #[tokio::test]
    async fn source_preview_reads_a_bounded_head_of_ten_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.ts");
        // a full read would reject the NUL past the byte cap as binary.
        let mut file: Vec<u8> = (0..40)
            .flat_map(|i| format!("const line{i} = {i}\n").into_bytes())
            .collect();
        file.extend(std::iter::repeat_n(b'x', 4096));
        file.push(0);
        std::fs::write(&path, &file).unwrap();

        let response = super::share_file_response(path.clone(), None, true, true)
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        assert_eq!(text.lines().count(), 10);
        assert!(text.starts_with("const line0 = 0\n") && text.ends_with("const line9 = 9\n"));
        assert!(
            super::share_file_response(path, None, true, false)
                .await
                .is_err()
        );

        let key = "const a = 1\n-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n";
        assert_eq!(
            super::source_preview(key.as_bytes()).unwrap(),
            "const a = 1\n"
        );
    }

    #[test]
    fn cloud_site_proxy_confines_routes_and_daemon_credentials() {
        {
            let escaped = cloud_envelope(
                serde_json::json!({
                    "version": 1,
                    "method": "GET",
                    "path": "/api/sites/another-site/proxy/",
                    "query": "",
                    "headers": {}
                }),
                &[],
            );
            assert!(parse_cloud_site_proxy_request("site-ab-x-3000", escaped).is_err());
        }

        {
            for name in [
                "authorization",
                "X-Team-Machine-Actor-Token",
                "x-team-machine-machine-token",
                "x-team-machine-content-reader",
                "x-team-machine-cloud-writer",
                "sec-websocket-protocol",
                "proxy-authorization",
            ] {
                assert!(should_skip_proxy_request_header(name), "forwarded {name}");
            }
            assert!(!should_skip_proxy_request_header("content-type"));
            assert!(!should_skip_proxy_request_header("x-app-request-id"));
        }
    }
}

/// Idle gap between sites reconciles. Manual sites change on expose/unexpose
/// or session exit; auto sites follow the local-server scan cache. A short
/// poll keeps the tab/card appearing promptly without running extra probes.
pub(super) const SITES_RECONCILE_GAP: Duration = Duration::from_secs(3);
const SHARE_RECONCILE_FAILURE_GAP: Duration = Duration::from_secs(60);
const DERIVED_PROJECTION_RETRY_GAP: Duration = Duration::from_secs(5 * 60);
const DERIVED_SOURCE_MAINTENANCE_GAP: Duration = Duration::from_secs(30);
/// How often each daemon retires `auto_open` on day-old share deliveries.
/// Daily precision is plenty; the loop is a backstop, not a fast path.
const AUTO_OPEN_AGING_GAP: Duration = Duration::from_secs(15 * 60);

/// How often a participant checks whether its live session set moved and, if
/// so, sends the full snapshot (`FedClientMsg::SessionSync`) so a coordinator
/// that missed a `SessionStart` heals. Slower than the 400ms announce tick
/// because this is a repair path, not the fast path.
pub(super) const SESSION_SYNC_GAP: Duration = Duration::from_secs(15);

/// How often a participant resends its unchanged live session set, the repair
/// path for coordinator-side loss (see `FedClientMsg::SessionSync`). A change
/// still goes out on the next check and a reconnect sends everything fresh.
/// Every resend is the whole set, ~330 KB on primary-64.
pub(super) const UNCHANGED_RESYNC_GAP: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
enum SiteDelta {
    Exposed(SiteRecord),
    Updated(SiteRecord),
    Unexposed {
        site_id: String,
        machine_id: Option<String>,
    },
}

fn site_deltas(old: &[SiteRecord], new: &[SiteRecord]) -> Vec<SiteDelta> {
    let old_by_id: HashMap<&str, &SiteRecord> =
        old.iter().map(|s| (s.site_id.as_str(), s)).collect();
    let new_by_id: HashMap<&str, &SiteRecord> =
        new.iter().map(|s| (s.site_id.as_str(), s)).collect();

    let mut out = Vec::new();
    for site in new {
        match old_by_id.get(site.site_id.as_str()) {
            None => out.push(SiteDelta::Exposed(site.clone())),
            Some(previous) if **previous != *site => out.push(SiteDelta::Updated(site.clone())),
            Some(_) => {}
        }
    }
    for site in old {
        if !new_by_id.contains_key(site.site_id.as_str()) {
            out.push(SiteDelta::Unexposed {
                site_id: site.site_id.clone(),
                machine_id: site.machine_id.clone(),
            });
        }
    }
    out
}

async fn apply_sites(state: &AppState, sites: Vec<SiteRecord>) {
    let deltas = {
        let mut cache = state.sites.write().await;
        let deltas = site_deltas(&cache, &sites);
        *cache = sites;
        deltas
    };

    for delta in deltas {
        let seq = next_global_seq(state);
        let event = match delta {
            SiteDelta::Exposed(site) => WsEvent::SiteExposed {
                seq,
                origin_machine_id: site.machine_id.clone(),
                site,
            },
            SiteDelta::Updated(site) => WsEvent::SiteUpdated {
                seq,
                origin_machine_id: site.machine_id.clone(),
                site,
            },
            SiteDelta::Unexposed {
                site_id,
                machine_id,
            } => WsEvent::SiteUnexposed {
                seq,
                origin_machine_id: machine_id,
                site_id,
            },
        };
        let _ = state.global_tx.send(Arc::new(event));
    }
}

fn merge_manual_and_auto_sites(
    mut manual_sites: Vec<SiteRecord>,
    auto_sites: Vec<SiteRecord>,
) -> Vec<SiteRecord> {
    let manual_ports: HashSet<u16> = manual_sites.iter().map(|site| site.port).collect();
    manual_sites.extend(
        auto_sites
            .into_iter()
            .filter(|site| !manual_ports.contains(&site.port)),
    );
    manual_sites.sort_by(|a, b| {
        a.session_id
            .cmp(&b.session_id)
            .then(a.port.cmp(&b.port))
            .then(a.site_id.cmp(&b.site_id))
    });
    manual_sites
}

fn auto_expose_ports_from_config() -> Vec<u16> {
    Config::load()
        .map(|cfg| cfg.sites.auto_expose_ports)
        .unwrap_or_default()
}

pub(super) async fn sites_snapshot(state: &AppState) -> Vec<SiteRecord> {
    let manual_task = tokio::task::spawn_blocking(crate::sites::read_live);
    let ports_task = tokio::task::spawn_blocking(auto_expose_ports_from_config);
    let servers = state.local_servers.read().await.clone();
    let previous = state.sites.read().await.clone();
    let manual_sites = manual_task.await.unwrap_or_default();
    let ports = ports_task.await.unwrap_or_default();
    let auto_sites =
        sites::auto_exposed_sites_from_servers(&servers, &ports, &previous, events::now_ms());
    merge_manual_and_auto_sites(manual_sites, auto_sites)
}

/// Reconcile browsable sites into the `/api/sites` cache, emitting `site.*` WS
/// deltas. `sites::read_live` GCs files for ended manual sessions; auto sites
/// disappear when their port leaves the scanner cache or the config list.
pub(super) async fn sites_reconcile_loop(
    state: AppState,
    sites_mirror_tx: watch::Sender<Vec<SiteRecord>>,
) {
    loop {
        let sites = sites_snapshot(&state).await;
        apply_sites(&state, sites.clone()).await;
        sites_mirror_tx.send_replace(sites);
        time::sleep(SITES_RECONCILE_GAP).await;
    }
}

/// project the canonical local site cache without delaying its reconcile loop.
pub(super) async fn sites_sync_mirror_loop(
    state: AppState,
    mut sites_mirror_rx: watch::Receiver<Vec<SiteRecord>>,
) {
    while sites_mirror_rx.changed().await.is_ok() {
        let sites = sites_mirror_rx.borrow_and_update().clone();
        mirror_sites_to_sync(&state.sync_writer, &sites, state.machine.id()).await;
    }
}

pub(super) async fn share_reconcile_loop(state: AppState) {
    let mut local_shares = None;
    let mut local_generation = None;
    let mut next_local_maintenance = Instant::now();
    let mut last_projection: Option<Vec<(ShareItem, Option<String>)>> = None;
    let mut last_remote_generation = None;
    let mut last_pushed_snapshot: Option<Vec<ShareItem>> = None;
    let mut retry_at = Instant::now();
    loop {
        let cloud_configured = crate::cloud_outbox::is_configured();
        let observed_generation = tokio::task::spawn_blocking(share::explicit_store_generation)
            .await
            .unwrap_or_default();
        let now = Instant::now();
        let mut refreshed_local = false;
        if local_shares.is_none()
            || observed_generation != local_generation
            || now >= next_local_maintenance
        {
            match tokio::task::spawn_blocking(|| {
                expire_partial_attachments();
                let shares = share::reconcile_explicit()?;
                Ok::<_, anyhow::Error>((shares, share::explicit_store_generation()))
            })
            .await
            {
                Ok(Ok((shares, generation))) => {
                    local_shares = Some(shares);
                    local_generation = generation;
                    next_local_maintenance = now + DERIVED_SOURCE_MAINTENANCE_GAP;
                    refreshed_local = true;
                }
                Ok(Err(error)) => {
                    crate::tm_eprintln!("share reconcile failed: {error:#}");
                    time::sleep(SHARE_RECONCILE_FAILURE_GAP).await;
                    continue;
                }
                Err(error) => {
                    crate::tm_eprintln!("share reconcile task failed: {error}");
                    time::sleep(SHARE_RECONCILE_FAILURE_GAP).await;
                    continue;
                }
            }
        }
        let remote_generation = state
            .share_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        // An unchanged fleet does not need its thousands of shares cloned,
        // hashed and sorted every three seconds. Still check grace expiry on
        // each tick, and retry failed/cloud projections on their normal cadence.
        let retention_ms = tokio::task::spawn_blocking(disconnected_share_retention_ms)
            .await
            .ok()
            .flatten();
        if !refreshed_local
            && last_remote_generation == Some(remote_generation)
            && state.share_snapshot_pending.lock().await.is_empty()
            && (!cloud_configured || now < retry_at)
            && !state
                .retained_peer_shares
                .read()
                .await
                .values()
                .any(|entry| {
                    retained_peer_shares_expired(entry, crate::session::now_ms(), retention_ms)
                })
        {
            time::sleep(SITES_RECONCILE_GAP).await;
            continue;
        }
        let mut items = HashMap::new();
        let mut explicit_owners = HashMap::new();
        for record in local_shares
            .as_ref()
            .expect("local shares initialized before projection")
        {
            let item = record.as_item();
            let machine_id = item
                .machine_id
                .clone()
                .or_else(|| Some(state.machine.id().to_string()));
            if let Some(ref mid) = machine_id {
                explicit_owners.insert(item.share_id.clone(), mid.clone());
            }
            items.insert(item.share_id.clone(), item);
        }
        let mut cloud_keep: Vec<String> = explicit_owners
            .iter()
            .filter(|(_, machine_id)| machine_id.as_str() == state.machine.id())
            .map(|(share_id, _)| share_id.clone())
            .collect();
        cloud_keep.sort();
        for (item, machine_id) in remote_share_items(&state).await {
            explicit_owners
                .entry(item.share_id.clone())
                .or_insert(machine_id);
            items.entry(item.share_id.clone()).or_insert(item);
        }
        let mut projection = items
            .into_values()
            .map(|mut item| {
                let owner = explicit_owners.get(&item.share_id).cloned();
                if item.machine_id.is_none() {
                    item.machine_id = owner.clone();
                }
                (item, owner)
            })
            .collect::<Vec<_>>();
        projection.sort_by(|left, right| left.0.share_id.cmp(&right.0.share_id));
        let now = Instant::now();
        let projection_unchanged = last_projection.as_ref() == Some(&projection);
        let connecting_peers = std::mem::take(&mut *state.share_snapshot_pending.lock().await);
        let cloud_retry_due = cloud_configured && now >= retry_at;
        if projection_unchanged && !cloud_retry_due {
            last_remote_generation = Some(remote_generation);
            if connecting_peers.is_empty() {
                time::sleep(SITES_RECONCILE_GAP).await;
                continue;
            }
        }
        let snapshot = share_snapshot_view(&projection, state.machine.id());
        if !projection_unchanged || cloud_retry_due {
            let keep = projection
                .iter()
                .map(|(item, _)| item.share_id.clone())
                .collect::<Vec<_>>();
            // cloud retries republish the registry, while ordinary changes
            // write only the rows that changed.
            let pending = if cloud_retry_due {
                projection.clone()
            } else {
                let previous: HashMap<&str, &(ShareItem, Option<String>)> = last_projection
                    .as_ref()
                    .map(|rows| {
                        rows.iter()
                            .map(|row| (row.0.share_id.as_str(), row))
                            .collect()
                    })
                    .unwrap_or_default();
                projection
                    .iter()
                    .filter(|row| previous.get(row.0.share_id.as_str()) != Some(row))
                    .cloned()
                    .collect()
            };
            let mut landed = state.sync_writer.write_share_items_upsert(&pending).await;
            landed &= state
                .sync_writer
                .write_share_items_prune(&keep, &cloud_keep)
                .await;
            if landed {
                last_projection = Some(projection);
                last_remote_generation = Some(remote_generation);
                retry_at = now + DERIVED_PROJECTION_RETRY_GAP;
            }
        }
        push_share_snapshot(
            &state,
            snapshot,
            &mut last_pushed_snapshot,
            &connecting_peers,
        )
        .await;
        time::sleep(SITES_RECONCILE_GAP).await;
    }
}

/// Project the inbox into Zero, and fire the escalations that only come due
/// with the passage of time.
///
/// Repeat-based escalation is answered when the repeat arrives, because a
/// repeat is a write. "Nobody has looked at this in twenty minutes" only
/// becomes true while nothing is happening, so something has to come back and
/// ask, and this is that something.
/// Retire `auto_open` on share deliveries older than a day, on every machine
/// (origins age their own rows; the coordinator ages its federated replicas
/// the same way). The phone's watermark is the primary guard, but a resync
/// can surface rows it never saw, and a delivery flag that never expires
/// turns that backlog into a PiP-per-beat walk. Disarming is not reading:
/// rows stay in the inbox as history and eviction still protects unread work.
/// The same pass stops pinning questions whose asker on this machine ended
/// while parked on them; the decision stays open until someone answers it.
pub(super) async fn inbox_auto_open_aging_loop(participant: bool) {
    loop {
        let disarmed = tokio::task::spawn_blocking(|| {
            crate::inbox::disarm_stale_auto_open(crate::session::now_ms())
        })
        .await
        .unwrap_or_else(|error| {
            tracing::warn!("auto-open aging task failed: {error}");
            Ok(0)
        });
        match disarmed {
            Ok(0) => {}
            Ok(count) => tracing::info!("retired auto-open on {count} day-old share deliveries"),
            Err(error) => tracing::warn!("auto-open aging failed: {error:#}"),
        }
        let released = tokio::task::spawn_blocking(|| {
            crate::inbox::stop_waiting_for_ended_askers(|asker| {
                // an asker that handed off is still waiting through its
                // current run; only the whole chain ending releases the item.
                let current = crate::succession::current_or_self(asker);
                crate::session::load_record(&current)
                    .is_ok_and(|record| !crate::session::is_record_live(&record))
            })
        })
        .await
        .unwrap_or_else(|error| {
            tracing::warn!("ended-asker release task failed: {error}");
            Ok(Vec::new())
        });
        match released {
            Ok(items) if items.is_empty() => {}
            Ok(items) => {
                tracing::info!("released {} questions whose asker ended", items.len());
                // the reader holds a replica that only the origin can release.
                if participant {
                    for item in &items {
                        if let Err(error) = crate::inbox::queue_for_coordinator(item) {
                            tracing::warn!("forward ended-asker release failed: {error:#}");
                        }
                    }
                }
            }
            Err(error) => tracing::warn!("ended-asker release failed: {error:#}"),
        }
        time::sleep(AUTO_OPEN_AGING_GAP).await;
    }
}

pub(super) async fn inbox_reconcile_loop(state: AppState) {
    // the inbox holds thousands of items (megabytes) and this loop runs every
    // few seconds: it reads the shared snapshot, and compares contents only
    // when the store generation hands it a new copy.
    let mut items: Option<Arc<Vec<crate::inbox::InboxItem>>> = None;
    let mut last_projection: Option<Arc<Vec<crate::inbox::InboxItem>>> = None;
    let mut retry_at = Instant::now();
    loop {
        let cloud_configured = crate::cloud_outbox::is_configured();
        let loaded = tokio::task::spawn_blocking(crate::inbox::snapshot)
            .await
            .unwrap_or_default();
        if !items
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &loaded) || **current == *loaded)
        {
            items = Some(loaded);
        }
        let items = Arc::clone(items.as_ref().expect("inbox initialized before projection"));

        let now = Instant::now();
        if !last_projection
            .as_ref()
            .is_some_and(|last| Arc::ptr_eq(last, &items))
            || (cloud_configured && now >= retry_at)
        {
            let mut keep = Vec::new();
            let mut landed = true;
            for item in items.iter().filter(|item| item.withdrawn.is_none()) {
                keep.push(item.item_id.clone());
                landed &= state.sync_writer.write_inbox_item_upsert(item).await;
            }
            keep.sort();
            landed &= state.sync_writer.write_inbox_items_prune(&keep).await;
            if landed {
                last_projection = Some(Arc::clone(&items));
                retry_at = now + DERIVED_PROJECTION_RETRY_GAP;
            }
        }

        let due_items = Arc::clone(&items);
        let due = tokio::task::spawn_blocking(move || {
            crate::inbox::due_escalations_for(&due_items, crate::session::now_ms())
        })
        .await
        .unwrap_or_default();
        for (item, target) in due {
            let _ =
                tokio::task::spawn_blocking(move || match crate::inbox::escalate(&item, &target) {
                    Ok(Some(session_id)) => tracing::info!(
                        session_id,
                        "escalated an inbox item whose unresolved window elapsed"
                    ),
                    Ok(None) => {}
                    Err(error) => tracing::warn!("inbox escalation failed: {error:#}"),
                })
                .await;
        }

        time::sleep(SITES_RECONCILE_GAP).await;
    }
}
