//! Small blocking client for routing CLI commands through the local daemon.
//!
//! The daemon already owns the coordinator-side federation merge and request
//! routing. CLI commands should use that surface when a session is not local,
//! instead of reimplementing peer selection from disk.

use std::io::{Read, Write};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client, Response};
use reqwest::{StatusCode, header};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::serve::loopback_reachable_addr;

#[derive(Clone)]
pub struct DaemonClient {
    base: String,
    /// The loopback-reachable daemon address, kept so an unexpected response can
    /// be diagnosed as a foreign process shadowing the port (vs. a real daemon
    /// error) instead of surfacing the squatter's 404 as "session not found".
    addr: Option<SocketAddr>,
    token: Option<String>,
    actor_credentials: Option<(String, String)>,
    machine_credentials: Option<(String, crate::federation::Network, crate::machine::Keypair)>,
    client: Client,
    transcript_race: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

struct TranscriptRace(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for TranscriptRace {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct CoordinatorReconnect {
    pub reconnected: bool,
}

fn fleet_route_unavailable(error: anyhow::Error) -> anyhow::Error {
    crate::fleet::FleetError::new(
        crate::fleet::FleetErrorCode::RouteUnavailable,
        format!("fleet unavailable: {error:#}; cloud fleet transport is not configured"),
    )
    .into()
}

impl DaemonClient {
    pub fn load() -> Result<Self> {
        let info = crate::commands::daemon::load_serve_info_waiting()
            .context("no running daemon found")?;
        Self::from_serve_info(info)
    }

    /// command output already has an absolute deadline. do not enter the
    /// daemon's progress-based restart wait before making a bounded read.
    pub(crate) fn load_without_waiting() -> Result<Self> {
        Self::from_serve_info(crate::serve::ServeInfo::load().context("no running daemon found")?)
    }

    fn from_serve_info(info: crate::serve::ServeInfo) -> Result<Self> {
        let addr: SocketAddr = info
            .addr
            .parse()
            .map(loopback_reachable_addr)
            .with_context(|| format!("parse daemon addr `{}`", info.addr))?;
        let actor_id = crate::authorization::current_session();
        let actor_token = crate::authorization::actor_token_from_env();
        let actor_credentials = match (actor_id, actor_token) {
            (Some(actor_id), Some(actor_token)) => Some((actor_id, actor_token)),
            (None, None) => None,
            _ => bail!("agent session has incomplete actor credentials"),
        };
        Ok(Self {
            // Connect to the loopback-reachable address: `0.0.0.0` is a bind-only
            // wildcard, not a connect target.
            base: format!("http://{addr}"),
            addr: Some(addr),
            token: info.token,
            actor_credentials,
            machine_credentials: None,
            client: shared_http_client(),
            transcript_race: Default::default(),
        })
    }

    /// True when this client talks to the local daemon rather than the
    /// coordinator's signed endpoint.
    pub(crate) fn is_local_daemon(&self) -> bool {
        self.addr.is_some()
    }

    /// Use the paired coordinator when the target cannot resolve to a local
    /// session. A short health probe chooses the route before any mutating
    /// request, so an unreachable direct link can fall back to the local
    /// daemon's cloud lane without risking two submissions.
    pub fn load_for_session(session: &str) -> Result<Self> {
        Self::load_for_session_using(session, Self::load_fleet)
    }

    /// Reads and route selection before a send or launch can wait for an
    /// authenticated coordinator reconnect without repeating a mutation.
    pub(crate) fn load_for_session_with_reconnect(
        session: &str,
        timeout: Duration,
    ) -> Result<Self> {
        Self::load_for_session_using(session, || Self::load_fleet_for_spawn(Some(timeout)))
    }

    fn load_for_session_using(
        session: &str,
        load_fleet: impl FnOnce() -> Result<Self>,
    ) -> Result<Self> {
        // registered slugs need the fleet's live-holder lookup even with local history.
        if (crate::session_id::is_canonical(session)
            || crate::names::resolve_slug(session)?.is_none())
            && crate::session::resolve_local_id(session)
                .ok()
                .is_some_and(|id| crate::session::load_record(&id).is_ok())
        {
            return Self::load();
        }
        load_fleet()
    }

    /// Use the paired coordinator for fleet-wide reads on participant
    /// machines. Coordinators have no `network.json` and stay on their local
    /// daemon, which already owns every live peer socket. Route selection
    /// already probed the coordinator, so an unreachable direct link can use
    /// the local daemon's cloud lane when that transport is configured.
    pub fn load_fleet() -> Result<Self> {
        Self::load_fleet_with_timeout(None)
    }

    pub(crate) fn load_fleet_with_timeout(timeout: Option<Duration>) -> Result<Self> {
        let Some(network) = crate::federation::Network::load()? else {
            return if timeout.is_some() {
                Self::load_without_waiting()
            } else {
                Self::load()
            };
        };
        let coordinator = coordinator_base_with_timeout(&network, timeout)
            .and_then(|base| Self::from_base(&base, &network));
        match coordinator {
            Ok(coordinator) => Ok(coordinator),
            Err(_) if crate::commands::cloud_writer::command_transport_available() => {
                if timeout.is_some() {
                    Self::load_without_waiting()
                } else {
                    Self::load()
                }
            }
            Err(error) => Err(fleet_route_unavailable(error)),
        }
    }

    /// Select the spawn route before submitting anything. When a participant's
    /// coordinator link just dropped, give its authenticated reconnect the
    /// same grace as a peer reconnect before using the local cloud route.
    pub(crate) fn load_fleet_for_spawn(timeout: Option<Duration>) -> Result<Self> {
        Self::load_spawn_route(timeout, true)
    }

    /// The coordinator itself for a prelaunch read that a participant's local
    /// view cannot substitute (placement). A coordinator that is mid-restart
    /// gets the same authenticated-reconnect grace as the spawn route, because
    /// every main push restarts it for several seconds, but a coordinator that
    /// stays unreachable is an error, never the local daemon's cloud lane.
    pub(crate) fn load_coordinator_for_spawn(timeout: Option<Duration>) -> Result<Self> {
        Self::load_spawn_route(timeout, false)
    }

    fn load_spawn_route(timeout: Option<Duration>, local_cloud_lane: bool) -> Result<Self> {
        let started = std::time::Instant::now();
        let since_ns = coordinator_link_now();
        let Some(network) = crate::federation::Network::load()? else {
            return Self::load();
        };
        let route_error = match coordinator_base_with_timeout(&network, timeout)
            .and_then(|base| Self::from_base(&base, &network))
        {
            Ok(coordinator) => return Ok(coordinator),
            Err(error) => error,
        };
        let client = match Self::load() {
            Ok(client) => client,
            Err(local_error) => {
                return Err(crate::fleet::FleetError::new(
                    crate::fleet::FleetErrorCode::RouteUnavailable,
                    format!(
                        "fleet unavailable: {route_error:#}; local daemon unavailable for coordinator reconnect: {local_error:#}"
                    ),
                )
                .into());
            }
        };
        let budget = timeout
            .map(|value| value.saturating_sub(started.elapsed()))
            .unwrap_or(Duration::from_secs(17))
            .min(Duration::from_secs(17));
        anyhow::ensure!(
            !budget.is_zero(),
            "coordinator reconnect deadline expired before launch"
        );
        let result: CoordinatorReconnect = client.get_json_with_timeout(
            &format!("/api/fleet/coordinator-reconnect?since_ns={since_ns}"),
            budget,
        )?;
        if result.reconnected
            && let Ok(coordinator) = Self::load_coordinator()
        {
            return Ok(coordinator);
        }
        if local_cloud_lane && crate::commands::cloud_writer::command_transport_available() {
            Ok(client)
        } else {
            Err(fleet_route_unavailable(route_error))
        }
    }

    /// whether requests go to the paired coordinator rather than this machine's daemon.
    pub(crate) fn routes_through_coordinator(&self) -> bool {
        self.machine_credentials.is_some()
    }

    /// Re-select only this client's paired coordinator route after a transport
    /// loss. Keep its credentials and network authority; a local client stays
    /// local, and a changed pairing cannot redirect an in-flight command.
    pub(crate) fn refresh_coordinator_route(&mut self, budget: Duration) -> Result<()> {
        let Some((_, network, _)) = self.machine_credentials.as_ref() else {
            return Ok(());
        };
        let current = crate::federation::Network::load()?;
        let routes = current.as_ref().filter(|current| {
            current.network_id == network.network_id
                && current.coordinator_url == network.coordinator_url
                && current.trust_fingerprint == network.trust_fingerprint
        });
        self.base = coordinator_base_with_timeout(routes.unwrap_or(network), Some(budget))?;
        Ok(())
    }

    /// Move a fleet read client that fell back to the local daemon onto the
    /// paired coordinator once it answers. Only for reads, which repeat
    /// safely: a fallback taken while the coordinator restarted kept a remote
    /// exec asking a daemon that never held its session until the 40 minute
    /// deadline (t-mvwgvyk6).
    pub(crate) fn reselect_fallback_read_route(&mut self, budget: Duration) -> Result<()> {
        if self.machine_credentials.is_some() {
            return Ok(());
        }
        let Some(network) = crate::federation::Network::load()? else {
            return Ok(());
        };
        let base = coordinator_base_with_timeout(&network, Some(budget))?;
        *self = Self::from_base(&base, &network)?;
        Ok(())
    }

    /// use the one coordinator that serializes fleet graph mutations. unlike
    /// [`Self::load_fleet`], this never falls back to the participant's local
    /// daemon when the coordinator is unreachable: a local write could race a
    /// move on another machine and create a cross-machine parent cycle.
    pub fn load_coordinator() -> Result<Self> {
        let Some(network) = crate::federation::Network::load()? else {
            return Self::load();
        };
        Self::from_network(&network)
    }

    pub(crate) fn load_paired_coordinator(timeout: Duration) -> Result<Self> {
        let network = crate::federation::Network::load()?.context("no paired coordinator")?;
        let base = coordinator_base_with_timeout(&network, Some(timeout))?;
        Self::from_base(&base, &network)
    }

    pub(crate) fn from_network(network: &crate::federation::Network) -> Result<Self> {
        let base = coordinator_base(network)?;
        Self::from_base(&base, network)
    }

    fn from_base(base: &str, network: &crate::federation::Network) -> Result<Self> {
        let machine = crate::machine::Machine::load_or_init()?;
        Ok(Self {
            base: base.to_string(),
            addr: None,
            token: None,
            actor_credentials: None,
            machine_credentials: Some((machine.id().to_string(), network.clone(), machine.keypair)),
            client: shared_http_client(),
            transcript_race: Default::default(),
        })
    }

    /// Cache the coordinator's advertised LAN URLs from a paired
    /// response. Only coordinator clients carry machine credentials, so a
    /// local daemon's responses can never poison the cache. A cache
    /// failure must never fail the op that carried the news.
    fn note_coordinator_lan(&self, resp: &Response) {
        let Some((_, network, _)) = self.machine_credentials.as_ref() else {
            return;
        };
        let Some(header) = resp
            .headers()
            .get(crate::federation::COORDINATOR_LAN_HEADER)
            .and_then(|value| value.to_str().ok())
        else {
            return;
        };
        let advertised: Vec<String> = header
            .split(',')
            .map(|part| part.trim().to_string())
            .collect();
        let _ = crate::federation::note_coordinator_lan_advertisement(
            &network.coordinator_url,
            &advertised,
        );
    }

    /// send to the local daemon, riding out a supervised restart. A refused
    /// connection sent nothing, so any request may wait for the daemon and go
    /// again; a connection that dropped mid-request may have been handled, so
    /// only reads and `idempotent` writes (the daemon dedupes those) repeat. A
    /// daemon that is really down returns the original error at once.
    fn send(
        &self,
        request: reqwest::blocking::RequestBuilder,
        idempotent: bool,
    ) -> Result<Response> {
        let Some(again) = request.try_clone() else {
            return Ok(request.send()?);
        };
        let started = Instant::now();
        let request_timeout = again
            .try_clone()
            .context("clone daemon request")?
            .build()?
            .timeout()
            .copied()
            .unwrap_or(Duration::from_secs(120));
        let error = match request.send() {
            Ok(response) => {
                if self.addr.is_some()
                    && idempotent
                    && response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                    && crate::daemon_restart::launches_closed()
                {
                    return self.resend_after_restart(again, started, request_timeout, true);
                }
                return Ok(response);
            }
            Err(error) => error,
        };
        if self.addr.is_none() && error.is_connect() {
            // a refused connection sent nothing, so any request may repeat;
            // a deploy restart refuses for ~25s (measured 22:40:52 to 22:41:16Z)
            let deadline = started + request_timeout.min(Duration::from_secs(90));
            let mut last = error;
            while Instant::now() < deadline {
                std::thread::sleep(
                    Duration::from_millis(250)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let Some(next) = again.try_clone() else { break };
                match next.timeout(remaining).send() {
                    Ok(response) => return Ok(response),
                    Err(error) if error.is_connect() => last = error,
                    Err(error) => return Err(error.into()),
                }
            }
            return Err(last.into());
        }
        if self.addr.is_none()
            || !(error.is_connect() || idempotent)
            || !crate::commands::daemon::restart_in_progress()
        {
            return Err(error.into());
        }
        self.resend_after_restart(again, started, request_timeout, !error.is_connect())
    }

    pub fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let started = Instant::now();
        let resp = self.send(self.authed(self.client.get(self.url(path)))?, true)?;
        self.note_coordinator_lan(&resp);
        let response_us = started.elapsed().as_micros();
        let status = resp.status();
        let content_length = resp.content_length();
        let decode_started = Instant::now();
        let decoded = self.decode_json(resp);
        if crate::diag::settings().federation_trace {
            eprintln!(
                "[team-machine federation trace] GET {path} status={status} content_length={} response_us={response_us} decode_us={} total_us={}",
                content_length
                    .map(|bytes| bytes.to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
                decode_started.elapsed().as_micros(),
                started.elapsed().as_micros(),
            );
        }
        decoded
    }

    /// GET a binary body to `dest`. Used by `tm open` / `tm get` to hydrate a
    /// peer-hosted file into the local library without buffering it twice.
    pub fn download_to_with_progress(
        &self,
        path: &str,
        dest: &std::path::Path,
        mut on_progress: impl FnMut(u64, Option<u64>),
    ) -> Result<Option<String>> {
        let mut resp = self
            .authed(
                self.client
                    .get(self.url(path))
                    .timeout(Duration::from_secs(30 * 60)),
            )?
            .send()?;
        if !resp.status().is_success() {
            return Err(self.decode_error(resp));
        }
        self.note_coordinator_lan(&resp);
        let mime = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.split(';').next().unwrap_or(value).trim().to_string())
            .filter(|value| !value.is_empty());
        let total = resp.content_length();
        let (tmp_dest, mut file) = match dest.parent() {
            Some(parent) => {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create {}", parent.display()))?;
                let tmp = parent.join(format!(
                    ".tmp.{}.{}.part",
                    std::process::id(),
                    rand::random::<u64>()
                ));
                let f = std::fs::File::create(&tmp)
                    .with_context(|| format!("create {}", tmp.display()))?;
                (tmp, f)
            }
            None => {
                let tmp = dest.with_file_name(format!(
                    ".tmp.{}.{}.part",
                    std::process::id(),
                    rand::random::<u64>()
                ));
                let f = std::fs::File::create(&tmp)
                    .with_context(|| format!("create {}", tmp.display()))?;
                (tmp, f)
            }
        };
        let mut buf = [0u8; 64 * 1024];
        let mut copied = 0u64;
        on_progress(0, total);
        loop {
            let n = match resp.read(&mut buf) {
                Ok(n) => n,
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_dest);
                    return Err(e).with_context(|| format!("download {path}"));
                }
            };
            if n == 0 {
                break;
            }
            if let Err(e) = file.write_all(&buf[..n]) {
                let _ = std::fs::remove_file(&tmp_dest);
                return Err(e).with_context(|| format!("write {}", tmp_dest.display()));
            }
            copied += n as u64;
            on_progress(copied, total);
        }
        if let Some(expected) = total
            && copied != expected
        {
            let _ = std::fs::remove_file(&tmp_dest);
            bail!("download {path} incomplete: got {copied} of {expected} bytes");
        }
        if let Err(e) = std::fs::rename(&tmp_dest, dest) {
            let _ = std::fs::remove_file(&tmp_dest);
            return Err(e).with_context(|| format!("rename to {}", dest.display()));
        }
        Ok(mime)
    }

    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        let mut resp = self.authed(self.client.get(self.url(path)))?.send()?;
        if !resp.status().is_success() {
            return Err(self.decode_error(resp));
        }
        self.note_coordinator_lan(&resp);
        let mut bytes = Vec::new();
        let limit = crate::fleet::MAX_FETCH_BODY_BYTES;
        (&mut resp).take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            bail!("daemon body exceeds {limit} bytes");
        }
        Ok(bytes)
    }

    pub fn get_bytes_range(&self, path: &str, start: u64, end: u64, total: u64) -> Result<Vec<u8>> {
        if end < start {
            bail!("invalid byte range {start}-{end}");
        }
        let resp = self
            .authed(
                self.client
                    .get(self.url(path))
                    .header(header::RANGE, format!("bytes={start}-{end}"))
                    .timeout(Duration::from_secs(60)),
            )?
            .send()?;
        if resp.status() != StatusCode::PARTIAL_CONTENT {
            if !resp.status().is_success() {
                return Err(self.decode_error(resp));
            }
            bail!(
                "daemon returned {} for byte range {start}-{end}",
                resp.status()
            );
        }
        let content_range = resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .context("daemon byte range response is missing content-range")?;
        if content_range != format!("bytes {start}-{end}/{total}") {
            bail!("daemon returned content-range `{content_range}` for requested {start}-{end}");
        }
        let expected_bytes = usize::try_from(end - start + 1).context("byte range is too large")?;
        let bytes = resp.bytes()?.to_vec();
        if bytes.len() != expected_bytes {
            bail!(
                "daemon returned {} bytes for requested range {start}-{end}",
                bytes.len()
            );
        }
        Ok(bytes)
    }

    pub fn get_json_if_found<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        self.get_json_optional(path, &[StatusCode::NOT_FOUND])
    }

    pub fn get_json_if_available<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        self.get_json_optional(
            path,
            &[
                StatusCode::NOT_FOUND,
                StatusCode::BAD_GATEWAY,
                StatusCode::GATEWAY_TIMEOUT,
            ],
        )
    }

    fn resend_after_restart(
        &self,
        request: reqwest::blocking::RequestBuilder,
        started: Instant,
        timeout: Duration,
        previous_outcome_unknown: bool,
    ) -> Result<Response> {
        crate::commands::daemon::wait_for_ready(
            "tm client",
            || {
                started.elapsed() >= timeout
                    || (!crate::daemon_restart::launches_closed()
                        && crate::commands::daemon::is_serving())
            },
            timeout,
        );
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(crate::fleet::FleetError::new(
                crate::fleet::FleetErrorCode::DeadlineExceeded,
                "daemon restart exhausted the request deadline",
            )
            .into());
        }
        let mut response = request.timeout(remaining).send()?;
        if previous_outcome_unknown {
            response.extensions_mut().insert(DaemonRequestReplayed);
        }
        Ok(response)
    }

    fn get_json_optional<T: DeserializeOwned>(
        &self,
        path: &str,
        absent_statuses: &[StatusCode],
    ) -> Result<Option<T>> {
        let resp = self.send(self.authed(self.client.get(self.url(path)))?, true)?;
        self.note_coordinator_lan(&resp);
        if absent_statuses.contains(&resp.status()) {
            return Ok(None);
        }
        self.decode_json(resp).map(Some)
    }

    pub fn post_json<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        let resp = self.send(
            self.authed(self.client.post(self.url(path)).json(body))?,
            false,
        )?;
        self.note_coordinator_lan(&resp);
        self.decode_json(resp)
    }

    /// [`Self::post_json`] for a write the daemon deduplicates, so a request
    /// cut off by a restart may be sent again.
    pub fn post_json_idempotent<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        self.post_json_idempotent_with_timeout(path, body, Duration::from_secs(120))
    }

    pub(crate) fn post_json_idempotent_with_timeout<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<T> {
        let resp = self.send(
            self.authed(self.client.post(self.url(path)).json(body).timeout(timeout))?,
            true,
        )?;
        self.note_coordinator_lan(&resp);
        self.decode_json(resp)
    }

    pub fn post_json_with_timeout<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<T> {
        let resp = self.send(
            self.authed(self.client.post(self.url(path)).json(body).timeout(timeout))?,
            false,
        )?;
        self.note_coordinator_lan(&resp);
        self.decode_json(resp)
    }

    /// GET decoded JSON with a bounded wait. The daemon's backstop asks the
    /// coordinator this way; the default 120s client timeout would stall a
    /// sweep tick far past its usefulness.
    pub fn get_json_with_timeout<T: DeserializeOwned>(
        &self,
        path: &str,
        timeout: Duration,
    ) -> Result<T> {
        let resp = self.send(
            self.authed(self.client.get(self.url(path)).timeout(timeout))?,
            true,
        )?;
        self.note_coordinator_lan(&resp);
        self.decode_json(resp)
    }

    /// The transcript waiter owns retries and can select another coordinator
    /// route. Return a connection failure to it without spending its read
    /// budget retrying the same address inside `send`.
    pub(crate) fn get_json_once_with_timeout<T: DeserializeOwned>(
        &self,
        path: &str,
        timeout: Duration,
    ) -> Result<T> {
        let resp = self
            .authed(self.client.get(self.url(path)).timeout(timeout))?
            .send()?;
        self.note_coordinator_lan(&resp);
        self.decode_json(resp)
    }

    pub(crate) fn get_transcript_with_timeout<T: DeserializeOwned + Send + 'static>(
        &mut self,
        path: &str,
        timeout: Duration,
    ) -> Result<T> {
        let Some((_, network, _)) = self.machine_credentials.as_ref() else {
            return self.get_json_once_with_timeout(path, timeout);
        };
        let current = crate::federation::Network::load()?;
        let network = current
            .as_ref()
            .filter(|current| {
                current.network_id == network.network_id
                    && current.coordinator_url == network.coordinator_url
                    && current.trust_fingerprint == network.trust_fingerprint
            })
            .unwrap_or(network);
        let mut routes = network.coordinator_lan_routes();
        routes.push(network.coordinator_url.clone());
        let alternate = routes
            .into_iter()
            .filter_map(|route| normalize_coordinator_base(&route).ok())
            .find(|route| route != &self.base);
        let Some(alternate) = alternate else {
            return self.get_json_once_with_timeout(path, timeout);
        };
        if self
            .transcript_race
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            return self.get_json_once_with_timeout(path, timeout);
        }
        let race = std::sync::Arc::new(TranscriptRace(self.transcript_race.clone()));
        let started = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let primary = self.clone();
        let primary_path = path.to_string();
        let primary_tx = tx.clone();
        let primary_race = race.clone();
        std::thread::spawn(move || {
            let _race = primary_race;
            let _ = primary_tx.send((
                false,
                primary.get_json_once_with_timeout::<T>(&primary_path, timeout),
            ));
        });
        let delay = Duration::from_secs(1).min(timeout / 4);
        let mut primary_error = match rx.recv_timeout(delay) {
            Ok((_, Err(error))) if retryable_owner_read(&error) => Some(error),
            Ok((_, result)) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                bail!("transcript read worker stopped")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
        };
        let mut secondary = self.clone();
        secondary.base = alternate.clone();
        let secondary_path = path.to_string();
        let remaining = timeout.saturating_sub(started.elapsed());
        std::thread::spawn(move || {
            let _race = race;
            let _ = tx.send((
                true,
                secondary.get_json_once_with_timeout::<T>(
                    &secondary_path,
                    remaining.min(Duration::from_secs(5)),
                ),
            ));
        });
        let mut alternate_error = None;
        for _ in 0..2 {
            match rx.recv_timeout(timeout.saturating_sub(started.elapsed())) {
                Ok((is_alternate, Ok(value))) => {
                    if is_alternate {
                        self.base = alternate;
                    }
                    return Ok(value);
                }
                Ok((false, Err(error))) => {
                    if !retryable_owner_read(&error) {
                        return Err(error);
                    }
                    primary_error = Some(error);
                }
                Ok((true, Err(error))) => alternate_error = Some(error),
                Err(_) => break,
            }
        }
        if let Some(error) = primary_error {
            return Err(error);
        }
        let error = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "primary transcript route timed out",
        ));
        Err(match alternate_error {
            Some(alternate) => {
                error.context(format!("alternate transcript route failed: {alternate:#}"))
            }
            None => error.context("alternate transcript route also timed out"),
        })
    }

    /// POST one named file as `multipart/form-data`, alongside plain text
    /// fields. The body is assembled here rather than through reqwest's
    /// `multipart` feature so the binary does not carry it for a single caller;
    /// the boundary is random so it cannot collide with the file's bytes.
    pub fn post_multipart_file<T: DeserializeOwned>(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        file_field: &str,
        file_name: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<T> {
        let boundary = format!(
            "team-machine-{}-{}",
            std::process::id(),
            crate::federation::sha256_hex(
                &[
                    bytes,
                    file_name.as_bytes(),
                    &crate::events::now_ms().to_le_bytes()
                ]
                .concat()
            )
        );
        let mut body = Vec::with_capacity(bytes.len() + 512);
        for (name, value) in fields {
            // a field name or value carrying CR/LF could inject extra parts.
            // these are ours (a session id, a file name), so reject rather than
            // silently rewrite.
            if name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
                bail!("multipart field `{name}` contains a line break");
            }
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        let safe_name = file_name.replace(['"', '\r', '\n'], "_");
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{file_field}\"; filename=\"{safe_name}\"\r\nContent-Type: {}\r\n\r\n",
                content_type.replace(['\r', '\n'], "")
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let resp = self
            .authed(
                self.client
                    .post(self.url(path))
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(body),
            )?
            .send()?;
        self.decode_json(resp)
    }

    pub fn post_empty(&self, path: &str) -> Result<()> {
        self.post_empty_with_timeout(path, Duration::from_secs(120))
    }

    pub(crate) fn post_empty_with_timeout(&self, path: &str, timeout: Duration) -> Result<()> {
        let resp = self.send(
            self.authed(self.client.post(self.url(path)).timeout(timeout))?,
            false,
        )?;
        if resp.status().is_success() {
            return Ok(());
        }
        Err(self.decode_error(resp))
    }

    fn decode_json<T: DeserializeOwned>(&self, resp: Response) -> Result<T> {
        if resp.status().is_success() {
            return resp.json().context("parse daemon response");
        }
        Err(self.decode_error(resp))
    }

    fn decode_error(&self, resp: Response) -> anyhow::Error {
        let status = resp.status();
        let replayed = resp.extensions().get::<DaemonRequestReplayed>().is_some();
        let body = resp.text().unwrap_or_default();
        if let Some(error) = crate::fleet::decode_error_envelope(body.as_bytes()) {
            return anyhow::Error::new(error);
        }
        let message = daemon_plain_error(&body).unwrap_or(body);
        // A non-success from the daemon port could be a genuine daemon error OR a
        // foreign process shadowing the port. Check identity: if the port is held
        // by a squatter, surface that (naming the holder) instead of its 404.
        if let Some(addr) = self.addr
            && let Some(diag) = crate::serve::shadow_diagnosis(addr)
        {
            return diag;
        }
        if status == StatusCode::NOT_FOUND {
            return anyhow::Error::new(DaemonNotFound(message));
        }
        let error = anyhow::Error::new(DaemonHttpError { status, message });
        if replayed {
            error.context(DaemonRequestReplayed)
        } else {
            error
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    /// This daemon's WebSocket URL for `path`, for the streaming surfaces that
    /// are not REST. Only a local daemon is a sensible target: a paired
    /// coordinator client authenticates per request rather than per socket.
    pub fn websocket_url(&self, path: &str) -> Result<String> {
        let mut url = reqwest::Url::parse(&self.base).context("parse daemon base URL")?;
        let scheme = match url.scheme() {
            "http" => "ws",
            "https" => "wss",
            scheme => bail!("unsupported daemon URL scheme `{scheme}`"),
        };
        url.set_scheme(scheme)
            .map_err(|_| anyhow::anyhow!("set daemon WebSocket scheme"))?;
        url.set_path(path);
        Ok(url.to_string())
    }

    pub fn actor_credentials(&self) -> Option<&(String, String)> {
        self.actor_credentials.as_ref()
    }

    fn authed(
        &self,
        mut req: reqwest::blocking::RequestBuilder,
    ) -> Result<reqwest::blocking::RequestBuilder> {
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        if let Some((actor_id, token)) = &self.actor_credentials {
            req = req.header(crate::authorization::ACTOR_ID_HEADER, actor_id);
            req = req.header(crate::authorization::ACTOR_TOKEN_HEADER, token);
        }
        // an agent's coordinator request carries no session credentials, so
        // only a process outside any session may claim the person origin.
        if self.actor_credentials.is_none()
            && (self.machine_credentials.is_none()
                || crate::authorization::current_session().is_none())
            && let Some(verb) = crate::authorization::CLI_ORIGIN.get()
        {
            let machine = crate::machine::Machine::load_or_init()?;
            req = req.header(
                crate::authorization::CLI_ORIGIN_HEADER,
                crate::authorization::cli_origin_proof(&machine.keypair, verb)?,
            );
        }
        if let Some((machine_id, pinned_network, keypair)) = &self.machine_credentials {
            // fleet updates and artifact downloads can outlive a bearer rotation.
            // reload its value without moving an existing client to another trust domain.
            let network = crate::federation::Network::load()?
                .context("paired network was removed during this operation")?;
            if network.network_id != pinned_network.network_id
                || network.coordinator_url != pinned_network.coordinator_url
                || network.trust_fingerprint != pinned_network.trust_fingerprint
            {
                bail!("paired network identity changed during this operation; start a new command");
            }
            let machine_token = network.machine_token.expose();
            let signed_at_ms = crate::session::now_ms();
            let signature = keypair.sign(&crate::federation::hello_signing_payload(
                machine_id,
                machine_token,
                signed_at_ms,
            ))?;
            req = req
                .header(crate::federation::MACHINE_ID_HEADER, machine_id)
                .header(crate::federation::MACHINE_TOKEN_HEADER, machine_token)
                .header(
                    crate::federation::MACHINE_SIGNED_AT_HEADER,
                    signed_at_ms.to_string(),
                )
                .header(crate::federation::MACHINE_SIGNATURE_HEADER, signature);
        }
        Ok(req)
    }
}

fn retryable_owner_read(error: &anyhow::Error) -> bool {
    crate::commands::spawn::waited_transport_unavailable(error)
        || crate::commands::spawn::owner_not_visible(error)
        || is_retryable_transcript_read_error(error)
}

pub(crate) fn coordinator_link_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

/// The daemon answers API errors as `{"error": "..."}`; surface the message,
/// not the JSON envelope.
fn daemon_plain_error(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    let error = value.get("error")?;
    if let Some(message) = error.as_str() {
        return (!message.trim().is_empty()).then(|| message.to_string());
    }
    error
        .get("message")
        .and_then(serde_json::Value::as_str)
        .filter(|message| !message.trim().is_empty())
        .map(str::to_string)
}

fn http_client() -> Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_millis(2500))
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("build daemon http client")
}

