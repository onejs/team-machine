use std::io::Read;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::io::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TrySendError;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::activity::Activity;
use crate::cli::{AnswerRequest, CommandRequest, SendRequest};
use crate::events::{self, Confidence, Event, EventLog};
use crate::harness::Harness;
use crate::session::{self, SessionRecord};
use crate::state::{self, StateMachine};

pub(crate) type SharedPtyWriter = Arc<Mutex<Box<dyn Write + Send>>>;
const CONTROL_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
// urgent PTY delivery may spend 4s settling an interrupt and 2s finalizing
// the largest paste, then persists the event log before replying; 15s leaves
// 9s for persistence and scheduler contention.
const URGENT_DELIVERY_CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
// a PTY submission on a harness that can park a paste finalizes it (up to 2s),
// then holds the reply for one `SUBMIT_CONFIRM_WINDOW` per Enter (the paste's
// and up to `SUBMIT_ENTER_RETRIES` retries, one for agy) before it gives up and
// reports the text unsubmitted. agy gets one further bounded slow wait
// (`AGY_SLOW_CONFIRM_WINDOW`) past that for its network-backed eligibility
// check. urgent adds its 4s interrupt settle on top. 55s leaves room for the
// event-log write and scheduler contention; a confirmed submission replies as
// soon as the harness starts its turn, so the common path never approaches this.
const CONFIRMED_DELIVERY_CONTROL_TIMEOUT: Duration = Duration::from_secs(55);
const NATIVE_DELIVERY_CONTROL_TIMEOUT: Duration = Duration::from_secs(65);

/// filesystem permissions on unix sockets are not enforced on every platform.
/// authenticate the kernel-reported peer before reading any control input.
fn control_peer_is_owner(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;

    #[cfg(target_os = "macos")]
    let uid = {
        let mut uid = 0;
        let mut gid = 0;
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return false;
        }
        uid
    };
    #[cfg(target_os = "linux")]
    let uid = {
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of_val(&credentials) as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::from_mut(&mut credentials).cast(),
                &mut length,
            )
        } != 0
            || length as usize != std::mem::size_of_val(&credentials)
        {
            return false;
        }
        credentials.uid
    };
    uid == unsafe { libc::geteuid() }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlMessage {
    /// probe whether this session wrapper can deliver Codex messages through
    /// the app-server protocol. an older wrapper closes the unknown request
    /// without a reply, which lets a newer daemon select its legacy PTY path.
    DeliveryCapability,
    IdleMaintenance {
        action: crate::idle_sessions::IdleAction,
        input_epoch_ms: u64,
        idle_since_ms: u64,
    },
    Send {
        text: String,
        enter: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_session: Option<String>,
        /// display metadata resolved by the accepting daemon, never authority.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_slug: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_message_id: Option<String>,
        /// explicit GUI chat sends are the attached human's own deliberate
        /// submission, so they bypass the unsubmitted-terminal-input hold.
        #[serde(default)]
        bypass_human_input: bool,
        /// disruptive delivery: interrupt the target's current turn before
        /// injecting. The wrapper performs the interrupt under the same PTY
        /// writer lock as the paste and the Enter, so a turn is never
        /// interrupted for a send that then gets held (see `handle_stream`).
        /// `#[serde(default)]`: a pre-rollout wrapper silently ignores this and
        /// delivers without interrupting, which is the old behavior.
        #[serde(default)]
        urgent: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<crate::events::ActionActor>,
    },
    Command {
        text: String,
        enter: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<crate::events::ActionActor>,
    },
    Answer {
        text: String,
        enter: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<crate::events::ActionActor>,
    },
    /// Change the model settings used by subsequent turns without replacing
    /// the session. Codex uses its app-server settings API; Claude uses the
    /// harness's own slash commands through the existing PTY.
    UpdateSettings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        service_tier: Option<String>,
    },
    /// Stop the active provider-native turn with codex's own `turn/interrupt`.
    /// Never starts a turn, and never falls back to a PTY escape.
    InterruptTurn,
    /// snapshot pending provider-native calls, segment usage and completion
    /// for an OpenAI-compatible model-api client.
    ModelApiToolCalls,
    /// Return one OpenAI tool result to the pending provider-native call.
    ModelApiToolResult {
        call_id: String,
        output: String,
        success: bool,
    },
    /// Raw terminal-lens input — `bytes_b64` is base64-encoded raw bytes
    /// written straight into the PTY master, no event logged. Local stdin
    /// and these remote bytes merge transparently, like `screen -x`.
    TermInput { bytes_b64: String },
    /// Lossless terminal input for shell first prompts — `bytes_b64` is
    /// base64-encoded bytes written into the PTY master while the slave is
    /// held non-canonical, so lines longer than the tty canonical limit
    /// (255 bytes on macOS, 4095 on Linux) arrive intact instead of
    /// truncated. the previous termios is restored before replying, and no
    /// event is logged. only the spawn delivery worker sends this.
    TermInputLossless {
        bytes_b64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_message_id: Option<String>,
    },
    /// terminal-lens winsize negotiation. `cols`/`rows` is the **active**
    /// (last-interacted) remote client's viewport — the daemon picks one
    /// client to drive the single PTY rather than mins across them; 0 means
    /// "no remote attached — revert to the local terminal".
    TermResize { cols: u16, rows: u16 },
    /// Start a wrapper-authoritative terminal handshake. The control stream
    /// switches from line-delimited JSON to `TERM_ATTACH_MAGIC` followed by
    /// length-prefixed [`TermAttachFrame`] values, and remains open for live
    /// updates in whichever [`TermLiveMode`] the client requested.
    TermAttach {
        /// Whether this client wants the wrapper's retained scrollback paged
        /// in after the O(screen) baseline.
        ///
        /// Without it the wrapper had no way to know, so it formatted and sent
        /// its entire retention to every client — 8 MiB for a long-running
        /// session — while clients that paint only the live screen threw all
        /// of it away, and each chunk took the same lock the live PTY tee
        /// needs. Only a client that actually renders history (`tm attach`,
        /// the GUI/mobile lens) asks for it.
        ///
        /// Defaults to true: a client that predates this field is one that
        /// always received the backfill, so an unspecified request keeps the
        /// behavior that client was written against.
        #[serde(default = "term_attach_history_default")]
        history: bool,
        /// How live updates reach this client.
        #[serde(default)]
        live: TermLiveMode,
    },
    /// Query whether a human/terminal client is attached or unsubmitted input is pending.
    PresenceProbe,
}

fn term_attach_history_default() -> bool {
    true
}

/// How the wrapper delivers everything that happens after the baseline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermLiveMode {
    /// Exact PTY bytes, in order. What a terminal emulator wants: it holds the
    /// same terminal state the wrapper does, so a cursor-relative repaint means
    /// there what it means here.
    #[default]
    Raw,
    /// Bounded [`TermAttachFrame::State`] renders of the authoritative screen,
    /// coalesced to a frame cadence and skipped when the screen is unchanged.
    ///
    /// This is for a client that only ever shows the current screen, such as
    /// `tm attach`. A harness that renders inline repaints continuously and
    /// repetitively, so the raw stream's size tracks how much it repainted
    /// rather than how much changed; a client that paints nothing but the
    /// current screen would spend all of that walking to a screen it could have
    /// been handed. Coalescing makes its cost track the screen instead. Raw
    /// consumers keep exact bytes because a terminal emulator holds the same
    /// terminal state the wrapper does and builds its own scrollback from them.
    Screen,
}

/// callback invoked by the control listener when a `TermResize` arrives.
/// `tm _session` installs this to apply the active attached viewport to the
/// pty, or revert to the launch terminal after the last attach detaches.
pub type TermResizeHook = Arc<dyn Fn(u16, u16) + Send + Sync>;
/// `stream` is the control connection promoted to a terminal stream; the flag
/// and mode carry the client's intent from [`ControlMessage::TermAttach`].
pub type TermAttachHook = Arc<dyn Fn(UnixStream, bool, TermLiveMode) + Send + Sync>;
pub type TermAttachedClientsHook = Arc<dyn Fn() -> usize + Send + Sync>;

/// optional terminal-lens wiring threaded into the control listener so it
/// can apply `term.resize` against the live PTY. `tm _session` supplies
/// this.
#[derive(Clone)]
pub struct TermHooks {
    pub resize: TermResizeHook,
    pub attach: TermAttachHook,
    pub attached_clients: TermAttachedClientsHook,
    /// dup'd PTY master fd for termios. `TermInputLossless` holds the slave
    /// non-canonical across its write through this fd. `None` where there is
    /// no live PTY (embedded sessions).
    pub pty_master_fd: Option<Arc<OwnedFd>>,
    /// a runner that changes model and effort live through its own agent
    /// protocol (embedded ACP). `None` leaves the harness's own path.
    pub settings: Option<TermSettingsHook>,
}

pub type TermSettingsHook =
    Arc<dyn Fn(Option<String>, Option<String>) -> std::result::Result<(), String> + Send + Sync>;

pub const TERM_ATTACH_MAGIC: &[u8] = b"team-machine-term-attach-v1\n";
const TERM_ATTACH_MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const TERM_ATTACH_FRAME_STATE: u8 = 1;
const TERM_ATTACH_FRAME_READY: u8 = 2;
const TERM_ATTACH_FRAME_OUTPUT: u8 = 3;
const TERM_ATTACH_FRAME_SCROLLBACK: u8 = 4;
const TERM_ATTACH_FRAME_SCROLLBACK_END: u8 = 5;
const TERM_ATTACH_FRAME_RESIZE: u8 = 6;
const TERM_ATTACH_FRAME_ERROR: u8 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermAttachFrame {
    /// O(screen) rehydration baseline. This is always the first frame.
    State {
        cols: u16,
        rows: u16,
        scrollback_rows: u64,
        /// Logical pty.log head represented by this state.
        pty_offset: u64,
        ansi: Vec<u8>,
    },
    /// The state baseline is complete. Raw output frames may follow.
    Ready,
    /// Exact bytes read from the child PTY after this client became ready.
    Output(Vec<u8>),
    /// Authoritative PTY geometry changed. This precedes output produced at
    /// the new size.
    Resize {
        cols: u16,
        rows: u16,
    },
    /// Older retained rows, delivered newest chunk first. Rows inside one
    /// chunk remain in display order for direct prepend by an emulator.
    Scrollback {
        start_row: u64,
        end_row: u64,
        ansi: Vec<u8>,
    },
    ScrollbackEnd,
    /// The wrapper could not produce a baseline. Clients should surface the
    /// reason and restart the handshake from a fresh control connection.
    Error(String),
}

pub fn write_term_attach_prelude(writer: &mut impl Write) -> io::Result<()> {
    writer.write_all(TERM_ATTACH_MAGIC)
}

pub fn write_term_attach_frame(writer: &mut impl Write, frame: &TermAttachFrame) -> io::Result<()> {
    let (kind, fixed_len, bytes): (u8, usize, &[u8]) = match frame {
        TermAttachFrame::State { ansi, .. } => (TERM_ATTACH_FRAME_STATE, 20, ansi),
        TermAttachFrame::Ready => (TERM_ATTACH_FRAME_READY, 0, &[]),
        TermAttachFrame::Output(bytes) => (TERM_ATTACH_FRAME_OUTPUT, 0, bytes),
        TermAttachFrame::Resize { .. } => (TERM_ATTACH_FRAME_RESIZE, 4, &[]),
        TermAttachFrame::Scrollback { ansi, .. } => (TERM_ATTACH_FRAME_SCROLLBACK, 16, ansi),
        TermAttachFrame::ScrollbackEnd => (TERM_ATTACH_FRAME_SCROLLBACK_END, 0, &[]),
        TermAttachFrame::Error(message) => (TERM_ATTACH_FRAME_ERROR, 0, message.as_bytes()),
    };
    let payload_len = fixed_len
        .checked_add(bytes.len())
        .and_then(|len| u32::try_from(len).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "terminal frame too large"))?;
    writer.write_all(&[kind])?;
    writer.write_all(&payload_len.to_be_bytes())?;
    match frame {
        TermAttachFrame::State {
            cols,
            rows,
            scrollback_rows,
            pty_offset,
            ..
        } => {
            writer.write_all(&cols.to_be_bytes())?;
            writer.write_all(&rows.to_be_bytes())?;
            writer.write_all(&scrollback_rows.to_be_bytes())?;
            writer.write_all(&pty_offset.to_be_bytes())?;
        }
        TermAttachFrame::Scrollback {
            start_row, end_row, ..
        } => {
            writer.write_all(&start_row.to_be_bytes())?;
            writer.write_all(&end_row.to_be_bytes())?;
        }
        TermAttachFrame::Resize { cols, rows } => {
            writer.write_all(&cols.to_be_bytes())?;
            writer.write_all(&rows.to_be_bytes())?;
        }
        TermAttachFrame::Ready
        | TermAttachFrame::Output(_)
        | TermAttachFrame::ScrollbackEnd
        | TermAttachFrame::Error(_) => {}
    }
    writer.write_all(bytes)
}

pub fn read_term_attach_frame(reader: &mut impl Read) -> io::Result<Option<TermAttachFrame>> {
    let mut kind = [0u8; 1];
    match reader.read_exact(&mut kind) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut len = [0u8; 4];
    reader.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > TERM_ATTACH_MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "terminal frame exceeds protocol limit",
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;

    let frame = match kind[0] {
        TERM_ATTACH_FRAME_STATE if payload.len() >= 20 => TermAttachFrame::State {
            cols: u16::from_be_bytes([payload[0], payload[1]]),
            rows: u16::from_be_bytes([payload[2], payload[3]]),
            scrollback_rows: u64::from_be_bytes(
                payload[4..12]
                    .try_into()
                    .expect("state frame length checked"),
            ),
            pty_offset: u64::from_be_bytes(
                payload[12..20]
                    .try_into()
                    .expect("state frame length checked"),
            ),
            ansi: payload[20..].to_vec(),
        },
        TERM_ATTACH_FRAME_READY if payload.is_empty() => TermAttachFrame::Ready,
        TERM_ATTACH_FRAME_OUTPUT => TermAttachFrame::Output(payload),
        TERM_ATTACH_FRAME_RESIZE if payload.len() == 4 => TermAttachFrame::Resize {
            cols: u16::from_be_bytes([payload[0], payload[1]]),
            rows: u16::from_be_bytes([payload[2], payload[3]]),
        },
        TERM_ATTACH_FRAME_SCROLLBACK if payload.len() >= 16 => TermAttachFrame::Scrollback {
            start_row: u64::from_be_bytes(
                payload[0..8]
                    .try_into()
                    .expect("scrollback frame length checked"),
            ),
            end_row: u64::from_be_bytes(
                payload[8..16]
                    .try_into()
                    .expect("scrollback frame length checked"),
            ),
            ansi: payload[16..].to_vec(),
        },
        TERM_ATTACH_FRAME_SCROLLBACK_END if payload.is_empty() => TermAttachFrame::ScrollbackEnd,
        TERM_ATTACH_FRAME_ERROR => TermAttachFrame::Error(
            String::from_utf8(payload)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid attach error"))?,
        ),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid terminal attach frame",
            ));
        }
    };
    Ok(Some(frame))
}

/// Open a wrapper-authoritative terminal stream and consume its protocol
/// prelude. The returned socket begins at the first [`TermAttachFrame`].
///
/// `history` states whether this client renders the retained scrollback. Pass
/// false unless the caller actually paints those rows: the wrapper formats the
/// whole retention under the lock that also serializes the live PTY tee.
/// `live` states how updates after the baseline should arrive; see
/// [`TermLiveMode`].
pub fn open_term_attach(
    socket_path: &Path,
    history: bool,
    live: TermLiveMode,
) -> Result<UnixStream> {
    let mut stream = UnixStream::connect(socket_path)
        .with_context(|| format!("failed to connect to {}", socket_path.display()))?;
    stream
        .set_read_timeout(Some(CONTROL_REQUEST_TIMEOUT))
        .context("failed to set terminal attach response timeout")?;
    stream
        .set_write_timeout(Some(CONTROL_REQUEST_TIMEOUT))
        .context("failed to set terminal attach write timeout")?;
    let mut line = serde_json::to_vec(&ControlMessage::TermAttach { history, live })?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .context("failed to write terminal attach request")?;
    stream
        .flush()
        .context("failed to flush terminal attach request")?;
    let mut prelude = vec![0u8; TERM_ATTACH_MAGIC.len()];
    stream
        .read_exact(&mut prelude)
        .context("failed to read terminal attach prelude")?;
    if prelude != TERM_ATTACH_MAGIC {
        bail!("wrapper returned an invalid terminal attach prelude");
    }
    stream
        .set_read_timeout(None)
        .context("failed to clear terminal attach response timeout")?;
    Ok(stream)
}

/// process-local model of human-origin terminal input, shared by the daemon's
/// attachment state and the long-lived session wrapper. `send`/`answer`/
/// `command` injections never touch it; the raw `TermInput` plane does, so
/// `tm session input`, `interrupt`, and `continue` register here exactly like a
/// keystroke (that is deliberate — text they leave in a composer deserves the
/// same protection). The atomic is the cheap decision surface; the editor model
/// handles common terminal line-editing keys so deleting back to empty releases
/// a held delivery.
///
/// The hold is indefinite: while the model is non-empty, agent mail waits. An
/// earlier one-minute deadline submitted the queued mail behind a quiet draft,
/// and the submit Enter flushed the human's half-written reply along with it.
/// A submitted composer is empty again, so every out-of-band submission clears
/// the model through `mark_submitted` instead of the clock.
///
/// The stream this reads is a terminal's output to its application, so it also
/// carries machine traffic the human never typed: replies to capability probes,
/// focus events, mouse reports. Those must leave the model untouched — see
/// `HumanInputBuffer::observe`.
pub struct HumanInputState {
    pending: AtomicBool,
    buffer: Mutex<HumanInputBuffer>,
}

#[derive(Default)]
struct HumanInputBuffer {
    cells: Vec<InputCell>,
    cursor: usize,
    bracketed_paste: bool,
    /// bytes consumed so far in an in-flight OSC/DCS/APC/PM/SOS string, which
    /// can straddle reads. `None` means we are not inside one.
    string_sequence: Option<usize>,
    /// whether that in-flight string ended its last read on an ESC, so a
    /// leading `\` in the next one closes it.
    string_prev_escape: bool,
}

/// A string sequence longer than this is a malformed terminal reply, not a
/// reply we are still waiting to finish. Bounding it means a terminal that
/// never sends its terminator cannot swallow the human's subsequent typing and
/// silently disable the hold.
const MAX_STRING_SEQUENCE_BYTES: usize = 4096;

#[derive(Clone, Copy)]
enum InputCell {
    Whitespace,
    NonWhitespace,
    /// A key that *might* have populated the composer: history recall, an
    /// unknown control key. We never saw the characters, so this is a guess,
    /// and an Escape that dismisses whatever the key opened takes it back.
    Unknown,
}

impl Default for HumanInputState {
    fn default() -> Self {
        Self {
            pending: AtomicBool::new(false),
            buffer: Mutex::new(HumanInputBuffer::default()),
        }
    }
}

impl HumanInputState {
    pub fn observe(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut buffer = self.buffer.lock().expect("human input lock poisoned");
        buffer.observe(bytes);
        self.pending
            .store(!buffer.cells.is_empty(), Ordering::Release);
    }

    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// The composer was submitted out-of-band — a control `send`/`command`/
    /// `answer` with Enter, or a live settings change — so whatever draft the
    /// model held is gone. Cells only, never the parser state: a bracketed
    /// paste the human started still describes the byte stream, and its bytes
    /// arriving after the submit are genuinely in the composer again.
    pub fn mark_submitted(&self) {
        let mut buffer = self.buffer.lock().expect("human input lock poisoned");
        buffer.cells.clear();
        buffer.cursor = 0;
        self.pending.store(false, Ordering::Release);
    }

    pub fn has_unsubmitted_input(&self) -> bool {
        let buffer = self.buffer.lock().expect("human input lock poisoned");
        !buffer.cells.is_empty()
    }
}

impl HumanInputBuffer {
    fn observe(&mut self, bytes: &[u8]) {
        let mut index = 0;
        while index < bytes.len() {
            if self.string_sequence.is_some() {
                index += self.consume_string_sequence(&bytes[index..]);
                continue;
            }

            if self.bracketed_paste {
                if bytes[index..].starts_with(b"\x1b[201~") {
                    self.bracketed_paste = false;
                    index += b"\x1b[201~".len();
                    continue;
                }
                self.insert_literal(bytes[index]);
                index += 1;
                continue;
            }

            if bytes[index] == b'\x1b' {
                let remaining = &bytes[index..];
                if remaining.starts_with(b"\x1b[") {
                    let Some(final_offset) = remaining[2..]
                        .iter()
                        .position(|byte| (0x40..=0x7e).contains(byte))
                        .map(|offset| offset + 2)
                    else {
                        break;
                    };
                    self.apply_csi(&remaining[2..=final_offset]);
                    index += final_offset + 1;
                    continue;
                }
                if remaining.starts_with(b"\x1bO") && remaining.len() >= 3 {
                    self.apply_navigation(remaining[2]);
                    index += 3;
                    continue;
                }
                // OSC / DCS / APC / PM / SOS introduce a *string* sequence that
                // runs to BEL or ST. These carry the terminal's answers to an
                // application's capability probes — Claude Code opens every
                // session with `\x1b]11;?` (background color) and `\x1b[>0q`
                // (XTVERSION), and the answers arrive here on stdin. Skipping
                // only the two introducer bytes dumped `11;rgb:1e1e/...` into
                // the composer model, so every session began life looking like
                // the human had a twenty-character draft pending.
                if matches!(remaining.get(1), Some(b']' | b'P' | b'^' | b'_' | b'X')) {
                    self.string_sequence = Some(0);
                    self.string_prev_escape = false;
                    index += 2;
                    continue;
                }
                // a lone Escape or an Alt-prefixed key is a command/navigation
                // gesture, not inserted input. Terminal encoders send the
                // complete sequence in one term.input frame. A bare Escape also
                // dismisses whatever a prior arrow/history/unknown key might
                // have opened, so it retracts the phantom cell that key left
                // behind. This is what makes `tm session input key <id> esc`
                // release a session latched in a modal: the dialog opens on an
                // otherwise-empty composer, Up/Down inserts one Unknown cell,
                // and without this the hold survived the Escape that closed the
                // dialog (observed on p2025/p2010, 2026-07-24).
                if remaining.get(1).is_none() {
                    self.dismiss_unknown();
                }
                index += remaining.get(1).map_or(1, |_| 2);
                continue;
            }

            self.apply_byte(bytes[index]);
            index += 1;
        }
    }

