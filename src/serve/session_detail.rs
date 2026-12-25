use super::*;

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct ChunksQuery {
    #[serde(default)]
    pub(super) since_seq: u64,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct ChunksResponse {
    pub(super) chunks: Vec<SummaryChunk>,
    /// raw event-log cursor reached by the returned condensed chunks.
    pub(super) next_seq: u64,
}

#[utoipa::path(get, path = "/api/sessions/{id}/chunks", tag = "sessions",
    params(("id" = String, Path, description = "session id"), ChunksQuery),
    responses((status = 200, body = ChunksResponse)))]
pub(super) async fn chunks_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<ChunksQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionSummaryRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        let resp: ContextResponse = read_remote_session(
            &state,
            &actor,
            &id,
            DataRequestKind::Context,
            crate::fleet::CapabilityFetchKind::SessionContext,
            serde_json::json!({
                "tail_lines": 0,
                "since_seq": q.since_seq,
                "chunk_limit": None::<usize>,
            }),
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return redact_json_response(&ChunksResponse {
            chunks: resp.chunks,
            next_seq: resp.next_seq,
        });
    }
    let body = tokio::task::spawn_blocking(move || -> Result<ChunksResponse, anyhow::Error> {
        let record = session::load_record(&id)?;
        let path = chunks::chunks_path(&record.scope, &record.id)?;
        let log = ChunkLog::open(path)?;
        let chunks = log.read_since_event_seq(q.since_seq)?;
        let next_seq = condensed_next_seq(&record, &chunks, q.since_seq)?;
        Ok(ChunksResponse { chunks, next_seq })
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    redact_json_response(&body)
}

#[utoipa::path(post, path = "/api/sessions/{id}/chunks", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    request_body = crate::chunks::SessionNotesWrite,
    responses((status = 200, body = crate::chunks::SessionNotesWritten)))]
pub(super) async fn chunks_write_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(write): axum::Json<crate::chunks::SessionNotesWrite>,
) -> Result<axum::Json<crate::chunks::SessionNotesWritten>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        return Err(ApiError::bad_request(
            "summary writes go to the daemon that owns the session",
        ));
    }
    let written = tokio::task::spawn_blocking(move || {
        let record = session::load_record(&id)?;
        crate::chunks::write_session_notes(&record, write)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    Ok(axum::Json(written))
}

/// compute any cursor (`condensed_next_seq`) from the full set before calling this.
fn keep_last_n<T>(mut items: Vec<T>, limit: Option<usize>) -> Vec<T> {
    if let Some(limit) = limit
        && items.len() > limit
    {
        items.drain(0..items.len() - limit);
    }
    items
}

fn condensed_next_seq(
    record: &SessionRecord,
    chunks: &[SummaryChunk],
    since_seq: u64,
) -> Result<u64, anyhow::Error> {
    let covered = chunks
        .iter()
        .map(|c| c.until_event_seq)
        .max()
        .unwrap_or(since_seq)
        .max(since_seq);
    if covered == 0
        && chunks
            .iter()
            .any(|c| c.since_event_seq == 0 && c.until_event_seq == 0)
    {
        return Ok(events::last_seq(&record.events_path)?.max(covered));
    }
    Ok(covered)
}

/// Query for the summary-segment expansion endpoint.
#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct SourceQuery {
    /// `transcript` or `activity`.
    pub(super) kind: String,
    /// For `transcript`: which summary chunk's slice to resolve against.
    #[serde(default)]
    pub(super) chunk: Option<u64>,
    #[serde(default)]
    pub(super) from: Option<u64>,
    #[serde(default)]
    pub(super) to: Option<u64>,
    #[serde(default)]
    from_seq: Option<u64>,
    #[serde(default)]
    to_seq: Option<u64>,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum SourceResponse {
    Transcript {
        chunk: u64,
        from_line: u64,
        to_line: u64,
        retained_start_offset: u64,
        history_truncated: bool,
        lines: Vec<String>,
    },
    Activity {
        from_seq: u64,
        to_seq: u64,
        events: Vec<Json>,
    },
}

/// Resolve a tapped summary segment back to its source — the rendered
/// transcript lines it was drawn from, or the `activity.*` events in a
/// seq range. Degrades gracefully: an out-of-range request clamps rather
/// than errors.
#[utoipa::path(get, path = "/api/sessions/{id}/source", tag = "sessions",
    params(("id" = String, Path, description = "session id"), SourceQuery),
    responses((status = 200, body = SourceResponse)))]
pub(super) async fn source_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<SourceQuery>,
) -> Result<axum::Json<SourceResponse>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        let body = fetch_remote_session(
            &state,
            &actor,
            &id,
            crate::fleet::CapabilityFetchKind::SessionSource,
            serde_json::json!({
                "kind": q.kind,
                "chunk": q.chunk,
                "from": q.from,
                "to": q.to,
                "from_seq": q.from_seq,
                "to_seq": q.to_seq,
            }),
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return Ok(axum::Json(redact_response(body)?));
    }
    let body = tokio::task::spawn_blocking(move || -> Result<SourceResponse, anyhow::Error> {
        let record = session::load_record(&id)?;
        match q.kind.as_str() {
            "transcript" => {
                let chunk_seq = q
                    .chunk
                    .context("transcript source requires a `chunk` query param")?;
                let log = ChunkLog::open(chunks::chunks_path(&record.scope, &record.id)?)?;
                let chunk = log
                    .read_all()?
                    .into_iter()
                    .find(|c| c.seq == chunk_seq)
                    .with_context(|| format!("no summary chunk #{chunk_seq}"))?;
                let range = crate::transcript::read_logical_range(
                    &record.pty_log_path,
                    chunk.since_pty_offset,
                    chunk.until_pty_offset,
                )?;
                let lines = chunks::clean_transcript(&range.bytes, record.harness);
                let total = lines.len() as u64;
                let from = q.from.unwrap_or(1).max(1);
                let to = q.to.unwrap_or(total).min(total);
                let slice = if total == 0 || from > total || to < from {
                    Vec::new()
                } else {
                    lines[(from as usize - 1)..(to as usize)].to_vec()
                };
                Ok(SourceResponse::Transcript {
                    chunk: chunk_seq,
                    from_line: from,
                    to_line: to,
                    retained_start_offset: range.retained_start,
                    history_truncated: range.truncated,
                    lines: slice,
                })
            }
            "activity" => {
                let from_seq = q.from_seq.unwrap_or(1);
                let to_seq = q.to_seq.unwrap_or(u64::MAX);
                let events = read_activity_rows(&record.events_path, from_seq, to_seq)?;
                Ok(SourceResponse::Activity {
                    from_seq,
                    to_seq,
                    events,
                })
            }
            other => {
                anyhow::bail!("unknown source kind `{other}` (expected transcript|activity)")
            }
        }
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(redact_response(body)?))
}

