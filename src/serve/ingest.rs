use super::*;

#[derive(Deserialize)]
pub(super) struct AppFeedbackUpload {
    pub(super) report: crate::commands::app_feedback::Report,
    screenshot: Option<String>,
}

pub(super) async fn app_feedback_ingest_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<AppFeedbackUpload>,
) -> Result<axum::Json<Json>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::ServiceRegister,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    body.report
        .validate()
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let screenshot = body
        .screenshot
        .as_deref()
        .map(|encoded| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| ApiError::bad_request("invalid screenshot base64"))?;
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(ApiError::bad_request("screenshot must be a PNG"));
            }
            Ok(bytes)
        })
        .transpose()?;
    let report = body.report;
    let id = report.id.clone();
    let target = Config::load()
        .map_err(|e| ApiError::internal(format!("load config: {e:#}")))?
        .daemon
        .app_feedback_notify;
    let path = tokio::task::spawn_blocking(move || {
        crate::commands::app_feedback::store(&report, screenshot.as_deref(), target.as_deref())
    })
    .await
    .map_err(|e| ApiError::internal(format!("join: {e}")))?
    .map_err(|e| ApiError::internal(format!("store app feedback: {e:#}")))?;
    Ok(axum::Json(serde_json::json!({"id": id, "path": path})))
}

// --- POST /api/device-logs -------------------------------------------------
//
// A paired phone ships its durable on-device diagnostics backlog here the next
// time it reaches the daemon (usually back on LAN). We append it verbatim under
// `~/.team-machine/logs/device-logs/<device>.jsonl` so an away-from-home connection failure
// the phone couldn't report live is readable after the fact. Token-gated by the
// auth middleware, so only a paired client can write.

const DEVICE_LOG_MAX_EVENTS: usize = 2000;
const DEVICE_LOG_MAX_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const DEVICE_LOG_MAX_BACKUPS: usize = 8;
pub(super) const DEVICE_LOG_BODY_LIMIT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, utoipa::ToSchema)]
pub(super) struct DeviceLogUpload {
    #[serde(default)]
    pub(super) device: DeviceLogDevice,
    #[serde(default)]
    pub(super) events: Vec<serde_json::Value>,
}

#[derive(Serialize, Deserialize, Clone, Default, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeviceLogDevice {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) platform: Option<String>,
    #[serde(default)]
    pub(super) os_version: Option<String>,
    #[serde(default)]
    pub(super) app_version: Option<String>,
    #[serde(default)]
    pub(super) channel: Option<String>,
    #[serde(default)]
    pub(super) update_id: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct DeviceLogAck {
    pub(super) accepted: usize,
    pub(super) device: String,
}

/// Reduce an uploaded device id to a safe filename component (opaque hex from the
/// client). Anything else is dropped; an empty/garbled id lands under `unknown`.
pub(super) fn sanitize_device_key(id: Option<&str>) -> String {
    let mut out = String::new();
    for ch in id.unwrap_or("").trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        }
        if out.len() >= 64 {
            break;
        }
    }
    if out.is_empty() {
        "unknown".to_string()
    } else {
        out
    }
}

pub(super) fn device_log_backup_path(path: &std::path::Path, index: usize) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    std::path::PathBuf::from(name)
}

fn rotate_device_log_if_needed(path: &std::path::Path, max_bytes: u64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() <= max_bytes {
        return;
    }
    // keep `.1` (newest) through `.8` (oldest), dropping the oldest backup on each rotation.
    let _ = std::fs::remove_file(device_log_backup_path(path, DEVICE_LOG_MAX_BACKUPS));
    for idx in (1..DEVICE_LOG_MAX_BACKUPS).rev() {
        let _ = std::fs::rename(
            device_log_backup_path(path, idx),
            device_log_backup_path(path, idx + 1),
        );
    }
    let _ = std::fs::rename(path, device_log_backup_path(path, 1));
}

pub(super) fn write_device_log(device_key: &str, body: &DeviceLogUpload) -> anyhow::Result<()> {
    write_device_log_with_max_bytes(device_key, body, DEVICE_LOG_MAX_BYTES)
}

pub(super) fn write_device_log_with_max_bytes(
    device_key: &str,
    body: &DeviceLogUpload,
    max_bytes: u64,
) -> anyhow::Result<()> {
    use std::io::Write;
    let path = crate::paths::device_log_path(device_key)?;
    rotate_device_log_if_needed(&path, max_bytes);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    // one batch header carries device identity + receive time, then the events
    // verbatim (already redacted client-side).
    let header = serde_json::json!({
        "__batch": true,
        "received_at_ms": crate::events::now_ms(),
        "device": {
            "id": device_key,
            "platform": body.device.platform,
            "osVersion": body.device.os_version,
            "appVersion": body.device.app_version,
            "channel": body.device.channel,
            "updateId": body.device.update_id,
        },
        "count": body.events.len(),
    });
    writeln!(file, "{}", serde_json::to_string(&header)?)?;
    for event in &body.events {
        writeln!(file, "{}", serde_json::to_string(event)?)?;
    }
    Ok(())
}

pub(super) async fn device_logs_ingest_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::Json(body): axum::Json<DeviceLogUpload>,
) -> Result<axum::Json<DeviceLogAck>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::ServiceRegister,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    if body.events.is_empty() {
        return Err(ApiError::bad_request("events must not be empty"));
    }
    if body.events.len() > DEVICE_LOG_MAX_EVENTS {
        return Err(ApiError::bad_request("too many events in one upload"));
    }
    let device_key = sanitize_device_key(body.device.id.as_deref());
    let count = body.events.len();
    let key_for_write = device_key.clone();
    tokio::task::spawn_blocking(move || write_device_log(&key_for_write, &body))
        .await
        .map_err(|e| ApiError::internal(format!("join: {e}")))?
        .map_err(|e| ApiError::internal(format!("write device log: {e:#}")))?;

    Ok(axum::Json(DeviceLogAck {
        accepted: count,
        device: device_key,
    }))
}
