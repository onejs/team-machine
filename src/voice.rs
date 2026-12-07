use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone)]
pub struct TranscribeOptions {
    pub model: String,
    pub model_base_url: Option<String>,
    pub language: String,
    pub content_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TranscribeResult {
    pub text: String,
    pub model: String,
    pub downloaded_model: bool,
}

pub async fn transcribe_audio(
    bytes: Vec<u8>,
    options: TranscribeOptions,
) -> Result<TranscribeResult> {
    tokio::task::spawn_blocking(move || transcribe_audio_blocking(bytes, options))
        .await
        .context("join whisper transcription task")?
}

fn transcribe_audio_blocking(
    bytes: Vec<u8>,
    options: TranscribeOptions,
) -> Result<TranscribeResult> {
    if bytes.is_empty() {
        bail!("audio body is empty");
    }
    if bytes.len() > 25 * 1024 * 1024 {
        bail!("audio body is too large");
    }
    validate_language(&options.language)?;

    let model = options.model.trim();
    let (model_path, downloaded_model) = ensure_model(model, options.model_base_url.as_deref())?;
    let temp = TempAudioFiles::new(options.content_type.as_deref())?;
    fs::write(&temp.input, &bytes).with_context(|| format!("write {}", temp.input.display()))?;
    run_ffmpeg(&temp)?;
    let text = run_whisper(&model_path, &temp.wav, &options.language)?;

    Ok(TranscribeResult {
        text,
        model: model.to_string(),
        downloaded_model,
    })
}

fn ensure_model(model: &str, model_base_url: Option<&str>) -> Result<(PathBuf, bool)> {
    anyhow::ensure!(
        !model.is_empty()
            && model.len() <= 80
            && model.as_bytes()[0].is_ascii_alphanumeric()
            && model
                .bytes()
                .all(|byte| { byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_') }),
        "invalid whisper model `{model}`",
    );
    let dir = whisper_models_dir()?;
    let filename = format!("ggml-{model}.bin");
    let path = dir.join(&filename);
    if path.is_file() {
        return Ok((path, false));
    }

    let base = model_base_url.with_context(|| {
        format!(
            "model `{model}` is not cached at {}; set speech.whisper_model_base_url to download it",
            path.display()
        )
    })?;
    let url = format!("{}/{filename}", base.trim().trim_end_matches('/'));
    let mut response = crate::http::blocking(std::time::Duration::from_secs(600))?
        .get(&url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .with_context(|| format!("download {url}"))?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)
        .with_context(|| format!("stage download in {}", dir.display()))?;
    response
        .copy_to(&mut file)
        .with_context(|| format!("download {url}"))?;
    file.flush()?;
    match file.persist_noclobber(&path) {
        Ok(_) => Ok((path, true)),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists && path.is_file() => {
            Ok((path, false))
        }
        Err(error) => Err(error).with_context(|| format!("install {}", path.display())),
    }
}

fn run_ffmpeg(temp: &TempAudioFiles) -> Result<()> {
    let output = Command::new("ffmpeg")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-i")
        .arg(&temp.input)
        .arg("-ar")
        .arg("16000")
        .arg("-ac")
        .arg("1")
        .arg(&temp.wav)
        .output()
        .context("run ffmpeg")?;
    if !output.status.success() {
        bail!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn run_whisper(model_path: &PathBuf, wav_path: &PathBuf, language: &str) -> Result<String> {
    let output = Command::new("whisper-cli")
        .arg("-m")
        .arg(model_path)
        .arg("-f")
        .arg(wav_path)
        .arg("-l")
        .arg(language)
        .arg("-nt")
        .arg("-np")
        .output()
        .context("run whisper-cli; install whisper-cpp if this command is missing")?;
    if !output.status.success() {
        bail!(
            "whisper-cli failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn validate_language(language: &str) -> Result<()> {
    let valid = !language.is_empty()
        && language.len() <= 16
        && language
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-');
    if !valid {
        bail!("invalid whisper language `{language}`");
    }
    Ok(())
}

fn whisper_models_dir() -> Result<PathBuf> {
    let dir = crate::paths::state_dir()?.join("voice").join("models");
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir)
}

fn voice_tmp_dir() -> Result<PathBuf> {
    let dir = crate::paths::state_dir()?.join("voice").join("tmp");
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir)
}

fn extension_for_content_type(content_type: Option<&str>) -> &'static str {
    let content_type = content_type.unwrap_or("").to_ascii_lowercase();
    if content_type.contains("wav") {
        "wav"
    } else if content_type.contains("ogg") {
        "ogg"
    } else if content_type.contains("mpeg") || content_type.contains("mp3") {
        "mp3"
    } else if content_type.contains("mp4") {
        "m4a"
    } else {
        "webm"
    }
}

struct TempAudioFiles {
    input: PathBuf,
    wav: PathBuf,
}

impl TempAudioFiles {
    fn new(content_type: Option<&str>) -> Result<Self> {
        let stem = format!(
            "voice-{}-{}-{:016x}",
            crate::session::now_ms(),
            std::process::id(),
            rand::random::<u64>()
        );
        let dir = voice_tmp_dir()?;
        Ok(Self {
            input: dir.join(format!(
                "{stem}.input.{}",
                extension_for_content_type(content_type)
            )),
            wav: dir.join(format!("{stem}.normalized.wav")),
        })
    }
}

impl Drop for TempAudioFiles {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.input);
        let _ = fs::remove_file(&self.wav);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_language_is_strict() {
        validate_language("en").unwrap();
        validate_language("pt-BR").unwrap();
        assert!(validate_language("").is_err());
        assert!(validate_language("../en").is_err());
    }
}
