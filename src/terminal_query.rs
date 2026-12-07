//! Headless answers to the terminal capability queries a full-screen TUI
//! sends at startup.
//!
//! A real terminal answers these itself: OSC 10/11 (foreground/background),
//! OSC 4 (palette entries), DA1 (`ESC[c`), CPR (`ESC[6n`), and the kitty
//! keyboard query (`ESC[?u`). `tm` runs headless workers with no controlling
//! TTY, so nothing answered and `muse` exited after ~4s instead of painting
//! its composer. RAN: python `pty.fork` probe, 40x120, `TERM=xterm-256color` —
//! silent probe exited after 4.36s, answering probe stayed alive.
//!
//! The responder lives in the output-proxy thread (`pty.rs`), which already
//! sees every child-output chunk. It scans for exact query byte patterns and
//! writes standard `xterm-256color` replies straight to the shared PTY writer
//! (child stdin). Replies never go through `human_input.observe()`: they are
//! machine traffic, not typed drafts.
//!
//! Exactly one answerer, enforced two ways. At launch the call site only
//! passes a writer when `!raw_mode.enabled` (headless). At runtime the drain
//! thread asks the wrapper whether a raw attached client exists: a raw client
//! is a real terminal emulator holding the wrapper's state, so it answers
//! queries itself and a second answer from us would land in the child as
//! typed input — while one is attached our pending replies are dropped and
//! scanning pauses. Screen clients render server-side and answer nothing, so
//! we keep answering for them.
//!
//! The drain thread must never block: every other holder of the shared writer
//! sleeps under it (an urgent send holds it across a bounded multi-second
//! settle), and the state machine advances on this same thread — a blocked
//! drain freezes the state the settle waits on, fills the PTY output buffer
//! until the child stalls, and wedges the send thread's next paste too. So
//! delivery uses `try_lock`; a contended lock keeps replies pending for the
//! next chunk instead of stopping the drain. A poisoned lock still writes via
//! `into_inner` (unlike the sites that can afford `expect`, a panic here
//! would kill the drain thread outright).
//!
//! CPR answers the live cursor, read lazily through a provider the caller
//! passes: the provider runs only when a CPR query is actually found, so
//! ordinary chunks pay nothing. A failed cursor read falls back to `1;1`,
//! which is where the cursor is at startup anyway.
//!
//! The kitty reply is `?0u`: zero active progressive enhancements. That is
//! the honest answer for a PTY whose input plane stays legacy (bracketed
//! paste, bare ESC, `\r`), and it tells the child not to push flags —
//! pushes (`CSI > flags u`) are not queries and get no reply, so answering
//! `0` keeps the child on the legacy path `tm` injects. Per-harness
//! send/send-urgent probes after rollout confirm no behavior change.

use std::io::Write;
use std::sync::{Arc, Mutex, TryLockError};

/// Longest query this responder matches: `ESC ] 4 ; 255 ; ? ST` is 12 bytes.
/// An incomplete trailing prefix is always shorter than a complete query, so
/// the carry is bounded by construction and never needs truncating.
const MAX_QUERY_LEN: usize = 16;
/// Caps undelivered replies when the writer stays contended across chunks.
/// Queries are rare, so reaching this means something else is already wrong;
//  dropping beats unbounded growth on the hot path.
const MAX_PENDING: usize = 4096;

const REPLY_OSC10: &[u8] = b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\";
const REPLY_OSC11: &[u8] = b"\x1b]11;rgb:0000/0000/0000\x1b\\";
const REPLY_DA1: &[u8] = b"\x1b[?64;1;2;6;9;15;18;21;22c";
const REPLY_DA2: &[u8] = b"\x1b[>1;10;0c";
const REPLY_CPR_ORIGIN: &[u8] = b"\x1b[1;1R";
const REPLY_KITTY: &[u8] = b"\x1b[?0u";

