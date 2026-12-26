use super::*;

/// `POST /pair/<token>` — coordinator-side one-shot pairing. The joining
/// machine sends its Ed25519 identity plus an X25519 public key bound to the
/// signed invite transcript; on success it gets bearer and public pending
/// enrollment metadata.
#[utoipa::path(post, path = "/pair/{token}", tag = "federation",
    params(("token" = String, Path, description = "one-shot pairing token")), request_body = crate::federation::PairRequestBody,
    responses((status = 200, body = crate::federation::PairResponseBody)))]
pub(super) async fn pair_handler(
    State(state): State<AppState>,
    Path(token): Path<String>,
    axum::Json(body): axum::Json<PairRequestBody>,
) -> Result<axum::Json<PairResponseBody>, ApiError> {
    if body.machine_id.trim().is_empty() || body.pubkey.trim().is_empty() {
        return Err(ApiError::bad_request("machine_id and pubkey are required"));
    }
    paths::validate_machine_id(&body.machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    // the fleet never reactivates a revoked key, so a kicked machine pairing
    // under it would join and read as stale everywhere. refuse before the
    // invite is spent so the same url works with a fresh key.
    let machine_id = body.machine_id.clone();
    let public_key = body.encryption_enrollment.public_key.clone();
    let revoked = tokio::task::spawn_blocking(move || {
        crate::cloud_fleet::machine_key_revoked(&machine_id, &public_key)
    })
    .await
    .map_err(|error| ApiError::internal(format!("join: {error}")))?
    .map_err(ApiError::from)?;
    if revoked {
        return Err(ApiError::forbidden(format!(
            "{} was removed from the fleet and its encryption key stays revoked; \
             rejoin with `tm machine network join --new-key <url>`, then re-enroll its cloud writer",
            body.machine_id
        )));
    }

    let Some(pair_token) = state.pair_tokens.consume(&token).await else {
        return Err(ApiError::unauthorized(
            "pairing token is invalid, already used, or expired",
        ));
    };
    let peer_record_guard = lock_peer_record(&state, &body.machine_id).await;
    // mint this peer's bearer. the coordinator stores only its sha256 hash and the peer's pubkey, never
    // the plaintext.
    let machine_token = federation::random_hex(32);
    let token_hash = federation::sha256_hex(machine_token.as_bytes());
    let network_id = coordinator_network_id(&state).await?;
    body.encryption_enrollment
        .verify(&network_id, &body.machine_id, &token, &body.pubkey)
        .map_err(|error| {
            ApiError::bad_request(format!("invalid encryption enrollment: {error:#}"))
        })?;
    let machine_id = body.machine_id.clone();
    let invited_label = pair_token.label.clone();
    let joiner_label = body.label.trim().to_string();
    let label = tokio::task::spawn_blocking(move || {
        let configured_peer = crate::config_engine::runtime_global_engine()?
            .network
            .peer_labels
            .get(&machine_id)
            .cloned();
        let label = configured_peer
            .or_else(|| (!invited_label.is_empty()).then_some(invited_label))
            .unwrap_or(joiner_label);
        if label.is_empty() {
            bail!("pairing has no configured peer label");
        }
        crate::config_engine::update_network(|network| {
            network.peer_labels.insert(machine_id, label.clone());
            Ok(())
        })?;
        Ok(label)
    })
    .await
    .map_err(|error| ApiError::internal(format!("join: {error}")))?
    .map_err(ApiError::from)?;
    crate::session_id::claim_machine_prefix(
        state.machine.id(),
        state.machine.session_prefix(),
        true,
    )
    .map_err(|error| ApiError::internal(format!("claim coordinator session prefix: {error:#}")))?;
    let requested_prefix = if body.session_prefix.is_empty() {
        crate::session_id::mnemonic_prefix(&label)
    } else {
        body.session_prefix.clone()
    };
    let session_prefix = crate::session_id::claim_machine_prefix(
        &body.machine_id,
        &requested_prefix,
        body.session_prefix_locked,
    )
    .map_err(|error| ApiError::bad_request(format!("assign session prefix: {error:#}")))?;
    let enrollment = body
        .encryption_enrollment
        .into_pending_record(format!("enr-{}", federation::random_hex(16)));

    let peer = PeerRecord {
        machine_id: body.machine_id.clone(),
        label: label.clone(),
        session_prefix: session_prefix.clone(),
        pubkey: body.pubkey.clone(),
        token_hash,
        token_issued_at_ms: events::now_ms(),
        previous_token_hash: None,
        paired_at_ms: events::now_ms(),
        encryption_enrollment: Some(Box::new(enrollment.clone())),
    };
    tokio::task::spawn_blocking(move || peer.persist())
        .await
        .map_err(|e| ApiError::internal(format!("join: {e}")))?
        .map_err(ApiError::from)?;
    // Re-pairing replaces the durable identity. Remove any connection that
    // authenticated against the prior record before releasing the same-peer
    // mutation lock, so it cannot receive a bearer minted for the replacement.
    let replaced = state.peers.write().await.remove(&body.machine_id);
    if replaced.is_some() {
        state
            .share_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    drop(peer_record_guard);
    pair_token.joined.send_replace(Some(label.clone()));

    // the participant pins the sha256 of the coordinator's ed25519 pubkey as its trust fingerprint.
    let trust_fingerprint = federation::sha256_hex(state.machine.keypair.public.as_bytes());

    tracing::info!("paired peer {} ({})", body.machine_id, label);
    if let Some(peer) = replaced {
        let _ = peer
            .outbound
            .send(FedServerMsg::Kick {
                reason: "machine identity was re-paired".into(),
            })
            .await;
    }
    Ok(axum::Json(PairResponseBody {
        network_id,
        machine_token,
        trust_fingerprint,
        session_prefix,
        encryption_enrollment: enrollment,
    }))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NetworkInviteBody {
    pub(super) label: String,
    /// TTL in seconds; defaults to 600 (10 min).
    #[serde(default = "default_invite_ttl_secs")]
    ttl_secs: u64,
}
fn default_invite_ttl_secs() -> u64 {
    600
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NetworkInviteResp {
    pub(super) link: Option<String>,
    pub(super) token: String,
    pub(super) expires_at_ms: u64,
    pub(super) network_id: String,
}

/// `POST /api/network/invite` — mint a one-shot pairing token. The CLI
/// `tm machine network invite` calls this against the running coordinator
/// (the `PairTokenStore` lives in-process).
#[utoipa::path(post, path = "/api/network/invite", tag = "federation",
    request_body = NetworkInviteBody,
    responses((status = 200, body = NetworkInviteResp)))]
pub(super) async fn network_invite_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<NetworkInviteBody>,
) -> Result<axum::Json<NetworkInviteResp>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::NetworkAdmin,
        &crate::authorization::Resource::Network,
    )?;
    let label = body.label.trim().to_string();
    let token = state
        .pair_tokens
        .mint(label, Duration::from_secs(body.ttl_secs))
        .await;
    let network_id = coordinator_network_id(&state).await?;
    let link = tokio::task::spawn_blocking(move || {
        let bound: std::net::SocketAddr = ServeInfo::load().ok()?.addr.parse().ok()?;
        if bound.ip().is_loopback() && !state.isolated {
            return None;
        }
        crate::commands::network::invite_address(None, bound).ok()
    })
    .await
    .ok()
    .flatten()
    .map(|base| format!("{base}/pair/{}?network_id={network_id}", token.token));
    Ok(axum::Json(NetworkInviteResp {
        link,
        token: token.token,
        expires_at_ms: token.expires_at_ms,
        network_id,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InvitationStatus {
    token: String,
    cancel: bool,
}

pub(super) async fn invitation_status_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(request): axum::Json<InvitationStatus>,
) -> Result<axum::Json<Json>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::NetworkAdmin,
        &crate::authorization::Resource::Network,
    )?;
    let expired = axum::Json(serde_json::json!({ "label": null }));
    let Some(token) = state
        .pair_tokens
        .invitation(&request.token, request.cancel)
        .await
    else {
        return Ok(expired);
    };
    if request.cancel {
        return Ok(expired);
    }
    let mut joined = token.joined.subscribe();
    let lifetime = Duration::from_millis(token.expires_at_ms.saturating_sub(session::now_ms()));
    drop(token);
    let label = time::timeout(lifetime, joined.wait_for(Option::is_some))
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|label| label.clone());
    state.pair_tokens.invitation(&request.token, true).await;
    Ok(axum::Json(serde_json::json!({"label":label})))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NetworkKickBody {
    pub(super) machine_id: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NetworkKickResp {
    pub(super) revoked: bool,
    pub(super) was_connected: bool,
}

/// `POST /api/network/kick` — revoke a peer: drop its `peers/` record +
/// cursor, and send a `kick` frame if it is currently connected.
#[utoipa::path(post, path = "/api/network/kick", tag = "federation",
    request_body = NetworkKickBody,
    responses((status = 200, body = NetworkKickResp)))]
