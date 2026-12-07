// native sync engine embedded in the daemon: SQLite in-process, with no
// sidecar or supervisor.

pub mod bootstrap;
#[cfg(test)]
mod bootstrap_tests;
pub(crate) mod machine_resources;
pub mod mutation;
mod schema;
#[cfg(test)]
mod tests;
pub mod writer;
#[cfg(test)]
mod writer_tests;

/// The one namespace the daemon keeps. Team Machine has a single machine-local
/// data set, so namespace multiplexing (which the engine supports for
/// multi-tenant hosts) buys nothing here and would split reads across stores.
pub const NAMESPACE: &str = "zero";

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::{Value, json};
use sync_core::{MutateError, SqlValue, Tables, WireValue};
use sync_native::{AuthClaims, AuthError, SyncNativeConfig, SyncNativeHost};
use tower::ServiceExt;
use tower_http::compression::CompressionLayer;

const INTERNAL_SYNC_AUTH_HEADER: &str = "x-team-machine-sync-auth";
const INTERNAL_SYNC_USER_ID: &str = "team-machine";
const MUTATION_ACTOR_NONCE_FIELD: &str = "__team_machine_sync_actor";
type MutationActors = Arc<Mutex<std::collections::BTreeMap<String, crate::authorization::Actor>>>;

const SLOW_STATEMENT: std::time::Duration = std::time::Duration::from_millis(500);

/// Ceiling on one admin/sql response. The response is produced in-process by
/// our own engine, so this is a bound on how much a single read is allowed to
/// materialize, not a wire limit.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PUSH_BYTES: usize = 2 * 1024 * 1024;
const RETAIN_CHANGES: i64 = 262_144;

/// An embedded sync host: the SQLite stores, the engine, and the one seam
/// through which the daemon writes to them.
pub struct SyncEngine {
    router: Router,
    public_router: Router,
    admin_token: String,
    health_cookie: tokio::sync::Mutex<Value>,
}

#[derive(Clone)]
struct PublicSync {
    router: Router,
    trigger: mutation::MutationTrigger,
    mutation_actors: MutationActors,
}

impl SyncEngine {
    /// Open the engine over `data_dir`, which holds one `<namespace>.sqlite`
    /// per namespace.
    #[cfg(test)]
    pub fn open(data_dir: PathBuf) -> anyhow::Result<Self> {
        Self::open_with_trigger(
            data_dir,
            Arc::new(|_, _| Err("sync mutations are not connected".into())),
        )
    }

    pub fn open_with_trigger(
        data_dir: PathBuf,
        trigger: mutation::MutationTrigger,
    ) -> anyhow::Result<Self> {
        Self::open_with_schema_and_trigger(data_dir, schema::parse().map_err(err)?, trigger)
    }