/// the 1-based line index is each row's `seq`, matching the daemon's WS fanout.
pub(super) fn read_activity_rows(
    path: &std::path::Path,
    from_seq: u64,
    to_seq: u64,
) -> Result<Vec<Json>, anyhow::Error> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let seq = idx as u64 + 1;
        if seq < from_seq || seq > to_seq {
            continue;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<Json>(line) else {
            continue;
        };
        let is_legacy_wire_activity = value
            .get("type")
            .and_then(|t| t.as_str())
            .is_some_and(|t| t.starts_with("activity."));
        let is_event_log_activity = value.get("kind").and_then(Json::as_str) == Some("activity");
        if !is_legacy_wire_activity && !is_event_log_activity {
            continue;
        }
        if let Some(obj) = value.as_object_mut() {
            if is_event_log_activity
                && let Some(activity_type) = obj.get("type").and_then(Json::as_str)
                && !activity_type.starts_with("activity.")
            {
                obj.insert(
                    "type".to_string(),
                    Json::String(format!("activity.{activity_type}")),
                );
            }
            obj.insert("seq".to_string(), Json::from(seq));
        }
        out.push(value);
    }
    Ok(out)
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct ContextQuery {
    #[serde(default = "default_tail_lines")]
    pub(super) tail_lines: usize,
    #[serde(default)]
    pub(super) since_seq: Option<u64>,
    consumer: Option<String>,
    #[serde(default)]
    pub(super) advance: bool,
    /// Cap the response to the most-recent N summary chunks. The GUI summary
    /// lens passes this so it never pulls a whole session's chunk history;
    /// `None` returns every chunk since the cursor (CLI / manager loops).
    /// Ignored when a `consumer` cursor is advancing — that must never skip
    /// unread summaries.
    #[serde(default)]
    pub(super) chunk_limit: Option<usize>,
}
fn default_tail_lines() -> usize {
    30
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct ContextResponse {
    pub(super) session: SessionView,
    /// raw event-log cursor the response started from.
    pub(super) since_seq: u64,
    pub(super) chunks: Vec<SummaryChunk>,
    /// raw event-log cursor reached by the returned condensed chunks.
    pub(super) next_seq: u64,
    pub(super) tail_text: String,
    pub(super) live: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    consumer: Option<String>,
    pub(super) advanced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary_disabled_reason: Option<String>,
}

fn summary_disabled_reason(
    record: &SessionRecord,
    chunks: &[SummaryChunk],
    since_seq: u64,
) -> Option<String> {
    if !chunks.is_empty() || since_seq != 0 {
        return None;
    }
    record
        .sidecars_off
        .then(|| "sidecars are off for this agent".to_string())
}

#[utoipa::path(get, path = "/api/sessions/{id}/context", tag = "sessions",
    params(("id" = String, Path, description = "session id"), ContextQuery),
    responses(
        (status = 200, body = ContextResponse),
        (status = 400, description = "invalid cursor query")
    ))]
pub(super) async fn context_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<ContextQuery>,
) -> Result<axum::Json<ContextResponse>, ApiError> {
    let request_started = Instant::now();
    if q.advance && q.consumer.is_none() {
        return Err(ApiError::bad_request(
            "`advance=true` requires a `consumer` query parameter",
        ));
    }
    if q.consumer.is_some() && q.since_seq.is_some() {
        return Err(ApiError::bad_request(
            "`consumer` and `since_seq` are mutually exclusive",
        ));
    }
    let id = resolve_session_ref(&state, &id).await?;
    let required_action = if q.tail_lines == 0 {
        crate::authorization::Action::SessionSummaryRead
    } else {
        crate::authorization::Action::SessionContentRead
    };
    require_actor(
        &actor,
        required_action,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        if q.consumer.is_some() || q.advance {
            return Err(ApiError::bad_request(
                "consumer cursors are not available for remote session context",
            ));
        }
        let mut body: ContextResponse = read_remote_session(
            &state,
            &actor,
            &id,
            DataRequestKind::Context,
            crate::fleet::CapabilityFetchKind::SessionContext,
            serde_json::json!({
                "tail_lines": q.tail_lines,
                "since_seq": q.since_seq.unwrap_or(0),
                "chunk_limit": q.chunk_limit,
            }),
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        body.session.local = false;
        body.session.controls = session_controls(&body.session.record, body.session.live, false);
        tracing::debug!(
            session_id = id,
            tail_lines = q.tail_lines,
            total_us = request_started.elapsed().as_micros(),
            "capability context response ready"
        );
        return Ok(axum::Json(redact_response(body)?));
    }
    let machine_id = state.machine_id.to_string();
    let body = tokio::task::spawn_blocking(move || -> Result<ContextResponse, anyhow::Error> {
        let mut record = session::load_record(&id)?;
        record.machine_id = Some(machine_id);
        let live = session::is_record_live(&record);
        let events = events::read_all(&record.events_path).unwrap_or_default();
        session::enrich_session_detail(&mut record, &events);
        drop(events);
        let since_seq = match q.consumer.as_deref() {
            Some(consumer) => crate::cursors::get(&record.scope, consumer, &record.id)?,
            None => q.since_seq.unwrap_or(0),
        };
        let chunks_path = chunks::chunks_path(&record.scope, &record.id)?;
        let log = ChunkLog::open(chunks_path)?;
        let chunks = log.read_since_event_seq(since_seq)?;
        let next_seq = condensed_next_seq(&record, &chunks, since_seq)?;
        // never bound a consumer cursor: it must see every chunk since its position.
        let chunks = if q.consumer.is_none() {
            keep_last_n(chunks, q.chunk_limit)
        } else {
            chunks
        };
        let advanced = q.advance && q.consumer.is_some();
        if advanced && let Some(consumer) = q.consumer.as_deref() {
            crate::cursors::set(&record.scope, consumer, &record.id, next_seq)?;
        }

        let tail_text = context_tail_text(q.tail_lines, record.harness, || {
            crate::transcript::read_retained(&record.pty_log_path)
                .map(|range| range.bytes)
                .map_err(std::io::Error::other)
        });
        Ok(ContextResponse {
            summary_disabled_reason: summary_disabled_reason(&record, &chunks, since_seq),
            session: session_view(record, live, true, None),
            since_seq,
            chunks,
            next_seq,
            tail_text,
            live,
            consumer: q.consumer,
            advanced,
        })
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(redact_response(body)?))
}

pub(super) fn build_context_response(
    id: &str,
    tail_lines: usize,
    since_seq: u64,
    chunk_limit: Option<usize>,
) -> Result<ContextResponse, anyhow::Error> {
    let total_started = Instant::now();
    let stage_started = Instant::now();
    let mut record = session::load_record(id)?;
    let load_record_us = stage_started.elapsed().as_micros();
    let stage_started = Instant::now();
    let live = session::is_record_live(&record);
    let liveness_us = stage_started.elapsed().as_micros();
    let stage_started = Instant::now();
    let events = crate::events::read_all(&record.events_path).unwrap_or_default();
    session::enrich_session_detail(&mut record, &events);
    drop(events);
    let enrich_us = stage_started.elapsed().as_micros();
    let stage_started = Instant::now();
    let chunks_path = chunks::chunks_path(&record.scope, &record.id)?;
    let log = ChunkLog::open(chunks_path)?;
    let chunks = log.read_since_event_seq(since_seq)?;
    let next_seq = condensed_next_seq(&record, &chunks, since_seq)?;
    let chunks = keep_last_n(chunks, chunk_limit);
    let chunks_us = stage_started.elapsed().as_micros();
    let stage_started = Instant::now();
    let tail_text = context_tail_text(tail_lines, record.harness, || {
        crate::transcript::read_retained(&record.pty_log_path)
            .map(|range| range.bytes)
            .map_err(std::io::Error::other)
    });
    let tail_us = stage_started.elapsed().as_micros();
    let stage_started = Instant::now();
    let summary_disabled_reason = summary_disabled_reason(&record, &chunks, since_seq);
    let session = session_view(record, live, true, None);
    let session_view_us = stage_started.elapsed().as_micros();
    tracing::info!(
        session_id = id,
        tail_lines,
        load_record_us,
        liveness_us,
        enrich_us,
        chunks_us,
        tail_us,
        session_view_us,
        total_us = total_started.elapsed().as_micros(),
        "federation data trace: owner context projection built"
    );
    Ok(ContextResponse {
        session,
        since_seq,
        chunks,
        next_seq,
        tail_text,
        live,
        consumer: None,
        advanced: false,
        summary_disabled_reason,
    })
}

/// `tail_lines=0` skips the transcript read entirely: remote `tm show summary` needs only condensed chunks, and the read scales with the whole PTY log.
fn context_tail_text(
    tail_lines: usize,
    harness: crate::harness::Harness,
    read_pty: impl FnOnce() -> std::io::Result<Vec<u8>>,
) -> String {
    if tail_lines == 0 {
        return String::new();
    }
    let Ok(bytes) = read_pty() else {
        return String::new();
    };
    let denoised = crate::chunks::clean_transcript(&bytes, harness);
    let start = denoised.len().saturating_sub(tail_lines);
    denoised[start..].join("\n")
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct TerminalDiagnosticsResponse {
    pub(super) session_id: String,
    pub(super) live: bool,
    has_fanout: bool,
    pub(super) head_offset: u64,
    pub(super) primed_offset: u64,
    registered_viewports: usize,
    pub(super) attached_clients: usize,
    daemon_engine_active: bool,
    pub(super) renderer_clients: usize,
    pub(super) metrics: TerminalMetricsSnapshot,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct TerminalSnapshotResponse {
    /// Current terminal grid width.
    pub(super) cols: u16,
    /// Current terminal grid height.
    pub(super) rows: u16,
    /// Self-contained reset+repaint payload, base64-encoded.
    pub(super) screen_b64: String,
    /// Plain text for the visible grid, without attributes.
    pub(super) screen_text: String,
    /// Plain rows for the visible grid, without attributes.
    pub(super) screen_rows: Vec<String>,
    /// Rows that have scrolled off the visible screen, oldest first. These let
    /// mobile clients without a native VT emulator scroll back through history
    /// beyond the current viewport.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) scrollback_rows: Vec<String>,
    /// Whether the session record was live when the snapshot was rendered.
    pub(super) live: bool,
}

/// Read-only counters for the daemon-owned terminal lens. This is intentionally
/// passive: it observes the current parser/fanout path without attaching a
/// viewport or resizing the worker PTY.
#[utoipa::path(get, path = "/api/sessions/{id}/terminal/diag", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    responses(
        (status = 200, body = TerminalDiagnosticsResponse),
        (status = 400, description = "terminal diagnostics are unavailable for remote sessions")
    ))]
pub(super) async fn terminal_diag_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<TerminalDiagnosticsResponse>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        return Err(ApiError::bad_request(
            "terminal diagnostics are not available for remote sessions",
        ));
    }

    ensure_local_fanout(&state, &id).await;

    if let Some(fanout) = state.fanouts.read().await.get(&id).cloned() {
        let term = &fanout.term;
        let primed_offset = term
            .primed_offset
            .load(std::sync::atomic::Ordering::Relaxed);
        let registered_viewports = term
            .viewports
            .lock()
            .expect("viewports lock poisoned")
            .len();
        let attached_clients = term
            .attached_clients
            .lock()
            .expect("attached clients lock poisoned")
            .len();
        let renderer_clients = term
            .renderer_clients
            .lock()
            .expect("renderer clients lock poisoned")
            .len();
        let live =
            session::is_record_live(&fanout.record.lock().expect("fanout record lock poisoned"));
        return Ok(axum::Json(TerminalDiagnosticsResponse {
            session_id: id,
            live,
            has_fanout: true,
            head_offset: term.head_offset(),
            primed_offset,
            registered_viewports,
            attached_clients,
            daemon_engine_active: term.has_daemon_engine(),
            renderer_clients,
            metrics: term.metrics.snapshot(),
        }));
    }

    let record = tokio::task::spawn_blocking({
        let id = id.clone();
        move || session::load_record(&id)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    let live = session::is_record_live(&record);
    let head_offset = crate::transcript::logical_bounds(&record.pty_log_path)
        .map(|(_, head)| head)
        .unwrap_or(0);
    Ok(axum::Json(TerminalDiagnosticsResponse {
        session_id: id,
        live,
        has_fanout: false,
        head_offset,
        primed_offset: 0,
        registered_viewports: 0,
        attached_clients: 0,
        daemon_engine_active: false,
        renderer_clients: 0,
        metrics: TerminalMetricsSnapshot::default(),
    }))
}

/// read-only: never attaches a viewport or resizes the worker PTY; use WS `term.attach` for interactive mirroring.
pub(super) async fn terminal_capability_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<crate::fleet::CapabilityOpenResponse>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    if !is_remote_session(&state, &id).await {
        return Err(ApiError::bad_request(
            "local sessions use the local terminal socket",
        ));
    }
    let target = remote_capability_target(&state, &id).await?;
    let response = crate::fleet::Client::new(state.fleet_registry.clone())
        .open(&crate::fleet::CapabilityOpenRequest {
            version: crate::fleet::VERSION,
            deadline_ms: crate::session::now_ms().saturating_add(15_000),
            target,
            kind: crate::fleet::CapabilityOpenKind::Terminal,
        })
        .await
        .map_err(fleet_error_to_api)?;
    Ok(axum::Json(response))
}

