use super::*;
use crate::crypto::constant_time_eq;

/// returns false in oneshot router tests where ConnectInfo is absent, keeping loopback bypass opt-in.
pub(super) fn peer_is_loopback(req: &axum::http::Request<axum::body::Body>) -> bool {
    req.extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .is_some_and(|info| info.0.ip().is_loopback())
}

/// tunnel proxies connect over loopback and stamp X-Team-Machine-Tunnel after stripping client copies so tunneled requests cannot inherit loopback trust.
pub(super) fn request_is_tunneled(req: &axum::http::Request<axum::body::Body>) -> bool {
    req.headers().contains_key("x-team-machine-tunnel")
}

fn trusted_local_transport(loopback: bool, headers: &HeaderMap) -> bool {
    loopback
        && !headers.contains_key("x-team-machine-tunnel")
        && headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .is_some_and(is_loopback_authority)
}

fn require_local_owner(
    state: &AppState,
    actor: &crate::authorization::Actor,
    peer: SocketAddr,
    headers: &HeaderMap,
    action: crate::authorization::Action,
) -> Result<(), ApiError> {
    if !trusted_local_transport(peer.ip().is_loopback(), headers)
        || actor.kind != crate::authorization::ActorKind::Service
        || actor.id != format!("daemon-client@{}", state.machine_id)
        || state.token.is_none()
    {
        return Err(ApiError::forbidden(
            "open Team Machine on the computer you want to pair",
        ));
    }
    require_remote_access(state, actor, action)
}

pub(super) fn require_remote_access(
    state: &AppState,
    actor: &crate::authorization::Actor,
    admin: crate::authorization::Action,
) -> Result<(), ApiError> {
    use crate::authorization::{Action, Resource, authorize};
    let machine = Resource::machine(state.machine_id.as_ref());
    let action = if authorize(actor, admin, &machine, session::now_ms()).allowed {
        admin
    } else {
        Action::MachineRemoteAccess
    };
    require_actor(actor, action, &machine)
}

#[derive(Deserialize)]
pub(super) struct CloudRowsQuery {
    pub(super) after: Option<u64>,
    pub(super) limit: Option<usize>,
}

#[derive(Serialize)]
pub(super) struct CloudRouteCandidatesV1 {
    pub(super) version: u8,
    tailscale_origins: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct ConnectProfileV3 {
    pub(super) version: u8,
    connection_url: String,
}

pub(super) async fn endpoints_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<federation::MachineEndpointsV1>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    resolve_machine_endpoints(&state)
        .await
        .map(axum::Json)
        .map_err(|error| ApiError::internal(format!("resolve endpoints: {error:#}")))
}

/// shared probe path so federation and /api/endpoints agree on live routes.
async fn resolve_machine_endpoints(state: &AppState) -> Result<federation::MachineEndpointsV1> {
    let port = state.self_port.load(std::sync::atomic::Ordering::SeqCst);
    if port == 0 {
        bail!("daemon port is not published yet");
    }
    let machine_id = state.machine_id.to_string();
    let name = state.machine.label().to_string();
    // probes block and run on every phone foreground, so keep them off the async worker.
    let (urls, tunnel_url) = tokio::task::spawn_blocking(move || {
        // probe every candidate in parallel so a stealth-dropping firewall costs one timeout instead of N.
        std::thread::scope(|scope| {
            let probes: Vec<_> = crate::commands::connect::live_candidate_urls(port)
                .into_iter()
                .map(|url| {
                    scope.spawn(move || {
                        crate::commands::connect::endpoint_answers(&url).then_some(url)
                    })
                })
                .collect();
            let tunnel_url = crate::commands::daemon_tunnel::public_endpoint()
                .map(|(url, _pin)| url)
                .filter(|url| crate::commands::daemon_tunnel::tunnel_answers(url));
            let urls = probes
                .into_iter()
                .filter_map(|probe| probe.join().ok().flatten())
                .collect();
            (urls, tunnel_url)
        })
    })
    .await
    .map_err(|error| anyhow::anyhow!("endpoint probe task failed: {error}"))?;
    Ok(federation::MachineEndpointsV1 {
        version: 1,
        machine_id,
        name,
        urls,
        tunnel_url,
        refreshed_at: unix_timestamp_secs(),
    })
}

/// ttl-cached endpoint probe for coordinator pulls; returns error on failure so coordinator keeps last-good.
pub(super) async fn cached_machine_endpoints(
    state: &AppState,
) -> Result<federation::MachineEndpointsV1> {
    if let Some(entry) = state.own_endpoints.read().await.clone()
        && entry.attempted_at.elapsed() <= FLEET_ENDPOINT_TTL
        && let Some(machine) = entry.machine
    {
        return Ok(federation::MachineEndpointsV1 {
            version: 1,
            machine_id: machine.machine_id,
            name: state.machine.label().to_string(),
            urls: machine.urls,
            tunnel_url: machine.tunnel_url,
            refreshed_at: machine.refreshed_at,
        });
    }
    let endpoints = resolve_machine_endpoints(state).await?;
    *state.own_endpoints.write().await = Some(PeerEndpointCache {
        machine: Some(fleet_machine_from_local(
            endpoints.clone(),
            federation::FleetEndpointRole::Participant,
        )),
        attempted_at: Instant::now(),
    });
    Ok(endpoints)
}

fn unix_timestamp_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn fleet_machine_from_local(
    endpoints: federation::MachineEndpointsV1,
    role: federation::FleetEndpointRole,
) -> federation::FleetMachineEndpointsV1 {
    federation::FleetMachineEndpointsV1 {
        machine_id: endpoints.machine_id,
        label: endpoints.name,
        role,
        online: true,
        urls: endpoints.urls,
        tunnel_url: endpoints.tunnel_url,
        refreshed_at: endpoints.refreshed_at,
        session_prefix: None,
    }
}

/// ttl-gated own-route probe; keeps last-good entry with original timestamp on failure.
async fn cached_own_fleet_machine(
    state: &AppState,
    role: federation::FleetEndpointRole,
) -> federation::FleetMachineEndpointsV1 {
    let cached = state.own_endpoints.read().await.clone();
    let mut machine = match cached {
        Some(entry) if Instant::now().duration_since(entry.attempted_at) <= FLEET_ENDPOINT_TTL => {
            entry
                .machine
                .unwrap_or_else(|| federation::FleetMachineEndpointsV1 {
                    machine_id: state.machine_id.to_string(),
                    label: state.machine.label().to_string(),
                    role,
                    online: true,
                    urls: Vec::new(),
                    tunnel_url: None,
                    refreshed_at: unix_timestamp_secs(),
                    session_prefix: None,
                })
        }
        _ => match resolve_machine_endpoints(state).await {
            Ok(endpoints) => {
                let machine = fleet_machine_from_local(endpoints, role);
                *state.own_endpoints.write().await = Some(PeerEndpointCache {
                    machine: Some(machine.clone()),
                    attempted_at: Instant::now(),
                });
                machine
            }
            Err(error) => {
                tracing::warn!("fleet endpoint probe failed for this machine: {error:#}");
                // return empty routes rather than unverified ones on probe failure.
                let last_good = cached.and_then(|entry| entry.machine);
                *state.own_endpoints.write().await = Some(PeerEndpointCache {
                    machine: last_good.clone(),
                    attempted_at: Instant::now(),
                });
                last_good.unwrap_or_else(|| federation::FleetMachineEndpointsV1 {
                    machine_id: state.machine_id.to_string(),
                    label: state.machine.label().to_string(),
                    role,
                    online: true,
                    urls: Vec::new(),
                    tunnel_url: None,
                    refreshed_at: unix_timestamp_secs(),
                    session_prefix: None,
                })
            }
        },
    };
    // role and label come from live state, not the cached probe.
    machine.label = state.machine.label().to_string();
    machine.role = role;
    machine.online = true;
    let prefix = state.machine.session_prefix();
    machine.session_prefix = (!prefix.is_empty()).then(|| prefix.to_string());
    machine
}

async fn local_fleet_catalog(
    state: &AppState,
    role: federation::FleetEndpointRole,
) -> federation::FleetEndpointsV1 {
    federation::FleetEndpointsV1 {
        version: 1,
        refreshed_at: unix_timestamp_secs(),
        coordinator_machine_id: state.machine_id.to_string(),
        machines: vec![cached_own_fleet_machine(state, role).await],
    }
}

pub(super) async fn cached_or_local_fleet_catalog(
    state: &AppState,
) -> federation::FleetEndpointsV1 {
    if let Some(catalog) = state.fleet_endpoints.read().await.clone() {
        return catalog;
    }
    let role = if state.participant {
        federation::FleetEndpointRole::Participant
    } else {
        federation::FleetEndpointRole::Coordinator
    };
    local_fleet_catalog(state, role).await
}

pub(super) async fn cache_pushed_fleet_catalog(
    state: &AppState,
    catalog: federation::FleetEndpointsV1,
) {
    if catalog.version == 1 {
        *state.fleet_endpoints.write().await = Some(catalog);
    } else {
        tracing::warn!(
            version = catalog.version,
            "federation client ignored an unsupported fleet endpoint catalog"
        );
    }
}

pub(super) async fn fleet_endpoints_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<federation::FleetEndpointsV1>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let catalog = if state.participant {
        cached_or_local_fleet_catalog(&state).await
    } else {
        refresh_fleet_endpoint_catalog(&state).await
    };
    Ok(axum::Json(catalog))
}

fn fleet_catalog_content_eq(
    left: &federation::FleetEndpointsV1,
    right: &federation::FleetEndpointsV1,
) -> bool {
    left.version == right.version
        && left.coordinator_machine_id == right.coordinator_machine_id
        && left.machines == right.machines
}

async fn record_peer_endpoint_result(
    state: &AppState,
    machine_id: String,
    label: String,
    result: std::result::Result<federation::MachineEndpointsV1, String>,
) {
    let mut endpoints = state.peer_endpoints.write().await;
    let attempted_at = Instant::now();
    match result {
        Ok(payload) if payload.version == 1 && payload.machine_id == machine_id => {
            endpoints.insert(
                machine_id.clone(),
                PeerEndpointCache {
                    machine: Some(federation::FleetMachineEndpointsV1 {
                        machine_id,
                        label,
                        role: federation::FleetEndpointRole::Participant,
                        online: true,
                        urls: payload.urls,
                        tunnel_url: payload.tunnel_url,
                        refreshed_at: payload.refreshed_at,
                        session_prefix: None,
                    }),
                    attempted_at,
                },
            );
        }
        Ok(payload) => {
            tracing::warn!(
                peer = %machine_id,
                reported_machine = %payload.machine_id,
                version = payload.version,
                "peer endpoint refresh returned an invalid identity or version"
            );
            endpoints
                .entry(machine_id)
                .and_modify(|cached| cached.attempted_at = attempted_at)
                .or_insert(PeerEndpointCache {
                    machine: None,
                    attempted_at,
                });
        }
        Err(message) => {
            tracing::warn!("peer endpoint refresh failed for {machine_id}: {message}");
            // keep stale machine entry and its older refreshed_at so the phone ranks it last.
            endpoints
                .entry(machine_id)
                .and_modify(|cached| cached.attempted_at = attempted_at)
                .or_insert(PeerEndpointCache {
                    machine: None,
                    attempted_at,
                });
        }
    }
}

async fn broadcast_fleet_endpoint_catalog(
    state: &AppState,
    catalog: &federation::FleetEndpointsV1,
) {
    let peers: Vec<Arc<federation::PeerFanout>> = state
        .peers
        .read()
        .await
        .values()
        .filter(|peer| peer.supports_fleet_endpoints())
        .cloned()
        .collect();
    for peer in peers {
        let _ = peer
            .outbound
            .send(FedServerMsg::FleetEndpoints {
                catalog: Box::new(catalog.clone()),
            })
            .await;
    }
}