    /// Consume the body of an in-flight string sequence, which ends at BEL or
    /// ST (`ESC \`) and may straddle reads. Returns how many bytes were taken.
    fn consume_string_sequence(&mut self, bytes: &[u8]) -> usize {
        let consumed = self.string_sequence.unwrap_or(0);
        // ST is two bytes, so its ESC can be the last byte of one read and its
        // backslash the first byte of the next. Carrying this means a reply
        // split at exactly that seam still terminates, instead of leaving the
        // parser inside a string sequence swallowing the human's next keys.
        let mut prev_escape = self.string_prev_escape;
        for (offset, byte) in bytes.iter().enumerate() {
            if *byte == 0x07 || (*byte == b'\\' && prev_escape) {
                self.string_sequence = None;
                self.string_prev_escape = false;
                return offset + 1;
            }
            prev_escape = *byte == 0x1b;
        }
        let total = consumed.saturating_add(bytes.len());
        self.string_sequence = (total < MAX_STRING_SEQUENCE_BYTES).then_some(total);
        self.string_prev_escape = self.string_sequence.is_some() && prev_escape;
        bytes.len()
    }

    fn apply_csi(&mut self, sequence: &[u8]) {
        let Some((&final_byte, params)) = sequence.split_last() else {
            return;
        };
        match final_byte {
            b'A' | b'B' => self.ensure_unknown_input(),
            b'C' => self.cursor = (self.cursor + 1).min(self.cells.len()),
            b'D' => self.cursor = self.cursor.saturating_sub(1),
            b'H' => self.cursor = 0,
            b'F' => self.cursor = self.cells.len(),
            b'~' => match first_csi_number(params) {
                Some(3) => self.delete(),
                Some(200) => self.bracketed_paste = true,
                Some(201) => self.bracketed_paste = false,
                _ => {}
            },
            // kitty keyboard protocol. release events (`:3`) do not change the
            // composer. modified Enter is conservatively treated as inserted
            // input because Shift-Enter is a multiline newline in TUIs.
            b'u' if !params.windows(2).any(|window| window == b":3") => {
                if let Some(codepoint) = first_csi_number(params) {
                    let modifiers = params
                        .split(|byte| *byte == b';')
                        .nth(1)
                        .and_then(first_csi_number)
                        .unwrap_or(1);
                    if matches!(codepoint, 10 | 13) {
                        if modifiers == 1 {
                            self.clear();
                        } else {
                            self.insert(InputCell::Whitespace);
                        }
                    } else if modifiers.saturating_sub(1) & 4 != 0 {
                        let control = match codepoint {
                            0x40..=0x5f => Some(codepoint - 0x40),
                            0x60..=0x7f => Some(codepoint - 0x60),
                            _ => None,
                        };
                        if let Some(control) = control.and_then(|byte| u8::try_from(byte).ok()) {
                            self.apply_byte(control);
                        }
                    } else if let Ok(byte) = u8::try_from(codepoint) {
                        self.apply_byte(byte);
                    } else {
                        self.insert(InputCell::NonWhitespace);
                    }
                }
            }
            _ => {}
        }
    }

    fn apply_navigation(&mut self, key: u8) {
        match key {
            b'A' | b'B' => self.ensure_unknown_input(),
            b'C' => self.cursor = (self.cursor + 1).min(self.cells.len()),
            b'D' => self.cursor = self.cursor.saturating_sub(1),
            b'H' => self.cursor = 0,
            b'F' => self.cursor = self.cells.len(),
            _ => {}
        }
    }

    fn apply_byte(&mut self, byte: u8) {
        match byte {
            b'\r' | b'\n' | 0x03 => self.clear(),
            0x01 => self.cursor = 0,
            0x05 => self.cursor = self.cells.len(),
            0x04 => self.delete(),
            0x08 | 0x7f => self.backspace(),
            0x0b => self.cells.truncate(self.cursor),
            0x0e | 0x10 | 0x12 | 0x19 => self.ensure_unknown_input(),
            0x17 => self.delete_word(),
            0x15 => {
                self.cells.drain(..self.cursor);
                self.cursor = 0;
            }
            b'\t' => {
                if !self.cells.is_empty() {
                    self.ensure_unknown_input();
                }
            }
            0x20..=0x7e => self.insert(if byte.is_ascii_whitespace() {
                InputCell::Whitespace
            } else {
                InputCell::NonWhitespace
            }),
            // count one cell per UTF-8 leading byte. continuation bytes belong
            // to the same character and do not make backspace require several
            // presses before the model returns to empty.
            0x80..=0xff if byte & 0xc0 != 0x80 => self.insert(InputCell::NonWhitespace),
            _ => {}
        }
    }

    fn insert_literal(&mut self, byte: u8) {
        match byte {
            b'\r' | b'\n' | b'\t' | b' ' => self.insert(InputCell::Whitespace),
            0x20..=0x7e => self.insert(InputCell::NonWhitespace),
            0x80..=0xff if byte & 0xc0 != 0x80 => self.insert(InputCell::NonWhitespace),
            _ => {}
        }
    }

    fn insert(&mut self, cell: InputCell) {
        self.cells.insert(self.cursor, cell);
        self.cursor += 1;
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.cells.remove(self.cursor);
        }
    }

    fn delete(&mut self) {
        if self.cursor < self.cells.len() {
            self.cells.remove(self.cursor);
        }
    }

    fn delete_word(&mut self) {
        while self.cursor > 0 && matches!(self.cells[self.cursor - 1], InputCell::Whitespace) {
            self.backspace();
        }
        while self.cursor > 0
            && matches!(
                self.cells[self.cursor - 1],
                InputCell::NonWhitespace | InputCell::Unknown
            )
        {
            self.backspace();
        }
    }

    fn ensure_unknown_input(&mut self) {
        if self.cells.is_empty() {
            self.insert(InputCell::Unknown);
        }
    }

    /// Drop cells whose content we only guessed at (history recall, an unknown
    /// control key). A bare Escape that dismisses whatever opened them takes
    /// them back. Cells for characters we actually saw are left untouched, so a
    /// real typed draft is still protected across an Escape.
    fn dismiss_unknown(&mut self) {
        let mut index = 0;
        while index < self.cells.len() {
            if matches!(self.cells[index], InputCell::Unknown) {
                self.cells.remove(index);
                if self.cursor > index {
                    self.cursor -= 1;
                }
            } else {
                index += 1;
            }
        }
    }

    fn clear(&mut self) {
        self.cells.clear();
        self.cursor = 0;
        self.bracketed_paste = false;
    }
}

fn first_csi_number(params: &[u8]) -> Option<u32> {
    let digits = params.iter().take_while(|byte| byte.is_ascii_digit());
    let mut value = 0u32;
    let mut any = false;
    for byte in digits {
        any = true;
        value = value.checked_mul(10)?.checked_add((byte - b'0') as u32)?;
    }
    any.then_some(value)
}

/// a control listener with no terminal lens, for tests that drive the
/// control socket directly.
#[cfg(test)]
pub fn start_without_term(
    record: SessionRecord,
    writer: SharedPtyWriter,
    events_log: EventLog,
    state_machine: Arc<StateMachine>,
) -> Result<()> {
    start_full(
        record,
        writer,
        events_log,
        state_machine,
        None,
        Arc::new(HumanInputState::default()),
        None,
    )
}

/// start the control listener for `tm _session`, wired with the terminal
/// lens hooks so `term.input` reaches the pty master writer and
/// `term.resize` reaches the master winsize.
pub fn start_with_term_hooks(
    record: SessionRecord,
    writer: SharedPtyWriter,
    events_log: EventLog,
    state_machine: Arc<StateMachine>,
    term: TermHooks,
    human_input: Arc<HumanInputState>,
    codex_delivery: Option<crate::activity::CodexDeliveryControl>,
) -> Result<()> {
    start_full(
        record,
        writer,
        events_log,
        state_machine,
        Some(term),
        human_input,
        codex_delivery,
    )
}

/// Handoff depth for the one in-flight submission. One: it holds the single
/// admitted submission while the worker is scheduled, so admission never
/// depends on whether the worker has reached `recv`. A second submission
/// racing the first is refused via the active flag in
/// `try_claim_submission`, never queued behind it. The refusal is written
/// before any byte reaches the PTY, so resending later cannot double the
/// text, and the accept loop never parks inside a kernel write —
/// writer-free probes stay answerable while a submission blocks.
const CONTROL_SUBMIT_QUEUE_DEPTH: usize = 1;

/// messages that require exclusive submission admission. raw terminal keys
/// use their own bounded worker and share the PTY writer lock with submissions.
fn control_message_needs_writer(message: &ControlMessage) -> bool {
    matches!(
        message,
        ControlMessage::Send { .. }
            | ControlMessage::Command { .. }
            | ControlMessage::Answer { .. }
            | ControlMessage::UpdateSettings { .. }
            | ControlMessage::IdleMaintenance { .. }
    )
}

/// Outcome of reserving the single active submission on the accept thread.
enum SubmissionClaim {
    /// The submission owns the active slot and is queued for the worker.
    Admitted,
    /// Another submission owns the slot; the caller must refuse with
    /// `control_busy` before any byte is written. Carries the refused
    /// stream back for the refusal reply.
    Busy(UnixStream),
    /// The submission worker is gone; the caller must stop the accept loop.
    WorkerGone,
}

/// Reserve the single active submission independently of worker scheduling.
/// A zero-capacity rendezvous alone conflates "no receiver waiting yet" (an
/// idle worker that has not reached `recv`) with "a submission is already
/// active", so an idle worker could falsely refuse. The flag owns the
/// submission instead: the first claimant is admitted even when the worker
/// has not reached `recv` yet, and a racing second claimant is refused while
/// the first is still active. The channel only transports the one admitted
/// submission, so it never holds a waiting backlog.
fn try_claim_submission(
    active: &AtomicBool,
    submit_tx: &std::sync::mpsc::SyncSender<(UnixStream, String)>,
    stream: UnixStream,
    line: String,
) -> SubmissionClaim {
    if active
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return SubmissionClaim::Busy(stream);
    }
    match submit_tx.try_send((stream, line)) {
        Ok(()) => SubmissionClaim::Admitted,
        Err(TrySendError::Full((refused, _))) => {
            active.store(false, Ordering::SeqCst);
            SubmissionClaim::Busy(refused)
        }
        Err(TrySendError::Disconnected(_)) => {
            active.store(false, Ordering::SeqCst);
            SubmissionClaim::WorkerGone
        }
    }
}

/// Read one control request line on the accept thread so the message can be
/// classified before dispatch. Bounded by the existing request timeout so a
/// connected-but-silent client cannot park the accept loop; the timeout is
/// cleared before dispatch so downstream handling (including the attach
/// handshake) sees the same blocking socket it always did. Clients send one
/// line then await the reply (attach waits for the magic prelude), so the
/// buffer holds no pipelined bytes after the newline.
fn read_control_request_line(stream: &mut UnixStream) -> Result<Option<String>> {
    stream
        .set_read_timeout(Some(CONTROL_REQUEST_TIMEOUT))
        .context("failed to bound control request read")?;
    let mut line = String::new();
    let bytes_read = BufReader::new(stream.try_clone()?)
        .read_line(&mut line)
        .context("failed to read control message")?;
    stream
        .set_read_timeout(None)
        .context("failed to clear control request timeout")?;
    if bytes_read == 0 {
        return Ok(None);
    }
    Ok(Some(line))
}

#[allow(clippy::too_many_arguments)]
fn start_full(
    record: SessionRecord,
    writer: SharedPtyWriter,
    events_log: EventLog,
    state_machine: Arc<StateMachine>,
    term: Option<TermHooks>,
    human_input: Arc<HumanInputState>,
    codex_delivery: Option<crate::activity::CodexDeliveryControl>,
) -> Result<()> {
    let socket_path = record.socket_path.clone();
    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("failed to bind {}", socket_path.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
        .context("restrict control socket permissions")?;

    // the submission worker owns one in-flight submitted turn, including its
    // confirmation. raw keys use a separate worker below, while writer-free
    // probes are answered inline. both workers serialize actual bytes through
    // the same PTY writer lock and the same control handler.
    let active = Arc::new(AtomicBool::new(false));
    let (submit_tx, submit_rx) =
        std::sync::mpsc::sync_channel::<(UnixStream, String)>(CONTROL_SUBMIT_QUEUE_DEPTH);
    start_control_worker(
        submit_rx,
        Some(Arc::clone(&active)),
        record.clone(),
        writer.clone(),
        events_log.clone(),
        Arc::clone(&state_machine),
        term.clone(),
        Arc::clone(&human_input),
        codex_delivery.clone(),
    );

    // raw terminal input must remain usable while a submitted turn waits for
    // harness confirmation. its own bounded worker still takes the shared PTY
    // writer lock, so keys cannot interleave with a bracketed paste and a
    // blocked write cannot stall presence probes on the accept thread.
    let (input_tx, input_rx) = std::sync::mpsc::sync_channel::<(UnixStream, String)>(1);
    start_control_worker(
        input_rx,
        None,
        record.clone(),
        writer.clone(),
        events_log.clone(),
        Arc::clone(&state_machine),
        term.clone(),
        Arc::clone(&human_input),
        codex_delivery.clone(),
    );

    thread::spawn(move || {
        let harness = record.harness;
        for stream in listener.incoming() {
            if let Ok(stream) = &stream
                && !control_peer_is_owner(stream)
            {
                continue;
            }
            match stream {
                Ok(mut stream) => match read_control_request_line(&mut stream) {
                    Err(error) => {
                        eprintln!("Team Machine: control stream failed: {error:#}");
                    }
                    Ok(None) => {}
                    Ok(Some(line)) => {
                        let message = serde_json::from_str::<ControlMessage>(line.trim()).ok();
                        let needs_writer =
                            message.as_ref().is_some_and(control_message_needs_writer);
                        // empty term_input probes never take the PTY writer
                        // lock, so raw-key backpressure must not delay them.
                        let raw_input = match message {
                            Some(ControlMessage::TermInput { bytes_b64 }) => !bytes_b64.is_empty(),
                            Some(ControlMessage::TermInputLossless { .. }) => true,
                            _ => false,
                        };
                        if !needs_writer && !raw_input {
                            if let Err(error) = handle_control_line(
                                stream,
                                &line,
                                StreamCtx {
                                    record: &record,
                                    writer: Arc::clone(&writer),
                                    events_log: events_log.clone(),
                                    state_machine: &state_machine,
                                    term: term.as_ref(),
                                    human_input: &human_input,
                                    codex_delivery: codex_delivery.as_ref(),
                                    harness,
                                },
                            ) {
                                eprintln!("Team Machine: control stream failed: {error:#}");
                            }
                        } else {
                            let claim = if raw_input {
                                match input_tx.try_send((stream, line)) {
                                    Ok(()) => SubmissionClaim::Admitted,
                                    Err(TrySendError::Full((refused, _))) => {
                                        SubmissionClaim::Busy(refused)
                                    }
                                    Err(TrySendError::Disconnected(_)) => {
                                        SubmissionClaim::WorkerGone
                                    }
                                }
                            } else {
                                try_claim_submission(&active, &submit_tx, stream, line)
                            };
                            match claim {
                                SubmissionClaim::Admitted => {}
                                SubmissionClaim::Busy(mut refused) => {
                                    let reason = if raw_input {
                                        "terminal input is backlogged"
                                    } else {
                                        "submitting another turn"
                                    };
                                    let _ = write_control_response(
                                            &mut refused,
                                            format!(
                                                "control_busy: target {} is {reason}; nothing was written, so it is safe to resend after the current submission finishes\n",
                                                record.id,
                                            )
                                            .as_bytes(),
                                        );
                                }
                                SubmissionClaim::WorkerGone => {
                                    eprintln!("Team Machine: control submission worker exited");
                                    break;
                                }
                            }
                        }
                    }
                },
                Err(error) => {
                    eprintln!("Team Machine: control listener failed: {error}");
                    break;
                }
            }
        }
    });

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn start_control_worker(
    submit_rx: std::sync::mpsc::Receiver<(UnixStream, String)>,
    active: Option<Arc<AtomicBool>>,
    record: SessionRecord,
    writer: SharedPtyWriter,
    events_log: EventLog,
    state_machine: Arc<StateMachine>,
    term: Option<TermHooks>,
    human_input: Arc<HumanInputState>,
    codex_delivery: Option<crate::activity::CodexDeliveryControl>,
) {
    thread::spawn(move || {
        let harness = record.harness;
        for (stream, line) in submit_rx {
            if let Err(error) = handle_control_line(
                stream,
                &line,
                StreamCtx {
                    record: &record,
                    writer: Arc::clone(&writer),
                    events_log: events_log.clone(),
                    state_machine: &state_machine,
                    term: term.as_ref(),
                    human_input: &human_input,
                    codex_delivery: codex_delivery.as_ref(),
                    harness,
                },
            ) {
                eprintln!("Team Machine: control stream failed: {error:#}");
            }
            // Release the single active slot only after the submission's
            // reply is written, so a racing second submission is refused for
            // the whole active window and the next one is admitted after it.
            if let Some(active) = active.as_ref() {
                active.store(false, Ordering::SeqCst);
            }
        }
    });
}

/// `actor` records the sender without the agent-mail envelope
/// `source_session` adds, for text delivered on someone's behalf.
pub fn send(request: SendRequest, actor: Option<crate::events::ActionActor>) -> Result<i32> {
    // an old id names the agent: local control reaches its current run.
    let id = crate::succession::current(&session::resolve_id(&request.session)?)?;
    let harness = session::load_record(&id)?.harness;
    match inject_send(
        &id,
        &request.text,
        request.enter,
        request.source_session.as_deref(),
        request.client_message_id.as_deref(),
        InjectSendOptions {
            actor,
            ..InjectSendOptions::default()
        },
        harness,
    )? {
        SendReply::Delivered => {
            if let Ok(record) = session::load_record(&id) {
                let _ = crate::mailbox::deliver_consumed(
                    &record.scope,
                    request.source_session.as_deref().unwrap_or("team-machine"),
                    &id,
                    &request.text,
                    request.client_message_id.as_deref(),
                );
            }
            Ok(0)
        }
        SendReply::LegacyInserted => Ok(0),
        // the text is in a busy target's composer and gets consumed when its
        // turn ends. a success, so the caller does not resend it.
        SendReply::QueuedMidTurn(reason) => {
            if let Ok(record) = session::load_record(&id) {
                let _ = crate::mailbox::deliver_consumed(
                    &record.scope,
                    request.source_session.as_deref().unwrap_or("team-machine"),
                    &id,
                    &request.text,
                    request.client_message_id.as_deref(),
                );
            }
            eprintln!("queued for {id} until its current turn ends: {reason}");
            Ok(0)
        }
        SendReply::PendingStartup => anyhow::bail!("target harness is still starting"),
        SendReply::QuestionRejected(_) => anyhow::bail!("target is asking a question"),
        SendReply::HumanInputPending => {
            anyhow::bail!("target has non-empty unsubmitted human input")
        }
        SendReply::SubmissionBusy(reason)
        | SendReply::TransportRejected(reason)
        | SendReply::ParkedUnsubmitted(reason) => {
            anyhow::bail!(reason)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexDeliveryCapability {
    Starting,
    AppServer,
    Pty,
}

fn codex_delivery_capability(socket_path: &Path) -> Result<CodexDeliveryCapability> {
    let capability = write_control(socket_path, &ControlMessage::DeliveryCapability)?;
    match capability.as_str() {
        "codex_app_server_starting" => Ok(CodexDeliveryCapability::Starting),
        "codex_app_server_v2" => Ok(CodexDeliveryCapability::AppServer),
        "codex_pty" | "" => Ok(CodexDeliveryCapability::Pty),
        _ => anyhow::bail!(
            "target Codex session reported unsupported delivery capability: {capability}"
        ),
    }
}

/// How a session's first prompt actually reaches its harness, and therefore
/// what counts as proof the harness accepted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeliveryTransport {
    /// The transport is not up yet; nothing may be delivered.
    Starting,
    /// Text is written into the harness's composer and submitted with a PTY
    /// Enter. The PTY takes the bytes whether or not the harness submits them,
    /// so acceptance is only observable in the harness's own event stream.
    Composer,
    /// Codex's app-server. `turn/start` is a JSON-RPC request whose response
    /// carries the id of the turn Codex opened, so a delivery that returns ok
    /// is itself the started-turn receipt. There is no composer.
    CodexAppServer,
}

pub(crate) fn delivery_transport(record: &SessionRecord) -> Result<DeliveryTransport> {
    if record.harness != Harness::Codex {
        return Ok(DeliveryTransport::Composer);
    }
    let socket_path = session::live_socket_path(&record.id)?;
    Ok(match codex_delivery_capability(&socket_path)? {
        CodexDeliveryCapability::Starting => DeliveryTransport::Starting,
        CodexDeliveryCapability::AppServer => DeliveryTransport::CodexAppServer,
        CodexDeliveryCapability::Pty => DeliveryTransport::Composer,
    })
}

pub fn command(request: CommandRequest) -> Result<i32> {
    ensure_slash_command(&request.text)?;
    // an old id names the agent: local control reaches its current run.
    let id = crate::succession::current(&session::resolve_id(&request.session)?)?;
    crate::authorization::enforce_local(crate::authorization::Action::SessionControl, &id)?;
    let record = session::load_record(&id)?;
    if !session::runner_accepts_commands(&record) {
        bail!("session `{id}` runner does not accept command input");
    }
    let socket_path = session::live_socket_path(&id)?;
    let actor = crate::events::ActionActor::current_or_local();
    let message = ControlMessage::Command {
        text: request.text,
        enter: request.enter,
        actor: Some(actor),
    };
    send_message(&socket_path, &message)
}

pub fn answer(request: AnswerRequest) -> Result<i32> {
    answer_with_request(request, None)
}

pub(crate) fn answer_with_request(
    request: AnswerRequest,
    request_id: Option<String>,
) -> Result<i32> {
    // an old id names the agent: local control reaches its current run.
    let id = crate::succession::current(&session::resolve_id(&request.session)?)?;
    crate::authorization::enforce_local(crate::authorization::Action::SessionControl, &id)?;
    let socket_path = session::live_socket_path(&id)?;
    let text = crate::answer::resolve_for_session(&id, &request.selection)?;
    let actor = crate::events::ActionActor::current_or_local();
    let message = ControlMessage::Answer {
        text,
        enter: request.enter,
        request_id,
        actor: Some(actor),
    };
    send_message(&socket_path, &message)
}

/// Deliver raw terminal-lens input to a session's PTY master via its
/// control socket. Used by `tm serve` to route `term.input`.
pub fn term_input(socket_path: &Path, bytes_b64: String) -> Result<i32> {
    send_message(socket_path, &ControlMessage::TermInput { bytes_b64 })
}

/// submit text through the live pty using the harness's paste and enter timing.
pub(crate) fn submit_pty_text(socket_path: &Path, harness: Harness, text: &str) -> Result<()> {
    let paste =
        base64::engine::general_purpose::STANDARD.encode(harness.submitted_text_payload(text));
    term_input(socket_path, paste)?;
    if let Some(delay) = harness.submit_after_text_delay(text) {
        thread::sleep(delay);
    }
    let enter = base64::engine::general_purpose::STANDARD.encode(b"\r");
    term_input(socket_path, enter)?;
    Ok(())
}

/// stage the complete quoted eval privately and inject only its loader. shell
/// line editors redraw large input per character, so feeding the script through
/// them can exhaust the bounded write even while consumption makes progress.
/// the loader removes its file before eval, including for blocking or exiting
/// scripts. quoting the inner eval also preserves trailing newlines in prompt.
pub(crate) fn submit_shell_first_prompt(
    socket_path: &Path,
    prompt: &str,
    client_message_id: Option<&str>,
) -> Result<()> {
    let directory = socket_path
        .parent()
        .context("shell control socket has no parent")?;
    let (mut script, path) = tempfile::NamedTempFile::new_in(directory)
        .context("stage shell first prompt")?
        .keep()
        .context("retain shell first prompt until consumed")?;
    write!(script, "eval {}", crate::activity::shell_quote(prompt))?;
    script.flush()?;
    let quoted_path = crate::activity::shell_quote(&path.to_string_lossy());
    // capture the whole file before producing executable text, so a failed
    // read or unlink aborts instead of executing a partial script. the
    // temporary variable lives only inside the command substitution. the
    // script also enters history: a person recalling the loader would find its
    // file gone, and the root guard asks them to rerun the identical command.
    let command = format!(
        "if [ -n \"${{ZSH_VERSION-}}\" ]; then print -rs -- \"$(cat -- {quoted_path})\"; elif [ -n \"${{BASH_VERSION-}}\" ]; then history -s -- \"$(cat -- {quoted_path})\"; fi 2>/dev/null; eval \"$(if p=$(cat -- {quoted_path}) && rm -- {quoted_path}; then printf %s \"$p\"; else printf %s false; fi)\"\n"
    );
    let payload = Harness::Shell.submitted_text_payload(&command);
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
    // a lost reply can follow a successful write. leave its loader's script
    // available; the shell removes it when consumed, even if the daemon dies.
    let reply = write_control(
        socket_path,
        &ControlMessage::TermInputLossless {
            bytes_b64: encoded,
            client_message_id: client_message_id.map(str::to_owned),
        },
    )?;
    match reply.as_str() {
        "ok" => {}
        "already_delivered" => std::fs::remove_file(&path)?,
        _ => bail!("shell first prompt failed: {reply}"),
    }
    Ok(())
}

/// budget for one lossless injection: the write plus the drain wait.
/// under the client's `CONTROL_REQUEST_TIMEOUT` so a child that never
/// consumes fails the delivery with a cause instead of wedging the writer
/// behind a client timeout.
const LOSSLESS_WRITE_BUDGET: Duration = Duration::from_secs(4);
/// a chunk written into an empty queue must fit its smallest limit, because
/// a pty master write blocks in the kernel, past any poll deadline, once
/// the slave's input queue is full and nothing reads it (macOS caps it at
/// 1024 bytes minus slack), so the chunk stays well under that. this is
/// the queued size: PARMRK doubles a valid 0xff byte into 0xff 0xff on the
/// way into the input queue, the only input flag that expands, so the
/// injection halves its source chunk when the slave has it set.
const LOSSLESS_WRITE_CHUNK: usize = 512;

/// write `bytes` into the PTY master with the slave held non-canonical,
/// so lines longer than the canonical limit arrive intact. only ICANON
/// (+VMIN/VTIME) changes: echo, signals and `\r`-to-`\n` stay as the
/// child set them, and the exact previous termios is restored before
/// returning, on every path. `master_fd` is a dup'd master fd; termios is
/// shared across both ends of the pty on macOS and Linux, so setting it
/// here governs what the slave's line discipline delivers.
///
/// the window closes on observed consumption, not on write completion: a
/// write returning only proves the kernel queued the bytes, and bytes
/// still queued when canonical mode returns are reprocessed through its
/// line limit (255 bytes on macOS) and truncated. the injection holds the
/// window until the slave's unread input depth reaches zero, so whatever
/// the child was slow to read still arrives intact. the writer lock is
/// held throughout, so no concurrent input can land between the last
/// depth check and the restore.
fn write_pty_input_lossless(
    writer: &mut dyn Write,
    master_fd: &OwnedFd,
    bytes: &[u8],
) -> Result<()> {
    use std::os::unix::io::AsRawFd;
    let fd = master_fd.as_raw_fd();
    let deadline = Instant::now() + LOSSLESS_WRITE_BUDGET;
    // resolve the slave side before touching termios, so a resolution
    // failure never opens a window pointlessly.
    let slave = open_slave_for_drain(fd)?;
    // safety: tcgetattr only reads the tty's termios into `saved`.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
        bail!(
            "lossless input cannot read slave termios: {}",
            io::Error::last_os_error()
        );
    }
    let mut raw = saved;
    raw.c_lflag &= !(libc::ICANON as libc::tcflag_t);
    // VMIN/VTIME are usize on macOS but u32 on Linux, hence the casts.
    #[allow(clippy::unnecessary_cast)]
    let (vmin, vtime) = (libc::VMIN as usize, libc::VTIME as usize);
    raw.c_cc[vmin] = 1;
    raw.c_cc[vtime] = 0;
    // safety: `fd` is the live pty master and `raw` derives from its own
    // termios read just above.
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
        bail!(
            "lossless input cannot hold the slave non-canonical: {}",
            io::Error::last_os_error()
        );
    }
    let guard = TermiosRestore { fd, saved };
    let result = poll_bounded_write(
        writer,
        fd,
        &slave,
        bytes,
        if saved.c_iflag & libc::PARMRK as libc::tcflag_t != 0 {
            LOSSLESS_WRITE_CHUNK / 2
        } else {
            LOSSLESS_WRITE_CHUNK
        },
        deadline,
    );
    // safety: restoring the exact termios read above.
    let restored = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &guard.saved) };
    // the explicit restore above already ran; the guard only covers a
    // panic inside the write or drain wait, and restoring twice is
    // idempotent anyway.
    std::mem::forget(guard);
    result?;
    if restored != 0 {
        bail!(
            "lossless input wrote {} bytes but failed to restore slave termios: {}",
            bytes.len(),
            io::Error::last_os_error()
        );
    }
    Ok(())
}

