use std::fs::{self, File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use super::{
    REMOTE_GIT_FETCH_TIMEOUT, RemoteHead, remote_git_command, run_git_checked, run_git_optional,
};
use crate::launch_attempt::flock;

const TIP: &str = "refs/tm-git-overview/head";
const ATTEMPT_PREFIX: &str = "attempt-";

pub(super) struct OverviewStore {
    root: PathBuf,
    pub(super) main: PathBuf,
    pub(super) ledger: PathBuf,
    primary_objects: PathBuf,
    _lock: File,
}

fn cache_root() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("cache/git-overview"))
}

const MAX_STORE_PACKS: usize = 256;

fn pack_count(repo: &Path) -> Result<usize> {
    match fs::read_dir(repo.join("objects/pack")) {
        Ok(entries) => {
            let mut count = 0;
            for entry in entries {
                count += usize::from(entry?.path().extension().is_some_and(|ext| ext == "pack"));
            }
            Ok(count)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
}

fn lock(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

impl OverviewStore {
    pub(super) fn for_checkout(checkout: &Path) -> Result<Self> {
        let common = run_git_checked(
            checkout,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let common = Path::new(&common).canonicalize()?;
        let root = cache_root()?.join(crate::crypto::sha256_hex(common.as_os_str().as_bytes()));
        fs::create_dir_all(&root)?;
        let lock = lock(&root.join("lock"))?;
        flock(&lock, libc::LOCK_EX)?;
        reap_attempts(&root)?;
        let format = run_git_checked(checkout, &["rev-parse", "--show-object-format"])?;
        let store = Self {
            main: root.join("main.git"),
            ledger: root.join("ledger.git"),
            primary_objects: common.join("objects"),
            root,
            _lock: lock,
        };
        let primary_objects = &store.primary_objects;
        for repo in [&store.main, &store.ledger] {
            // every fetch keeps its own pack and nothing repacks, so a store only grows. it holds
            // regenerable history under the store lock, so rebuild it when its packs pile up.
            if pack_count(repo)? > MAX_STORE_PACKS {
                fs::remove_dir_all(repo)?;
            }
            if !repo.join("HEAD").is_file() {
                run_git_checked(
                    &store.root,
                    &[
                        "init",
                        "--bare",
                        "--quiet",
                        "--template=",
                        &format!("--object-format={format}"),
                        repo.to_str().context("overview store path is not UTF-8")?,
                    ],
                )?;
            }
        }
        let alternates = store.main.join("objects/info/alternates");
        if !alternates.is_file() {
            write_alternate(&alternates, primary_objects)?;
        }
        let ledger_alternates = store.ledger.join("objects/info/alternates");
        if !ledger_alternates.is_file()
            && !store.ledger.join(TIP).is_file()
            && !common.join("shallow").is_file()
            && fs::read_dir(primary_objects.join("pack"))?.all(|entry| {
                entry
                    .is_ok_and(|entry| entry.path().extension().is_none_or(|ext| ext != "promisor"))
            })
        {
            write_alternate(&ledger_alternates, primary_objects)?;
        }
        Ok(store)
    }

    pub(super) fn update(
        &self,
        checkout: &Path,
        remote: &RemoteHead,
        deadline: Instant,
    ) -> Result<()> {
        let main_tip = format!("refs/remotes/origin/{}", remote.branch);
        let local_tip = run_git_optional(checkout, &["rev-parse", "--verify", &main_tip]);
        self.fetch(
            checkout,
            &self.main,
            &remote.sha,
            local_tip.as_deref(),
            deadline,
        )?
        .publish(&self.main, &remote.sha)?;
        if let Some(sha) = &remote.identity_head {
            let local_ledger_tip = self
                .ledger
                .join("objects/info/alternates")
                .is_file()
                .then(|| {
                    run_git_optional(
                        checkout,
                        &[
                            "for-each-ref",
                            "--sort=-committerdate",
                            "--count=1",
                            "--format=%(objectname)",
                            crate::source_identity::SOURCE_IDENTITY_REF,
                            "refs/tm-git-overview/identity",
                        ],
                    )
                })
                .flatten();
            self.fetch(
                checkout,
                &self.ledger,
                sha,
                local_ledger_tip.as_deref(),
                deadline,
            )?
            .publish(&self.ledger, sha)?;
        }
        Ok(())
    }

    pub(super) fn fetch_ledger_blobs(
        &self,
        checkout: &Path,
        blobs: &[String],
        deadline: Instant,
    ) -> Result<()> {
        let attempt = Attempt::new(&self.root, &self.ledger)?;
        let transport = Transport::load(checkout)?;
        let mut git = transport.fetch_command(checkout, &self.ledger, &[]);
        git.args(["--", "origin"]).args(blobs);
        attempt.fetch(git, deadline)?;
        FetchAttempt(Some(attempt)).publish_objects(&self.ledger)
    }

    pub(super) fn commit_diff(
        &self,
        checkout: &Path,
        sha: &str,
    ) -> Result<crate::turns::CommitDiffResponse> {
        validate_oid(sha)?;
        let local_tip = run_git_optional(checkout, &["rev-parse", "--verify", "HEAD"]);
        self.fetch(
            checkout,
            &self.main,
            sha,
            local_tip.as_deref(),
            Instant::now() + REMOTE_GIT_FETCH_TIMEOUT,
        )?
        .publish_objects(&self.main)?;
        let attempt = Attempt::new(&self.root, &self.main)?;
        let transport = Transport::load(checkout)?;
        crate::turns::build_commit_diff_from(checkout, sha, |args| {
            let mut git = transport.command(checkout, &self.main);
            git.args(["-c", "remote.origin.promisor=true"])
                .args(args)
                .env("GIT_NO_LAZY_FETCH", "0");
            attempt.bind(&mut git);
            let result =
                crate::session_resources::run_command_with_timeout(git, REMOTE_GIT_FETCH_TIMEOUT)?;
            if !result.status.success() {
                bail!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&result.stderr).trim()
                );
            }
            Ok(String::from_utf8_lossy(&result.stdout)
                .trim_end_matches('\n')
                .into())
        })
    }

    fn fetch(
        &self,
        checkout: &Path,
        repo: &Path,
        sha: &str,
        primary_tip: Option<&str>,
        deadline: Instant,
    ) -> Result<FetchAttempt> {
        validate_oid(sha)?;
        if crate::git::commit_exists(repo, sha) {
            return Ok(FetchAttempt(None));
        }
        let attempt = Attempt::new(&self.root, repo)?;
        attempt.use_packed_alternate(
            repo,
            repo.join("objects/info/alternates")
                .is_file()
                .then_some(self.primary_objects.as_path()),
        )?;
        let prior_tip = run_git_optional(repo, &["rev-parse", "--verify", TIP]);
        let mut tips = Vec::new();
        for tip in prior_tip.as_deref().into_iter().chain(primary_tip) {
            if attempt.has_commit(repo, tip)? {
                tips.push(tip);
            }
        }
        let transport = Transport::load(checkout)?;
        let mut git = transport.fetch_command(checkout, repo, &tips);
        git.args(["--", "origin", sha]);
        attempt.fetch(git, deadline)?;
        if !attempt.has_commit(repo, sha)? {
            bail!("origin fetch did not provide the requested commit");
        }
        Ok(FetchAttempt(Some(attempt)))
    }
}

fn validate_oid(sha: &str) -> Result<()> {
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("expected a full git object id");
    }
    Ok(())
}

struct Transport {
    url: String,
    config: Vec<(String, String)>,
}

impl Transport {
    fn load(checkout: &Path) -> Result<Self> {
        let url = crate::git::origin_url(checkout).context("origin is not configured")?;
        let output = crate::git::git_output(
            checkout,
            &[
                "config",
                "--local",
                "--includes",
                "--null",
                "--get-regexp",
                r"^(credential\.|http\.|core\.sshcommand$|ssh\.variant$|remote\.origin\.(proxy|proxyauthmethod|uploadpack)$)",
            ],
        )?;
        let config = String::from_utf8(output.stdout)?
            .split_terminator('\0')
            .map(|entry| {
                entry
                    .split_once('\n')
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
                    .unwrap_or_else(|| (entry.to_owned(), "true".into()))
            })
            .collect();
        Ok(Self { url, config })
    }

    fn command(&self, checkout: &Path, repo: &Path) -> Command {
        let mut git = remote_git_command(checkout);
        git.arg("--git-dir")
            .arg(repo)
            .arg("--config-env=remote.origin.url=TM_OVERVIEW_GIT_ORIGIN")
            .env("TM_OVERVIEW_GIT_ORIGIN", &self.url);
        if !self.config.is_empty() {
            let first = std::env::var("GIT_CONFIG_COUNT")
                .ok()
                .and_then(|count| count.parse::<usize>().ok())
                .unwrap_or_default();
            for (index, (key, value)) in (first..).zip(&self.config) {
                git.env(format!("GIT_CONFIG_KEY_{index}"), key)
                    .env(format!("GIT_CONFIG_VALUE_{index}"), value);
            }
            git.env(
                "GIT_CONFIG_COUNT",
                first.saturating_add(self.config.len()).to_string(),
            );
        }
        git.args(["-c", "credential.interactive=false"]);
        git
    }

    fn fetch_command(&self, checkout: &Path, repo: &Path, tips: &[&str]) -> Command {
        let mut git = self.command(checkout, repo);
        git.args([
            "-c",
            "fetch.unpackLimit=1",
            "-c",
            "remote.origin.promisor=true",
            "-c",
            "core.alternateRefsCommand=:",
        ])
        .env("GIT_NO_LAZY_FETCH", "1");
        if tips.is_empty() {
            git.args(["-c", "fetch.negotiationAlgorithm=noop"]);
        }
        git.args([
            "fetch",
            "--no-tags",
            "--no-auto-maintenance",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--refmap=",
            "--filter=blob:none",
        ]);
        git.args(tips.iter().map(|tip| format!("--negotiation-tip={tip}")));
        git
    }
}

fn write_alternate(file: &Path, alternate: &Path) -> Result<()> {
    let mut line = alternate.as_os_str().as_bytes().to_vec();
    if line.contains(&b'\n') {
        bail!("overview object path contains a newline");
    }
    line.push(b'\n');
    crate::paths::atomic_write_private(file, &line)
}

struct Attempt {
    _dir: tempfile::TempDir,
    objects: PathBuf,
    lock: File,
}

impl Attempt {
    fn new(root: &Path, repo: &Path) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix(ATTEMPT_PREFIX)
            .tempdir_in(root)?;
        let lock = lock(&dir.path().join("lock"))?;
        flock(&lock, libc::LOCK_EX)?;
        let objects = dir.path().join("objects");
        fs::create_dir_all(objects.join("pack"))?;
        fs::create_dir_all(objects.join("info"))?;
        write_alternate(&objects.join("info/alternates"), &repo.join("objects"))?;
        Ok(Self {
            _dir: dir,
            objects,
            lock,
        })
    }

    fn bind(&self, command: &mut Command) {
        command.env("GIT_OBJECT_DIRECTORY", &self.objects);
        let fd = self.lock.as_raw_fd();
        // keep custody in git and its pack writers even if the daemon dies.
        // safety: only the child changes its descriptor flags before exec.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    fn use_packed_alternate(&self, repo: &Path, primary_objects: Option<&Path>) -> Result<()> {
        let alternate = self._dir.path().join("packed");
        let pack_dir = alternate.join("pack");
        fs::create_dir(&alternate)?;
        fs::create_dir(&pack_dir)?;
        let objects = repo.join("objects");
        for source in std::iter::once(objects.as_path()).chain(primary_objects) {
            for entry in fs::read_dir(source.join("pack"))? {
                let index = entry?.path();
                if index.extension().is_none_or(|ext| ext != "idx") {
                    continue;
                }
                let pack = index.with_extension("pack");
                let name = index.file_name().context("overview pack index name")?;
                let target = pack_dir.join(name);
                if !pack.is_file() || target.is_symlink() {
                    continue;
                }
                symlink(&index, &target)?;
                symlink(&pack, target.with_extension("pack"))?;
                // index-pack would otherwise repack the history behind any borrowed link.
                File::create(target.with_extension("promisor"))?;
            }
        }
        write_alternate(&self.objects.join("info/alternates"), &alternate)
    }

    fn has_commit(&self, repo: &Path, sha: &str) -> Result<bool> {
        let mut git = tm_machine::git::command("git");
        git.arg("-C")
            .arg(repo)
            .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .env("GIT_NO_LAZY_FETCH", "1");
        self.bind(&mut git);
        Ok(git.output()?.status.success())
    }

    fn fetch(&self, mut git: Command, deadline: Instant) -> Result<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("overview fetch timed out");
        }
        self.bind(&mut git);
        let result = crate::session_resources::run_command_with_timeout(git, remaining)?;
        if !result.status.success() {
            bail!("Could not fetch origin. Check the repository's remote access on its machine.");
        }
        Ok(())
    }
}