/// Process-wide client for the local daemon and the paired coordinator.
/// Building a client walks the OS TLS trust store (about 250ms of CPU on a
/// busy Mac), and the daemon itself loads a `DaemonClient` on request paths
/// such as the messenger bridge's actor refresh, so every caller shares one
/// instead of paying that per round trip. Timeouts stay per-request, and the
/// client holds no other mutable state, so sharing is safe.
fn shared_http_client() -> Client {
    static CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| http_client().unwrap_or_else(|_| Client::new()))
        .clone()
}

/// First reachable coordinator base URL: cached LAN URLs first (300ms
/// each), then `coordinator_url` with the historical 2.5s budget. Shared
/// by REST (`from_network`) and the attach WebSocket so every coordinator
/// round trip uses one route decision per invocation. A malformed cached
/// LAN entry is skipped; a malformed `coordinator_url` is a config error.
pub fn coordinator_base(network: &crate::federation::Network) -> Result<String> {
    coordinator_base_with_timeout(network, None)
}

fn coordinator_base_with_timeout(
    network: &crate::federation::Network,
    timeout: Option<Duration>,
) -> Result<String> {
    let started = Instant::now();
    let probe = shared_http_client();
    let mut candidates = network.coordinator_lan_routes();
    candidates.push(network.coordinator_url.clone());
    let tail = candidates.len().saturating_sub(1);
    let mut error = String::from("no coordinator route configured");
    // a coordinator restart refuses connections for about 30s; keep probing
    // through that window so callers never see it as an outage.
    let restart_grace = Duration::from_secs(if cfg!(test) { 0 } else { 45 });
    'attempt: loop {
        for (index, candidate) in candidates.iter().enumerate() {
            let base = match normalize_coordinator_base(candidate) {
                Ok(base) => base,
                Err(parse) => {
                    if index == tail {
                        return Err(parse);
                    }
                    continue;
                }
            };
            let mut budget = if index == tail {
                Duration::from_millis(2500)
            } else {
                crate::federation::LAN_ROUTE_PROBE_TIMEOUT
            };
            if let Some(timeout) = timeout {
                budget = budget.min(timeout.saturating_sub(started.elapsed()));
                if budget.is_zero() {
                    break;
                }
            }
            match probe.get(format!("{base}/health")).timeout(budget).send() {
                Ok(_) => return Ok(base),
                // keep the transport cause (refusal, timeout, reset) for incident diagnosis.
                Err(failed) => error = format!("{:#}", anyhow::Error::new(failed)),
            }
        }
        let within_caller_budget = timeout.is_none_or(|limit| started.elapsed() < limit);
        if error.contains("onnection refused")
            && started.elapsed() < restart_grace
            && within_caller_budget
        {
            let pause = timeout.map_or(Duration::from_secs(1), |limit| {
                Duration::from_secs(1).min(limit.saturating_sub(started.elapsed()))
            });
            std::thread::sleep(pause);
            continue 'attempt;
        }
        bail!(
            "coordinator unreachable after {}ms ({error})",
            started.elapsed().as_millis()
        )
    }
}