pub(super) async fn network_kick_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<NetworkKickBody>,
) -> Result<axum::Json<NetworkKickResp>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::NetworkAdmin,
        &crate::authorization::Resource::Network,
    )?;
    let machine_id = body.machine_id.trim().to_string();
    if machine_id.is_empty() {
        return Err(ApiError::bad_request("machine_id must not be empty"));
    }
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    let peer_record_guard = lock_peer_record(&state, &machine_id).await;
    // Remove the live route before revoking the source of truth. Rotation and
    // reconnect registration take the same per-peer lock, so neither can race
    // a stale record back onto disk.
    let connected = state.peers.write().await.remove(&machine_id);
    let was_connected = connected.is_some();
    state.retained_peer_shares.write().await.remove(&machine_id);
    state
        .share_generation
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mid = machine_id.clone();
    let revoked = tokio::task::spawn_blocking(move || PeerRecord::revoke(&mid))
        .await
        .map_err(|e| ApiError::internal(format!("join: {e}")))?
        .map_err(ApiError::from)?;
    drop(peer_record_guard);
    if let Some(peer) = connected {
        let _ = peer
            .outbound
            .send(FedServerMsg::Kick {
                reason: "revoked by coordinator".into(),
            })
            .await;
    }
    issue_and_broadcast_fleet_membership(&state).await;
    Ok(axum::Json(NetworkKickResp {
        revoked,
        was_connected,
    }))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NetworkRenameBody {
    pub(super) machine_id: String,
    pub(super) label: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NetworkRenameResp {
    pub(super) renamed: bool,
}

/// `POST /api/network/rename` — change the name the app shows for a machine. The daemon the app reads
/// the machine from keeps the name: itself, the coordinator for its peers, or the machine over the cloud.
#[utoipa::path(post, path = "/api/network/rename", tag = "federation",
    request_body = NetworkRenameBody,
    responses((status = 200, body = NetworkRenameResp)))]