#[utoipa::path(get, path = "/api/sessions/{id}/terminal", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    responses(
        (status = 200, body = TerminalSnapshotResponse),
        (status = 502, description = "owning peer unreachable for a remote session")
    ))]
pub(super) async fn terminal_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<axum::Json<TerminalSnapshotResponse>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        let body = read_remote_session(
            &state,
            &actor,
            &id,
            DataRequestKind::TerminalSnapshot,
            crate::fleet::CapabilityFetchKind::SessionTerminal,
            serde_json::json!({}),
            8 * 1024 * 1024,
        )
        .await?;
        return Ok(axum::Json(redact_response(body)?));
    }

    let record = match tokio::task::spawn_blocking({
        let id = id.clone();
        move || session::load_record(&id)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    {
        Ok(record) => record,
        Err(err) => return Err(ApiError::not_found(format!("{err:#}"))),
    };

    let live = session::is_record_live(&record);
    let live_term = if live {
        ensure_local_fanout(&state, &id).await;
        state
            .fanouts
            .read()
            .await
            .get(&id)
            .map(|fanout| Arc::clone(&fanout.term))
    } else {
        None
    };
    let body =
        tokio::task::spawn_blocking(move || -> Result<TerminalSnapshotResponse, anyhow::Error> {
            match live_term {
                Some(term) => term.live_rest_snapshot(),
                None => Ok(terminal_snapshot_response_for_record(&record)),
            }
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(redact_response(body)?))
}

pub(super) fn terminal_snapshot_response_for_record(
    record: &session::SessionRecord,
) -> TerminalSnapshotResponse {
    let bytes = terminal_semantic_history_bytes(&record.id)
        .unwrap_or_else(|| read_terminal_snapshot_tail(&record.pty_log_path));
    replay_terminal_snapshot(&bytes, false)
}

pub(super) fn read_terminal_snapshot_tail(path: &FsPath) -> Vec<u8> {
    let (retained_start, len) = match crate::transcript::logical_bounds(path) {
        Ok(bounds) => bounds,
        Err(_) => return Vec::new(),
    };
    let start = len
        .saturating_sub(TERM_GRID_PRIME_MAX_BYTES)
        .max(retained_start);
    crate::transcript::read_logical_range(path, start, len)
        .map(|range| range.bytes)
        .unwrap_or_default()
}

fn replay_terminal_snapshot(bytes: &[u8], live: bool) -> TerminalSnapshotResponse {
    let (cols, rows) = (TERM_GRID_COLS, TERM_GRID_ROWS);
    let (rows, cols) = sane_term_grid_size(rows, cols);
    let mut engine =
        match crate::terminal_engine::TerminalEngine::new(rows, cols, TERM_GRID_SCROLLBACK) {
            Ok(engine) => engine,
            Err(err) => {
                tracing::warn!("terminal snapshot engine create failed: {err}");
                return TerminalSnapshotResponse {
                    cols,
                    rows,
                    screen_b64: String::new(),
                    screen_text: String::new(),
                    screen_rows: Vec::new(),
                    scrollback_rows: Vec::new(),
                    live,
                };
            }
        };
    engine.feed(bytes);
    let scrollback_rows = engine
        .scrollback_text_rows()
        .unwrap_or_default()
        .into_iter()
        .map(|row| crate::redaction::redact(&row))
        .collect();
    match engine.snapshot() {
        Some(snapshot) => {
            let mut response = terminal_snapshot_from_engine_snapshot(snapshot, live);
            response.scrollback_rows = scrollback_rows;
            response
        }
        None => TerminalSnapshotResponse {
            cols,
            rows,
            screen_b64: String::new(),
            screen_text: String::new(),
            screen_rows: Vec::new(),
            scrollback_rows: Vec::new(),
            live,
        },
    }
}

pub(super) fn terminal_snapshot_from_engine_snapshot(
    snapshot: crate::terminal_engine::TerminalEngineSnapshot,
    live: bool,
) -> TerminalSnapshotResponse {
    TerminalSnapshotResponse {
        cols: snapshot.cols,
        rows: snapshot.rows,
        screen_b64: base64_encode_redacted(&snapshot.ansi),
        screen_text: crate::redaction::redact(&snapshot.screen_text),
        screen_rows: snapshot
            .screen_rows
            .into_iter()
            .map(|row| crate::redaction::redact(&row))
            .collect(),
        scrollback_rows: Vec::new(),
        live,
    }
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct TranscriptQuery {
    /// 1-based line cursor; return the rendered lines *after* this one. `0`
    /// (the default) returns the whole transcript from the top.
    #[serde(default)]
    pub(super) since: u64,
    /// return bounded raw command text and owner completion using a byte cursor.
    #[serde(default)]
    pub(super) raw: bool,
    #[serde(default)]
    stderr_since: u64,
    /// render only a bounded suffix, then select its final lines.
    pub(super) tail: Option<usize>,
}

impl TranscriptQuery {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.tail.is_none() || (self.since == 0 && !self.raw),
            "tail cannot be combined with a nonzero since or raw=true"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct TranscriptResponse {
    /// the cursor this response was computed from (echoes the request).
    pub(super) since: u64,
    /// new cursor — the total rendered line count; pass back as `since`.
    pub(super) next: u64,
    /// Logical byte offset of the oldest retained PTY history.
    ///
    /// Defaulted for federation: a peer built before PTY log rotation existed
    /// omits this field, and such a peer never rotates, so its history cannot be
    /// truncated and `0`/`false` is its true answer rather than an optimistic
    /// guess. Without the default a mixed-version fleet 500s on every remote
    /// transcript read ("missing field `retained_start_offset`") instead of
    /// serving the peer's complete transcript.
    #[serde(default)]
    pub(super) retained_start_offset: u64,
    /// True once rotation has removed older history. Consumers must not
    /// present this response as the complete session transcript.
    #[serde(default)]
    pub(super) history_truncated: bool,
    pub(super) lines: Vec<String>,
    pub(super) live: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) raw: Option<crate::transcript::CommandOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tail: Option<crate::transcript::TailProvenance>,
}

fn redact_transcript_response(body: TranscriptResponse) -> Result<RedactedJsonResponse, ApiError> {
    if body.raw.is_none() {
        return redact_json_response(&body);
    }
    let redacted = redact_response(body)?;
    serde_json::to_vec(&redacted)
        .map(RedactedJsonResponse)
        .map_err(ApiError::from_serde)
}

/// Rendered (denoised, harness-aware) transcript lens.
/// `since` is a line cursor so a polling client resumes where it left off,
/// mirroring the cursor-as-resume model the WS surface uses.
#[utoipa::path(get, path = "/api/sessions/{id}/transcript", tag = "sessions",
    params(("id" = String, Path, description = "session id"), TranscriptQuery),
    responses((status = 200, body = TranscriptResponse)))]
pub(super) async fn transcript_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<TranscriptQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    q.validate()
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        let body: TranscriptResponse = read_remote_session(
            &state,
            &actor,
            &id,
            DataRequestKind::Transcript,
            crate::fleet::CapabilityFetchKind::SessionTranscript,
            serde_json::json!({ "since": q.since, "raw": q.raw, "tail": q.tail, "stderr_since": q.stderr_since }),
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return redact_transcript_response(body);
    }
    let body = tokio::task::spawn_blocking(move || build_transcript_response(&id, q))
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    redact_transcript_response(body)
}

