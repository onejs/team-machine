#![allow(clippy::disallowed_methods)] // see clippy.toml
use std::env;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "build-support/zig_resolve.rs"]
mod zig_resolve;

const NATIVE_ARTIFACT_CACHE_ENV: &str = "TM_ZIG_ARTIFACT_CACHE_DIR";
const NATIVE_ARTIFACT_CACHE_SCHEMA: &str = "v2";
const NATIVE_FORCE_BUILD_ENV: &str = "TM_NATIVE_FORCE_BUILD";
const PREBUILT_MANIFEST_PATH: &str = "vendor/native-libs.tsv";

fn embed_web_assets(out_dir: &Path) {
    println!("cargo:rerun-if-env-changed=TM_WEB_ASSETS");
    let mut entries = Vec::new();
    if let Some(root) = env::var_os("TM_WEB_ASSETS") {
        let root = PathBuf::from(root).canonicalize().expect("find web build");
        assert!(
            root.join("index.html").is_file(),
            "{} is missing index.html",
            root.display()
        );
        let mut directories = vec![root.clone()];
        while let Some(directory) = directories.pop() {
            println!("cargo:rerun-if-changed={}", directory.display());
            for entry in directory.read_dir().expect("read web assets") {
                let entry = entry.expect("read web asset");
                let kind = entry.file_type().expect("inspect web asset");
                let path = entry.path();
                if kind.is_dir() && entry.file_name() != ".vite" {
                    directories.push(path);
                } else if kind.is_file()
                    && path.extension() != Some(OsStr::new("map"))
                    && !is_encoded_sibling(&path)
                {
                    println!("cargo:rerun-if-changed={}", path.display());
                    let relative = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_str()
                        .expect("UTF-8 asset path");
                    let file = path.to_str().expect("UTF-8 asset path");
                    let mut hasher = std::hash::DefaultHasher::new();
                    std::hash::Hash::hash(
                        &std::fs::read(&path).expect("read web asset"),
                        &mut hasher,
                    );
                    let encoded = |suffix: &str| {
                        let sibling = format!("{file}.{suffix}");
                        if Path::new(&sibling).is_file() {
                            println!("cargo:rerun-if-changed={sibling}");
                            format!("Some(include_bytes!({sibling:?}))")
                        } else {
                            "None".to_owned()
                        }
                    };
                    entries.push((relative.to_owned(), format!(
                        "Asset {{ path: {relative:?}, body: include_bytes!({file:?}), brotli: {}, gzip: {}, etag: \"{:016x}\" }},",
                        encoded("br"),
                        encoded("gz"),
                        std::hash::Hasher::finish(&hasher),
                    )));
                }
            }
        }
        entries.sort_unstable();
    }
    let entries: Vec<_> = entries.into_iter().map(|(_, entry)| entry).collect();
    std::fs::write(
        out_dir.join("web_assets.rs"),
        format!("&[{}]", entries.join("\n")),
    )
    .expect("write embedded web asset manifest");
}

// the web build writes <file>.br and <file>.gz beside each file worth compressing
fn is_encoded_sibling(path: &Path) -> bool {
    matches!(path.extension().and_then(OsStr::to_str), Some("br" | "gz"))
        && path.with_extension("").is_file()
}

