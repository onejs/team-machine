//! bounded, mounted-filesystem telemetry, independent of placement policy.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// One mounted local filesystem. Capacities may be shared by APFS volumes;
/// callers must never sum these rows to calculate machine capacity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct StorageVolume {
    pub mount_path: String,
    /// kernel filesystem identity plus device, stable for this mounted filesystem.
    /// this is not a persistent hardware UUID across reboot or remount.
    pub filesystem_id: String,
    pub total_bytes: u64,
    /// bytes available to the current user, matching the admission scalar.
    pub free_bytes: u64,
}

/// A configured storage path whose opens block while `stat` still answers,
/// as when an unanswered removable-volume consent request holds the queue.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct StalledVolume {
    pub path: String,
    /// when the probe that has not returned began; the stall is at least this old.
    pub first_seen_ms: u64,
}

/// a missing or unreadable path is unknown, never its nearest existing parent.
pub fn filesystem_id_at(path: &Path) -> Option<String> {
    filesystem_identity(path)
}

/// an empty directory exposed by an unmount cannot stand in for the mount.
pub fn ensure_destination_mounts(
    destination: &Path,
    required: &[std::path::PathBuf],
) -> Result<()> {
    if required.is_empty() {
        return Ok(());
    }
    let destination = std::path::absolute(destination)?;
    let existing = destination
        .ancestors()
        .find(|path| path.exists())
        .context("find existing storage destination ancestor")?;
    let resolved = std::fs::canonicalize(existing)?.join(destination.strip_prefix(existing)?);
    let mut mounts = None;
    for root in required {
        if !root.is_absolute() {
            bail!(
                "configured storage mount {} must be absolute",
                root.display()
            );
        }
        let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if !destination.starts_with(root) && !resolved.starts_with(&real_root) {
            continue;
        }
        let mounts = mounts
            .get_or_insert_with(mounted_filesystems)
            .as_ref()
            .context("read configured storage mounts")?;
        let identity = mounts
            .iter()
            .find_map(|(path, identity)| (Path::new(path) == real_root).then_some(identity));
        if identity.is_none() || filesystem_identity(&real_root).as_ref() != identity {
            bail!(
                "storage mount {} is unavailable for destination {}",
                root.display(),
                destination.display()
            );
        }
    }
    Ok(())
}

pub fn free_bytes_at(path: &Path) -> Option<u64> {
    capacity_at(path).map(|(_, free)| free)
}

/// the kernel's `f_mntonname` (macOS) or the longest matching local mount (linux), so a refusal names the filesystem that supplied the reading.
pub fn volume_mount_at(path: &Path) -> Option<std::path::PathBuf> {
    volume_mount(path)
}

pub fn current_storage_volumes() -> Option<Vec<StorageVolume>> {
    let mut volumes = BTreeMap::<String, StorageVolume>::new();
    for (mount_path, filesystem_id) in mounted_filesystems()? {
        let (total_bytes, free_bytes) = mounted_capacity(Path::new(&mount_path), &filesystem_id)?;
        let volume = StorageVolume {
            mount_path,
            filesystem_id: filesystem_id.clone(),
            total_bytes,
            free_bytes,
        };
        volumes
            .entry(filesystem_id)
            .and_modify(|existing| {
                if (volume.mount_path.len(), &volume.mount_path)
                    < (existing.mount_path.len(), &existing.mount_path)
                {
                    *existing = volume.clone();
                }
            })
            .or_insert(volume);
    }
    let mut volumes: Vec<_> = volumes.into_values().collect();
    volumes.sort_by(|a, b| a.mount_path.cmp(&b.mount_path));
    (!volumes.is_empty()).then_some(volumes)
}

fn u64_from(value: impl Into<u64>) -> u64 {
    value.into()
}

#[cfg(not(target_os = "macos"))]
fn mounted_capacity(path: &Path, expected: &str) -> Option<(u64, u64)> {
    // statvfs doesn't include the device number. an unmount can expose the underlying directory.
    if filesystem_identity(path)? != expected {
        return None;
    }
    let capacity = capacity_at(path)?;
    (filesystem_identity(path)? == expected).then_some(capacity)
}

#[cfg(target_os = "macos")]
fn mounted_capacity(path: &Path, expected: &str) -> Option<(u64, u64)> {
    let stat = statfs_at(path)?;
    if macos_identity(macos_device(&stat)?) != expected {
        return None;
    }
    macos_capacity(&stat)
}