#[cfg(test)]
mod transcript_federation_skew_tests {
    use super::*;

    #[test]
    fn peer_transcript_wire_accepts_old_and_current_retention_metadata() {
        // a peer built before PTY log rotation omits the retention fields; serve its transcript and read the absence as "cannot truncate".
        {
            let payload = serde_json::json!({
                "since": 0,
                "next": 2,
                "lines": ["hello", "world"],
                "live": true,
            });

            let body: TranscriptResponse = serde_json::from_value(payload)
                .expect("pre-rotation peer payload must deserialize");

            assert_eq!(body.retained_start_offset, 0);
            assert!(!body.history_truncated);
            assert_eq!(body.next, 2);
            assert_eq!(body.lines, vec!["hello".to_string(), "world".to_string()]);
        }

        // a rotating peer's truncation signal must survive the hop.
        {
            let payload = serde_json::json!({
                "since": 0,
                "next": 1,
                "retained_start_offset": 4096,
                "history_truncated": true,
                "lines": ["tail only"],
                "live": false,
            });

            let body: TranscriptResponse =
                serde_json::from_value(payload).expect("rotating peer payload must deserialize");

            assert_eq!(body.retained_start_offset, 4096);
            assert!(body.history_truncated);
        }
    }
}

type CleanedTranscriptKey = (
    usize,
    [u8; 32],
    std::mem::Discriminant<crate::harness::Harness>,
);

struct CleanedTranscriptCache {
    order: std::collections::VecDeque<CleanedTranscriptKey>,
    entries: std::collections::HashMap<CleanedTranscriptKey, Arc<Vec<String>>>,
}

const CLEANED_TRANSCRIPT_CACHE_MAX: usize = 16;

fn clean_transcript_cached(bytes: &[u8], harness: crate::harness::Harness) -> Arc<Vec<String>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<CleanedTranscriptCache>> =
        std::sync::OnceLock::new();
    let digest: [u8; 32] = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes)
        .as_ref()
        .try_into()
        .expect("SHA256 digest is 32 bytes");
    let key = (bytes.len(), digest, std::mem::discriminant(&harness));
    let cache = CACHE.get_or_init(|| {
        std::sync::Mutex::new(CleanedTranscriptCache {
            order: std::collections::VecDeque::new(),
            entries: std::collections::HashMap::new(),
        })
    });
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .get(&key)
        .cloned()
    {
        return hit;
    }
    let cleaned = Arc::new(chunks::clean_transcript(bytes, harness));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.entries.contains_key(&key) {
        if guard.order.len() >= CLEANED_TRANSCRIPT_CACHE_MAX
            && let Some(oldest) = guard.order.pop_front()
        {
            guard.entries.remove(&oldest);
        }
        guard.order.push_back(key);
        guard.entries.insert(key, Arc::clone(&cleaned));
    }
    cleaned
}