// the `team-machine` package and the default tree it ships, laid out as the
// node_modules/team-machine directory every tree resolves its imports from.
fn embed_default_tree(manifest_dir: &str, out_dir: &Path) {
    let manifest = Path::new(manifest_dir);
    let package = "node_modules/team-machine";
    let mut entries = Vec::new();
    let mut add = |relative: String, path: &Path| {
        println!("cargo:rerun-if-changed={}", path.display());
        entries.push(format!(
            "({relative:?}, include_str!({:?})),",
            path.to_str().expect("UTF-8 tree path")
        ));
    };
    let walk = |root: &Path, add: &mut dyn FnMut(String, &Path)| {
        let mut directories = vec![root.to_path_buf()];
        while let Some(directory) = directories.pop() {
            println!("cargo:rerun-if-changed={}", directory.display());
            for entry in directory.read_dir().expect("read default tree") {
                let entry = entry.expect("read default tree entry");
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('.') || name == "node_modules" || name.ends_with(".test.ts") {
                    continue;
                }
                let kind = entry.file_type().expect("inspect default tree entry");
                let path = entry.path();
                let embedded = matches!(
                    path.extension().and_then(OsStr::to_str),
                    Some("ts" | "md" | "json")
                ) && name != "tsconfig.json";
                if kind.is_dir() {
                    directories.push(path);
                } else if kind.is_file() && embedded {
                    let relative = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .expect("UTF-8 tree path")
                        .replace('\\', "/");
                    add(relative, &path);
                }
            }
        }
    };
    let source = manifest.join("packages/team-machine");
    add(
        format!("{package}/package.json"),
        &source.join("package.json"),
    );
    walk(&source.join("src"), &mut |relative, path| {
        if relative != "client.ts" {
            add(format!("{package}/src/{relative}"), path);
        }
    });
    walk(&source.join("providers"), &mut |relative, path| {
        add(format!("{package}/providers/{relative}"), path)
    });
    add(
        format!("{package}/src/client.ts"),
        &manifest.join("packages/client/src/index.ts"),
    );
    walk(&manifest.join("config"), &mut |relative, path| {
        add(format!("{package}/defaults/{relative}"), path)
    });
    entries.sort_unstable();
    std::fs::write(
        out_dir.join("default_tree.rs"),
        format!("&[{}]", entries.join("\n")),
    )
    .expect("write embedded default tree manifest");
}

fn git(manifest_dir: &str, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(manifest_dir)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(text.trim().to_string())
}

// zig build otherwise takes every core; hold it to the jobs cargo granted.
fn zig_jobs() -> String {
    format!("-j{}", env::var("NUM_JOBS").expect("NUM_JOBS"))
}

/// The zig version this build requires, read from the vendored
/// `build.zig.zon`. That file is the one place the requirement is stated, and
/// `build.zig` already asserts it, so parsing it here keeps the two in step
/// instead of pinning the same number twice.
fn required_zig_version(source_dir: &Path) -> String {
    let manifest = source_dir.join("build.zig.zon");
    let text = std::fs::read_to_string(&manifest)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", manifest.display()));
    text.lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix(".minimum_zig_version")?;
            let value = rest.split('"').nth(1)?;
            Some(value.to_string())
        })
        .unwrap_or_else(|| {
            panic!(
                "{} does not declare .minimum_zig_version",
                manifest.display()
            )
        })
}

/// the pinned compiler to invoke: a version-matching zig outside the mise
/// shims, else mise's install of that exact version, else bare `zig` and the
/// mismatch refusal below. mise.toml pins several zig versions and its shim
/// only dispatches the first, so the install dir is the one place the others live.
fn zig_program(required: &str) -> PathBuf {
    let path = env::var_os("PATH").unwrap_or_default();
    let home = env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    let shims = home.as_deref().map(zig_resolve::mise_shims_dir);
    zig_resolve::resolve_zig(required, &path, shims.as_deref())
        .or_else(|| {
            home.map(|home| {
                home.join(".local/share/mise/installs/zig")
                    .join(required)
                    .join("zig")
            })
            .filter(|zig| zig.is_file())
        })
        .unwrap_or_else(|| PathBuf::from("zig"))
}

/// Fail before invoking zig when the zig on PATH is not the required version.
///
/// The version is exact, not a floor. A daemon deployment's artifact key hashes
/// the zig version, so a machine on a different zig computes a different key and
/// rebuilds a commit the rest of the fleet already built. It also just breaks:
/// ci-64 picked up zig 0.16.0 and `build.zig` aborted deep inside a zig build
/// with an error nobody could place.
fn require_zig_version(source_dir: &Path) -> PathBuf {
    let required = required_zig_version(source_dir);
    let program = zig_program(&required);
    let found = Command::new(&program)
        .arg("version")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default();
    if found == required {
        return program;
    }
    let zig_path = program
        .is_absolute()
        .then(|| program.display().to_string())
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| {
            Command::new("sh")
                .args(["-c", "command -v zig"])
                .output()
                .ok()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| "not on PATH".to_string())
        });
    panic!(
        "this build requires zig {required}, but `zig` on PATH is {} ({zig_path}). \
         Install zig {required} and add its bin directory to PATH. The version is declared by {}.",
        if found.is_empty() {
            "unavailable".to_string()
        } else {
            found.as_str().to_string()
        },
        source_dir.join("build.zig.zon").display(),
    );
}

