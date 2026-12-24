//! a machine without a relay shares through the relay of someone it joined. it holds one connection there, and that relay passes packets it cannot open to it and back.

use super::member::{Membership, Packet};
use super::*;
use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt, StreamExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message as WsMessage;

pub(crate) const MAX_FRAME: usize = 1 << 20;
const MAX_ROUTES: usize = 256;
const MAX_STREAMS: usize = 64;
// the relay pings every minute
const SILENCE: Duration = Duration::from_secs(150);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Frame {
    Routes(BTreeSet<String>),
    Open {
        stream: u64,
        packet: Packet,
        follow: bool,
    },
    Data {
        stream: u64,
        packet: Packet,
    },
    End {
        stream: u64,
        refused: bool,
    },
}

enum Command {
    Open {
        stream: u64,
        packet: Packet,
        follow: bool,
        // `None` is a refusal from the host; a closed channel is a lost connection
        reply: mpsc::Sender<Option<Packet>>,
    },
    Close(u64),
}

static LINKS: Mutex<BTreeMap<String, mpsc::Sender<Command>>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

fn links() -> std::sync::MutexGuard<'static, BTreeMap<String, mpsc::Sender<Command>>> {
    LINKS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) enum Destination {
    Here(Packet),
    Away,
    Linked(Stream),
}

pub(crate) struct Stream {
    id: u64,
    commands: mpsc::Sender<Command>,
    replies: mpsc::Receiver<Option<Packet>>,
}

impl Stream {
    pub async fn next(&mut self) -> Option<Option<Packet>> {
        self.replies.recv().await
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.commands.try_send(Command::Close(self.id));
    }
}

impl Registry {
    fn owns(&self, id: &str) -> bool {
        self.devices.contains_key(id)
            || self
                .invitations
                .contains_key(id.strip_prefix("d_").unwrap_or(id))
    }

    fn routes(&self) -> BTreeSet<String> {
        self.invitations
            .iter()
            .filter(|(_, i)| i.expires > now_ms())
            .flat_map(|(id, _)| [id.clone(), format!("d_{id}")])
            .chain(self.devices.keys().cloned())
            .collect()
    }

    fn claim(&mut self, host: &str, mut routes: BTreeSet<String>) -> Result<()> {
        ensure!(
            routes.len() <= MAX_ROUTES
                && routes.iter().all(|id| {
                    let id = id.strip_prefix("d_").unwrap_or(id);
                    id.len() == 34
                        && id.starts_with("i_")
                        && id[2..].bytes().all(|b| b.is_ascii_hexdigit())
                }),
            "invalid routes"
        );
        routes.retain(|id| {
            !self.owns(id)
                && !self
                    .devices
                    .iter()
                    .any(|(other, d)| other != host && d.routes.contains(id))
        });
        let device = self.devices.get_mut(host).context("unavailable")?;
        if device.routes != routes {
            device.routes = routes;
            self.save()?;
        }
        Ok(())
    }
}

pub(crate) async fn open(packet: Packet, follow: bool) -> Result<Destination> {
    let id = packet.id.clone();
    let host = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let db = load()?;
        Ok(if db.owns(&id) {
            None
        } else {
            db.devices
                .into_iter()
                .find_map(|(host, d)| d.routes.contains(&id).then_some(host))
        })
    })
    .await??;
    let Some(host) = host else {
        return Ok(Destination::Here(packet));
    };
    let Some(commands) = links().get(&host).cloned() else {
        return Ok(Destination::Away);
    };
    let (reply, replies) = mpsc::channel(32);
    let stream = NEXT.fetch_add(1, Ordering::Relaxed);
    let command = Command::Open {
        stream,
        packet,
        follow,
        reply,
    };
    if commands.try_send(command).is_err() {
        return Ok(Destination::Away);
    }
    Ok(Destination::Linked(Stream {
        id: stream,
        commands,
        replies,
    }))
}

async fn claim(host: String, routes: BTreeSet<String>) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let _writer = WRITER
            .lock()
            .map_err(|_| anyhow::anyhow!("writer unavailable"))?;
        load()?.claim(&host, routes)
    })
    .await?
}