/// total and available bytes of the filesystem holding `path`, read now.
#[cfg(target_os = "macos")]
pub fn capacity_at(path: &Path) -> Option<(u64, u64)> {
    macos_capacity(&statfs_at(path)?)
}

#[cfg(target_os = "macos")]
fn macos_capacity(stat: &libc::statfs) -> Option<(u64, u64)> {
    let block_size = u64::from(stat.f_bsize);
    if block_size == 0 || stat.f_blocks == 0 {
        return None;
    }
    Some((
        u64_from(stat.f_blocks).checked_mul(block_size)?,
        u64_from(stat.f_bavail).checked_mul(block_size)?,
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn capacity_at(path: &Path) -> Option<(u64, u64)> {
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(name.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let block_size = u64_from(stat.f_frsize);
    if block_size == 0 || stat.f_blocks == 0 {
        return None;
    }
    let total = u64_from(stat.f_blocks).checked_mul(block_size)?;
    let free = u64_from(stat.f_bavail).checked_mul(block_size)?;
    // a loop device's writes land in its backing file, so a sparse image can
    // promise more free space than the filesystem holding that file has.
    #[cfg(target_os = "linux")]
    if let Some(backing) = loop_backing_file(path) {
        let (_, backing_free) = capacity_at(backing.parent()?)?;
        return Some((total, free.min(backing_free)));
    }
    Some((total, free))
}

#[cfg(target_os = "linux")]
fn loop_backing_file(path: &Path) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let device = std::fs::metadata(path).ok()?.dev();
    let file = std::fs::read_to_string(format!(
        "/sys/dev/block/{}:{}/loop/backing_file",
        libc::major(device),
        libc::minor(device)
    ))
    .ok()?;
    let file = file.trim_end_matches('\n');
    Some(file.strip_suffix(" (deleted)").unwrap_or(file).into())
}

#[cfg(target_os = "macos")]
fn volume_mount(path: &Path) -> Option<std::path::PathBuf> {
    mount_text(&statfs_at(path)?.f_mntonname).map(std::path::PathBuf::from)
}

#[cfg(target_os = "linux")]
fn volume_mount(path: &Path) -> Option<std::path::PathBuf> {
    let path = std::fs::canonicalize(path).ok()?;
    containing_mount(&path, &filesystem_identity(&path)?, mounted_filesystems()?)
}

#[cfg(any(target_os = "linux", test))]
fn containing_mount(
    path: &Path,
    identity: &str,
    mounts: Vec<(String, String)>,
) -> Option<std::path::PathBuf> {
    mounts
        .into_iter()
        .filter(|(_, id)| id == identity)
        .map(|(mount, _)| std::path::PathBuf::from(mount))
        // one filesystem can also be bound elsewhere, at a longer path that does not hold this one.
        .filter(|mount| path.starts_with(mount))
        .max_by_key(|mount| mount.as_os_str().len())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn volume_mount(path: &Path) -> Option<std::path::PathBuf> {
    Some(path.to_path_buf())
}

#[cfg(target_os = "macos")]
fn mount_text(value: &[libc::c_char]) -> Option<&str> {
    // c_char and u8 have identical size and alignment. keep the read bounded by the field.
    let bytes = unsafe { std::slice::from_raw_parts(value.as_ptr().cast::<u8>(), value.len()) };
    std::str::from_utf8(bytes.split(|&b| b == 0).next()?).ok()
}

#[cfg(target_os = "macos")]
fn macos_device(stat: &libc::statfs) -> Option<([i32; 2], &str)> {
    // darwin fsid_t is exactly two int32 values; libc deliberately hides them.
    let words: [i32; 2] = unsafe { std::mem::transmute(stat.f_fsid) };
    Some((words, mount_text(&stat.f_mntfromname)?))
}

#[cfg(target_os = "macos")]
fn macos_identity((words, source): ([i32; 2], &str)) -> String {
    format!("macos:{:08x}:{:08x}:{source}", words[0], words[1])
}

#[cfg(target_os = "macos")]
fn statfs_at(path: &Path) -> Option<libc::statfs> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(path.as_ptr(), &mut stat) } == 0).then_some(stat)
}

#[cfg(target_os = "macos")]
fn filesystem_identity(path: &Path) -> Option<String> {
    let stat = statfs_at(path)?;
    Some(macos_identity(macos_device(&stat)?))
}

#[cfg(target_os = "macos")]
fn mounted_filesystems() -> Option<Vec<(String, String)>> {
    // own the buffer: getmntinfo's process-global buffer races other samplers.
    // nowait avoids refreshing every hidden or network filesystem's capacity.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if !(1..=4096).contains(&count) {
        return None;
    }
    let mut mounts: Vec<libc::statfs> =
        (0..=count).map(|_| unsafe { std::mem::zeroed() }).collect();
    let bytes = i32::try_from(mounts.len() * std::mem::size_of::<libc::statfs>()).ok()?;
    let sampled = unsafe { libc::getfsstat(mounts.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    // a full buffer may have truncated mounts added since the count call.
    if sampled <= 0 || sampled as usize >= mounts.len() {
        return None;
    }
    let home = std::env::var_os("HOME")?;
    let home_stat = statfs_at(Path::new(&home))?;
    let home_device = macos_device(&home_stat)?;
    let mut result = Vec::new();
    for stat in &mounts[..sampled as usize] {
        if stat.f_flags & libc::MNT_LOCAL as u32 == 0 {
            continue;
        }
        let device = macos_device(stat)?;
        if !device.1.starts_with("/dev/") {
            continue;
        }
        // hidden support volumes and read-only system/image mounts are not user
        // storage. home remains visible even when marked with special flags.
        if stat.f_flags & (libc::MNT_DONTBROWSE | libc::MNT_RDONLY) as u32 != 0
            && device != home_device
        {
            continue;
        }
        result.push((
            mount_text(&stat.f_mntonname)?.to_owned(),
            macos_identity(device),
        ));
    }
    Some(result)
}

#[cfg(target_os = "linux")]
fn filesystem_identity(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    Some(format!("linux:{}", std::fs::metadata(path).ok()?.dev()))
}

#[cfg(target_os = "linux")]
fn mount_path(value: &str) -> Option<String> {
    let mut result = Vec::new();
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'\\' {
            let a = bytes.next()?;
            let b = bytes.next()?;
            let c = bytes.next()?;
            if !(b'0'..=b'3').contains(&a)
                || !(b'0'..=b'7').contains(&b)
                || !(b'0'..=b'7').contains(&c)
            {
                return None;
            }
            result.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
        } else {
            result.push(byte);
        }
    }
    String::from_utf8(result).ok()
}

#[cfg(target_os = "linux")]
fn mounted_filesystems() -> Option<Vec<(String, String)>> {
    use std::io::Read;
    // mountinfo includes bind roots and kernel device numbers, unlike /etc/mtab.
    let mut text = String::new();
    std::fs::File::open("/proc/self/mountinfo")
        .ok()?
        .take(1024 * 1024 + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() > 1024 * 1024 {
        return None;
    }
    let mut result = Vec::new();
    for line in text.lines() {
        let (left, right) = line.split_once(" - ")?;
        let fields: Vec<_> = left.split_whitespace().collect();
        let filesystem: Vec<_> = right.split_whitespace().collect();
        // local storage uses device sources, or pool names for zfs datasets.
        // proc, sysfs, tmpfs, overlay and network sources are excluded.
        if !filesystem.get(1)?.starts_with("/dev/") && *filesystem.first()? != "zfs" {
            continue;
        }
        let (major, minor) = fields.get(2)?.split_once(':')?;
        let device = libc::makedev(major.parse().ok()?, minor.parse().ok()?);
        result.push((mount_path(fields.get(4)?)?, format!("linux:{device}")));
    }
    Some(result)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn mounted_filesystems() -> Option<Vec<(String, String)>> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn filesystem_identity(_path: &Path) -> Option<String> {
    None
}

#[cfg(not(unix))]
pub fn capacity_at(_path: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_named_by_the_mount_that_holds_it() {
        let mounts = || {
            [
                ("/", "root"),
                ("/srv/cow", "cow"),
                ("/home/ubuntu/runner-28/_work", "cow"),
            ]
            .map(|(mount, id)| (mount.to_string(), id.to_string()))
            .to_vec()
        };
        let named = |path: &str| {
            let mount = containing_mount(Path::new(path), "cow", mounts())?;
            Some(mount.to_string_lossy().into_owned())
        };
        assert_eq!(named("/srv/cow/runner-work/5").as_deref(), Some("/srv/cow"));
        assert_eq!(
            named("/home/ubuntu/runner-28/_work/repo").as_deref(),
            Some("/home/ubuntu/runner-28/_work")
        );
        assert_eq!(named("/srv/cow-other"), None);
    }
}