fn zig_target() -> String {
    match env::var("TARGET").as_deref() {
        Ok("aarch64-apple-darwin") => "aarch64-macos.11.0".to_string(),
        Ok("x86_64-apple-darwin") => "x86_64-macos.11.0".to_string(),
        Ok("x86_64-unknown-linux-gnu") => "x86_64-linux-gnu".to_string(),
        Ok("aarch64-unknown-linux-gnu") => "aarch64-linux-gnu".to_string(),
        Ok(target) => panic!("unsupported Team Machine Zig target {target}"),
        Err(err) => panic!("Cargo did not provide TARGET to build.rs: {err}"),
    }
}

fn command_stdout(program: impl AsRef<OsStr>, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default()
}

fn use_configured_zig_global_cache(command: &mut Command) {
    println!("cargo:rerun-if-env-changed=TM_ZIG_GLOBAL_CACHE_DIR");
    if let Some(path) = env::var_os("TM_ZIG_GLOBAL_CACHE_DIR").filter(|path| !path.is_empty()) {
        command.env("ZIG_GLOBAL_CACHE_DIR", path);
    }
}

/// Zig verifies and caches every package it fetches, so rerunning after a
/// flaky download (504s and dropped connections from deps.files.ghostty.org on
/// a cold runner) resumes with only the missing packages left to fetch.
fn run_zig_build(command: &mut Command) -> std::io::Result<std::process::ExitStatus> {
    let mut status = command.status()?;
    for _ in 1..ZIG_BUILD_ATTEMPTS {
        if status.success() {
            break;
        }
        status = command.status()?;
    }
    Ok(status)
}

const ZIG_BUILD_ATTEMPTS: u32 = 4;

fn git_path_is_clean(manifest_dir: &str, path: &str) -> bool {
    let tracked_clean = Command::new("git")
        .current_dir(manifest_dir)
        .args(["diff", "--quiet", "HEAD", "--", path])
        .status()
        .is_ok_and(|status| status.success());
    let untracked = git(
        manifest_dir,
        &["ls-files", "--others", "--exclude-standard", "--", path],
    );
    tracked_clean && untracked.is_some_and(|paths| paths.is_empty())
}

fn git_hash_object(manifest_dir: &str, bytes: &[u8]) -> Option<String> {
    let mut child = Command::new("git")
        .current_dir(manifest_dir)
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(bytes).ok()?;
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|hash| hash.trim().to_string())
        .filter(|hash| !hash.is_empty())
}

fn native_artifact_cache_path(
    manifest_dir: &str,
    vendor_path: &str,
    artifact_name: &str,
    recipe: &str,
    zig: &Path,
) -> Option<(PathBuf, String)> {
    println!("cargo:rerun-if-env-changed={NATIVE_ARTIFACT_CACHE_ENV}");
    let root = env::var_os(NATIVE_ARTIFACT_CACHE_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())?;
    if !git_path_is_clean(manifest_dir, vendor_path) {
        println!(
            "cargo:warning=Team Machine native cache bypassed for {artifact_name}: {vendor_path} is dirty"
        );
        return None;
    }
    let tree = git(manifest_dir, &["rev-parse", &format!("HEAD:{vendor_path}")])?;
    let descriptor = format!(
        "schema={NATIVE_ARTIFACT_CACHE_SCHEMA}\nartifact={artifact_name}\ntree={tree}\nrecipe={recipe}\ntarget={}\nzig={}\nxcode={}\nsdk_version={}\nsdk_build={}\n",
        zig_target(),
        command_stdout(zig, &["version"]),
        command_stdout("xcodebuild", &["-version"]),
        command_stdout("xcrun", &["--sdk", "macosx", "--show-sdk-version"]),
        command_stdout("xcrun", &["--sdk", "macosx", "--show-sdk-build-version"]),
    );
    let key = git_hash_object(manifest_dir, descriptor.as_bytes())?;
    Some((
        root.join(NATIVE_ARTIFACT_CACHE_SCHEMA)
            .join(artifact_name)
            .join(format!("{key}.a")),
        key,
    ))
}