fn normalize_coordinator_base(candidate: &str) -> Result<String> {
    let mut base = reqwest::Url::parse(candidate).context("parse coordinator URL")?;
    if !matches!(base.scheme(), "http" | "https") {
        bail!("unsupported coordinator URL scheme `{}`", base.scheme());
    }
    base.set_path("");
    base.set_query(None);
    base.set_fragment(None);
    Ok(base.as_str().trim_end_matches('/').to_string())
}

/// A plain 404 from a daemon. Right after a restart a daemon answers this for
/// a peer's live session until peers project again, so a caller holding an id
/// it just launched can treat it as not visible yet.
#[derive(Debug)]
pub struct DaemonNotFound(pub String);

impl std::fmt::Display for DaemonNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "daemon session was not found: {}", self.0)
    }
}

impl std::error::Error for DaemonNotFound {}

#[derive(Debug)]
struct DaemonHttpError {
    status: StatusCode,
    message: String,
}

impl std::fmt::Display for DaemonHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "daemon rejected request ({}): {}",
            self.status, self.message
        )
    }
}

impl std::error::Error for DaemonHttpError {}

#[derive(Clone, Debug)]
struct DaemonRequestReplayed;

impl std::fmt::Display for DaemonRequestReplayed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an earlier request had no confirmed outcome")
    }
}

