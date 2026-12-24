use super::*;
use crate::access::{self, Edit, Packet, host::Destination};

pub(super) fn owner(state: &AppState, actor: &crate::authorization::Actor) -> Result<(), ApiError> {
    if !actor.kind.is_human()
        && !(actor.kind == crate::authorization::ActorKind::Service
            && actor.id == format!("daemon-client@{}", state.machine_id))
    {
        return Err(ApiError::forbidden("owner required"));
    }
    super::auth::require_remote_access(state, actor, crate::authorization::Action::MachineAdmin)
}

pub(super) async fn edit(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(edit): axum::Json<Edit>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    owner(&state, &actor)?;
    let value = tokio::task::spawn_blocking(move || match edit {
        Edit::Join { link } => access::join(&link),
        Edit::Device => access::member::request(serde_json::json!({"op":"device"})),
        Edit::List { person: None }
            if crate::paths::state_dir()?.join("membership.json").is_file() =>
        {
            let mut local = access::apply(edit, None)?;
            local["shared"] = access::member::request(serde_json::json!({"op":"list"}))?;
            Ok(local)
        }
        _ => access::apply(edit, None),
    })
    .await
    .map_err(|_| ApiError::internal("access writer failed"))?
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    *state.reference_projection_next_reconcile.lock().await = Instant::now();
    Ok(axum::Json(value))
}

pub(super) async fn member(
    State(state): State<AppState>,
    axum::Json(packet): axum::Json<Packet>,
) -> Result<axum::Json<Packet>, ApiError> {
    let packet = match access::host::open(packet, false)
        .await
        .map_err(|_| ApiError::not_found("unavailable"))?
    {
        Destination::Here(packet) => packet,
        Destination::Away => return Err(ApiError::gateway_timeout("machine away")),
        Destination::Linked(mut stream) => {
            return match time::timeout(Duration::from_secs(9), stream.next()).await {
                Ok(Some(Some(packet))) => Ok(axum::Json(packet)),
                Ok(Some(None)) => Err(ApiError::not_found("unavailable")),
                _ => Err(ApiError::gateway_timeout("machine away")),
            };
        }
    };
    let join = packet.public.is_some();
    let mut changes = access::CHANGES.subscribe();
    let (catalog, response) = tokio::task::spawn_blocking(move || access::exchange(packet))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| ApiError::not_found("unavailable"))?;
    if join {
        *state.reference_projection_next_reconcile.lock().await = Instant::now();
    }
    let response = match catalog {
        Some(person) => tokio::select! {
            biased;
            _=changes.changed()=>return Err(ApiError::not_found("unavailable")),
            row=state.sync_engine.member_catalog(&person,response)=>row.map_err(|e| {
                tracing::error!("project member catalog: {e}");
                ApiError::not_found("unavailable")
            })?,
        },
        None => response,
    };
    Ok(axum::Json(response))
}

pub(super) async fn request(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(value): axum::Json<serde_json::Value>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    owner(&state, &actor)?;
    tokio::task::spawn_blocking(move || access::member::request(value))
        .await
        .ok()
        .and_then(Result::ok)
        .map(axum::Json)
        .ok_or_else(|| ApiError::not_found("unavailable"))
}

pub(super) async fn stream(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.max_message_size(access::host::MAX_FRAME)
        .on_upgrade(move |socket| async move {
            let _ = stream_view(state, socket).await;
        })
}

async fn stream_view(state: AppState, mut socket: WebSocket) -> anyhow::Result<()> {
    let mut changed = access::CHANGES.subscribe();
    let Some(Ok(Message::Text(text))) =
        time::timeout(Duration::from_secs(10), socket.recv()).await?
    else {
        return Ok(());
    };
    anyhow::ensure!(text.len() <= 8192, "request too large");
    let packet = match access::host::open(serde_json::from_str(&text)?, true).await? {
        Destination::Here(packet) => packet,
        Destination::Away => return Ok(()),
        Destination::Linked(mut stream) => {
            loop {
                tokio::select! {
                    _=socket.recv()=>break,
                    frame=stream.next()=>{
                        let Some(Some(frame))=frame else {break};
                        socket.send(Message::Text(serde_json::to_string(&frame)?.into())).await?;
                    }
                }
            }
            return Ok(());
        }
    };
    use access::member::Subscription;
    let mut view = match tokio::task::spawn_blocking(move || Subscription::open(packet)).await?? {
        Subscription::Chat(view) => view,
        Subscription::Host(device) => return access::host::relay(device, socket).await,
        Subscription::List(mut catalog) => {
            let mut sessions = access::member::SESSIONS.subscribe();
            loop {
                let (next, frame, ended) =
                    tokio::task::spawn_blocking(move || catalog.next()).await??;
                catalog = next;
                if let Some(frame) = frame {
                    let row = state
                        .sync_engine
                        .member_catalog(&catalog.person, frame)
                        .await?;
                    tokio::select! {
                        biased;
                        _=changed.changed()=>break,
                        sent=socket.send(Message::Text(serde_json::to_string(&row)?.into()))=>sent?,
                    }
                }
                if ended {
                    break;
                }
                let expires = catalog.expires.unwrap_or_default();
                tokio::select! {
                    _=changed.changed()=>{},
                    _=sessions.changed()=>{},
                    _=time::sleep(Duration::from_millis(expires.saturating_sub(crate::session::now_ms()))), if catalog.expires.is_some()=>{},
                    _=socket.recv()=>break,
                }
            }
            return Ok(());
        }
    };
    let mut events = state
        .fanouts
        .read()
        .await
        .get(&view.target)
        .context("unavailable")?
        .subscribe();
    'frames: loop {
        let frame;
        (view, frame) = tokio::task::spawn_blocking(move || view.next_frame()).await??;
        tokio::select! {
            biased;
            _=changed.changed()=>break,
            sent=socket.send(Message::Text(serde_json::to_string(&frame)?.into()))=>sent?,
        }
        if view.more {
            continue;
        }
        loop {
            tokio::select! {
                _=changed.changed()=>continue 'frames,
                _=socket.recv()=>return Ok(()),
                event=events.recv()=>match &*event? {
                    WsEvent::ActivityAssistantMessage { is_streaming: false, .. }
                    | WsEvent::SendDelivery { .. }
                    | WsEvent::ActivityQuestion { .. } => break,
                    WsEvent::Event { event, .. } if event["kind"] == "send" => break,
                    _=>{}
                },
            }
        }
    }
    Ok(())
}

pub(super) async fn subscribe(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    owner(&state, &actor)?;
    Ok(ws
        .max_message_size(8192)
        .on_upgrade(move |socket| async move {
            let _ = access::member::subscribe(socket).await;
        }))
}
