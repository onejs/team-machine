use anyhow::{Context, Result, bail};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Extension, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde::Serialize;
use serde_json::{Value, json};
type JsonObject = serde_json::Map<String, Value>;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use utoipa::OpenApi;

use super::federated::DaemonClient;
use crate::authorization::{ACTOR_ID_HEADER, ACTOR_TOKEN_HEADER};
use crate::serve::{ApiDoc, ServeInfo, loopback_reachable_addr, matches_daemon_bearer};

#[derive(Clone, Serialize)]
struct Tool {
    name: &'static str,
    description: &'static str,
    #[serde(rename = "inputSchema")]
    input_schema: JsonObject,
}

pub(crate) fn run(http: Option<u16>) -> Result<i32> {
    let routes = Arc::new(routes()?);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            if let Some(port) = http {
                serve_http(routes, port).await
            } else {
                serve_stdio(routes).await
            }
        })?;
    Ok(0)
}

async fn serve_stdio(routes: Arc<Vec<Route>>) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let stdout = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let mut jobs = tokio::task::JoinSet::new();
    let mut active: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
    while let Some(line) = lines.next_line().await? {
        while let Some(result) = jobs.try_join_next() {
            match result {
                Ok(result) => result?,
                Err(error) if error.is_cancelled() => {}
                Err(error) => return Err(error.into()),
            }
        }
        active.retain(|_, handle| !handle.is_finished());
        let parsed: Result<Value, _> = serde_json::from_str(&line);
        if let Ok(message) = &parsed
            && message.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && message.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
            && message.get("id").is_none()
        {
            if let Some(id) = message.pointer("/params/requestId")
                && let Some(handle) = active.remove(&id.to_string())
            {
                handle.abort();
            }
            continue;
        }
        let request_id = parsed
            .as_ref()
            .ok()
            .and_then(|message| message.get("id"))
            .map(Value::to_string);
        let routes = Arc::clone(&routes);
        let stdout = Arc::clone(&stdout);
        let handle = jobs.spawn(async move {
            let response = match parsed {
                Ok(message) => dispatch(&routes, None, message).await,
                Err(_) => Some(rpc_error(Value::Null, -32700, "Parse error")),
            };
            if let Some(response) = response {
                let mut output = serde_json::to_vec(&response)?;
                output.push(b'\n');
                let mut stdout = stdout.lock().await;
                stdout.write_all(&output).await?;
                stdout.flush().await?;
            }
            Ok::<(), anyhow::Error>(())
        });
        if let Some(id) = request_id {
            active.insert(id, handle);
        }
    }
    while let Some(result) = jobs.join_next().await {
        match result {
            Ok(result) => result?,
            Err(error) if error.is_cancelled() => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[derive(Clone)]
struct HttpState {
    routes: Arc<Vec<Route>>,
    client: reqwest::Client,
}

async fn serve_http(routes: Arc<Vec<Route>>, port: u16) -> Result<()> {
    if ServeInfo::load()?.token.is_none() {
        bail!("MCP over HTTP requires the local daemon to have a bearer token");
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(45))
        .build()?;
    let app = axum::Router::new()
        .route("/mcp", post(http_request))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .with_state(HttpState { routes, client })
        .layer(middleware::from_fn(authenticate_http));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    eprintln!(
        "Team Machine MCP listening at http://{}/mcp",
        listener.local_addr()?
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[derive(Clone)]
struct HttpCaller {
    daemon: SocketAddr,
    headers: HeaderMap,
}

fn safe_http_origin(headers: &HeaderMap) -> bool {
    if headers.contains_key(header::ORIGIN) {
        return false;
    }
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<axum::http::uri::Authority>().ok())
        .is_some_and(|host| {
            matches!(
                host.host().to_ascii_lowercase().as_str(),
                "localhost" | "127.0.0.1" | "[::1]" | "::1"
            )
        })
}

async fn authenticate_http(mut request: Request, next: Next) -> Response {
    if !safe_http_origin(request.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(info) = ServeInfo::load() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "local daemon is unavailable",
        )
            .into_response();
    };
    if !matches_daemon_bearer(info.token.as_deref(), request.headers()) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    let Ok(daemon) = info.addr.parse::<SocketAddr>() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "invalid local daemon address",
        )
            .into_response();
    };
    let mut headers = HeaderMap::new();
    for name in [
        header::AUTHORIZATION.as_str(),
        ACTOR_ID_HEADER,
        ACTOR_TOKEN_HEADER,
    ] {
        for value in request.headers().get_all(name) {
            headers.append(name, value.clone());
        }
    }
    request.extensions_mut().insert(HttpCaller {
        daemon: loopback_reachable_addr(daemon),
        headers,
    });
    next.run(request).await
}