    fn open_with_schema_and_trigger(
        data_dir: PathBuf,
        zero_schema: Value,
        trigger: mutation::MutationTrigger,
    ) -> anyhow::Result<Self> {
        let tables = Tables::from_zero_schema(&zero_schema).map_err(err)?;
        let mutation_actors: MutationActors = Arc::new(Mutex::new(Default::default()));
        let mutator_actors = Arc::clone(&mutation_actors);

        // `SyncNativeHost::new` panics if it cannot create this, so create it
        // here where the failure is still an ordinary error.
        std::fs::create_dir_all(&data_dir)
            .map_err(|error| anyhow::anyhow!("sync data dir {}: {error}", data_dir.display()))?;

        let config = SyncNativeConfig {
            tables,
            initialize_version: schema::fingerprint(&zero_schema),
            initialize: sync_native::engine::Initializer::General(Arc::new(move |db| {
                schema::install(db, &zero_schema)
            })),
            mutate: {
                Arc::new(move |db, name, args, user| {
                    if user != INTERNAL_SYNC_USER_ID {
                        return Err(MutateError::Other(
                            "sync mutation has an invalid internal user".into(),
                        ));
                    }
                    let mut args = args.clone();
                    let actor_nonce = args
                        .as_object_mut()
                        .and_then(|args| args.remove(MUTATION_ACTOR_NONCE_FIELD))
                        .and_then(|value| value.as_str().map(str::to_string))
                        .ok_or_else(|| {
                            MutateError::Other("sync mutation has no request actor".into())
                        })?;
                    let actor = mutator_actors
                        .lock()
                        .map_err(|_| MutateError::Other("sync actor registry poisoned".into()))?
                        .get(&actor_nonce)
                        .cloned()
                        .ok_or_else(|| {
                            MutateError::Other("sync mutation has no request actor".into())
                        })?;
                    let mutation = mutation::parse(name, &args).map_err(MutateError::app)?;
                    mutation::seed_rows(db, &mutation).map_err(MutateError::Other)?;
                    // journaled in the push transaction, so an acknowledged
                    // mutation survives a restart between ack and apply.
                    let actor_json = serde_json::to_string(&actor)
                        .map_err(|error| MutateError::Other(error.to_string()))?;
                    let args_json = serde_json::to_string(&args)
                        .map_err(|error| MutateError::Other(error.to_string()))?;
                    db.exec(
                        "INSERT INTO _tm_mutation_journal (id, actor, name, args) VALUES (?, ?, ?, ?)",
                        &[
                            SqlValue::Text(actor_nonce),
                            SqlValue::Text(actor_json),
                            SqlValue::Text(name.to_string()),
                            SqlValue::Text(args_json),
                        ],
                    )
                    .map_err(|error| MutateError::Other(error.to_string()))?;
                    Ok(())
                })
            },
            // serve::auth_middleware remains the transport authentication gate.
            // Client groups belong to one stable machine-local sync user.
            // Per-mutation nonces carry exact request actors separately below;
            // using a nonce as userID would make the next request in the same
            // client group fail ownership checks.
            authenticate: Arc::new(|headers, _namespace| {
                Box::pin(async move {
                    let authenticated = headers
                        .get(INTERNAL_SYNC_AUTH_HEADER)
                        .and_then(|value| value.to_str().ok())
                        == Some(INTERNAL_SYNC_USER_ID);
                    if !authenticated {
                        return Err(AuthError::unauthorized("missing internal sync authority"));
                    }
                    Ok(AuthClaims::new(INTERNAL_SYNC_USER_ID))
                })
            }),
            authorize_wake: Arc::new(|_namespace, _token| Box::pin(async { Ok(None) })),
            retain_changes: RETAIN_CHANGES,
            query_resolution: None,
            admin_tx_lease: sync_native::DEFAULT_ADMIN_TX_LEASE,
            // replica retention evicts and deletes namespace files on a timer.
            // it only runs under the host's own `run`/`run_on`, which we never
            // call because the router is nested in the daemon, and these
            // replicas are the daemon's own read model.
            retention: sync_native::retain::RetentionPolicy::disabled(),
            // the zero replica is hundreds of MB with a query per mirror tick;
            // the 64 MB default still leaves the working set churning preads
            // (measured pre-fix: thousands per second at ~20% of a core).
            sqlite_tuning: sync_native::SqliteTuning {
                page_cache_kb: 131072,
                mmap_bytes: 1073741824,
                durability: sync_native::SqliteDurability::DeferredProjection,
            },
        };

        let host = SyncNativeHost::new(config, data_dir);
        // capture the admin token BEFORE the host is consumed into its router.
        let admin_token = host.admin_token().to_string();
        // The engine's router is nested in the daemon and driven as a porter
        // service, so it is never a wire boundary and axum's default 2 MB
        // request limit is a bound nobody here chose. Every request that
        // reaches it has already passed the bound that does apply: a public
        // push is read through `MAX_PUSH_BYTES` first, and an admin statement
        // is built in process. Leaving the default on silently rejected any
        // statement over 2 MB with a plain-text 413 that read as an unparseable
        // response, which is how a 100-row batch of ~50 KB turn summaries
        // retried and rolled back every two seconds for hours.
        let router = host
            .into_router_trusted()
            .layer(axum::extract::DefaultBodyLimit::disable());
        let public_router = Router::new()
            .route("/pull", any(forward_public_sync))
            .route("/push", any(forward_public_sync))
            .route("/wake", any(forward_public_sync))
            .with_state(PublicSync {
                router: router.clone(),
                trigger,
                mutation_actors,
            })
            .layer(CompressionLayer::new());
        Ok(Self {
            // trusted mode lets the admin routes accept a request that carries
            // no `ConnectInfo`, which is what driving the router in-process as
            // a porter service produces. It relaxes only peer identification:
            // every admin request still has to omit `Origin` and carry the
            // exact `x-admin-key`.
            router,
            public_router,
            admin_token,
            health_cookie: tokio::sync::Mutex::new(Value::Null),
        })
    }

