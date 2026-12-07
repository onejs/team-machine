//! Bounded rotation for the daemon's append-forever logs.
//!
//! Every log in [`crate::paths::daemon_log_paths`] is written by a process that
//! holds the file open for the daemon's whole lifetime: launchd for
//! `daemon.{out,err}.log` and cloudflared for `tunnel.log`. Neither reopens the path, so
//! renaming a log out from under a writer just moves the inode it keeps writing
//! to and the live path never grows again.
//!
//! So rotation here is copy-truncate: copy the file to `<name>.1`, then truncate
//! the original to zero. All three writers open `O_APPEND`, which is what makes
//! that safe — an append write always lands at the current end of file, so after
//! the truncate the next line goes to offset 0 rather than leaving a
//! multi-megabyte hole. (Without `O_APPEND` the writer's own offset would be
//! preserved and the file would instantly re-inflate as a sparse file.)
//!
//! The known cost of copy-truncate is a small race: anything written between the
//! copy and the truncate is lost. That is the standard trade (it is what
//! logrotate's `copytruncate` does) and it is the right one for logs whose
//! writers we do not control.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Rotate a log once it exceeds this. Kept small enough that a rotation is a
/// quick copy and large enough to hold a long debugging session at the daemon's
/// normal write rate (~1 MB/day of INFO after the routine-request lines moved to
/// DEBUG).
pub const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;

/// One previous generation is retained as `<name>.1`, so there is always
/// between [`MAX_LOG_BYTES`] and 2× that of readable history and the worst-case
/// disk for the whole set is bounded at 2× × the number of logs.
const ROTATED_SUFFIX: &str = "1";

fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(ROTATED_SUFFIX);
    path.with_file_name(name)
}

/// Rotate `path` if it is over `max_bytes`. Returns the number of bytes
/// reclaimed from the live file, or `None` when it was under the limit or does
/// not exist.
pub fn rotate_if_needed(path: &Path, max_bytes: u64) -> Result<Option<u64>> {
    let size = match fs::metadata(path) {
        Ok(meta) => meta.len(),
        // a log the daemon has not written yet is not an error
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
    };
    if size <= max_bytes {
        return Ok(None);
    }
    let previous = rotated_path(path);
    fs::copy(path, &previous)
        .with_context(|| format!("copy {} to {}", path.display(), previous.display()))?;
    // truncate rather than remove+recreate: the writers hold this inode open and
    // would keep writing into an unlinked file.
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_len(0))
        .with_context(|| format!("truncate {}", path.display()))?;
    Ok(Some(size))
}

/// Rotate every daemon-owned log that has grown past [`MAX_LOG_BYTES`].
/// A failure on one log is logged and the sweep continues — one unwritable path
/// must not stop the others from being bounded.
pub fn sweep() {
    let paths = match crate::paths::daemon_log_paths() {
        Ok(paths) => paths,
        Err(err) => {
            tracing::warn!("log rotation: cannot resolve state dir: {err:#}");
            return;
        }
    };
    for path in paths {
        match rotate_if_needed(&path, MAX_LOG_BYTES) {
            Ok(Some(bytes)) => tracing::info!(
                log = %path.display(),
                bytes,
                "log rotation: rotated oversized log"
            ),
            Ok(None) => {}
            Err(err) => tracing::warn!("log rotation: {} failed: {err:#}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // named per test: these run in parallel, and a clock-derived name is not
    // unique enough on a coarse-granularity clock (two tests landed in the same
    // dir and deleted each other's files).
    fn tempdir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ab-logrot-{}-{test}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn log_rotation_keeps_history_and_an_appenders_position() {
        {
            let dir = tempdir("an_oversized_log_is_truncated_and_its_history_kept");
            let log = dir.join("daemon.out.log");
            fs::write(&log, vec![b'x'; 2048]).unwrap();
            assert_eq!(rotate_if_needed(&log, 1024).unwrap(), Some(2048));
            assert_eq!(fs::metadata(&log).unwrap().len(), 0);
            assert_eq!(fs::read(rotated_path(&log)).unwrap().len(), 2048);
            fs::remove_dir_all(&dir).ok();
        }

        {
            // the property the whole approach rests on: a writer holding the file
            // open O_APPEND keeps writing to the SAME inode, and its next write
            // lands at the new end (0) rather than at its old offset.
            use std::io::Write;
            let dir = tempdir("an_appending_writer_resumes_at_zero_after_rotation");
            let log = dir.join("daemon.out.log");
            let mut writer = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .unwrap();
            writer.write_all(&vec![b'x'; 2048]).unwrap();
            rotate_if_needed(&log, 1024).unwrap();
            writer.write_all(b"after").unwrap();
            assert_eq!(fs::read(&log).unwrap(), b"after");
            fs::remove_dir_all(&dir).ok();
        }
    }
}
