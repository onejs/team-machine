use super::*;

// --- POST /pair/<token> ----------------------------------------------------

/// `POST /pair/<token>` — coordinator-side one-shot pairing. The joining
/// machine sends its Ed25519 identity plus an X25519 public key bound to the
/// signed invite transcript; on success it gets bearer and public pending
/// enrollment metadata (remote.md §7).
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

    // Consume the one-shot token (≤10 min / first use).
    let Some(pair_token) = state.pair_tokens.consume(&token).await else {
        return Err(ApiError::unauthorized(
            "pairing token is invalid, already used, or expired",
        ));
    };
    let peer_record_guard = lock_peer_record(&state, &body.machine_id).await;
    // Mint this peer's bearer. The coordinator stores only its sha256 hash
    // + the peer's pubkey — never the bearer plaintext (remote.md §7 step 4).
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

    // The trust fingerprint is sha256 of the coordinator's ed25519 pubkey
    // — the participant pins it (R6 verifies a signed hello against it).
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

// --- POST /api/network/invite (coordinator) --------------------------------

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NetworkInviteBody {
    pub(super) label: String,
    /// TTL in seconds; defaults to 600 (10 min, remote.md §7).
    #[serde(default = "default_invite_ttl_secs")]
    ttl_secs: u64,
}
fn default_invite_ttl_secs() -> u64 {
    600
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NetworkInviteResp {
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
    if label.is_empty() {
        return Err(ApiError::bad_request("label must not be empty"));
    }
    let token = state
        .pair_tokens
        .mint(label, Duration::from_secs(body.ttl_secs))
        .await;
    let network_id = coordinator_network_id(&state).await?;
    Ok(axum::Json(NetworkInviteResp {
        token: token.token,
        expires_at_ms: token.expires_at_ms,
        network_id,
    }))
}

// --- POST /api/network/kick (coordinator) ----------------------------------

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
    // A revoked peer's shares leave with it; `PeerRecord::revoke` below drops
    // the retained snapshot from disk.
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

// --- POST /api/network/rename (coordinator) ---------------------------------

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NetworkRenameBody {
    pub(super) machine_id: String,
    pub(super) label: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NetworkRenameResp {
    pub(super) renamed: bool,
    pub(super) was_connected: bool,
}

/// `POST /api/network/rename` — relabel a paired peer. Peer labels are
/// coordinator-authoritative (a peer can't rename itself behind the operator),
/// so this updates durable config, the peer-record snapshot, and live fanout;
/// the Zero `machine` table follows on the next reconcile tick.
#[utoipa::path(post, path = "/api/network/rename", tag = "federation",
    request_body = NetworkRenameBody,
    responses((status = 200, body = NetworkRenameResp), (status = 404, description = "no such peer")))]
pub(super) async fn network_rename_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<NetworkRenameBody>,
) -> Result<axum::Json<NetworkRenameResp>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::NetworkAdmin,
        &crate::authorization::Resource::Network,
    )?;
    let machine_id = body.machine_id.trim().to_string();
    let label = body.label.trim().to_string();
    if label.is_empty() {
        return Err(ApiError::bad_request("label must not be empty"));
    }
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    let _peer_record_guard = lock_peer_record(&state, &machine_id).await;
    // Config first: peer records are transport snapshots, while operator naming
    // survives replacement records and re-pairing in config.
    let mid = machine_id.clone();
    let new_label = label.clone();
    let renamed = tokio::task::spawn_blocking(move || -> Result<bool> {
        let Some(mut record) = PeerRecord::load(&mid)? else {
            return Ok(false);
        };
        crate::config_engine::update_network(|network| {
            network.peer_labels.insert(mid.clone(), new_label.clone());
            Ok(())
        })?;
        record.label = new_label;
        record.persist()?;
        Ok(true)
    })
    .await
    .map_err(|e| ApiError::internal(format!("join: {e}")))?
    .map_err(ApiError::from)?;
    if !renamed {
        return Err(ApiError::not_found(format!(
            "no peer record for {machine_id}"
        )));
    }
    let was_connected = {
        let peers = state.peers.read().await;
        match peers.get(&machine_id) {
            Some(peer) => {
                peer.set_label(label);
                true
            }
            None => false,
        }
    };
    Ok(axum::Json(NetworkRenameResp {
        renamed,
        was_connected,
    }))
}
