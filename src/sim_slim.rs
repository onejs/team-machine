//! fleet-wide iOS simulator slimming: keeps launchd_sim's per-device disabled.plist
//! pre-seeded for every local simulator and live-slims any booted simulator that
//! spawns a heavy background daemon (mediaanalysisd, PosterBoard, chronod, photoanalysisd).

use crate::process_hygiene::ProcRow;
#[cfg(any(target_os = "macos", test))]
use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::collections::{HashMap, HashSet};
#[cfg(target_os = "macos")]
use std::ffi::OsStr;
#[cfg(target_os = "macos")]
use std::fs;
#[cfg(target_os = "macos")]
use std::io::Write;
#[cfg(target_os = "macos")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "macos")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
#[cfg(target_os = "macos")]
use std::time::SystemTime;

#[cfg(any(target_os = "macos", test))]
const RAW_LABELS: &str = include_str!("../scripts/sim-slim-labels.txt");

#[cfg(any(target_os = "macos", test))]
const ALWAYS_ENABLED: &[&str] = &[
    "com.apple.assistantd",
    "com.apple.gamed",
    "com.apple.sharingd",
];

#[cfg(any(target_os = "macos", test))]
const MIN_CUSTOM_SLIM_COUNT: usize = 100;

#[cfg(target_os = "macos")]
const CANARY_EXES: &[&str] = &["mediaanalysisd", "PosterBoard", "chronod", "photoanalysisd"];

#[cfg(target_os = "macos")]
const CUSTOM_PROFILE_CANARY_EXES: &[&str] = &["mediaanalysisd", "photoanalysisd"];

#[cfg(target_os = "macos")]
const LIVE_SLIM_COOLDOWN_MS: u64 = 5 * 60_000;

#[derive(Default)]
pub(crate) struct SimSlim {
    #[cfg(target_os = "macos")]
    plist_cache: HashMap<String, (SystemTime, u64)>,
    #[cfg(target_os = "macos")]
    live_cooldown: HashMap<String, u64>,
}

