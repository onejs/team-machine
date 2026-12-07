use super::*;

// --- /server-tunnel --------------------------------------------------------

pub(super) async fn server_tunnel_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    Ok(ws.on_upgrade(move |socket| server_tunnel_connection(state, actor, socket)))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum TunnelClientFrame {
    Open {
        stream_id: String,
        #[serde(default)]
        machine_id: Option<String>,
        server_id: String,
        request: TunnelOpenRequest,
    },
    Data {
        stream_id: String,
        bytes_b64: String,
    },
    End {
        stream_id: String,
    },
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct TunnelOpenRequest {
    pub(super) method: String,
    pub(super) path: String,
    #[serde(default)]
    pub(super) headers: HashMap<String, String>,
    #[serde(default)]
    pub(super) body_b64: Option<String>,
    #[serde(default)]
    pub(super) websocket: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum TunnelServerFrame {
    #[serde(rename = "server.headers")]
    Headers {
        stream_id: String,
        status: u16,
        headers: HashMap<String, String>,
    },
    #[serde(rename = "server.data")]
    Data {
        stream_id: String,
        bytes_b64: String,
    },
    #[serde(rename = "server.end")]
    End { stream_id: String },
    #[serde(rename = "server.error")]
    Error { stream_id: String, message: String },
}

enum TunnelStreamCommand {
    Data(Vec<u8>),
    End,
}

struct TunnelStream {
    tx: mpsc::Sender<TunnelStreamCommand>,
    handle: tokio::task::JoinHandle<()>,
}

async fn server_tunnel_connection(
    state: AppState,
    mut actor: crate::authorization::Actor,
    socket: WebSocket,
) {
    let (mut sender, mut receiver) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<TunnelServerFrame>(256);
    let mut writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            let Ok(text) = serde_json::to_string(&frame) else {
                continue;
            };
            if sender.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    let mut streams: HashMap<String, TunnelStream> = HashMap::new();
    let mut shutdown_rx = state.shutdown_rx.clone();
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let msg = tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            msg = receiver.next() => match msg {
                Some(Ok(msg)) => msg,
                _ => break,
            },
        };
        let text = match msg {
            Message::Text(text) => text,
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) | Message::Binary(_) => continue,
        };
        let frame = match serde_json::from_str::<TunnelClientFrame>(&text) {
            Ok(frame) => frame,
            Err(err) => {
                let _ = out_tx
                    .send(TunnelServerFrame::Error {
                        stream_id: "".to_string(),
                        message: format!("bad tunnel frame: {err}"),
                    })
                    .await;
                continue;
            }
        };

        // reap ws streams whose upstream already closed (the spawned task
        // finished without a client `End`). otherwise dead entries grow
        // unbounded over a long-lived tunnel and block `stream_id` reuse.
        streams.retain(|_, stream| !stream.handle.is_finished());

        match frame {
            TunnelClientFrame::Open {
                stream_id,
                machine_id,
                server_id,
                request,
            } => {
                if streams.contains_key(&stream_id) {
                    send_tunnel_error(&out_tx, &stream_id, "stream already open").await;
                    continue;
                }
                let server =
                    match resolve_tunnel_server(&state, machine_id.as_deref(), &server_id).await {
                        Ok(server) => server,
                        Err(message) => {
                            send_tunnel_error(&out_tx, &stream_id, &message).await;
                            continue;
                        }
                    };
                actor = match authorize_tunnel_open(&state, &actor, &server) {
                    Ok(actor) => actor,
                    Err(message) => {
                        send_tunnel_error(&out_tx, &stream_id, &message).await;
                        continue;
                    }
                };
                if request.is_websocket() {
                    let (tx, rx) = mpsc::channel(64);
                    let handle = tokio::spawn(run_tunnel_websocket(
                        stream_id.clone(),
                        server,
                        request,
                        out_tx.clone(),
                        rx,
                    ));
                    streams.insert(stream_id, TunnelStream { tx, handle });
                } else {
                    tokio::spawn(run_tunnel_http(stream_id, server, request, out_tx.clone()));
                }
            }
            TunnelClientFrame::Data {
                stream_id,
                bytes_b64,
            } => {
                let bytes = match base64_decode(&bytes_b64) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        send_tunnel_error(&out_tx, &stream_id, &format!("{err:#}")).await;
                        continue;
                    }
                };
                if let Some(stream) = streams.get(&stream_id) {
                    if stream
                        .tx
                        .send(TunnelStreamCommand::Data(bytes))
                        .await
                        .is_err()
                    {
                        streams.remove(&stream_id);
                    }
                } else {
                    send_tunnel_error(&out_tx, &stream_id, "unknown streaming tunnel").await;
                }
            }
            TunnelClientFrame::End { stream_id } => {
                if let Some(stream) = streams.remove(&stream_id) {
                    let _ = stream.tx.send(TunnelStreamCommand::End).await;
                }
            }
        }
    }

    for (_, stream) in streams {
        stream.handle.abort();
    }
    drop(out_tx);
    if tokio::time::timeout(Duration::from_millis(500), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
    }
}