pub(crate) fn daemon_rejected_before_write(error: &anyhow::Error) -> bool {
    !error.is::<DaemonRequestReplayed>()
        && matches!(daemon_rejection_status(error), Some(401 | 403 | 422))
}

/// The daemon answered 503: a dependency such as the cloud sidecar is restarting.
pub(crate) fn service_unavailable(error: &anyhow::Error) -> bool {
    use crate::fleet::FleetErrorCode as Code;
    error
        .downcast_ref::<DaemonHttpError>()
        .is_some_and(|http| http.status == StatusCode::SERVICE_UNAVAILABLE)
        || error
            .downcast_ref::<crate::fleet::FleetError>()
            .is_some_and(|fleet| {
                matches!(
                    fleet.code,
                    Code::SidecarUnavailable | Code::WriterUnavailable | Code::ZeroDisconnected
                )
            })
}

pub(crate) fn missing_route_policy(error: &anyhow::Error, method: &str, path: &str) -> bool {
    error.downcast_ref::<DaemonHttpError>().is_some_and(|http| {
        http.status == StatusCode::FORBIDDEN
            && http.message == format!("route authorization policy is missing for {method} {path}")
    })
}

/// HTTP status of a daemon rejection. 422 is the peer's settled answer.
/// A gateway status leaves the launch unknown.
pub(crate) fn daemon_rejection_status(error: &anyhow::Error) -> Option<u16> {
    if error.downcast_ref::<DaemonNotFound>().is_some() {
        return Some(StatusCode::NOT_FOUND.as_u16());
    }
    error
        .downcast_ref::<DaemonHttpError>()
        .map(|http| http.status.as_u16())
}

