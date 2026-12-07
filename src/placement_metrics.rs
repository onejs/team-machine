//! minute journal owned by the existing load sampler.

use std::io::Write;
use std::path::Path;

#[derive(Default)]
pub(super) struct Journal {
    last_minute: Option<u64>,
}

impl Journal {
    pub(super) fn due(&self, now_ms: u64) -> bool {
        self.last_minute != Some(now_ms / 60_000)
    }

    pub(super) fn append(
        &mut self,
        directory: &Path,
        now_ms: u64,
        json: &str,
    ) -> std::io::Result<()> {
        if !self.due(now_ms) {
            return Ok(());
        }
        std::fs::create_dir_all(directory)?;
        let path = directory.join(format!("{}.jsonl", now_ms / 86_400_000));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{json}")?;
        self.last_minute = Some(now_ms / 60_000);
        Ok(())
    }
}