fn tunnel_server_resource(
    state: &AppState,
    server: &LocalServerRecord,
) -> std::result::Result<crate::authorization::Resource, String> {
    let Some(project_id) = server.project_id.clone() else {
        return Err(format!(
            "local server `{}` has no authoritative project",
            server.server_id
        ));
    };
    Ok(crate::authorization::Resource::project(
        project_id,
        Some(state.machine_id.to_string()),
    ))
}

pub(super) fn authorize_tunnel_open(
    state: &AppState,
    actor: &crate::authorization::Actor,
    server: &LocalServerRecord,
) -> std::result::Result<crate::authorization::Actor, String> {
    let actor = refresh_long_lived_principal(actor).map_err(|error| error.message)?;
    let resource = tunnel_server_resource(state, server)?;
    crate::authorization::enforce(
        &actor,
        crate::authorization::Action::WorkspaceRead,
        &resource,
        crate::session::now_ms(),
    )
    .map_err(|decision| format!("authorization denied: {}", decision.reason))?;
    Ok(actor)
}

impl TunnelOpenRequest {
    fn is_websocket(&self) -> bool {
        self.websocket
            || self.headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("upgrade") && value.eq_ignore_ascii_case("websocket")
            })
    }
}

async fn resolve_tunnel_server(
    state: &AppState,
    machine_id: Option<&str>,
    server_id: &str,
) -> std::result::Result<LocalServerRecord, String> {
    if server_id.trim().is_empty() {
        return Err("server_id must not be empty".to_string());
    }
    if let Some(machine_id) = machine_id
        && machine_id != state.machine_id.as_ref()
    {
        return Err("remote-machine server tunnels are not implemented yet".to_string());
    }
    state
        .local_servers
        .read()
        .await
        .iter()
        .find(|server| server.server_id == server_id)
        .cloned()
        .ok_or_else(|| format!("unknown local server `{server_id}`"))
}

async fn run_tunnel_http(
    stream_id: String,
    server: LocalServerRecord,
    request: TunnelOpenRequest,
    out_tx: mpsc::Sender<TunnelServerFrame>,
) {
    if let Err(err) = run_tunnel_http_inner(&stream_id, &server, request, &out_tx).await {
        send_tunnel_error(&out_tx, &stream_id, &format!("{err:#}")).await;
    }
}

/// One client for every tunneled HTTP request: building one walks the OS TLS
/// trust store, which cost each proxied request about 250ms of CPU.
fn tunnel_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new)
}

async fn run_tunnel_http_inner(
    stream_id: &str,
    server: &LocalServerRecord,
    request: TunnelOpenRequest,
    out_tx: &mpsc::Sender<TunnelServerFrame>,
) -> Result<()> {
    let url = tunnel_http_url(server, &request.path)?;
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .with_context(|| format!("invalid HTTP method `{}`", request.method))?;
    let mut builder = tunnel_http_client().request(method, url);
    for (name, value) in request.headers {
        if should_skip_tunnel_header(&name) {
            continue;
        }
        builder = builder.header(name, value);
    }
    if let Some(body_b64) = request.body_b64 {
        builder = builder.body(base64_decode(&body_b64)?);
    }

    let response = builder
        .send()
        .await
        .context("upstream HTTP request failed")?;
    let status = response.status().as_u16();
    let headers = response_headers(response.headers());
    out_tx
        .send(TunnelServerFrame::Headers {
            stream_id: stream_id.to_string(),
            status,
            headers,
        })
        .await
        .ok();

    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.context("reading upstream response body")?;
        if out_tx
            .send(TunnelServerFrame::Data {
                stream_id: stream_id.to_string(),
                bytes_b64: base64_encode(&chunk),
            })
            .await
            .is_err()
        {
            return Ok(());
        }
    }
    out_tx
        .send(TunnelServerFrame::End {
            stream_id: stream_id.to_string(),
        })
        .await
        .ok();
    Ok(())
}