/// the relay owner's end of a host's connection.
pub(crate) async fn relay(host: String, mut socket: WebSocket) -> Result<()> {
    let (commands, mut inbox) = mpsc::channel(MAX_STREAMS);
    links().insert(host.clone(), commands.clone());
    let result = relay_frames(&host, &mut socket, &mut inbox).await;
    let mut links = links();
    if links
        .get(&host)
        .is_some_and(|current| current.same_channel(&commands))
    {
        links.remove(&host);
    }
    result
}

async fn relay_frames(
    host: &str,
    socket: &mut WebSocket,
    inbox: &mut mpsc::Receiver<Command>,
) -> Result<()> {
    let mut changed = CHANGES.subscribe();
    changed.mark_changed();
    let mut streams = BTreeMap::<u64, mpsc::Sender<Option<Packet>>>::new();
    loop {
        let frame = tokio::select! {
            biased;
            _ = changed.changed() => {
                let host = host.to_owned();
                let known = tokio::task::spawn_blocking(move || {
                    load().map(|db| db.devices.contains_key(&host))
                });
                ensure!(known.await??, "host removed");
                continue;
            }
            command = inbox.recv() => match command.context("replaced")? {
                Command::Open { stream, packet, follow, reply } => {
                    if streams.len() >= MAX_STREAMS {
                        continue;
                    }
                    streams.insert(stream, reply);
                    Frame::Open { stream, packet, follow }
                }
                Command::Close(stream) => {
                    if streams.remove(&stream).is_none() {
                        continue;
                    }
                    Frame::End { stream, refused: false }
                }
            },
            message = socket.recv() => {
                let text = match message.context("closed")?? {
                    Message::Text(text) => text,
                    Message::Ping(_) | Message::Pong(_) => continue,
                    _ => return Ok(()),
                };
                match serde_json::from_str(&text)? {
                    Frame::Routes(routes) => {
                        claim(host.to_owned(), routes).await?;
                        continue;
                    }
                    Frame::Data { stream, packet } => {
                        let Some(reply) = streams.get(&stream) else { continue };
                        if reply.try_send(Some(packet)).is_ok() {
                            continue;
                        }
                        streams.remove(&stream);
                        Frame::End { stream, refused: false }
                    }
                    Frame::End { stream, refused } => {
                        if let Some(reply) = streams.remove(&stream) && refused {
                            let _ = reply.try_send(None);
                        }
                        continue;
                    }
                    Frame::Open { .. } => bail!("unexpected frame"),
                }
            }
        };
        socket
            .send(Message::Text(serde_json::to_string(&frame)?.into()))
            .await?;
    }
}

fn plan() -> Result<Option<(Membership, BTreeSet<String>)>> {
    let Some(member) = member::membership()? else {
        return Ok(None);
    };
    if crate::commands::cloud_writer::own_relay_origin()?.is_some() {
        return Ok(None);
    }
    let routes = load()?.routes();
    Ok((!routes.is_empty()).then_some((member, routes)))
}

/// keeps this machine reachable through the relay it joined while it shares anything.
pub(crate) async fn keep_reachable(daemon: std::net::SocketAddr) {
    let mut changed = CHANGES.subscribe();
    let mut wait = 5;
    loop {
        changed.borrow_and_update();
        let plan = match tokio::task::spawn_blocking(plan).await {
            Ok(Ok(plan)) => plan,
            error => {
                tracing::warn!("read sharing routes: {:?}", error.map(|r| r.err()));
                None
            }
        };
        let Some((member, routes)) = plan else {
            let _ = changed.changed().await;
            continue;
        };
        let started = Instant::now();
        if let Err(e) = hold(member, routes, daemon, &mut changed).await {
            tracing::info!("sharing connection ended: {e:#}");
        }
        if started.elapsed() > Duration::from_secs(60) {
            wait = 5;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(wait)) => wait = (wait * 2).min(60),
            _ = changed.changed() => {}
        }
    }
}