    /// The engine's routes, for nesting in the daemon's axum app.
    pub fn router(&self) -> Router {
        self.public_router.clone()
    }

    pub async fn health(&self) -> Result<(), SyncError> {
        // Drive the exact public pull route the GUI uses. Keep its cookie so a
        // healthy steady-state probe reads only changes since the prior check;
        // resetting to null on every probe would rebuild its query membership
        // and make health cost grow with the user's history.
        //
        // The cookie lock covers only the snapshot and the store-back, never
        // the pull itself: a slow engine must not serialize every concurrent
        // health check behind it, failing them all while holding their
        // connections open.
        let cookie = self.health_cookie.lock().await.clone();
        let register_query = cookie.is_null();
        let mut body = json!({
            "clientID": "team-machine-health",
            "clientGroupID": "team-machine-health",
            "cookie": cookie,
        });
        if register_query {
            body["queries"] = query_registration(
                "team-machine-health-session-v1",
                json!({ "table": "session", "limit": 1 }),
            );
        }
        let mut request = Request::builder()
            .method("POST")
            .uri("/pull")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_vec(&body)
                    .map_err(|error| SyncError::Dispatch(error.to_string()))?,
            ))
            .map_err(|error| SyncError::Dispatch(error.to_string()))?;
        request
            .extensions_mut()
            .insert(crate::authorization::Actor::unprivileged(
                crate::authorization::ActorKind::Service,
                "sync-health",
                crate::session::now_ms(),
            ));
        let response = self
            .public_router
            .clone()
            .oneshot(request)
            .await
            .map_err(|error| {
                SyncError::Dispatch(format!("public sync pull could not be dispatched: {error}"))
            })?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), MAX_RESPONSE_BYTES)
            .await
            .map_err(|error| {
                SyncError::Dispatch(format!("public sync pull body was unreadable: {error}"))
            })?;
        if !status.is_success() {
            let message = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|payload| {
                    payload
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            return Err(SyncError::Dispatch(format!(
                "public sync pull failed ({status}): {message}"
            )));
        }
        let payload: Value = serde_json::from_slice(&bytes).map_err(|error| {
            SyncError::Dispatch(format!(
                "public sync pull returned unreadable JSON: {error}"
            ))
        })?;
        let next_cookie = payload
            .get("cookie")
            .filter(|value| value.is_number() || value.is_string())
            .cloned()
            .ok_or_else(|| {
                SyncError::Dispatch(format!(
                    "public sync pull returned no usable cookie: {payload}"
                ))
            })?;
        if payload.get("unchanged") != Some(&Value::Bool(true))
            && !payload.get("rowsPatch").is_some_and(Value::is_array)
        {
            return Err(SyncError::Dispatch(format!(
                "public sync pull returned no readable row result: {payload}"
            )));
        }
        if register_query
            && payload
                .pointer("/gotQueries/version")
                .and_then(Value::as_u64)
                != Some(1)
        {
            return Err(SyncError::Dispatch(format!(
                "public sync pull did not acknowledge the health query: {payload}"
            )));
        }
        *self.health_cookie.lock().await = next_cookie;
        Ok(())
    }

    pub fn health_payload(&self) -> Result<Value, SyncError> {
        schema::health_payload().map_err(SyncError::Dispatch)
    }

    /// Run one statement against a namespace and return its rows.
    ///
    /// This is the write seam: every writer goes through here, so the engine
    /// keeps its one-writer-per-namespace guarantee and wakes clients only
    /// when rows actually changed. A read issued after this returns observes
    /// the write with no settling step, because the request is serialized
    /// behind the writer thread's completed closure.
    pub async fn sql(
        &self,
        namespace: &str,
        statement: &str,
        params: &[SqlValue],
    ) -> Result<Vec<Value>, SyncError> {
        self.dispatch(namespace, statement_body(statement, params)?)
            .await
    }

    /// Run a batch's statements as one transaction and return each one's rows.
    ///
    /// The engine runs the whole batch as one job, so the namespace is held
    /// only while its statements execute, never across this side's awaits.
    /// Any failing statement rolls every statement back.
    pub async fn commit(
        &self,
        namespace: &str,
        batch: SyncBatch,
    ) -> Result<Vec<Vec<Value>>, SyncError> {
        let payload = self
            .dispatch_payload(namespace, json!({ "transaction": batch.statements }))
            .await?;
        payload
            .get("results")
            .and_then(Value::as_array)
            .map(|results| {
                results
                    .iter()
                    .map(|result| result["rows"].as_array().cloned().unwrap_or_default())
                    .collect()
            })
            .ok_or_else(|| SyncError::Dispatch("response carried no results".to_string()))
    }

    async fn dispatch(&self, namespace: &str, body: Value) -> Result<Vec<Value>, SyncError> {
        match self.dispatch_payload(namespace, body).await?.get("rows") {
            Some(Value::Array(rows)) => Ok(rows.clone()),
            _ => Err(SyncError::Dispatch("response carried no rows".to_string())),
        }
    }

    async fn dispatch_payload(&self, namespace: &str, body: Value) -> Result<Value, SyncError> {
        let request = self.admin_request(namespace, &body)?;
        let started = std::time::Instant::now();
        let result = Self::dispatch_request(self.router.clone(), request).await;
        // the namespace worker is serial, so one slow statement stalls every
        // pull behind it; this names it. the time includes queueing behind others.
        let elapsed = started.elapsed();
        if elapsed >= SLOW_STATEMENT {
            let statement = body
                .get("query")
                .or_else(|| body.pointer("/transaction/0/query"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let param_bytes = body
                .get("params")
                .map_or(0, |params| params.to_string().len());
            tracing::warn!(
                "sync: slow statement {}ms ({param_bytes} param bytes): {}",
                elapsed.as_millis(),
                statement.chars().take(200).collect::<String>()
            );
        }
        result
    }

    fn admin_request(&self, namespace: &str, body: &Value) -> Result<Request<Body>, SyncError> {
        Request::builder()
            .method("POST")
            .uri(format!("/{namespace}/admin/sql"))
            .header("content-type", "application/json")
            .header("x-admin-key", &self.admin_token)
            .body(Body::from(
                serde_json::to_vec(&body)
                    .map_err(|error| SyncError::Dispatch(error.to_string()))?,
            ))
            .map_err(|error| SyncError::Dispatch(error.to_string()))
    }

    async fn dispatch_request(router: Router, request: Request<Body>) -> Result<Value, SyncError> {
        let response = router
            .oneshot(request)
            .await
            .map_err(|error| SyncError::Dispatch(error.to_string()))?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), MAX_RESPONSE_BYTES)
            .await
            .map_err(|error| SyncError::Dispatch(error.to_string()))?;
        // status first. A rejection raised by a layer above the handler carries
        // a plain-text body, and parsing that as JSON reports "unreadable
        // response" for what is really a status the caller could have acted on.
        if !status.is_success() {
            let payload = serde_json::from_slice::<Value>(&bytes).ok();
            let message = payload
                .as_ref()
                .and_then(|payload| payload.get("error").and_then(Value::as_str))
                .map(str::to_owned)
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            let statement = payload
                .as_ref()
                .and_then(|payload| payload.get("statement").and_then(Value::as_u64))
                .map(|index| index as usize);
            return Err(SyncError::Engine {
                status,
                message,
                statement,
            });
        }
        serde_json::from_slice(&bytes)
            .map_err(|error| SyncError::Dispatch(format!("unreadable response: {error}")))
    }
}