pub(crate) fn daemon_rejection_detail(error: &anyhow::Error) -> Option<String> {
    error
        .downcast_ref::<DaemonHttpError>()
        .map(|http| http.message.clone())
}

pub(crate) fn draining_daemon_started_at(error: &anyhow::Error) -> Option<u64> {
    let http = error.downcast_ref::<DaemonHttpError>()?;
    matches!(http.status.as_u16(), 400 | 422 | 503)
        .then(|| {
            http.message.split_once(
                "daemon is shutting down; retry the launch on the next daemon (started_at=",
            )
        })
        .flatten()
        .and_then(|(_, rest)| rest.split_once(')'))
        .and_then(|(value, _)| value.parse::<u64>().ok())
}

pub(crate) fn retry_launch_after_restart<T>(
    machine: Option<&str>,
    timeout: Option<Duration>,
    mut launch: impl FnMut() -> Result<T>,
) -> Result<T> {
    let started = Instant::now();
    let error = match launch() {
        Ok(result) => return Ok(result),
        Err(error) => error,
    };
    let Some(previous) = draining_daemon_started_at(&error) else {
        return Err(error);
    };
    const RESTART_RETRY_BUDGET: Duration = Duration::from_secs(150);
    let budget = timeout
        .map(|timeout| timeout.saturating_sub(started.elapsed()))
        .unwrap_or(RESTART_RETRY_BUDGET)
        .min(RESTART_RETRY_BUDGET);
    let deadline = Instant::now() + budget;
    let machine = machine
        .map(|machine| {
            resolve_machine_id_with_timeout(machine, Some(budget))?
                .with_context(|| format!("resolve restarting machine `{machine}`"))
        })
        .transpose()?;
    let local = machine
        .as_deref()
        .is_none_or(|machine| crate::machine::this_machine_id().as_deref() == Some(machine));
    eprintln!("note: daemon is restarting; waiting for its next start before retrying the launch");
    while Instant::now() < deadline {
        let probe_budget = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(3));
        let probe = || -> Result<u64> {
            let probe_started = Instant::now();
            if local {
                let client = DaemonClient::load_without_waiting()?;
                let response = client
                    .authed(client.client.get(client.url("/health")))?
                    .timeout(probe_budget)
                    .send()?
                    .error_for_status()?;
                return response
                    .headers()
                    .get("x-team-machine-started-at")
                    .context("daemon health has no start timestamp")?
                    .to_str()?
                    .parse()
                    .context("invalid daemon start timestamp");
            }
            let client = DaemonClient::load_fleet_with_timeout(Some(probe_budget))?;
            let response = client
                .authed(
                    client
                        .client
                        .post(client.url(&format!(
                            "/api/machines/{}/version",
                            machine.as_deref().context("missing target machine")?
                        )))
                        .json(&serde_json::json!({})),
                )?
                .timeout(
                    probe_budget
                        .saturating_sub(probe_started.elapsed())
                        .max(Duration::from_millis(1)),
                )
                .send()?
                .error_for_status()?;
            let value: Value = response.json()?;
            anyhow::ensure!(
                value["machine_id"].as_str() == machine.as_deref(),
                "daemon health names a different machine"
            );
            value["payload"]["started_at"]
                .as_u64()
                .context("daemon version has no start timestamp")
        };
        if probe().is_ok_and(|current| current != previous) {
            return launch();
        }
        std::thread::sleep(
            Duration::from_millis(250).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    Err(crate::commands::spawn::no_launch_submitted_error(
        error.context(format!(
            "daemon did not restart within {}s of refusing the launch; nothing was started, resubmit once it serves",
            started.elapsed().as_secs()
        )),
    ))
}

#[cfg(test)]
pub(crate) fn daemon_rejection_for_test(status: u16, message: &str) -> anyhow::Error {
    anyhow::Error::new(DaemonHttpError {
        status: StatusCode::from_u16(status).expect("http status"),
        message: message.to_string(),
    })
}

pub fn session_path(session: &str, suffix: &str) -> String {
    let suffix = suffix.trim_start_matches('/');
    if suffix.is_empty() {
        format!("/api/sessions/{session}")
    } else {
        format!("/api/sessions/{session}/{suffix}")
    }
}

/// Post one message into a session through the daemon. The daemon is the
/// single safe-send decision point (it is what knows whether human input is
/// pending), so every caller that delivers text — `tm send`, and the wake a
/// finished `tm wait` job delivers — goes through here rather than reaching
/// for the control socket directly.
#[allow(clippy::too_many_arguments)]
pub fn post_send(
    session: &str,
    machine: Option<&str>,
    text: &str,
    enter: bool,
    source_session: Option<&str>,
    client_message_id: Option<&str>,
    priority: crate::delivery::SendPriority,
    wake_cold: bool,
) -> Result<crate::delivery::SendDelivery> {
    post_send_before_dispatch(
        session,
        machine,
        text,
        enter,
        source_session,
        client_message_id,
        priority,
        wake_cold,
        || Ok(()),
    )
}

// this marker proves that no mutating HTTP request was attempted.
#[derive(Debug)]
pub(crate) struct SendNotDispatched;

impl std::fmt::Display for SendNotDispatched {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("message was not dispatched")
    }
}

impl std::error::Error for SendNotDispatched {}

/// The send request failed after it may have reached the recipient's daemon,
/// so whether the words landed is unknown. Carries the whole receipt line.
#[derive(Debug)]
pub(crate) struct SendUnconfirmed(String);

impl std::fmt::Display for SendUnconfirmed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for SendUnconfirmed {}

#[allow(clippy::too_many_arguments)]
pub(crate) fn post_send_before_dispatch(
    session: &str,
    machine: Option<&str>,
    text: &str,
    enter: bool,
    source_session: Option<&str>,
    client_message_id: Option<&str>,
    priority: crate::delivery::SendPriority,
    wake_cold: bool,
    before_dispatch: impl FnOnce() -> Result<()>,
) -> Result<crate::delivery::SendDelivery> {
    let not_delivered = crate::delivery::SendOutcome::NotDelivered.label();
    ensure_local_session_machine(session, machine)
        .with_context(|| format!("{not_delivered} to {session}"))?;
    // registration belongs to the sending host before the daemon relays to peers.
    let client = if source_session
        .and_then(crate::service_sender::registration_name)
        .is_some()
    {
        DaemonClient::load()
    } else {
        DaemonClient::load_for_session_with_reconnect(session, Duration::from_secs(17))
    }
    .context(SendNotDispatched)
    .with_context(|| format!("{not_delivered} to {session}: its daemon is unavailable"))?;
    before_dispatch()
        .context(SendNotDispatched)
        .with_context(|| format!("{not_delivered} to {session}"))?;
    // only an agent's non-urgent send is deduplicated by the daemon
    let deduplicated =
        source_session.is_some() && priority != crate::delivery::SendPriority::Urgent;
    let post = if deduplicated {
        DaemonClient::post_json_idempotent
    } else {
        DaemonClient::post_json
    };
    post(
        &client,
        &session_path(session, "send"),
        &serde_json::json!({
            "text": text,
            "enter": enter,
            "source_session": source_session,
            "client_message_id": client_message_id,
            "priority": priority,
            "wake_cold": wake_cold,
        }),
    )
    .map_err(|error| {
        if let Some(fleet) = error.downcast_ref::<crate::fleet::FleetError>()
            && fleet.not_dispatched()
        {
            return error.context(format!(
                "{not_delivered} to {session}: nothing was dispatched. To send now, address \
                 a canonical session ID you already know instead of the slug"
            ));
        }
        // a 4xx is the daemon's settled refusal; anything else may have landed.
        if daemon_rejection_status(&error)
            .is_some_and(|status| (400..500).contains(&status) && !matches!(status, 408 | 429))
        {
            return error.context(format!(
                "{not_delivered} to {session}: its daemon refused it"
            ));
        }
        // the target daemon claims an agent's (sender, recipient, words)
        // for recent_sends::WINDOW_MS and releases the claim when delivery
        // fails, so re-running the same send is the safe retry.
        let next = if deduplicated {
            format!(
                "re-run the same tm send within {} minutes; a copy that already landed is \
                 recognized and not delivered twice",
                crate::recent_sends::WINDOW_MS / 60_000
            )
        } else {
            format!(
                "check tm show turns {} --last 1 before resending",
                crate::activity::shell_quote(session)
            )
        };
        error.context(SendUnconfirmed(format!(
            "unconfirmed for {session}: the request failed after it may have reached its \
             daemon. {next}"
        )))
    })
}