const PALETTE_16: [&str; 16] = [
    "0000/0000/0000",
    "cdcd/0000/0000",
    "0000/cdcd/0000",
    "cdcd/cdcd/0000",
    "0000/0000/eeee",
    "cdcd/0000/cdcd",
    "0000/cdcd/cdcd",
    "e5e5/e5e5/e5e5",
    "7f7f/7f7f/7f7f",
    "ffff/0000/0000",
    "0000/ffff/0000",
    "ffff/ffff/0000",
    "5c5c/5c5c/ffff",
    "ffff/0000/ffff",
    "0000/ffff/ffff",
    "ffff/ffff/ffff",
];

fn palette_reply(index: u32) -> Vec<u8> {
    let rgb = if (index as usize) < PALETTE_16.len() {
        PALETTE_16[index as usize]
    } else {
        "0000/0000/0000"
    };
    let mut out = Vec::with_capacity(16 + rgb.len());
    out.extend_from_slice(b"\x1b]4;");
    out.extend_from_slice(index.to_string().as_bytes());
    out.extend_from_slice(b";rgb:");
    out.extend_from_slice(rgb.as_bytes());
    out.extend_from_slice(b"\x1b\\");
    out
}

fn cpr_reply(cursor: Option<(u16, u16)>) -> Vec<u8> {
    match cursor {
        Some((col, row)) => format!("\x1b[{row};{col}R").into_bytes(),
        None => REPLY_CPR_ORIGIN.to_vec(),
    }
}

enum Parse {
    Complete { reply: Vec<u8>, len: usize },
    Incomplete,
    NotQuery,
}

fn parse_osc_at(buf: &[u8], cursor: &dyn Fn() -> Option<(u16, u16)>) -> Parse {
    let _ = cursor;
    // buf starts with ESC ]. buf.len() >= 2.
    if buf.len() < 3 {
        return Parse::Incomplete;
    }
    match buf[2] {
        b'1' => {
            if buf.len() < 4 {
                return Parse::Incomplete;
            }
            let second = buf[3];
            if second != b'0' && second != b'1' {
                return Parse::NotQuery;
            }
            let is_bg = second == b'1';
            if buf.len() < 5 {
                return Parse::Incomplete;
            }
            if buf[4] != b';' {
                return Parse::NotQuery;
            }
            if buf.len() < 6 {
                return Parse::Incomplete;
            }
            if buf[5] != b'?' {
                return Parse::NotQuery;
            }
            if buf.len() < 7 {
                return Parse::Incomplete;
            }
            match buf[6] {
                0x07 => {
                    let reply = if is_bg { REPLY_OSC11 } else { REPLY_OSC10 };
                    Parse::Complete {
                        reply: reply.to_vec(),
                        len: 7,
                    }
                }
                0x1b => {
                    if buf.len() < 8 {
                        return Parse::Incomplete;
                    }
                    if buf[7] == b'\\' {
                        let reply = if is_bg { REPLY_OSC11 } else { REPLY_OSC10 };
                        Parse::Complete {
                            reply: reply.to_vec(),
                            len: 8,
                        }
                    } else {
                        Parse::NotQuery
                    }
                }
                _ => Parse::NotQuery,
            }
        }
        b'4' => {
            if buf.len() < 4 {
                return Parse::Incomplete;
            }
            if buf[3] != b';' {
                return Parse::NotQuery;
            }
            let mut pos = 4;
            let digits_start = pos;
            while pos < buf.len() && buf[pos].is_ascii_digit() {
                pos += 1;
                if pos - digits_start > 3 {
                    return Parse::NotQuery;
                }
            }
            if pos == buf.len() {
                // ended mid-digits or right after ';' — could still complete.
                return Parse::Incomplete;
            }
            if pos == digits_start {
                return Parse::NotQuery;
            }
            // pos points at the byte after the digits; it must be ';'.
            if buf[pos] != b';' {
                return Parse::NotQuery;
            }
            pos += 1;
            if pos >= buf.len() {
                return Parse::Incomplete;
            }
            if buf[pos] != b'?' {
                // a palette SET (`ESC]4;n;rgb:...`) needs no reply.
                return Parse::NotQuery;
            }
            pos += 1;
            if pos >= buf.len() {
                return Parse::Incomplete;
            }
            match buf[pos] {
                0x07 => {
                    let index: u32 = std::str::from_utf8(&buf[digits_start..pos - 2])
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    Parse::Complete {
                        reply: palette_reply(index),
                        len: pos + 1,
                    }
                }
                0x1b => {
                    if buf.len() <= pos + 1 {
                        return Parse::Incomplete;
                    }
                    if buf[pos + 1] == b'\\' {
                        let index: u32 = std::str::from_utf8(&buf[digits_start..pos - 2])
                            .ok()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        Parse::Complete {
                            reply: palette_reply(index),
                            len: pos + 2,
                        }
                    } else {
                        Parse::NotQuery
                    }
                }
                _ => Parse::NotQuery,
            }
        }
        _ => Parse::NotQuery,
    }
}

