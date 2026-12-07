use super::*;
use crate::crypto::constant_time_eq;

// --- middleware ------------------------------------------------------------

/// True when the request's TCP peer is loopback — the connection physically
/// originates on this machine. `ConnectInfo<SocketAddr>` is populated by
/// `into_make_service_with_connect_info`; it is absent in unit tests that drive
/// the router via `tower::ServiceExt::oneshot`, where this reads false (so the
/// loopback bypass stays opt-in to real network serving).
pub(super) fn peer_is_loopback(req: &axum::http::Request<axum::body::Body>) -> bool {
    req.extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .is_some_and(|info| info.0.ip().is_loopback())
}

/// Did this request reach us through the public tunnel proxy rather than from a
/// process on this machine?
///
/// The tokenless-loopback bypass in `auth_middleware` reads "the TCP peer is on
/// this machine, so a person with a shell here could do this anyway". A reverse
/// proxy silently breaks that reasoning: cloudflared and the PIN proxy both
/// connect over loopback, so every public request would inherit the trust meant
/// for local dev clients. `build_forwarded` in the tunnel proxy stamps
/// `X-Team-Machine-Tunnel` on everything it forwards and strips any client-supplied
/// copy first, so a public caller cannot clear the mark, and a local caller that
/// sets it can only downgrade itself.
pub(super) fn request_is_tunneled(req: &axum::http::Request<axum::body::Body>) -> bool {
    req.headers().contains_key("x-team-machine-tunnel")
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

/// `GET /api/endpoints` — carries no credential and mints none. It is
/// authenticated like every other API route, so only a client that already holds
/// this daemon's bearer (or reaches it through the PIN proxy / cloud sidecar,
/// both of which authenticate first) can read it.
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

/// Resolve this machine's current routes once for both the local HTTP handler
/// and the federation machine-action reply. Keeping the probe path shared is
/// what guarantees the coordinator never learns a route `/api/endpoints` would
/// have rejected as dead.
async fn resolve_machine_endpoints(state: &AppState) -> Result<federation::MachineEndpointsV1> {
    let port = state.self_port.load(std::sync::atomic::Ordering::SeqCst);
    if port == 0 {
        bail!("daemon port is not published yet");
    }
    let machine_id = state.machine_id.to_string();
    let name = state.machine.label().to_string();
    // getifaddrs, a config read, and the reachability probes all block, and this
    // runs on every phone foreground, so keep them off the async worker.
    let (urls, tunnel_url) = tokio::task::spawn_blocking(move || {
        // Advertise only what ANSWERS. A machine that hands a phone an endpoint
        // it cannot serve is how one dead carrier turns into "nothing works":
        // the phone spends its whole happy-eyeballs budget on a candidate that
        // was never going to answer, and the user is left re-pairing to escape a
        // route the machine itself could have known was gone. Each candidate is
        // one of this host's own addresses, so a probe resolves in microseconds
        // when it works and refuses immediately when it does not. a firewall in
        // stealth mode drops instead of refusing, so a loopback-bound daemon
        // waits out every probe; run them together so that costs one timeout.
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

/// The coordinator's background endpoint pull, answered from the same
/// last-good routes as `/api/fleet/endpoints` for one TTL. Each fresh probe
/// opens sockets and makes an outbound HTTPS request to the tunnel, which a
/// saturated host cannot finish inside the pull's deadline; a failed probe
/// still errors here so the coordinator keeps its own last-good entry.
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

/// Probe this machine's own routes at most once per `FLEET_ENDPOINT_TTL`.
///
/// The probe opens a socket per local candidate address AND makes an outbound
/// HTTPS request to the tunnel. Three callers reach it: `reconcile_fanouts`
/// every two seconds, `/api/fleet/endpoints` on every phone foreground, and the
/// coordinator's own catalog build. Ungated, a machine with no pushed catalog
/// (a participant before its first push, or one that is federated to nothing)
/// probes its own tunnel every two seconds forever. The coordinator's PEER
/// answers were already TTL-gated; this puts the local half on the same clock,
/// so one mechanism now bounds both.
///
/// A failed probe keeps the last good entry with its original `refreshed_at`,
/// matching `PeerEndpointCache`: a stale route that might work beats no route,
/// and the timestamp lets the phone rank it last.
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
                // `/api/fleet/endpoints` must remain usable before the listener
                // is published and after a probe failure. Empty routes are
                // honest; inventing an unverified route is not.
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
    // The cached entry predates any role change or relabel, and both are read
    // from live state rather than from the probe.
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
        // A participant never turns a missing/upstream-disconnected cache into
        // an HTTP failure. Until the first v3 push, it truthfully serves only
        // itself, which is the pre-catalog behavior.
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
            // Preserve `machine` byte-for-byte, especially its older
            // `refreshed_at`. The phone can rank the stale candidate last, but
            // it still has a chance to recover through it.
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

/// Return the machine's pairing profile (direct routes, tunnel, trust anchor,
/// and the cloud group when cloud pairing can emit one) to a phone that proved
/// physical possession and direct reachability. This endpoint is
/// deliberately stricter than ordinary daemon auth: loopback trust, tunnel PIN
/// injection, query credentials, and sidecar credentials cannot read it.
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

/// Read the machine record from DISK, not from `state.machine`.
///
/// `state.machine` is a clone taken when the daemon started. That is correct for
/// `id()` and `current_label()`, which is what nearly every reader wants, and it
/// is WRONG for the X25519 encryption keypair: enrollment creates that key from a
/// separate `tm app connect` process and never updates the running daemon's copy. A
/// machine that enrolled after its daemon started would otherwise refuse every
/// request needing that key until someone restarted it, and it would refuse
/// confidently, as "not enrolled" rather than as an error.
///
/// So this is deliberately narrow: reach for it when you need a field that can be
/// created or changed after startup, and keep using `state.machine` for identity.
/// Callers that need it are few, but two of them hand-rolling the same reload is
/// how the third one gets it wrong.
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

/// `POST /api/cloud/connect-profile` — hand an ALREADY-APPROVED device its
/// current cloud credentials, so rotating anything on our side never costs the
/// owner a QR scan.
///
/// This is deliberately narrower than the scan-time `GET /api/connect-profile`
/// above, and the difference is the whole security argument. That endpoint
/// authenticates on the daemon bearer alone, which it must, because at scan time
/// the device is not trusted yet. Reusing it for refresh would mean a device the
/// owner had REVOKED could keep pulling fresh credentials for as long as it held
/// the bearer, which would make revocation unenforceable on this path.
///
/// So a refresh additionally requires proof of possession of an X25519 private
/// key whose public half is approved in this machine's trusted-device registry
/// AT THE MOMENT OF THE REQUEST. That check mints no trust of its own: it only
/// re-delivers material to a principal the owner already approved, and it is the
/// same registry `tm app relay device revoke` empties. Revocation therefore closes
/// this path first, before any material is produced.
///
/// The pinned machine key in the response is unchanged by construction
/// (`begin_encryption_enrollment` never rotates an existing key), and the phone
/// refuses a profile whose pin differs from the one its QR anchored.
pub(super) async fn connect_profile_refresh_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<ConnectProfileRefreshBody>,
) -> Result<axum::Json<ConnectProfileV3>, ApiError> {
    // Same two gates as the scan-time profile: the daemon bearer, and a direct
    // route. A tunnelled request can neither read nor refresh pairing state.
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
    // One generic 401 for every rejection. A revoked device, a device that was
    // never approved, a stale timestamp, and a forged proof must be
    // indistinguishable from outside, exactly as the pairing path already
    // collapses its authorization failures.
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

/// how long a participant waits on the coordinator for fleet loop rows or a
/// lease transition; the runner retries on its next tick.
const FLEET_LOOP_FORWARD_TIMEOUT: Duration = Duration::from_secs(10);

/// the machine a fleet loop request speaks for. the coordinator accepts a
/// paired machine's forwarded request; every daemon accepts its own writer
/// runtime over loopback with the sidecar credential.
fn fleet_loop_caller(
    state: &AppState,
    actor: &crate::authorization::Actor,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Result<FleetLoopCaller, ApiError> {
    if headers.contains_key(federation::MACHINE_ID_HEADER) {
        // the middleware verified this paired-machine credential.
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

/// the coordinator's view for a claim: a machine is reachable when it is this
/// daemon or an online peer, and a recovery session is live while its record
/// shows no exit.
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

/// fleet loop rows, held by the federation coordinator while the fleet cloud
/// is off (`fleet_loop_leases`). a participant answers its writer runtime from
/// the coordinator.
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

/// one fleet loop lease transition. the answer mirrors a cloud mutation
/// result, so the runner treats a refused transition the same way whichever
/// store holds the lease.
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
                // same rule as `/api/endpoints`: never advertise a carrier that
                // is not answering. `direct_proxy_port` only proves the tunnel
                // SUPERVISOR is alive, and a supervisor from an older binary
                // left this port bound to loopback — so the tailnet origin built
                // from it refused every connection while still being handed out.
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

/// Carries the outbox's head sequence beside a batch, so the writer can tell
/// backlog recovery from an idle steady state.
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
    // The pending depth rides as a header rather than inside the batch: the
    // batch envelope is forwarded verbatim to the edge and validated there, so
    // a field added for the local drain loop's benefit would become part of the
    // wire contract with the cloud for no reason.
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

/// Move the outbox cursor back to what the edge reports it durably holds.
///
/// Separate from the acknowledgement route because the preconditions are the
/// opposite ones: an acknowledgement refuses to move backwards, and this refuses
/// to move forwards or past the point where the records it would re-send have
/// been compacted away.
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

/// The sidecar writer reports the sessions the edge just refused for
/// ownership. The daemon drops exactly those pending rows, logged, so the
/// next drain makes progress instead of serving the same refused batch
/// forever.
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
    // parsed here rather than via the `Json` extractor so a malformed or
    // extra-field body is the contract's `400`, not axum's `422`.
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
    // a syntactically impossible id simply does not exist; answering `400` here
    // would hand a prober an oracle that distinguishes it from an unknown one.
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

/// The pairing endpoints do their own credential check on top of the global
/// middleware, because that middleware deliberately accepts things this flow
/// must not: a tokenless loopback request, a query-string token, the site-proxy
/// cookie, and the Zero subprotocol. Registering a device key is the root of
/// machine trust, so it requires the literal configured bearer and nothing else.
fn require_direct_pairing_credential(
    expected: Option<&str>,
    headers: &HeaderMap,
) -> Result<(), crate::cloud_devices::DeviceError> {
    // the public Cloudflare tunnel is a reachability path, not a pairing
    // authority. Checked before any registry access so a tunneled request can
    // neither change nor observe pairing state.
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
        // one generic body for every authorization failure: tunnel marker,
        // missing bearer, wrong bearer, or an unexpected phone identity.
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
    // approved devices only — `list` never returns a pending key, so a request
    // the owner has not confirmed can never reach the capability authority.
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
    // a detached predecessor can still forward requests during the carrier refresh.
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
    // recognize the restricted bearer before public routes, paired-machine
    // authentication, or the tokenless-loopback bypass can admit it.
    let header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let trusted_local = peer_is_loopback(&req)
        && !request_is_tunneled(&req)
        && req
            .headers()
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .is_some_and(is_loopback_authority);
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
    // a webview reverse-proxying a site can carry the token only on its
    // initial navigation. the path-scoped cookie authenticates subresources.
    let cookie_token = token_from_cookie(req.headers());
    // zero and orez wake websockets carry auth in their only available channel.
    let sync_token = token_from_sync_subprotocol(req.headers());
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

    // these routes intentionally do not resolve a configured principal. public
    // probes and assets have no product authority; self-authenticated handlers
    // verify their narrower pairing or federation credential themselves.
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

    // a participant calls the coordinator's ordinary REST surface with the
    // same signed, pinned machine identity used by federation. `request_actor`
    // verifies the signature and current bearer before the coordinator's UI
    // bearer is skipped, so that bearer is neither needed nor shared
    // with peer machines.
    if paired_machine_request && route_rule.is_some() {
        let actor = request_actor(&state, req.headers()).await?;
        req.extensions_mut().insert(actor);
        let mut response = run_logged(req, next, method, path, client, started).await;
        // Advertise this machine's LAN addresses to the paired caller so a
        // participant on the same network can route direct instead of
        // through the tailnet. Old participants ignore the header.
        if let Some(lan) = federation::lan_header_value()
            && let Ok(value) = lan.parse()
        {
            response
                .headers_mut()
                .insert(federation::COORDINATOR_LAN_HEADER, value);
        }
        return Ok(response);
    }

    // validate the transport before consulting configured principals. This
    // keeps missing or rejected configuration from changing an unauthenticated
    // request's response and avoids parsing product authority for a caller that
    // has not passed the daemon boundary.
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
        // a browser can rebind its own hostname to loopback. local CLI trust
        // requires a loopback Host too, even when no bearer is configured.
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
            // an approved device proving possession of its key over this daemon's
            // authenticated client route inherits daemon-client's configured grants
            // while carrying HumanDevice identity so finished-session resume works
            // without a per-phone principal YAML file on every machine.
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

// the historical content-reader header is the opaque, capability-bound
// authority carrier. a separate proof domain keeps content reads GET-only;
// old owners reject these machine routes instead of using writer authority.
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
        | crate::cloud_launch_authority::LaunchOperation::Respawn => {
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
        // both the attested scopes and the owner's current principal grants
        // must allow the operation. refreshing must never expand the proof.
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
        // a person's command on a participant reaches the coordinator directly
        // under its machine credentials; the origin is signed with that same
        // machine key, so verify it against the key recorded at pairing.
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
                    // the caller only learns "invalid actor bearer"; the log
                    // keeps the reason (unknown session, revoked, or a config
                    // that cannot load mid-apply) so a 401 can be explained.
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
    // the daemon bearer and tokenless development access authenticate a daemon
    // client, not a person. every process under the unix uid can read the
    // bearer; tokenless mode additionally trusts other local users.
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

/// Resolve a principal without blocking the async runtime.
///
/// Building an actor resolves the configuration, which stats the configuration
/// tree and re-reads it whenever anything moved. This runs on every request, so
/// it belongs on the blocking pool alongside the session-actor branch above.
pub(super) async fn configured_principal_actor_off_thread(
    kind: crate::config_engine::PrincipalKind,
    subject: String,
    now_ms: u64,
) -> Result<crate::authorization::Actor, ApiError> {
    tokio::task::spawn_blocking(move || configured_principal_actor(kind, &subject, now_ms))
        .await
        .map_err(|error| ApiError::internal(format!("principal resolution join: {error}")))?
}

/// `refresh_long_lived_principal` off the async runtime, per inbound frame,
/// which on a terminal socket is per keystroke.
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
            // a session forwarded from another machine has no record here to
            // re-check; its own machine owns revocation, so the claim holds
            // only until it expires.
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

/// a bearer is refused only when verification says so. a configuration that
/// cannot load right now says nothing about the bearer, so that failure is a
/// retryable 503 and the caller's command keeps its place.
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

/// A caller that times out or disconnects drops the handler future mid-flight,
/// so the completion log above never runs. On a starved host that is exactly
/// when requests stall, and a spawn post that never finished must still leave
/// a line saying it arrived and how long it waited.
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

/// Longest caller-supplied header value a stop trace keeps.
const STOP_TRACE_CLAIM_MAX: usize = 96;

/// Printable ASCII only, bounded: a header value is the caller's text and
/// must not forge or split a log line.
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

/// Leave one INFO line for every stop request, before it is routed, so a fast
/// successful stop (which `log_http_request` keeps at DEBUG) still names who
/// asked. `daemon-client@<machine>` is minted for every caller holding the
/// daemon bearer or reaching loopback, so the actor alone cannot tell the app,
/// a terminal and a script apart; the transport facts here narrow it. The
/// client, user agent, origin and cloud device are the caller's own claims,
/// never authority. Credentials, cookies and the query string are not read.
/// Nothing here proves a person's presence or absence.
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

/// A request slower than this is worth an INFO line even when it succeeded.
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
    // This daemon runs for weeks with UI clients polling a handful of endpoints
    // every few seconds, so INFO-logging every successful request wrote hundreds
    // of MB to daemon.out.log (launchd appends forever, nothing rotates it).
    // Routine fast successes ride DEBUG — `diagnostics.log_filter: debug` brings them back
    // when you actually want a request log. Anything failing or slow stays at
    // INFO, where it is visible without setup and is the part worth keeping.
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

/// The bearer carried by the site-proxy auth cookie (`ab_proxy`), if present.
/// Set by [`site_proxy_handler`] so a proxied page's subresource requests stay
/// authenticated without a query token.
pub(super) fn token_from_cookie(headers: &HeaderMap) -> Option<String> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookie.split(';') {
        if let Some(value) = part.trim().strip_prefix("ab_proxy=") {
            return Some(value.to_string());
        }
    }
    None
}

/// zero and orez encode WebSocket auth into the `Sec-WebSocket-Protocol`
/// header rather than the URL or an Authorization header (the JS WebSocket API
/// forbids the latter).
///
/// zero uses `urlencoded(base64(JSON({initConnectionMessage, authToken})))`.
/// orez wake uses `orez-auth.<base64url(authToken)>`. the header itself is a
/// comma-separated list, so accept the first element that decodes cleanly.
pub(super) fn token_from_sync_subprotocol(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("sec-websocket-protocol")?.to_str().ok()?;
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

    // native clients and webviews also use LAN and tailnet hosts. same-origin
    // requests are allowed here; auth_middleware separately requires a bearer
    // for a non-loopback Host so DNS rebinding cannot inherit local CLI trust.
    if origin_authority.eq_ignore_ascii_case(host) {
        return Ok(());
    }
    // first-party loopback dev servers (4280 gui web, 5173 sootsim) connect
    // cross-origin to a loopback daemon — allow that only while the daemon is
    // itself reached on loopback, so a public Host can't pair with a forged
    // loopback-dev Origin.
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
    // first-party browser dev servers connect cross-origin to the daemon on 7777:
    //   4280 — the gui web dev server (One v3)
    //   5173 — the sootsim engine, which serves the same app tree in its preview sim
    // both are loopback-only, so a remote page can never forge these origins.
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

// --- handlers --------------------------------------------------------------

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

    /// The message a person should read.
    ///
    /// A fleet error travels inside an encoded envelope so the HTTP layer can
    /// answer structured JSON. Any path that surfaces the message as TEXT has
    /// to decode it first: the mobile composer showed a failed send as
    /// `failed (team-machine-fleet-error:{"version":1,"error...` because it was
    /// handed this field raw.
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
        // the launch is still working past the HTTP budget: hand the client
        // the pending id in a structured envelope so it polls the session
        // instead of failing and double-spawning.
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

// --- helpers ---------------------------------------------------------------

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
            // the sidecar list is a different credential on the same path; it must
            // keep its ordinary middleware pass.
            assert_eq!(
                resolve(&Method::GET, "/api/cloud/trusted-devices")
                    .expect("trusted device registry route")
                    .credential,
                RouteCredential::Principal
            );
            // and the exemption must not spill onto neighbouring routes.
            assert!(resolve(&Method::POST, "/api/cloud/rows").is_none());
            assert!(resolve(&Method::POST, "/api/cloud/trusted-devices/requests/abc").is_none());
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

            // the global middleware lets a tokenless loopback request through; this
            // endpoint must not, because it is the root of machine trust.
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
            // an unconfigured daemon has cloud pairing off entirely.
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
        // a prober must not learn *why* it was refused — tunnel, no bearer, a
        // wrong bearer, and an unconfigured daemon all render byte-identically.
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

    /// a good bearer whose authority cannot load yet (config mid-edit) was
    /// answered 401 "invalid actor bearer", ending waited peer commands that
    /// were still running. only a real credential failure may stay a 401.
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