pub(super) async fn refresh_fleet_endpoint_catalog(
    state: &AppState,
) -> federation::FleetEndpointsV1 {
    if !state.coordinator || state.participant {
        return cached_or_local_fleet_catalog(state).await;
    }
    let _refresh = state.fleet_endpoint_refresh_lock.lock().await;
    let now = Instant::now();
    let previous = state.fleet_endpoints.read().await.clone();

    let peers: Vec<(Arc<federation::PeerFanout>, String)> = state
        .peers
        .read()
        .await
        .values()
        .filter(|peer| peer.is_online() && peer.supports_fleet_endpoints())
        .map(|peer| (Arc::clone(peer), peer.label()))
        .collect();
    let stale_peers: Vec<(Arc<federation::PeerFanout>, String)> = {
        let cached = state.peer_endpoints.read().await;
        peers
            .iter()
            .filter(|(peer, _)| {
                cached
                    .get(&peer.machine_id)
                    .is_none_or(|entry| now.duration_since(entry.attempted_at) > FLEET_ENDPOINT_TTL)
            })
            .cloned()
            .collect()
    };

    if !stale_peers.is_empty()
        && let Ok(actor) = configured_principal_actor(
            crate::config_engine::PrincipalKind::Service,
            &format!("daemon-client@{}", state.machine_id),
            crate::session::now_ms(),
        )
    {
        let fetches = stale_peers.into_iter().map(|(peer, label)| {
            let actor = actor.clone();
            async move {
                let machine_id = peer.machine_id.clone();
                let result =
                    peer_machine_request(&peer, &actor, federation::MachineAction::Endpoints)
                        .await
                        .and_then(|payload| {
                            serde_json::from_value(payload)
                                .map_err(|error| format!("invalid peer endpoints: {error}"))
                        });
                (machine_id, label, result)
            }
        });
        for (machine_id, label, result) in futures::future::join_all(fetches).await {
            record_peer_endpoint_result(state, machine_id, label, result).await;
        }
    }

    let now_secs = unix_timestamp_secs();
    let own = cached_own_fleet_machine(state, federation::FleetEndpointRole::Coordinator).await;

    let peer_liveness: HashMap<String, (String, bool, String)> = state
        .peers
        .read()
        .await
        .iter()
        .map(|(machine_id, peer)| {
            (
                machine_id.clone(),
                (peer.label(), peer.is_online(), peer.session_prefix.clone()),
            )
        })
        .collect();
    let mut machines = vec![own];
    {
        let cached = state.peer_endpoints.read().await;
        for entry in cached.values() {
            let Some(mut machine) = entry.machine.clone() else {
                continue;
            };
            machine.online = peer_liveness
                .get(&machine.machine_id)
                .is_some_and(|(_, online, _)| *online);
            if let Some((label, _, prefix)) = peer_liveness.get(&machine.machine_id) {
                machine.label.clone_from(label);
                if !prefix.is_empty() {
                    machine.session_prefix = Some(prefix.clone());
                }
            }
            machines.push(machine);
        }
    }
    machines[1..].sort_by(|left, right| left.machine_id.cmp(&right.machine_id));
    let catalog = federation::FleetEndpointsV1 {
        version: 1,
        refreshed_at: now_secs,
        coordinator_machine_id: state.machine_id.to_string(),
        machines,
    };
    if let Some(previous) = previous
        && fleet_catalog_content_eq(&previous, &catalog)
    {
        return previous;
    }
    *state.fleet_endpoints.write().await = Some(catalog.clone());
    broadcast_fleet_endpoint_catalog(state, &catalog).await;
    catalog
}

pub(super) async fn connect_profile_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<axum::Json<ConnectProfileV3>, ApiError> {
    require_direct_pairing_credential(state.token.as_deref(), &headers)
        .map_err(|_| ApiError::unauthorized("unauthorized"))?;
    let token = state
        .token
        .as_deref()
        .ok_or_else(|| ApiError::unauthorized("unauthorized"))?
        .to_string();
    let port = state.self_port.load(std::sync::atomic::Ordering::SeqCst);
    if port == 0 {
        return Err(ApiError::internal("daemon port is not published yet"));
    }
    let connection_url = tokio::task::spawn_blocking(move || {
        crate::commands::connect::connect_profile_link(port, &token)
    })
    .await
    .map_err(|error| ApiError::internal(format!("build connect profile: {error}")))?
    .map_err(|error| ApiError::internal(format!("build connect profile: {error:#}")))?;
    Ok(axum::Json(ConnectProfileV3 {
        version: 3,
        connection_url,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PhonePairingRequest {
    start: bool,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum PhonePairingResponse {
    Starting,
    Ready { qr_png: String },
}

pub(super) async fn phone_pairing_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<PhonePairingRequest>,
) -> Result<(StatusCode, axum::Json<PhonePairingResponse>), ApiError> {
    require_local_owner(
        &state,
        &actor,
        peer,
        &headers,
        crate::authorization::Action::MachineAdmin,
    )?;
    let token = state
        .token
        .as_deref()
        .ok_or_else(|| ApiError::unauthorized("daemon bearer required"))?
        .to_string();
    tokio::task::spawn_blocking(move || {
        let info = ServeInfo::load().map_err(|error| ApiError::internal(format!("{error:#}")))?;
        let address: SocketAddr = info
            .addr
            .parse()
            .map_err(|_| ApiError::internal("invalid daemon address"))?;
        if info.isolated {
            return Err(ApiError::bad_request(
                "this isolated daemon cannot pair a phone",
            ));
        }
        if address.ip().is_loopback() {
            if body.start {
                crate::commands::daemon::validate_restartable()
                    .and_then(|()| {
                        super::federation_actions::spawn_delayed_daemon_restart(Some(
                            std::net::Ipv4Addr::UNSPECIFIED.into(),
                        ))
                    })
                    .map_err(|error| {
                        ApiError::internal(format!("start phone pairing: {error:#}"))
                    })?;
            }
            return Ok((
                StatusCode::ACCEPTED,
                axum::Json(PhonePairingResponse::Starting),
            ));
        }
        let qr_png = crate::commands::connect::phone_qr(address.port(), &token)
            .map_err(|error| ApiError::internal(format!("create pairing code: {error:#}")))?;
        Ok((
            StatusCode::OK,
            axum::Json(PhonePairingResponse::Ready { qr_png }),
        ))
    })
    .await
    .map_err(|error| ApiError::internal(format!("phone pairing: {error}")))?
}

pub(super) async fn tunnel_start_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<StatusCode, ApiError> {
    require_remote_access(&state, &actor, crate::authorization::Action::MachineAdmin)?;
    tokio::task::spawn_blocking(|| {
        let info = ServeInfo::load().map_err(|error| ApiError::internal(format!("{error:#}")))?;
        if info.isolated {
            return Err(ApiError::bad_request(
                "this isolated daemon cannot start a tunnel",
            ));
        }
        match crate::commands::daemon_tunnel::start(false) {
            Ok(0) => Ok(StatusCode::NO_CONTENT),
            Ok(_) => Err(ApiError::internal("the tunnel did not become ready")),
            Err(error) => Err(ApiError::bad_request(format!("{error:#}"))),
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("start tunnel: {error}")))?
}

/// reload machine record from disk for fields mutated after daemon startup (like the x25519 keypair).
pub(super) async fn durable_machine(state: &AppState) -> Result<crate::machine::Machine, ApiError> {
    let machine = tokio::task::spawn_blocking(crate::machine::Machine::load_or_init)
        .await
        .map_err(|error| ApiError::internal(format!("load machine identity: {error}")))?
        .map_err(|error| ApiError::internal(format!("load machine identity: {error:#}")))?;
    if machine.id != state.machine_id.as_ref() {
        return Err(ApiError::internal("machine identity changed while serving"));
    }
    Ok(machine)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectProfileRefreshBody {
    pub(super) version: u8,
    pub(super) device_id: String,
    pub(super) signed_at_ms: u64,
    pub(super) proof: String,
}

/// requires proof of possession of an approved device key so revoked devices cannot refresh credentials via bearer alone.
pub(super) async fn connect_profile_refresh_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<ConnectProfileRefreshBody>,
) -> Result<axum::Json<ConnectProfileV3>, ApiError> {
    require_direct_pairing_credential(state.token.as_deref(), &headers)
        .map_err(|_| ApiError::unauthorized("unauthorized"))?;
    if body.version != 1 {
        return Err(ApiError::bad_request("unsupported profile refresh version"));
    }
    let machine_id = state.machine_id.to_string();
    let machine = durable_machine(&state).await?;
    let private_key = machine
        .encryption_private_key()
        .map_err(|error| ApiError::internal(format!("read machine encryption key: {error:#}")))?
        .ok_or_else(|| ApiError::internal("this machine has no encryption enrollment key yet"))?;
    let now_ms = crate::session::now_ms();
    let verified = tokio::task::spawn_blocking(move || {
        crate::cloud_devices::verify_device_proof(
            &private_key,
            &machine_id,
            &body.device_id,
            body.signed_at_ms,
            &body.proof,
            now_ms,
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("verify device proof: {error}")))?
    .map_err(|error| ApiError::internal(format!("verify device proof: {error}")))?;
    // collapse all rejection causes to one generic 401.
    if !matches!(verified, crate::cloud_devices::DeviceProof::Ok(_)) {
        return Err(ApiError::unauthorized("unauthorized"));
    }
    let token = state
        .token
        .as_deref()
        .ok_or_else(|| ApiError::unauthorized("unauthorized"))?
        .to_string();
    let port = state.self_port.load(std::sync::atomic::Ordering::SeqCst);
    if port == 0 {
        return Err(ApiError::internal("daemon port is not published yet"));
    }
    let connection_url = tokio::task::spawn_blocking(move || {
        crate::commands::connect::cloud_connect_profile_link(port, &token)
    })
    .await
    .map_err(|error| ApiError::internal(format!("build connect profile: {error}")))?
    .map_err(|error| ApiError::internal(format!("build connect profile: {error:#}")))?;
    Ok(axum::Json(ConnectProfileV3 {
        version: 3,
        connection_url,
    }))
}

#[derive(Serialize)]
pub(super) struct CloudMachineIdentityV1 {
    pub(super) version: u8,
    pub(super) machine_id: String,
    pub(super) public_key: String,
    pub(super) key_fingerprint: String,
}

pub(super) async fn cloud_identity_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<CloudMachineIdentityV1>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::CloudRead,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let machine = durable_machine(&state).await?;
    let keypair = machine
        .encryption_keypair
        .as_ref()
        .ok_or_else(|| ApiError::not_found("machine encryption identity is not enrolled"))?;
    let public_key = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&keypair.public_key)
        .map_err(|_| ApiError::internal("invalid machine encryption identity"))?;
    if public_key.len() != 32 {
        return Err(ApiError::internal("invalid machine encryption identity"));
    }

    let fingerprint = crate::crypto::sha256(&public_key);
    Ok(axum::Json(CloudMachineIdentityV1 {
        version: 1,
        machine_id: machine.id,
        public_key: keypair.public_key.clone(),
        key_fingerprint: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(fingerprint),
    }))
}

pub(super) async fn cloud_command_receipt_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(command_id): Path<String>,
) -> Result<axum::Json<crate::fleet::CommandResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::CloudRead,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let response = crate::fleet::Client::new(state.fleet_registry.clone())
        .command_wait(&crate::fleet::CommandWaitRequest {
            version: crate::fleet::VERSION,
            deadline_ms: session::now_ms().saturating_add(5_000),
            command_id: command_id.clone(),
        })
        .await
        .map_err(fleet_error_to_api)?;
    if response.version != crate::fleet::VERSION || response.command_id != command_id {
        return Err(ApiError::internal(
            "cloud command receipt identity mismatch",
        ));
    }
    Ok(axum::Json(response))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloudSiteProxyMetadataV1 {
    version: u8,
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
}

pub(super) async fn cloud_site_proxy_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(site_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if let Err(error) = require_cloud_sidecar(&headers) {
        return error.into_response();
    }
    let authorized_device = headers
        .get("x-team-machine-authorized-device")
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            value.len() == 43
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        });
    if authorized_device.is_none() {
        return ApiError::unauthorized("cloud site proxy requires an authorized device")
            .into_response();
    }
    let (method, uri, forwarded_headers, forwarded_body) =
        match parse_cloud_site_proxy_request(&site_id, body) {
            Ok(request) => request,
            Err(error) => return error.into_response(),
        };
    site_proxy_handler(
        State(state),
        Extension(actor),
        method,
        OriginalUri(uri),
        forwarded_headers,
        forwarded_body,
    )
    .await
}

pub(super) fn parse_cloud_site_proxy_request(
    site_id: &str,
    body: Bytes,
) -> Result<(Method, axum::http::Uri, HeaderMap, Bytes), ApiError> {
    if body.len() < 4 {
        return Err(ApiError::bad_request(
            "cloud site proxy envelope is truncated",
        ));
    }
    let metadata_len = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
    if metadata_len == 0 || metadata_len > 64 * 1024 || 4 + metadata_len > body.len() {
        return Err(ApiError::bad_request(
            "cloud site proxy metadata is invalid",
        ));
    }
    let metadata: CloudSiteProxyMetadataV1 =
        match serde_json::from_slice(&body[4..4 + metadata_len]) {
            Ok(metadata) => metadata,
            Err(_) => {
                return Err(ApiError::bad_request(
                    "cloud site proxy metadata is invalid",
                ));
            }
        };
    if metadata.version != 1
        || !matches!(
            metadata.method.as_str(),
            "DELETE" | "GET" | "HEAD" | "OPTIONS" | "PATCH" | "POST" | "PUT"
        )
    {
        return Err(ApiError::bad_request(
            "cloud site proxy request is unsupported",
        ));
    }
    let proxy_prefix = format!("/api/sites/{site_id}/proxy");
    if metadata.path != proxy_prefix
        && metadata.path != format!("{proxy_prefix}/")
        && !metadata.path.starts_with(&format!("{proxy_prefix}/"))
    {
        return Err(ApiError::bad_request(
            "cloud site proxy path escaped its site",
        ));
    }
    if metadata.query.len() > 16 * 1024
        || (!metadata.query.is_empty() && !metadata.query.starts_with('?'))
        || metadata.query.contains('#')
    {
        return Err(ApiError::bad_request("cloud site proxy query is invalid"));
    }
    let method = if metadata.method == "GET" || metadata.method == "HEAD" {
        if body.len() != 4 + metadata_len {
            return Err(ApiError::bad_request("cloud site read carried a body"));
        }
        if metadata.method == "GET" {
            Method::GET
        } else {
            Method::HEAD
        }
    } else {
        match Method::from_bytes(metadata.method.as_bytes()) {
            Ok(method) => method,
            Err(_) => {
                return Err(ApiError::bad_request("cloud site proxy method is invalid"));
            }
        }
    };
    let mut forwarded_headers = HeaderMap::new();
    for (name, value) in metadata.headers {
        if !matches!(
            name.as_str(),
            "accept"
                | "accept-language"
                | "authorization"
                | "content-type"
                | "cookie"
                | "if-modified-since"
                | "if-none-match"
                | "origin"
                | "range"
                | "referer"
                | "user-agent"
        ) || value.len() > 8 * 1024
            || value.contains('\r')
            || value.contains('\n')
        {
            return Err(ApiError::bad_request("cloud site proxy header is invalid"));
        }
        let Ok(header_name) = axum::http::HeaderName::from_bytes(name.as_bytes()) else {
            return Err(ApiError::bad_request(
                "cloud site proxy header name is invalid",
            ));
        };
        let Ok(header_value) = HeaderValue::from_str(&value) else {
            return Err(ApiError::bad_request(
                "cloud site proxy header value is invalid",
            ));
        };
        forwarded_headers.insert(header_name, header_value);
    }
    let uri: axum::http::Uri = match format!("{}{}", metadata.path, metadata.query).parse() {
        Ok(uri) => uri,
        Err(_) => {
            return Err(ApiError::bad_request("cloud site proxy target is invalid"));
        }
    };
    Ok((
        method,
        uri,
        forwarded_headers,
        body.slice(4 + metadata_len..),
    ))
}

const FLEET_LOOP_FORWARD_TIMEOUT: Duration = Duration::from_secs(10);

fn fleet_loop_caller(
    state: &AppState,
    actor: &crate::authorization::Actor,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Result<FleetLoopCaller, ApiError> {
    if headers.contains_key(federation::MACHINE_ID_HEADER) {
        return match actor.machine_id.as_deref() {
            Some(machine) if machine != state.machine_id.as_ref() => {
                Ok(FleetLoopCaller::Peer(machine.to_string()))
            }
            _ => Err(ApiError::unauthorized(
                "invalid paired-machine fleet loop caller",
            )),
        };
    }
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "fleet loops are available only over loopback or to paired machines",
        ));
    }
    require_cloud_sidecar(headers)?;
    Ok(FleetLoopCaller::Local)
}