/// The cold-target rule for text that does not pass through the daemon's
/// send path as the agent: `tm session answer` and `tm session command` (the wrapper socket)
/// and a scheduled `tm session wake --in` (delivered later by a service). `delay_ms`
/// is how long until the text lands. Only an agent session's own call is
/// checked, the same split the daemon draws with `SendOrigin`.
pub fn ensure_warm_target(session: &str, delay_ms: u64, wake_cold: bool) -> Result<()> {
    if wake_cold || crate::authorization::current_session().is_none() {
        return Ok(());
    }
    let record = resolve_session_record(session)?;
    let now = crate::session::now_ms();
    match crate::delivery::cold_idle_ms(&record, now, now.saturating_add(delay_ms)) {
        Some(idle_ms) if delay_ms > 0 => anyhow::bail!(
            "not scheduled: {session} would be idle {} when this wake fires, so its prompt cache would be cold and the wake would re-read its whole context at full cost. pass --wake-cold to schedule it anyway.",
            crate::commands::format_age(idle_ms)
        ),
        Some(idle_ms) => {
            anyhow::bail!("{}", crate::delivery::cold_target_refusal(session, idle_ms))
        }
        None => Ok(()),
    }
}

pub fn get_session_view(session: &str, machine: Option<&str>) -> Result<Value> {
    ensure_local_session_machine(session, machine)?;
    let client = DaemonClient::load_for_session(session)?;
    get_session_view_with_client(&client, session, machine)
}

/// Resolve a session reference (id, prefix, alias, or slug) to a SessionRecord.
/// An ended local record can still share a bare name with a live peer.
pub fn resolve_session_record(session: &str) -> Result<crate::session::SessionRecord> {
    let resolved = crate::session::resolve_id(session)?;
    let client = match crate::session::load_record(&resolved) {
        Ok(record)
            if record.state == crate::state::State::Exited
                && !crate::session_id::is_canonical(session)
                && crate::names::validate_explicit_slug(session).is_ok() =>
        {
            DaemonClient::load_fleet()?
        }
        Ok(record) => return Ok(record),
        Err(_) => DaemonClient::load_for_session(session)?,
    };
    let view = session_lookup_context(
        get_session_view_with_client(&client, session, None),
        session,
        None,
    )?;
    serde_json::from_value(view).context("parse remote session record from daemon")
}

pub fn get_session_view_with_client(
    client: &DaemonClient,
    session: &str,
    machine: Option<&str>,
) -> Result<Value> {
    let view: Value = client.get_json(&session_path(session, ""))?;
    ensure_machine(&view, machine)?;
    Ok(view)
}

/// Same read with a caller bound instead of the client's 120s default. Remote
/// resume and its readiness wait use this: the coordinator retries a stalled
/// SessionView through about 31s internally, so an unbounded read parks a
/// caller silently past the point where the wait loop or the resume itself
/// has already given up.
pub fn get_session_view_with_client_and_timeout(
    client: &DaemonClient,
    session: &str,
    machine: Option<&str>,
    timeout: Duration,
) -> Result<Value> {
    let view: Value = client.get_json_with_timeout(&session_path(session, ""), timeout)?;
    ensure_machine(&view, machine)?;
    Ok(view)
}

/// canonical controls resolve and authorize at the owner; unresolved names
/// and explicit machine assertions still require their verified view.
pub(crate) fn ensure_session_machine_with_client(
    client: &DaemonClient,
    session: &str,
    machine: Option<&str>,
) -> Result<()> {
    if machine.is_some() || !crate::session_id::is_canonical(session) {
        get_session_view_with_client(client, session, machine)?;
    }
    Ok(())
}

/// The daemon's typed error for one session read, when the failure carries a
/// fleet envelope as opposed to a transport or config failure with no route
/// decision in it.
pub fn fleet_error_code(error: &anyhow::Error) -> Option<crate::fleet::FleetErrorCode> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<crate::fleet::FleetError>())
        .map(|fleet| fleet.code)
}

/// add neutral context after a local lookup failed without obscuring a typed
/// unavailable authority or claiming that a failed daemon operation proved absence.
pub(crate) fn session_lookup_context<T>(
    result: Result<T>,
    session: &str,
    local_error: Option<&anyhow::Error>,
) -> Result<T> {
    result.map_err(|error| session_lookup_error(error, session, local_error))
}

/// [`session_lookup_context`] for a daemon error a caller already holds, such
/// as one it inspects before falling back to a native archive.
pub(crate) fn session_lookup_error(
    error: anyhow::Error,
    session: &str,
    local_error: Option<&anyhow::Error>,
) -> anyhow::Error {
    if remote_authority_unavailable(&error) {
        return error;
    }
    let context = match local_error {
        Some(local_error) => format!(
            "could not read session `{session}` via the daemon (local lookup failed: {local_error:#})"
        ),
        None => format!("could not read session `{session}` via the daemon"),
    };
    let wait_job = session.len() == 8
        && session.starts_with("w-")
        && session[2..].bytes().all(|byte| byte.is_ascii_hexdigit());
    if wait_job {
        return error.context(format!(
            "{context}; `{session}` is a wait job, read it with `tm wait {session}`"
        ));
    }
    error.context(context)
}

/// True when the daemon positively reports the session's remote authority is
/// known but unavailable: no route, a down sidecar or writer, a missed
/// deadline, or a cloud command still pending, failed, or expired. Only a
/// confirmed `UnknownTarget` (or a transport error with no envelope at all)
/// may fall back to requester-local state; anything else must surface the
/// original error with its command id, outcome, and route detail intact.
pub fn remote_authority_unavailable(error: &anyhow::Error) -> bool {
    match fleet_error_code(error) {
        None => owner_busy_refusal(error),
        Some(crate::fleet::FleetErrorCode::UnknownTarget) => false,
        Some(_) => true,
    }
}

pub(crate) fn remote_or_local_archive<T>(
    result: Result<T>,
    read_archive: impl FnOnce(anyhow::Error) -> Result<T>,
) -> Result<T> {
    result.or_else(|error| {
        if remote_authority_unavailable(&error) {
            return Err(error);
        }
        read_archive(error)
    })
}

/// the owner answered 503 `owner busy` (view or in-flight admission cap). It
/// is a live owner shedding load, not a miss: the requester must surface the
/// busy reply instead of falling back to a stale or absent local copy.
pub(crate) fn owner_busy_refusal(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<DaemonHttpError>().is_some_and(|http| {
            http.status == StatusCode::SERVICE_UNAVAILABLE && http.message.contains("owner busy:")
        })
    })
}

/// true when a failed transcript page read is worth one more identical read
/// from the same cursor: the owner may still be alive and the read has no
/// side effects. covers a client-side read timeout with budget left, a typed
/// cloud-lane deadline, the coordinator's federation-lane transport
/// diagnostics after its own retries (`peer_data_request` /
/// `route_remote_data_request` in `serve.rs`, surfaced as a plain 503
/// `remote Transcript read failed: ...` because `ApiError` carries no fleet
/// envelope), and an owner-side rotation in progress, which settles while the
/// waiter resumes the same cursor. anything else (auth refusals, malformed
/// bodies, protocol errors, truncation, a wrong owner) stays terminal, so a
/// refusal never spins into a verdict it never earned.
pub fn is_retryable_transcript_read_error(error: &anyhow::Error) -> bool {
    // a live owner shedding load (in-flight or view cap) is not a lost route.
    // the waited command is still running; resume the same cursor.
    if owner_busy_refusal(error) {
        return true;
    }
    if let Some(code) = fleet_error_code(error) {
        return code == crate::fleet::FleetErrorCode::DeadlineExceeded;
    }
    if let Some(http) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<DaemonHttpError>())
    {
        // the caller's own daemon could not resolve its authority for a moment
        // (configuration mid-edit); the bearer is fine and the read resumes.
        if http.status == StatusCode::SERVICE_UNAVAILABLE
            && http.message == crate::authorization::AUTHORITY_UNAVAILABLE_REPLY
        {
            return true;
        }
        let Some(diagnostic) = http.message.strip_prefix("remote Transcript read failed: ") else {
            return false;
        };
        return http.status == StatusCode::SERVICE_UNAVAILABLE
            && (diagnostic.contains(crate::transcript::PTY_ROTATION_RETRY_MESSAGE)
                || diagnostic == "remote data request timed out"
                || peer_link_unavailable(diagnostic)
                || diagnostic
                    .strip_prefix("remote Transcript for ")
                    .and_then(|rest| rest.strip_suffix(" busy: at in-flight cap; retry"))
                    .is_some_and(|session| {
                        !session.is_empty() && !session.chars().any(char::is_whitespace)
                    }));
    }
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|http| http.is_timeout())
    })
}