fn restore_native_artifact(cache_path: &Path, destination: &Path, name: &str, key: &str) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(cache_path) else {
        return false;
    };
    if !metadata.file_type().is_file() {
        panic!(
            "native artifact cache entry is not a regular file: {}",
            cache_path.display()
        );
    }
    std::fs::copy(cache_path, destination).unwrap_or_else(|err| {
        panic!(
            "restore native artifact {} to {}: {err}",
            cache_path.display(),
            destination.display()
        )
    });
    println!("cargo:warning=Team Machine native cache hit: {name} {key}");
    true
}

fn publish_native_artifact(source: &Path, cache_path: &Path, name: &str, key: &str) {
    let parent = cache_path
        .parent()
        .unwrap_or_else(|| panic!("native cache entry has no parent: {}", cache_path.display()));
    std::fs::create_dir_all(parent)
        .unwrap_or_else(|err| panic!("create native cache {}: {err}", parent.display()));
    if let Ok(metadata) = std::fs::symlink_metadata(cache_path) {
        if !metadata.file_type().is_file() {
            panic!(
                "native artifact cache entry is not a regular file: {}",
                cache_path.display()
            );
        }
        return;
    }
    let temporary = parent.join(format!(".{key}.{}.tmp", std::process::id()));
    std::fs::copy(source, &temporary).unwrap_or_else(|err| {
        panic!(
            "stage native artifact {} at {}: {err}",
            source.display(),
            temporary.display()
        )
    });
    std::fs::File::open(&temporary)
        .and_then(|file| file.sync_all())
        .unwrap_or_else(|err| panic!("sync native artifact {}: {err}", temporary.display()));
    std::fs::rename(&temporary, cache_path).unwrap_or_else(|err| {
        panic!(
            "publish native artifact {} at {}: {err}",
            temporary.display(),
            cache_path.display()
        )
    });
    println!("cargo:warning=Team Machine native cache stored: {name} {key}");
}

fn source_scoped_zig_cache(
    manifest_dir: &str,
    out_dir: &Path,
    source_dir: &Path,
    name: &str,
) -> PathBuf {
    // zig manifests retain absolute imported paths, so shared cargo outputs
    // must not reuse a local zig cache across different source roots.
    let root = source_dir
        .canonicalize()
        .unwrap_or_else(|err| panic!("resolve native source {}: {err}", source_dir.display()));
    let key = git_hash_object(manifest_dir, root.as_os_str().as_encoded_bytes())
        .expect("hash native source root");
    out_dir.join(format!("{name}-zig-cache")).join(key)
}

struct PrebuiltSpec {
    repo: String,
    tag: String,
    asset: String,
    sha256: String,
}

fn lookup_prebuilt_spec(manifest_dir: &str, lib: &str, target: &str) -> Option<PrebuiltSpec> {
    let manifest = Path::new(manifest_dir).join(PREBUILT_MANIFEST_PATH);
    let text = std::fs::read_to_string(&manifest).ok()?;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 6 && cols[0] == lib && cols[1] == target {
            return Some(PrebuiltSpec {
                repo: cols[2].to_string(),
                tag: cols[3].to_string(),
                asset: cols[4].to_string(),
                sha256: cols[5].to_ascii_lowercase(),
            });
        }
    }
    None
}

fn sha256_file(path: &Path) -> Option<String> {
    for (program, args) in [
        ("sha256sum", vec![path.as_os_str()]),
        (
            "shasum",
            vec![OsStr::new("-a"), OsStr::new("256"), path.as_os_str()],
        ),
    ] {
        if let Ok(output) = Command::new(program).args(&args).output()
            && output.status.success()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(hex) = text.split_whitespace().next()
                && hex.len() == 64
            {
                return Some(hex.to_ascii_lowercase());
            }
        }
    }
    None
}

fn prebuilt_cache_root() -> Option<PathBuf> {
    if let Some(root) = env::var_os(NATIVE_ARTIFACT_CACHE_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    {
        return Some(root.join("prebuilt"));
    }
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".cache/team-machine-native/prebuilt"))
}