enum FleetLoopCaller {
    Local,
    Peer(String),
}

struct CoordinatorFleetLiveness {
    machine_id: String,
    peers: HashMap<String, (bool, HashSet<String>)>,
}

impl crate::fleet_loop_leases::FleetLiveness for CoordinatorFleetLiveness {
    fn machine_online(&self, machine_id: &str) -> bool {
        machine_id == self.machine_id
            || self
                .peers
                .get(machine_id)
                .is_some_and(|(online, _)| *online)
    }

    fn session_live(&self, session_id: &str, machine_id: &str) -> bool {
        if machine_id == self.machine_id {
            return crate::session::load_record(session_id).is_ok_and(|record| {
                record.exited_at_ms.is_none() && crate::session::is_record_live(&record)
            });
        }
        self.peers
            .get(machine_id)
            .is_some_and(|(_, sessions)| sessions.contains(session_id))
    }
}

pub(super) async fn fleet_loops_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<axum::Json<Json>, ApiError> {
    let caller = fleet_loop_caller(&state, &actor, peer, &headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudRead)?;
    tokio::task::spawn_blocking(move || -> Result<Json> {
        match (crate::federation::Network::load()?, caller) {
            (Some(network), FleetLoopCaller::Local) => {
                crate::commands::federated::DaemonClient::from_network(&network)?
                    .get_json_with_timeout("/api/fleet-loops", FLEET_LOOP_FORWARD_TIMEOUT)
            }
            (Some(_), FleetLoopCaller::Peer(_)) => {
                bail!("this daemon is a participant; fleet loops live on the coordinator")
            }
            (None, _) => Ok(serde_json::to_value(crate::fleet_loop_leases::list()?)?),
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("fleet loops join: {error}")))?
    .map(axum::Json)
    .map_err(|error| ApiError::internal(format!("fleet loops: {error:#}")))
}

pub(super) async fn fleet_loop_transition_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    Path(op): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<axum::Json<Json>, ApiError> {
    let caller = fleet_loop_caller(&state, &actor, peer, &headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudAdmin)?;
    let transition = crate::fleet_loop_leases::Transition::parse(&op, &body)
        .map_err(|error| ApiError::bad_request(format!("fleet loop transition: {error:#}")))?;
    let network = tokio::task::spawn_blocking(crate::federation::Network::load)
        .await
        .map_err(|error| ApiError::internal(format!("fleet loop network join: {error}")))?
        .map_err(|error| ApiError::internal(format!("load network: {error:#}")))?;
    let machine = match (network, caller) {
        (Some(network), FleetLoopCaller::Local) => {
            let body: Json = serde_json::from_slice(&body).map_err(|error| {
                ApiError::bad_request(format!("fleet loop transition: {error}"))
            })?;
            return tokio::task::spawn_blocking(move || {
                crate::commands::federated::DaemonClient::from_network(&network)?
                    .post_json_with_timeout::<Json, Json>(
                        &format!("/api/fleet-loops/{op}"),
                        &body,
                        FLEET_LOOP_FORWARD_TIMEOUT,
                    )
            })
            .await
            .map_err(|error| ApiError::internal(format!("fleet loop forward join: {error}")))?
            .map(axum::Json)
            .map_err(|error| ApiError::internal(format!("fleet loop coordinator: {error:#}")));
        }
        (Some(_), FleetLoopCaller::Peer(_)) => {
            return Err(ApiError::forbidden(
                "this daemon is a participant; fleet loops live on the coordinator",
            ));
        }
        (None, FleetLoopCaller::Local) => state.machine_id.to_string(),
        (None, FleetLoopCaller::Peer(machine)) => machine,
    };
    let mut peers = HashMap::new();
    if matches!(transition, crate::fleet_loop_leases::Transition::Claim(_)) {
        for (machine_id, fanout) in state.peers.read().await.iter() {
            let online = fanout.is_online();
            let sessions = fanout
                .sessions
                .read()
                .await
                .values()
                .filter(|record| record.exited_at_ms.is_none())
                .map(|record| record.id.clone())
                .collect();
            peers.insert(machine_id.clone(), (online, sessions));
        }
    }
    let fleet = CoordinatorFleetLiveness {
        machine_id: state.machine_id.to_string(),
        peers,
    };
    let applied = tokio::task::spawn_blocking(move || {
        crate::fleet_loop_leases::apply(&machine, transition, &fleet)
    })
    .await
    .map_err(|error| ApiError::internal(format!("fleet loop transition join: {error}")))?;
    Ok(axum::Json(match applied {
        Ok(()) => serde_json::json!({ "type": "success" }),
        Err(error) => serde_json::json!({
            "type": "error",
            "error": { "type": "app", "message": format!("{error:#}") },
        }),
    }))
}

pub(super) async fn cloud_route_candidates_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<axum::Json<CloudRouteCandidatesV1>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "cloud route candidates are available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudRead)?;
    let mut tailscale_origins = Vec::new();
    if let Some(port) = crate::commands::daemon_tunnel::direct_proxy_port()
        .map_err(|error| ApiError::internal(format!("load tunnel proxy address: {error:#}")))?
    {
        for address in crate::netif::reachable_ipv4s() {
            let origin = format!("http://{}:{port}", address.ip);
            match address.kind {
                // probe tailnet carrier because direct_proxy_port only shows the supervisor is alive, not externally bound.
                crate::netif::AddrKind::Tailnet
                    if tailscale_origins.len() < 8
                        && crate::commands::connect::endpoint_answers(&origin) =>
                {
                    tailscale_origins.push(origin);
                }
                _ => {}
            }
        }
    }
    Ok(axum::Json(CloudRouteCandidatesV1 {
        version: 1,
        tailscale_origins,
    }))
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FleetInterfaceRegistrationResponse {
    pub(super) version: u8,
    pub(super) instance_id: String,
    pub(super) accepted: bool,
}

pub(super) async fn cloud_fleet_interface_register_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(registration): axum::Json<crate::fleet::Registration>,
) -> Result<axum::Json<FleetInterfaceRegistrationResponse>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "fleet interface registration is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor(
        &actor,
        crate::authorization::Action::CloudAdmin,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    registration
        .validate(crate::session::now_ms())
        .map_err(|error| ApiError::bad_request(error.message))?;
    let instance_id = registration.instance_id.clone();
    state.fleet_registry.register(registration).await;
    Ok(axum::Json(FleetInterfaceRegistrationResponse {
        version: crate::fleet::VERSION,
        instance_id,
        accepted: true,
    }))
}

const CLOUD_HEAD_SEQ_HEADER: &str = "x-team-machine-cloud-head-seq";

pub(super) async fn cloud_rows_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<CloudRowsQuery>,
) -> Result<axum::response::Response, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "cloud outbox is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudRead)?;
    let outbox = crate::cloud_outbox::shared()
        .await
        .map_err(|error| ApiError::internal(format!("open cloud outbox: {error:#}")))?
        .ok_or_else(|| ApiError::not_found("cloud writer is not configured"))?;
    let mut outbox = outbox.lock().await;
    outbox
        .drop_unpublishable_pending()
        .map_err(|error| ApiError::internal(format!("drop unpublishable pending: {error:#}")))?;
    let after = query.after.unwrap_or_else(|| outbox.acked_seq());
    let head_seq = outbox.head_seq();
    let batch = outbox
        .batch(after, query.limit.unwrap_or(250))
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    // send pending depth as a header because the batch body is forwarded verbatim to the edge.
    let mut response = axum::Json(batch).into_response();
    response.headers_mut().insert(
        CLOUD_HEAD_SEQ_HEADER,
        head_seq.to_string().parse().expect("numeric cloud head"),
    );
    Ok(response)
}

pub(super) async fn cloud_ack_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(ack): axum::Json<crate::cloud_outbox::CloudAck>,
) -> Result<axum::Json<crate::cloud_outbox::CloudAck>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "cloud outbox is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudAdmin)?;
    if ack.version != 1 {
        return Err(ApiError::bad_request(
            "unsupported cloud acknowledgement version",
        ));
    }
    let outbox = crate::cloud_outbox::shared()
        .await
        .map_err(|error| ApiError::internal(format!("open cloud outbox: {error:#}")))?
        .ok_or_else(|| ApiError::not_found("cloud writer is not configured"))?;
    let response = outbox
        .lock()
        .await
        .acknowledge(&ack.source_id, ack.through_seq, ack.sequence_epoch)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    Ok(axum::Json(response))
}

