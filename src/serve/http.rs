use std::convert::Infallible;
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Version, header};
use axum::serve::Listener;
use hyper::body::{Body as HttpBody, Frame, Incoming, SizeHint};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tower::ServiceExt;

use crate::daemon_restart::ParkedConnection;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Serving,
    Draining,
    Stopping { carry: bool },
}

async fn stopping(phase: &mut watch::Receiver<Phase>) -> bool {
    match phase
        .wait_for(|phase| matches!(phase, Phase::Stopping { .. }))
        .await
    {
        Ok(phase) => matches!(*phase, Phase::Stopping { carry: true }),
        Err(_) => false,
    }
}

pub(super) type Accepted = (TcpStream, SocketAddr);

// The queue absorbs connections during initialization and teardown without
// reading their request bytes. Only exec itself relies on the kernel backlog.
pub(super) async fn accept(mut listener: TcpListener, queue: mpsc::Sender<Accepted>) {
    while let Ok(permit) = queue.reserve().await {
        permit.send(Listener::accept(&mut listener).await);
    }
}

pub(super) async fn serve(
    mut incoming: mpsc::Receiver<Accepted>,
    app: Router,
    mut phase: watch::Receiver<Phase>,
    inherited: Vec<ParkedConnection>,
    parked: mpsc::UnboundedSender<ParkedConnection>,
    return_queue: oneshot::Sender<mpsc::Receiver<Accepted>>,
) {
    let mut connections = JoinSet::new();
    for ParkedConnection { stream, prefix } in inherited {
        if let Ok(peer) = stream.peer_addr()
            && let Ok(stream) = TcpStream::from_std(stream)
        {
            connections.spawn(connection(
                stream,
                peer,
                prefix,
                app.clone(),
                phase.clone(),
                parked.clone(),
            ));
        }
    }
    loop {
        tokio::select! {
            biased;
            _ = stopping(&mut phase) => break,
            _ = connections.join_next(), if !connections.is_empty() => {}
            Some((stream, peer)) = incoming.recv() => {
                connections.spawn(connection(stream, peer, Bytes::new(), app.clone(), phase.clone(), parked.clone()));
            }
        }
    }
    let _ = return_queue.send(incoming);

    while let Some(result) = connections.join_next().await {
        if let Err(error) = result {
            tracing::warn!("daemon HTTP connection task: {error}");
        }
    }
}

async fn connection(
    stream: TcpStream,
    peer: SocketAddr,
    prefix: Bytes,
    app: Router,
    mut phase: watch::Receiver<Phase>,
    parked: mpsc::UnboundedSender<ParkedConnection>,
) {
    stream.set_nodelay(true).ok();
    // readiness can fire on a newly accepted socket before any bytes arrive.
    if prefix.is_empty() {
        let mut first_byte = [0];
        tokio::select! {
            biased;
            carry = stopping(&mut phase) => {
                if carry && let Ok(stream) = stream.into_std() {
                    let _ = parked.send(ParkedConnection { stream, prefix });
                }
                return;
            }
            peeked = stream.peek(&mut first_byte) => {
                if !matches!(peeked, Ok(1)) {
                    return;
                }
            }
        }
    }

    let reusable = Arc::new(AtomicBool::new(true));
    let service_reusable = reusable.clone();
    let service_phase = phase.clone();
    let service = service_fn(move |mut request: hyper::Request<Incoming>| {
        let app = app.clone();
        let phase = service_phase.clone();
        let reusable = service_reusable.clone();
        reusable.store(false, Ordering::Relaxed);
        let persistent = request.version() == Version::HTTP_11
            && request.method() != Method::CONNECT
            && !closes(request.headers());
        request.extensions_mut().insert(ConnectInfo(peer));
        let (parts, body) = request.into_parts();
        let (body, complete) = if body.is_end_stream() {
            (Body::new(body), None)
        } else {
            let complete = Arc::new(AtomicBool::new(false));
            (
                Body::new(RequestBody {
                    body,
                    complete: complete.clone(),
                }),
                Some(complete),
            )
        };
        async move {
            let mut response = app.oneshot(hyper::Request::from_parts(parts, body)).await?;
            if *phase.borrow() != Phase::Serving
                && response.status() != StatusCode::SWITCHING_PROTOCOLS
            {
                response
                    .headers_mut()
                    .insert(header::CONNECTION, HeaderValue::from_static("close"));
            }
            reusable.store(
                persistent
                    && complete.is_none_or(|complete| complete.load(Ordering::Relaxed))
                    && response.status() != StatusCode::SWITCHING_PROTOCOLS
                    && !closes(response.headers()),
                Ordering::Relaxed,
            );
            Ok::<_, Infallible>(response)
        }
    });
    let hold = Arc::new(AtomicBool::new(false));
    let io = Transport {
        stream: TokioIo::new(stream),
        prefix,
        hold: hold.clone(),
    };
    let mut conn = http1::Builder::new()
        .serve_connection(io, service)
        .with_upgrades();
    let result = tokio::select! {
        biased;
        // Drive readable connections once more so shutdown sees requests
        // already queued on a keep-alive socket.
        result = &mut conn => result,
        carry = stopping(&mut phase) => {
            // Hyper drains and flushes its current response. Skip the TCP FIN
            // on reusable sockets so the replacement can finish the next request.
            hold.store(carry && reusable.load(Ordering::Relaxed), Ordering::Relaxed);
            Pin::new(&mut conn).graceful_shutdown();
            let result = (&mut conn).await;
            if result.is_ok() && hold.load(Ordering::Relaxed) && let Some(parts) = conn.into_parts() {
                let Transport { stream, prefix, .. } = parts.io;
                if let Ok(stream) = stream.into_inner().into_std() {
                    let prefix = if prefix.is_empty() {
                        parts.read_buf
                    } else {
                        [parts.read_buf.as_ref(), prefix.as_ref()].concat().into()
                    };
                    let _ = parked.send(ParkedConnection { stream, prefix });
                }
            }
            result
        }
    };
    if let Err(error) = result {
        tracing::trace!("daemon HTTP connection: {error}");
    }
}

fn closes(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("close"))
}

struct RequestBody {
    body: Incoming,
    complete: Arc<AtomicBool>,
}

impl HttpBody for RequestBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        if matches!(frame, Poll::Ready(None))
            || matches!(frame, Poll::Ready(Some(Ok(_)))) && self.body.is_end_stream()
        {
            self.complete.store(true, Ordering::Relaxed);
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

struct Transport {
    stream: TokioIo<TcpStream>,
    prefix: Bytes,
    hold: Arc<AtomicBool>,
}

impl Read for Transport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        if self.prefix.is_empty() {
            return Pin::new(&mut self.stream).poll_read(cx, buf);
        }
        let n = self.prefix.len().min(buf.remaining());
        buf.put_slice(&self.prefix.split_to(n));
        Poll::Ready(Ok(()))
    }
}

impl Write for Transport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.hold.load(Ordering::Relaxed) {
            Poll::Ready(Ok(()))
        } else {
            Pin::new(&mut self.stream).poll_shutdown(cx)
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }
}