async fn run_tunnel_websocket(
    stream_id: String,
    server: LocalServerRecord,
    request: TunnelOpenRequest,
    out_tx: mpsc::Sender<TunnelServerFrame>,
    mut rx: mpsc::Receiver<TunnelStreamCommand>,
) {
    if let Err(err) =
        run_tunnel_websocket_inner(&stream_id, &server, request, &out_tx, &mut rx).await
    {
        send_tunnel_error(&out_tx, &stream_id, &format!("{err:#}")).await;
    }
}

async fn run_tunnel_websocket_inner(
    stream_id: &str,
    server: &LocalServerRecord,
    request: TunnelOpenRequest,
    out_tx: &mpsc::Sender<TunnelServerFrame>,
    rx: &mut mpsc::Receiver<TunnelStreamCommand>,
) -> Result<()> {
    let url = tunnel_ws_url(server, &request.path)?;
    let (ws, response) = tokio_tungstenite::connect_async(url)
        .await
        .context("upstream websocket connect failed")?;
    out_tx
        .send(TunnelServerFrame::Headers {
            stream_id: stream_id.to_string(),
            status: response.status().as_u16(),
            headers: response_headers(response.headers()),
        })
        .await
        .ok();

    let (mut ws_tx, mut ws_rx) = ws.split();
    loop {
        tokio::select! {
            command = rx.recv() => {
                match command {
                    Some(TunnelStreamCommand::Data(bytes)) => {
                        if ws_tx.send(TungMessage::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(TunnelStreamCommand::End) | None => {
                        let _ = ws_tx.send(TungMessage::Close(None)).await;
                        break;
                    }
                }
            }
            message = ws_rx.next() => {
                match message {
                    Some(Ok(TungMessage::Text(text))) => {
                        if out_tx.send(TunnelServerFrame::Data {
                            stream_id: stream_id.to_string(),
                            bytes_b64: base64_encode(text.as_bytes()),
                        }).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungMessage::Binary(bytes))) => {
                        if out_tx.send(TunnelServerFrame::Data {
                            stream_id: stream_id.to_string(),
                            bytes_b64: base64_encode(&bytes),
                        }).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungMessage::Close(_))) | None => break,
                    Some(Ok(TungMessage::Ping(p))) => {
                        let _ = ws_tx.send(TungMessage::Pong(p)).await;
                    }
                    Some(Ok(TungMessage::Pong(_))) | Some(Ok(TungMessage::Frame(_))) => {}
                    Some(Err(err)) => return Err(err).context("upstream websocket read failed"),
                }
            }
        }
    }

    out_tx
        .send(TunnelServerFrame::End {
            stream_id: stream_id.to_string(),
        })
        .await
        .ok();
    Ok(())
}

fn tunnel_http_url(server: &LocalServerRecord, path: &str) -> Result<String> {
    if !path.starts_with('/') {
        bail!("tunnel request path must be origin-form, beginning with `/`");
    }
    Ok(format!(
        "{}://{}:{}{}",
        server.scheme, server.host, server.port, path
    ))
}

fn tunnel_ws_url(server: &LocalServerRecord, path: &str) -> Result<String> {
    let http = tunnel_http_url(server, path)?;
    Ok(if http.starts_with("https://") {
        http.replacen("https://", "wss://", 1)
    } else {
        http.replacen("http://", "ws://", 1)
    })
}

pub(super) fn should_skip_tunnel_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "content-length"
            | "proxy-connection"
            | "te"
            | "transfer-encoding"
            | "upgrade"
    )
}

pub(super) fn response_headers(headers: &reqwest::header::HeaderMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (name, value) in headers {
        let Ok(value) = value.to_str() else {
            continue;
        };
        out.entry(name.as_str().to_ascii_lowercase())
            .and_modify(|current: &mut String| {
                current.push_str(", ");
                current.push_str(value);
            })
            .or_insert_with(|| value.to_string());
    }
    out
}

async fn send_tunnel_error(
    out_tx: &mpsc::Sender<TunnelServerFrame>,
    stream_id: &str,
    message: &str,
) {
    out_tx
        .send(TunnelServerFrame::Error {
            stream_id: stream_id.to_string(),
            message: message.to_string(),
        })
        .await
        .ok();
}