pub(super) async fn cloud_ack_rewind_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(ack): axum::Json<crate::cloud_outbox::CloudAck>,
) -> Result<axum::Json<crate::cloud_outbox::CloudAck>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "cloud outbox is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudAdmin)?;
    if ack.version != 1 {
        return Err(ApiError::bad_request(
            "unsupported cloud acknowledgement version",
        ));
    }
    let outbox = crate::cloud_outbox::shared()
        .await
        .map_err(|error| ApiError::internal(format!("open cloud outbox: {error:#}")))?
        .ok_or_else(|| ApiError::not_found("cloud writer is not configured"))?;
    let response = outbox
        .lock()
        .await
        .rewind_acknowledgement(&ack.source_id, ack.through_seq, ack.sequence_epoch)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    tracing::warn!(
        "cloud outbox cursor rewound to {} for {}: the edge reported holding less than it \
         acknowledged, so that range ships again",
        response.through_seq,
        response.source_id
    );
    Ok(axum::Json(response))
}

pub(super) async fn cloud_refused_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(refused): axum::Json<crate::cloud_outbox::CloudRefused>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "cloud outbox is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudAdmin)?;
    if refused.version != 1 {
        return Err(ApiError::bad_request("unsupported cloud refusal version"));
    }
    if refused.session_ids.is_empty() || refused.session_ids.len() > 1000 {
        return Err(ApiError::bad_request(
            "refused sessions must name between 1 and 1000 sessions",
        ));
    }
    for session_id in &refused.session_ids {
        paths::validate_session_id(session_id)
            .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    }
    let outbox = crate::cloud_outbox::shared()
        .await
        .map_err(|error| ApiError::internal(format!("open cloud outbox: {error:#}")))?
        .ok_or_else(|| ApiError::not_found("cloud writer is not configured"))?;
    let dropped = outbox
        .lock()
        .await
        .drop_refused_sessions(&refused.source_id, &refused.session_ids)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    Ok(axum::Json(serde_json::json!({ "dropped": dropped })))
}

pub(super) fn require_cloud_sidecar(headers: &HeaderMap) -> Result<(), ApiError> {
    let provided = headers
        .get("x-team-machine-cloud-writer")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    match crate::cloud_outbox::sidecar_token_matches(provided) {
        Ok(true) => Ok(()),
        Ok(false) => Err(ApiError::unauthorized(
            "cloud outbox requires the local writer credential",
        )),
        Err(error) => Err(ApiError::internal(format!(
            "load cloud writer credential: {error:#}"
        ))),
    }
}

pub(super) async fn cloud_register_trusted_device_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    if let Err(error) = require_direct_pairing_credential(state.token.as_deref(), &headers) {
        return device_error_response(error);
    }
    // manual parse maps malformed/extra fields to 400 instead of axum's 422.
    let request: crate::cloud_devices::RegisterTrustedDeviceV1 = match serde_json::from_slice(&body)
    {
        Ok(request) => request,
        Err(_) => {
            return device_error_response(crate::cloud_devices::DeviceError::BadRequest(
                "invalid trusted device registration".to_string(),
            ));
        }
    };
    let direct_nonce = match actor_header(&headers, crate::cloud_devices::PAIRING_NONCE_HEADER) {
        Ok(Some(value)) if value.len() <= 128 => Some(value.to_string()),
        Ok(None) => None,
        Ok(Some(_)) | Err(_) => {
            return device_error_response(crate::cloud_devices::DeviceError::BadRequest(
                "invalid pairing nonce".to_string(),
            ));
        }
    };
    let outcome = tokio::task::spawn_blocking(move || {
        crate::cloud_devices::register_with_nonce(
            request,
            direct_nonce.as_deref(),
            crate::session::now_ms(),
        )
    })
    .await;
    match outcome {
        Ok(Ok(record @ crate::cloud_devices::DeviceRecord::Pending(_))) => {
            *state.reference_projection_next_reconcile.lock().await = Instant::now();
            device_record_response(record)
        }
        Ok(Ok(record)) => device_record_response(record),
        Ok(Err(error)) => device_error_response(error),
        Err(error) => device_error_response(crate::cloud_devices::DeviceError::Storage(format!(
            "register trusted device: {error}"
        ))),
    }
}

pub(super) async fn cloud_trusted_device_status_handler(
    State(state): State<AppState>,
    axum::extract::Path(request_id): axum::extract::Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(error) = require_direct_pairing_credential(state.token.as_deref(), &headers) {
        return device_error_response(error);
    }
    // return 404 rather than 400 on malformed id to avoid an existence oracle.
    if !crate::cloud_devices::valid_request_id(&request_id) {
        return device_error_response(crate::cloud_devices::DeviceError::NotFound);
    }
    let outcome = tokio::task::spawn_blocking(move || {
        crate::cloud_devices::status(&request_id, crate::session::now_ms())
    })
    .await;
    match outcome {
        Ok(Ok(record)) => device_record_response(record),
        Ok(Err(error)) => device_error_response(error),
        Err(error) => device_error_response(crate::cloud_devices::DeviceError::Storage(format!(
            "read trusted device request: {error}"
        ))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApproveTrustedDevice {
    fingerprint: String,
    pin: Option<String>,
}

pub(super) async fn cloud_approve_trusted_device_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    axum::extract::Path(request_id): axum::extract::Path<String>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<ApproveTrustedDevice>,
) -> Result<StatusCode, ApiError> {
    require_local_owner(
        &state,
        &actor,
        peer,
        &headers,
        crate::authorization::Action::CloudAdmin,
    )?;
    let status = tokio::task::spawn_blocking(move || {
        crate::commands::cloud_device::approve_from_app(
            &request_id,
            &body.fingerprint,
            body.pin.as_deref(),
        )
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))
    })
    .await
    .map_err(|error| ApiError::internal(format!("approve trusted device: {error}")))??;
    *state.reference_projection_next_reconcile.lock().await = Instant::now();
    Ok(status)
}

/// pairing requires the literal bearer and a non-tunneled route; middleware alternatives are disallowed here.
fn require_direct_pairing_credential(
    expected: Option<&str>,
    headers: &HeaderMap,
) -> Result<(), crate::cloud_devices::DeviceError> {
    if headers
        .get_all("x-team-machine-tunnel")
        .iter()
        .any(|value| value.to_str().ok() == Some("1"))
    {
        return Err(crate::cloud_devices::DeviceError::Unauthorized);
    }
    if !matches_daemon_bearer(expected, headers) {
        return Err(crate::cloud_devices::DeviceError::Unauthorized);
    }
    Ok(())
}

pub(crate) fn matches_daemon_bearer(expected: Option<&str>, headers: &HeaderMap) -> bool {
    let Some(expected) = expected else {
        return false;
    };
    let mut authorization = headers.get_all(header::AUTHORIZATION).iter();
    let provided = authorization
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    authorization.next().is_none()
        && !provided.is_empty()
        && constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

fn device_record_response(record: crate::cloud_devices::DeviceRecord) -> axum::response::Response {
    let status = match record {
        crate::cloud_devices::DeviceRecord::Pending(_) => StatusCode::ACCEPTED,
        crate::cloud_devices::DeviceRecord::Active(_) => StatusCode::OK,
    };
    (status, axum::Json(record.to_json())).into_response()
}

fn device_error_response(error: crate::cloud_devices::DeviceError) -> axum::response::Response {
    use crate::cloud_devices::DeviceError;
    match error {
        DeviceError::Unauthorized => ApiError::unauthorized("unauthorized").into_response(),
        DeviceError::BadRequest(message) => ApiError::bad_request(message).into_response(),
        DeviceError::Conflict(message) => (
            StatusCode::CONFLICT,
            axum::Json(serde_json::json!({"error": message})),
        )
            .into_response(),
        DeviceError::NotFound => ApiError::not_found("no such pairing request").into_response(),
        DeviceError::Gone { request_id, reason } => (
            StatusCode::GONE,
            axum::Json(serde_json::json!({
                "version": 1,
                "state": "gone",
                "request_id": request_id,
                "reason": reason.as_str(),
            })),
        )
            .into_response(),
        DeviceError::Storage(message) => ApiError::internal(message).into_response(),
    }
}

#[derive(Serialize)]
pub(super) struct TrustedDevicesResponseV1 {
    pub(super) version: u8,
    pub(super) devices: Vec<crate::cloud_devices::TrustedDeviceV1>,
}

pub(super) async fn cloud_trusted_devices_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<axum::Json<TrustedDevicesResponseV1>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "trusted device registry is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudRead)?;
    // list returns approved keys only so unconfirmed devices cannot access capability authority.
    let devices = tokio::task::spawn_blocking(crate::cloud_fleet::authorized_devices)
        .await
        .map_err(|error| ApiError::internal(format!("load trusted devices: {error}")))?
        .map_err(|error| ApiError::internal(format!("load trusted devices: {error}")))?;
    Ok(axum::Json(TrustedDevicesResponseV1 {
        version: 1,
        devices,
    }))
}

#[derive(Serialize)]
pub(super) struct EncryptionRecipientsResponseV1 {
    pub(super) version: u8,
    pub(super) recipients: Vec<crate::cloud_devices::TrustedDeviceV1>,
}

pub(super) async fn cloud_encryption_recipients_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<axum::Json<EncryptionRecipientsResponseV1>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "encryption recipient registry is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudRead)?;
    let recipients =
        tokio::task::spawn_blocking(crate::cloud_fleet::authorized_encryption_recipients)
            .await
            .map_err(|error| ApiError::internal(format!("load encryption recipients: {error}")))?
            .map_err(|error| ApiError::internal(format!("load encryption recipients: {error}")))?;
    Ok(axum::Json(EncryptionRecipientsResponseV1 {
        version: 1,
        recipients,
    }))
}

pub(super) async fn cloud_fleet_membership_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<axum::Json<crate::cloud_fleet::SignedFleetMembershipV1>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "fleet membership is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor(
        &actor,
        crate::authorization::Action::CloudRead,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let participant = crate::federation::Network::load()
        .map_err(|error| ApiError::internal(format!("load network membership: {error:#}")))?
        .is_some();
    let signed = if participant {
        tokio::task::spawn_blocking(crate::cloud_fleet::local_verified_membership)
            .await
            .map_err(|error| ApiError::internal(format!("fleet membership join: {error}")))?
            .map_err(|error| ApiError::internal(format!("load fleet membership: {error:#}")))?
            .ok_or_else(|| ApiError::not_found("signed fleet membership is unavailable"))?
    } else {
        let network_id = coordinator_network_id(&state).await?;
        let signed = tokio::task::spawn_blocking(move || {
            crate::cloud_fleet::coordinator_snapshot(&network_id, crate::session::now_ms())
        })
        .await
        .map_err(|error| ApiError::internal(format!("fleet membership join: {error}")))?
        .map_err(|error| ApiError::internal(format!("issue fleet membership: {error:#}")))?;
        broadcast_fleet_membership(&state, &signed).await;
        signed
    };
    Ok(axum::Json(signed))
}

async fn broadcast_fleet_membership(
    state: &AppState,
    signed: &crate::cloud_fleet::SignedFleetMembershipV1,
) {
    let peers = state
        .peers
        .read()
        .await
        .values()
        .cloned()
        .collect::<Vec<_>>();
    for peer in peers {
        if peer
            .outbound
            .send(FedServerMsg::FleetMembership {
                signed: Box::new(signed.clone()),
            })
            .await
            .is_err()
        {
            tracing::warn!(
                peer = %peer.machine_id,
                "federation: failed to queue fleet membership"
            );
        }
    }
}

pub(super) async fn issue_and_broadcast_fleet_membership(state: &AppState) {
    let Ok(network_id) = coordinator_network_id(state).await else {
        return;
    };
    match tokio::task::spawn_blocking(move || {
        crate::cloud_fleet::coordinator_snapshot(&network_id, crate::session::now_ms())
    })
    .await
    {
        Ok(Ok(signed)) => broadcast_fleet_membership(state, &signed).await,
        Ok(Err(error)) => {
            tracing::warn!("federation: issue fleet membership failed: {error:#}")
        }
        Err(error) => tracing::warn!("federation: fleet membership task failed: {error}"),
    }
}