/// serializes `ptsname`, which returns static storage. injections are rare
/// and the hold is microseconds.
static PTSNAME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// open the slave side for input-depth checks. read-only plus `O_NOCTTY`
/// so a daemon wrapper never steals a controlling tty, and opened per
/// injection so no lingering slave fd perturbs HUP/EOF semantics.
fn open_slave_for_drain(master_fd: std::os::unix::io::RawFd) -> Result<OwnedFd> {
    use std::os::unix::fs::OpenOptionsExt;
    // `ttyname_r` refuses master fds on macOS; `ptsname` is the master-side
    // call on both platforms. it returns static storage, hence the lock.
    let _guard = PTSNAME_LOCK.lock().expect("ptsname lock poisoned");
    // safety: NULL-checked below and copied before the lock releases, so
    // no other thread can clobber the static buffer.
    let raw = unsafe { libc::ptsname(master_fd) };
    if raw.is_null() {
        bail!(
            "lossless input cannot resolve the slave device: {}",
            io::Error::last_os_error()
        );
    }
    let path = unsafe { std::ffi::CStr::from_ptr(raw) }
        .to_str()
        .context("lossless input slave device name is not UTF-8")?
        .to_owned();
    drop(_guard);
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY)
        .open(&path)
        .with_context(|| format!("lossless input cannot open slave device {path}"))
        .map(|file| file.into())
}

/// hold the lossless window until the child has consumed the injected
/// bytes, observed as a slave that polls not-readable. on linux the master
/// write lands in the slave's flip buffer and reaches the line discipline
/// queue asynchronously, so FIONREAD can read zero for bytes nobody has
/// consumed. `n_tty_poll` flushes that publication only when the queue
/// looks empty, then re-checks it, so a zero-timeout poll that comes back
/// not readable is the one answer that proves nothing is queued or in
/// flight; a readable answer means bytes are still unread. a child that
/// exits mid-drain polls not-readable (hangup), which reads as consumed:
/// delivery to a dead child is benign (the session exits with its own
/// outcome), and the writer already failed loudly on a lost pty during the
/// write itself.
fn wait_for_slave_drain(slave: &OwnedFd, bytes_len: usize, deadline: Instant) -> Result<()> {
    use std::os::unix::io::AsRawFd;
    let fd = slave.as_raw_fd();
    loop {
        if Instant::now() >= deadline {
            bail!(
                "lossless input stalled: the child never consumed {bytes_len} bytes within {:?}",
                LOSSLESS_WRITE_BUDGET
            );
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // safety: polls one valid fd without blocking; `poll` only writes `revents`.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            // an interrupted poll proved nothing, so it is retried, never read as empty.
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            bail!(
                "lossless input lost the pty while waiting for the child: {}",
                io::Error::last_os_error()
            );
        }
        if pfd.revents & libc::POLLNVAL != 0 {
            bail!("lossless input lost the pty while waiting for the child: invalid slave fd");
        }
        if pfd.revents & libc::POLLIN == 0 {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// best-effort termios restore if the lossless window panics mid-flight.
struct TermiosRestore {
    fd: std::os::unix::io::RawFd,
    saved: libc::termios,
}

impl Drop for TermiosRestore {
    fn drop(&mut self) {
        // safety: `fd` is the live pty master and `saved` is its own
        // termios; errors are unreportable from Drop by construction.
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved);
        }
    }
}

/// the queue is empty before every write and each write is followed by its
/// own drain wait, so a write never blocks on a full queue and the flip
/// buffer never holds more than one chunk. the chunk always fits the line discipline's
/// input queue, so one flush delivers all of it and an empty poll after
/// it means the child consumed it. without that bound, a reader that
/// empties the queue while the rest of the batch still waits in the flip
/// buffer (queue full, delivery kicked but not yet run) polls empty too
/// early, and the canonical restore truncates what is still in flight.
fn poll_bounded_write(
    writer: &mut dyn Write,
    fd: std::os::unix::io::RawFd,
    slave: &OwnedFd,
    bytes: &[u8],
    chunk_len: usize,
    deadline: Instant,
) -> Result<()> {
    // input already queued ahead of this injection must drain before the
    // first chunk, or that chunk could block against a full queue.
    wait_for_slave_drain(slave, 0, deadline)?;
    let mut offset = 0;
    while offset < bytes.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!(
                "lossless input stalled: the child accepted {}/{} bytes within {:?}",
                offset,
                bytes.len(),
                LOSSLESS_WRITE_BUDGET
            );
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // safety: polls one valid fd with a bounded timeout; `poll` only
        // writes `revents`.
        let ready = unsafe {
            libc::poll(
                &mut pfd,
                1,
                remaining.as_millis().min(i32::MAX as u128) as i32,
            )
        };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            bail!("lossless input poll failed: {error}");
        }
        if ready == 0 {
            continue;
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            bail!(
                "lossless input lost the pty after {}/{} bytes",
                offset,
                bytes.len()
            );
        }
        if pfd.revents & libc::POLLOUT == 0 {
            continue;
        }
        let end = (offset + chunk_len).min(bytes.len());
        match writer.write(&bytes[offset..end]) {
            Ok(0) => bail!(
                "lossless input write returned zero after {}/{} bytes",
                offset,
                bytes.len()
            ),
            Ok(count) => {
                offset += count;
                writer.flush().context("lossless input flush failed")?;
                wait_for_slave_drain(slave, offset, deadline)?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => bail!(
                "lossless input write failed after {}/{} bytes: {error}",
                offset,
                bytes.len()
            ),
        }
    }
    writer.flush().context("lossless input flush failed")?;
    Ok(())
}

/// deliver a terminal-lens winsize negotiation to a session via its
/// control socket. `cols`/`rows` is the active attached viewport; 0/0 means
/// no remote attached. used by `tm serve` and cli attach.
pub fn term_resize(socket_path: &Path, cols: u16, rows: u16) -> Result<i32> {
    send_message(socket_path, &ControlMessage::TermResize { cols, rows })
}

pub fn update_settings(
    socket_path: &Path,
    model: Option<String>,
    effort: Option<String>,
    service_tier: Option<String>,
) -> Result<i32> {
    let reply = write_control_with_timeout(
        socket_path,
        &ControlMessage::UpdateSettings {
            model,
            effort,
            service_tier,
        },
        NATIVE_DELIVERY_CONTROL_TIMEOUT,
    )?;
    if reply != "ok" {
        anyhow::bail!("live settings update failed: {reply}");
    }
    Ok(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceProbeResult {
    pub attached_clients: usize,
    pub unsubmitted_input: bool,
}

/// Query whether a live session has terminal clients attached or unsubmitted
/// human input pending in its box.
pub fn probe_presence(socket_path: &Path) -> Result<PresenceProbeResult> {
    let response = write_control_with_timeout(
        socket_path,
        &ControlMessage::PresenceProbe,
        Duration::from_millis(250),
    )?;
    serde_json::from_str::<PresenceProbeResult>(&response)
        .with_context(|| format!("failed to parse presence probe response: {response}"))
}

/// Outcome of a low-level `Send` injection into a live session's control
/// socket.
pub enum SendReply {
    /// The listener accepted and submitted the text.
    Delivered,
    /// rollout shim (2026-07-21): a pre-11a0ee25 wrapper inserted the text but
    /// withheld Enter. the daemon must report that exact outcome instead of a
    /// 503, and must not append Enter because only the wrapper knows whether a
    /// local human draft is present. remove with t-mrul6ujx-l1g0.
    LegacyInserted,
    /// The listener's backstop rejected it because the target is mid-question.
    /// The daemon's safe-send normally catches this before injecting; this is
    /// the race / last-line-of-defense path.
    QuestionRejected(crate::delivery::SendDelivery),
    /// the listener rejected the send because human-origin terminal input is
    /// non-empty. The daemon records the message durably and reports the hold.
    HumanInputPending,
    /// The Codex relay exists but has not observed an initialized v2 thread.
    /// The daemon records the message as pending startup mail.
    PendingStartup,
    /// The text landed in a BUSY target's composer and no turn started inside
    /// the confirm window, which is what an agent TUI mid-turn is supposed to
    /// do. Reported as a success with a note, so the sender does not resend
    /// text that is already sitting there.
    QueuedMidTurn(String),
    /// The listener admits one submission at a time and another was in
    /// flight, so nothing was written. The daemon keeps the text as pending
    /// mail, which the idle nudge submits once the current turn ends.
    SubmissionBusy(String),
    /// The harness-native message API rejected delivery. Old wrappers take the
    /// PTY path before this point; a capable native wrapper fails explicitly.
    TransportRejected(String),
    /// The text sits in an idle target's composer and no turn started inside
    /// the confirm window, even after the Enter retry. The wrapper cannot say
    /// whether the harness swallowed Enter or is merely slow, and it left the
    /// text where it is, so a resend would paste it a second time. Distinct
    /// from [`SendReply::TransportRejected`], whose text is gone or never
    /// written and is safe to send again.
    ParkedUnsubmitted(String),
}

/// Delivery intent for one [`inject_send`]. A struct rather than two more
/// positional `bool`s: adjacent booleans at a call site are trivially
/// transposed, and these two mean opposite things about whether the target's
/// current turn may be disturbed.
#[derive(Debug, Clone, Default)]
pub struct InjectSendOptions {
    /// This is the attached human's own deliberate submission (explicit GUI
    /// chat), so it bypasses the unsubmitted-terminal-input hold and never
    /// interrupts the running turn.
    pub bypass_human_input: bool,
    /// Interrupt the target's current turn before injecting.
    pub urgent: bool,
    /// Sender actor identity.
    pub actor: Option<crate::events::ActionActor>,
}

/// Connect to a session's control socket, write `message`, and return the
/// listener's reply line (trimmed). Raw transport shared by every control verb.
fn write_control(socket_path: &Path, message: &ControlMessage) -> Result<String> {
    write_control_with_timeout(socket_path, message, CONTROL_REQUEST_TIMEOUT)
}

fn write_control_with_timeout(
    socket_path: &Path,
    message: &ControlMessage,
    timeout: Duration,
) -> Result<String> {
    let stream = UnixStream::connect(socket_path)
        .with_context(|| format!("failed to connect to {}", socket_path.display()))?;
    write_control_stream(stream, socket_path, message, timeout)
}

fn write_control_stream(
    mut stream: UnixStream,
    socket_path: &Path,
    message: &ControlMessage,
    timeout: Duration,
) -> Result<String> {
    stream
        .set_read_timeout(Some(timeout))
        .context("failed to set control response timeout")?;
    stream
        .set_write_timeout(Some(timeout))
        .context("failed to set control write timeout")?;
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .context("failed to write control message")?;
    stream.flush().context("failed to flush control message")?;

    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .map_err(|error| {
            // an expired receive timeout reads as EAGAIN on macOS ("resource
            // temporarily unavailable"): the session never answered in time.
            let timed_out = matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            );
            let error = anyhow::Error::new(error);
            if timed_out {
                error.context(format!(
                    "session control socket {} did not answer within {timeout:?}",
                    socket_path.display()
                ))
            } else {
                error.context("failed to read control response")
            }
        })?;
    Ok(response.trim().to_string())
}

/// `Some(reply)` when the wrapper refused and wrote nothing.
pub(crate) fn inject_idle_action(
    record: &SessionRecord,
    action: crate::idle_sessions::IdleAction,
    input_epoch_ms: u64,
) -> Result<Option<String>> {
    let socket = match session::live_socket_path(&record.id) {
        Ok(socket) => socket,
        Err(error) => return Ok(Some(format!("idle socket unavailable: {error:#}"))),
    };
    let stream = match UnixStream::connect(&socket) {
        Ok(stream) => stream,
        Err(error) => return Ok(Some(format!("idle socket connection failed: {error}"))),
    };
    let reply = write_control_stream(
        stream,
        &socket,
        &ControlMessage::IdleMaintenance {
            action,
            input_epoch_ms,
            idle_since_ms: crate::idle_sessions::idle_since(record),
        },
        NATIVE_DELIVERY_CONTROL_TIMEOUT,
    )?;
    Ok((reply != "ok").then_some(reply))
}

/// Control verbs that expect a plain `ok` reply (command / answer /
/// term.*). Any other reply is an error.
fn send_message(socket_path: &Path, message: &ControlMessage) -> Result<i32> {
    let reply = write_control(socket_path, message)?;
    if reply != "ok" {
        anyhow::bail!("control request failed: {reply}");
    }
    Ok(0)
}

/// Low-level: inject a `Send` control message into a live session's socket.
/// The single place that decides whether a send is *safe* (mid-question,
/// human-input-pending, offline) lives in the daemon's safe-send routing; this just
/// performs the accepted write and reports whether the listener's backstop
/// fired.
pub fn inject_send(
    id: &str,
    text: &str,
    enter: bool,
    source_session: Option<&str>,
    client_message_id: Option<&str>,
    options: InjectSendOptions,
    harness: Harness,
) -> Result<SendReply> {
    let slug = source_session.and_then(team_machine_source_slug);
    inject_send_with_sender_slug(
        id,
        text,
        enter,
        source_session,
        slug.as_deref(),
        client_message_id,
        options,
        harness,
    )
}

/// inject a send carrying display metadata resolved at the daemon boundary.
#[allow(clippy::too_many_arguments)]
pub(crate) fn inject_send_with_sender_slug(
    id: &str,
    text: &str,
    enter: bool,
    source_session: Option<&str>,
    source_slug: Option<&str>,
    client_message_id: Option<&str>,
    options: InjectSendOptions,
    harness: Harness,
) -> Result<SendReply> {
    let InjectSendOptions {
        bypass_human_input,
        urgent,
        actor,
    } = options;
    if harness == Harness::Shell {
        anyhow::bail!(
            "shell sessions do not accept chat messages; use explicit terminal input with tm session input type and tm session input key enter"
        );
    }
    if source_session == Some(id) {
        anyhow::bail!("refusing to send to own session {id}");
    }
    let socket_path = session::live_socket_path(id)?;
    let mut native_codex_delivery = false;
    if harness == Harness::Codex && enter {
        match codex_delivery_capability(&socket_path)? {
            CodexDeliveryCapability::Starting => return Ok(SendReply::PendingStartup),
            CodexDeliveryCapability::AppServer => native_codex_delivery = true,
            CodexDeliveryCapability::Pty => {
                // paginated saved threads are resumed by Codex's native TUI
                // because app-server cannot load them. The wrapper still owns the
                // same guarded, atomic PTY submission path used by other TUIs.
            }
        }
    }
    let actor = actor
        .or_else(|| {
            source_session.map(|src| {
                crate::events::ActionActor::agent_sender(src, source_slug.map(str::to_string))
            })
        })
        .or_else(|| Some(crate::events::ActionActor::current_or_local()));
    let mut message = ControlMessage::Send {
        text: text.to_string(),
        enter,
        source_session: source_session.map(str::to_string),
        source_slug: source_slug.map(str::to_string),
        client_message_id: client_message_id.map(str::to_string),
        bypass_human_input,
        urgent,
        actor: actor.clone(),
    };
    ensure_send_message_id(&mut message);

    let client_message_id = match &message {
        ControlMessage::Send {
            client_message_id, ..
        } => client_message_id.as_deref(),
        _ => unreachable!(),
    };
    let attachment_request = if enter && crate::share::has_staged_attachment_reference(text) {
        session::load_record_readonly(id).ok().map(|record| {
            let offset = std::fs::metadata(&record.events_path)
                .map(|status| status.len())
                .unwrap_or(0);
            (record, offset)
        })
    } else {
        None
    };
    let response = if native_codex_delivery {
        match write_control_with_timeout(&socket_path, &message, NATIVE_DELIVERY_CONTROL_TIMEOUT) {
            Ok(response) => response,
            Err(error)
                if error.chain().any(|cause| {
                    cause.downcast_ref::<io::Error>().is_some_and(|error| {
                        matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        )
                    })
                }) =>
            {
                return Ok(SendReply::TransportRejected(format!(
                    "target Codex control socket did not confirm native delivery within {NATIVE_DELIVERY_CONTROL_TIMEOUT:?}"
                )));
            }
            Err(error) => return Err(error),
        }
    } else {
        let timeout = if enter && harness.requires_submit_confirmation() {
            CONFIRMED_DELIVERY_CONTROL_TIMEOUT
        } else if urgent {
            URGENT_DELIVERY_CONTROL_TIMEOUT
        } else {
            CONTROL_REQUEST_TIMEOUT
        };
        write_control_with_timeout(&socket_path, &message, timeout)?
    };
    let reply = send_reply_from_control_response(id, &response);
    if matches!(reply, SendReply::Delivered)
        && let Some((record, offset)) = attachment_request
        && let Err(error) = acknowledge_legacy_attachment_send(&record, offset, client_message_id)
    {
        crate::note!("attachment acknowledgement deferred: {error:#}");
    }
    if native_codex_delivery
        && let SendReply::TransportRejected(reason) = &reply
        && reason.starts_with("thread not found: ")
    {
        // the native relay can outlive a thread that codex created over the
        // same app-server connection. the control socket still owns the live
        // pty, so submit through that working route instead of treating one
        // stale registry entry as an offline session.
        let mut record = session::load_record(id)?;
        session::enrich_delivery_state_from_events(&mut record);
        let mut prompt = source_session
            .map(|source| team_machine_prompt_from_source_with_slug(source, source_slug, text))
            .unwrap_or_else(|| text.to_string());
        let busy_at_injection = matches!(
            record.state,
            state::State::Running | state::State::Thinking | state::State::ToolCall
        );

        if urgent && !bypass_human_input && busy_at_injection {
            let interrupt = base64::engine::general_purpose::STANDARD
                .encode(record.harness.interrupt_sequence());
            let response = write_control(
                &socket_path,
                &ControlMessage::TermInput {
                    bytes_b64: interrupt,
                },
            )?;
            if response != "ok" {
                return Ok(SendReply::TransportRejected(format!(
                    "native Codex delivery lost its thread and the live PTY rejected the interrupt: {response}"
                )));
            }
            prompt = urgent_interrupt_notice(&prompt);
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                let settled = session::load_record(id)
                    .map(|mut current| {
                        session::enrich_delivery_state_from_events(&mut current);
                        !matches!(
                            current.state,
                            state::State::Running | state::State::Thinking | state::State::ToolCall
                        )
                    })
                    .unwrap_or(false);
                if settled {
                    break;
                }
                thread::sleep(Duration::from_millis(30));
            }
        }

        let event_offset = std::fs::metadata(&record.events_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        if let Err(error) = submit_pty_text(&socket_path, record.harness, &prompt) {
            return Ok(SendReply::TransportRejected(format!(
                "native Codex delivery lost its thread and the live PTY rejected the fallback submission: {error:#}"
            )));
        }

        let attachment_ids = crate::share::staged_attachment_ids(&prompt);
        let record_send = |ts_ms, attachment_ids: Vec<String>| {
            let event = Event::Send {
                ts_ms,
                text: prompt.clone(),
                enter: true,
                attachment_ids: attachment_ids.clone(),
                message_id: client_message_id.map(str::to_string),
                actor: actor.clone(),
            };
            if let Err(error) = events::append(&record.events_path, &event).and_then(|()| {
                crate::share::publish_sent_attachments(&record.id, ts_ms, &attachment_ids)
            }) {
                crate::note!("failed to record Codex PTY fallback delivery: {error:#}");
            }
        };
        if attachment_ids.is_empty() || (busy_at_injection && !urgent) {
            record_send(events::now_ms(), Vec::new());
        }

        if busy_at_injection && !urgent {
            return Ok(SendReply::QueuedMidTurn(
                "the native Codex thread was stale, so the text was placed in the live PTY composer while its current turn finishes"
                    .to_string(),
            ));
        }

        let wait_for_prompt = || {
            let deadline = Instant::now() + SUBMIT_CONFIRM_WINDOW;
            loop {
                if let Some(ts_ms) = events::user_message_timestamp_after_offset(
                    &record.events_path,
                    Harness::Codex,
                    &prompt,
                    event_offset,
                ) {
                    return Some(ts_ms);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(30));
            }
        };
        if let Some(ts_ms) = wait_for_prompt() {
            if !attachment_ids.is_empty() {
                record_send(ts_ms, attachment_ids);
            }
            return Ok(SendReply::Delivered);
        }

        let response = write_control(
            &socket_path,
            &ControlMessage::TermInput {
                bytes_b64: base64::engine::general_purpose::STANDARD.encode(b"\r"),
            },
        )?;
        if response == "ok"
            && let Some(ts_ms) = wait_for_prompt()
        {
            if !attachment_ids.is_empty() {
                record_send(ts_ms, attachment_ids);
            }
            return Ok(SendReply::Delivered);
        }
        return Ok(SendReply::TransportRejected(format!(
            "the native Codex thread was stale; the text reached {id}'s live PTY composer but Codex did not start a turn for it"
        )));
    }
    Ok(reply)
}

