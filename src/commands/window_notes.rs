//! the holder's diagnostics leave through a writer thread. a terminal nobody
//! drains blocks a write forever, and a holder blocked in one never reaches
//! the teardown that ends its command and releases its grant.

use std::io::Write;
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, SyncSender, channel, sync_channel};
use std::time::Duration;

enum Note {
    Line(String),
    Flush(SyncSender<()>),
}

static WRITER: OnceLock<Sender<Note>> = OnceLock::new();

fn writer() -> &'static Sender<Note> {
    WRITER.get_or_init(|| {
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let mut stderr = std::io::stderr();
            for note in receiver {
                match note {
                    Note::Line(line) => {
                        let _ = writeln!(stderr, "{line}");
                    }
                    Note::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        sender
    })
}

pub(crate) fn say(line: String) {
    let _ = writer().send(Note::Line(line));
}

/// give queued lines a moment to reach the terminal before the process
/// exits. output a stalled terminal still holds is discarded, since the
/// process cannot exit while its terminal waits to drain it.
pub(crate) fn finish() {
    let Some(writer) = WRITER.get() else {
        return;
    };
    let (done, drained) = sync_channel(1);
    if writer.send(Note::Flush(done)).is_ok()
        && drained.recv_timeout(Duration::from_secs(1)).is_ok()
    {
        return;
    }
    // safety: discarding unsent output on stderr changes no other state; a
    // non-terminal stderr answers ENOTTY.
    unsafe {
        libc::tcflush(2, libc::TCOFLUSH);
    }
}