pub(super) async fn cloud_fleet_membership_install_handler(
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(signed): axum::Json<crate::cloud_fleet::SignedFleetMembershipV1>,
) -> Result<axum::Json<crate::cloud_fleet::FleetMembershipSnapshotV1>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::unauthorized(
            "fleet membership is available only over loopback",
        ));
    }
    require_cloud_sidecar(&headers)?;
    require_actor_on_bound_machine(&actor, crate::authorization::Action::CloudAdmin)?;
    let snapshot = tokio::task::spawn_blocking(move || {
        crate::cloud_fleet::install_participant_snapshot(signed)
    })
    .await
    .map_err(|error| ApiError::internal(format!("fleet membership join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("invalid fleet membership: {error:#}")))?;
    Ok(axum::Json(snapshot))
}

pub(super) async fn service_credential_mint_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<crate::service_credentials::MintRequest>,
) -> Result<axum::Json<crate::service_credentials::Issued>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::ServiceRegister,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let recipient = resolve_session_ref(&state, &body.recipient).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionSend,
        &session_authorization_resource(&state, &recipient).await,
    )?;
    let machine = state.machine_id.to_string();
    let issued = tokio::task::spawn_blocking(move || {
        crate::service_credentials::mint(body, recipient, &machine, session::now_ms())
    })
    .await
    .map_err(|_| ApiError::internal("credential mint failed"))?
    .map_err(|_| ApiError::bad_request("invalid service credential request"))?;
    Ok(axum::Json(issued))
}

pub(super) async fn service_credential_revoke_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::ServiceRegister,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    tokio::task::spawn_blocking(move || crate::service_credentials::revoke(&id))
        .await
        .map_err(|_| ApiError::internal("credential revoke failed"))?
        .map_err(|_| ApiError::bad_request("credential not found"))?;
    Ok(axum::Json(serde_json::json!({"revoked": true})))
}

pub(super) async fn auth_middleware(
    State(state): State<AppState>,
    mut req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, ApiError> {
    // detached predecessor may still forward under the legacy tunnel header during carrier refresh.
    if req.headers().contains_key("x-agentbus-tunnel") {
        return Err(ApiError::forbidden("tunnel carrier must be upgraded"));
    }
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let client = req
        .headers()
        .get("x-team-machine-client")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let started = Instant::now();
    // evaluate restricted bearer before public/loopback/paired bypasses.
    let header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let trusted_local = trusted_local_transport(peer_is_loopback(&req), req.headers());
    if path == crate::web_assets::LOGIN_PATH {
        enforce_origin_policy(req.headers())?;
        let Some(token) = state
            .token
            .as_deref()
            .filter(|_| trusted_local && crate::web_assets::embedded())
        else {
            return Err(ApiError::not_found("embedded web app unavailable"));
        };
        if method == Method::GET {
            return Ok(crate::web_assets::finish_login(req.uri().query(), token));
        }
        if !header.starts_with("Bearer ") {
            return Err(ApiError::unauthorized(
                "bearer required to open the web app",
            ));
        }
    }
    // webview subresources carry the path-scoped proxy cookie set on initial navigation.
    let cookie_token = token_from_cookie(req.headers());
    // zero and orez wake websockets carry auth in Sec-WebSocket-Protocol.
    let sync_token = req
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .and_then(token_from_sync_subprotocol);
    let browser_session = state
        .token
        .as_deref()
        .filter(|_| trusted_local)
        .and_then(|token| {
            crate::web_assets::browser_session(req.headers(), token).map(|expires| (token, expires))
        });
    let provided = header.strip_prefix("Bearer ").unwrap_or(header).trim();
    let provided = if !provided.is_empty() {
        provided
    } else if let Some(query_token) = token_from_query(req.uri().query()) {
        query_token
    } else if let Some(token) = sync_token.as_deref() {
        token
    } else {
        cookie_token
            .as_deref()
            .or(browser_session.map(|(token, _)| token))
            .unwrap_or("")
    };

    if crate::service_credentials::is_credential(provided) {
        enforce_origin_policy(req.headers())?;
        let token = provided.to_owned();
        let credential = tokio::task::spawn_blocking(move || {
            crate::service_credentials::verify(&token, session::now_ms())
        })
        .await
        .map_err(|_| ApiError::internal("service credential verification failed"))?
        .map_err(|_| ApiError::forbidden("invalid or expired service credential"))?;
        let matched = req
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str);
        if method != axum::http::Method::POST
            || matched != Some("/api/sessions/{id}/send")
            || !req
                .headers()
                .get(header::AUTHORIZATION)
                .is_some_and(|value| {
                    value
                        .to_str()
                        .is_ok_and(|value| value.starts_with("Bearer "))
                })
            || req
                .headers()
                .contains_key(crate::authorization::ACTOR_ID_HEADER)
            || req
                .headers()
                .contains_key(crate::authorization::ACTOR_TOKEN_HEADER)
            || req.headers().contains_key(federation::MACHINE_ID_HEADER)
        {
            return Err(ApiError::forbidden(
                "service credential permits only ordinary sends",
            ));
        }
        req.extensions_mut().insert(credential.actor.clone());
        req.extensions_mut().insert(credential);
        return Ok(run_logged(req, next, method, path, client, started).await);
    }
    let paired_machine_request = req.headers().contains_key(federation::MACHINE_ID_HEADER);

    let matched_path = req
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str);
    if req
        .headers()
        .contains_key(crate::scheduled_commands::MESSENGER_GRANT_HEADER)
        && (!trusted_local
            || method != Method::POST
            || matched_path != Some("/api/messenger/accounts/{id}/post"))
    {
        return Err(ApiError::forbidden(
            "schedule messenger grants permit only local posts",
        ));
    }
    if path == "/api/schedules/run" && !trusted_local {
        return Err(ApiError::forbidden("schedule runs require local transport"));
    }
    let route_rule = matched_path
        .and_then(|path| crate::route_authorization::resolve(&method, path))
        .or_else(|| crate::route_authorization::resolve(&method, &path));
    let credential = if let Some(rule) = route_rule {
        if rule.credential == crate::route_authorization::RouteCredential::Principal
            && (rule.actions.is_empty()
                || matches!(
                    rule.resource,
                    crate::route_authorization::RouteResource::ActionPublic
                        | crate::route_authorization::RouteResource::RouteCredential
                ))
        {
            return Err(ApiError::internal(format!(
                "route authorization policy is incomplete for {} {}",
                method, path
            )));
        }
        rule.credential
    } else if crate::route_authorization::is_product_surface(&path) {
        return Err(ApiError::forbidden(format!(
            "route authorization policy is missing for {} {}",
            method, path
        )));
    } else {
        crate::route_authorization::RouteCredential::Transport
    };

    enforce_origin_policy(req.headers())?;

    if matches!(
        credential,
        crate::route_authorization::RouteCredential::Public
            | crate::route_authorization::RouteCredential::SelfAuthenticated
    ) || (trusted_local && route_rule.is_none() && crate::web_assets::public_local_asset(&req))
    {
        let mut response = run_logged(req, next, method, path, client, started).await;
        if let Some((token, expires)) = browser_session {
            crate::web_assets::refresh_browser_session(expires, token, &mut response);
        }
        return Ok(response);
    }

    let principal_route = credential == crate::route_authorization::RouteCredential::Principal;
    if path == "/ws/attach" {
        if !peer_is_loopback(&req) {
            return Err(ApiError::unauthorized(
                "terminal attach websocket is available only over loopback",
            ));
        }
        if paired_machine_request {
            return Err(ApiError::unauthorized(
                "terminal attach websocket does not accept paired-machine credentials",
            ));
        }
    }

    // paired machines verify signature + current bearer via request_actor, skipping the coordinator ui bearer.
    if paired_machine_request && route_rule.is_some() {
        let actor = request_actor(&state, req.headers()).await?;
        req.extensions_mut().insert(actor);
        let mut response = run_logged(req, next, method, path, client, started).await;
        if let Some(lan) = federation::lan_header_value()
            && let Ok(value) = lan.parse()
        {
            response
                .headers_mut()
                .insert(federation::COORDINATOR_LAN_HEADER, value);
        }
        return Ok(response);
    }

    // validate transport before resolving principals so bad config cannot affect unauthenticated responses.
    let is_messenger_service = if !provided.is_empty()
        && crate::commands::messenger_ingress::is_service_token(provided)
    {
        if !crate::commands::messenger_ingress::is_allowed_messenger_service_route(&method, &path) {
            let err = ApiError::forbidden("messenger service token is not permitted on this route");
            log_http_request(&method, &path, &client, err.status, started.elapsed());
            return Err(err);
        }
        true
    } else {
        // require a loopback host too when tokenless so browser dns rebinding cannot inherit local trust.
        if !trusted_local && state.token.is_none() {
            return Err(ApiError::unauthorized("daemon requires a local request"));
        }
        if let Some(expected) = state.token.as_deref() {
            if provided.is_empty() {
                let err = ApiError::unauthorized("missing bearer token");
                log_http_request(&method, &path, &client, err.status, started.elapsed());
                return Err(err);
            }
            if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
                let err = ApiError::unauthorized("invalid bearer token");
                log_http_request(&method, &path, &client, err.status, started.elapsed());
                return Err(err);
            }
        }
        false
    };

    if principal_route {
        let actor = if is_messenger_service {
            let subject =
                crate::commands::messenger_ingress::messenger_bridge_subject(&state.machine_id);
            let actor = configured_principal_actor_off_thread(
                crate::config_engine::PrincipalKind::Service,
                subject,
                crate::session::now_ms(),
            )
            .await?;
            if path == "/ws" {
                tokio::task::spawn_blocking(move || {
                    crate::commands::messenger_ingress::narrow_messenger_bridge_actor(actor)
                })
                .await
                .map_err(|error| ApiError::internal(format!("messenger read narrowing: {error}")))?
            } else {
                actor
            }
        } else if req
            .headers()
            .contains_key(crate::cloud_devices::DEVICE_REQUEST_HEADER)
        {
            device_request_actor(&state, &mut req, &method, &path).await?
        } else if path == "/ws/attach" {
            request_terminal_actor(&state, req.headers()).await?
        } else if req
            .headers()
            .contains_key(crate::cloud_content_reader::HEADER)
        {
            if let Some(operation) =
                crate::cloud_launch_authority::LaunchOperation::for_route(method.as_str(), &path)
            {
                cloud_launch_authority_actor(&state, &mut req, operation).await?
            } else {
                cloud_content_reader_actor(&state, req.headers(), &method, &path, route_rule)
                    .await?
            }
        } else {
            request_actor(&state, req.headers()).await?
        };
        req.extensions_mut().insert(actor);
    }
    let mut response = run_logged(req, next, method, path, client, started).await;
    if let Some((token, expires)) = browser_session {
        crate::web_assets::refresh_browser_session(expires, token, &mut response);
    }
    Ok(response)
}