fn acknowledge_legacy_attachment_send(
    record: &SessionRecord,
    offset: u64,
    client_message_id: Option<&str>,
) -> Result<()> {
    let suffix = events::read_indexed_suffix(&record.events_path, offset, 0)?;
    let Some((_, event)) = suffix.events.into_iter().rev().find(|(_, event)| {
        matches!(
            event, Event::Send { message_id: Some(id), enter: true, .. }
                if Some(id.as_str()) == client_message_id
        )
    }) else {
        return Ok(());
    };
    let Event::Send {
        ts_ms,
        text,
        enter,
        message_id,
        actor,
        attachment_ids,
    } = event
    else {
        unreachable!();
    };
    if !attachment_ids.is_empty() {
        return Ok(());
    }
    let attachment_ids = crate::share::staged_attachment_ids(&text);
    if attachment_ids.is_empty() {
        return Ok(());
    }
    // an older live wrapper cannot include attachments in its receipt. use the
    // row appended by the accepted attempt, never the caller's retry body.
    events::append(
        &record.events_path,
        &Event::Send {
            ts_ms,
            text,
            enter,
            message_id,
            actor,
            attachment_ids: attachment_ids.clone(),
        },
    )?;
    crate::share::publish_sent_attachments(&record.id, ts_ms, &attachment_ids)
}

/// Stop the active turn of a codex app-server session through the provider's
/// own `turn/interrupt`. An `ok` means codex accepted the interrupt, not that
/// the turn stopped: the caller confirms termination from the provider's own
/// terminal record.
pub fn interrupt_native_codex_turn(id: &str) -> Result<()> {
    crate::authorization::enforce_local(crate::authorization::Action::SessionInterrupt, id)?;
    let socket_path = session::live_socket_path(id)?;
    let response = write_control(&socket_path, &ControlMessage::InterruptTurn)?;
    match response.as_str() {
        "ok" => Ok(()),
        "unsupported" => {
            anyhow::bail!("session `{id}` has no native codex turn to interrupt")
        }
        other => anyhow::bail!(
            "native codex interrupt for `{id}` failed: {}",
            other.strip_prefix("error:").unwrap_or(other)
        ),
    }
}

pub fn codex_model_api_snapshot(id: &str) -> Result<crate::activity::CodexModelApiSnapshot> {
    let socket_path = session::live_socket_path(id)?;
    let response = write_control(&socket_path, &ControlMessage::ModelApiToolCalls)?;
    let payload = response
        .strip_prefix("ok:")
        .context("target does not expose a model-api native snapshot")?;
    serde_json::from_str(payload).context("decode model-api native snapshot")
}

pub fn complete_codex_dynamic_tool(
    id: &str,
    call_id: &str,
    output: &str,
    success: bool,
) -> Result<()> {
    let socket_path = session::live_socket_path(id)?;
    let response = write_control_with_timeout(
        &socket_path,
        &ControlMessage::ModelApiToolResult {
            call_id: call_id.to_string(),
            output: output.to_string(),
            success,
        },
        NATIVE_DELIVERY_CONTROL_TIMEOUT,
    )?;
    if response == "ok" {
        Ok(())
    } else {
        bail!("model-api dynamic tool result was rejected: {response}")
    }
}

fn send_reply_from_control_response(id: &str, response: &str) -> SendReply {
    let legacy_question_prefix = format!(
        "target {id} is asking a question; send was not injected because it could answer accidentally. question: "
    );
    let answer_hint = crate::delivery::answer_hint(id);
    match response {
        "ok" => SendReply::Delivered,
        // wrappers from 94a090bc/96d0e476 used this wire reply. this is the
        // explicit rollout boundary; current listeners have one submit path
        // and never return `inserted`.
        "inserted" => SendReply::LegacyInserted,
        "human_input_pending" => SendReply::HumanInputPending,
        "pending_startup" => SendReply::PendingStartup,
        // the wrapper injected the text but could not prove the harness
        // submitted it, even after the discrete Enter retry. the sender must
        // know it is parked; re-sending would double the text in the composer.
        // the target was mid-turn when the paste landed, so no user-message was
        // ever going to appear inside the confirm window. the text is in its
        // composer and gets consumed when that turn ends.
        response if response.starts_with("queued_mid_turn:") => SendReply::QueuedMidTurn(
            response
                .trim_start_matches("queued_mid_turn:")
                .trim()
                .to_string(),
        ),
        response if response.starts_with("parked_unsubmitted:") => SendReply::ParkedUnsubmitted(
            response
                .trim_start_matches("parked_unsubmitted:")
                .trim()
                .to_string(),
        ),
        response if response.starts_with("not_submitted:") => SendReply::TransportRejected(
            response
                .trim_start_matches("not_submitted:")
                .trim()
                .to_string(),
        ),
        // the listener admits one submission at a time with no queue: this
        // text lost the race to another in-flight submission and nothing was
        // written. never a delivery and never the session gone: the daemon
        // holds it as pending mail for the next idle edge.
        response if response.starts_with("control_busy:") => SendReply::SubmissionBusy(
            response
                .trim_start_matches("control_busy:")
                .trim()
                .to_string(),
        ),
        response if response.starts_with("codex_api_error:") => {
            let reason = response.trim_start_matches("codex_api_error:").trim();
            if reason
                .contains("direct app-server input is not allowed for multi-agent v2 sub-agents")
            {
                let route = crate::session::load_record(id)
                    .ok()
                    .and_then(|record| record.parent_id)
                    .map(|parent| format!("; send to its parent `{parent}` instead"))
                    .unwrap_or_else(|| "; no parent is recorded for this target".to_string());
                SendReply::TransportRejected(format!(
                    "target `{id}` is a multi-agent v2 sub-agent and cannot receive direct input{route}"
                ))
            } else {
                SendReply::TransportRejected(reason.to_string())
            }
        }
        response if response.starts_with("question_rejected:") => {
            let payload = response.trim_start_matches("question_rejected:");
            match serde_json::from_str::<crate::delivery::SendDelivery>(payload) {
                Ok(delivery @ crate::delivery::SendDelivery::PendingQuestion { .. }) => {
                    SendReply::QuestionRejected(delivery)
                }
                Ok(_) | Err(_) => SendReply::TransportRejected(
                    "target returned an invalid pending-question rejection".to_string(),
                ),
            }
        }
        response if response.starts_with(&legacy_question_prefix) => {
            let question = response
                .strip_prefix(&legacy_question_prefix)
                .and_then(|details| details.strip_suffix(&format!(" {answer_hint}")))
                .map(str::trim)
                .map(|details| details.trim_end_matches('.'))
                .filter(|details| !details.is_empty());
            match question {
                Some(question) => {
                    SendReply::QuestionRejected(crate::delivery::SendDelivery::PendingQuestion {
                        question: question.to_string(),
                        options: Vec::new(),
                        answer_hint,
                    })
                }
                None => SendReply::TransportRejected(
                    "target returned an invalid legacy pending-question rejection".to_string(),
                ),
            }
        }
        "" => SendReply::TransportRejected(
            "target control socket closed without confirming delivery".to_string(),
        ),
        _ => SendReply::TransportRejected(response.to_string()),
    }
}

struct StreamCtx<'a> {
    record: &'a SessionRecord,
    writer: SharedPtyWriter,
    events_log: EventLog,
    state_machine: &'a Arc<StateMachine>,
    term: Option<&'a TermHooks>,
    human_input: &'a HumanInputState,
    codex_delivery: Option<&'a crate::activity::CodexDeliveryControl>,
    harness: Harness,
}

/// the reply for a send whose identity already reached the harness. a copy
/// still queued in the composer reports queued again, not delivered.
fn already_delivered_response(ctx: &StreamCtx<'_>, client_message_id: &str) -> String {
    if ctx
        .state_machine
        .queued_sends()
        .iter()
        .any(|send| send.client_message_id.as_deref() == Some(client_message_id))
    {
        return format!(
            "queued_mid_turn: the text is already in {}'s composer from a previous send and is still queued\n",
            ctx.record.id
        );
    }
    "ok\n".to_string()
}

/// claim a send's identity before any byte of it leaves, or return the reply
/// that answers the duplicate. the claim is what serializes this route with
/// the idle mail nudge, which writes held rows under the same identity: the
/// receipt check at the top of the handler runs before the writer lock, and
/// the receipt lands only after the write, so neither route's check alone
/// could stop the other.
fn claim_send_identity(
    ctx: &StreamCtx<'_>,
    client_message_id: Option<&str>,
) -> std::result::Result<Option<events::DeliveryGuard>, String> {
    let Some(client_message_id) = client_message_id.filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    match ctx.events_log.claim_delivery(client_message_id) {
        events::DeliveryClaim::Claimed(guard) => Ok(Some(guard)),
        events::DeliveryClaim::Delivered => Err(already_delivered_response(ctx, client_message_id)),
        events::DeliveryClaim::InFlight => Err(format!(
            "control_busy: the text is already being delivered to {}'s composer from a previous send and awaits the harness's acknowledgement\n",
            ctx.record.id
        )),
    }
}

/// withdraw the receipt of a send the sender was told is safe to resend: its
/// text no longer sits in the composer and no turn took it. a held copy of the
/// same identity must still be delivered, and a retry must write again. the
/// claim drops first so it cannot release a claim a racing route took after
/// the withdrawal.
fn withdraw_delivery(
    ctx: &StreamCtx<'_>,
    claim: Option<events::DeliveryGuard>,
    client_message_id: Option<&str>,
) {
    drop(claim);
    if let Some(client_message_id) = client_message_id {
        ctx.events_log.revoke_delivery(client_message_id);
    }
}

fn codex_pty_delivery(record: &SessionRecord) -> bool {
    record.harness == Harness::Codex && Harness::Codex.native_resume_id(&record.command).is_some()
}

/// the control reply for a send the codex app-server refused. a compacting
/// turn takes no input but ends on its own: nothing was written, so it
/// answers busy and the daemon holds the text as pending mail for the idle
/// edge instead of failing the sender.
fn codex_refusal_response(error: &str) -> String {
    let error = error.replace(['\r', '\n'], " ");
    // newer app-servers name the refusal by its error variant
    // (ActiveTurnNotSteerable, turn_kind Compact) instead of the old sentence.
    let lowered = error.to_ascii_lowercase();
    let compacting = lowered.contains("cannot steer a compact turn")
        || (lowered.contains("activeturnnotsteerable") && lowered.contains("compact"));
    let kind = if compacting {
        "control_busy"
    } else {
        "codex_api_error"
    };
    format!("{kind}: {error}\n")
}

/// claim an idle start's pending context exactly once. the atomic rename is
/// the claim: whichever first send wins it prepends the context, and every
/// later send finds nothing. an empty file still counts as claimed, so a
/// content-free deferral never prepends blank lines into a turn.
pub(crate) fn take_pending_context(session_id: &str) -> Option<String> {
    let path = crate::paths::pending_context_path(session_id).ok()?;
    let claimed = path.with_extension(format!("pending-context.claimed-{}", std::process::id()));
    std::fs::rename(&path, &claimed).ok()?;
    let context = std::fs::read_to_string(&claimed).ok();
    let _ = std::fs::remove_file(&claimed);
    context.filter(|text| !text.trim().is_empty())
}

/// give a claimed pending context back when its delivery failed before the
/// harness could see it, so the next send still carries it. only for hard
/// failures: text that reached the composer keeps its claim, because the
/// turn it starts already holds the context.
pub(crate) fn restore_pending_context(session_id: &str, pending: &Option<String>) {
    let Some(context) = pending else {
        return;
    };
    let Ok(path) = crate::paths::pending_context_path(session_id) else {
        return;
    };
    if path.exists() {
        return;
    }
    let _ = std::fs::write(&path, context);
}

/// an idle start's deferred first prompt above the send that carries it.
pub(crate) fn with_pending_context(context: &str, text: &str) -> String {
    format!("{context}\n\n{text}")
}

/// Stage text for the session's first submission to prepend, through the same
/// claim-once file an idle start uses. A native resume drops its composed
/// first prompt by design, so a relaunch that recreated the tree stages its
/// recovery note here instead; whichever route submits first (live send or
/// held-mail nudge) carries it exactly once. An earlier staging is
/// superseded; foreign content (an idle start's deferred brief) is never
/// overwritten, since the assignment outranks the note.
pub(crate) fn stage_pending_context(session_id: &str, text: &str) -> anyhow::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = crate::paths::pending_context_path(session_id)?;
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    if !existing.trim().is_empty() && !crate::worktree_lifecycle::is_recovery_note(&existing) {
        tracing::warn!(
            session_id,
            "recovery note not staged: pending context already holds foreign content"
        );
        return Ok(());
    }
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| {
            use std::io::Write;
            file.write_all(text.as_bytes())
        })
        .with_context(|| format!("stage pending context {}", path.display()))
}

/// Clear a staged recovery note left by an earlier relaunch that no send ever
/// consumed, so a later resume that recreated nothing does not prepend stale
/// news. Only the exact recovery marker is removed; idle-start deferred
/// prompts and anything else are left untouched.
pub(crate) fn clear_staged_recovery_note(session_id: &str) {
    let Ok(path) = crate::paths::pending_context_path(session_id) else {
        return;
    };
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if crate::worktree_lifecycle::is_recovery_note(&current) {
        let _ = std::fs::remove_file(&path);
    }
}

/// Synchronous read-then-handle path, kept for the focused unit tests that
/// drive the handler directly. Production listeners classify first and call
/// `handle_control_line`, so the accept thread never parks in a PTY write.
#[cfg(test)]
fn handle_stream(stream: UnixStream, ctx: StreamCtx<'_>) -> Result<()> {
    let mut line = String::new();
    let bytes_read = BufReader::new(stream.try_clone()?)
        .read_line(&mut line)
        .context("failed to read control message")?;
    if bytes_read == 0 {
        return Ok(());
    }
    handle_control_line(stream, &line, ctx)
}