fn download_prebuilt_gz(spec: &PrebuiltSpec, dest_gz: &Path) -> Result<(), String> {
    let gh_status = Command::new("gh")
        .args([
            "release",
            "download",
            &spec.tag,
            "--repo",
            &spec.repo,
            "--pattern",
            &spec.asset,
            "--output",
        ])
        .arg(dest_gz)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    if let Ok(out) = gh_status
        && out.status.success()
        && dest_gz.is_file()
    {
        return Ok(());
    }

    let url = format!(
        "https://github.com/{}/releases/download/{}/{}",
        spec.repo, spec.tag, spec.asset
    );
    let mut curl = Command::new("curl");
    curl.args(["-fsSL", "--retry", "3", "--max-time", "120"]);
    if let Some(token) = env::var("GH_TOKEN")
        .ok()
        .or_else(|| env::var("GITHUB_TOKEN").ok())
        .filter(|t| !t.trim().is_empty())
    {
        curl.arg("-H").arg(format!("Authorization: Bearer {token}"));
    }
    let output = curl
        .arg(&url)
        .arg("-o")
        .arg(dest_gz)
        .output()
        .map_err(|err| format!("run curl for {url}: {err}"))?;
    if output.status.success() && dest_gz.is_file() {
        return Ok(());
    }
    Err(format!(
        "could not download prebuilt {} ({}) from {}: {}",
        spec.asset,
        spec.tag,
        url,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn restore_prebuilt_native_artifact(
    manifest_dir: &str,
    artifact_name: &str,
    destination: &Path,
) -> bool {
    println!("cargo:rerun-if-changed={PREBUILT_MANIFEST_PATH}");
    println!("cargo:rerun-if-env-changed={NATIVE_FORCE_BUILD_ENV}");
    println!("cargo:rerun-if-env-changed={NATIVE_ARTIFACT_CACHE_ENV}");
    if env::var(NATIVE_FORCE_BUILD_ENV).as_deref() == Ok("1") {
        return false;
    }
    let Ok(target) = env::var("TARGET") else {
        return false;
    };
    let Some(spec) = lookup_prebuilt_spec(manifest_dir, artifact_name, &target) else {
        return false;
    };
    let cache_dir = prebuilt_cache_root().unwrap_or_else(|| {
        destination
            .parent()
            .expect("destination has parent")
            .join("prebuilt-cache")
    });
    let cache_path = cache_dir.join(format!("{artifact_name}-{target}-{}.a", spec.sha256));
    if cache_path.is_file() && sha256_file(&cache_path).as_deref() == Some(spec.sha256.as_str()) {
        std::fs::copy(&cache_path, destination).unwrap_or_else(|err| {
            panic!(
                "copy cached prebuilt {} to {}: {err}",
                cache_path.display(),
                destination.display()
            )
        });
        println!("cargo:warning=Team Machine prebuilt native hit: {artifact_name} {target}");
        return true;
    }

    std::fs::create_dir_all(&cache_dir).unwrap_or_else(|err| {
        panic!(
            "create prebuilt native cache {}: {err}",
            cache_dir.display()
        )
    });
    let pid = std::process::id();
    let tmp_gz = cache_dir.join(format!(".{artifact_name}-{target}.{pid}.a.gz.tmp"));
    let tmp_a = cache_dir.join(format!(".{artifact_name}-{target}.{pid}.a.tmp"));
    let _ = std::fs::remove_file(&tmp_gz);
    let _ = std::fs::remove_file(&tmp_a);

    if let Err(err) = download_prebuilt_gz(&spec, &tmp_gz) {
        let _ = std::fs::remove_file(&tmp_gz);
        panic!(
            "{err}. Rebuild the archive with `bun scripts/build/build-native-libs.ts` (needs Zig)."
        );
    }

    let decompressed = std::fs::File::create(&tmp_a)
        .unwrap_or_else(|err| panic!("create {}: {err}", tmp_a.display()));
    let status = Command::new("gzip")
        .args(["-dc"])
        .arg(&tmp_gz)
        .stdout(Stdio::from(decompressed))
        .status()
        .unwrap_or_else(|err| panic!("decompress {}: {err}", tmp_gz.display()));
    let _ = std::fs::remove_file(&tmp_gz);
    assert!(
        status.success(),
        "gzip -dc failed for prebuilt {artifact_name} ({target})"
    );

    let actual = sha256_file(&tmp_a).expect("compute sha256 of prebuilt archive");
    if actual != spec.sha256 {
        let _ = std::fs::remove_file(&tmp_a);
        panic!(
            "prebuilt {artifact_name} ({target}) sha256 mismatch: expected {}, got {actual}",
            spec.sha256
        );
    }
    std::fs::rename(&tmp_a, &cache_path).unwrap_or_else(|err| {
        panic!(
            "store prebuilt archive {} at {}: {err}",
            tmp_a.display(),
            cache_path.display()
        )
    });
    std::fs::copy(&cache_path, destination).unwrap_or_else(|err| {
        panic!(
            "copy prebuilt {} to {}: {err}",
            cache_path.display(),
            destination.display()
        )
    });
    println!("cargo:warning=Team Machine prebuilt native fetched: {artifact_name} {target}");
    true
}

fn build_ghostty_vt(manifest_dir: &str) {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let linked = out_dir.join("libghostty-vt.a");
    if restore_prebuilt_native_artifact(manifest_dir, "ghostty-vt", &linked) {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=ghostty-vt");
        return;
    }
    let source_dir = Path::new(manifest_dir).join("vendor/libghostty-vt/source");
    if !source_dir.join("build.zig").exists() {
        panic!(
            "libghostty-vt source missing at {}; rebuild the prebuilt archive with `bun scripts/build/build-native-libs.ts`, which fetches the pinned upstream",
            source_dir.display()
        );
    }
    let zig = require_zig_version(&source_dir);

    println!("cargo:rerun-if-changed=vendor/libghostty-vt/VENDOR.md");
    println!("cargo:rerun-if-changed=vendor/libghostty-vt/VERSION");
    println!("cargo:rerun-if-changed=vendor/libghostty-vt/patches");
    println!("cargo:rerun-if-changed=vendor/libghostty-vt/source/build.zig");
    println!("cargo:rerun-if-changed=vendor/libghostty-vt/source/build.zig.zon");
    println!("cargo:rerun-if-changed=vendor/libghostty-vt/source/include");
    println!("cargo:rerun-if-changed=vendor/libghostty-vt/source/pkg");
    println!("cargo:rerun-if-changed=vendor/libghostty-vt/source/src");
    println!("cargo:rerun-if-changed=vendor/libghostty-vt/source/vendor");
    let shared_cache = native_artifact_cache_path(
        manifest_dir,
        "vendor/libghostty-vt",
        "ghostty-vt",
        "emit-lib-vt=true;emit-xcframework=false;sentry=false;optimize=ReleaseFast;archive=without-compiler-rt",
        &zig,
    );
    if let Some((cache_path, key)) = &shared_cache
        && restore_native_artifact(cache_path, &linked, "ghostty-vt", key)
    {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=ghostty-vt");
        return;
    }
    let prefix = out_dir.join("ghostty-vt-install");
    let local_cache = source_scoped_zig_cache(manifest_dir, &out_dir, &source_dir, "ghostty-vt");

    let mut command = Command::new(&zig);
    command
        .current_dir(&source_dir)
        .arg("build")
        .arg(zig_jobs())
        .arg("-Demit-lib-vt=true")
        .arg("-Demit-xcframework=false")
        .arg("-Dsentry=false")
        .arg("-Doptimize=ReleaseFast")
        .arg(format!("-Dtarget={}", zig_target()))
        .arg("--summary")
        .arg("failures")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--cache-dir")
        .arg(&local_cache);
    use_configured_zig_global_cache(&mut command);
    let status = run_zig_build(&mut command)
        .unwrap_or_else(|err| panic!("failed to run zig for libghostty-vt: {err}"));
    if !status.success() {
        panic!("zig build for vendored libghostty-vt failed with {status}");
    }

    let built = prefix.join("lib/libghostty-vt.a");
    if !built.exists() {
        panic!("zig build did not produce {}", built.display());
    }
    std::fs::copy(&built, &linked).unwrap_or_else(|err| {
        panic!(
            "failed to copy {} to {}: {err}",
            built.display(),
            linked.display()
        )
    });
    // fx supplies the newer compiler runtime for both static Zig libraries.
    let removed = Command::new("ar")
        .arg("-d")
        .arg(&linked)
        .arg("compiler_rt.o")
        .status()
        .expect("remove Ghostty's compiler runtime from its archive");
    assert!(
        removed.success(),
        "ar could not remove Ghostty's compiler runtime"
    );
    if let Some((cache_path, key)) = &shared_cache {
        publish_native_artifact(&linked, cache_path, "ghostty-vt", key);
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
}

fn build_fx_core(manifest_dir: &str) {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let linked = out_dir.join("libfx-core.a");
    if restore_prebuilt_native_artifact(manifest_dir, "fx-core", &linked) {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=fx-core");
        return;
    }
    let source_dir = Path::new(manifest_dir).join("vendor/fx-core/source");
    if !source_dir.join("build.zig").exists() {
        panic!(
            "fx core source missing at {}; rebuild the prebuilt archive with `bun scripts/build/build-native-libs.ts`, which fetches the pinned upstream",
            source_dir.display()
        );
    }
    let zig = require_zig_version(&source_dir);

    println!("cargo:rerun-if-changed=vendor/fx-core/VENDOR.md");
    println!("cargo:rerun-if-changed=vendor/fx-core/patches");
    println!("cargo:rerun-if-changed=vendor/fx-core/source/build.zig");
    println!("cargo:rerun-if-changed=vendor/fx-core/source/build.zig.zon");
    println!("cargo:rerun-if-changed=vendor/fx-core/source/LICENSE");
    println!("cargo:rerun-if-changed=vendor/fx-core/source/THIRD_PARTY_NOTICES.md");
    println!("cargo:rerun-if-changed=vendor/fx-core/source/src");
    let shared_cache = native_artifact_cache_path(
        manifest_dir,
        "vendor/fx-core",
        "fx-core",
        "step=libfx-capi;capi=true;optimize=ReleaseSafe;archive=apple-libtool-repack-v1",
        &zig,
    );
    if let Some((cache_path, key)) = &shared_cache
        && restore_native_artifact(cache_path, &linked, "fx-core", key)
    {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=fx-core");
        return;
    }
    let prefix = out_dir.join("fx-core-install");
    let local_cache = source_scoped_zig_cache(manifest_dir, &out_dir, &source_dir, "fx-core");

    let mut command = Command::new(&zig);
    command
        .current_dir(&source_dir)
        .arg("build")
        .arg(zig_jobs())
        .arg("libfx-capi")
        .arg("-Dcapi=true")
        .arg("-Doptimize=ReleaseSafe")
        .arg(format!("-Dtarget={}", zig_target()))
        .arg("--summary")
        .arg("failures")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--cache-dir")
        .arg(&local_cache);
    use_configured_zig_global_cache(&mut command);
    let status = run_zig_build(&mut command)
        .unwrap_or_else(|err| panic!("failed to run zig for fx core: {err}"));
    if !status.success() {
        panic!("zig build for vendored fx core failed with {status}");
    }

    let built = prefix.join("lib/libfx-core.a");
    if !built.exists() {
        panic!("zig build did not produce {}", built.display());
    }
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => repack_zig_archive(&built, &linked, &out_dir),
        Ok("linux") => {
            std::fs::copy(&built, &linked).unwrap_or_else(|err| {
                panic!("copy {} to {}: {err}", built.display(), linked.display())
            });
        }
        target => panic!("unsupported Team Machine archive target {target:?}"),
    }
    if let Some((cache_path, key)) = &shared_cache {
        publish_native_artifact(&linked, cache_path, "fx-core", key);
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=fx-core");
}

/// Zig 0.16 can emit a Darwin archive whose large Mach-O member begins at an
/// offset Apple ld rejects as not 8-byte aligned. Extracting and recreating the
/// archive through Apple's libtool preserves the objects and normalizes member
/// alignment. Keep this at the build boundary rather than altering fx code.
fn repack_zig_archive(source: &Path, destination: &Path, out_dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let object_dir = out_dir.join("fx-core-repack");
    if object_dir.exists() {
        std::fs::remove_dir_all(&object_dir)
            .unwrap_or_else(|err| panic!("remove {}: {err}", object_dir.display()));
    }
    std::fs::create_dir(&object_dir)
        .unwrap_or_else(|err| panic!("create {}: {err}", object_dir.display()));
    let extract = Command::new("ar")
        .current_dir(&object_dir)
        .arg("-x")
        .arg(source)
        .status()
        .unwrap_or_else(|err| panic!("extract {}: {err}", source.display()));
    if !extract.success() {
        panic!("ar could not extract {}: {extract}", source.display());
    }

    let mut objects = std::fs::read_dir(&object_dir)
        .unwrap_or_else(|err| panic!("read {}: {err}", object_dir.display()))
        .map(|entry| entry.expect("read fx archive member").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "o"))
        .collect::<Vec<_>>();
    objects.sort();
    if objects.is_empty() {
        panic!("{} contained no object members", source.display());
    }
    for object in &objects {
        let mut permissions = std::fs::metadata(object)
            .unwrap_or_else(|err| panic!("stat {}: {err}", object.display()))
            .permissions();
        permissions.set_mode(0o644);
        std::fs::set_permissions(object, permissions)
            .unwrap_or_else(|err| panic!("chmod {}: {err}", object.display()));
    }

    if destination.exists() {
        std::fs::remove_file(destination)
            .unwrap_or_else(|err| panic!("remove {}: {err}", destination.display()));
    }

    let mut command = Command::new("libtool");
    command.arg("-static").arg("-o").arg(destination);
    command.args(&objects);
    let repack = command
        .status()
        .unwrap_or_else(|err| panic!("repack {}: {err}", source.display()));
    if !repack.success() {
        panic!("libtool could not repack {}: {repack}", source.display());
    }

    // extracted symbol tables can have mode 0000 and prevent copying the build tree.
    std::fs::remove_dir_all(&object_dir)
        .unwrap_or_else(|err| panic!("remove {}: {err}", object_dir.display()));
}

fn build_touchid(manifest_dir: &str) {
    let target = env::var("TARGET").unwrap_or_default();
    if !target.contains("darwin") && !target.contains("apple") {
        return;
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let src = Path::new(manifest_dir)
        .join("src")
        .join("native")
        .join("touchid.m");
    if !src.exists() {
        return;
    }
    println!("cargo:rerun-if-changed={}", src.display());
    let obj = out_dir.join("touchid.o");
    let lib = out_dir.join("libtouchid.a");

    let status = Command::new("clang")
        .args(["-c", "-fobjc-arc", "-O2"])
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .status()
        .expect("clang compilation of touchid.m failed");
    if !status.success() {
        panic!("clang failed to compile touchid.m");
    }

    let group_src = Path::new(manifest_dir).join("src/native/process_group.c");
    println!("cargo:rerun-if-changed={}", group_src.display());
    let group_obj = out_dir.join("process_group.o");
    let status = Command::new("clang")
        .args(["-c", "-O2"])
        .arg(&group_src)
        .arg("-o")
        .arg(&group_obj)
        .status()
        .expect("clang compilation of process_group.c failed");
    assert!(status.success(), "clang failed to compile process_group.c");

    let ar_status = Command::new("ar")
        .args(["rcs"])
        .arg(&lib)
        .arg(&obj)
        .arg(&group_obj)
        .status()
        .expect("ar failed to create libtouchid.a");
    if !ar_status.success() {
        panic!("ar failed to create libtouchid.a");
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=touchid");
    println!("cargo:rustc-link-lib=framework=LocalAuthentication");
    println!("cargo:rustc-link-lib=framework=Foundation");
}

fn main() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    embed_web_assets(&out_dir);
    for name in ["TM_RELEASE_TAG", "TM_RELAY_RUNTIME"] {
        println!("cargo:rerun-if-env-changed={name}");
        if let Ok(value) = env::var(name) {
            println!("cargo:rustc-env={name}={value}");
        }
    }
    let relay = out_dir.join("release-writer.js");
    match env::var_os("TM_RELAY_RUNTIME") {
        Some(path) => {
            let path = PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", path.display());
            std::fs::copy(path, relay).expect("stage embedded relay writer");
        }
        None => std::fs::write(relay, b"").expect("write empty relay writer"),
    }
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    embed_default_tree(&manifest_dir, &out_dir);

    build_ghostty_vt(&manifest_dir);
    build_fx_core(&manifest_dir);
    build_touchid(&manifest_dir);

    println!("cargo:rerun-if-changed=build-support/zig_resolve.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=Cargo.lock");
}
