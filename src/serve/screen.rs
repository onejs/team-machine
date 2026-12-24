use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SCREEN_SHARING_PORT: u16 = 5900;
const SCREEN_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
// the app reads these to say which of the two it was.
const CLOSE_REFUSED: u16 = 4001;
const CLOSE_UNREACHABLE: u16 = 4002;

#[derive(Deserialize)]
pub(super) struct ScreenQuery {
    machine: String,
}

/// carries a fleet mac's screen sharing connection for a device that reaches this
/// daemon but may have no route of its own to that mac. the mac still asks for its
/// account login inside the stream.
pub(super) async fn screen_ws_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(query): Query<ScreenQuery>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    let machine = cached_or_local_fleet_catalog(&state)
        .await
        .machines
        .into_iter()
        .find(|machine| machine.label == query.machine || machine.machine_id == query.machine)
        .ok_or_else(|| ApiError::not_found(format!("unknown machine `{}`", query.machine)))?;
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(machine.machine_id.as_str()),
    )?;
    let hosts = if machine.machine_id == state.machine_id.as_ref() {
        vec!["127.0.0.1".to_string()]
    } else {
        // a daemon that listens only on loopback reports no urls, but its mac still
        // answers screen sharing under its network name.
        machine
            .urls
            .iter()
            .filter_map(|url| {
                reqwest::Url::parse(url)
                    .ok()?
                    .host_str()
                    .map(str::to_string)
            })
            .chain([machine.label.clone()])
            .collect()
    };
    let shutdown = state.shutdown_rx.clone();
    Ok(ws.on_upgrade(move |socket| carry_screen(socket, machine.label, hosts, shutdown)))
}

async fn carry_screen(
    mut socket: WebSocket,
    label: String,
    hosts: Vec<String>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let stream = match connect_screen(&hosts).await {
        Ok(stream) => stream,
        Err((code, reason)) => {
            tracing::warn!(machine = %label, ?hosts, "screen sharing connect failed: {reason}");
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code,
                    // a close reason holds at most 123 bytes.
                    reason: reason.chars().take(100).collect::<String>().into(),
                })))
                .await;
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    let (mut from_mac, mut to_mac) = stream.into_split();
    let (mut to_device, mut from_device) = socket.split();
    let up = async {
        while let Some(Ok(message)) = from_device.next().await {
            match message {
                Message::Binary(bytes) => {
                    if to_mac.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    let down = async {
        let mut buffer = vec![0u8; 64 * 1024];
        while let Ok(length) = from_mac.read(&mut buffer).await {
            if length == 0
                || to_device
                    .send(Message::Binary(buffer[..length].to_vec().into()))
                    .await
                    .is_err()
            {
                break;
            }
        }
        let _ = to_device.close().await;
    };
    tokio::select! {
        () = up => {}
        () = down => {}
        _ = shutdown.wait_for(|stopping| *stopping) => {}
    }
}

/// the first address that answers wins; a refusal outranks silence, because it
/// means the mac is there with screen sharing off.
async fn connect_screen(hosts: &[String]) -> std::result::Result<TcpStream, (u16, String)> {
    let mut attempts: futures::stream::FuturesUnordered<_> = hosts
        .iter()
        .map(|host| async move {
            let host = host.trim_matches(['[', ']']);
            let connect = TcpStream::connect((host, SCREEN_SHARING_PORT));
            match tokio::time::timeout(SCREEN_CONNECT_TIMEOUT, connect).await {
                Ok(Ok(stream)) => Ok(stream),
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                    Err((CLOSE_REFUSED, "screen sharing is off".to_string()))
                }
                Ok(Err(error)) => Err((CLOSE_UNREACHABLE, error.to_string())),
                Err(_) => Err((CLOSE_UNREACHABLE, "no answer".to_string())),
            }
        })
        .collect();
    let mut failure = (CLOSE_UNREACHABLE, "no known address".to_string());
    while let Some(result) = attempts.next().await {
        match result {
            Ok(stream) => return Ok(stream),
            Err(next) if failure.0 != CLOSE_REFUSED => failure = next,
            Err(_) => {}
        }
    }
    Err(failure)
}