fn parse_csi_at(buf: &[u8], cursor: &dyn Fn() -> Option<(u16, u16)>) -> Parse {
    // buf starts with ESC [. buf.len() >= 2.
    if buf.len() < 3 {
        return Parse::Incomplete;
    }
    match buf[2] {
        b'c' => Parse::Complete {
            reply: REPLY_DA1.to_vec(),
            len: 3,
        },
        b'0' => {
            if buf.len() < 4 {
                Parse::Incomplete
            } else if buf[3] == b'c' {
                Parse::Complete {
                    reply: REPLY_DA1.to_vec(),
                    len: 4,
                }
            } else {
                Parse::NotQuery
            }
        }
        b'6' => {
            if buf.len() < 4 {
                Parse::Incomplete
            } else if buf[3] == b'n' {
                // the only provider call on the hot path, and only for a real
                // CPR query — ordinary chunks never reach it.
                Parse::Complete {
                    reply: cpr_reply(cursor()),
                    len: 4,
                }
            } else {
                Parse::NotQuery
            }
        }
        b'?' => {
            if buf.len() < 4 {
                Parse::Incomplete
            } else if buf[3] == b'u' {
                Parse::Complete {
                    reply: REPLY_KITTY.to_vec(),
                    len: 4,
                }
            } else {
                Parse::NotQuery
            }
        }
        b'>' => {
            if buf.len() < 4 {
                return Parse::Incomplete;
            }
            if buf[3] == b'c' {
                return Parse::Complete {
                    reply: REPLY_DA2.to_vec(),
                    len: 4,
                };
            }
            if buf[3] == b'0' {
                if buf.len() < 5 {
                    return Parse::Incomplete;
                }
                if buf[4] == b'c' {
                    return Parse::Complete {
                        reply: REPLY_DA2.to_vec(),
                        len: 5,
                    };
                }
                return Parse::NotQuery;
            }
            Parse::NotQuery
        }
        _ => Parse::NotQuery,
    }
}

fn try_parse_at(buf: &[u8], cursor: &dyn Fn() -> Option<(u16, u16)>) -> Parse {
    if buf.is_empty() {
        return Parse::Incomplete;
    }
    if buf[0] != 0x1b {
        return Parse::NotQuery;
    }
    if buf.len() < 2 {
        return Parse::Incomplete;
    }
    match buf[1] {
        b']' => parse_osc_at(buf, cursor),
        b'[' => parse_csi_at(buf, cursor),
        _ => Parse::NotQuery,
    }
}

pub(crate) struct TerminalQueryResponder {
    carry: Vec<u8>,
    pending: Vec<u8>,
}