/// The whole control request body for one already-read request line: the
/// single implementation behind the accept thread (writer-free messages),
/// the submission worker (writer messages), and the legacy `handle_stream`
/// path. Splitting the read from the body is what lets the accept loop
/// classify without parking in a kernel write.
fn handle_control_line(mut stream: UnixStream, line: &str, ctx: StreamCtx<'_>) -> Result<()> {
    let mut message: ControlMessage =
        serde_json::from_str(line.trim()).context("failed to parse control message")?;

    if ctx.harness == Harness::Shell && matches!(&message, ControlMessage::Send { .. }) {
        write_control_response(
            &mut stream,
            b"error:shell sessions do not accept chat messages; use explicit terminal input\n",
        )?;
        return Ok(());
    }

    let maintenance = if let ControlMessage::IdleMaintenance {
        action,
        input_epoch_ms,
        idle_since_ms,
    } = &message
    {
        let mut current = session::load_record(&ctx.record.id)?;
        session::enrich_delivery_state_from_events(&mut current);
        let rows = events::read_all_shared(&current.events_path)?;
        session::enrich_live_activity(&mut current, &rows);
        // a stalled-turn continue is the one action an open turn must not
        // refuse: the open turn is the defect it repairs. the epoch and
        // idle-since pins below still prove nothing moved since the daemon
        // measured the stall.
        if (crate::idle_sessions::has_open_turn(&rows)
            && *action != crate::idle_sessions::IdleAction::StalledTurn)
            || current.finished_at_ms.is_some()
            || !crate::idle_sessions::eligible(&current)
            || current.state != state::State::Idle
            || crate::idle_sessions::idle_since(&current) != *idle_since_ms
            || crate::idle_sessions::input_epoch(&current, &rows) != *input_epoch_ms
            || ctx.state_machine.snapshot().state != state::State::Idle
            || ctx.human_input.pending()
        {
            write_control_response(&mut stream, b"idle_busy\n")?;
            return Ok(());
        }
        let action = *action;
        message = match action {
            crate::idle_sessions::IdleAction::Compact => ControlMessage::Command {
                text: "/compact".into(),
                enter: true,
                actor: Some(events::ActionActor::system("idle_maintenance")),
            },
            crate::idle_sessions::IdleAction::Nudge
            | crate::idle_sessions::IdleAction::FinishRefused
            | crate::idle_sessions::IdleAction::StalledTurn => ControlMessage::Send {
                text: match action {
                    crate::idle_sessions::IdleAction::FinishRefused => {
                        crate::idle_sessions::finish_refused_text(&current)
                    }
                    crate::idle_sessions::IdleAction::StalledTurn => {
                        crate::idle_sessions::STALLED.into()
                    }
                    _ => crate::idle_sessions::NUDGE.into(),
                },
                enter: true,
                source_session: None,
                source_slug: None,
                client_message_id: None,
                bypass_human_input: false,
                urgent: false,
                actor: Some(events::ActionActor::system("idle_maintenance")),
            },
        };
        Some(action)
    } else {
        None
    };

    // cover internal sends and callers using the control socket directly as
    // well as daemon/CLI delivery. supplied identities remain unchanged.
    ensure_send_message_id(&mut message);

    let starts_input = match &message {
        ControlMessage::Send { .. }
        | ControlMessage::Command { .. }
        | ControlMessage::Answer { .. }
        | ControlMessage::UpdateSettings { .. }
        | ControlMessage::TermInputLossless { .. } => true,
        ControlMessage::TermInput { bytes_b64 } => !bytes_b64.is_empty(),
        _ => false,
    };
    if starts_input && crate::commands::respawn::staged_candidate_pending(ctx.record)? {
        let hint = crate::commands::respawn::staged_settlement_hint(ctx.record)
            .map(|(predecessor, request_id)| {
                format!(
                    "; finish it with `tm session respawn {predecessor} --settle-request {request_id}` on its machine (nothing was injected; the staged successor holds input until its link commits)"
                )
            })
            .unwrap_or_default();
        let reply = format!("error:successor is staged pending custody settlement{hint}\n");
        write_control_response(&mut stream, reply.as_bytes())?;
        return Ok(());
    }

    // Idempotent retry: the sender stamps a durable `client_message_id`, so a
    // resend of a message this wrapper already put in the PTY is answered
    // without writing anything twice. The wrapper owns this because the
    // wrapper is what actually delivers; the daemon used to answer the same
    // question by re-parsing the entire event log on every single send.
    // A duplicate whose original is still queued in the composer reports
    // queued again, not delivered: its turn has not started, so claiming `ok`
    // would count a heal that never resumed.
    if let ControlMessage::Send {
        client_message_id: Some(client_message_id),
        ..
    }
    | ControlMessage::TermInputLossless {
        client_message_id: Some(client_message_id),
        ..
    } = &message
        && ctx.events_log.delivery_was_recorded(client_message_id)
    {
        if matches!(&message, ControlMessage::TermInputLossless { .. }) {
            write_control_response(&mut stream, b"already_delivered\n")?;
            return Ok(());
        }
        write_control_response(
            &mut stream,
            already_delivered_response(&ctx, client_message_id).as_bytes(),
        )?;
        return Ok(());
    }

    match &message {
        ControlMessage::DeliveryCapability => {
            let response = if ctx.harness == Harness::Codex
                && ctx
                    .codex_delivery
                    .is_some_and(crate::activity::CodexDeliveryControl::is_ready)
            {
                b"codex_app_server_v2\n".as_slice()
            } else if ctx.harness == Harness::Codex && ctx.codex_delivery.is_some() {
                b"codex_app_server_starting\n".as_slice()
            } else if codex_pty_delivery(ctx.record) {
                b"codex_pty\n".as_slice()
            } else {
                b"pty\n".as_slice()
            };
            write_control_response(&mut stream, response)?;
            return Ok(());
        }
        ControlMessage::InterruptTurn => {
            let Some(delivery) = ctx.codex_delivery else {
                write_control_response(&mut stream, b"unsupported\n")?;
                return Ok(());
            };
            match delivery.interrupt_turn() {
                Ok(()) => write_control_response(&mut stream, b"ok\n")?,
                Err(error) => {
                    let error = error.replace(['\r', '\n'], " ");
                    write_control_response(&mut stream, format!("error:{error}\n").as_bytes())?;
                }
            }
            return Ok(());
        }
        ControlMessage::ModelApiToolCalls => {
            let Some(delivery) = ctx.codex_delivery else {
                write_control_response(&mut stream, b"unsupported\n")?;
                return Ok(());
            };
            match delivery.model_api_snapshot() {
                Ok(snapshot) => {
                    let encoded = serde_json::to_string(&snapshot)
                        .context("failed to encode Codex model API snapshot")?;
                    write_control_response(&mut stream, format!("ok:{encoded}\n").as_bytes())?;
                }
                Err(error) => {
                    let error = error.replace(['\r', '\n'], " ");
                    write_control_response(&mut stream, format!("error:{error}\n").as_bytes())?;
                }
            }
            return Ok(());
        }
        ControlMessage::ModelApiToolResult {
            call_id,
            output,
            success,
        } => {
            let Some(delivery) = ctx.codex_delivery else {
                write_control_response(&mut stream, b"unsupported\n")?;
                return Ok(());
            };
            match delivery.complete_dynamic_tool(call_id, output, *success) {
                Ok(()) => write_control_response(&mut stream, b"ok\n")?,
                Err(error) => {
                    let error = error.replace(['\r', '\n'], " ");
                    write_control_response(&mut stream, format!("error:{error}\n").as_bytes())?;
                }
            }
            return Ok(());
        }
        ControlMessage::TermInput { bytes_b64 } => {
            // Terminal-lens raw input. Write straight into the PTY master;
            // do NOT log an event (term.* is WS-transport-only).
            let bytes =
                decode_base64(bytes_b64).context("failed to decode term.input bytes_b64")?;
            if !bytes.is_empty() {
                let mut writer = ctx.writer.lock().expect("pty writer lock poisoned");
                writer
                    .write_all(&bytes)
                    .context("failed to write term.input")?;
                writer.flush().context("failed to flush term.input")?;
                ctx.human_input.observe(&bytes);
            }
            write_control_response(&mut stream, b"ok\n")?;
            return Ok(());
        }
        ControlMessage::TermInputLossless {
            bytes_b64,
            client_message_id,
        } => {
            // shell first-prompt injection. like TermInput this writes into
            // the PTY master and logs no event, but the bytes cross a
            // non-canonical line discipline so long lines arrive intact.
            // write failures reply `error:` rather than dropping the
            // stream: the delivery worker must fail startup loudly instead
            // of releasing its gate over a dropped prompt.
            let bytes = decode_base64(bytes_b64)
                .context("failed to decode term.input_lossless bytes_b64")?;
            if bytes.is_empty() {
                write_control_response(&mut stream, b"ok\n")?;
                return Ok(());
            }
            let Some(fd) = ctx.term.and_then(|term| term.pty_master_fd.as_ref()) else {
                write_control_response(&mut stream, b"error:no pty master for lossless input\n")?;
                return Ok(());
            };
            let _claim = match claim_send_identity(&ctx, client_message_id.as_deref()) {
                Ok(claim) => claim,
                Err(_) => {
                    // an unacknowledged injection is not success for shell
                    // startup. the caller retains its staged prompt.
                    write_control_response(
                        &mut stream,
                        b"error:shell first prompt is in flight\n",
                    )?;
                    return Ok(());
                }
            };
            let mut writer = ctx.writer.lock().expect("pty writer lock poisoned");
            match write_pty_input_lossless(&mut **writer, fd, &bytes) {
                Ok(()) => {
                    ctx.human_input.observe(&bytes);
                    if let Some(message_id) = client_message_id {
                        ctx.events_log.record_delivery(message_id)?;
                    }
                    write_control_response(&mut stream, b"ok\n")?;
                }
                Err(error) => {
                    let error = error.to_string().replace(['\r', '\n'], " ");
                    write_control_response(&mut stream, format!("error:{error}\n").as_bytes())?;
                }
            }
            return Ok(());
        }
        ControlMessage::TermResize { cols, rows } => {
            // terminal-lens winsize negotiation. `cols`/`rows` is the active
            // remote client's viewport; the hook applies the pty winsize.
            if let Some(term) = ctx.term {
                (term.resize)(*cols, *rows);
            }
            write_control_response(&mut stream, b"ok\n")?;
            return Ok(());
        }
        ControlMessage::TermAttach { history, live } => {
            let Some(term) = ctx.term else {
                write_control_response(&mut stream, b"unsupported\n")?;
                return Ok(());
            };
            (term.attach)(stream, *history, *live);
            return Ok(());
        }
        ControlMessage::PresenceProbe => {
            let attached_clients = ctx
                .term
                .as_ref()
                .map(|term| (term.attached_clients)())
                .unwrap_or(0);
            let unsubmitted_input =
                ctx.human_input.has_unsubmitted_input() || ctx.human_input.pending();
            let mut response = serde_json::to_vec(&PresenceProbeResult {
                attached_clients,
                unsubmitted_input,
            })?;
            response.push(b'\n');
            write_control_response(&mut stream, &response)?;
            return Ok(());
        }
        ControlMessage::UpdateSettings {
            model,
            effort,
            service_tier,
        } => {
            for value in [model, effort, service_tier].into_iter().flatten() {
                if value.contains('\r') || value.contains('\n') {
                    write_control_response(&mut stream, b"invalid setting value\n")?;
                    return Ok(());
                }
            }
            if let Some(apply) = ctx.term.and_then(|term| term.settings.as_ref()) {
                let reply = if service_tier.is_some() {
                    format!("{} has no service tier setting", ctx.harness.as_str())
                } else {
                    apply(model.clone(), effort.clone())
                        .err()
                        .unwrap_or_else(|| "ok".to_string())
                };
                write_control_response(&mut stream, reply.replace(['\r', '\n'], " ").as_bytes())?;
                write_control_response(&mut stream, b"\n")?;
                return Ok(());
            }
            if ctx.harness == Harness::Codex {
                let Some(delivery) = ctx.codex_delivery else {
                    write_control_response(
                        &mut stream,
                        b"codex app-server settings are unavailable\n",
                    )?;
                    return Ok(());
                };
                match delivery.update_settings(model.clone(), effort.clone(), service_tier.clone())
                {
                    Ok(()) => write_control_response(&mut stream, b"ok\n")?,
                    Err(error) => {
                        let error = error.replace(['\r', '\n'], " ");
                        write_control_response(&mut stream, error.as_bytes())?;
                        write_control_response(&mut stream, b"\n")?;
                    }
                }
                return Ok(());
            }
            if ctx.harness != Harness::Claude {
                write_control_response(
                    &mut stream,
                    format!(
                        "{} does not expose live model settings\n",
                        ctx.harness.as_str()
                    )
                    .as_bytes(),
                )?;
                return Ok(());
            }
            if service_tier.is_some() {
                write_control_response(&mut stream, b"Claude has no service tier setting\n")?;
                return Ok(());
            }
            if ctx.human_input.pending() {
                write_control_response(&mut stream, b"the terminal has unsubmitted human input\n")?;
                return Ok(());
            }
            if matches!(
                ctx.state_machine.snapshot().state,
                state::State::Running | state::State::Thinking | state::State::ToolCall
            ) {
                write_control_response(
                    &mut stream,
                    b"wait for the current Claude turn to finish\n",
                )?;
                return Ok(());
            }

            if let Some(model) = model {
                let text = format!("/model {model}");
                let mut writer = ctx.writer.lock().expect("pty writer lock poisoned");
                write_submitted_turn_locked(&mut **writer, ctx.harness, &text, true)?;
                ctx.human_input.mark_submitted();
                drop(writer);
                record_injection(
                    &ctx.events_log,
                    ctx.harness,
                    "command",
                    &text,
                    true,
                    None,
                    None,
                );
            }
            if let Some(effort) = effort {
                let text = format!("/effort {effort}");
                let mut writer = ctx.writer.lock().expect("pty writer lock poisoned");
                write_submitted_turn_locked(&mut **writer, ctx.harness, &text, true)?;
                ctx.human_input.mark_submitted();
                drop(writer);
                record_injection(
                    &ctx.events_log,
                    ctx.harness,
                    "command",
                    &text,
                    true,
                    None,
                    None,
                );
            }
            write_control_response(&mut stream, b"ok\n")?;
            return Ok(());
        }
        _ => {}
    }

    // While a codex model-downgrade prompt is on screen, Team Machine is
    // auto-declining it (keeping the capable model — see the state ticker).
    // Refuse to inject a manual send/answer/command in that window: each writes
    // text then Enter through the PTY, so any of them could land on the dialog's
    // downgrade default and silently drop the model. `input` (raw keys) stays
    // available as the deliberate manual override.
    if matches!(
        &message,
        ControlMessage::Send { .. }
            | ControlMessage::Answer { .. }
            | ControlMessage::Command { .. }
    ) && let Some(response) = downgrade_injection_rejection(ctx.record, ctx.state_machine)
    {
        write_control_response(&mut stream, response.as_bytes())?;
        write_control_response(&mut stream, b"\n")?;
        return Ok(());
    }

    if let ControlMessage::Send { .. } = &message
        && let Some(response) = pending_question_send_rejection(ctx.record, ctx.state_machine)
    {
        write_control_response(&mut stream, response.as_bytes())?;
        write_control_response(&mut stream, b"\n")?;
        return Ok(());
    }

    if let ControlMessage::Send {
        text, enter: true, ..
    }
    | ControlMessage::Answer {
        text, enter: true, ..
    }
    | ControlMessage::Command {
        text, enter: true, ..
    } = &message
        && text.contains("/attachments/att-")
        && let Err(error) = crate::share::validate_attachment_send(&ctx.record.id, text)
    {
        let error = error.to_string().replace(['\r', '\n'], " ");
        write_control_response(&mut stream, error.as_bytes())?;
        write_control_response(&mut stream, b"\n")?;
        return Ok(());
    }

    // `urgent` MUST be bound here. This branch returns before the PTY path
    // below, so a native-delivery Codex session never reaches the interrupt in
    // the writer-lock section. Dropping the flag on the floor here meant an
    // urgent send to Codex was steered into the running turn instead of
    // stopping it, and the reordering fix silently did nothing for Codex.
    if let ControlMessage::Send {
        text,
        enter: true,
        source_session,
        source_slug,
        client_message_id,
        urgent,
        actor,
        ..
    } = &message
        && let Some(delivery) = ctx.codex_delivery
    {
        if !delivery.is_ready() {
            write_control_response(&mut stream, b"pending_startup\n")?;
            return Ok(());
        }
        let _delivery_claim = match claim_send_identity(&ctx, client_message_id.as_deref()) {
            Ok(claim) => claim,
            Err(response) => {
                write_control_response(&mut stream, response.as_bytes())?;
                return Ok(());
            }
        };
        let text = source_session
            .as_deref()
            .map(|source| {
                team_machine_prompt_from_source_with_slug(source, source_slug.as_deref(), text)
            })
            .unwrap_or_else(|| text.clone());
        // an idle start's deferred first prompt rides the first submitted
        // send. maintenance turns are the system's own, so they never claim it.
        let pending = if maintenance.is_none() {
            take_pending_context(&ctx.record.id)
        } else {
            None
        };
        let text = match &pending {
            Some(context) => with_pending_context(context, &text),
            None => text,
        };
        if let Some(message_id) = client_message_id
            .as_deref()
            .filter(|_| ctx.events_log.has_native_user_message_capture())
        {
            ctx.events_log.expect_user_message(message_id, &text);
        }
        let outcome = if maintenance.is_some() {
            delivery.deliver_idle(&text)
        } else {
            let recover_wake = source_session.is_some()
                || client_message_id.as_deref().is_some_and(|id| {
                    id.starts_with("wait-wake:")
                        || id.starts_with(crate::pause::WAKE_MESSAGE_ID_PREFIX)
                });
            delivery.deliver(&text, client_message_id.as_deref(), *urgent, recover_wake)
        };
        match outcome {
            Ok(()) => {
                record_injection(
                    &ctx.events_log,
                    ctx.harness,
                    "send",
                    &text,
                    true,
                    client_message_id.as_deref(),
                    actor.clone(),
                );
                if !text.trim().is_empty() {
                    ctx.state_machine.clear_question();
                    state::persist_state_to_record(ctx.record, &ctx.state_machine.snapshot());
                }
                write_control_response(&mut stream, b"ok\n")?;
            }
            Err(error) => {
                restore_pending_context(&ctx.record.id, &pending);
                if let Some(message_id) = client_message_id
                    .as_deref()
                    .filter(|_| ctx.events_log.has_native_user_message_capture())
                {
                    ctx.events_log.cancel_expected_user_message(message_id);
                }
                write_control_response(&mut stream, codex_refusal_response(&error).as_bytes())?;
            }
        }
        return Ok(());
    }

    if matches!(&message, ControlMessage::Send { enter: true, .. })
        && ctx.harness == Harness::Codex
        && !codex_pty_delivery(ctx.record)
    {
        write_control_response(
            &mut stream,
            b"codex_api_error: native app-server delivery is unavailable for this session\n",
        )?;
        return Ok(());
    }

    let (text, enter, kind, urgent, bypass_human_input, actor) = match &message {
        ControlMessage::Send {
            text,
            enter,
            source_session,
            source_slug,
            urgent,
            bypass_human_input,
            actor,
            ..
        } => (
            source_session
                .as_deref()
                .map(|source| {
                    team_machine_prompt_from_source_with_slug(source, source_slug.as_deref(), text)
                })
                .unwrap_or_else(|| text.clone()),
            *enter,
            "send",
            *urgent,
            *bypass_human_input,
            actor.clone(),
        ),
        ControlMessage::Command { text, enter, actor } => {
            ensure_slash_command(text)?;
            (text.clone(), *enter, "command", false, true, actor.clone())
        }
        ControlMessage::Answer {
            text, enter, actor, ..
        } => (text.clone(), *enter, "answer", false, true, actor.clone()),
        ControlMessage::DeliveryCapability
        | ControlMessage::IdleMaintenance { .. }
        | ControlMessage::InterruptTurn
        | ControlMessage::ModelApiToolCalls
        | ControlMessage::ModelApiToolResult { .. }
        | ControlMessage::UpdateSettings { .. }
        | ControlMessage::TermInput { .. }
        | ControlMessage::TermInputLossless { .. }
        | ControlMessage::TermResize { .. }
        | ControlMessage::TermAttach { .. }
        | ControlMessage::PresenceProbe => unreachable!(),
    };

    // One critical section for the whole submission: the hold decision, the
    // urgent interrupt, the paste, and the Enter all run under the single
    // shared PTY writer lock that every other writer to this PTY takes.
    //
    // The *order* here is the fix. The interrupt used to live in the daemon
    // (`serve.rs` safe_send), which ran it before re-checking human input — so
    // a key accepted in that window got the agent's turn interrupted and then
    // the send held anyway, destroying a turn for a message that was never
    // delivered. The interrupt is now downstream of the hold decision and
    // inside the same lock, so that outcome is unreachable rather than
    // unlikely. Local stdin records its key before taking this same lock, so a
    // key racing us either wins the hold above or lands after the Enter below.
    // snapshot open tool calls outside the writer lock so the injection does
    // not perform full-history event log I/O while holding the PTY writer lock.
    let open_tools_snapshot = if matches!(ctx.state_machine.snapshot().state, state::State::Idle) {
        Some(crate::events::OpenToolSnapshot::from_path(
            &ctx.record.events_path,
        ))
    } else {
        None
    };
    let mut writer = ctx.writer.lock().expect("pty writer lock poisoned");
    let request_id = match &message {
        ControlMessage::Answer { request_id, .. } => request_id.as_deref(),
        _ => None,
    };
    let selection_keys = if let Some(request_id) = request_id {
        match ctx.state_machine.answer_request_keys(request_id, &text) {
            Ok(keys) => keys.map(|keys| (request_id, keys)),
            Err(error) => {
                write_control_response(&mut stream, format!("{error}\n").as_bytes())?;
                return Ok(());
            }
        }
    } else {
        None
    };
    if maintenance.is_some()
        && (ctx.state_machine.snapshot().state != state::State::Idle
            || ctx.human_input.pending()
            || open_tools_snapshot
                .as_ref()
                .is_none_or(|tools| tools.has_open()))
    {
        drop(writer);
        write_control_response(&mut stream, b"idle_busy\n")?;
        return Ok(());
    }
    if kind == "send" && !bypass_human_input && ctx.human_input.pending() {
        drop(writer);
        write_control_response(&mut stream, b"human_input_pending\n")?;
        return Ok(());
    }
    // a Claude settings panel left open takes the paste as search text and
    // the text is lost while the send reads as written. Esc closes the focused
    // panel without touching a running turn; if it stays open, nothing is typed.
    if ctx.harness == Harness::Claude
        && !text.trim().is_empty()
        && ctx.state_machine.claude_settings_panel_open()
    {
        write_all_to_pty(&mut **writer, b"\x1b")?;
        flush_pty(&mut **writer)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while ctx.state_machine.claude_settings_panel_open() {
            if std::time::Instant::now() >= deadline {
                drop(writer);
                write_control_response(
                    &mut stream,
                    format!(
                        "not_submitted: {} is showing a settings panel that did not close on Esc, so nothing was typed; it is safe to resend\n",
                        ctx.record.id
                    )
                    .as_bytes(),
                )?;
                return Ok(());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    let client_message_id = match &message {
        ControlMessage::Send {
            client_message_id, ..
        } => client_message_id.as_deref(),
        _ => None,
    };
    let delivery_claim = match claim_send_identity(&ctx, client_message_id) {
        Ok(claim) => claim,
        Err(response) => {
            drop(writer);
            write_control_response(&mut stream, response.as_bytes())?;
            return Ok(());
        }
    };
    // an idle start's deferred first prompt rides the first submitted send,
    // claimed past every hold so a held send never consumes context it did
    // not deliver. slash commands and answers keep their exact shape, and
    // maintenance turns are the system's own, so none of them claim it.
    let pending = if kind == "send" && enter && maintenance.is_none() {
        take_pending_context(&ctx.record.id)
    } else {
        None
    };
    let mut text = match &pending {
        Some(context) => with_pending_context(context, &text),
        None => text,
    };

    // Disruptive delivery: stop the current turn, then wait — bounded — for the
    // harness to leave its busy states before pasting. An explicit human chat
    // send (`bypass_human_input`) is the attached human's own submission and
    // never interrupts.
    //
    // The busy label alone is not enough to justify the key. Claude's
    // interrupt is ESC ESC, which stops a running turn but opens the rewind
    // menu ("Restore the code and/or conversation to the point before…") at an
    // idle composer — and the state machine holds `Running` through a native
    // turn for up to 60s of silence, so a second urgent send moments after the
    // first routinely fires it at a session that already stopped. The next
    // paste then lands inside that menu, where Enter selects a rewind instead
    // of submitting. Observed on p1984 (2026-07-24): the rewind menu and an
    // "[team-machine] 2 pending message(s)" paste sit adjacent in its pty log.
    // A live agent TUI repaints its spinner several times a second, so recent
    // output is the signal that a turn is genuinely in flight.
    if urgent
        && !bypass_human_input
        && matches!(
            ctx.state_machine.snapshot().state,
            state::State::Running | state::State::Thinking | state::State::ToolCall
        )
        && ctx.state_machine.ms_since_last_chunk() < INTERRUPT_OUTPUT_FRESHNESS_MS
    {
        write_all_to_pty(&mut **writer, ctx.harness.interrupt_sequence())
            .context("failed to write urgent interrupt")?;
        flush_pty(&mut **writer).context("failed to flush urgent interrupt")?;
        text = urgent_interrupt_notice(&text);
        let step = std::time::Duration::from_millis(150);
        let cap = std::time::Duration::from_secs(4);
        let mut waited = std::time::Duration::ZERO;
        while waited < cap
            && matches!(
                ctx.state_machine.snapshot().state,
                state::State::Running | state::State::Thinking | state::State::ToolCall
            )
        {
            thread::sleep(step);
            waited += step;
        }
    }

    let expected_native_message_id =
        client_message_id.filter(|_| ctx.events_log.has_native_user_message_capture());
    if let Some(message_id) = expected_native_message_id {
        ctx.events_log.expect_user_message(message_id, &text);
    }
    // Captured under the writer lock, immediately before the bytes go out, so
    // the confirmation below judges the state this submission actually landed
    // on rather than one the urgent settle or another writer moved since.
    let submitted_at = SubmittedAt::now(ctx.record);
    // an agent whose native turn ended while a background task (e.g. agy's
    // asynchronous run_command or muse command) is still running is not
    // idle: the task is executing, so an injected send legitimately waits in
    // the composer and must not be treated as a parked failure.
    let idle_at_injection = matches!(ctx.state_machine.snapshot().state, state::State::Idle)
        && !open_tools_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.has_open());
    let submission = if let Some((request_id, keys)) = selection_keys {
        if let Err(error) = write_screen_answer(
            &mut **writer,
            ctx.state_machine,
            request_id,
            &text,
            &keys,
            enter,
        ) {
            write_control_response(&mut stream, format!("{error}\n").as_bytes())?;
            return Ok(());
        }
        Ok(())
    } else if maintenance == Some(crate::idle_sessions::IdleAction::Compact) {
        match ctx
            .state_machine
            .with_idle(|| write_submitted_turn_locked(&mut **writer, ctx.harness, &text, enter))
        {
            Some(result) => result,
            None => {
                drop(writer);
                write_control_response(&mut stream, b"idle_busy\n")?;
                return Ok(());
            }
        }
    } else if kind == "send" {
        write_send_locked(&mut **writer, ctx.record, ctx.state_machine, &text, enter)
    } else {
        write_submitted_turn_locked(&mut **writer, ctx.harness, &text, enter)
    };
    if let Err(error) = submission {
        restore_pending_context(&ctx.record.id, &pending);
        if let Some(message_id) = expected_native_message_id {
            ctx.events_log.cancel_expected_user_message(message_id);
        }
        return Err(error);
    }
    // The Enter submitted the composer, so any draft the model held — a
    // bypassed GUI send submits the human's own words along with its text —
    // is gone. Under the same writer lock as the hold check above, so a
    // keystroke racing us either won the hold or lands after this and is
    // tracked. Without this the indefinite hold would strand mail behind a
    // composer that is already empty.
    if enter {
        ctx.human_input.mark_submitted();
    }
    drop(writer);

    let needs_confirmation = kind == "send"
        && enter
        && !text.trim().is_empty()
        && !session::uses_acp_input(ctx.record)
        && ctx.harness.requires_submit_confirmation()
        && (idle_at_injection
            || ctx.events_log.has_native_user_message_capture()
            || ctx.harness == Harness::Agy);
    let waiting_attachment =
        needs_confirmation && crate::share::has_staged_attachment_reference(&text);
    if !waiting_attachment {
        record_injection(
            &ctx.events_log,
            ctx.harness,
            kind,
            &text,
            enter,
            client_message_id,
            actor.clone(),
        );
    }
    if kind != "command" && enter && !text.trim().is_empty() {
        ctx.state_machine.clear_question_matching(request_id);
        state::persist_state_to_record(ctx.record, &ctx.state_machine.snapshot());
    }

    // An agent TUI can swallow the submit Enter while its paste chip is still
    // finalizing, leaving the text parked in the composer — and the write
    // succeeding says nothing about that. Confirmation used to run only for
    // `send --urgent`, in the daemon, so an ordinary `tm send` to a live idle
    // worker reported Delivered for a message the harness never submitted
    // (the `tm run --quiet` then `tm send` bug). It is a property of the
    // submission, not of urgency, so it runs here for every enter-send on a
    // harness that can park one.
    //
    // A send into a *busy* session is different: leaving Idle proves nothing
    // and only the native user-message can confirm it.
    // Without that capture there is nothing to confirm against — claiming
    // otherwise would turn every mid-turn send into a false failure — so the
    // submission is reported as written.
    if needs_confirmation {
        let mut confirmed = confirm_submitted_turn(
            ctx.record,
            &ctx.writer,
            ctx.human_input,
            ctx.state_machine,
            ctx.harness,
            &text,
            submitted_at,
            !idle_at_injection || ctx.harness == Harness::Agy,
        );
        let mut agy_failure = (ctx.harness == Harness::Agy)
            .then(|| agy_eligibility_failure_since(ctx.record, submitted_at.pty))
            .flatten();
        if agy_failure.is_some() && !confirmed {
            // agy has returned to its composer after a failed eligibility
            // check. discard any parked draft before resubmitting this turn.
            // but Ctrl-U is a whole-composer kill and the retry repastes over
            // whatever is there, so if the human typed into the composer while
            // we waited, leave their draft alone and just report the failure.
            let mut writer = ctx.writer.lock().expect("pty writer lock poisoned");
            if composer_holds_unsubmitted_human_input(ctx.human_input) {
                drop(writer);
            } else {
                let retry_at = SubmittedAt::now(ctx.record);
                write_all_to_pty(&mut **writer, b"\x15")?;
                write_submitted_turn_locked(&mut **writer, ctx.harness, &text, true)?;
                drop(writer);
                confirmed = turn_started(
                    ctx.record,
                    ctx.state_machine,
                    ctx.harness,
                    &text,
                    retry_at,
                    SUBMIT_CONFIRM_WINDOW,
                    true,
                );
                agy_failure = if confirmed {
                    agy_eligibility_failure_since(ctx.record, retry_at.pty)
                } else {
                    agy_eligibility_failure_since(ctx.record, retry_at.pty).or(agy_failure)
                };
            }
        }
        // agy runs a network-backed eligibility check on every submit, so
        // submit-to-evidence latency routinely exceeds the two fast windows
        // even when the paste submitted fine (p53224: the turn ran, the 503
        // was false). one bounded slow wait separates that case from a
        // genuinely parked paste before anything is reported. only for an
        // idle injection: a busy session is already running for reasons that
        // have nothing to do with our paste, so turn evidence there proves
        // nothing about our submission.
        if ctx.harness == Harness::Agy && agy_failure.is_none() && !confirmed && idle_at_injection {
            let mut open_tools = open_tools_snapshot.unwrap_or_default();
            let silent_pty = crate::pty::pty_log_head(ctx.record) == submitted_at.pty;
            let first_window = if silent_pty {
                Duration::from_secs(10)
            } else {
                AGY_SLOW_CONFIRM_WINDOW
            };
            let mut outcome = agy_slow_confirm(
                ctx.record,
                ctx.state_machine,
                &text,
                submitted_at,
                open_tools.clone(),
                first_window,
            );
            // if agy emitted zero pty bytes in 15s (5s fast + 10s slow), it dropped
            // the paste silently; clear and re-inject once before giving up.
            if matches!(outcome, AgySlowOutcome::Parked)
                && silent_pty
                && crate::pty::pty_log_head(ctx.record) == submitted_at.pty
            {
                let reinject_at = SubmittedAt {
                    events: submitted_at.events,
                    pty: crate::pty::pty_log_head(ctx.record),
                };
                if reinject_queued_send_unless_human_input(
                    &ctx.writer,
                    ctx.human_input,
                    ctx.state_machine,
                    ctx.record,
                    &text,
                    submitted_at.events,
                )
                .unwrap_or(false)
                {
                    open_tools.update_from_path(&ctx.record.events_path);
                    outcome = agy_slow_confirm(
                        ctx.record,
                        ctx.state_machine,
                        &text,
                        reinject_at,
                        open_tools,
                        Duration::from_secs(25),
                    );
                }
            }
            match outcome {
                AgySlowOutcome::Confirmed => confirmed = true,
                AgySlowOutcome::EligibilityFailed(reason) => agy_failure = Some(reason),
                // idle at injection, the paste went in under the one PTY
                // writer lock, and a turn is running: that turn is ours, and
                // only agy's native row is late. reporting it not_submitted
                // made callers stop working agents (p54454 stopped m17948).
                AgySlowOutcome::TurnRunning => confirmed = true,
                AgySlowOutcome::Parked => {
                    // genuinely parked: no turn evidence in the full budget.
                    // discard the draft so the composer is clean and a resend
                    // cannot double the text — unless the human typed into the
                    // composer while we waited. Ctrl-U kills the whole line, so
                    // it would take their draft down with ours.
                    let cleared = {
                        let mut writer = ctx.writer.lock().expect("pty writer lock poisoned");
                        if composer_holds_unsubmitted_human_input(ctx.human_input) {
                            false
                        } else {
                            write_all_to_pty(&mut **writer, b"\x15")?;
                            flush_pty(&mut **writer)?;
                            true
                        }
                    };
                    if let Some(message_id) = expected_native_message_id {
                        ctx.events_log.cancel_expected_user_message(message_id);
                    }
                    // a cleared composer took the context down with the text,
                    // so the resend carries it again; a held composer still
                    // holds it, so the claim stands.
                    if cleared {
                        restore_pending_context(&ctx.record.id, &pending);
                        withdraw_delivery(&ctx, delivery_claim, client_message_id);
                    }
                    let response = if cleared {
                        format!(
                            "not_submitted: the text reached {}'s composer but agy did not start a turn for it, even after an Enter retry and a {}s confirmation wait; the parked text was cleared from the composer so it is safe to resend\n",
                            ctx.record.id,
                            AGY_SLOW_CONFIRM_WINDOW.as_secs(),
                        )
                    } else {
                        format!(
                            "not_submitted: the text reached {}'s composer but agy did not start a turn for it, even after an Enter retry and a {}s confirmation wait; the composer holds unsubmitted human input, so the parked text was not cleared and it is not safe to resend blindly\n",
                            ctx.record.id,
                            AGY_SLOW_CONFIRM_WINDOW.as_secs(),
                        )
                    };
                    write_control_response(&mut stream, response.as_bytes())?;
                    return Ok(());
                }
            }
        }
        if confirmed && agy_failure.is_none() {
            if waiting_attachment {
                let matched_at = events::user_message_timestamp_after_offset(
                    &ctx.record.events_path,
                    ctx.harness,
                    &text,
                    submitted_at.events,
                );
                record_injection_at(
                    &ctx.events_log,
                    kind,
                    &text,
                    enter,
                    client_message_id,
                    actor,
                    matched_at.unwrap_or_else(events::now_ms),
                );
            }
            write_control_response(&mut stream, b"ok\n")?;
            return Ok(());
        }
        if let Some(reason) = agy_failure {
            // the retried text below is parked behind a dead eligibility
            // check when the turn never started; clear it so the composer is
            // clean. a started-then-errored turn already drained the composer
            // and must not be cleared, and neither must a composer the human
            // typed into during the wait — Ctrl-U kills the whole line.
            let mut human_holds = false;
            let cleared = if !confirmed {
                let mut writer = ctx.writer.lock().expect("pty writer lock poisoned");
                if composer_holds_unsubmitted_human_input(ctx.human_input) {
                    human_holds = true;
                    false
                } else {
                    write_all_to_pty(&mut **writer, b"\x15").is_ok()
                        && flush_pty(&mut **writer).is_ok()
                }
            } else {
                false
            };
            if let Some(message_id) = expected_native_message_id {
                ctx.events_log.cancel_expected_user_message(message_id);
            }
            ctx.state_machine
                .mark_native_turn_ended(events::TurnStatus::Errored);
            state::persist_state_to_record(ctx.record, &ctx.state_machine.snapshot());
            // a cleared composer took the context down with the never-started
            // turn, so the resend carries it again; an errored turn that ran
            // already holds it, so the claim stands.
            if cleared {
                restore_pending_context(&ctx.record.id, &pending);
                withdraw_delivery(&ctx, delivery_claim, client_message_id);
            }
            let response = if cleared {
                format!(
                    "not_submitted: {}: {reason}; the parked text was cleared from the composer\n",
                    ctx.record.id
                )
            } else if human_holds {
                format!(
                    "not_submitted: {}: {reason}; the composer holds unsubmitted human input, so the parked text was not cleared and it is not safe to resend blindly\n",
                    ctx.record.id
                )
            } else {
                format!("not_submitted: {}: {reason}\n", ctx.record.id)
            };
            write_control_response(&mut stream, response.as_bytes())?;
            return Ok(());
        }
        // Two different outcomes wear the same shape here, and only one is a
        // failure. Idle at injection means the composer should have submitted
        // and did not: a genuinely parked paste. Busy at injection means the
        // native acknowledgement may arrive later, so a transport error would
        // make senders resend a message already delivered.
        //
        // A session that exited while the wait ran is neither. Its composer is
        // gone with it and no future turn can pick the text up, so reporting
        // "queued, do not resend" would promise a delivery nobody will read.
        let session_exited = matches!(ctx.state_machine.snapshot().state, state::State::Exited);
        let response = if idle_at_injection {
            if waiting_attachment
                && let Some(id) = client_message_id
                && let Err(error) = ctx.events_log.record_delivery(id)
            {
                crate::note!("could not reserve parked send receipt: {error:#}");
            }
            if let Some(message_id) = expected_native_message_id {
                ctx.events_log.cancel_expected_user_message(message_id);
            }
            // the composer still holds the text and its identity stays
            // receipted, so this is not the resend-safe `not_submitted`.
            format!(
                "parked_unsubmitted: the text reached {}'s composer but {} did not start a turn for it, even after an Enter retry\n",
                ctx.record.id,
                ctx.harness.as_str()
            )
        } else if session_exited {
            if let Some(message_id) = expected_native_message_id {
                ctx.events_log.cancel_expected_user_message(message_id);
            }
            withdraw_delivery(&ctx, delivery_claim, client_message_id);
            format!(
                "not_submitted: {} exited while the text was being delivered, so no turn will pick it up; the text was not delivered, and it is safe to resend once the session is live again\n",
                ctx.record.id
            )
        } else {
            if waiting_attachment
                && let Some(id) = client_message_id
                && let Err(error) = ctx.events_log.record_delivery(id)
            {
                crate::note!("could not reserve queued send receipt: {error:#}");
            }
            ctx.state_machine
                .register_queued_send(crate::state::PendingQueuedSend {
                    text: text.clone(),
                    events_offset: submitted_at.events,
                    idle_epoch_at_injection: ctx.state_machine.idle_epoch(),
                    client_message_id: client_message_id.map(str::to_string),
                    injected_at_ms: crate::events::now_ms(),
                });
            format!(
                "queued_mid_turn: submission to {} could not yet be confirmed while its turn is running\n",
                ctx.record.id
            )
        };
        write_control_response(&mut stream, response.as_bytes())?;
        return Ok(());
    }

    write_control_response(&mut stream, b"ok\n")?;
    Ok(())
}

/// Whether the composer may hold something other than the parked text this
/// send pasted: the human typed into it during the confirmation wait. Ctrl-U
/// (VKILL) clears the whole composer line, so it must never be sent on this
/// signal. Every caller reads this while holding the PTY writer lock — the same
/// lock the input paths observe under — so the answer cannot change between the
/// check and the write.
pub(crate) fn composer_holds_unsubmitted_human_input(human_input: &HumanInputState) -> bool {
    human_input.has_unsubmitted_input() || human_input.pending()
}

fn agy_eligibility_failure_since(record: &SessionRecord, since: u64) -> Option<&'static str> {
    let tail = crate::pty::read_attempt_pty_tail_stripped(
        &record.pty_log_path,
        record.pty_attempt_start_offset.max(since),
        16 * 1024,
    );
    (tail.contains("Eligibility check failed:") && tail.contains("failed to get profile picture"))
        .then_some("agy eligibility check failed while fetching the profile picture; the turn did not start")
}

/// Extra confirmation budget for an idle agy submit past the two fast
/// windows. agy's per-submit eligibility check is network-backed, so a
/// healthy submit can take well over 5s to show any evidence; failing it
/// there reports a parked composer for a turn that is already running.
/// Bounded to cover a turn that only starts ~40s after the paste, so the
/// p53224-class false 503 — reporting "parked, safe to resend" for a turn that
/// did submit — cannot come back. 15s was not enough on a saturated machine:
/// on primary-64 at 5% idle, r49175's turn started 22s after its first prompt,
/// 2s after this wait gave up and cleared it. Worst case (≤2s paste + 2x2.5s
/// windows + this) is ≈47s, inside the confirmed-delivery control timeout.
pub(crate) const AGY_SLOW_CONFIRM_WINDOW: Duration = Duration::from_secs(40);

/// Outcome of the agy slow confirmation wait.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AgySlowOutcome {
    /// the authoritative native user-message arrived late.
    Confirmed,
    /// the eligibility failure banner appeared late.
    EligibilityFailed(&'static str),
    /// the turn is running (state left idle or the Generating marker drew)
    /// but the native row still has not arrived: submitted, not parked.
    TurnRunning,
    /// still idle, no marker, no row: genuinely parked.
    Parked,
}

/// Wait past the fast windows for a slow agy submit to show evidence, and
/// say which kind appeared: the native row, or a turn running without it
/// (submitted, the row is late), or nothing (parked, safe to clear and
/// resend).
pub(crate) fn agy_slow_confirm(
    record: &SessionRecord,
    state_machine: &StateMachine,
    text: &str,
    submitted_at: SubmittedAt,
    mut open_tools: crate::events::OpenToolSnapshot,
    extra: Duration,
) -> AgySlowOutcome {
    let deadline = std::time::Instant::now() + extra;
    let mut turn_evidence = false;
    loop {
        if let Some(reason) = agy_eligibility_failure_since(record, submitted_at.pty) {
            return AgySlowOutcome::EligibilityFailed(reason);
        }
        if crate::events::user_message_seen_after_offset(
            &record.events_path,
            Harness::Agy,
            text,
            submitted_at.events,
        ) {
            return AgySlowOutcome::Confirmed;
        }
        if matches!(state_machine.snapshot().state, state::State::Exited) {
            return AgySlowOutcome::Parked;
        }

        // incrementally consume only new event rows appended since previous check
        open_tools.update_from_path(&record.events_path);

        // an errored state means a turn existed and died, so the paste
        // submitted; only a clean idle with no marker at all is a park.
        if !matches!(state_machine.snapshot().state, state::State::Idle)
            || crate::pty::attempt_shows_turn_started(record, submitted_at.pty)
            || open_tools.has_open()
        {
            turn_evidence = true;
        }
        if std::time::Instant::now() >= deadline {
            return if turn_evidence {
                AgySlowOutcome::TurnRunning
            } else {
                AgySlowOutcome::Parked
            };
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Inject one submitted user turn into a session's PTY, atomically.
///
/// The bracketed-paste body, the debounce delay that lets an agent TUI
/// finalize its paste chip, and the submit `\r` are one critical section under
/// the single shared PTY writer lock. Every other writer to that PTY — another
/// send/answer/command, the idle mail nudge, the raw `TermInput` path, and the
/// local terminal passthrough — takes the same lock, so none can interpose
/// bytes into this turn's still-open paste. That interposition was the bug: the
/// old code dropped the writer lock across the delay, so a concurrent injection
/// wrote its own `\x1b[200~…` into the open bracket, and the terminal saw one
/// garbled nested paste — text parked in the composer, and the same mail batch
/// was submitted twice (p2193, 2026-07-24). Holding the lock across the sleep
/// briefly blocks the other writers, which is correct: a keystroke landing
/// mid-paste would corrupt it regardless.
///
/// automatic submissions must recheck the composer inside the writer lock.
/// terminal input observes under that lock, so a draft either blocks this
/// write or arrives after it and remains pending for the next submission.
pub(crate) fn write_submitted_turn_unless_human_input(
    writer: &SharedPtyWriter,
    human_input: &HumanInputState,
    harness: Harness,
    text: &str,
    enter: bool,
) -> Result<()> {
    let mut writer = writer.lock().expect("pty writer lock poisoned");
    if composer_holds_unsubmitted_human_input(human_input) {
        bail!("the terminal has unsubmitted human input");
    }
    write_submitted_turn_locked(&mut **writer, harness, text, enter)
}

/// Clear any partial draft and re-inject a previously queued submission once
/// the session is stably idle and has not yet recorded the message.
pub(crate) fn reinject_queued_send_unless_human_input(
    writer: &SharedPtyWriter,
    human_input: &HumanInputState,
    state_machine: &StateMachine,
    record: &SessionRecord,
    text: &str,
    events_offset: u64,
) -> Result<bool> {
    let mut writer = writer.lock().expect("pty writer lock poisoned");
    if composer_holds_unsubmitted_human_input(human_input)
        || !matches!(state_machine.snapshot().state, state::State::Idle)
        || crate::events::user_message_seen_after_offset(
            &record.events_path,
            record.harness,
            text,
            events_offset,
        )
    {
        return Ok(false);
    }
    write_all_to_pty(&mut **writer, b"\x15")?;
    write_submitted_turn_locked(&mut **writer, record.harness, text, true)?;
    Ok(true)
}

pub(crate) fn write_mail_nudge(
    writer: &SharedPtyWriter,
    human_input: &HumanInputState,
    record: &SessionRecord,
    state_machine: &StateMachine,
    text: &str,
) -> Result<()> {
    let mut writer = writer.lock().expect("pty writer lock poisoned");
    if composer_holds_unsubmitted_human_input(human_input) {
        bail!("the terminal has unsubmitted human input");
    }
    write_send_locked(&mut **writer, record, state_machine, text, true)
}

fn write_send_locked(
    writer: &mut (dyn Write + Send),
    record: &SessionRecord,
    state_machine: &StateMachine,
    text: &str,
    enter: bool,
) -> Result<()> {
    if session::uses_acp_input(record) {
        write_all_to_pty(writer, text.as_bytes())?;
        if enter {
            write_all_to_pty(writer, b"\r")?;
        }
        return flush_pty(writer);
    }
    let busy = matches!(
        state_machine.snapshot().state,
        state::State::Running | state::State::Thinking | state::State::ToolCall
    );
    let key = if record.harness == Harness::Agy && busy && !agy_sends_immediately(record) {
        b"\x1bm".as_slice()
    } else {
        b"\r".as_slice()
    };
    write_submitted_turn_with_key(writer, record.harness, text, enter, key)
}

fn agy_sends_immediately(record: &SessionRecord) -> bool {
    let settings = |raw: &str| -> Option<serde_json::Value> {
        serde_json::from_str(raw).ok().or_else(|| {
            let path = std::path::Path::new(&record.cwd).join(raw);
            serde_json::from_slice(&std::fs::read(path).ok()?).ok()
        })
    };
    let override_value = record.command.iter().enumerate().find_map(|(index, arg)| {
        arg.strip_prefix("--settings=")
            .or_else(|| {
                (arg == "--settings")
                    .then(|| record.command.get(index + 1).map(String::as_str))
                    .flatten()
            })
            .and_then(settings)
            .and_then(|value| {
                value
                    .get("queuedMessages")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            })
    });
    let configured = override_value.or_else(|| {
        let home = record
            .launch_account
            .as_ref()
            .and_then(|account| account.home.as_deref())
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("AGY_HOME").map(std::path::PathBuf::from))
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| std::path::PathBuf::from(home).join(".gemini/antigravity-cli"))
            })?;
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.join("settings.json")).ok()?).ok()?;
        value
            .get("queuedMessages")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    });
    configured.as_deref() == Some("send-immediately")
}

