use anyhow::Result;
use std::path::{Path, PathBuf};

pub(super) fn claim(directory: &str, path: &Path, session_id: &str) -> bool {
    let Ok(claim_path) = claim_path(directory, path) else {
        return false;
    };
    let Some(claim_dir) = claim_path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(claim_dir).is_err() {
        return false;
    }
    let create_claim = || {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&claim_path)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(file, "{session_id}")
            })
    };
    match create_claim() {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let Ok(owner) = std::fs::read_to_string(&claim_path) else {
                return false;
            };
            let owner = owner.trim();
            if owner == session_id {
                return true;
            }
            if crate::session::load_record(owner)
                .is_ok_and(|record| crate::session::is_record_live(&record))
            {
                return false;
            }
            std::fs::remove_file(&claim_path).is_ok() && create_claim().is_ok()
        }
        Err(_) => false,
    }
}

pub(super) fn release(directory: &str, path: &Path, session_id: &str) {
    let Ok(claim_path) = claim_path(directory, path) else {
        return;
    };
    if std::fs::read_to_string(&claim_path).is_ok_and(|owner| owner.trim() == session_id) {
        let _ = std::fs::remove_file(claim_path);
    }
}

fn claim_path(directory: &str, path: &Path) -> Result<PathBuf> {
    Ok(crate::paths::transport_dir()?.join(directory).join(format!(
        "{:016x}.claim",
        crate::terminal_engine::fnv1a(path.to_string_lossy().as_bytes())
    )))
}
