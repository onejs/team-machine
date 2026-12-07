//! small home-relative prompt inputs carried with a remote launch.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

const MAX_FILES: usize = 8;
const MAX_FILE_BYTES: usize = 256 * 1024;
pub(crate) const SPAWN_BODY_BYTES: usize = 4 * 1024 * 1024;
/// the target's refusal when it already holds different bytes at a carried
/// path. nothing has launched yet, so automatic placement tries another
/// machine on seeing it.
pub(crate) const CARRIED_FILE_DIFFERS: &str = "existing content differs";

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CarriedFile {
    pub relative_path: String,
    pub content_base64: String,
}

pub(crate) fn materialize_for_spawn(
    files: &[CarriedFile],
    request: &super::spawn::SpawnRequest,
) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let home = std::env::var_os("HOME").context("carried files need target HOME")?;
    let cwd = request
        .cwd
        .as_deref()
        .context("carried files need target cwd")?;
    materialize(
        files,
        Path::new(&home),
        &super::spawn::git_toplevel(cwd).unwrap_or_else(|_| cwd.to_path_buf()),
    )
}

fn prompt_paths(prompt: &str) -> Vec<(std::ops::Range<usize>, &str)> {
    static PATHS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?:^|[\s`(<\[=])(?:"(?P<double>(?:~/|/)[^"]+)"|'(?P<single>(?:~/|/)[^']+)'|(?P<plain>(?:~/|/)[^\s`"'<>\[\](){};,]+))"#,
        )
        .expect("prompt path pattern")
    });
    PATHS
        .captures_iter(prompt)
        .filter_map(|capture| {
            capture
                .name("double")
                .or_else(|| capture.name("single"))
                .or_else(|| capture.name("plain"))
        })
        .map(|path| {
            let reference = path.as_str().trim_end_matches(['.', ':', '!', '?']);
            (path.start()..path.start() + reference.len(), reference)
        })
        .collect()
}

/// Whether a home-relative prompt reference names an account credential rather
/// than a plain input. Credential bytes travel through the encrypted vault;
/// copying them as prompt inputs would overwrite the target's own login or
/// refuse on content mismatch. Only hidden config roots are treated as
/// credentials so a plain `~/myapp/auth.json` reference still carries. dotenv
/// secret files are credentials under any parent, hidden or not.
fn is_prompt_credential_path(relative: &str) -> bool {
    let file = relative.rsplit('/').next().unwrap_or(relative);
    if is_dotenv_secret_file(file) {
        return true;
    }
    let mut parts = relative.split('/');
    let first_hidden = parts
        .next()
        .is_some_and(|first| first.starts_with('.') && first.len() > 1);
    if !first_hidden {
        return false;
    }
    matches!(
        file,
        "auth.json"
            | ".credentials.json"
            | "credentials.json"
            | ".oauth-token"
            | "antigravity-oauth-token"
            | "onboarding.json"
    )
}

/// `.env`, `.env.local`, `.env.production`, `.env.example`, `prod.env` and the
/// like are all treated as holding secrets, whatever the suffix.
fn is_dotenv_secret_file(file: &str) -> bool {
    let file = file.to_ascii_lowercase();
    file == ".env" || file.starts_with(".env.") || file.ends_with(".env")
}