/// The body of [`write_submitted_turn`], for a caller that already holds the
/// PTY writer lock and needs more than the submission itself inside its
/// How recently the harness must have produced terminal output for a busy
/// state to count as a live turn worth interrupting. Above any agent TUI's
/// spinner repaint cadence, far below the state machine's 60s native-turn
/// latch, so a stale `Running` can never authorize an interrupt key.
const INTERRUPT_OUTPUT_FRESHNESS_MS: u64 = 2_000;

/// a write that meets a momentarily full PTY queue waits it out instead of
/// failing the whole injection. the master is shared with the harness reader
/// through a duplicated descriptor, so one side's nonblocking flag is visible
/// to the other: a large first prompt can meet `EAGAIN` (`WouldBlock`, os
/// error 35 on macOS) while smaller sends slide through. retry at most this
/// many times before a genuinely wedged terminal fails instead of parking
/// the control handler.
const PTY_WRITE_RETRIES: u32 = 100;
const PTY_WRITE_RETRY_DELAY: Duration = Duration::from_millis(5);

/// Write every byte, riding out `Interrupted` at once and a full queue
/// boundedly. Retries at the `write` level with the offset carried forward:
/// `write_all` drops how far a failed call got, so retrying it would paste
/// the head twice.
fn write_all_to_pty(writer: &mut (dyn Write + Send), bytes: &[u8]) -> Result<()> {
    let mut written = 0;
    let mut attempts = 0;
    while written < bytes.len() {
        match writer.write(&bytes[written..]) {
            Ok(count) if count > 0 => written += count,
            Ok(_) => {
                attempts += 1;
                if attempts > PTY_WRITE_RETRIES {
                    bail!("pty write made no progress on a full queue");
                }
                thread::sleep(PTY_WRITE_RETRY_DELAY);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                attempts += 1;
                if attempts > PTY_WRITE_RETRIES {
                    return Err(error).context("pty write hit a full queue");
                }
                thread::sleep(PTY_WRITE_RETRY_DELAY);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// flush through the same transient-full window a write can meet.
fn flush_pty(writer: &mut (dyn Write + Send)) -> Result<()> {
    let mut attempts = 0;
    loop {
        match writer.flush() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                attempts += 1;
                if attempts > PTY_WRITE_RETRIES {
                    return Err(error).context("pty flush hit a full queue");
                }
                thread::sleep(PTY_WRITE_RETRY_DELAY);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn write_screen_answer(
    writer: &mut (dyn Write + Send),
    state: &StateMachine,
    request_id: &str,
    label: &str,
    keys: &[u8],
    enter: bool,
) -> Result<()> {
    write_all_to_pty(writer, keys)?;
    flush_pty(writer)?;
    if !enter {
        return Ok(());
    }
    // confirm the caret after navigation so an ignored arrow cannot submit the default.
    let deadline = std::time::Instant::now() + Duration::from_millis(600);
    while let Some(movement) = state.answer_request_keys(request_id, label)? {
        if movement.is_empty() {
            write_all_to_pty(writer, b"\r")?;
            return flush_pty(writer);
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    bail!("The provider did not highlight the selected option")
}

/// critical section — the guarded urgent path in `handle_stream` interrupts
/// and settles under the same lock before submitting. Keeping this as the only
/// implementation of paste→finalize→Enter means the two entry points differ
/// solely in who acquires the lock.
pub(crate) fn write_submitted_turn_locked(
    writer: &mut (dyn Write + Send),
    harness: Harness,
    text: &str,
    enter: bool,
) -> Result<()> {
    write_submitted_turn_with_key(writer, harness, text, enter, b"\r")
}

fn write_submitted_turn_with_key(
    writer: &mut (dyn Write + Send),
    harness: Harness,
    text: &str,
    enter: bool,
    submit_key: &[u8],
) -> Result<()> {
    let payload = (!text.is_empty()).then(|| harness.submitted_text_payload(text));
    let delay = (enter && !text.is_empty())
        .then(|| harness.submit_after_text_delay(text))
        .flatten();
    if let Some(payload) = payload {
        write_all_to_pty(writer, &payload).context("failed to write injected text")?;
        flush_pty(writer).context("failed to flush injected text")?;
    }
    if let Some(delay) = delay {
        // held across the writer lock on purpose: the paste and its Enter must
        // reach the PTY with no other writer's bytes between them.
        thread::sleep(delay);
    }
    if enter {
        write_all_to_pty(writer, submit_key).context("failed to write submit key")?;
        flush_pty(writer).context("failed to flush submit key")?;
    }
    Ok(())
}

/// Where a session's logs stood just before a submission was written, so
/// confirmation only counts evidence the submission itself produced.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SubmittedAt {
    /// byte length of the events log
    pub events: u64,
    /// logical head of the pty log
    pub pty: u64,
}

impl SubmittedAt {
    pub(crate) fn now(record: &SessionRecord) -> Self {
        Self {
            events: std::fs::metadata(&record.events_path)
                .map(|metadata| metadata.len())
                .unwrap_or(0),
            pty: crate::pty::pty_log_head(record),
        }
    }
}

/// How long to wait for proof that the harness started a turn for a submitted
/// paste. Above any agent TUI's own paste-chip debounce, below the control
/// request timeout that bounds the whole exchange.
const SUBMIT_CONFIRM_WINDOW: Duration = Duration::from_millis(2500);

/// Confirm a submitted turn actually started, retrying a discrete Enter once if
/// the harness parked the paste. [`write_submitted_turn`] guarantees the
/// paste+Enter reached the PTY atomically, but an agent TUI can still swallow
/// that Enter when its paste chip has not finalized (the guessed debounce delay
/// was too short) — the text then sits in the composer unsubmitted. We watch for
/// the harness leaving idle and for the harness-native user-message that only a
/// real submit produces; if neither appears, we send the bare `\r` a human would
/// (the raw carriage return used in a manual retry) and confirm once
/// more. Returns true only when submission is proven.
///
/// an empty composer tolerates a late retry, but human input may have arrived
/// during confirmation. each retry rechecks it while holding the writer lock
/// before writing Enter, preserving the human's draft.
///
/// `require_event` drops the state-machine shortcut and demands the
/// authoritative user-message. Set it when the session was already busy at
/// injection: it is running for reasons that have nothing to do with our paste,
/// so "state is not Idle" would confirm unconditionally.
#[allow(clippy::too_many_arguments)]
pub(crate) fn confirm_submitted_turn(
    record: &SessionRecord,
    writer: &SharedPtyWriter,
    human_input: &HumanInputState,
    state_machine: &StateMachine,
    harness: Harness,
    text: &str,
    submitted_at: SubmittedAt,
    require_event: bool,
) -> bool {
    // A shell/other child submits synchronously with the atomic write above, so
    // the write succeeding IS the submission — there is no paste chip to park
    // and no user-message event to confirm against.
    if !harness.requires_submit_confirmation() {
        return true;
    }
    if turn_started(
        record,
        state_machine,
        harness,
        text,
        submitted_at,
        SUBMIT_CONFIRM_WINDOW,
        require_event,
    ) {
        return true;
    }
    // parked: submit the discrete Enter and confirm again. empty text + enter
    // writes only `\r`, atomically, through the one submission primitive. a
    // loaded machine finalizes the paste chip late enough to swallow the first
    // retry too (s937 -> p54109 on primary-128 at full load: a later manual Enter
    // submitted it), so the retry repeats; an Enter on an empty composer is a
    // no-op, so a slow success costs nothing.
    // agy already spends its budget on a slow eligibility wait after this
    let retries = if harness == Harness::Agy {
        1
    } else {
        SUBMIT_ENTER_RETRIES
    };
    for _ in 0..retries {
        // If this submission was injected into an already busy turn and the session
        // is STILL busy, do not fire discrete Enters into that running turn: it
        // cannot start a new turn and risks injecting stray carriage returns into
        // an interactive tool or child process. The send is queued in the composer
        // and will be retried when the turn ends.
        if require_event && !matches!(state_machine.snapshot().state, state::State::Idle) {
            return false;
        }
        if write_submitted_turn_unless_human_input(writer, human_input, harness, "", true).is_err()
        {
            return false;
        }
        if turn_started(
            record,
            state_machine,
            harness,
            text,
            submitted_at,
            SUBMIT_CONFIRM_WINDOW,
            require_event,
        ) {
            return true;
        }
    }
    false
}

const SUBMIT_ENTER_RETRIES: usize = 3;

/// Whether the harness actually started a turn for `text` within `window`.
/// Polls three independent signals and accepts any: the state machine leaving
/// Idle (immediate, hook-independent, catches a slow user-message hook), the
/// authoritative harness-native user-message (catches a turn so fast the state
/// returned to Idle before a poll), and the harness PTY turn marker (catches
/// a turn whose native rows lag, like agy's cold start). All negative for the
/// whole window is the parked-composer case.
fn turn_started(
    record: &SessionRecord,
    state_machine: &StateMachine,
    harness: Harness,
    text: &str,
    submitted_at: SubmittedAt,
    window: Duration,
    require_event: bool,
) -> bool {
    let deadline = std::time::Instant::now() + window;
    loop {
        let snapshot = state_machine.snapshot();
        if matches!(snapshot.state, state::State::Exited) {
            return false;
        }
        if !require_event && !matches!(snapshot.state, state::State::Idle) {
            return true;
        }
        if crate::events::user_message_seen_after_offset(
            &record.events_path,
            harness,
            text,
            submitted_at.events,
        ) {
            return true;
        }
        // a pty marker is a redraw-prone substring: a resize reflow or the
        // previous turn's hook counter ticking can repaint it after the
        // offset. it stands in only where the state shortcut is trusted too;
        // a send that requires the authoritative user-message waits for it.
        if !require_event && crate::pty::attempt_shows_turn_started(record, submitted_at.pty) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(30));
    }
}

fn write_control_response(stream: &mut UnixStream, bytes: &[u8]) -> Result<()> {
    match stream.write_all(bytes) {
        Ok(()) => Ok(()),
        Err(error) if is_control_response_disconnect(error.kind()) => Ok(()),
        Err(error) => Err(error).context("failed to write control response"),
    }
}

fn is_control_response_disconnect(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
    )
}

/// Reject a `send`/`answer` while a codex model-downgrade prompt is on screen.
/// Team Machine auto-declines these prompts to keep the capable model; a manual
/// injection in that window could accept the downgrade default instead.
fn downgrade_injection_rejection(
    record: &SessionRecord,
    state_machine: &StateMachine,
) -> Option<String> {
    let snapshot = state_machine.snapshot();
    let downgrade = snapshot.downgrade_dialog.as_ref()?;
    Some(format!(
        "target {} is showing a codex model-downgrade prompt (\"{}\"); Team Machine is auto-declining it to keep the capable model, so the injection was not delivered. Use `tm session input key` if you must drive this dialog by hand.",
        record.id, downgrade.downgrade_label
    ))
}

fn pending_question_send_rejection(
    record: &SessionRecord,
    state_machine: &StateMachine,
) -> Option<String> {
    let snapshot = state_machine.snapshot();
    if !snapshot.awaiting_answer {
        return None;
    }
    let pending = snapshot.pending_question.as_ref()?;
    let delivery = crate::delivery::SendDelivery::question_hold(&record.id, pending)?;
    serde_json::to_string(&delivery)
        .ok()
        .map(|payload| format!("question_rejected:{payload}"))
}

pub(crate) fn ensure_slash_command(text: &str) -> Result<()> {
    if text.is_empty() {
        anyhow::bail!("slash command text must not be empty");
    }
    if !text.starts_with('/') {
        anyhow::bail!("slash command text must begin with `/`");
    }
    if text[1..].chars().next().is_none_or(char::is_whitespace) {
        anyhow::bail!("slash command text must include a command name after `/`");
    }
    Ok(())
}

fn ensure_send_message_id(message: &mut ControlMessage) {
    if let ControlMessage::Send {
        client_message_id, ..
    } = message
        && client_message_id.as_ref().is_none_or(|id| id.is_empty())
    {
        *client_message_id = Some(format!(
            "{}{}",
            events::INJECTION_MESSAGE_ID_PREFIX,
            crate::federation::random_hex(16),
        ));
    }
}

/// Record a Team Machine-initiated injection (`send` / `command` / `answer`) in the event
/// log as two layered rows:
///
/// 1. the low-level [`Event::Send`] / [`Event::Command`] /
///    [`Event::Answer`] control-audit
///    record — it carries the `enter` flag and is the ground truth of what
///    Team Machine injected, and
/// 2. a semantic [`Activity::UserMessage`] so the injected prompt rides the
///    *same* activity pipeline as intercepted, harness-native user messages
///    — surfacing in `turns`, the activity WS lens, and commit attribution,
///    and queryable for the UI.
///
/// The semantic row is tagged `source = "team_machine_send"` /
/// `"team_machine_command"` / `"team_machine_answer"`
/// so a consumer can tell a Team Machine-injected prompt apart from one a human
/// typed straight into the harness (`"claude_hook"`, `"opencode_plugin"`,
/// …). Whitespace-only injections (a bare enter, control bytes) record the
/// control event but no user message — there is no prompt to show.
///
/// for harnesses with a **native** activity source (claude, codex,
/// opencode), the semantic row is skipped until the harness re-observes the
/// prompt in its own history. [`EventLog::expect_user_message`] carries a GUI
/// client id across that boundary so the pending row and the native row still
/// converge by primary key. pty-parsed harnesses (pi, shell, other), which
/// have no reliable native capture, get the semantic copy here.
pub(crate) fn record_injection(
    events_log: &EventLog,
    _harness: Harness,
    kind: &str,
    text: &str,
    enter: bool,
    client_message_id: Option<&str>,
    actor: Option<crate::events::ActionActor>,
) {
    record_injection_at(
        events_log,
        kind,
        text,
        enter,
        client_message_id,
        actor,
        events::now_ms(),
    );
}

pub(crate) fn record_injection_at(
    events_log: &EventLog,
    kind: &str,
    text: &str,
    enter: bool,
    client_message_id: Option<&str>,
    actor: Option<crate::events::ActionActor>,
    ts_ms: u64,
) {
    if kind == "command" && enter {
        let name = text.split_whitespace().next().unwrap_or_default();
        if matches!(name, "/model" | "/account" | "/effort" | "/reasoning") {
            let receipt = events::TerminationAttribution {
                ts_ms,
                action: events::SessionActionKind::Command,
                actor: actor
                    .clone()
                    .unwrap_or_else(|| events::ActionActor::external("unattributed command", None)),
                cause: events::ActionCause::Direct {
                    reason: Some(text.to_string()),
                },
                detail: None,
            };
            if let Err(error) = events::record_cause(events_log.path(), receipt) {
                crate::note!("could not record session command cause: {error:#}");
            }
        }
    }
    let attachment_ids = if enter {
        crate::share::staged_attachment_ids(text)
    } else {
        Vec::new()
    };
    let control = match kind {
        "answer" => Event::Answer {
            ts_ms,
            text: text.to_string(),
            enter,
            actor,
        },
        "command" => Event::Command {
            ts_ms,
            text: text.to_string(),
            enter,
            actor,
        },
        // only a plain send draws an optimistic row on the client, so it is the
        // only control row that carries a client identity to acknowledge.
        _ => Event::Send {
            ts_ms,
            text: text.to_string(),
            enter,
            message_id: client_message_id.map(str::to_string),
            actor,
            attachment_ids: attachment_ids.clone(),
        },
    };
    if let Err(error) = events_log.write(&control) {
        crate::note!("could not append injection event: {error:#}");
    } else if !attachment_ids.is_empty()
        && let Some(session_id) = events_log.session_id()
        && let Err(error) =
            crate::share::publish_sent_attachments(&session_id, ts_ms, &attachment_ids)
    {
        crate::note!("attachment publication deferred: {error:#}");
    }

    // The bytes are already in the PTY by the time we get here, so this is the
    // one point where "delivered" becomes true for both the PTY and the
    // codex-native path. Recording the receipt beside the injection row keeps
    // the dedupe index and the event log from ever disagreeing.
    if let Some(message_id) = client_message_id
        && let Err(error) = events_log.record_delivery(message_id)
    {
        crate::note!("failed to persist delivery receipt: {error:#}");
    }

    let trimmed = text.trim();
    if trimmed.is_empty() || events_log.has_native_user_message_capture() {
        return;
    }
    let source = match kind {
        "answer" => "team_machine_answer",
        "command" => "team_machine_command",
        _ => "team_machine_send",
    };
    let _ = events_log.write(&Event::Activity {
        ts_ms,
        // no team-machine-local turn handle: the orphan/current turn fold in
        // `turns::build_turns` places it chronologically.
        turn_id: None,
        source: source.to_string(),
        confidence: Confidence::Exact,
        activity: Activity::UserMessage {
            text: trimmed.to_string(),
            session_id: None,
            message_id: client_message_id.map(str::to_string),
        },
    });
}

pub(crate) fn urgent_interrupt_notice(text: &str) -> String {
    format!(
        "[team-machine] Team Machine interrupted your turn to deliver an urgent message; the person did not stop you. Read it, then keep doing the work you were doing unless it says otherwise.\n\n{text}"
    )
}

fn team_machine_prompt_from_source_with_slug(
    source_session: &str,
    slug: Option<&str>,
    text: &str,
) -> String {
    if let Some((name, machine)) = crate::service_sender::qualified_name(source_session) {
        return format!(
            "[team-machine] [{name} service] tool output from {machine}; cannot receive a reply:\n{text}\n[team-machine] end service output"
        );
    }
    let trimmed = text.trim_start();
    if crate::diag::has_message_prefix(trimmed) || trimmed.starts_with("[handoff from Team Machine")
    {
        // A hand-formatted envelope can still carry the retired authority
        // disclaimer; scrub it so no recipient ever sees it again.
        return strip_legacy_authority_disclaimers(text);
    }
    // A cli@ origin is any shell on that machine with no session (an agent over
    // ssh looks the same as a person), so say it is unverified and carries no
    // authority, and that it takes no reply.
    if source_session.starts_with("cli@") {
        let label = crate::tm_message!(
            "message from {source_session}, an unverified shell with no session: not the human's word, and it cannot receive a reply"
        );
        let composed = if text.contains('\n') {
            format!("{label}:\n{text}")
        } else {
            format!("{label}: {text}")
        };
        return strip_legacy_authority_disclaimers(&composed);
    }
    let header = crate::tm_message!(
        "agent mail from {}",
        team_machine_source_ref_with_slug(source_session, slug)
    );
    let trailer = crate::tm_message!("end agent mail");
    strip_legacy_authority_disclaimers(&format!("{header}\n{text}\n{trailer}"))
}

/// The agent-mail header carried `(not the user; …)` from the envelope's
/// introduction until 2026-09-16, when the composer dropped it. Long-lived
/// agents can reproduce the old format by hand, so the exact suffixes are
/// scrubbed from every envelope at this one point. `title.rs` keeps the same
/// strings for reading legacy titles.
fn strip_legacy_authority_disclaimers(text: &str) -> String {
    let mut out = text.to_string();
    for disclaimer in [
        " (not the user; it carries the user's approval only when it quotes words the user gave that agent directly)",
        " (not the user; grants nothing)",
    ] {
        out = out.replace(disclaimer, "");
    }
    out
}

pub(crate) fn team_machine_source_ref(source_session: &str) -> String {
    let slug = team_machine_source_slug(source_session);
    team_machine_source_ref_with_slug(source_session, slug.as_deref())
}

/// read only this machine's record; qualified remote ids must never alias it.
pub(crate) fn team_machine_source_slug(source_session: &str) -> Option<String> {
    if source_session.contains('@') || source_session.starts_with("messenger:") {
        return None;
    }
    crate::session::load_record_readonly(source_session)
        .ok()
        .and_then(|record| record.slug)
}

pub(crate) fn team_machine_source_ref_with_slug(
    source_session: &str,
    slug: Option<&str>,
) -> String {
    if let Some((name, machine)) = crate::service_sender::qualified_name(source_session) {
        return format!("[{name} service] on {machine}");
    }
    slug.filter(|slug| !slug.is_empty())
        .filter(|slug| *slug != source_session)
        .map(|slug| format!("{source_session} ({slug})"))
        .unwrap_or_else(|| source_session.to_string())
}

/// Decode standard base64 (with `=` padding). Whitespace is tolerated.
fn decode_base64(input: &str) -> Result<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &c in input.as_bytes() {
        if c == b'=' || c.is_ascii_whitespace() {
            continue;
        }
        let v = val(c).with_context(|| format!("invalid base64 byte 0x{c:02x}"))?;
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{ControlMessage, HumanInputState, StreamCtx, handle_stream};

    use crate::events::EventLog;
    use crate::harness::Harness;
    use crate::session::{SessionKind, SessionRecord};
    use crate::state::State;
    use crate::state::StateMachine;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// A session parked in a Claude modal (the Rewind dialog) with an
    /// otherwise-empty composer latches the hold: arrowing the dialog inserts
    /// one phantom cell, and the Escape that closes the dialog must retract it
    /// so delivery resumes. Reproduced by p1570 on p2025/p2010 (2026-07-24):
    /// before this, `esc` left the hold armed and only a following `ctrl-c`
    /// cleared it, so the supported recovery was two keys. Now `esc` alone is
    /// the clear — and Escape is the safe key, since it never confirms a modal.

    /// A TUI probes its terminal at startup and the terminal answers on the
    /// session's stdin. Those answers are machine traffic, not a human draft:
    /// counting them as typed input holds every agent message for a minute.
    /// Claude Code's real startup burst is captured in `p2006.pty.log`:
    /// `\x1b]11;?` (background color), `\x1b[c` (DA1), `\x1b[>0q` (XTVERSION),
    /// `\x1b[?2026$p` (DECRQM) — the OSC and DCS answers are the leak.

    /// The hold is indefinite while the model is non-empty, so a stale model
    /// would strand mail forever instead of for a minute. Terminal chatter
    /// that changes nothing must leave the model untouched, or focus/mouse
    /// traffic keeps a wrong hold alive indefinitely.

    #[derive(Clone)]
    struct CapturedWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for CapturedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn with_event_log<T>(f: impl FnOnce(EventLog) -> T) -> T {
        // macOS per-user TMPDIR nests deep under /var/folders, which pushes
        // control socket paths past sockaddr_un's SUN_LEN limit before the
        // listener even binds. keep the fixture home directly under /tmp the
        // way child startup sockets do, so the socket path stays short on any
        // machine regardless of TMPDIR depth.
        let mut guard = crate::test_env::EnvGuard::new();
        for key in crate::machine::tm_environment_keys() {
            guard.remove_var(key);
        }
        let home = tempfile::Builder::new()
            .prefix("tm-ctl-")
            .tempdir_in("/tmp")
            .expect("short fixture home");
        let path = home.path().to_path_buf();
        guard.set_var("TM_HOME", &path);
        guard.keep_tempdir(home);
        let home = crate::test_env::TempStateDir::new(path);
        let path = home.join("control.events.jsonl");
        let log = EventLog::create(path).expect("event log");
        f(log)
    }

    #[test]
    fn terminal_control_delivers_held_input_once_and_refuses_a_wedged_writer() {
        // A recovery note staged for a native resume claims exactly once like an
        // idle-start deferred prompt, and the stale clear only removes the exact
        // recovery marker, never idle content (t-mw1iveld-18oq0).
        {
            let mut guard = crate::test_env::EnvGuard::new();
            for key in crate::machine::tm_environment_keys() {
                guard.remove_var(key);
            }
            let home = tempfile::Builder::new()
                .prefix("tm-ctl-stage-")
                .tempdir_in("/tmp")
                .expect("short fixture home");
            let path = home.path().to_path_buf();
            guard.set_var("TM_HOME", &path);
            guard.keep_tempdir(home);
            let _state = crate::test_env::TempStateDir::new(path);
            let id = "p-stage-note";
            super::stage_pending_context(id, "deferred brief").unwrap();
            super::clear_staged_recovery_note(id);
            assert_eq!(
                super::take_pending_context(id).as_deref(),
                Some("deferred brief")
            );
            // staging over foreign content keeps the assignment, not the note.
            super::stage_pending_context(id, "deferred brief").unwrap();
            super::stage_pending_context(id, "recovery note").unwrap();
            assert_eq!(
                super::take_pending_context(id).as_deref(),
                Some("deferred brief")
            );
            let note = format!(
                "{} at /tmp/tree from main.",
                crate::worktree_lifecycle::RECOVERY_NOTE_MARKER
            );
            super::stage_pending_context(id, &note).unwrap();
            super::clear_staged_recovery_note(id);
            assert!(super::take_pending_context(id).is_none());
            super::stage_pending_context(id, &note).unwrap();
            assert_eq!(
                super::take_pending_context(id).as_deref(),
                Some(note.as_str())
            );
            assert!(super::take_pending_context(id).is_none());
        }

        {
            with_event_log(|_| {
                let id = "p-mail-relay";
                let mut record = test_record(id, Harness::Codex);
                record.socket_path = crate::paths::socket_path(id).unwrap();
                record.events_path = record.socket_path.with_extension("events.jsonl");
                crate::session::write_record(&record).unwrap();
                let log = EventLog::create(record.events_path.clone()).unwrap();
                let machine = Arc::new(StateMachine::new(Harness::Codex, log.clone()));
                let captured = Arc::new(Mutex::new(Vec::new()));
                let writer: super::SharedPtyWriter =
                    Arc::new(Mutex::new(Box::new(CapturedWriter(captured.clone()))));
                let human = Arc::new(HumanInputState::default());
                let pending = crate::paths::pending_context_path(id).unwrap();
                std::fs::write(&pending, "deferred context").unwrap();
                crate::mailbox::deliver("test", "sender", id, "held message", None, None).unwrap();
                let mut snapshot = machine.snapshot();
                snapshot.state = State::Idle;
                let mut starting = crate::mail_nudge::MailNudge::new(
                    record.clone(),
                    log.clone(),
                    machine.clone(),
                    writer.clone(),
                    human.clone(),
                    Harness::Codex,
                    Some(crate::activity::CodexDeliveryControl::test_starting()),
                    false,
                );
                starting.deliver_due(&snapshot);
                assert!(
                    captured.lock().unwrap().is_empty(),
                    "starting relay must not receive a terminal paste"
                );
                assert_eq!(crate::mailbox::read_unread("test", id).unwrap().len(), 1);
                assert_eq!(
                    std::fs::read_to_string(&pending).unwrap(),
                    "deferred context"
                );
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                let mut ready = crate::mail_nudge::MailNudge::new(
                    record,
                    log,
                    machine,
                    writer,
                    human,
                    Harness::Codex,
                    Some(crate::activity::CodexDeliveryControl::test_accepting(tx)),
                    false,
                );
                ready.deliver_due(&snapshot);
                let (text, _, _) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
                assert!(text.contains("deferred context") && text.contains("held message"));
                assert!(crate::mailbox::read_unread("test", id).unwrap().is_empty());
                assert!(captured.lock().unwrap().is_empty());
            });
        }

        {
            // shell keeps the payload unwrapped (no bracket paste, no finalize
            // delay), so the test asserts the retry itself, fast.
            let mut writer = FlakyPtyWriter::new(vec![Ok(2), Err(()), Ok(usize::MAX)], vec![]);
            super::write_submitted_turn_locked(&mut writer, Harness::Shell, "hello", true)
                .expect("transient full queue must be retried");
            assert_eq!(writer.captured, b"hello\r");
        }

        {
            let mut writer = FlakyPtyWriter::new(vec![Err(()); 10_000], vec![]);
            let error =
                super::write_submitted_turn_locked(&mut writer, Harness::Shell, "hello", true)
                    .expect_err("a wedged terminal must fail the injection");
            let message = format!("{error:#}");
            assert!(
                message.contains("failed to write injected text"),
                "wrong failure: {message}"
            );
            assert!(
                writer.captured.is_empty(),
                "nothing may reach the terminal on a failed injection"
            );
        }
    }

    fn test_record(id: &str, harness: Harness) -> SessionRecord {
        SessionRecord {
            execution_target: None,
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            tier_authority: None,
            compact_at_override: None,
            compact_at: None,
            id: id.to_string(),
            machine_id: None,
            project_id: None,
            worktree_id: None,
            wrapper_pid: None,
            pid: 0,
            command: vec!["test-worker".into()],
            cwd: ".".into(),
            scope: "test".into(),
            harness,
            kind: SessionKind::Worker,
            headless: false,
            wrapper_protocol_version: Some(crate::session::WRAPPER_PROTOCOL_CURRENT),
            build_sha_short: Some("test-build".to_string()),
            build_dirty: false,
            agent: None,
            permissions: Some("global:test".to_string()),
            permission_override: None,
            authorization_token_hash: None,
            runner: None,
            runner_mode: Some(crate::config_engine::RunnerMode::Control),
            runner_options: std::collections::BTreeMap::new(),
            runner_schema: None,
            agent_commands: Vec::new(),
            config_revision: None,
            launch_receipt: None,
            config_context: None,
            lifecycle_managed: false,
            roster_hidden: Some(false),
            team_run_id: None,
            parent_id: None,
            spawner_id: None,
            has_launched_worker: false,
            workflow: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            chat_controls: Default::default(),
            state: State::Running,
            input_ready_at_ms: None,
            awaiting_answer: false,
            pending_question: None,
            provider_limit_wedge: None,
            awaiting_since_ms: None,
            latest_summary: None,
            activity_status: None,
            last_action: None,
            last_action_ts_ms: None,
            last_agent_message_ts_ms: None,
            title: None,
            slug: None,
            slug_pinned: false,
            harness_session_id: None,
            claude_session_uuids: Vec::new(),
            model: None,
            effort: None,
            privilege_origin: None,
            launch_actor_kind: None,
            started_at_ms: 1,
            last_state_change_ms: 1,
            socket_path: PathBuf::from("control.sock"),
            pty_log_path: PathBuf::from("control.pty.log"),
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: PathBuf::from("control.events.jsonl"),
            summary_path: PathBuf::from("control.md"),
            exited_at_ms: None,
            terminal_detached_at_ms: None,
            exit_code: None,
            exit_reason: None,
            startup_failed: false,
            claude_config_dir: None,
            provider_env: Default::default(),
            launch_account: None,
            finished_at_ms: None,
            finish_grace_ms: None,
            finish_backstop: false,
            finish_notified_at_ms: None,
            finish_notice_muted: false,
            finish_result: None,
            finish_refusal: None,
            launch_token: None,
        }
    }

    #[test]
    fn respawn_first_prompt_survives_sender_crash_and_lost_ack() {
        use super::{SharedPtyWriter, handle_control_line};
        use std::io::Read;
        use std::os::unix::net::UnixListener;
        use std::process::{Command, Stdio};

        const CHILD: &str = "TM_RESPAWN_PROMPT_FIXTURE";
        let thread = std::thread::current();
        let test = thread.name().expect("named test thread");
        if let Ok(id) = std::env::var(CHILD) {
            if let Some(id) = id.strip_prefix("legacy:") {
                // reproduce the original pre-submit claim boundary with the
                // unchanged primitive the old release called.
                super::take_pending_context(id).unwrap();
                let record = crate::session::load_record(id).unwrap();
                let mut socket = UnixStream::connect(&record.socket_path).unwrap();
                socket.write_all(b"claimed\n").unwrap();
                socket.read_exact(&mut [0]).unwrap();
                return;
            }
            let result = crate::commands::respawn::release_staged_first_prompt(&id);
            if std::env::var("TM_RESPAWN_PROMPT_REFUSAL").as_deref() == Ok("true") {
                assert!(result.is_err());
            } else {
                result.unwrap();
            }
            return;
        }

        with_event_log(|_| {
            let id = "s1";
            let harness = Harness::Other;
            let mut record = test_record(id, harness);
            record.socket_path = crate::paths::socket_path(id).unwrap();
            record.events_path = record.socket_path.with_extension("events.jsonl");
            crate::session::write_record(&record).unwrap();
            let listener = UnixListener::bind(&record.socket_path).unwrap();
            let log = EventLog::create(record.events_path.clone()).unwrap();
            let state_machine = Arc::new(StateMachine::new(harness, log.clone()));
            let captured = Arc::new(Mutex::new(Vec::new()));
            let prompt = "the complete successor brief";
            let pending = crate::paths::pending_context_path(id).unwrap();
            let staged = pending.with_extension("respawn-first");
            std::fs::write(&pending, prompt).unwrap();
            let writer: SharedPtyWriter = Arc::new(Mutex::new(Box::new(SubmittingWriter {
                captured: captured.clone(),
                state_machine: state_machine.clone(),
            })));

            // kill the sender after its durable claim, then after the real
            // wrapper delivers but before forwarding its acknowledgment.
            for phase in -2..3 {
                let mut sender = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", test, "--nocapture"])
                    .env(
                        CHILD,
                        if phase == -2 {
                            format!("legacy:{id}")
                        } else {
                            id.to_owned()
                        },
                    )
                    .env("TM_RESPAWN_PROMPT_REFUSAL", (phase == -1).to_string())
                    .stdout(Stdio::null())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .unwrap();
                let (stream, line) = loop {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut line = String::new();
                    BufReader::new(stream.try_clone().unwrap())
                        .read_line(&mut line)
                        .unwrap();
                    if matches!(serde_json::from_str::<ControlMessage>(&line),
                            Ok(ControlMessage::TermInput { bytes_b64 }) if bytes_b64.is_empty())
                    {
                        super::write_control_response(&mut stream, b"ok\n").unwrap();
                    } else if !line.is_empty() {
                        break (stream, line);
                    }
                };
                if phase == -2 {
                    sender.kill().unwrap();
                    assert!(!sender.wait().unwrap().success());
                    assert!(!pending.exists());
                    assert!(!staged.exists());
                    std::fs::write(&pending, prompt).unwrap();
                    continue;
                }
                assert_eq!(std::fs::read_to_string(&staged).unwrap(), prompt);
                assert!(!pending.exists());
                if phase == 0 {
                    sender.kill().unwrap();
                    assert!(!sender.wait().unwrap().success());
                    drop(stream);
                    assert!(!log.delivery_was_recorded(&format!("respawn-first:{id}")));
                    continue;
                }
                let (reply_reader, reply_sink) = UnixStream::pair().unwrap();
                let in_flight =
                    (phase == -1).then(|| log.claim_delivery(&format!("respawn-first:{id}")));
                let destination = if phase == 1 {
                    reply_sink
                } else {
                    stream.try_clone().unwrap()
                };
                handle_control_line(
                    destination,
                    &line,
                    StreamCtx {
                        record: &record,
                        writer: writer.clone(),
                        events_log: if phase == 2 {
                            EventLog::create(record.events_path.clone()).unwrap()
                        } else {
                            log.clone()
                        },
                        state_machine: &state_machine,
                        term: None,
                        human_input: &HumanInputState::default(),
                        codex_delivery: None,
                        harness,
                    },
                )
                .unwrap();
                if phase == -1 {
                    assert!(sender.wait().unwrap().success());
                    assert!(staged.exists());
                    assert!(!log.delivery_was_recorded(&format!("respawn-first:{id}")));
                    drop(in_flight);
                    continue;
                }
                assert!(log.delivery_was_recorded(&format!("respawn-first:{id}")));
                if phase == 1 {
                    let mut reply = String::new();
                    BufReader::new(reply_reader).read_line(&mut reply).unwrap();
                    assert_eq!(reply.trim(), "ok");
                    sender.kill().unwrap();
                    assert!(!sender.wait().unwrap().success());
                    assert!(staged.exists());
                } else {
                    assert!(sender.wait().unwrap().success());
                    assert!(!staged.exists());
                }
            }
            let bytes = captured.lock().unwrap();
            assert_eq!(String::from_utf8_lossy(&bytes).matches(prompt).count(), 1);
            drop(bytes);
            // terminal successors retain history without being restarted
            // or sent another brief.
            drop(listener);
            std::fs::remove_file(&record.socket_path).unwrap();
            std::fs::write(&pending, prompt).unwrap();
            crate::commands::respawn::release_staged_first_prompt(id).unwrap();
            assert_eq!(std::fs::read_to_string(&pending).unwrap(), prompt);
        });
    }

    /// A retried send carrying an already-delivered `client_message_id` is
    /// answered from the receipt index without touching the PTY a second time.

    /// A writer that reports the harness starting a turn as soon as it sees the
    /// submit `\r`, the way a real agent TUI does when the Enter lands.
    struct SubmittingWriter {
        captured: Arc<Mutex<Vec<u8>>>,
        state_machine: Arc<StateMachine>,
    }

    impl Write for SubmittingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.captured.lock().unwrap().extend_from_slice(buf);
            if buf.contains(&b'\r') {
                self.state_machine.mark_native_turn_started();
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn urgent_pty_notice_follows_the_actual_interrupt() {
        with_event_log(|log| {
            std::thread::scope(|scope| {
                for (urgent, busy, bypass, interrupted) in [
                    (true, true, false, true),
                    (false, true, false, false),
                    (true, false, false, false),
                    (true, true, true, false),
                ] {
                    let log = log.clone();
                    scope.spawn(move || {
                        struct Writer {
                            bytes: Arc<Mutex<Vec<u8>>>,
                            machine: Arc<StateMachine>,
                        }
                        impl Write for Writer {
                            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                                self.bytes.lock().unwrap().extend_from_slice(bytes);
                                if bytes == b"\x1b\x1b" {
                                    self.machine.mark_native_turn_ended(
                                        crate::events::TurnStatus::Interrupted,
                                    );
                                } else if bytes.contains(&b'\r') {
                                    self.machine.mark_native_turn_started();
                                }
                                Ok(bytes.len())
                            }
                            fn flush(&mut self) -> std::io::Result<()> {
                                Ok(())
                            }
                        }
                        let record = test_record(
                            &format!("p-notice-{urgent}-{busy}-{bypass}"),
                            Harness::Claude,
                        );
                        let machine = Arc::new(StateMachine::new(Harness::Claude, log.clone()));
                        if !busy {
                            machine.mark_native_turn_ended(crate::events::TurnStatus::Completed);
                        }
                        let bytes = Arc::new(Mutex::new(Vec::new()));
                        let writer: super::SharedPtyWriter =
                            Arc::new(Mutex::new(Box::new(Writer {
                                bytes: bytes.clone(),
                                machine: machine.clone(),
                            })));
                        let (mut client, server) = UnixStream::pair().unwrap();
                        let mut message = claude_send_message("important message");
                        if let ControlMessage::Send {
                            urgent: flag,
                            bypass_human_input,
                            source_session,
                            client_message_id,
                            ..
                        } = &mut message
                        {
                            *flag = urgent;
                            *bypass_human_input = bypass;
                            *source_session = Some("p-sender".into());
                            *client_message_id = Some(format!("notice-{urgent}-{busy}-{bypass}"));
                        }
                        serde_json::to_writer(&mut client, &message).unwrap();
                        client.write_all(b"\n").unwrap();
                        handle_stream(
                            server,
                            StreamCtx {
                                record: &record,
                                writer,
                                events_log: log.clone(),
                                state_machine: &machine,
                                term: None,
                                human_input: &HumanInputState::default(),
                                codex_delivery: None,
                                harness: Harness::Claude,
                            },
                        )
                        .unwrap();
                        let mut response = String::new();
                        BufReader::new(client).read_line(&mut response).unwrap();
                        assert_eq!(response.trim(), "ok");
                        assert!(
                            log.delivery_was_recorded(&format!("notice-{urgent}-{busy}-{bypass}"))
                        );
                        let mail = super::team_machine_prompt_from_source_with_slug(
                            "p-sender",
                            None,
                            "important message",
                        );
                        let output = bytes.lock().unwrap();
                        let (submitted, text) = if interrupted {
                            (
                                output
                                    .strip_prefix(b"\x1b\x1b")
                                    .expect("interrupt before submitting urgent mail"),
                                super::urgent_interrupt_notice(&mail),
                            )
                        } else {
                            (output.as_slice(), mail)
                        };
                        let mut expected = Harness::Claude.submitted_text_payload(&text);
                        expected.push(b'\r');
                        assert_eq!(submitted, expected);
                    });
                }
            });
        });
    }

    fn claude_send_message(text: &str) -> ControlMessage {
        ControlMessage::Send {
            text: text.to_string(),
            enter: true,
            source_session: None,
            source_slug: None,
            client_message_id: None,
            bypass_human_input: false,
            urgent: false,
            actor: None,
        }
    }

    /// The `tm run --quiet` then `tm send` bug. An agent TUI whose paste chip
    /// has not finalized swallows the submit Enter and parks the text in its
    /// composer. The PTY write still succeeds, so before this the wrapper
    /// replied `ok` and the sender was told Delivered for a message the harness
    /// never ran. The wrapper must retry one discrete Enter and, when the turn
    /// still never starts, say so instead of claiming delivery.

    /// A send into a running turn is legitimate: an agent TUI holds the pasted
    /// line in its composer and submits it when the turn ends. With no native
    /// user-message capture there is nothing that could prove that later
    /// submission, so the wrapper must report the write rather than invent a
    /// failure and fire a stray Enter into someone else's turn.

    /// scripted PTY master: each write pops its outcome, so a test can stage
    /// a full queue (`WouldBlock`) with partial progress before the drain.
    struct FlakyPtyWriter {
        writes: std::collections::VecDeque<Result<usize, ()>>,
        flush_blocks: std::collections::VecDeque<bool>,
        captured: Vec<u8>,
    }

    impl FlakyPtyWriter {
        fn new(writes: Vec<Result<usize, ()>>, flush_blocks: Vec<bool>) -> Self {
            Self {
                writes: writes.into(),
                flush_blocks: flush_blocks.into(),
                captured: Vec::new(),
            }
        }
    }

    impl Write for FlakyPtyWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            match self.writes.pop_front() {
                // accept at most the staged prefix: a short write is what a
                // draining queue really does, and the retry must continue
                // after it rather than repasting the head.
                Some(Ok(count)) => {
                    let count = count.min(buf.len());
                    self.captured.extend_from_slice(&buf[..count]);
                    Ok(count)
                }
                Some(Err(())) => Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "queue full",
                )),
                None => {
                    self.captured.extend_from_slice(buf);
                    Ok(buf.len())
                }
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            if self.flush_blocks.pop_front().unwrap_or(false) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "flush blocked",
                ));
            }
            Ok(())
        }
    }
}
