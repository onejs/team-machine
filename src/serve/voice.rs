use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// a frame on the command's stdin and stdout: big-endian u32 length of what follows,
// one kind byte, then json text or raw audio.
const FRAME_TEXT: u8 = 0;
const FRAME_AUDIO: u8 = 1;
const MAX_FRAME: usize = 4 * 1024 * 1024;

/// a spoken conversation: runs the configured `voice.command` for one device and
/// carries text and audio frames both ways. which service answers is the command's.
pub(super) async fn voice_ws_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::MachineAdmin,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let command = crate::config::Config::load()
        .map_err(|error| ApiError::bad_request(format!("voice configuration: {error:#}")))?
        .voice
        .command;
    let shutdown = state.shutdown_rx.clone();
    Ok(ws.on_upgrade(move |socket| async move {
        let (mut to_device, from_device) = socket.split();
        if let Err(error) = carry_voice(&command, &mut to_device, from_device, shutdown).await {
            tracing::warn!("voice command failed: {error:#}");
            let message = serde_json::json!({ "type": "error", "message": format!("{error:#}") });
            let _ = to_device
                .send(Message::Text(message.to_string().into()))
                .await;
        }
        let _ = to_device.close().await;
    }))
}

async fn carry_voice(
    command: &[String],
    to_device: &mut futures::stream::SplitSink<WebSocket, Message>,
    mut from_device: futures::stream::SplitStream<WebSocket>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let (program, args) = command
        .split_first()
        .context("voice mode is not set up on this Mac")?;
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("start `{program}`"))?;
    let mut stdin = child.stdin.take().context("voice command stdin")?;
    let mut stdout = child.stdout.take().context("voice command stdout")?;
    let up = async {
        while let Some(Ok(message)) = from_device.next().await {
            let (kind, bytes) = match &message {
                Message::Text(text) => (FRAME_TEXT, text.as_bytes()),
                Message::Binary(bytes) => (FRAME_AUDIO, bytes.as_ref()),
                Message::Close(_) => break,
                _ => continue,
            };
            let mut frame = Vec::with_capacity(bytes.len() + 5);
            frame.extend_from_slice(&(bytes.len() as u32 + 1).to_be_bytes());
            frame.push(kind);
            frame.extend_from_slice(bytes);
            if stdin.write_all(&frame).await.is_err() {
                break;
            }
        }
        // end of input asks the command to close its own session and exit.
        drop(stdin);
        std::future::pending::<()>().await;
    };
    let down = async {
        while let Ok(length) = stdout.read_u32().await {
            let length = length as usize;
            anyhow::ensure!(
                (1..=MAX_FRAME).contains(&length),
                "bad voice frame of {length} bytes"
            );
            let mut frame = vec![0u8; length];
            stdout.read_exact(&mut frame).await?;
            let body = frame.split_off(1);
            let message = match frame[0] {
                FRAME_TEXT => Message::Text(String::from_utf8(body)?.into()),
                _ => Message::Binary(body.into()),
            };
            // the device may be gone while the command is still closing.
            let _ = to_device.send(message).await;
        }
        Ok(())
    };
    tokio::select! {
        () = up => Ok(()),
        result = down => result,
        _ = shutdown.wait_for(|stopping| *stopping) => Ok(()),
    }
}