async fn device_request_actor(
    state: &AppState,
    req: &mut axum::extract::Request,
    method: &Method,
    path: &str,
) -> Result<crate::authorization::Actor, ApiError> {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str);
    if method != Method::POST
        || !matches!(
            route,
            Some("/api/sessions/{id}/resume" | "/api/sessions/{id}/respawn")
        )
        || [
            crate::authorization::ACTOR_ID_HEADER,
            crate::authorization::ACTOR_TOKEN_HEADER,
            crate::authorization::CLI_ORIGIN_HEADER,
            federation::MACHINE_ID_HEADER,
            crate::cloud_content_reader::HEADER,
            "x-team-machine-cloud-writer",
            "x-team-machine-cloud-device",
        ]
        .iter()
        .any(|name| req.headers().contains_key(*name))
    {
        return Err(ApiError::unauthorized("invalid device request credentials"));
    }
    let encoded = actor_header(req.headers(), crate::cloud_devices::DEVICE_REQUEST_HEADER)?
        .filter(|value| value.len() <= 2048)
        .ok_or_else(|| ApiError::unauthorized("invalid device request proof"))?;
    let proof = serde_json::from_slice::<crate::cloud_devices::DeviceRequestProof>(
        &URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| ApiError::unauthorized("invalid device request proof"))?,
    )
    .map_err(|_| ApiError::unauthorized("invalid device request proof"))?;
    let bytes = axum::body::to_bytes(std::mem::take(req.body_mut()), 2 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("invalid device request body"))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::bad_request("invalid device request body"))?;
    if !value
        .get("request_id")
        .and_then(Json::as_str)
        .is_some_and(|id| !id.is_empty() && id.len() <= 200)
    {
        return Err(ApiError::bad_request(
            "device requests require a request id",
        ));
    }
    let machine = durable_machine(state).await?;
    let method = method.to_string();
    let path = path.to_string();
    let signed_bytes = bytes.clone();
    let actor = tokio::task::spawn_blocking(move || {
        let key = machine
            .encryption_private_key()
            .map_err(|error| ApiError::internal(format!("read machine encryption key: {error:#}")))?
            .ok_or_else(|| ApiError::unauthorized("invalid device request proof"))?;
        let verified = crate::cloud_devices::verify_device_request(
            &key,
            machine.id(),
            &proof,
            &method,
            &path,
            &signed_bytes,
            session::now_ms(),
        )
        .map_err(|error| ApiError::internal(format!("verify device request: {error}")))?;
        let crate::cloud_devices::DeviceProof::Ok(device) = verified else {
            return Err(ApiError::unauthorized("invalid device request proof"));
        };
        let now_ms = session::now_ms();
        let snapshot = crate::config_engine::principal_global_snapshot()
            .map_err(|error| ApiError::internal(format!("load principal config: {error}")))?;
        if snapshot
            .principal_by_identity(
                crate::config_engine::PrincipalKind::HumanDevice,
                Some(&device.device_id),
            )
            .is_some()
        {
            configured_principal_actor(
                crate::config_engine::PrincipalKind::HumanDevice,
                &device.device_id,
                now_ms,
            )
        } else {
            // approved device proof inherits daemon-client grants as HumanDevice so resume works without per-phone principal yaml.
            let mut actor = configured_principal_actor(
                crate::config_engine::PrincipalKind::Service,
                &format!("daemon-client@{}", machine.id()),
                now_ms,
            )?;
            actor.kind = crate::authorization::ActorKind::HumanDevice;
            actor.id = device.device_id;
            Ok(actor)
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("device request join: {error}")))??;
    *req.body_mut() = axum::body::Body::from(bytes);
    Ok(actor)
}

// separate proof domain keeps content reads GET-only and distinct from writer authority.
async fn cloud_launch_authority_actor(
    state: &AppState,
    req: &mut axum::extract::Request,
    operation: crate::cloud_launch_authority::LaunchOperation,
) -> Result<crate::authorization::Actor, ApiError> {
    let headers = req.headers();
    require_cloud_sidecar(headers)?;
    if [
        crate::authorization::ACTOR_ID_HEADER,
        crate::authorization::ACTOR_TOKEN_HEADER,
        federation::MACHINE_ID_HEADER,
        "x-team-machine-cloud-device",
        "x-team-machine-authorized-session",
    ]
    .iter()
    .any(|name| headers.contains_key(*name))
    {
        return Err(ApiError::unauthorized(
            "ambiguous launch authority credentials",
        ));
    }
    let encoded = actor_header(headers, crate::cloud_content_reader::HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing launch authority"))?
        .to_string();
    let fingerprint = actor_header(headers, "x-team-machine-authorized-device")?
        .ok_or_else(|| ApiError::unauthorized("missing authenticated launch authority machine"))?
        .to_string();
    let body = match operation {
        crate::cloud_launch_authority::LaunchOperation::Lookup => {
            Query::<LaunchLookupBody>::try_from_uri(req.uri())
                .map_err(|_| ApiError::bad_request("invalid launch lookup query"))?
                .0
        }
        crate::cloud_launch_authority::LaunchOperation::Settle => {
            let bytes = axum::body::to_bytes(std::mem::take(req.body_mut()), 1024)
                .await
                .map_err(|_| ApiError::bad_request("invalid launch settlement body"))?;
            let body = serde_json::from_slice::<LaunchLookupBody>(&bytes)
                .map_err(|_| ApiError::bad_request("invalid launch settlement body"))?;
            *req.body_mut() = axum::body::Body::from(bytes);
            body
        }
        crate::cloud_launch_authority::LaunchOperation::Spawn
        | crate::cloud_launch_authority::LaunchOperation::Respawn
        | crate::cloud_launch_authority::LaunchOperation::MessengerPost => {
            return Err(ApiError::unauthorized(
                "spawn authority requires a spawn body",
            ));
        }
    };
    let machine = durable_machine(state).await?;
    tokio::task::spawn_blocking(move || {
        let proof = crate::cloud_launch_authority::CloudLaunchAuthority::decode(&encoded)
            .map_err(|_| ApiError::unauthorized("invalid launch authority"))?;
        let actor = proof
            .verify(
                &machine,
                &fingerprint,
                &body.launch_token,
                operation,
                session::now_ms(),
            )
            .map_err(|_| ApiError::unauthorized("invalid launch authority"))?;
        let resource = crate::authorization::Resource::machine(machine.id());
        // require both attested scopes and owner grants so refreshing never expands proof.
        require_actor(
            &refresh_long_lived_principal(&actor)?,
            operation.action(),
            &resource,
        )?;
        require_actor(&actor, operation.action(), &resource)?;
        Ok(actor)
    })
    .await
    .map_err(|error| ApiError::internal(format!("launch authority join: {error}")))?
}

async fn cloud_content_reader_actor(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    path: &str,
    rule: Option<&crate::route_authorization::RouteAuthorizationRule>,
) -> Result<crate::authorization::Actor, ApiError> {
    use crate::authorization::{Action, Resource};
    require_cloud_sidecar(headers)?;
    if method != Method::GET
        || !rule.is_some_and(|rule| {
            rule.resource == crate::route_authorization::RouteResource::Session
                && rule.actions == [Action::SessionContentRead]
        })
        || [
            crate::authorization::ACTOR_ID_HEADER,
            crate::authorization::ACTOR_TOKEN_HEADER,
            federation::MACHINE_ID_HEADER,
            "x-team-machine-cloud-device",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return Err(ApiError::unauthorized(
            "invalid content reader route or credentials",
        ));
    }
    let encoded = actor_header(headers, crate::cloud_content_reader::HEADER)?
        .ok_or_else(|| ApiError::unauthorized("missing content reader"))?
        .to_string();
    let fingerprint = actor_header(headers, "x-team-machine-authorized-device")?
        .ok_or_else(|| ApiError::unauthorized("missing authenticated content reader machine"))?
        .to_string();
    let machine = durable_machine(state).await?;
    let path = path.to_string();
    let actor = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let proof = crate::cloud_content_reader::CloudContentReader::decode(&encoded)
            .map_err(|_| ApiError::unauthorized("invalid content reader"))?;
        let id = proof.session_id();
        if !path.starts_with(&format!("/api/sessions/{id}/")) {
            return Err(ApiError::unauthorized(
                "content reader targets another session",
            ));
        }
        let actor = proof
            .verify(&machine, &fingerprint, id, crate::session::now_ms())
            .map_err(|_| ApiError::unauthorized("invalid content reader"))?;
        let record = session::load_record(id)
            .map_err(|_| ApiError::not_found("session is not owned here"))?;
        if record.machine_id.as_deref() != Some(machine.id())
            || crate::session_move::cloud_publish_withheld(id)
        {
            return Err(ApiError::forbidden("session is not owned here"));
        }
        require_actor(
            &actor,
            Action::SessionContentRead,
            &Resource::local_session_record(&record, Some(machine.id().into())),
        )?;
        Ok(actor)
    })
    .await
    .map_err(|error| ApiError::internal(format!("content reader join: {error}")))??;
    Ok(actor)
}

pub(super) async fn request_actor(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::authorization::Actor, ApiError> {
    if headers.contains_key(crate::cloud_content_reader::HEADER) {
        return Err(ApiError::unauthorized(
            "content reader requires a session read route",
        ));
    }
    let actor_id = actor_header(headers, crate::authorization::ACTOR_ID_HEADER)?;
    let actor_token = actor_header(headers, crate::authorization::ACTOR_TOKEN_HEADER)?;
    let cloud_writer = headers.get("x-team-machine-cloud-writer");
    let cloud_device = actor_header(headers, "x-team-machine-cloud-device")?;
    if let Some(proof) = actor_header(headers, crate::authorization::CLI_ORIGIN_HEADER)? {
        if actor_id.is_some()
            || actor_token.is_some()
            || cloud_writer.is_some()
            || cloud_device.is_some()
        {
            return Err(ApiError::unauthorized("ambiguous CLI origin credentials"));
        }
        let (origin_machine, public_key) = if headers.contains_key(federation::MACHINE_ID_HEADER) {
            let machine_id = authenticate_paired_machine_headers(headers).await?;
            let peer_id = machine_id.clone();
            let peer = tokio::task::spawn_blocking(move || federation::PeerRecord::load(&peer_id))
                .await
                .map_err(|error| ApiError::internal(format!("paired machine join: {error}")))?
                .map_err(|error| ApiError::internal(format!("load paired machine: {error:#}")))?
                .ok_or_else(|| ApiError::unauthorized("invalid paired-machine credential"))?;
            (machine_id, peer.pubkey)
        } else {
            if state.token.is_some() {
                require_direct_pairing_credential(state.token.as_deref(), headers).map_err(
                    |_| ApiError::unauthorized("CLI origin requires the local daemon bearer"),
                )?;
            }
            (
                state.machine_id.to_string(),
                state.machine.keypair.public.clone(),
            )
        };
        let verb = crate::authorization::verify_cli_origin(proof, &public_key, session::now_ms())
            .map_err(|_| ApiError::unauthorized("invalid signed CLI origin"))?;
        let id = format!("cli:{verb}@{origin_machine}");
        return tokio::task::spawn_blocking(move || {
            let mut actor = crate::authorization::global_principal_actor(
                crate::config_engine::PrincipalKind::LocalCli,
                None,
                session::now_ms(),
            )?;
            actor.id = id;
            actor.machine_id = Some(origin_machine);
            anyhow::Ok(actor)
        })
        .await
        .map_err(|error| ApiError::internal(format!("CLI origin join: {error}")))?
        .map_err(|error| ApiError::internal(format!("resolve CLI origin: {error:#}")));
    }
    if headers.contains_key(federation::MACHINE_ID_HEADER) {
        if actor_id.is_some()
            || actor_token.is_some()
            || cloud_writer.is_some()
            || cloud_device.is_some()
        {
            return Err(ApiError::unauthorized("ambiguous actor credentials"));
        }
        return paired_machine_actor(headers).await;
    }
    if (actor_id.is_some() || actor_token.is_some()) && cloud_writer.is_some() {
        return Err(ApiError::unauthorized("ambiguous actor credentials"));
    }
    if cloud_device.is_some() && cloud_writer.is_none() {
        return Err(ApiError::unauthorized(
            "cloud device actor requires the local writer",
        ));
    }
    let actor_credentials = match (actor_id, actor_token) {
        (Some(actor_id), Some(actor_token)) => Some((actor_id, actor_token)),
        (None, None) => None,
        _ => return Err(ApiError::unauthorized("incomplete actor credentials")),
    };
    let now_ms = session::now_ms();
    if let Some((actor_id, actor_token)) = actor_credentials {
        let actor_id = actor_id.to_string();
        let actor_token = actor_token.to_string();
        return tokio::task::spawn_blocking(move || {
            crate::authorization::verified_session_actor(&actor_id, &actor_token, now_ms)
                .inspect_err(|error| {
                    tracing::warn!("actor verification failed for {actor_id}: {error:#}")
                })
        })
        .await
        .map_err(|error| ApiError::internal(format!("actor verification join: {error}")))?
        .map_err(|error| actor_verification_error(&error, "invalid actor bearer"));
    }
    if cloud_writer.is_some() {
        require_cloud_sidecar(headers)?;
        if let Some(principal_id) = cloud_device {
            let principal_id = principal_id.to_string();
            let (device_active, machine_active) = tokio::task::spawn_blocking({
                let principal_id = principal_id.clone();
                move || {
                    let device_active = crate::cloud_fleet::is_device_active(&principal_id)?;
                    let machine_active = if device_active {
                        false
                    } else {
                        crate::cloud_fleet::is_machine_active(&principal_id)?
                    };
                    anyhow::Ok((device_active, machine_active))
                }
            })
            .await
            .map_err(|error| {
                ApiError::internal(format!("cloud principal verification join: {error}"))
            })?
            .map_err(|error| {
                ApiError::internal(format!("load cloud principal registry: {error}"))
            })?;
            if device_active {
                return configured_principal_actor_off_thread(
                    crate::config_engine::PrincipalKind::HumanDevice,
                    principal_id,
                    now_ms,
                )
                .await;
            }
            if machine_active {
                return configured_principal_actor_off_thread(
                    crate::config_engine::PrincipalKind::Service,
                    principal_id,
                    now_ms,
                )
                .await;
            }
            return Err(ApiError::unauthorized(
                "cloud principal is not locally approved",
            ));
        }
        return configured_principal_actor_off_thread(
            crate::config_engine::PrincipalKind::Service,
            format!("cloud-writer@{}", state.machine_id),
            now_ms,
        )
        .await;
    }
    // daemon bearer and tokenless access authenticate a local client, not a person.
    configured_principal_actor_off_thread(
        crate::config_engine::PrincipalKind::Service,
        format!("daemon-client@{}", state.machine_id),
        now_ms,
    )
    .await
}

pub(super) fn configured_principal_actor(
    kind: crate::config_engine::PrincipalKind,
    subject: &str,
    now_ms: u64,
) -> Result<crate::authorization::Actor, ApiError> {
    crate::authorization::global_principal_actor(kind, Some(subject), now_ms)
        .map_err(|error| ApiError::internal(format!("resolve principal `{subject}`: {error}")))
}

/// resolve principal off the async runtime because it stats and re-reads config on every request.
pub(super) async fn configured_principal_actor_off_thread(
    kind: crate::config_engine::PrincipalKind,
    subject: String,
    now_ms: u64,
) -> Result<crate::authorization::Actor, ApiError> {
    tokio::task::spawn_blocking(move || configured_principal_actor(kind, &subject, now_ms))
        .await
        .map_err(|error| ApiError::internal(format!("principal resolution join: {error}")))?
}

/// off-thread principal refresh per inbound terminal frame.
pub(super) async fn refresh_long_lived_principal_off_thread(
    actor: &crate::authorization::Actor,
) -> Result<crate::authorization::Actor, ApiError> {
    let actor = actor.clone();
    tokio::task::spawn_blocking(move || refresh_long_lived_principal(&actor))
        .await
        .map_err(|error| ApiError::internal(format!("actor refresh join: {error}")))?
}

pub(super) fn refresh_long_lived_principal(
    actor: &crate::authorization::Actor,
) -> Result<crate::authorization::Actor, ApiError> {
    let now_ms = crate::session::now_ms();
    let kind = match actor.kind {
        crate::authorization::ActorKind::HumanDevice => {
            crate::config_engine::PrincipalKind::HumanDevice
        }
        crate::authorization::ActorKind::Service => crate::config_engine::PrincipalKind::Service,
        crate::authorization::ActorKind::AgentSession => {
            // forwarded remote sessions have no local record, so claims hold until expiry.
            if actor.machine_id.is_some() && actor.machine_id != crate::machine::this_machine_id() {
                if !actor.is_current(now_ms) {
                    return Err(ApiError::forbidden("actor session claim is expired"));
                }
                return Ok(actor.clone());
            }
            return crate::authorization::refresh_verified_session_actor(actor, now_ms).map_err(
                |error| {
                    authority_unavailable_error(&error).unwrap_or_else(|| {
                        ApiError::forbidden(format!("actor session is revoked: {error:#}"))
                    })
                },
            );
        }
        crate::authorization::ActorKind::LocalCli => return Ok(actor.clone()),
    };
    let refreshed = crate::authorization::global_principal_actor(kind, Some(&actor.id), now_ms)
        .map_err(|error| {
            ApiError::internal(format!("resolve principal `{}`: {error}", actor.id))
        })?;
    if actor.kind == crate::authorization::ActorKind::Service
        && actor.id.starts_with("messenger-bridge@")
    {
        return Ok(crate::commands::messenger_ingress::narrow_messenger_bridge_actor(refreshed));
    }
    Ok(refreshed)
}

pub(super) fn actor_header<'a>(
    headers: &'a HeaderMap,
    name: &'static str,
) -> Result<Option<&'a str>, ApiError> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|value| {
            value
                .to_str()
                .map_err(|_| ApiError::unauthorized("invalid actor credential encoding"))
        })
        .transpose()?;
    if values.next().is_some() {
        return Err(ApiError::unauthorized("multiple actor credentials"));
    }
    Ok(value)
}