pub(super) async fn network_rename_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<NetworkRenameBody>,
) -> Result<axum::Json<Json>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::NetworkAdmin,
        &crate::authorization::Resource::Network,
    )?;
    let id = body.machine_id;
    paths::validate_machine_id(&id).map_err(|_| ApiError::bad_request("Unknown machine."))?;
    let name = body.label.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name must not be empty"));
    }
    if state.participant {
        let change = serde_json::json!({"machine_id":&id,"label":&name});
        let renamed = ask_leader("/api/network/rename", change, Duration::from_secs(30)).await?;
        if id != state.machine_id.as_ref() {
            return Ok(axum::Json(renamed));
        }
    }
    let mid = id.clone();
    let label = if id == state.machine_id.as_ref() {
        Some(state.machine.current_label())
    } else {
        tokio::task::spawn_blocking(move || PeerRecord::load(&mid))
            .await
            .map_err(|_| ApiError::internal("Could not rename this machine."))?
            .map_err(ApiError::from)?
            .map(|peer| peer.label)
    };
    let Some(label) = label else {
        let result = cloud_command(
            &state,
            id.clone(),
            None,
            crate::fleet::CommandKind::MachineRename,
            serde_json::json!({"machine_id":id,"label":name}),
            None,
        )
        .await
        .map_err(fleet_error_to_api)?;
        return Ok(axum::Json(result));
    };
    tokio::task::spawn_blocking(move || {
        crate::config_engine::update_network(|network| {
            if name == label {
                network.shown_names.remove(&id);
            } else {
                network.shown_names.insert(id, name);
            }
            Ok(())
        })
    })
    .await
    .map_err(|_| ApiError::internal("Could not rename this machine."))?
    .map_err(ApiError::from)?;
    *state.reference_projection_next_reconcile.lock().await = Instant::now();
    Ok(axum::Json(serde_json::json!({"renamed":true})))
}