/// collect only on the caller, once placement has selected a peer. absolute
/// references become home-relative so the same prompt works with a different
/// target home. missing files and files outside this lane stay untouched.
pub(crate) fn collect(
    prompt: Option<&str>,
    home: &Path,
    project_root: &Path,
) -> Result<(Vec<CarriedFile>, Option<String>)> {
    let Some(prompt) = prompt else {
        return Ok((Vec::new(), None));
    };
    let home = home.canonicalize().context("resolve caller home")?;
    // explicit remote cwd can exist only on the peer; it excludes no local files.
    let project_root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let primary_root = crate::scope::project_root(&project_root);
    let state_root = crate::paths::state_dir()
        .ok()
        .and_then(|path| path.canonicalize().ok());
    let mut files = Vec::new();
    let mut seen = BTreeSet::new();
    let mut replacements = Vec::new();
    // account credentials travel through the encrypted vault, never as prompt
    // inputs: carrying a referenced auth file would overwrite the target's own
    // login or refuse on content mismatch (e.g. an unrelated grok auth carried
    // during a fixed muse launch). leave the reference rewritten so the prompt
    // still resolves under the target home, but do not copy the bytes.
    for (range, reference) in prompt_paths(prompt) {
        let path = reference
            .strip_prefix("~/")
            .map(|relative| home.join(relative))
            .unwrap_or_else(|| PathBuf::from(reference));
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if !path.is_file() || path.starts_with(&project_root) || path.starts_with(&primary_root) {
            continue;
        }
        let Ok(relative) = path.strip_prefix(&home) else {
            continue;
        };
        let relative = relative.to_str().context("prompt file path is not UTF-8")?;
        replacements.push((range, format!("~/{relative}")));
        // runtime state belongs to each machine, even when a brief names it.
        // canonical roots also exclude references through a home symlink.
        if state_root
            .as_ref()
            .is_some_and(|root| path.starts_with(root))
        {
            continue;
        }
        if is_prompt_credential_path(relative) {
            eprintln!(
                "note: {} not carried to the peer: account credentials stay on their own machine",
                path.display()
            );
            continue;
        }
        // other checkouts own their source too. inspect only this reference's
        // ancestors and leave its bytes on the caller, just like our checkout.
        if path.parent().is_some_and(crate::scope::in_git_project) {
            eprintln!(
                "note: {} not carried to the peer: checkout files stay on their own machine",
                path.display()
            );
            continue;
        }
        if !seen.insert(relative.to_string()) {
            continue;
        }
        // a brief names large files (a film, a binary) as references, not as
        // inputs to copy: leave those in the prose and launch anyway.
        if files.len() == MAX_FILES {
            eprintln!(
                "note: {} not carried to the peer: a remote launch carries at most {MAX_FILES} home files",
                path.display()
            );
            continue;
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)?
            .take((MAX_FILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .with_context(|| format!("read prompt file {}", path.display()))?;
        if bytes.len() > MAX_FILE_BYTES {
            eprintln!(
                "note: {} not carried to the peer: it exceeds 256KB",
                path.display()
            );
            continue;
        }
        files.push(CarriedFile {
            relative_path: relative.to_string(),
            content_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    // replace only extracted references, from the end to preserve offsets.
    let mut rewritten = prompt.to_string();
    for (range, replacement) in replacements.into_iter().rev() {
        rewritten.replace_range(range, &replacement);
    }
    Ok((files, Some(rewritten)))
}

/// validate the complete batch before writing. existing identical files make a
/// repeated launch safe; different content or an unregistered destination refuses.
/// a file whose destination is the target checkout is skipped, never written.
pub(crate) fn materialize(files: &[CarriedFile], home: &Path, project_root: &Path) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    if files.len() > MAX_FILES {
        bail!("remote launch carries more than {MAX_FILES} files");
    }
    let home = home.canonicalize().context("resolve target home")?;
    let project_root = project_root
        .canonicalize()
        .context("resolve target checkout")?;
    let primary_root = crate::scope::project_root(&project_root)
        .canonicalize()
        .context("resolve target primary checkout")?;
    let mut seen = BTreeSet::new();
    let mut prepared = Vec::new();
    for file in files {
        let relative = Path::new(&file.relative_path);
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            || !seen.insert(relative)
        {
            bail!(
                "invalid or duplicate carried file path: {}",
                file.relative_path
            );
        }
        if file.content_base64.len() > MAX_FILE_BYTES.div_ceil(3) * 4 {
            bail!("carried file {} exceeds 256KB", file.relative_path);
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&file.content_base64)
            .context("decode carried file")?;
        if bytes.len() > MAX_FILE_BYTES {
            bail!("carried file {} exceeds 256KB", file.relative_path);
        }
        let path = home.join(relative);
        if admit_destination(&path, &home, &project_root, &primary_root)?
            == Admission::InsideCheckout
        {
            note_inside_checkout(&path);
            continue;
        }
        if path.exists() {
            if !existing_content_matches(&path, &bytes)? {
                bail!(
                    "refusing to overwrite carried file {}: {CARRIED_FILE_DIFFERS}",
                    path.display()
                );
            }
            // identical input already there (possibly through an in-home
            // symlink like ~/example-app -> ~/example-app.old-move): nothing to write.
            continue;
        }
        prepared.push((path, bytes));
    }
    for (path, bytes) in prepared {
        let parent = path.parent().context("carried file parent")?;
        fs::create_dir_all(parent)?;
        // the first pass already skipped checkout paths; a parent that now
        // resolves into the checkout means the tree changed underneath us.
        if admit_destination(parent, &home, &project_root, &primary_root)?
            == Admission::InsideCheckout
        {
            bail!(
                "carried file is inside the target checkout: {}",
                path.display()
            );
        }
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        staged.write_all(&bytes)?;
        match staged.persist_noclobber(&path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::symlink_metadata(&path)?.file_type().is_symlink()
                    || !existing_content_matches(&path, &bytes)?
                {
                    bail!(
                        "refusing to overwrite carried file {}: {CARRIED_FILE_DIFFERS}",
                        path.display()
                    );
                }
            }
            Err(error) => return Err(error.error.into()),
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Admission {
    Writable,
    /// the destination is the target's own checkout. a brief that names a
    /// file there is pointing at the checkout's copy, which the caller cannot
    /// see (worktree and checkout paths differ per machine), so it is context
    /// rather than an input to carry and the checkout is never written.
    InsideCheckout,
}

fn note_inside_checkout(path: &Path) {
    eprintln!(
        "note: {} not carried: it is inside the target checkout, which a launch never writes",
        path.display()
    );
}

/// admit a carried destination by where it really lands: the deepest existing
/// ancestor, resolved through every symlink and filesystem alias, must stay
/// inside home or configured storage. a destination inside the target checkout
/// is reported, not admitted, so callers can leave it alone.
fn admit_destination(
    path: &Path,
    home: &Path,
    project_root: &Path,
    primary_root: &Path,
) -> Result<Admission> {
    let inside_checkout =
        |path: &Path| path.starts_with(project_root) || path.starts_with(primary_root);
    if inside_checkout(path) {
        return Ok(Admission::InsideCheckout);
    }
    // missing descendants still inherit an existing directory's case and
    // normalization aliases, so resolve the deepest ancestor the filesystem knows.
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(resolved) => {
                if inside_checkout(&resolved) {
                    return Ok(Admission::InsideCheckout);
                }
                if !resolved.starts_with(home) && !inside_registered_storage(&resolved)? {
                    bail!(
                        "carried file resolves outside the target home: {} -> {}",
                        path.display(),
                        resolved.display()
                    );
                }
                return Ok(Admission::Writable);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("resolve carried file ancestor"),
        }
    }
    bail!("carried file has no existing ancestor: {}", path.display());
}

/// external storage is admitted by the target's configuration, never by the
/// sender or a hardcoded volume name. canonical roots also prevent a nested
/// symlink from escaping the registered storage onto another filesystem.
fn inside_registered_storage(path: &Path) -> Result<bool> {
    let engine = crate::config_engine::runtime_global_engine()?;
    let mut roots = engine.projects.roots.clone();
    if let Ok(machine) = crate::machine::Machine::load_existing() {
        let policy = engine.machine_policy(machine.id(), machine.label());
        roots.extend(policy.heavy_data_dir);
        roots.extend(policy.worktree_root);
    }
    Ok(roots.into_iter().any(|root| {
        PathBuf::from(crate::paths::expand_home(&root.to_string_lossy()))
            .canonicalize()
            .is_ok_and(|root| path.starts_with(root))
    }))
}

fn existing_content_matches(path: &Path, bytes: &[u8]) -> Result<bool> {
    let input = fs::File::open(path)?;
    if !input.metadata()?.is_file() {
        return Ok(false);
    }
    let mut existing = Vec::new();
    input
        .take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut existing)?;
    Ok(existing == bytes)
}

/// Read-only preflight for the home-relative prompt references a federated
/// dry-run would carry: the same shape and target-checkout admission the real
/// launch's `materialize` enforces, without bytes, writes, or an existence
/// requirement (a missing file is created at launch; a differing one refuses
/// there). The dry-run caller collects the same `collect` set the launch
/// would carry and the preview target runs this against its own checkout, so
/// a reference that would refuse at launch refuses the dry-run instead and
/// one the launch skips as inside the checkout is left out of the report.
/// t-mv06z916-1zxt0: the preview never sees prompt bytes, only these paths.
pub(crate) fn preview_carried_paths(
    home: &Path,
    project_root: &Path,
    primary_root: &Path,
    relative_paths: &[String],
) -> Result<Vec<String>> {
    // resolve all three like `materialize`, so an alias of any of them (a
    // /var -> /private/var temp dir) compares as the same place.
    let home = home.canonicalize().context("resolve target home")?;
    let project_root = project_root
        .canonicalize()
        .context("resolve target checkout")?;
    let primary_root = primary_root
        .canonicalize()
        .context("resolve target primary checkout")?;
    let (project_root, primary_root) = (project_root.as_path(), primary_root.as_path());
    let mut seen = BTreeSet::new();
    let mut admitted = Vec::new();
    for relative_path in relative_paths {
        let relative = Path::new(relative_path);
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            || !seen.insert(relative)
        {
            bail!("invalid or duplicate carried file path: {relative_path}");
        }
        let path = home.join(relative);
        if admit_destination(&path, &home, project_root, primary_root)? == Admission::InsideCheckout
        {
            continue;
        }
        admitted.push(relative_path.clone());
    }
    Ok(admitted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_spawn_files_keep_owned_inputs_and_refuse_escapes() {
        {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().canonicalize().unwrap();
            let repo = home.join("repo");
            fs::create_dir_all(&repo).unwrap();
            fs::write(repo.join("tracked.md"), "repo input").unwrap();
            fs::write(home.join("brief.md"), "brief").unwrap();
            fs::write(home.join("two words.md"), [0, 255]).unwrap();
            let other = home.join("other");
            fs::create_dir_all(other.join(".git/worktrees/linked")).unwrap();
            fs::create_dir_all(other.join("scripts")).unwrap();
            fs::write(other.join("scripts/claim.sh"), "caller source").unwrap();
            let linked = home.join("linked");
            fs::create_dir_all(linked.join("plans")).unwrap();
            fs::write(
                linked.join(".git"),
                format!("gitdir: {}/.git/worktrees/linked\n", other.display()),
            )
            .unwrap();
            fs::write(linked.join("plans/lane.md"), "caller plan").unwrap();
            std::os::unix::fs::symlink(&other, home.join("source-alias")).unwrap();
            let prompt = format!(
                "Read `{}/brief.md`, ~/brief.md and \"{}/two words.md\". Ignore ~/missing.md and ~/repo/tracked.md. https://example.com/brief.md Reference {}/other/scripts/claim.sh, ~/linked/plans/lane.md and ~/source-alias/scripts/claim.sh",
                home.display(),
                home.display(),
                home.display()
            );
            let (files, prompt) = collect(Some(&prompt), &home, &repo).unwrap();
            assert_eq!(files.len(), 2);
            assert_eq!(files[0].relative_path, "brief.md");
            assert_eq!(files[1].relative_path, "two words.md");
            assert_eq!(
                base64::engine::general_purpose::STANDARD
                    .decode(&files[1].content_base64)
                    .unwrap(),
                [0, 255]
            );
            let prompt = prompt.unwrap();
            assert!(prompt.starts_with("Read `~/brief.md`, ~/brief.md and \"~/two words.md\"."));
            assert!(prompt.contains("~/missing.md and ~/repo/tracked.md"));
            assert!(prompt.contains("https://example.com/brief.md"));
            assert!(prompt.contains("Reference ~/other/scripts/claim.sh, ~/linked/plans/lane.md and ~/other/scripts/claim.sh"));
            let target = tempfile::tempdir().unwrap();
            let target_repo = target.path().join("repo");
            fs::create_dir_all(&target_repo).unwrap();
            for (relative, bytes) in [
                ("other/scripts/claim.sh", "peer source"),
                ("linked/plans/lane.md", "peer plan"),
            ] {
                let path = target.path().join(relative);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, bytes).unwrap();
            }
            materialize(&files, target.path(), &target_repo).unwrap();
            assert_eq!(fs::read(target.path().join("brief.md")).unwrap(), b"brief");
            assert_eq!(
                fs::read(target.path().join("two words.md")).unwrap(),
                [0, 255]
            );
            assert_eq!(
                fs::read(target.path().join("other/scripts/claim.sh")).unwrap(),
                b"peer source"
            );
            assert_eq!(
                fs::read(target.path().join("linked/plans/lane.md")).unwrap(),
                b"peer plan"
            );
        }

        {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().canonicalize().unwrap();
            let repo = home.join("repo");
            fs::create_dir_all(home.join(".grok")).unwrap();
            fs::create_dir_all(home.join(".muse/cam/config/muse")).unwrap();
            fs::create_dir_all(home.join("myapp")).unwrap();
            fs::write(home.join(".grok/auth.json"), "grok-bytes").unwrap();
            fs::write(home.join(".muse/cam/config/muse/auth.json"), "muse-bytes").unwrap();
            fs::write(home.join("myapp/auth.json"), "app-bytes").unwrap();
            fs::write(home.join("brief.md"), "brief").unwrap();
            let prompt = format!(
                "See {0}/.grok/auth.json ~/brief.md {0}/myapp/auth.json",
                home.display()
            );
            let (files, rewritten) = collect(Some(&prompt), &home, &repo).unwrap();
            let carried: Vec<_> = files
                .iter()
                .map(|file| file.relative_path.as_str())
                .collect();
            assert_eq!(carried, ["brief.md", "myapp/auth.json"]);
            let rewritten = rewritten.unwrap();
            assert!(rewritten.contains("~/.grok/auth.json"));
            assert!(rewritten.contains("~/brief.md"));
        }

        {
            let home = tempfile::tempdir().unwrap();
            let repo = home.path().join("repo");
            fs::create_dir(&repo).unwrap();
            let file = |path: &str| CarriedFile {
                relative_path: path.into(),
                content_base64: String::new(),
            };
            for path in ["../escaped", "/absolute"] {
                assert!(materialize(&[file(path)], home.path(), &repo).is_err());
            }
            materialize(&[file("repo/input")], home.path(), &repo).unwrap();
            assert!(!repo.join("input").exists());
            let files: Vec<_> = (0..9).map(|i| file(&format!("file{i}"))).collect();
            assert!(materialize(&files, home.path(), &repo).is_err());
            // a large file named in the brief is a reference: the launch goes
            // ahead without carrying it.
            fs::write(home.path().join("big"), vec![0; MAX_FILE_BYTES + 1]).unwrap();
            fs::write(home.path().join("small"), "input").unwrap();
            let (carried, _) = collect(Some("see ~/big and ~/small"), home.path(), &repo).unwrap();
            assert_eq!(
                carried
                    .iter()
                    .map(|file| file.relative_path.as_str())
                    .collect::<Vec<_>>(),
                ["small"]
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_destinations() {
        let (_guard, _) = crate::test_env::EnvGuard::temp_state_home();
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo = home.path().join("repo");
        fs::create_dir(&repo).unwrap();
        std::os::unix::fs::symlink(outside.path(), home.path().join("linked")).unwrap();
        let file = CarriedFile {
            relative_path: "linked/brief".into(),
            content_base64: String::new(),
        };
        assert!(materialize(&[file], home.path(), &repo).is_err());
        assert!(!outside.path().join("brief").exists());
    }
}