async fn request_terminal_actor(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::authorization::Actor, ApiError> {
    let actor_id = actor_header(headers, crate::authorization::ACTOR_ID_HEADER)?;
    let actor_token = actor_header(headers, crate::authorization::ACTOR_TOKEN_HEADER)?;
    let (actor_id, actor_token) = match (actor_id, actor_token) {
        (Some(actor_id), Some(actor_token)) => (actor_id, actor_token),
        (None, None) => {
            return configured_principal_actor(
                crate::config_engine::PrincipalKind::Service,
                &format!("daemon-client@{}", state.machine_id),
                session::now_ms(),
            );
        }
        _ => {
            return Err(ApiError::unauthorized(
                "terminal attach requires complete actor credentials",
            ));
        }
    };
    let actor_id = actor_id.to_string();
    let actor_token = actor_token.to_string();
    let now_ms = session::now_ms();
    tokio::task::spawn_blocking(move || {
        crate::authorization::verified_session_actor_for_terminal_connection(
            &actor_id,
            &actor_token,
            now_ms,
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("terminal actor verification join: {error}")))?
    .map_err(|error| actor_verification_error(&error, "invalid terminal actor bearer"))
}

/// return 503 when config fails to load rather than falsely returning 401.
fn actor_verification_error(error: &anyhow::Error, invalid: &str) -> ApiError {
    authority_unavailable_error(error).unwrap_or_else(|| ApiError::unauthorized(invalid))
}

fn authority_unavailable_error(error: &anyhow::Error) -> Option<ApiError> {
    error
        .downcast_ref::<crate::authorization::AuthorityUnavailable>()
        .map(|_| ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: crate::authorization::AUTHORITY_UNAVAILABLE_REPLY.into(),
        })
}

async fn run_logged(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
    method: axum::http::Method,
    path: String,
    client: String,
    started: Instant,
) -> axum::response::Response {
    let mut abandoned = AbandonedRequestLog {
        method: &method,
        path: &path,
        client: &client,
        started,
        armed: true,
    };
    if method == axum::http::Method::POST
        && req
            .extensions()
            .get::<MatchedPath>()
            .is_some_and(|matched| matched.as_str() == "/api/sessions/{id}/stop")
        && let Some(actor) = req.extensions().get::<crate::authorization::Actor>()
    {
        let target = path
            .strip_prefix("/api/sessions/")
            .and_then(|rest| rest.strip_suffix("/stop"))
            .unwrap_or("-");
        let flags = ["preserve_children", "orphan_ok", "successor"]
            .into_iter()
            .filter(|flag| {
                req.uri().query().is_some_and(|query| {
                    query
                        .split('&')
                        .any(|part| part.split('=').next() == Some(*flag))
                })
            })
            .collect::<Vec<_>>()
            .join(",");
        log_stop_request(
            "rest",
            target,
            &flags,
            actor,
            req.headers(),
            req.extensions(),
        );
    }
    let response = next.run(req).await;
    abandoned.armed = false;
    log_http_request(
        &method,
        &path,
        &client,
        response.status(),
        started.elapsed(),
    );
    response
}

/// logs dropped requests on client timeout or disconnect before handler completion.
struct AbandonedRequestLog<'a> {
    method: &'a axum::http::Method,
    path: &'a str,
    client: &'a str,
    started: Instant,
    armed: bool,
}

impl Drop for AbandonedRequestLog<'_> {
    fn drop(&mut self) {
        if self.armed && self.path != "/health" {
            tracing::warn!(
                method = %self.method,
                path = self.path,
                client = self.client,
                elapsed_ms = self.started.elapsed().as_millis(),
                "http request abandoned before it finished"
            );
        }
    }
}

const STOP_TRACE_CLAIM_MAX: usize = 96;

// strip non-printable ascii so untrusted headers cannot forge or split log lines.
fn untrusted_log_text(text: &str) -> String {
    let text = if text.is_empty() { "-" } else { text };
    text.chars()
        .take(STOP_TRACE_CLAIM_MAX)
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// logs every stop request at INFO before routing; caller claims are untrusted and credentials are omitted.
pub(crate) fn log_stop_request(
    channel: &str,
    target: &str,
    flags: &str,
    actor: &crate::authorization::Actor,
    headers: &HeaderMap,
    extensions: &axum::http::Extensions,
) {
    fn claim(value: Option<&HeaderValue>) -> &str {
        value.and_then(|v| v.to_str().ok()).unwrap_or("")
    }
    let peer = extensions
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map_or_else(|| "-".to_string(), |info| info.0.to_string());
    tracing::info!(
        channel,
        target = %untrusted_log_text(target),
        flags,
        actor_kind = actor.kind.as_str(),
        actor_id = %actor.id,
        peer,
        tunneled = headers.contains_key("x-team-machine-tunnel"),
        paired_machine = %untrusted_log_text(claim(headers.get(federation::MACHINE_ID_HEADER))),
        claimed_client = %untrusted_log_text(claim(headers.get("x-team-machine-client"))),
        claimed_cloud_device = %untrusted_log_text(claim(headers.get("x-team-machine-cloud-device"))),
        user_agent = %untrusted_log_text(claim(headers.get(header::USER_AGENT))),
        origin = %untrusted_log_text(claim(headers.get(header::ORIGIN))),
        "stop request"
    );
}

const ROUTINE_REQUEST_MAX: Duration = Duration::from_millis(500);

fn log_http_request(
    method: &axum::http::Method,
    path: &str,
    client: &str,
    status: StatusCode,
    elapsed: Duration,
) {
    if path == "/health" {
        return;
    }
    // keep fast 2xx polling at DEBUG so unrotated launchd logs do not grow unbounded.
    let routine = status.is_success() && elapsed < ROUTINE_REQUEST_MAX;
    if routine {
        tracing::debug!(
            method = %method,
            path,
            status = status.as_u16(),
            client,
            elapsed_ms = elapsed.as_millis(),
            "http request"
        );
    } else {
        tracing::info!(
            method = %method,
            path,
            status = status.as_u16(),
            client,
            elapsed_ms = elapsed.as_millis(),
            "http request"
        );
    }
}

pub(super) fn token_from_query(query: Option<&str>) -> Option<&str> {
    let query = query?;
    for part in query.split('&') {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        if key == "access_token" || key == "token" {
            return Some(value);
        }
    }
    None
}

pub(super) fn token_from_cookie(headers: &HeaderMap) -> Option<String> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookie.split(';') {
        if let Some(value) = part.trim().strip_prefix("ab_proxy=") {
            return Some(value.to_string());
        }
    }
    None
}

/// decode Sec-WebSocket-Protocol token (zero: urlencoded base64 json, orez wake: orez-auth.<base64url>).
pub(crate) fn token_from_sync_subprotocol(raw: &str) -> Option<String> {
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(encoded) = part.strip_prefix("orez-auth.") {
            if let Ok(bytes) =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded.as_bytes())
                && let Ok(token) = String::from_utf8(bytes)
                && !token.is_empty()
            {
                return Some(token);
            }
            continue;
        }
        let decoded = match crate::url_encoding::decode(part, true) {
            Some(s) => s,
            None => continue,
        };
        let bytes = match base64::engine::general_purpose::STANDARD.decode(decoded.as_bytes()) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let json: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some(token) = json.get("authToken").and_then(|v| v.as_str())
            && !token.is_empty()
        {
            return Some(token.to_string());
        }
    }
    None
}

pub(super) fn enforce_origin_policy(headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return Ok(());
    };
    let origin = origin
        .to_str()
        .map_err(|_| ApiError::forbidden("invalid Origin header"))?;
    let Some(origin_authority) = origin_authority(origin) else {
        return Err(ApiError::forbidden("invalid Origin header"));
    };
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::forbidden("Origin requires Host header"))?;

    // same-origin non-loopback requests rely on auth_middleware's bearer check against dns rebinding.
    if origin_authority.eq_ignore_ascii_case(host) {
        return Ok(());
    }
    // allow cross-origin dev servers only when reached on loopback so public hosts cannot forge dev origin.
    if is_loopback_authority(host) && is_team_machine_dev_origin(&origin_authority) {
        return Ok(());
    }
    Err(ApiError::forbidden(
        "cross-origin requests are not accepted",
    ))
}