/// a joined machine passes a change to the one that leads it, which apps read the fleet from.
async fn ask_leader(path: &'static str, body: Json, timeout: Duration) -> Result<Json, ApiError> {
    tokio::task::spawn_blocking(move || {
        crate::commands::federated::DaemonClient::load_coordinator()?
            .post_json_with_timeout(path, &body, timeout)
    })
    .await
    .map_err(|error| ApiError::internal(format!("ask the leading machine: {error}")))?
    .map_err(|error| ApiError {
        status: crate::commands::federated::daemon_rejection_status(&error)
            .and_then(|status| StatusCode::from_u16(status).ok())
            .unwrap_or(StatusCode::BAD_GATEWAY),
        message: crate::commands::federated::daemon_rejection_detail(&error)
            .unwrap_or_else(|| format!("{error:#}")),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NetworkJoin {
    link: String,
}

pub(super) async fn network_join_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<NetworkJoin>,
) -> Result<axum::Json<Json>, ApiError> {
    super::auth::require_remote_access(&state, &actor, crate::authorization::Action::MachineAdmin)?;
    let link = reqwest::Url::parse(body.link.trim())
        .map_err(|_| ApiError::bad_request("Invalid invitation."))?;
    if !matches!(link.scheme(), "http" | "https")
        || link.host_str().is_none()
        || !link.username().is_empty()
        || link.password().is_some()
        || !link.path().starts_with("/pair/")
        || link.fragment().is_some()
    {
        return Err(ApiError::bad_request("Invalid invitation."));
    }
    let net = tokio::task::spawn_blocking(move || {
        let _lock =
            crate::session_id::FileLock::acquire(&crate::paths::home_dir()?.join("join.lock"))?;
        crate::commands::network::join_network(link.as_str(), false)
    })
    .await
    .map_err(|_| ApiError::internal("Could not join the network."))?
    .map_err(|_| {
        ApiError::bad_request("Check the invitation and connection to the other machine.")
    })?;
    if state.isolated {
        tokio::spawn(participant_client_loop(
            state.clone(),
            net,
            state.machine.clone(),
        ));
    } else {
        spawn_delayed_daemon_restart(None)
            .map_err(|_| ApiError::internal("Joined. Restart Team Machine to connect."))?;
    }
    Ok(axum::Json(serde_json::json!({"joined":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NetworkUpdate {
    machine_id: String,
}

pub(super) async fn network_update_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<NetworkUpdate>,
) -> Result<axum::Json<Json>, ApiError> {
    let id = body.machine_id;
    paths::validate_machine_id(&id).map_err(|_| ApiError::bad_request("Unknown machine."))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(&id),
    )?;
    if id == state.machine_id.as_ref() {
        tokio::task::spawn_blocking(move || install_release(state.isolated))
            .await
            .map_err(|_| ApiError::internal("Could not update this machine."))?
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        return Ok(axum::Json(serde_json::json!({"updating":true})));
    }
    if state.participant {
        let target = serde_json::json!({"machine_id":&id});
        return ask_leader("/api/network/update", target, Duration::from_secs(605))
            .await
            .map(axum::Json);
    }
    if state.peers.read().await.contains_key(&id) {
        return route_remote_machine_request(
            &state,
            &actor,
            &id,
            federation::MachineAction::InstallRelease,
        )
        .await
        .map(axum::Json)
        .map_err(ApiError::bad_request);
    }
    cloud_command(
        &state,
        id.clone(),
        None,
        crate::fleet::CommandKind::MachineUpdate,
        serde_json::json!({"machine_id":id}),
        None,
    )
    .await
    .map(axum::Json)
    .map_err(fleet_error_to_api)
}

pub(super) fn install_release(isolated: bool) -> Result<()> {
    anyhow::ensure!(
        option_env!("TM_RELEASE_TAG").is_some(),
        "This machine needs an installed release to update."
    );
    if isolated {
        // an isolated daemon can only replace its own disposable copy inside TM_HOME.
        let root = paths::home_dir()?.canonicalize()?;
        anyhow::ensure!(std::env::current_exe()?.canonicalize()?.parent() == Some(root.as_path()));
    } else {
        crate::commands::daemon::validate_restartable()?;
    }
    crate::commands::release_update::run(crate::commands::release_update::Channel::installed())
        .context("Could not install the latest release. Try again.")?;
    if !isolated {
        spawn_delayed_daemon_restart(None)?;
    }
    Ok(())
}