impl SimSlim {
    #[cfg(target_os = "macos")]
    pub(crate) fn tick(&mut self, rows: &[ProcRow], now_ms: u64) {
        if std::env::var("IOS_SIM_SLIM").ok().as_deref() == Some("0") {
            return;
        }
        let booted = booted_udids(rows);
        let seeded = preseed_all_devices(&booted, &mut self.plist_cache, now_ms);
        if seeded > 0 {
            tracing::info!(
                seeded,
                "process hygiene pre-seeded iOS simulator slim profiles"
            );
        }
        live_slim_canaries(rows, now_ms, &mut self.live_cooldown);
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn tick(&mut self, _rows: &[ProcRow], _now_ms: u64) {}
}

#[cfg(any(target_os = "macos", test))]
fn slim_labels() -> impl Iterator<Item = &'static str> {
    RAW_LABELS
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

#[cfg(target_os = "macos")]
fn is_uuid(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, &b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

#[cfg(target_os = "macos")]
fn launchd_dir(udid: &str) -> PathBuf {
    PathBuf::from(format!(
        "/private/var/tmp/com.apple.CoreSimulator.SimDevice.{udid}"
    ))
}

#[cfg(target_os = "macos")]
fn booted_udids(rows: &[ProcRow]) -> HashSet<String> {
    rows.iter()
        .filter(|row| row.exe.rsplit('/').next() == Some("launchd_sim"))
        .filter_map(crate::process_hygiene::sim_udid_from_proc)
        .collect()
}

// a booted device's launchd already read its list. writing one now would make
// a stock device look like a chosen profile, and live slimming would skip it.
#[cfg(target_os = "macos")]
fn preseed_all_devices(
    booted: &HashSet<String>,
    cache: &mut HashMap<String, (SystemTime, u64)>,
    now_ms: u64,
) -> usize {
    let Ok(home) = std::env::var("HOME") else {
        return 0;
    };
    let devices_dir = Path::new(&home).join("Library/Developer/CoreSimulator/Devices");
    let Ok(entries) = fs::read_dir(devices_dir) else {
        return 0;
    };
    let mut present = HashSet::new();
    let mut seeded = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !is_uuid(name) {
            continue;
        }
        let udid = name.to_ascii_uppercase();
        present.insert(udid.clone());
        if booted.contains(&udid) {
            continue;
        }
        let dir = launchd_dir(&udid);
        if dir.join(".unslim").exists() {
            continue;
        }
        if ensure_disabled_plist(&dir, &udid, cache, now_ms) {
            seeded += 1;
        }
    }
    cache.retain(|udid, _| present.contains(udid));
    seeded
}

#[cfg(target_os = "macos")]
fn ensure_disabled_plist(
    dir: &Path,
    udid: &str,
    cache: &mut HashMap<String, (SystemTime, u64)>,
    now_ms: u64,
) -> bool {
    let plist_path = dir.join("disabled.plist");
    if let Ok(meta) = fs::metadata(&plist_path)
        && let Ok(mtime) = meta.modified()
        && cache.get(udid) == Some(&(mtime, meta.len()))
    {
        return false;
    }

    let existed = plist_path.exists();
    let mut map = read_disabled_plist(&plist_path);
    let changed = merge_slim_labels(&mut map);
    if changed || !existed {
        if fs::create_dir_all(dir).is_err() {
            return false;
        }
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        let tmp = dir.join(format!("disabled.{}.{}.plist", std::process::id(), now_ms));
        let xml = serialize_disabled_plist(&map);
        if fs::write(&tmp, xml).is_ok() {
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
            if fs::rename(&tmp, &plist_path).is_err() {
                let _ = fs::remove_file(&tmp);
                return false;
            }
        } else {
            let _ = fs::remove_file(&tmp);
            return false;
        }
    }

    if let Ok(meta) = fs::metadata(&plist_path)
        && let Ok(mtime) = meta.modified()
    {
        cache.insert(udid.to_string(), (mtime, meta.len()));
    }
    changed || !existed
}

#[cfg(target_os = "macos")]
fn read_disabled_plist(path: &Path) -> BTreeMap<String, bool> {
    let Ok(bytes) = fs::read(path) else {
        return BTreeMap::new();
    };
    let text = if bytes.starts_with(b"bplist") {
        let Ok(out) = Command::new("plutil")
            .args(["-convert", "xml1", "-o", "-"])
            .arg(path)
            .output()
        else {
            return BTreeMap::new();
        };
        if !out.status.success() {
            return BTreeMap::new();
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    parse_disabled_plist_xml(&text)
}

#[cfg(any(target_os = "macos", test))]
fn parse_disabled_plist_xml(xml: &str) -> BTreeMap<String, bool> {
    let mut map = BTreeMap::new();
    let mut rest = xml;
    while let Some(k_start) = rest.find("<key>") {
        let after_key = &rest[k_start + 5..];
        let Some(k_end) = after_key.find("</key>") else {
            break;
        };
        let key = &after_key[..k_end];
        let after_close = after_key[k_end + 6..].trim_start();
        if let Some(tail) = after_close.strip_prefix("<true/>") {
            map.insert(key.to_string(), true);
            rest = tail;
        } else if let Some(tail) = after_close.strip_prefix("<false/>") {
            map.insert(key.to_string(), false);
            rest = tail;
        } else {
            rest = after_close;
        }
    }
    map
}

#[cfg(any(target_os = "macos", test))]
fn is_already_slimmed(map: &BTreeMap<String, bool>) -> bool {
    if map.get("com.apple.mediaanalysisd") != Some(&true) {
        return false;
    }
    let count = slim_labels()
        .filter(|label| map.get(*label) == Some(&true))
        .count();
    count >= MIN_CUSTOM_SLIM_COUNT
        && ALWAYS_ENABLED
            .iter()
            .all(|label| map.get(*label) != Some(&true))
}

#[cfg(any(target_os = "macos", test))]
fn merge_slim_labels(map: &mut BTreeMap<String, bool>) -> bool {
    // preserve deliberate partial profiles (e.g. IOS_SIM_SLIM_EXCEPT=search or widgets)
    if is_already_slimmed(map) {
        return false;
    }
    let mut changed = false;
    for label in slim_labels() {
        if map.get(label) != Some(&true) {
            map.insert(label.to_string(), true);
            changed = true;
        }
    }
    for label in ALWAYS_ENABLED {
        if map.get(*label) == Some(&true) {
            map.remove(*label);
            changed = true;
        }
    }
    changed
}

#[cfg(any(target_os = "macos", test))]
fn serialize_disabled_plist(map: &BTreeMap<String, bool>) -> String {
    let mut out = String::with_capacity(map.len() * 48 + 256);
    out.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n",
    );
    for (key, val) in map {
        out.push_str("\t<key>");
        out.push_str(key);
        out.push_str("</key>\n\t<");
        out.push_str(if *val { "true" } else { "false" });
        out.push_str("/>\n");
    }
    out.push_str("</dict>\n</plist>\n");
    out
}

#[cfg(target_os = "macos")]
fn live_slim_canaries(rows: &[ProcRow], now_ms: u64, cooldown: &mut HashMap<String, u64>) {
    let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
    for (idx, row) in rows.iter().enumerate() {
        children.entry(row.ppid).or_default().push(idx);
    }

    let mut booted = HashSet::new();
    for row in rows {
        if row.exe.rsplit('/').next() != Some("launchd_sim") {
            continue;
        }
        let Some(udid) = crate::process_hygiene::sim_udid_from_proc(row) else {
            continue;
        };
        booted.insert(udid.clone());
        if launchd_dir(&udid).join(".unslim").exists() {
            continue;
        }
        if cooldown
            .get(&udid)
            .is_some_and(|&at| now_ms.saturating_sub(at) < LIVE_SLIM_COOLDOWN_MS)
        {
            continue;
        }

        // a device with an intentional partial slim profile (e.g. widgets kept
        // for live-activity tests) only trips on mediaanalysisd/photoanalysisd.
        let plist_map = read_disabled_plist(&launchd_dir(&udid).join("disabled.plist"));
        let custom_profile = is_already_slimmed(&plist_map);
        let canaries = if custom_profile {
            CUSTOM_PROFILE_CANARY_EXES
        } else {
            CANARY_EXES
        };

        // check whether any descendant of this launchd_sim is a canary daemon.
        let mut stack = vec![row.pid];
        let mut hit = None;
        while let Some(pid) = stack.pop() {
            if let Some(kids) = children.get(&pid) {
                for &idx in kids {
                    let child = &rows[idx];
                    let base = child.exe.rsplit('/').next().unwrap_or("");
                    if canaries.contains(&base) {
                        hit = Some(base);
                        break;
                    }
                    stack.push(child.pid);
                }
            }
            if hit.is_some() {
                break;
            }
        }
        if let Some(canary) = hit {
            cooldown.insert(udid.clone(), now_ms);
            match device_set(row.pid).and_then(|set| apply_live_slim(&set, &udid, custom_profile)) {
                Some(commands) => tracing::info!(
                    udid = %udid,
                    canary,
                    commands,
                    "process hygiene live-slimmed booted iOS simulator"
                ),
                None => tracing::warn!(
                    udid = %udid,
                    canary,
                    "process hygiene could not reach a booted iOS simulator to slim it"
                ),
            }
        }
    }
    cooldown.retain(|udid, _| booted.contains(udid));
}

// launchd_sim runs from `<set>/<udid>/data/var/run/launchd_bootstrap.plist`.
// without `--set`, simctl knows only the default set.
#[cfg(target_os = "macos")]
fn device_set(pid: u32) -> Option<PathBuf> {
    let args = crate::process_env::process_arguments(pid).ok()?;
    args.iter().find_map(|arg| {
        let path = PathBuf::from(String::from_utf8_lossy(arg).into_owned());
        path.ends_with("data/var/run/launchd_bootstrap.plist")
            .then(|| path.ancestors().nth(5).map(Path::to_path_buf))?
    })
}

#[cfg(target_os = "macos")]
fn apply_live_slim(set: &Path, udid: &str, only_media: bool) -> Option<usize> {
    let domain = "user/foreground";
    let launchctl: [&OsStr; 6] = [
        "simctl".as_ref(),
        "--set".as_ref(),
        set.as_ref(),
        "spawn".as_ref(),
        udid.as_ref(),
        "launchctl".as_ref(),
    ];
    let read = |args: &[&str]| {
        let out = Command::new("xcrun")
            .args(launchctl)
            .args(args)
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    };
    let disabled_out = read(&["print-disabled", domain])?;
    let list_out = read(&["list"])?;

    let disabled_text = String::from_utf8_lossy(&disabled_out);
    let mut disabled = HashSet::new();
    for line in disabled_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('"')
            && let Some((label, rhs)) = rest.split_once("\" => ")
            && matches!(rhs.trim(), "disabled" | "true")
        {
            disabled.insert(label.to_string());
        }
    }

    let list_text = String::from_utf8_lossy(&list_out);
    let mut loaded = HashSet::new();
    for line in list_text.lines() {
        if let Some(label) = line.split_whitespace().nth(2) {
            loaded.insert(label.to_string());
        }
    }

    let mut calls = Vec::new();
    let targets: Vec<&str> = if only_media {
        vec![
            "com.apple.mediaanalysisd",
            "com.apple.mediaanalysisd.service",
            "com.apple.photoanalysisd",
        ]
    } else {
        slim_labels().collect()
    };
    for label in targets {
        if !disabled.contains(label) {
            calls.push(format!("disable {domain}/{label}"));
        }
        if loaded.contains(label) {
            calls.push(format!("bootout {domain}/{label}"));
        }
    }
    if calls.is_empty() {
        return Some(0);
    }

    let count = calls.len();
    if let Ok(mut child) = Command::new("xargs")
        .args(["-P", "8", "-L", "1", "xcrun"])
        .args(launchctl)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(calls.join("\n").as_bytes());
        }
        let _ = child.wait();
    }
    Some(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_labels_exclude_always_enabled_and_merge_roundtrips() {
        let labels: Vec<&str> = slim_labels().collect();
        assert_eq!(labels.len(), 168);
        assert!(labels.contains(&"com.apple.mediaanalysisd"));
        for keep in ALWAYS_ENABLED {
            assert!(!labels.contains(keep));
        }

        let mut map = parse_disabled_plist_xml(
            "<dict>\n\t<key>com.apple.assistantd</key>\n\t<true/>\n\t<key>com.apple.custom</key>\n\t<false/>\n</dict>",
        );
        assert!(merge_slim_labels(&mut map));
        assert!(!map.contains_key("com.apple.assistantd"));
        assert_eq!(map.get("com.apple.custom"), Some(&false));
        assert_eq!(map.get("com.apple.mediaanalysisd"), Some(&true));
        let xml = serialize_disabled_plist(&map);
        let parsed = parse_disabled_plist_xml(&xml);
        assert_eq!(parsed, map);
        assert!(!merge_slim_labels(&mut map));
    }
}