fn query_registration(hash: &str, ast: Value) -> Value {
    json!({
        "version": 1,
        "patch": [{
            "op": "put",
            "hash": hash,
            "ast": ast,
        }],
    })
}

async fn forward_public_sync(
    State(state): State<PublicSync>,
    request: axum::extract::Request,
) -> Response {
    let path = request.uri().path();
    let upstream_path = match path {
        "/pull" | "/push" | "/wake" => format!("/{NAMESPACE}{path}"),
        _ => return sync_response(StatusCode::NOT_FOUND, "sync route not found"),
    };
    let is_push = path == "/push";
    let (mut parts, body) = request.into_parts();
    let actor = match parts
        .extensions
        .get::<crate::authorization::Actor>()
        .cloned()
    {
        Some(actor) => actor,
        None => {
            return sync_response(
                StatusCode::FORBIDDEN,
                "sync request has no authorized actor",
            );
        }
    };
    // `serve::enforce_origin_policy` has already ruled on this request's Origin
    // against the daemon's own Host, which is the only check that can be right
    // here: the daemon answers on loopback, a LAN address, a tailnet address and
    // a tunnel hostname, and the engine's origin gate holds a list of exact
    // origins with no way to express that set. Forwarding the header would make
    // it refuse every browser. Everything below this line is an in-process call,
    // which is the originless server-side case the engine already allows.
    parts.headers.remove(header::ORIGIN);
    parts.headers.insert(
        INTERNAL_SYNC_AUTH_HEADER,
        INTERNAL_SYNC_USER_ID
            .parse()
            .expect("static sync user header"),
    );
    let request_bytes = if is_push {
        match axum::body::to_bytes(body, MAX_PUSH_BYTES).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return sync_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &format!("sync push body is too large: {error}"),
                );
            }
        }
    } else {
        // Pulls can carry a large desired-query set, and wake upgrades carry
        // no body. Keep their streaming body intact.
        let mut uri = upstream_path;
        if let Some(query) = parts.uri.query() {
            uri.push('?');
            uri.push_str(query);
        }
        parts.uri = match uri.parse() {
            Ok(uri) => uri,
            Err(error) => {
                return sync_response(
                    StatusCode::BAD_REQUEST,
                    &format!("invalid sync route: {error}"),
                );
            }
        };
        return state
            .router
            .oneshot(Request::from_parts(parts, body))
            .await
            .unwrap_or_else(|never| match never {});
    };

    let mut request_json = match serde_json::from_slice::<Value>(&request_bytes) {
        Ok(request) => request,
        Err(error) => {
            return sync_response(
                StatusCode::BAD_REQUEST,
                &format!("sync push body is not valid JSON: {error}"),
            );
        }
    };
    let Some(mutations) = request_json
        .get_mut("mutations")
        .and_then(Value::as_array_mut)
    else {
        return sync_response(StatusCode::BAD_REQUEST, "sync push has no mutations array");
    };
    for mutation in mutations {
        let is_stop = mutation.get("name").and_then(Value::as_str) == Some("session|stop");
        let Some(args) = mutation.get_mut("args").and_then(Value::as_array_mut) else {
            return sync_response(StatusCode::BAD_REQUEST, "sync mutation has no args array");
        };
        let Some(input) = args.first_mut().and_then(Value::as_object_mut) else {
            return sync_response(
                StatusCode::BAD_REQUEST,
                "sync mutation requires one object argument",
            );
        };
        input.remove(MUTATION_ACTOR_NONCE_FIELD);
        // the mutation runs later on the daemon's own queue with only the
        // actor, so the push request is the one place that knows the caller.
        if is_stop {
            crate::serve::log_stop_request(
                "zero",
                input.get("id").and_then(Value::as_str).unwrap_or("-"),
                "",
                &actor,
                &parts.headers,
                &parts.extensions,
            );
        }
    }
    let mut forwarded_request = request_json.clone();
    let mutations = forwarded_request
        .get_mut("mutations")
        .and_then(Value::as_array_mut)
        .expect("validated sync mutations array");
    let mut actor_nonces = Vec::with_capacity(mutations.len());
    for mutation in mutations {
        let input = mutation
            .get_mut("args")
            .and_then(Value::as_array_mut)
            .and_then(|args| args.first_mut())
            .and_then(Value::as_object_mut)
            .expect("validated sync mutation argument");
        let nonce = crate::federation::random_hex(24);
        input.insert(
            MUTATION_ACTOR_NONCE_FIELD.to_string(),
            Value::String(nonce.clone()),
        );
        actor_nonces.push(nonce);
    }
    {
        let mut actors = state
            .mutation_actors
            .lock()
            .expect("sync actor registry poisoned");
        for nonce in &actor_nonces {
            actors.insert(nonce.clone(), actor.clone());
        }
    }
    struct MutationActorLease {
        nonces: Vec<String>,
        actors: MutationActors,
    }
    impl Drop for MutationActorLease {
        fn drop(&mut self) {
            if let Ok(mut actors) = self.actors.lock() {
                for nonce in &self.nonces {
                    actors.remove(nonce);
                }
            }
        }
    }
    let _actor_lease = MutationActorLease {
        nonces: actor_nonces,
        actors: Arc::clone(&state.mutation_actors),
    };
    let request_bytes =
        serde_json::to_vec(&forwarded_request).expect("server-generated sync push is serializable");
    parts.uri = match upstream_path.parse() {
        Ok(uri) => uri,
        Err(error) => {
            return sync_response(
                StatusCode::BAD_REQUEST,
                &format!("invalid sync route: {error}"),
            );
        }
    };
    let response = state
        .router
        .oneshot(Request::from_parts(parts, Body::from(request_bytes)))
        .await
        .unwrap_or_else(|never| match never {});
    if !response.status().is_success() {
        return response;
    }

    // The journal becomes visible only after the push transaction commits.
    if let Some(mutations) = request_json.get("mutations").and_then(Value::as_array) {
        for request in mutations {
            let Some(name) = request.get("name").and_then(Value::as_str) else {
                continue;
            };
            let input = request
                .get("args")
                .and_then(Value::as_array)
                .and_then(|args| args.first());
            if let Some(Ok(mutation)) = input.map(|input| mutation::parse(name, input))
                && let Err(error) = (state.trigger)(actor.clone(), mutation)
            {
                tracing::error!("failed to wake action journal: {error}");
            }
        }
    }

    let (mut parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_RESPONSE_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return sync_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("sync push response unreadable: {error}"),
            );
        }
    };
    let Ok(mut response_json) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    if recover_replayed_mutations(&mut response_json) {
        parts.headers.remove(header::CONTENT_LENGTH);
        parts
            .headers
            .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        return Response::from_parts(
            parts,
            Body::from(serde_json::to_vec(&response_json).unwrap()),
        );
    }
    Response::from_parts(parts, Body::from(bytes))
}