pub(crate) fn stop_request_error(
    error: anyhow::Error,
    session: &str,
    local_error: &anyhow::Error,
) -> anyhow::Error {
    if let Some(http) = error.downcast_ref::<DaemonHttpError>()
        && http.status == StatusCode::CONFLICT
    {
        return anyhow::anyhow!("{}", http.message);
    }
    session_lookup_error(error, session, Some(local_error))
}

/// federation lifecycle errors use plain 502 replies. only link loss and a
/// missed acknowledgement permit another idempotent stop; owner refusals stay
/// terminal even when their text mentions a network failure.
pub(crate) fn is_retryable_stop_transport_error(error: &anyhow::Error) -> bool {
    if let Some(code) = fleet_error_code(error) {
        return matches!(
            code,
            crate::fleet::FleetErrorCode::EnqueuedUnacknowledged
                | crate::fleet::FleetErrorCode::CommandExpired
        );
    }
    let Some(http) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<DaemonHttpError>())
    else {
        return false;
    };
    http.status == StatusCode::BAD_GATEWAY
        && (http.message == "remote request timed out" || peer_link_unavailable(&http.message))
}

fn peer_link_unavailable(message: &str) -> bool {
    message == "peer connection closed"
        || message
            .strip_prefix("no connected peer owns session `")
            .and_then(|rest| rest.strip_suffix('`'))
            .is_some_and(crate::session_id::is_canonical)
        || message
            .strip_prefix("peer ")
            .and_then(|rest| rest.strip_suffix(" is offline"))
            .is_some_and(|id| !id.is_empty() && !id.chars().any(char::is_whitespace))
}

pub fn ensure_local_session_machine(session: &str, machine: Option<&str>) -> Result<()> {
    if machine.is_none() {
        return Ok(());
    }
    let id = crate::session::resolve_id(session).unwrap_or_else(|_| session.to_string());
    let Ok(record) = crate::session::load_record(&id) else {
        return Ok(());
    };
    let view = serde_json::to_value(record)?;
    ensure_machine(&view, machine)
}

pub fn ensure_machine(view: &Value, machine: Option<&str>) -> Result<()> {
    let Some(expected) = machine else {
        return Ok(());
    };
    let actual = view.get("machine_id").and_then(Value::as_str);
    if actual == Some(expected) {
        return Ok(());
    }
    // Resolve label/alias to a machine id so `--machine alpha-24` works even
    // though the record stores `mc-demo00000004`.
    if let Ok(Some(id)) = resolve_machine_id(expected)
        && actual == Some(&id)
    {
        return Ok(());
    }
    // Resolve the actual machine id to a label for a readable error.
    let actual_label = actual
        .and_then(label_for_machine_id)
        .unwrap_or_else(|| actual.unwrap_or("(unknown)").to_string());
    bail!("session belongs to machine {actual_label}, not {expected}",)
}

/// Look up the human label for a machine id (local or peer).
pub(crate) fn label_for_machine_id(id: &str) -> Option<String> {
    if let Ok(m) = crate::machine::Machine::load_or_init()
        && m.id() == id
    {
        return Some(m.label().to_string());
    }
    for peer in crate::federation::PeerRecord::load_all().unwrap_or_default() {
        if peer.machine_id == id {
            return Some(peer.label);
        }
    }
    None
}

/// Resolve a human reference (label, hostname, alias, or machine id) to a
/// concrete federated machine id. Checks the local machine first, then
/// paired peers. Returns `Ok(None)` when nothing matches.
pub(crate) fn resolve_machine_id(query: &str) -> Result<Option<String>> {
    resolve_machine_id_with_timeout(query, None)
}

pub(crate) fn resolve_machine_id_with_timeout(
    query: &str,
    timeout: Option<Duration>,
) -> Result<Option<String>> {
    resolve_machine_id_using(query, timeout, DaemonClient::load_fleet_with_timeout, false)
}

/// machine-name resolution precedes launch admission, so it needs the same
/// authenticated reconnect grace as the launch itself.
pub(crate) fn resolve_machine_id_for_spawn(
    query: &str,
    timeout: Option<Duration>,
) -> Result<Option<String>> {
    resolve_machine_id_using(query, timeout, DaemonClient::load_fleet_for_spawn, true)
}

fn resolve_machine_id_using(
    query: &str,
    timeout: Option<Duration>,
    load_client: fn(Option<Duration>) -> Result<DaemonClient>,
    for_spawn: bool,
) -> Result<Option<String>> {
    let started = Instant::now();
    let q = query.trim();
    if q.is_empty() {
        return Ok(None);
    }
    let ql = q.to_ascii_lowercase();

    // 1. Exact machine id — already resolved.
    if q.starts_with("mc-") {
        return Ok(Some(q.to_string()));
    }

    // 2. Local machine.
    if let Ok(m) = crate::machine::Machine::load_or_init() {
        if q == m.id()
            || ql == m.label().to_ascii_lowercase()
            || ql == m.hostname.to_ascii_lowercase()
        {
            return Ok(Some(m.id().to_string()));
        }
        if matches!(ql.as_str(), "self" | "local" | "me") {
            return Ok(Some(m.id().to_string()));
        }
    }

    // 3. Paired peers, configured/learned labels, then coordinator-projected
    // fleet machines (case-insensitive). A participant's local peer registry
    // contains only its coordinator, so sibling labels used to require a live
    // projection row. durable labels name a known member without that row.
    let mut hits: Vec<(String, String)> = Vec::new(); // (id, label)
    for peer in crate::federation::PeerRecord::load_all().unwrap_or_default() {
        if peer.label.to_ascii_lowercase() == ql || peer.machine_id == q {
            hits.push((peer.machine_id, peer.label));
        }
    }
    for (id, label) in crate::fleet::durable_member_labels() {
        if label.to_ascii_lowercase() == ql || id == q {
            hits.push((id, label));
        }
    }
    let projected_machines = if hits.is_empty() {
        let machines = load_client(timeout).and_then(|client| {
            let timeout = timeout.map(|timeout| timeout.saturating_sub(started.elapsed()));
            if for_spawn {
                crate::commands::list::known_machines_for_spawn(&client, timeout)
            } else {
                crate::commands::list::known_machines_with_timeout(&client, timeout)
            }
        });
        // bounded callers must not turn a failed read into an unresolved label
        // and then submit a launch after its deadline.
        let machines = if timeout.is_some() {
            machines?
        } else {
            machines.unwrap_or_default()
        };
        machines
            .into_iter()
            .map(|machine| (machine.machine_id, machine.label))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    for (id, label) in &projected_machines {
        if label.to_ascii_lowercase() == ql || id == q {
            hits.push((id.clone(), label.clone()));
        }
    }
    if hits.is_empty() {
        // a short unique fragment is convenient in a shell, for example `64`
        // for `primary-64`. never choose from an ambiguous fragment.
        if let Ok(machine) = crate::machine::Machine::load_or_init()
            && (machine.id().to_ascii_lowercase().contains(&ql)
                || machine.label().to_ascii_lowercase().contains(&ql)
                || machine.hostname.to_ascii_lowercase().contains(&ql))
        {
            hits.push((machine.id().to_string(), machine.label().to_string()));
        }
        for peer in crate::federation::PeerRecord::load_all().unwrap_or_default() {
            if peer.machine_id.to_ascii_lowercase().contains(&ql)
                || peer.label.to_ascii_lowercase().contains(&ql)
            {
                hits.push((peer.machine_id, peer.label));
            }
        }
        for (id, label) in projected_machines {
            if id.to_ascii_lowercase().contains(&ql) || label.to_ascii_lowercase().contains(&ql) {
                hits.push((id, label));
            }
        }
    }
    hits.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    hits.dedup_by(|left, right| left.0 == right.0);
    match hits.as_slice() {
        [(id, _label)] => Ok(Some(id.clone())),
        [] => Ok(None),
        many => {
            let labels = many
                .iter()
                .map(|(id, label)| format!("{label} ({id})"))
                .collect::<Vec<_>>()
                .join(", ");
            bail!("`--machine {q}` is ambiguous; matches: {labels}")
        }
    }
}

pub(crate) struct MachineSessionsQuery<'a> {
    pub machine_id: &'a str,
    pub ended: bool,
    pub recent_exited: usize,
    /// Only fill `recent_exited` from sessions that stopped at or after this,
    /// so the owner scans the archives inside the window instead of sorting
    /// every archive it has ever written.
    pub recent_exited_since_ms: Option<u64>,
    pub kind: &'a str,
    pub since_ms: Option<u64>,
    pub limit: Option<usize>,
    pub model: Option<&'a str>,
    pub session: Option<&'a str>,
    pub closed_only: bool,
}

