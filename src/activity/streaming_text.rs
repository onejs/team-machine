use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Deserialize, Serialize)]
struct Append<Text> {
    offset: usize,
    delta: Text,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Record {
    Append(Append<String>),
    Snapshot(Draft),
}

#[derive(Clone, Default, Deserialize)]
pub(crate) struct Draft {
    pub text: String,
    pub model: Option<String>,
    pub turn_id: Option<String>,
}

pub(crate) fn append(
    path: &Path,
    offset: usize,
    delta: &str,
    turn_id: Option<&str>,
) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(&Append {
        offset,
        delta,
        turn_id: turn_id.map(str::to_string),
    })?;
    line.push(b'\n');
    if offset == 0 {
        let parent = path.parent().unwrap_or(Path::new("."));
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        staged.write_all(&line)?;
        staged.persist(path)?;
    } else {
        let mut file = OpenOptions::new().append(true).open(path)?;
        let before = file.metadata()?.len();
        if let Err(error) = file.write_all(&line) {
            let _ = file.set_len(before);
            return Err(error.into());
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct DraftTail {
    // hold the previous file open so its inode cannot be reused between reads.
    source: Option<((u64, u64), File)>,
    cursor: u64,
    draft: Draft,
}

impl DraftTail {
    pub(crate) fn current(&self) -> Option<&Draft> {
        (!self.draft.text.is_empty()).then_some(&self.draft)
    }

    pub(crate) fn read(&mut self, path: &Path) -> std::io::Result<Option<Draft>> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *self = Self::default();
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        let identity = (meta.dev(), meta.ino());
        if self.source.as_ref().map(|(key, _)| *key) != Some(identity) || meta.len() < self.cursor {
            self.cursor = 0;
            self.draft = Draft::default();
        }
        file.seek(SeekFrom::Start(self.cursor))?;
        let mut reader = BufReader::new(&mut file);
        let mut line = Vec::new();
        let mut updated = false;
        while reader.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
            self.cursor += line.len() as u64;
            match serde_json::from_slice::<Record>(&line) {
                Ok(Record::Append(Append {
                    offset,
                    delta,
                    turn_id,
                })) if offset == self.draft.text.len() => {
                    if offset == 0 {
                        self.draft.turn_id = turn_id;
                    }
                    self.draft.text.push_str(&delta);
                    updated = true;
                }
                Ok(Record::Snapshot(snapshot)) if !snapshot.text.is_empty() => {
                    self.draft = snapshot;
                    updated = true;
                }
                _ => {}
            }
            line.clear();
        }
        self.source = Some((identity, file));
        Ok(updated.then(|| self.draft.clone()))
    }
}