/// A replayed mutation was journaled atomically with its first acknowledgement,
/// so the journal worker owns it; the client only needs a success result.
fn recover_replayed_mutations(response: &mut Value) -> bool {
    let Some(results) = response
        .pointer_mut("/pushResponse/mutations")
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let mut changed = false;
    for result in results {
        if result.pointer("/result/error").and_then(Value::as_str) != Some("alreadyProcessed") {
            continue;
        }
        result["result"] = json!({});
        changed = true;
    }
    changed
}

fn sync_response(status: StatusCode, message: &str) -> Response {
    (
        status,
        axum::Json(json!({
            "error": message,
        })),
    )
        .into_response()
}

/// Statements that commit together or not at all, sent by `SyncEngine::commit`.
#[derive(Default)]
pub struct SyncBatch {
    statements: Vec<Value>,
}

impl SyncBatch {
    pub fn push(&mut self, statement: &str, params: &[SqlValue]) -> Result<(), SyncError> {
        self.statements.push(statement_body(statement, params)?);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }
}

fn statement_body(statement: &str, params: &[SqlValue]) -> Result<Value, SyncError> {
    if let Some(at) = statement_separator(statement) {
        return Err(SyncError::MultipleStatements {
            statement: statement.to_string(),
            at,
        });
    }
    let params: Vec<WireValue> = params.iter().map(WireValue::from).collect();
    Ok(json!({ "query": statement, "params": params }))
}