pub(crate) fn machine_sessions_path(options: MachineSessionsQuery<'_>) -> Result<String> {
    let mut url = reqwest::Url::parse("http://team-machine.invalid")?;
    url.set_path(&format!("/api/machines/{}/sessions", options.machine_id));
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("all", "true");
        query.append_pair("ended", if options.ended { "true" } else { "false" });
        if options.recent_exited > 0 {
            query.append_pair("recent_exited", &options.recent_exited.to_string());
            if let Some(since_ms) = options.recent_exited_since_ms {
                query.append_pair("recent_exited_since_ms", &since_ms.to_string());
            }
        }
        query.append_pair("kind", options.kind);
        if options.closed_only {
            query.append_pair("closed_only", "true");
        }
        if let Some(since_ms) = options.since_ms {
            query.append_pair("since_ms", &since_ms.to_string());
        }
        if let Some(limit) = options.limit {
            query.append_pair("limit", &limit.to_string());
        }
        if let Some(model) = options
            .model
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            query.append_pair("model", model);
        }
        if let Some(session) = options
            .session
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            query.append_pair("session", session);
        }
    }
    Ok(match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    use super::{DaemonClient, http_client};

    #[test]
    fn paired_clients_preserve_credential_scope_and_report_unknown_authority() {
        {
            use std::io::Read as _;

            let (mut guard, _temporary) = crate::test_env::EnvGuard::temp_state_home();
            guard.remove_var("TM_SESSION");
            guard.remove_var("TM_TOKEN");
            for source in [
                "service:ci-router",
                "cli@fixture",
                "service:ci-router@host-a",
            ] {
                let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
                let address = listener.local_addr().unwrap();
                network_with_routes(Vec::new(), &format!("http://{address}"))
                    .persist()
                    .unwrap();
                let info = crate::serve::ServeInfo {
                    pid: std::process::id(),
                    addr: address.to_string(),
                    token: Some("fixture-local-token".into()),
                    isolated: false,
                };
                std::fs::write(
                    crate::paths::serve_info_path().unwrap(),
                    serde_json::to_vec(&info).unwrap(),
                )
                .unwrap();
                let server = thread::spawn(move || {
                    loop {
                        let (mut stream, mut request) =
                            crate::test_loopback::accept_http_request(&listener, "");
                        if request.starts_with(b"GET /health ") {
                            write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                        )
                        .unwrap();
                            continue;
                        }
                        if !request.starts_with(b"POST /api/sessions/r99999/send ") {
                            continue;
                        }
                        let end = request
                            .windows(4)
                            .position(|bytes| bytes == b"\r\n\r\n")
                            .unwrap()
                            + 4;
                        let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let length: usize = headers
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .unwrap()
                            .trim()
                            .parse()
                            .unwrap();
                        while request.len() < end + length {
                            let mut chunk = [0; 1024];
                            let read = stream.read(&mut chunk).unwrap();
                            assert_ne!(read, 0, "incomplete send body");
                            request.extend_from_slice(&chunk[..read]);
                        }
                        let body: serde_json::Value =
                            serde_json::from_slice(&request[end..end + length]).unwrap();
                        let response = r#"{"status":"delivered"}"#;
                        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
                        return (headers, body);
                    }
                });
                let delivery = super::post_send(
                    "r99999",
                    None,
                    "fixture notice",
                    true,
                    Some(source),
                    None,
                    crate::delivery::SendPriority::Regular,
                    false,
                )
                .unwrap();
                assert_eq!(delivery, crate::delivery::SendDelivery::Delivered);
                let (headers, body) = server.join().unwrap();
                assert_eq!(body["source_session"], source);
                assert_eq!(body["text"], "fixture notice");
                let local_auth = headers.contains("authorization: bearer fixture-local-token\r\n");
                let peer_auth =
                    headers.contains(&format!("{}:", crate::federation::MACHINE_ID_HEADER));
                let registration = source == "service:ci-router";
                assert_eq!(local_auth, registration, "{headers}");
                assert_eq!(peer_auth, !registration, "{headers}");
            }
        }

        {
            let (_guard, _temporary) = crate::test_env::EnvGuard::temp_state_home();
            let mut network = crate::federation::Network {
                network_id: "network-original".to_string(),
                name: "test".to_string(),
                coordinator_url: "http://127.0.0.1:7777".to_string(),
                machine_token: "before-rotation".to_string().into(),
                joined_at_ms: 1,
                trust_fingerprint: "original-coordinator-key".to_string(),
                encryption_enrollment: None,
                coordinator_lan_urls: Vec::new(),
            };
            network.persist().expect("persist original network");
            // `from_base`, not `from_network`: this test signs requests, it
            // must not probe the network.
            let client =
                DaemonClient::from_base("http://127.0.0.1:7777", &network).expect("paired client");
            let machine = crate::machine::Machine::load_or_init().expect("machine");
            for token in ["before-rotation", "after-rotation"] {
                network.machine_token = token.to_string().into();
                network.persist().expect("persist current token");
                let request = client
                    .authed(client.client.post(client.url("/api/machines/peer/version")))
                    .expect("authenticate request")
                    .build()
                    .expect("build request");
                let headers = request.headers();
                assert_eq!(headers[crate::federation::MACHINE_TOKEN_HEADER], token);
                let timestamp = headers[crate::federation::MACHINE_SIGNED_AT_HEADER]
                    .to_str()
                    .unwrap()
                    .parse()
                    .unwrap();
                crate::machine::verify_signature(
                    &machine.keypair.public,
                    &crate::federation::hello_signing_payload(machine.id(), token, timestamp),
                    headers[crate::federation::MACHINE_SIGNATURE_HEADER]
                        .to_str()
                        .unwrap(),
                )
                .expect("signature binds the current token");
            }
            for field in ["network", "coordinator", "trust"] {
                let mut changed = network.clone();
                match field {
                    "network" => changed.network_id = "different-network".to_string(),
                    "coordinator" => changed.coordinator_url = "http://127.0.0.1:8888".to_string(),
                    _ => changed.trust_fingerprint = "different-key".to_string(),
                }
                changed.persist().expect("replace network identity");
                assert!(
                    client
                        .authed(client.client.get(client.url("/health")))
                        .is_err(),
                    "must not send replacement credentials to a cached destination after {field} changes"
                );
            }
            crate::federation::Network::remove().expect("leave fixture network");
            assert!(
                client
                    .authed(client.client.get(client.url("/health")))
                    .is_err()
            );
        }

        {
            let target = TcpListener::bind(("127.0.0.1", 0)).expect("target listener");
            target.set_nonblocking(true).expect("nonblocking target");
            let target_addr = target.local_addr().expect("target address");
            let origin = TcpListener::bind(("127.0.0.1", 0)).expect("origin listener");
            let origin_addr = origin.local_addr().expect("origin address");
            let server = thread::spawn(move || {
                let (mut stream, _head) =
                    crate::test_loopback::accept_http_request(&origin, "GET /artifact ");
                write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/stolen\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .expect("write redirect");
            });
            let response = http_client()
                .expect("coordinator client")
                .get(format!("http://{origin_addr}/artifact"))
                .send()
                .expect("redirect response");

            assert_eq!(response.status(), reqwest::StatusCode::FOUND);
            server.join().expect("server thread");
            thread::sleep(Duration::from_millis(50));
            // Any process can connect to a listening loopback port, and something on
            // this fleet and on the CI runner sweeps the ephemeral range, so "nobody
            // connected" is not the property under test. What matters is that
            // nothing asked for the redirect target.
            loop {
                match target.accept() {
                    Ok((stream, _)) => {
                        stream
                            .set_nonblocking(false)
                            .expect("make probe connection blocking");
                        stream
                            .set_read_timeout(Some(Duration::from_millis(200)))
                            .expect("set probe read timeout");
                        let mut line = String::new();
                        let _ = BufReader::new(stream).read_line(&mut line);
                        assert!(
                            !line.contains("/stolen"),
                            "redirect must not be followed: {line:?}"
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) => panic!("drain redirect target: {error}"),
                }
            }
        }

        {
            for code in [
                crate::fleet::FleetErrorCode::RouteUnavailable,
                crate::fleet::FleetErrorCode::SidecarUnavailable,
                crate::fleet::FleetErrorCode::WriterUnavailable,
                crate::fleet::FleetErrorCode::DeadlineExceeded,
                crate::fleet::FleetErrorCode::EnqueuedUnacknowledged,
                crate::fleet::FleetErrorCode::CommandFailed,
                crate::fleet::FleetErrorCode::CommandExpired,
                crate::fleet::FleetErrorCode::AmbiguousTarget,
            ] {
                let error = fleet_error(code, "remote authority is known but unavailable");
                assert!(
                    super::remote_authority_unavailable(&error),
                    "{code:?} must not fall back to requester-local state"
                );
                // the outcome must survive one layer of context, which is how the
                // CLI wraps daemon errors on the way out.
                let wrapped = error.context("read peer session");
                assert!(super::remote_authority_unavailable(&wrapped));
            }
        }
    }

    fn network_with_routes(lan: Vec<String>, coordinator_url: &str) -> crate::federation::Network {
        crate::federation::Network {
            network_id: "net-test".to_string(),
            name: "test".to_string(),
            coordinator_url: coordinator_url.to_string(),
            machine_token: "token".to_string().into(),
            joined_at_ms: 1,
            trust_fingerprint: "fingerprint".to_string(),
            encryption_enrollment: None,
            coordinator_lan_urls: lan,
        }
    }

    fn fleet_error(code: crate::fleet::FleetErrorCode, message: &str) -> anyhow::Error {
        anyhow::Error::new(crate::fleet::FleetError::new(code, message))
    }
}