fn origin_authority(origin: &str) -> Option<String> {
    let uri = origin.parse::<axum::http::Uri>().ok()?;
    let scheme = uri.scheme_str()?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    uri.authority()
        .map(|authority| authority.as_str().to_string())
}

fn is_loopback_authority(authority: &str) -> bool {
    authority
        .parse::<axum::http::uri::Authority>()
        .is_ok_and(|authority| {
            !authority.as_str().contains('@')
                && (authority.as_str().len() == authority.host().len()
                    || authority.port_u16().is_some())
                && is_loopback_host(
                    authority
                        .host()
                        .trim_start_matches('[')
                        .trim_end_matches(']'),
                )
        })
}

fn is_team_machine_dev_origin(authority: &str) -> bool {
    // loopback dev ports: 4280 (gui web) and 5173 (sootsim).
    matches!(authority_port(authority), Some(4280) | Some(5173)) && is_loopback_authority(authority)
}

fn authority_port(authority: &str) -> Option<u16> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (_, after_host) = rest.split_once(']')?;
        return after_host.strip_prefix(':')?.parse().ok();
    }
    authority.split_once(':')?.1.parse().ok()
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|addr| addr.is_loopback())
}

pub(crate) const FLEET_ERROR_BODY_PREFIX: &str = "\u{1e}team-machine-fleet-error:";

#[derive(Clone, Debug)]
pub(crate) struct ApiError {
    pub(super) status: StatusCode,
    pub(crate) message: String,
}

impl ApiError {
    pub(super) fn forbidden(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: msg.into(),
        }
    }
    pub(super) fn unauthorized(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: msg.into(),
        }
    }
    pub(super) fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: msg.into(),
        }
    }
    pub(super) fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }
    pub(super) fn internal(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: msg.into(),
        }
    }
    pub(super) fn gateway_timeout(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::GATEWAY_TIMEOUT,
            message: msg.into(),
        }
    }

    /// human-readable error; callers displaying text must decode fleet error envelopes first.
    pub(super) fn client_message(&self) -> String {
        self.message
            .strip_prefix(FLEET_ERROR_BODY_PREFIX)
            .and_then(|encoded| serde_json::from_str::<Json>(encoded).ok())
            .and_then(|body| {
                body.get("error")
                    .and_then(|error| error.get("message"))
                    .and_then(Json::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| self.message.clone())
    }

    pub(super) fn is_pending_launch(&self) -> bool {
        self.message
            .strip_prefix(FLEET_ERROR_BODY_PREFIX)
            .and_then(|encoded| crate::fleet::decode_error_envelope(encoded.as_bytes()))
            .and_then(|err| err.data)
            .is_some_and(|data| {
                data.get("pending_launch_token").is_some()
                    || data.get("pending_session_id").is_some()
            })
    }
}

pub(super) fn require_actor(
    actor: &crate::authorization::Actor,
    action: crate::authorization::Action,
    resource: &crate::authorization::Resource,
) -> Result<(), ApiError> {
    let (resource_kind, resource_id) = match resource {
        crate::authorization::Resource::Network => ("network", "network".to_string()),
        crate::authorization::Resource::Machine { id } => ("machine", id.clone()),
        crate::authorization::Resource::Project { id, .. } => ("project", id.clone()),
        crate::authorization::Resource::Worktree { id, .. } => ("worktree", id.clone()),
        crate::authorization::Resource::Task { id, .. } => ("task", id.clone()),
        crate::authorization::Resource::Session { id, .. } => ("session", id.clone()),
        crate::authorization::Resource::SpawnTarget {
            machine_id,
            project_id,
            parent_id,
            team_run_id,
        } => (
            "spawn target",
            format!(
                "machine={} project={} parent={} team={}",
                machine_id.as_deref().unwrap_or("none"),
                project_id.as_deref().unwrap_or("none"),
                parent_id.as_deref().unwrap_or("none"),
                team_run_id.as_deref().unwrap_or("none")
            ),
        ),
    };
    crate::authorization::enforce(actor, action, resource, session::now_ms()).map_err(|denied| {
        let hint = if denied.reason == "human_launched_target" {
            "; a person started that session, so an agent needs a permission grant naming this session itself (a network-wide grant does not reach it)"
        } else {
            ""
        };
        ApiError::forbidden(format!(
            "actor `{}` is not allowed to {} {} `{}`{hint}",
            actor.id,
            action.as_str(),
            resource_kind,
            resource_id,
        ))
    })
}

pub(super) fn require_config_catalog_actor(
    actor: &crate::authorization::Actor,
    machine_id: &str,
) -> Result<(), ApiError> {
    require_actor(
        actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(machine_id),
    )
}

pub(super) fn require_actor_on_bound_machine(
    actor: &crate::authorization::Actor,
    action: crate::authorization::Action,
) -> Result<(), ApiError> {
    let machine_id = actor
        .machine_id
        .as_deref()
        .ok_or_else(|| ApiError::forbidden("actor has no machine binding"))?;
    require_actor(
        actor,
        action,
        &crate::authorization::Resource::machine(machine_id),
    )
}

pub(super) async fn sync_authorization_middleware(
    Extension(actor): Extension<crate::authorization::Actor>,
    request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, ApiError> {
    for action in &crate::route_authorization::ZERO_ROUTE_ACTIONS
        [..crate::route_authorization::ZERO_SUBSCRIPTION_ACTION_COUNT]
    {
        require_actor(&actor, *action, &crate::authorization::Resource::Network)?;
    }
    Ok(next.run(request).await)
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        if let Some(encoded) = self.message.strip_prefix(FLEET_ERROR_BODY_PREFIX)
            && let Ok(body) = serde_json::from_str::<Json>(encoded)
        {
            return (self.status, axum::Json(body)).into_response();
        }
        (
            self.status,
            axum::Json(serde_json::json!({"error": self.message})),
        )
            .into_response()
    }
}

pub(super) fn session_start_api_error(error: anyhow::Error) -> ApiError {
    if let Some(pending) = error.downcast_ref::<crate::commands::spawn::SessionPreparationPending>()
    {
        return fleet_error_to_api(
            crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::DeadlineExceeded,
                pending.to_string(),
            )
            .with_data(serde_json::json!({ "pending_launch_token": pending.token })),
        );
    }
    if error.is::<launch_executor::Unconfirmed>() {
        return ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: format!("{error:#}"),
        };
    }
    if let Some(pending) = error.downcast_ref::<crate::commands::spawn::SessionStartPending>() {
        // return pending id in a structured envelope on HTTP timeout so clients poll instead of double-spawning.
        return fleet_error_to_api(
            crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::DeadlineExceeded,
                pending.to_string(),
            )
            .with_data(serde_json::json!({ "pending_session_id": pending.id })),
        );
    }
    ApiError::bad_request(format!("{error:#}"))
}

#[cfg(test)]
mod session_start_api_tests {}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        ApiError::internal(format!("{err:#}"))
    }
}

impl ApiError {
    pub(super) fn from_serde(err: serde_json::Error) -> Self {
        ApiError::internal(format!("serialize: {err}"))
    }
}

#[cfg(test)]
mod auth_tests {
    use super::{peer_is_loopback, require_direct_pairing_credential};
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::Request;
    use std::net::SocketAddr;

    fn req_with_peer(peer: Option<SocketAddr>) -> Request<Body> {
        let mut req = Request::builder()
            .uri("/api/version")
            .body(Body::empty())
            .unwrap();
        if let Some(addr) = peer {
            req.extensions_mut().insert(ConnectInfo(addr));
        }
        req
    }

    #[test]
    fn pairing_middleware_rejects_untrusted_origins_and_preserves_public_errors() {
        {
            for (peer, expected) in [
                (Some(SocketAddr::from(([127, 0, 0, 1], 54321))), true),
                (
                    Some(SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 54321))),
                    true,
                ),
                (Some(SocketAddr::from(([192, 168, 12, 176], 7778))), false),
                (Some(SocketAddr::from(([100, 76, 80, 58], 7778))), false),
                (None, false),
            ] {
                assert_eq!(peer_is_loopback(&req_with_peer(peer)), expected, "{peer:?}");
            }
        }

        {
            use crate::route_authorization::{RouteCredential, resolve};
            use axum::http::Method;
            assert_eq!(
                resolve(&Method::POST, "/api/cloud/trusted-devices")
                    .expect("device enrollment route")
                    .credential,
                RouteCredential::SelfAuthenticated
            );
            assert_eq!(
                resolve(&Method::GET, "/api/cloud/trusted-devices/requests/abc")
                    .expect("device enrollment status route")
                    .credential,
                RouteCredential::SelfAuthenticated
            );
            assert_eq!(
                resolve(&Method::GET, "/api/cloud/trusted-devices")
                    .expect("trusted device registry route")
                    .credential,
                RouteCredential::Principal
            );
            assert!(resolve(&Method::POST, "/api/cloud/rows").is_none());
            assert_eq!(
                resolve(&Method::POST, "/api/cloud/trusted-devices/requests/abc")
                    .unwrap()
                    .credential,
                RouteCredential::Principal
            );
            assert!(
                resolve(
                    &Method::GET,
                    "/api/cloud/trusted-devices/requests/abc/extra"
                )
                .is_none()
            );
        }

        {
            assert!(require_direct_pairing_credential(Some("secret"), &bearer("secret")).is_ok());

            assert!(
                require_direct_pairing_credential(Some("secret"), &axum::http::HeaderMap::new())
                    .is_err()
            );
            assert!(require_direct_pairing_credential(Some("secret"), &bearer("")).is_err());
            assert!(require_direct_pairing_credential(Some("secret"), &bearer("wrong")).is_err());
            assert!(require_direct_pairing_credential(Some("secret"), &bearer("secret ")).is_err());
            let mut duplicate = bearer("secret");
            duplicate.append(
                axum::http::header::AUTHORIZATION,
                axum::http::HeaderValue::from_static("Bearer secret"),
            );
            assert!(require_direct_pairing_credential(Some("secret"), &duplicate).is_err());
            assert!(require_direct_pairing_credential(None, &bearer("secret")).is_err());
        }

        {
            let mut headers = bearer("secret");
            headers.insert(
                "x-team-machine-tunnel",
                axum::http::HeaderValue::from_static("1"),
            );
            assert!(require_direct_pairing_credential(Some("secret"), &headers).is_err());
        }
    }

    fn bearer(value: &str) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {value}")).unwrap(),
        );
        headers
    }

    #[tokio::test]
    async fn pairing_failures_are_publicly_indistinguishable() {
        let mut tunneled = bearer("secret");
        tunneled.insert(
            "x-team-machine-tunnel",
            axum::http::HeaderValue::from_static("1"),
        );
        let mut rendered = Vec::new();
        for result in [
            require_direct_pairing_credential(Some("secret"), &tunneled),
            require_direct_pairing_credential(Some("secret"), &bearer("wrong")),
            require_direct_pairing_credential(Some("secret"), &axum::http::HeaderMap::new()),
            require_direct_pairing_credential(None, &bearer("secret")),
        ] {
            let response = super::device_error_response(result.unwrap_err());
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            rendered.push((status, body));
        }
        assert_eq!(rendered[0].0, axum::http::StatusCode::UNAUTHORIZED);
        assert!(rendered.iter().all(|entry| *entry == rendered[0]));
    }
}

#[cfg(test)]
mod actor_authority_unavailable_tests {
    use super::*;

    /// config-load failure during bearer check must return 503 rather than 401.
    #[test]
    fn unloadable_config_is_a_retryable_503_not_an_invalid_bearer() {
        let unloadable = anyhow::Error::new(crate::authorization::AuthorityUnavailable(
            "profile directory is missing profile.md".into(),
        ));
        let reply = actor_verification_error(&unloadable, "invalid actor bearer");
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            reply.message,
            crate::authorization::AUTHORITY_UNAVAILABLE_REPLY
        );

        let refused = actor_verification_error(&anyhow::anyhow!("invalid actor bearer"), "x");
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }
}