impl TerminalQueryResponder {
    pub(crate) fn new() -> Self {
        Self {
            carry: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// Scan one chunk for queries and deliver replies. `raw_observed` must be
    /// true while a raw attached client exists: that client's terminal
    /// answers queries itself, so anything we still hold is stale and the
    /// chunk is not scanned. Delivery never blocks the caller: a contended
    /// writer keeps replies pending for the next chunk.
    pub(crate) fn handle_chunk(
        &mut self,
        chunk: &[u8],
        writer: &Arc<Mutex<Box<dyn Write + Send>>>,
        raw_observed: bool,
        cursor: &dyn Fn() -> Option<(u16, u16)>,
    ) {
        if raw_observed {
            // the attached terminal owns every in-flight query now; emitting
            // our held replies later would land as stray typed input.
            self.carry.clear();
            self.pending.clear();
            return;
        }
        if self.carry.is_empty() {
            if chunk.contains(&0x1b) {
                Self::scan_into(chunk, cursor, &mut self.pending, &mut self.carry);
            }
        } else {
            // rare: the previous chunk ended mid-query. the carry is shorter
            // than any complete query, so this copy stays tiny.
            let mut combined = std::mem::take(&mut self.carry);
            combined.extend_from_slice(chunk);
            Self::scan_into(&combined, cursor, &mut self.pending, &mut self.carry);
        }
        if self.pending.len() > MAX_PENDING {
            self.pending.clear();
        }
        if self.pending.is_empty() {
            return;
        }
        match writer.try_lock() {
            Ok(mut guard) => {
                let _ = guard.write_all(&self.pending);
                let _ = guard.flush();
                self.pending.clear();
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Poisoned(error)) => {
                let mut guard = error.into_inner();
                let _ = guard.write_all(&self.pending);
                let _ = guard.flush();
                self.pending.clear();
            }
        }
    }

    /// Scan `data`, appending replies to `out`. A trailing incomplete query
    /// prefix is retained in the carry; everything else is consumed. The carry
    /// is bounded by construction (see `MAX_QUERY_LEN`), so a violation
    /// drops it rather than corrupting the stream.
    fn scan_into(
        data: &[u8],
        cursor: &dyn Fn() -> Option<(u16, u16)>,
        out: &mut Vec<u8>,
        carry: &mut Vec<u8>,
    ) {
        let mut index = 0;
        while index < data.len() {
            if data[index] != 0x1b {
                index += 1;
                continue;
            }
            match try_parse_at(&data[index..], cursor) {
                Parse::Complete { reply, len } => {
                    out.extend_from_slice(&reply);
                    index += len;
                }
                Parse::Incomplete => break,
                Parse::NotQuery => index += 1,
            }
        }
        if index < data.len() {
            carry.extend_from_slice(&data[index..]);
            if carry.len() > MAX_QUERY_LEN {
                debug_assert!(false, "query carry exceeded longest query");
                carry.clear();
            }
        }
    }

    #[cfg(test)]
    fn feed(&mut self, chunk: &[u8], cursor: &dyn Fn() -> Option<(u16, u16)>) -> Vec<u8> {
        let mut out = Vec::new();
        if self.carry.is_empty() {
            if chunk.contains(&0x1b) {
                Self::scan_into(chunk, cursor, &mut out, &mut self.carry);
            }
        } else {
            let mut combined = std::mem::take(&mut self.carry);
            combined.extend_from_slice(chunk);
            Self::scan_into(&combined, cursor, &mut out, &mut self.carry);
        }
        out
    }
}

impl Default for TerminalQueryResponder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn no_cursor() -> impl Fn() -> Option<(u16, u16)> {
        || None
    }

    fn feed_all(inputs: &[&[u8]]) -> Vec<u8> {
        let mut responder = TerminalQueryResponder::new();
        let mut out = Vec::new();
        for chunk in inputs {
            out.extend_from_slice(&responder.feed(chunk, &no_cursor()));
        }
        out
    }

    #[test]
    fn terminal_queries_preserve_replies_under_contention() {
        {
            let mut expected = Vec::new();
            expected.extend_from_slice(REPLY_OSC10);
            expected.extend_from_slice(REPLY_OSC11);
            assert_eq!(feed_all(&[b"\x1b]10;?\x07hello\x1b]11;?\x1b\\"]), expected);

            let mut input = Vec::new();
            let mut expected = Vec::new();
            for index in 0..16u32 {
                input.extend_from_slice(b"\x1b]4;");
                input.extend_from_slice(index.to_string().as_bytes());
                input.extend_from_slice(b";?\x07");
                expected.extend_from_slice(&palette_reply(index));
            }
            assert_eq!(feed_all(&[&input]), expected);

            let mut expected = Vec::new();
            expected.extend_from_slice(REPLY_DA1);
            expected.extend_from_slice(REPLY_CPR_ORIGIN);
            expected.extend_from_slice(REPLY_KITTY);
            expected.extend_from_slice(REPLY_DA1);
            assert_eq!(feed_all(&[b"\x1b[c\x1b[6n\x1b[?u\x1b[0c"]), expected);

            let mut responder = TerminalQueryResponder::new();
            assert_eq!(
                responder.feed(b"\x1b[6n", &|| Some((80, 24))),
                b"\x1b[24;80R"
            );
            let mut expected = Vec::new();
            expected.extend_from_slice(REPLY_OSC10);
            expected.extend_from_slice(REPLY_CPR_ORIGIN);
            assert_eq!(
                feed_all(&[b"\x1b]10;", b"?\x07", b"\x1b[", b"6n"]),
                expected
            );
            assert_eq!(feed_all(&[b"\x1b]11;?\x1b", b"\\"]), REPLY_OSC11);
            assert!(feed_all(&[b"hello \x1b[31mred\x1b[0m world \x1b]0;title\x07"]).is_empty());
            assert!(feed_all(&[b"\x1b]4;1;rgb:ffff/0000/0000\x1b\\"]).is_empty());
            let mut responder = TerminalQueryResponder::new();
            assert_eq!(responder.feed(b"\x1b[c", &no_cursor()), REPLY_DA1);
            assert!(responder.feed(b"plain text", &no_cursor()).is_empty());
            assert_eq!(
                feed_all(&[b"\x1b]4;1", b"2;?\x1b", b"\\"]),
                palette_reply(12)
            );
        }

        {
            let (writer, seen) = test_writer();
            let mut responder = TerminalQueryResponder::new();
            let _held = writer.lock().expect("hold the writer");
            responder.handle_chunk(b"\x1b[c", &writer, false, &no_cursor());
            // the lock was contended, so nothing was delivered yet.
            assert!(seen_bytes(&seen).is_empty());
            drop(_held);
            responder.handle_chunk(b"plain", &writer, false, &no_cursor());
            assert_eq!(seen_bytes(&seen), REPLY_DA1);
        }

        {
            let (writer, seen) = test_writer();
            let mut responder = TerminalQueryResponder::new();
            let _held = writer.lock().expect("hold the writer");
            responder.handle_chunk(b"\x1b[c", &writer, false, &no_cursor());
            drop(_held);
            // a raw client attached before the lock freed: its terminal answers,
            // so our held reply must never surface as stray input.
            responder.handle_chunk(b"plain", &writer, true, &no_cursor());
            assert!(seen_bytes(&seen).is_empty());
            // and scanning stays paused while observed.
            responder.handle_chunk(b"\x1b[c", &writer, true, &no_cursor());
            assert!(seen_bytes(&seen).is_empty());
        }
    }

    struct VecWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for VecWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn test_writer() -> (Arc<Mutex<Box<dyn Write + Send>>>, Arc<Mutex<Vec<u8>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(VecWriter(Arc::clone(&seen)))));
        (writer, seen)
    }

    fn seen_bytes(seen: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
        seen.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