struct FetchAttempt(Option<Attempt>);

impl FetchAttempt {
    fn publish(self, repo: &Path, sha: &str) -> Result<()> {
        self.publish_objects(repo)?;
        run_git_checked(
            repo,
            &["-c", "core.hooksPath=/dev/null", "update-ref", TIP, sha],
        )?;
        Ok(())
    }

    fn publish_objects(self, repo: &Path) -> Result<()> {
        if let Some(attempt) = self.0 {
            let dest = repo.join("objects/pack");
            let mut files =
                fs::read_dir(attempt.objects.join("pack"))?.collect::<std::io::Result<Vec<_>>>()?;
            // index last, so git cannot open a pack whose companion files are absent.
            files.sort_by_key(|file| file.path().extension().is_some_and(|ext| ext == "idx"));
            for file in files {
                let name = file.file_name();
                let path = file.path();
                if name.as_encoded_bytes().starts_with(b"pack-")
                    && path.extension().is_some_and(|ext| {
                        matches!(ext.to_str(), Some("pack" | "promisor" | "idx" | "rev"))
                    })
                {
                    fs::rename(path, dest.join(name))?;
                }
            }
            drop(attempt);
        }
        Ok(())
    }
}

fn reap_attempts(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(ATTEMPT_PREFIX.as_bytes())
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let path = entry.path();
        let lock = lock(&path.join("lock"))?;
        if flock(&lock, libc::LOCK_EX | libc::LOCK_NB)? {
            fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

pub(super) fn reap_interrupted() -> Result<()> {
    let root = cache_root()?;
    let stores = match fs::read_dir(root) {
        Ok(stores) => stores,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for store in stores {
        let store = store?;
        if store.file_type()?.is_dir() {
            let path = store.path();
            let lock = lock(&path.join("lock"))?;
            if flock(&lock, libc::LOCK_EX | libc::LOCK_NB)? {
                reap_attempts(&path)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::Stdio;

    use super::*;

    #[test]
    fn git_overview_rebuilds_private_state_after_interrupted_writers() {
        {
            let _home = crate::machine::TempStateHome::new();
            let checkout = tempfile::tempdir().unwrap();
            run_git_checked(checkout.path(), &["init", "--quiet"]).unwrap();
            let store = OverviewStore::for_checkout(checkout.path()).unwrap();
            let (main, packs) = (store.main.clone(), store.main.join("objects/pack"));
            drop(store);
            for index in 0..=MAX_STORE_PACKS {
                fs::write(packs.join(format!("pack-{index}.pack")), b"").unwrap();
            }
            assert_eq!(pack_count(&main).unwrap(), MAX_STORE_PACKS + 1);
            let store = OverviewStore::for_checkout(checkout.path()).unwrap();
            assert_eq!(pack_count(&store.main).unwrap(), 0);
            assert!(store.main.join("HEAD").is_file());
        }

        {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path().join("main.git");
            let repo_arg = repo.to_str().unwrap();
            run_git_checked(root.path(), &["init", "--bare", "--quiet", repo_arg]).unwrap();
            let mut noise = 1u64;
            let blob: Vec<u8> = (0..1024 * 1024)
                .map(|_| {
                    noise ^= noise << 13;
                    noise ^= noise >> 7;
                    noise ^= noise << 17;
                    noise as u8
                })
                .collect();
            let input = root.path().join("blob");
            fs::write(&input, blob).unwrap();
            let oid =
                run_git_checked(&repo, &["hash-object", "-w", input.to_str().unwrap()]).unwrap();
            let mut input = tempfile::tempfile().unwrap();
            writeln!(input, "{oid}").unwrap();
            std::io::Seek::rewind(&mut input).unwrap();
            let pack = tm_machine::git::command("git")
                .arg("-C")
                .arg(&repo)
                .args(["pack-objects", "--stdout"])
                .stdin(input)
                .output()
                .unwrap();
            assert!(pack.status.success());

            let attempt = Attempt::new(root.path(), &repo).unwrap();
            let mut cmd = tm_machine::git::command("git");
            cmd.arg("-C")
                .arg(&repo)
                .args(["index-pack", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            attempt.bind(&mut cmd);
            let mut child = cmd.spawn().unwrap();
            let write = child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(&pack.stdout[..pack.stdout.len() - 20]);
            let attempt_path = attempt._dir.keep();
            drop(attempt.lock);
            let reap = reap_attempts(root.path());
            let retained_while_active = attempt_path.exists();
            let private_tmp = fs::read_dir(attempt.objects.join("pack"))
                .unwrap()
                .any(|entry| {
                    entry
                        .unwrap()
                        .file_name()
                        .as_encoded_bytes()
                        .starts_with(b"tmp_pack_")
                });
            let signal = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            let status = child.wait().unwrap();

            write.unwrap();
            reap.unwrap();
            assert!(retained_while_active);
            assert!(private_tmp);
            assert_eq!(signal, 0);
            assert!(!status.success());
            reap_attempts(root.path()).unwrap();
            assert!(!attempt_path.exists());
            assert_eq!(fs::read_dir(repo.join("objects/pack")).unwrap().count(), 0);
            assert!(run_git_checked(&repo, &["cat-file", "-e", &oid]).is_ok());
        }
    }
}