pub(super) fn build_transcript_response(
    id: &str,
    query: TranscriptQuery,
) -> Result<TranscriptResponse, anyhow::Error> {
    query.validate()?;
    let TranscriptQuery {
        since,
        raw,
        tail,
        stderr_since,
    } = query;
    if raw {
        let output = crate::transcript::command_output_since(id, since, stderr_since)?;
        return Ok(TranscriptResponse {
            since,
            next: output.next,
            retained_start_offset: output.retained_start_offset,
            history_truncated: output.history_truncated,
            lines: Vec::new(),
            live: output.live,
            raw: Some(output),
            tail: None,
        });
    }
    let record = session::load_record(id)?;
    let live = session::is_record_live(&record);
    let range = if let Some(count) = tail {
        crate::transcript::read_suffix(
            &record.pty_log_path,
            if count == 0 {
                0
            } else {
                crate::transcript::COMMAND_OUTPUT_MAX_BYTES
            },
        )?
    } else {
        crate::transcript::read_retained(&record.pty_log_path)?
    };
    let lines = clean_transcript_cached(&range.bytes, record.harness);
    let total = lines.len() as u64;
    let start = if let Some(count) = tail {
        lines.len().saturating_sub(count)
    } else {
        (since as usize).min(lines.len())
    };
    Ok(TranscriptResponse {
        since,
        next: total,
        retained_start_offset: range.retained_start,
        history_truncated: range.retained_start > 0,
        lines: lines[start..].to_vec(),
        live,
        raw: None,
        tail: tail.map(|count| crate::transcript::TailProvenance {
            start: range.start,
            end: range.end,
            byte_limited: count > 0 && range.start > range.retained_start,
        }),
    })
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct TranscriptDetailQuery {
    pub(super) source_first_seq: u64,
    pub(super) source_last_seq: u64,
    pub(super) max_bytes: Option<usize>,
}

#[utoipa::path(get, path = "/api/sessions/{id}/transcript-detail", tag = "sessions",
    params(("id" = String, Path, description = "session id"), TranscriptDetailQuery),
    responses((status = 200, body = crate::conversation::TranscriptDetailResponse)))]
pub(super) async fn transcript_detail_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<TranscriptDetailQuery>,
) -> Result<axum::Json<crate::conversation::TranscriptDetailResponse>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if q.source_first_seq == 0
        || q.source_last_seq < q.source_first_seq
        || q.source_last_seq - q.source_first_seq + 1 > crate::conversation::DETAIL_MAX_EVENTS
    {
        return Err(ApiError::bad_request("transcript detail range is invalid"));
    }
    let max_bytes = q
        .max_bytes
        .unwrap_or(crate::conversation::DETAIL_DEFAULT_MAX_BYTES)
        .clamp(
            crate::conversation::DETAIL_MIN_BYTES,
            crate::conversation::DETAIL_MAX_BYTES,
        );
    if is_remote_session(&state, &id).await {
        let body = read_remote_session(
            &state,
            &actor,
            &id,
            DataRequestKind::TranscriptDetail,
            crate::fleet::CapabilityFetchKind::SessionTranscriptDetail,
            serde_json::json!({
                "source_first_seq": q.source_first_seq,
                "source_last_seq": q.source_last_seq,
                "max_bytes": max_bytes,
            }),
            max_bytes
                .saturating_add(16 * 1024)
                .min(crate::fleet::MAX_FETCH_BODY_BYTES),
        )
        .await?;
        return Ok(axum::Json(redact_response(body)?));
    }
    let body = tokio::task::spawn_blocking(move || {
        let record = session::load_record(&id)?;
        crate::conversation::detail_for_range(
            &record,
            q.source_first_seq,
            q.source_last_seq,
            max_bytes,
        )
    })
    .await
    .map_err(|error| ApiError::internal(format!("transcript detail task failed: {error}")))?
    .map_err(|error| {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            ApiError::not_found("transcript detail source is unavailable")
        } else {
            ApiError::internal(format!("transcript detail failed: {error:#}"))
        }
    })?;
    Ok(axum::Json(redact_response(body)?))
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct ConversationExportQuery {
    #[serde(default = "default_conversation_export_format")]
    pub(super) format: String,
}

fn default_conversation_export_format() -> String {
    "markdown".to_string()
}

#[derive(Serialize, Deserialize)]
pub(super) struct FederatedConversationExport {
    pub(super) content_type: String,
    pub(super) body_b64: String,
}

#[utoipa::path(get, path = "/api/sessions/{id}/export", tag = "sessions",
    params(("id" = String, Path, description = "session id"), ConversationExportQuery),
    responses((status = 200, description = "deterministic redacted conversation export")))]
pub(super) async fn conversation_export_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<ConversationExportQuery>,
) -> Result<axum::response::Response, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    let format = crate::conversation::ExportFormat::parse(&q.format)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    // the Content-Type is this coordinator's, from the parsed format; an owner's reported type is peer-controlled and never echoed.
    let content_type = format.content_type();
    let body = if is_remote_session(&state, &id).await {
        match select_remote_transport(
            peer_for_session(&state, &id).await.is_ok(),
            crate::commands::cloud_writer::command_transport_available(),
        ) {
            RemoteTransport::Federation => {
                let payload = route_remote_data_request(
                    &state,
                    &actor,
                    &id,
                    DataRequestKind::ConversationExport,
                    serde_json::json!({ "format": q.format }),
                )
                .await
                .map_err(|err| {
                    err.api(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "remote conversation export failed",
                    )
                })?;
                let exported: FederatedConversationExport =
                    serde_json::from_value(payload).map_err(ApiError::from_serde)?;
                base64::engine::general_purpose::STANDARD
                    .decode(exported.body_b64)
                    .map_err(|error| ApiError::internal(format!("decode remote export: {error}")))?
            }
            RemoteTransport::Cloud => {
                let target = remote_capability_target(&state, &id).await?;
                let response = fetch_remote_body(
                    &state,
                    target,
                    crate::fleet::CapabilityFetchKind::SessionConversationExport,
                    serde_json::json!({ "format": q.format }),
                    crate::conversation::EXPORT_MAX_BYTES,
                    crate::session::now_ms().saturating_add(30_000),
                    Some(&actor),
                )
                .await?;
                response.body
            }
        }
    } else {
        tokio::task::spawn_blocking(move || {
            let record = session::load_record(&id)?;
            crate::conversation::export(&record, format)
        })
        .await
        .map_err(|error| ApiError::internal(format!("conversation export task failed: {error}")))?
        .map_err(|error| {
            if error
                .downcast_ref::<crate::conversation::ExportTooLarge>()
                .is_some()
            {
                ApiError {
                    status: StatusCode::PAYLOAD_TOO_LARGE,
                    message: format!("conversation export failed: {error:#}"),
                }
            } else if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                ApiError::not_found("conversation source is unavailable")
            } else {
                ApiError::internal(format!("conversation export failed: {error:#}"))
            }
        })?
    };
    // coordinator-side redaction, like every other session-content route; it also covers the export envelope's titles and attachment names an owner copies through.
    let (body, _redacted) = crate::redaction::redact_bytes_counted(&body);
    if body.len() > crate::conversation::EXPORT_MAX_BYTES {
        return Err(ApiError {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            message: "conversation export exceeds the response limit".to_string(),
        });
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok((headers, body).into_response())
}