async fn http_request(
    State(state): State<HttpState>,
    Extension(caller): Extension<HttpCaller>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let accepted = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|entry| {
            let mut parts = entry.split(';');
            let media = parts.next()?.trim();
            let disabled = parts.any(|p| {
                p.trim()
                    .strip_prefix("q=")
                    .and_then(|v| v.parse::<f32>().ok())
                    == Some(0.0)
            });
            (!disabled).then_some(media)
        })
        .collect::<Vec<_>>();
    if !["application/json", "text/event-stream"]
        .iter()
        .all(|expected| accepted.iter().any(|v| v.eq_ignore_ascii_case(expected)))
    {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    if let Some(version) = headers.get("mcp-protocol-version")
        && !version
            .to_str()
            .ok()
            .is_some_and(|v| ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"].contains(&v))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(rpc_error(Value::Null, -32700, "Parse error")),
            )
                .into_response();
        }
    };
    if message.get("method").and_then(Value::as_str) == Some("initialize")
        && let Some(header_version) = headers
            .get("mcp-protocol-version")
            .and_then(|v| v.to_str().ok())
        && message
            .pointer("/params/protocolVersion")
            .and_then(Value::as_str)
            != Some(header_version)
    {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(rpc_error(
                message.get("id").cloned().unwrap_or(Value::Null),
                -32600,
                "Protocol version mismatch",
            )),
        )
            .into_response();
    }
    match dispatch(&state.routes, Some((&state.client, &caller)), message).await {
        Some(value) if value.pointer("/error/code").and_then(Value::as_i64) == Some(-32600) => {
            (StatusCode::BAD_REQUEST, axum::Json(value)).into_response()
        }
        Some(value) => axum::Json(value).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code, "message":message}})
}

