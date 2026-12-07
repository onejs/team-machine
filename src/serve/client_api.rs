use super::{
    ApiError, AppState, TaskGetQuery, is_remote_session, require_actor, resolve_operational_ref,
    session_authorization_resource, task_get_handler,
};
use crate::authorization::{Action, Actor, Resource};
use crate::{commands, inbox, session, share, tasks};
use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct InboxListQuery {
    #[serde(default)]
    unread: bool,
    kind: Option<inbox::InboxKind>,
    thread: Option<String>,
}

#[utoipa::path(get, path = "/api/inbox", tag = "inbox", params(InboxListQuery),
    responses((status = 200, body = Vec<inbox::InboxThread>)))]
pub(super) async fn inbox_list(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(query): Query<InboxListQuery>,
) -> Result<Json<Vec<inbox::InboxThread>>, ApiError> {
    require_actor(
        &actor,
        Action::InboxRead,
        &Resource::machine(state.machine_id.as_ref()),
    )?;
    let local = tokio::task::spawn_blocking(inbox::list)
        .await
        .map_err(|error| ApiError::internal(format!("read inbox: {error}")))?;
    let synced = state.sync_writer.read_inbox_items().await;
    let mut by_id: std::collections::HashMap<String, inbox::InboxItem> = local
        .into_iter()
        .map(|item| (item.item_id.clone(), item))
        .collect();
    for item in synced {
        match by_id.get(&item.item_id) {
            Some(existing) if existing.answered_at_ms.is_some() => {}
            _ => {
                by_id.insert(item.item_id.clone(), item);
            }
        }
    }
    let kind = query.kind.map(inbox::InboxKind::as_str);
    let items: Vec<inbox::InboxItem> = by_id
        .into_values()
        .filter(|item| !query.unread || item.is_unread())
        .filter(|item| kind.is_none_or(|kind| item.kind.as_str() == kind))
        .filter(|item| {
            query
                .thread
                .as_deref()
                .is_none_or(|thread| item.thread_key == thread)
        })
        .collect();
    Ok(Json(inbox::threads(&items)))
}

#[utoipa::path(get, path = "/api/inbox/{id}", tag = "inbox",
    params(("id" = String, Path, description = "Inbox item id or linked share id")),
    responses((status = 200, body = inbox::InboxItem)))]
pub(super) async fn inbox_item_get(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> Result<Json<inbox::InboxItem>, ApiError> {
    require_actor(
        &actor,
        Action::InboxRead,
        &Resource::machine(state.machine_id.as_ref()),
    )?;
    let lookup_id = id.clone();
    let local = tokio::task::spawn_blocking(move || inbox::load_item_or_settled(&lookup_id))
        .await
        .map_err(|error| ApiError::internal(format!("read inbox item: {error}")))?
        .map_err(|error| ApiError::internal(format!("read inbox item: {error:#}")))?;
    if let Some(item) = local {
        return Ok(Json(item));
    }
    if let Some(item) = state
        .sync_writer
        .read_inbox_items()
        .await
        .into_iter()
        .find(|item| {
            item.item_id == id
                || item
                    .payload
                    .as_ref()
                    .and_then(|payload| payload.share_id.as_deref())
                    == Some(id.as_str())
        })
    {
        return Ok(Json(item));
    }
    Err(ApiError::not_found(format!("inbox item `{id}` not found")))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct ShareUrlBody {
    /// Session on this daemon to which the share belongs.
    session: String,
    /// HTTP or HTTPS URL that readers can already reach.
    url: String,
    title: Option<String>,
    message: Option<String>,
}

#[utoipa::path(post, path = "/api/share", tag = "share", request_body = ShareUrlBody,
    responses((status = 200, body = share::ShareItem)))]
pub(super) async fn share_url(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(body): Json<ShareUrlBody>,
) -> Result<Json<share::ShareItem>, ApiError> {
    require_actor(
        &actor,
        Action::InboxWrite,
        &Resource::machine(state.machine_id.as_ref()),
    )?;
    let id = resolve_operational_ref(&state, &body.session).await?;
    require_actor(
        &actor,
        Action::SessionContentRead,
        &session_authorization_resource(&state, &id).await,
    )?;
    if is_remote_session(&state, &id).await {
        return Err(ApiError::bad_request(
            "URL shares must be created on the session's daemon",
        ));
    }
    let url = reqwest::Url::parse(body.url.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .ok_or_else(|| ApiError::bad_request("expected a valid HTTP or HTTPS URL"))?;
    if body
        .message
        .as_deref()
        .is_some_and(|message| message.trim().is_empty())
    {
        return Err(ApiError::bad_request("share message is empty"));
    }
    tokio::task::spawn_blocking(move || {
        let record =
            session::load_record(&id).map_err(|err| ApiError::not_found(format!("{err:#}")))?;
        let shared = share::add_explicit_share_for_session(
            &record,
            url.as_str(),
            body.title.as_deref(),
            body.message.as_deref(),
            true,
        )?;
        // client-provided markdown cannot read paths on the daemon's machine.
        commands::share::post_to_inbox(&shared, &record, false);
        Ok(Json(shared.as_item()))
    })
    .await
    .map_err(|error| ApiError::internal(format!("publish URL share: {error}")))?
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct TaskWaitQuery {
    /// Daemon-side working directory used to find the task lane.
    cwd: String,
    /// Maximum server wait in seconds, between 0 and 30. Defaults to 15.
    timeout_seconds: Option<u8>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct TaskWaitResponse {
    status: tasks::TaskStatus,
    timed_out: bool,
}

#[utoipa::path(get, path = "/api/tasks/{id}/wait", tag = "wait",
    params(("id" = String, Path, description = "task id"), TaskWaitQuery),
    responses((status = 200, body = TaskWaitResponse)))]
pub(super) async fn task_wait(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
    Query(query): Query<TaskWaitQuery>,
) -> Result<Json<TaskWaitResponse>, ApiError> {
    let seconds = query.timeout_seconds.unwrap_or(15);
    if seconds > 30 {
        return Err(ApiError::bad_request(
            "timeout_seconds must be between 0 and 30",
        ));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds.into());
    loop {
        let Json(details) = task_get_handler(
            State(state.clone()),
            Extension(actor.clone()),
            Path(id.clone()),
            Query(TaskGetQuery {
                cwd: Some(query.cwd.clone()),
                cwd_bytes: None,
                notes: false,
            }),
        )
        .await?;
        let status: tasks::TaskStatus = serde_json::from_value(details.task["status"].clone())
            .map_err(|error| ApiError::internal(format!("read task status: {error}")))?;
        if status.is_terminal() || status == tasks::TaskStatus::Blocked {
            return Ok(Json(TaskWaitResponse {
                status,
                timed_out: false,
            }));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(Json(TaskWaitResponse {
                status,
                timed_out: true,
            }));
        }
        tokio::time::sleep_until(
            deadline.min(tokio::time::Instant::now() + Duration::from_secs(1)),
        )
        .await;
    }
}