#[utoipa::path(get, path = "/api/sessions/{id}/turns", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    responses((status = 200, body = Vec<crate::turns::Turn>)))]
pub(super) async fn turns_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(query): Query<crate::turns::TurnsWindow>,
) -> Result<RedactedJsonResponse, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        // a remote session's turns come from its owner's event log; the cloud projection could not answer this, since `turn.fleetTurns` is a fleet-wide `LIMIT 64`.
        let params = serde_json::to_value(&query).map_err(ApiError::from_serde)?;
        let payload =
            route_remote_data_request(&state, &actor, &id, DataRequestKind::Turns, params)
                .await
                .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "remote turns read failed"))?;
        let mut body: Vec<crate::turns::Turn> =
            serde_json::from_value(payload).map_err(ApiError::from_serde)?;
        if query.limit.is_none() {
            crate::turns::keep_last(&mut body, query.last);
        }
        return redact_json_response(&body);
    }
    let body =
        tokio::task::spawn_blocking(move || -> Result<Vec<crate::turns::Turn>, anyhow::Error> {
            let record = session::load_record(&id)?;
            let events = crate::events::read_all_shared(&record.events_path)?;
            let mut turns = crate::turns::build_turns(&events);
            query.apply(&mut turns);
            Ok(turns)
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    redact_json_response(&body)
}

/// with a `call_id`, what that tool call printed; without one, the session's final reply.
#[derive(Default, Deserialize, Serialize, utoipa::IntoParams)]
pub(super) struct OutputQuery {
    pub(super) call_id: Option<String>,
    /// version already shown (`none` for nothing yet). holds a running call's read until it prints more.
    pub(super) seen: Option<String>,
}

/// under the ten seconds a peer waits for a read.
const TOOL_OUTPUT_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

pub(super) fn read_tool_output(
    session_id: &str,
    call_id: &str,
    seen: Option<&str>,
) -> anyhow::Result<Option<crate::activity::tool_output::ToolOutputRead>> {
    let record = session::load_record(session_id)?;
    let mut read =
        crate::activity::tool_output::read(&record.events_path, call_id, seen, TOOL_OUTPUT_WAIT)?;
    // a session that died mid-call never marks it finished.
    if record.state == crate::state::State::Exited
        && let Some(read) = &mut read
    {
        read.output.running = false;
    }
    Ok(read)
}

#[utoipa::path(get, path = "/api/sessions/{id}/output", tag = "sessions",
    params(("id" = String, Path, description = "session id"), OutputQuery),
    responses((status = 200, body = Option<crate::turns::FinalOutput>)))]
pub(super) async fn output_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(query): Query<OutputQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        let params = serde_json::to_value(&query).map_err(ApiError::from_serde)?;
        let payload =
            route_remote_data_request(&state, &actor, &id, DataRequestKind::Output, params)
                .await
                .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "remote output read failed"))?;
        if query.call_id.is_some() {
            let read: Option<crate::activity::tool_output::ToolOutputRead> =
                serde_json::from_value(payload).map_err(ApiError::from_serde)?;
            return redact_json_response(&read);
        }
        let output: Option<crate::turns::FinalOutput> =
            serde_json::from_value(payload).map_err(ApiError::from_serde)?;
        return redact_json_response(&output);
    }
    if let Some(call_id) = query.call_id {
        let read = tokio::task::spawn_blocking(move || {
            read_tool_output(&id, &call_id, query.seen.as_deref())
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::internal(format!("{e:#}")))?;
        return redact_json_response(&read);
    }
    let body = tokio::task::spawn_blocking(
        move || -> Result<Option<crate::turns::FinalOutput>, anyhow::Error> {
            let record = session::load_record(&id)?;
            let events = crate::events::read_all_shared(&record.events_path)?;
            let turns = crate::turns::build_turns(&events);
            Ok(crate::turns::extract_final_output(&id, &turns))
        },
    )
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    redact_json_response(&body)
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct TimelineQuery {
    /// Return changes since this raw event seq (0 = snapshot). An updated
    /// activity group keeps its original place in the chat.
    #[serde(default)]
    pub(super) since_seq: u64,
    pub(super) aux_cursor: Option<String>,
    /// Keep only the newest visible timeline rows. The server reads a bounded
    /// raw-event tail before folding, so long sessions do not pay a full-log
    /// decode or transfer for a recent chat window.
    pub(super) limit: Option<usize>,
}

const TIMELINE_MAX_LIMIT: usize = 5_000;
pub(super) const TIMELINE_MAX_TAIL_LINES: usize = 32_000;
pub(super) const TIMELINE_MAX_TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// `GET /api/sessions/{id}/timeline` — the atomic ordered chat timeline
/// (`plans/chat-overhaul.md` §3.1). Fold `events.jsonl` in raw line order.
/// A bounded window carries updates to its existing activity groups.
#[utoipa::path(get, path = "/api/sessions/{id}/timeline", tag = "sessions",
    params(("id" = String, Path, description = "session id"), TimelineQuery),
    responses((status = 200, body = crate::turns::Timeline)))]
pub(super) async fn timeline_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<TimelineQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        let body: crate::turns::Timeline = read_remote_session(
            &state,
            &actor,
            &id,
            DataRequestKind::Timeline,
            crate::fleet::CapabilityFetchKind::SessionTimeline,
            serde_json::json!({ "since_seq": q.since_seq, "limit": q.limit, "aux_cursor": q.aux_cursor }),
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return redact_json_response(&body);
    }
    let event_cursor = state.fanouts.read().await.get(&id).map(|fanout| {
        *fanout
            .event_cursor
            .lock()
            .expect("event cursor lock poisoned")
    });
    let body = tokio::task::spawn_blocking(move || {
        build_timeline_response(
            &id,
            q.since_seq,
            q.limit,
            event_cursor,
            q.aux_cursor.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    redact_json_response(&body)
}

pub(super) fn build_timeline_response(
    id: &str,
    since_seq: u64,
    limit: Option<usize>,
    event_cursor: Option<EventFileCursor>,
    previous_aux_cursor: Option<&str>,
) -> Result<crate::turns::Timeline, anyhow::Error> {
    let record = session::load_record(id)?;
    let revision = crate::projection::TimelineItemSources::of(&record).revision();
    let mut items = if previous_aux_cursor == Some(&revision) {
        Vec::new()
    } else {
        crate::projection::read_timeline_items(&record)?
    };
    let limit = limit.map(|value| value.clamp(1, TIMELINE_MAX_LIMIT));
    let cursor = resolve_event_file_cursor(&record.events_path, event_cursor)?;
    if items.is_empty()
        && (since_seq > 0 || previous_aux_cursor.is_some())
        && since_seq >= cursor.line_seq
    {
        return Ok(crate::turns::Timeline {
            entries: Vec::new(),
            next_seq: cursor.line_seq,
            aux_cursor: Some(revision),
        });
    }
    let raw_line_limit = limit.map(|limit| {
        limit
            .saturating_mul(64)
            .clamp(limit, TIMELINE_MAX_TAIL_LINES)
    });
    let use_bounded_tail = raw_line_limit.is_some_and(|raw_line_limit| {
        since_seq == 0 || cursor.line_seq.saturating_sub(since_seq) <= raw_line_limit as u64
    });
    let (mut rows, next_seq) = if use_bounded_tail || since_seq >= cursor.line_seq {
        let rows = crate::events::read_indexed_tail_through(
            &record.events_path,
            cursor.offset,
            cursor.line_seq,
            raw_line_limit.unwrap_or(TIMELINE_MAX_TAIL_LINES),
            TIMELINE_MAX_TAIL_BYTES,
        )?;
        (rows, cursor.line_seq.max(since_seq))
    } else {
        let rows = crate::events::read_all_indexed(&record.events_path)?;
        let next_seq = events::last_seq(&record.events_path)?.max(since_seq);
        (rows, next_seq)
    };
    let mut entries = if limit.is_some() {
        crate::projection::compact_chat_timeline_entries(
            id,
            &crate::turns::build_timeline(&rows, 0),
            since_seq,
        )
    } else {
        crate::turns::build_timeline(&rows, since_seq)
    };
    if since_seq == 0
        && let Some(limit) = limit
    {
        let omitted_prefix = rows.first().is_some_and(|(seq, _)| *seq > 1);
        if entries.len() < limit
            && omitted_prefix
            && raw_line_limit.is_some_and(|raw_line_limit| raw_line_limit < TIMELINE_MAX_TAIL_LINES)
        {
            rows = crate::events::read_indexed_tail_through(
                &record.events_path,
                cursor.offset,
                cursor.line_seq,
                TIMELINE_MAX_TAIL_LINES,
                TIMELINE_MAX_TAIL_BYTES,
            )?;
            entries = crate::projection::compact_chat_timeline_entries(
                id,
                &crate::turns::build_timeline(&rows, 0),
                since_seq,
            );
        }
    }
    crate::projection::anchor_timeline_items(&mut items, &rows);
    items.sort_by(crate::projection::compare_timeline_entries);
    if since_seq == 0 {
        entries.append(&mut items);
        entries.sort_by(crate::projection::compare_timeline_entries);
    }
    if let Some(limit) = limit
        && entries.len() > limit
    {
        entries.drain(..entries.len() - limit);
    }
    if record.harness.has_conversation_turns() {
        for entry in &mut entries {
            if entry.kind == crate::turns::TimelineKind::Message
                && entry.role == crate::turns::TimelineRole::Assistant
                && let Some(body) = &mut entry.text
            {
                crate::projection::project_markdown_attachments(
                    &record,
                    entry.seq,
                    entry.ts_ms,
                    body,
                );
            }
        }
    }
    if since_seq > 0 {
        let first = items
            .len()
            .saturating_sub(crate::projection::MESSAGE_MIRROR_WINDOW as usize);
        entries.extend(items.drain(first..));
        entries.sort_by(crate::projection::compare_timeline_entries);
    }
    Ok(crate::turns::Timeline {
        entries,
        next_seq,
        aux_cursor: Some(revision),
    })
}

#[utoipa::path(get, path = "/api/sessions/{id}/changes", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    responses((status = 200, body = Vec<crate::turns::Change>)))]
pub(super) async fn changes_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
) -> Result<RedactedJsonResponse, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        // like the turns endpoint: the owner rebuilds changes from its own event log, not the fleet-wide turn window.
        let payload =
            route_remote_data_request(&state, &actor, &id, DataRequestKind::Changes, Json::Null)
                .await
                .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "remote changes read failed"))?;
        let body: Vec<crate::turns::Change> =
            serde_json::from_value(payload).map_err(ApiError::from_serde)?;
        return redact_json_response(&body);
    }
    let body = tokio::task::spawn_blocking(
        move || -> Result<Vec<crate::turns::Change>, anyhow::Error> {
            let record = session::load_record(&id)?;
            let events = crate::events::read_all(&record.events_path)?;
            Ok(crate::turns::collect_changes(&events))
        },
    )
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    redact_json_response(&body)
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct ShownSecretResponse {
    pub(super) value: String,
}

