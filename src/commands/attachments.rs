//! Attach local files to a `send`, stored on the machine that owns the target.
//!
//! An attachment is only useful to the agent that has to open it, and that agent
//! runs on the session's owner machine. So a path is never handed across the
//! fleet: the bytes are staged through `/api/attachments`, which the daemon
//! already routes to the owning peer, and the owner's own path comes back. Before
//! this existed, `send` had no attachment flag at all, so an agent asked to
//! deliver an image to another machine could only paste its own local path, which
//! means nothing over there.
//!
//! The rendered text matches what the mobile composer sends
//! (`gui/interface/tm/composerModel.ts`): `[image N] <path>` markers, reusing a
//! marker already present in the text or prepended ahead of it. One wire format,
//! so every harness sees attachments the same way whatever sent them.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::commands::federated::DaemonClient;

/// The daemon's own per-image ceiling (`MAX_IMAGE_ATTACHMENT_BYTES`). Checked
/// here too so an oversized file is named locally instead of surfacing as a
/// generic rejection after the whole body has been uploaded.
const MAX_IMAGE_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct AttachmentUploadResponse {
    path: String,
}

/// One staged attachment and the marker that refers to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedAttachment {
    pub marker: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StagedAttachments(Vec<StagedAttachment>);

impl StagedAttachments {
    /// Resolve markers into the message body. A marker the author already wrote
    /// is replaced in place, so `send --attach shot.png "look at [image 1]"`
    /// reads naturally; anything unreferenced is prepended on its own line.
    pub fn into_message(self, text: &str) -> String {
        let mut resolved = text.to_string();
        let mut unreferenced = Vec::new();
        for staged in self.0 {
            let inline = format!("{} {}", staged.marker, staged.path);
            if resolved.contains(&staged.marker) {
                resolved = resolved.replace(&staged.marker, &inline);
            } else {
                unreferenced.push(inline);
            }
        }
        if unreferenced.is_empty() {
            return resolved;
        }
        let prefix = unreferenced.join("\n");
        if resolved.trim().is_empty() {
            prefix
        } else {
            format!("{prefix}\n\n{resolved}")
        }
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|staged| staged.path.as_str())
    }
}

/// Upload each file for `session` and return its owner-local path.
pub fn stage_for_send(
    client: &DaemonClient,
    session: &str,
    files: &[PathBuf],
) -> Result<StagedAttachments> {
    let mut staged = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        let bytes =
            std::fs::read(file).with_context(|| format!("read attachment {}", file.display()))?;
        if bytes.is_empty() {
            bail!("attachment {} is empty", file.display());
        }
        if bytes.len() > MAX_IMAGE_ATTACHMENT_BYTES {
            bail!(
                "attachment {} is {} bytes, over the {MAX_IMAGE_ATTACHMENT_BYTES} byte limit",
                file.display(),
                bytes.len()
            );
        }
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "image".to_string());
        let content_type = content_type_for(file);
        let uploaded: AttachmentUploadResponse = client
            .post_multipart_file(
                "/api/attachments",
                &[("session_id", session)],
                "file",
                &name,
                content_type,
                &bytes,
            )
            .with_context(|| format!("stage {} on the owner of {session}", file.display()))?;
        staged.push(StagedAttachment {
            marker: format!("[image {}]", index + 1),
            path: uploaded.path,
        });
    }
    Ok(StagedAttachments(staged))
}

/// the daemon recognizes images and UTF-8 plain text from the bytes and keeps
/// anything else as an opaque file, so this is only the part header's hint.
fn content_type_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "txt" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" | "heif" => "image/heic",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::{StagedAttachment, StagedAttachments};

    fn staged(markers: &[(&str, &str)]) -> StagedAttachments {
        StagedAttachments(
            markers
                .iter()
                .map(|(marker, path)| StagedAttachment {
                    marker: marker.to_string(),
                    path: path.to_string(),
                })
                .collect(),
        )
    }

    #[test]
    fn each_attachment_keeps_its_own_marker_and_path() {
        let message = staged(&[
            ("[image 1]", "/owner/att-a.png"),
            ("[image 2]", "/owner/att-b.png"),
        ])
        .into_message("compare [image 2] against [image 1]");
        assert_eq!(
            message,
            "compare [image 2] /owner/att-b.png against [image 1] /owner/att-a.png"
        );
    }
}