async fn dispatch(
    routes: &[Route],
    http: Option<(&reqwest::Client, &HttpCaller)>,
    message: Value,
) -> Option<Value> {
    let Some(object) = message.as_object() else {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    };
    let id = object.get("id").cloned();
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || !object.get("method").is_some_and(Value::is_string)
        || id
            .as_ref()
            .is_some_and(|v| !(v.is_string() || v.is_number() || v.is_null()))
    {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let method = object["method"].as_str().unwrap_or_default();
    let id = id?;
    if object
        .get("params")
        .is_some_and(|params| !params.is_null() && !params.is_object())
    {
        return Some(rpc_error(id, -32602, "params must be an object"));
    }
    let params = object.get("params").and_then(Value::as_object);
    let result = match method {
        "initialize" => {
            let Some(requested) = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str)
            else {
                return Some(rpc_error(id, -32602, "missing protocol version"));
            };
            let version =
                if ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"].contains(&requested) {
                    requested
                } else {
                    "2025-11-25"
                };
            json!({"protocolVersion": version, "capabilities":{"tools":{}}, "serverInfo":{"name":"team-machine", "version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        "tools/list" => {
            json!({"tools": routes.iter().map(|route| &route.tool).collect::<Vec<_>>()})
        }
        "tools/call" => {
            let Some(name) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
                return Some(rpc_error(id, -32602, "missing tool name"));
            };
            let Some(route) = routes.iter().find(|route| route.tool.name == name) else {
                return Some(rpc_error(id, -32602, "unknown Team Machine tool"));
            };
            let args = match params.and_then(|p| p.get("arguments")) {
                None => JsonObject::new(),
                Some(Value::Object(map)) => map.clone(),
                Some(_) => return Some(rpc_error(id, -32602, "arguments must be an object")),
            };
            let call = match route.request(args) {
                Ok(call) => call,
                Err(error) => return Some(rpc_error(id, -32602, &error.to_string())),
            };
            let outcome = if let Some((client, caller)) = http {
                call.http(client, caller).await
            } else {
                match tokio::task::spawn_blocking(move || call.cli()).await {
                    Ok(value) => value,
                    Err(error) => return Some(rpc_error(id, -32603, &error.to_string())),
                }
            };
            match outcome {
                Ok(value) => {
                    let structured = json!({"result":value});
                    json!({"content":[{"type":"text","text":structured.to_string()}], "structuredContent":structured, "isError":false})
                }
                Err(error) => {
                    json!({"content":[{"type":"text","text":format!("{error:#}")}], "isError":true})
                }
            }
        }
        _ => return Some(rpc_error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0", "id":id, "result":result}))
}

struct DaemonRequest {
    path: String,
    body: Option<JsonObject>,
}

impl DaemonRequest {
    fn cli(self) -> Result<Value> {
        let client = DaemonClient::load()?;
        if let Some(body) = self.body {
            client.post_json(&self.path, &body)
        } else {
            client.get_json(&self.path)
        }
    }

    async fn http(self, client: &reqwest::Client, caller: &HttpCaller) -> Result<Value> {
        let method = if self.body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let mut request = client
            .request(method, format!("http://{}{}", caller.daemon, self.path))
            .headers(caller.headers.clone());
        if let Some(body) = self.body {
            request = request.json(&body);
        }
        let response = request.send().await.context("call the local daemon")?;
        let status = response.status();
        if status.is_success() {
            return response
                .json()
                .await
                .context("decode the local daemon response");
        }
        let body = response.text().await.unwrap_or_default();
        if let Some(error) = crate::fleet::decode_error_envelope(body.as_bytes()) {
            return Err(error.into());
        }
        let message = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|body| body.get("error")?.as_str().map(str::to_owned))
            .unwrap_or(body);
        bail!("daemon HTTP {status}: {message}")
    }
}

struct Route {
    tool: Tool,
    path: &'static str,
    read: bool,
    has_id: bool,
}

impl Route {
    fn request(&self, mut args: JsonObject) -> Result<DaemonRequest> {
        let properties = self.tool.input_schema["properties"]
            .as_object()
            .context("missing tool schema properties")?;
        if let Some(unknown) = args.keys().find(|key| !properties.contains_key(*key)) {
            bail!("unknown argument {unknown}");
        }
        let path = if self.has_id {
            let id = args
                .remove("id")
                .and_then(|id| id.as_str().map(str::to_owned))
                .filter(|id| !id.is_empty() && id != "." && id != "..")
                .context("expected a session or task id")?;
            let id = crate::url_encoding::encode(&id, false);
            self.path.replace("{id}", &id)
        } else {
            self.path.to_owned()
        };
        if !self.read {
            return Ok(DaemonRequest {
                path,
                body: Some(args),
            });
        }

        let mut url = reqwest::Url::parse(&format!("http://localhost{path}"))?;
        for (key, value) in args {
            match value {
                Value::Null => {}
                Value::String(value) => {
                    url.query_pairs_mut().append_pair(&key, &value);
                }
                Value::Bool(_) | Value::Number(_) => {
                    url.query_pairs_mut().append_pair(&key, &value.to_string());
                }
                _ => bail!("expected a scalar argument for {key}"),
            }
        }
        let mut path = url.path().to_owned();
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        Ok(DaemonRequest { path, body: None })
    }
}

fn routes() -> Result<Vec<Route>> {
    let doc = serde_json::to_value(ApiDoc::openapi())?;
    let entries = [
        (
            "sessions_list",
            "List Team Machine sessions.",
            "get",
            "/api/sessions",
            &[
                "scope",
                "all",
                "ended",
                "kind",
                "recent_exited",
                "recent_exited_since_ms",
            ][..],
        ),
        (
            "sessions_show",
            "Read one session by id or slug.",
            "get",
            "/api/sessions/{id}",
            &[],
        ),
        (
            "sessions_send",
            "Send a message to a session and return its delivery receipt.",
            "post",
            "/api/sessions/{id}/send",
            &[
                "text",
                "enter",
                "source_session",
                "client_message_id",
                "priority",
                "wake_cold",
                "hold",
            ],
        ),
        (
            "sessions_answer",
            "Answer a session question using text, a zero-based option index, or an exact option label.",
            "post",
            "/api/sessions/{id}/answer",
            &["text", "option_index", "option_label", "enter"],
        ),
        (
            "share_list",
            "List the daemon's share catalog.",
            "get",
            "/api/share",
            &[],
        ),
        (
            "share_url",
            "Post a reachable HTTP(S) link from a session on this daemon.",
            "post",
            "/api/share",
            &["session", "url", "title", "message"],
        ),
        (
            "inbox_list",
            "List inbox threads on this daemon.",
            "get",
            "/api/inbox",
            &["unread", "kind", "thread"],
        ),
        (
            "inbox_answer",
            "Answer an inbox question using text or a zero-based option index.",
            "post",
            "/api/inbox/answer",
            &["id", "text", "optionIndex"],
        ),
        (
            "tasks_list",
            "List daemon tasks, with optional exact filters.",
            "get",
            "/api/tasks",
            &["id", "title", "label", "open"],
        ),
        (
            "tasks_show",
            "Read a task using a working directory on the daemon host to find its lane.",
            "get",
            "/api/tasks/{id}",
            &["cwd"],
        ),
        (
            "tasks_create",
            "Create a task in a project or the global lane.",
            "post",
            "/api/tasks",
            &[
                "title",
                "body",
                "status",
                "assignees",
                "labels",
                "priority",
                "placement",
                "parent_id",
                "blocked_by",
                "cwd",
                "project",
                "global",
                "request_id",
            ],
        ),
        (
            "tasks_update",
            "Update an existing task. Supply cwd to use the caller's project lane.",
            "post",
            "/api/tasks/{id}",
            &[
                "title",
                "body",
                "status",
                "labels",
                "assignees",
                "blocked_by",
                "cwd",
                "request_id",
                "priority",
                "parent_id",
                "claim",
                "release",
                "append",
                "note",
                "unassign",
                "remove_labels",
                "remove_blockers",
                "owner_status",
                "placement",
            ],
        ),
        (
            "wait_open",
            "Check whether a session has an open wait and whether its owner answered.",
            "get",
            "/api/fleet/waits-open",
            &["session"],
        ),
        (
            "wait_task",
            "Wait up to 30 seconds for a task to be blocked, done, or canceled.",
            "get",
            "/api/tasks/{id}/wait",
            &["cwd", "timeout_seconds"],
        ),
    ];
    entries.into_iter().map(|(name, description, method, path, fields)| {
        let has_id = path.contains("{id}");
        let read = method == "get";
        let operation = &doc["paths"][path][method];
        anyhow::ensure!(operation.is_object(), "missing daemon schema for {method} {path}");
        let mut input = json!({ "type": "object", "properties": {}, "additionalProperties": false, "required": [] });
        let mut required = Vec::new();
        if has_id {
            input["properties"]["id"] = json!({ "type": "string", "description": "Session or task id" });
            required.push("id");
        }
        if read {
            for field in fields {
                let param = operation["parameters"].as_array().and_then(|params| {
                    params.iter().find(|param| param["in"] == "query" && param["name"] == *field)
                }).with_context(|| format!("missing {field} query schema for {name}"))?;
                let mut schema = inline_schema(&doc, &param["schema"])?;
                if let Some(description) = param.get("description") {
                    schema["description"] = description.clone();
                }
                input["properties"][*field] = schema;
                if param["required"] == true || *field == "cwd" {
                    required.push(field);
                }
            }
        } else {
            let body = &operation["requestBody"]["content"]["application/json"]["schema"];
            let body = if let Some(reference) = body["$ref"].as_str() {
                doc.pointer(reference.strip_prefix('#').context("external daemon schema reference")?)
                    .context("unresolved daemon request body")?
            } else {
                body
            };
            for field in fields {
                let property = body["properties"].get(field).with_context(|| format!("missing {field} body schema for {name}"))?;
                input["properties"][*field] = inline_schema(&doc, property)?;
                if body["required"].as_array().is_some_and(|items| items.iter().any(|item| item == *field)) {
                    required.push(field);
                }
            }
        }
        input["required"] = json!(required);
        Ok(Route {
            tool: Tool { name, description, input_schema: input.as_object().context("expected tool input schema object")?.clone() },
            path, read, has_id,
        })
    }).collect()
}

fn inline_schema(doc: &Value, schema: &Value) -> Result<Value> {
    match schema {
        Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
                let path = reference
                    .strip_prefix('#')
                    .context("external daemon schema reference")?;
                let target = doc
                    .pointer(path)
                    .context("unresolved daemon schema reference")?;
                return inline_schema(doc, target);
            }
            let mut result = JsonObject::new();
            for (key, value) in object {
                result.insert(key.clone(), inline_schema(doc, value)?);
            }
            Ok(Value::Object(result))
        }
        Value::Array(items) => Ok(Value::Array(
            items
                .iter()
                .map(|item| inline_schema(doc, item))
                .collect::<Result<_>>()?,
        )),
        value => Ok(value.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_rejects_browser_origins_and_non_loopback_hosts() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "localhost:7777".parse().unwrap());
        assert!(safe_http_origin(&headers));
        headers.insert(header::ORIGIN, "http://localhost:7777".parse().unwrap());
        assert!(!safe_http_origin(&headers));
        headers.remove(header::ORIGIN);
        headers.insert(header::HOST, "localhost.evil.example:7777".parse().unwrap());
        assert!(!safe_http_origin(&headers));
        headers.remove(header::HOST);
        assert!(!safe_http_origin(&headers));
    }

    #[tokio::test]
    async fn json_rpc_handshake_and_tool_discovery() {
        let routes = routes().unwrap();
        let initialized = dispatch(&routes, None, json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":"2025-06-18", "capabilities":{}, "clientInfo":{"name":"test", "version":"1"}}})).await.unwrap();
        assert_eq!(initialized["id"], 1);
        assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(initialized["result"]["serverInfo"]["name"], "team-machine");
        assert!(
            dispatch(
                &routes,
                None,
                json!({"jsonrpc":"2.0", "method":"notifications/initialized"})
            )
            .await
            .is_none()
        );
        let tools = dispatch(
            &routes,
            None,
            json!({"jsonrpc":"2.0", "id":"list", "method":"tools/list"}),
        )
        .await
        .unwrap();
        let items = tools["result"]["tools"].as_array().unwrap();
        let show = items
            .iter()
            .find(|tool| tool["name"] == "sessions_show")
            .unwrap();
        assert_eq!(show["inputSchema"]["type"], "object");
        assert!(
            show["inputSchema"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("id"))
        );
        let invalid = dispatch(&routes, None, json!({"jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{"name":"sessions_show", "arguments":{"id":".."}}})).await.unwrap();
        assert_eq!(invalid["error"]["code"], -32602);
        let ping = dispatch(
            &routes,
            None,
            json!({"jsonrpc":"2.0", "id":4, "method":"ping", "params":null}),
        )
        .await
        .unwrap();
        assert_eq!(ping["result"], json!({}));
        let missing = dispatch(
            &routes,
            None,
            json!({"jsonrpc":"2.0", "id":3, "method":"unknown"}),
        )
        .await
        .unwrap();
        assert_eq!(missing["error"]["code"], -32601);
    }
}