/// a value `tm app secret --show` keeps on its machine. never redacted: the owner asked to see exactly this. `no-store` keeps it out of every cache.
#[utoipa::path(get, path = "/api/sessions/{id}/secrets/{secret_id}", tag = "sessions",
    params(("id" = String, Path, description = "session id"),
        ("secret_id" = String, Path, description = "the inbox item that showed the secret")),
    responses((status = 200, body = ShownSecretResponse), (status = 404, description = "expired or never shown")))]
pub(super) async fn shown_secret_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path((id, secret_id)): Path<(String, String)>,
) -> Result<axum::response::Response, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    let payload = if is_remote_session(&state, &id).await {
        route_remote_data_request(
            &state,
            &actor,
            &id,
            DataRequestKind::Secret,
            serde_json::json!({ "id": secret_id }),
        )
        .await
        .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "remote secret read failed"))?
    } else {
        let session_id = id.clone();
        tokio::task::spawn_blocking(move || {
            crate::commands::secret::shown_payload(&session_id, &secret_id)
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?
    };
    let Some(value) = payload.get("value").and_then(Json::as_str) else {
        return Err(ApiError::not_found("this secret expired".to_string()));
    };
    let mut response = axum::Json(ShownSecretResponse {
        value: value.to_string(),
    })
    .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct MailSendBody {
    pub(super) from: String,
    pub(super) body: String,
    /// makes the write idempotent: a retry with the same key lands once.
    #[serde(default)]
    pub(super) client_message_id: Option<String>,
    #[serde(default)]
    pub(super) notice: crate::mailbox::NoticeDelivery,
}

/// internal durable write into a session's mailbox; the only caller is `handoff`'s remote path, recording the handoff copy on the recipient's owner.
pub(super) async fn mail_send_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<MailSendBody>,
) -> Result<axum::Json<crate::mailbox::SessionMailDelivery>, ApiError> {
    if body.body.trim().is_empty() {
        return Err(ApiError::bad_request("mail body must not be empty"));
    }
    if body.from.starts_with("messenger:") {
        return Err(ApiError::forbidden(
            "messenger source attribution is reserved for ingress",
        ));
    }
    crate::service_sender::validate_source(&body.from, &actor)
        .map_err(|error| ApiError::forbidden(format!("{error:#}")))?;
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionSend,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        let redacted_body = crate::redaction::redact(&body.body);
        let payload = route_remote_data_request(
            &state,
            &actor,
            &id,
            DataRequestKind::MailSend,
            serde_json::json!({
                "from": body.from,
                "body": redacted_body,
                "client_message_id": body.client_message_id,
                "notice": body.notice,
            }),
        )
        .await
        .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "remote mail delivery failed"))?;
        let message = serde_json::from_value(payload).map_err(ApiError::from_serde)?;
        return Ok(axum::Json(redact_response(message)?));
    }

    let message = tokio::task::spawn_blocking(move || -> Result<_, anyhow::Error> {
        let record = session::load_record(&id)?;
        let message = crate::mailbox::deliver_session_mail(
            &record,
            &body.from,
            &body.body,
            body.client_message_id.as_deref(),
            body.notice,
        )?;
        Ok(message)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(redact_response(message)?))
}

#[derive(Deserialize)]
pub(super) struct MailWithdrawBody {
    prefix: String,
}

pub(super) async fn mail_withdraw_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<MailWithdrawBody>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    if body.prefix.is_empty() {
        return Err(ApiError::bad_request("mail withdraw needs a key prefix"));
    }
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionSend,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        return Err(ApiError::bad_request(
            "mail withdraw reaches only this machine's sessions",
        ));
    }
    let withdrawn = tokio::task::spawn_blocking(move || -> Result<usize, anyhow::Error> {
        let record = session::load_record(&id)?;
        crate::mailbox::withdraw_prefix(&record.scope, &record.id, &body.prefix)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(serde_json::json!({ "withdrawn": withdrawn })))
}

#[derive(Debug, Deserialize, Serialize, utoipa::IntoParams)]
pub(super) struct DiffQuery {
    pub(super) turn_id: Option<String>,
    #[serde(default = "default_diff_scope")]
    pub(super) scope: crate::turns::ChangeSetScope,
    #[serde(default = "default_session_diff_patches")]
    patches: bool,
    path: Option<String>,
}

fn default_session_diff_patches() -> bool {
    true
}

fn default_diff_scope() -> crate::turns::ChangeSetScope {
    crate::turns::ChangeSetScope::Session
}

#[utoipa::path(get, path = "/api/sessions/{id}/diff", tag = "sessions",
    params(("id" = String, Path, description = "session id"), DiffQuery),
    responses((status = 200, body = crate::turns::ChangeSet)))]
pub(super) async fn diff_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<DiffQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        let body: crate::turns::ChangeSet = read_remote_session(
            &state,
            &actor,
            &id,
            DataRequestKind::Diff,
            crate::fleet::CapabilityFetchKind::SessionDiff,
            serde_json::to_value(&q).map_err(ApiError::from_serde)?,
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return redact_json_response(&body);
    }
    let cache_key = format!("sess:{id}:{q:?}");
    let body = state
        .diff_cache
        .get_or_try(&cache_key, move || async move {
            tokio::task::spawn_blocking(move || build_session_diff_response(&id, q))
                .await
                .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
                .map_err(|e| ApiError::not_found(format!("{e:#}")))
        })
        .await?;
    redact_json_response(body.as_ref())
}

