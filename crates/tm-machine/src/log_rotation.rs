//! copy-truncate rotation for append-only daemon logs whose writers keep their inode open under O_APPEND.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;

const ROTATED_SUFFIX: &str = "1";

fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(ROTATED_SUFFIX);
    path.with_file_name(name)
}

pub fn rotate_if_needed(path: &Path, max_bytes: u64) -> Result<Option<u64>> {
    let size = match fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
    };
    if size <= max_bytes {
        return Ok(None);
    }
    let previous = rotated_path(path);
    fs::copy(path, &previous)
        .with_context(|| format!("copy {} to {}", path.display(), previous.display()))?;
    // truncate in place: writers keep the open inode.
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_len(0))
        .with_context(|| format!("truncate {}", path.display()))?;
    Ok(Some(size))
}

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

    // named per test because parallel tests collide on coarse clocks.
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