async fn hold(
    member: Membership,
    mut routes: BTreeSet<String>,
    daemon: std::net::SocketAddr,
    changed: &mut tokio::sync::watch::Receiver<()>,
) -> Result<()> {
    let (mut remote, _) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(member.stream_endpoint()?.as_str()),
    )
    .await??;
    let hello = member.seal(json!({"op":"host"}))?;
    remote
        .send(WsMessage::Text(serde_json::to_string(&hello)?.into()))
        .await?;
    remote
        .send(WsMessage::Text(
            serde_json::to_string(&Frame::Routes(routes.clone()))?.into(),
        ))
        .await?;
    let (answers, mut outbox) = mpsc::channel::<Frame>(256);
    let mut tasks = tokio::task::JoinSet::new();
    let mut streams = BTreeMap::<u64, tokio::task::AbortHandle>::new();
    let mut heard = Instant::now();
    loop {
        let frame = tokio::select! {
            _ = tokio::time::sleep_until(heard + SILENCE) => bail!("relay went quiet"),
            _ = changed.changed() => {
                let Some((current, next)) = tokio::task::spawn_blocking(plan).await?? else {
                    return Ok(());
                };
                if current != member {
                    return Ok(());
                }
                if next == routes {
                    continue;
                }
                routes = next;
                Frame::Routes(routes.clone())
            }
            Some(_) = tasks.join_next() => continue,
            frame = outbox.recv() => {
                let frame = frame.context("closed")?;
                if let Frame::End { stream, .. } = &frame {
                    streams.remove(stream);
                }
                frame
            }
            message = remote.next() => {
                heard = Instant::now();
                let text = match message.context("closed")?? {
                    WsMessage::Text(text) => text,
                    WsMessage::Close(_) => return Ok(()),
                    _ => continue,
                };
                match serde_json::from_str(&text)? {
                    Frame::Open { stream, packet, follow } => {
                        if streams.len() < MAX_STREAMS {
                            let answers = answers.clone();
                            streams.insert(stream, tasks.spawn(async move {
                                let refused = matches!(
                                    answer(daemon, stream, packet, follow, &answers).await,
                                    Ok(true)
                                );
                                let _ = answers.send(Frame::End { stream, refused }).await;
                            }));
                            continue;
                        }
                        Frame::End { stream, refused: false }
                    }
                    Frame::End { stream, .. } => {
                        if let Some(task) = streams.remove(&stream) {
                            task.abort();
                        }
                        continue;
                    }
                    _ => bail!("unexpected frame"),
                }
            }
        };
        remote
            .send(WsMessage::Text(serde_json::to_string(&frame)?.into()))
            .await?;
    }
}

/// puts one passed-on packet through this daemon's own member route. true means it was refused.
async fn answer(
    daemon: std::net::SocketAddr,
    stream: u64,
    packet: Packet,
    follow: bool,
    answers: &mpsc::Sender<Frame>,
) -> Result<bool> {
    let body = serde_json::to_string(&packet)?;
    let pass = async |text: &str| -> Result<()> {
        ensure!(text.len() < MAX_FRAME - 1024, "answer too large");
        let packet = serde_json::from_str(text)?;
        answers.send(Frame::Data { stream, packet }).await?;
        Ok(())
    };
    if !follow {
        let response = reqwest::Client::new()
            .post(format!("http://{daemon}/api/access/member"))
            .header("content-type", "application/json")
            .timeout(Duration::from_secs(8))
            .body(body)
            .send()
            .await?;
        if response.status().is_client_error() {
            return Ok(true);
        }
        pass(&response.error_for_status()?.text().await?).await?;
        return Ok(false);
    }
    let (mut local, _) =
        tokio_tungstenite::connect_async(format!("ws://{daemon}/api/access/member")).await?;
    local.send(WsMessage::Text(body.into())).await?;
    while let Some(message) = local.next().await {
        if let WsMessage::Text(text) = message? {
            pass(&text).await?;
        }
    }
    Ok(false)
}

#[test]
fn a_host_cannot_claim_someone_elses_routes() {
    crate::test_env::with_temp_team_machine_home(|_| {
        let id = |c: char| format!("d_i_{}", c.to_string().repeat(32));
        let mut db = Registry::default();
        for host in ["kevin", "sam"] {
            db.people.insert(host.into(), host.into());
            db.devices
                .insert(host.into(), member::Device::for_test(host));
        }
        db.devices.insert(id('a'), member::Device::for_test("sam"));
        db.claim("kevin", BTreeSet::from([id('a'), id('b')]))
            .unwrap();
        db.claim("sam", BTreeSet::from([id('b'), id('c')])).unwrap();
        assert_eq!(db.devices["kevin"].routes, BTreeSet::from([id('b')]));
        assert_eq!(db.devices["sam"].routes, BTreeSet::from([id('c')]));
        assert!(db.claim("kevin", BTreeSet::from(["../x".into()])).is_err());
        db.retire("kevin");
        assert!(db.claim("kevin", BTreeSet::from([id('b')])).is_err());
    })
}
