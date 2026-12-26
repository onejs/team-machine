use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;

const RELEASES: &str = "https://teammachine.sh/releases";
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub enum Channel {
    Stable,
    Nightly,
}

impl Channel {
    pub fn installed() -> Self {
        if option_env!("TM_RELEASE_TAG").is_some_and(|tag| tag.starts_with("nightly-")) {
            Self::Nightly
        } else {
            Self::Stable
        }
    }
}

fn latest(client: &Client, channel: Channel) -> Result<String> {
    let (channel_name, prefix) = match channel {
        Channel::Stable => ("stable", "v"),
        Channel::Nightly => ("nightly", "nightly-"),
    };
    let mut tag = String::new();
    client
        .get(format!("{RELEASES}/{channel_name}"))
        .send()?
        .error_for_status()
        .with_context(|| format!("no Team Machine {channel_name} release is available"))?
        .take(256)
        .read_to_string(&mut tag)?;
    let tag = tag.trim();
    ensure!(
        tag.starts_with(prefix)
            && tag.len() > prefix.len()
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)),
        "unexpected release tag"
    );
    Ok(tag.to_owned())
}

pub(crate) fn available() -> Option<String> {
    use std::sync::Mutex;
    use std::time::Instant;

    option_env!("TM_RELEASE_TAG")?;
    static CACHE: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().ok()?;
    if let Some((when, value)) = cache.as_ref()
        && when.elapsed() < Duration::from_secs(3600)
    {
        return value.clone();
    }
    let client = Client::builder()
        .user_agent("team-machine-update")
        .https_only(true)
        .timeout(Duration::from_secs(4))
        .build()
        .ok()?;
    let tag = latest(&client, Channel::installed()).ok();
    *cache = Some((Instant::now(), tag.clone()));
    tag
}

pub fn run(channel: Channel) -> Result<i32> {
    option_env!("TM_RELEASE_TAG")
        .context("tm setup update is available for prebuilt releases. Rebuild this source installation to update it")?;
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "macos-arm64",
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-arm64",
        (os, arch) => anyhow::bail!("no Team Machine release for {os} {arch}"),
    };
    let client = Client::builder()
        .user_agent("team-machine-update")
        .https_only(true)
        .timeout(Duration::from_secs(120))
        .build()?;
    let tag = latest(&client, channel)?;
    let name = format!("tm-{platform}");
    let url = format!("{RELEASES}/{tag}/{name}");
    let mut checksum = String::new();
    client
        .get(format!("{url}.sha256"))
        .send()?
        .error_for_status()?
        .take(256)
        .read_to_string(&mut checksum)?;
    let expected = checksum.trim();
    ensure!(
        expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid checksum for {name}"
    );
    if option_env!("TM_RELEASE_TAG") == Some(tag.as_str()) {
        println!("Team Machine {tag} is already installed");
        return Ok(0);
    }

    let executable = std::env::current_exe()?.canonicalize()?;
    let parent = executable.parent().context("find installation directory")?;
    let mut candidate =
        tempfile::NamedTempFile::new_in(parent).context("stage release download")?;
    let mut download = client
        .get(url)
        .send()?
        .error_for_status()?
        .take(MAX_BINARY_BYTES + 1);
    let mut hash = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    let mut buffer = [0; 64 * 1024];
    let mut size = 0;
    loop {
        let count = download.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        ensure!(
            size <= MAX_BINARY_BYTES,
            "Team Machine release binary is too large"
        );
        hash.update(&buffer[..count]);
        candidate.write_all(&buffer[..count])?;
    }
    ensure!(size > 0, "Team Machine release binary is empty");
    ensure!(
        crate::crypto::hex(hash.finish().as_ref()).eq_ignore_ascii_case(expected),
        "checksum mismatch for {name}"
    );
    candidate
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o755))?;
    candidate.as_file().sync_all()?;
    candidate
        .persist(&executable)
        .context("replace installed Team Machine binary")?;
    println!("Installed Team Machine {tag}. Run tm daemon restart to update a running daemon.");
    Ok(0)
}
