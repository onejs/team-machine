use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub schema: u32,
    pub id: String,
    pub created_at: String,
    pub message: String,
    pub dictated: bool,
    pub route: String,
    pub marks: Vec<Mark>,
    pub elements: Vec<Element>,
    pub errors: Vec<ReportError>,
    pub device: Device,
    pub app: App,
    pub screenshot: Option<Size>,
}

#[derive(Deserialize, Serialize)]
pub struct Mark {
    pub points: Vec<[f64; 2]>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Element {
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    pub components: Vec<String>,
    pub bounds: Rect,
}

#[derive(Deserialize, Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
#[derive(Deserialize, Serialize)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}
#[derive(Deserialize, Serialize)]
pub struct ReportError {
    pub message: String,
    pub at: String,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub platform: String,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    pub color_scheme: String,
}
#[derive(Deserialize, Serialize)]
pub struct App {
    pub id: Option<String>,
    pub version: Option<String>,
    pub build: Option<String>,
}

impl Report {
    pub fn validate(&self) -> Result<()> {
        validate_id(&self.id)?;
        if self.schema != 1 {
            bail!("unsupported report schema");
        }
        if !matches!(self.device.color_scheme.as_str(), "light" | "dark") {
            bail!("invalid color scheme");
        }
        Ok(())
    }
}

fn validate_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        bail!("invalid feedback id");
    }
    Ok(())
}

pub fn store(report: &Report, screenshot: Option<&[u8]>, target: Option<&str>) -> Result<PathBuf> {
    let root = crate::paths::app_feedback_dir()?;
    let path = root.join(&report.id);
    let report_bytes = serde_json::to_vec_pretty(report)?;
    let staging = tempfile::Builder::new()
        .prefix(".incoming-")
        .tempdir_in(&root)?;
    crate::paths::atomic_write_private(&staging.path().join("report.json"), &report_bytes)?;
    if let Some(bytes) = screenshot {
        crate::paths::atomic_write_private(&staging.path().join("screenshot.png"), bytes)?;
    }
    if let Err(error) = std::fs::rename(staging.path(), &path) {
        if !path.is_dir() {
            return Err(error.into());
        }
        let same_report = std::fs::read(path.join("report.json"))? == report_bytes;
        let stored_screenshot = match std::fs::read(path.join("screenshot.png")) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if !same_report || stored_screenshot.as_deref() != screenshot {
            bail!("feedback id already belongs to a different report");
        }
    }
    if let Some(target) = target.filter(|s| !s.trim().is_empty()) {
        use std::io::Write;
        use std::process::Stdio;
        let mut message = format!(
            "App feedback: {}\nRoute: {}\nApp build: {}\n",
            short(&report.message, 2000),
            short(&report.route, 500),
            short(report.app.build.as_deref().unwrap_or("-"), 200)
        );
        for element in report.elements.iter().take(5) {
            message.push_str(&format!(
                "Element: {} | components: {}\n",
                short(
                    element
                        .text
                        .as_deref()
                        .or(element.label.as_deref())
                        .unwrap_or(&element.tag),
                    300
                ),
                short(&element.components.join(", "), 500)
            ));
        }
        message.push_str(&format!("Report: {}", path.display()));
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args(["send", "--unverified", target, "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("send feedback notification")?;
        child
            .stdin
            .take()
            .context("notification stdin")?
            .write_all(message.as_bytes())?;
        let output = child.wait_with_output()?;
        if !output.status.success() {
            bail!(
                "feedback saved to {}, but notification failed: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    }
    Ok(path)
}

fn short(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}