pub(super) fn build_session_diff_response(
    id: &str,
    query: DiffQuery,
) -> Result<crate::turns::ChangeSet, anyhow::Error> {
    let record = session::load_record(id)?;
    let rows = crate::events::read_all_indexed(&record.events_path)?;
    let turn_id = query.turn_id.as_deref();
    let mut changes = match query.scope {
        crate::turns::ChangeSetScope::Session => {
            crate::turns::build_session_change_set(&record.id, &rows, turn_id)
        }
        crate::turns::ChangeSetScope::WorkingTree => {
            crate::turns::build_working_tree_change_set(&record, &rows, turn_id)?
        }
    };
    if let Some(path) = query.path.as_deref() {
        changes.files.retain(|file| file.path == path);
    }
    for file in &mut changes.files {
        file.bound_patch();
        if !query.patches {
            file.patch = None;
        }
    }
    Ok(changes)
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct CommitsQuery {
    #[serde(default = "default_commit_scan")]
    pub(super) limit: usize,
    #[serde(default)]
    pub(super) self_only: Option<bool>,
}
impl CommitsQuery {
    fn bounded_limit(&self) -> usize {
        self.limit.min(500)
    }
}
pub(super) fn default_commit_scan() -> usize {
    50
}

/// Live uncommitted files and attributed commits for one session plus its
/// transitive worker children. This is one cached read (10s TTL,
/// stale-while-revalidate) because asking every child separately repeats the
/// same commit lookup and scales poorly for a coordinator with a large
/// fan-out, and because `git status` in a large checkout must not run per
/// render.
#[utoipa::path(get, path = "/api/sessions/{id}/git", tag = "sessions",
    params(("id" = String, Path, description = "root session id"), CommitsQuery),
    responses((status = 200, body = crate::attribution::SessionGitActivity)))]
pub(super) async fn session_git_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<CommitsQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    let limit = q.bounded_limit();
    let self_only = q.self_only == Some(true);
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    let cache_key = format!("session-git:{id}:{limit}:{self_only}");
    let is_remote = is_remote_session(&state, &id).await;
    let state_for_compute = state.clone();
    let actor_for_compute = actor.clone();
    let body = state
        .session_git_cache
        .get_or_try(&cache_key, move || async move {
            if is_remote {
                return read_remote_session(
                    &state_for_compute,
                    &actor_for_compute,
                    &id,
                    DataRequestKind::SessionGit,
                    crate::fleet::CapabilityFetchKind::SessionGit,
                    serde_json::json!({ "limit": limit, "self_only": self_only }),
                    crate::fleet::MAX_FETCH_BODY_BYTES,
                )
                .await;
            }
            let descendants = if self_only {
                Vec::new()
            } else {
                state_for_compute
                    .sync_writer
                    .session_descendant_depths(&id, &state_for_compute.machine_id)
                    .await
                    .map_err(|error| {
                        ApiError::internal(format!("reading session descendants: {error:#}"))
                    })?
            };
            tokio::task::spawn_blocking(move || {
                crate::attribution::git_activity_for_descendants(&id, limit, descendants)
            })
            .await
            .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
            .map_err(|error| ApiError::not_found(format!("{error:#}")))
        })
        .await?;
    redact_json_response(body.as_ref())
}

/// Commits attributed to the session.
#[utoipa::path(get, path = "/api/sessions/{id}/commits", tag = "sessions",
    params(("id" = String, Path, description = "session id"), CommitsQuery),
    responses((status = 200, body = Vec<crate::attribution::CommitLink>)))]
pub(super) async fn session_commits_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    Query(q): Query<CommitsQuery>,
) -> Result<axum::Json<Vec<crate::attribution::CommitLink>>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    let limit = q.bounded_limit();
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    let body = tokio::task::spawn_blocking(
        move || -> Result<Vec<crate::attribution::CommitLink>, anyhow::Error> {
            crate::attribution::commits_for_session(&id, limit)
        },
    )
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(body))
}

/// Query parameters for the commits handler.
#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct CommitsByShaQuery {
    /// Optional project_id — narrows the repo to scan. When omitted the first
    /// project whose repo contains the sha is used.
    pub(super) project_id: Option<String>,
}

async fn resolve_commit_repo_root(
    state: &AppState,
    sha: &str,
    project_id: Option<&str>,
) -> Result<std::path::PathBuf, ApiError> {
    use crate::git;

    if let Some(project_id) = project_id {
        let projects = combined_projects(state).await;
        let project = projects
            .iter()
            .find(|p| p.project_id == project_id)
            .ok_or_else(|| ApiError::not_found(format!("project {project_id}")))?;
        return Ok(std::path::PathBuf::from(&project.cwd));
    }

    let projects = combined_projects(state).await;
    for project in &projects {
        let repo = std::path::PathBuf::from(&project.cwd);
        if git::commit_exists(&repo, sha) {
            return Ok(repo);
        }
    }
    Err(ApiError::not_found(format!(
        "commit {sha} not found in any project workspace"
    )))
}

async fn require_commit_actor(
    state: &AppState,
    actor: &crate::authorization::Actor,
    project_id: Option<&str>,
) -> Result<(), ApiError> {
    let resource = if let Some(project_id) = project_id {
        let projects = combined_projects(state).await;
        let project = projects
            .iter()
            .find(|project| project.project_id == project_id)
            .ok_or_else(|| ApiError::not_found(format!("project {project_id}")))?;
        crate::authorization::Resource::project(
            project_id,
            project
                .machine_id
                .clone()
                .or_else(|| Some(state.machine_id.to_string())),
        )
    } else {
        crate::authorization::Resource::Network
    };
    require_actor(
        actor,
        crate::authorization::Action::WorkspaceRead,
        &resource,
    )
}

pub(super) async fn commits_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(sha): Path<String>,
    Query(q): Query<CommitsByShaQuery>,
) -> Result<axum::Json<crate::attribution::WhyResult>, ApiError> {
    use crate::git;

    require_commit_actor(&state, &actor, q.project_id.as_deref()).await?;
    let repo_root = resolve_commit_repo_root(&state, &sha, q.project_id.as_deref()).await?;

    let body = tokio::task::spawn_blocking(move || {
        let toplevel = git::toplevel(&repo_root).unwrap_or(repo_root);
        crate::attribution::why(&toplevel, &sha)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    Ok(axum::Json(body))
}

#[utoipa::path(get, path = "/api/commits/{sha}/diff", tag = "sessions",
    params(("sha" = String, Path, description = "commit sha"), CommitsByShaQuery),
    responses((status = 200, body = crate::turns::CommitDiffResponse)))]
pub(super) async fn commit_diff_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(sha): Path<String>,
    Query(q): Query<CommitsByShaQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    use crate::git;

    require_commit_actor(&state, &actor, q.project_id.as_deref()).await?;
    if let Some(project_id) = q.project_id.as_deref()
        && let Some(machine_id) =
            projected_resource_owner(&state, "projects", "project_id", project_id).await?
        && machine_id != state.machine_id.as_ref()
    {
        let body: crate::turns::CommitDiffResponse = fetch_remote_target(
            &state,
            crate::fleet::CapabilityTarget {
                machine_id,
                session_id: None,
            },
            crate::fleet::CapabilityFetchKind::CommitDiff,
            serde_json::json!({
                "resource_id": sha,
                "project_id": project_id,
            }),
            crate::fleet::MAX_FETCH_BODY_BYTES,
        )
        .await?;
        return redact_json_response(&body);
    }
    let repo_root = resolve_commit_repo_root(&state, &sha, q.project_id.as_deref()).await?;
    let body = tokio::task::spawn_blocking(move || {
        let toplevel = git::toplevel(&repo_root).unwrap_or(repo_root);
        crate::worktrees::commit_diff(&toplevel, &sha)
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(|e| ApiError::not_found(format!("{e:#}")))?;
    redact_json_response(&body)
}