#[derive(Debug)]
pub enum SyncError {
    /// The statement carried a second statement. rusqlite executes only the
    /// first one of a query string and `extra_check` is off, so `UPDATE a;
    /// UPDATE b` would run `a` and drop `b` with no error at all.
    MultipleStatements { statement: String, at: usize },
    /// The engine rejected or failed the request; `statement` is the index of
    /// the batch statement that failed.
    Engine {
        status: StatusCode,
        message: String,
        statement: Option<usize>,
    },
    /// The request never became an answer.
    Dispatch(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::MultipleStatements { statement, at } => write!(
                f,
                "sync sql must be a single statement, found a separator at byte {at}: {statement}"
            ),
            SyncError::Engine {
                status, message, ..
            } => write!(f, "sync sql failed ({status}): {message}"),
            SyncError::Dispatch(message) => {
                write!(f, "sync sql could not be dispatched: {message}")
            }
        }
    }
}

impl std::error::Error for SyncError {}

/// The offset of a statement separator outside string literals, quoted
/// identifiers and comments, if the statement has one.
///
/// Multi-statement SQL is silent data loss here, not a syntax error, which is
/// exactly the class of bug the storage migration exists to remove. Write one
/// statement per call, with no trailing `;`; genuinely heterogeneous work goes
/// through `SyncEngine::transaction`.
fn statement_separator(sql: &str) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // every delimiter below is ASCII, and a UTF-8 continuation byte is
        // never mistaken for one, so byte scanning is safe.
        let closing = match bytes[i] {
            b';' => return Some(i),
            b'\'' => Some(b'\''),
            b'"' => Some(b'"'),
            b'`' => Some(b'`'),
            b'[' => Some(b']'),
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i = match bytes[i..].iter().position(|byte| *byte == b'\n') {
                    Some(end) => i + end + 1,
                    None => bytes.len(),
                };
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = match bytes[i + 2..].windows(2).position(|pair| pair == b"*/") {
                    Some(end) => i + 2 + end + 2,
                    None => bytes.len(),
                };
                continue;
            }
            _ => None,
        };
        let Some(closing) = closing else {
            i += 1;
            continue;
        };
        // SQL escapes a delimiter by doubling it, so a run that closes and
        // immediately reopens is still inside the literal.
        i += 1;
        while i < bytes.len() {
            if bytes[i] == closing {
                if bytes.get(i + 1) == Some(&closing) {
                    i += 2;
                    continue;
                }
                i += 1;
                break;
            }
            i += 1;
        }
    }
    None
}

fn err(message: String) -> anyhow::Error {
    anyhow::anyhow!(message)
}
