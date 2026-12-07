use super::*;
use std::collections::{BTreeMap, BTreeSet};

const LOCAL: Duration = Duration::from_secs(10);
const WRITE: Duration = Duration::from_secs(90);

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct ReviewRequest {
    request_id: String,
    #[serde(flatten)]
    pub action: ReviewAction,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum ReviewAction {
    Commit {
        head: Option<String>,
        branch: Option<String>,
        paths: Vec<String>,
        message: String,
        session_id: Option<String>,
    },
    Push {
        head: String,
        branch: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReviewKind {
    Commit,
    Push,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ReviewReceipt {
    action: ReviewKind,
    state: OperationState,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    updated_at_ms: u64,
}

#[derive(Serialize, Deserialize)]
struct ReviewOperation {
    fingerprint: String,
    receipt: ReviewReceipt,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct GitReview {
    head: Option<String>,
    branch: Option<String>,
    remote: Option<String>,
    base: Option<String>,
    refs: Vec<String>,
    files: BTreeMap<String, String>,
    unpushed: Option<u32>,
    compare_url: Option<String>,
    pull_request: Option<PullRequest>,
    receipts: Vec<ReviewReceipt>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    url: String,
    title: String,
    number: u32,
    state: String,
    base_ref_name: String,
    head_ref_oid: String,
    status_check_rollup: Vec<PullRequestCheck>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequestCheck {
    name: Option<String>,
    context: Option<String>,
    conclusion: Option<String>,
    state: Option<String>,
    details_url: Option<String>,
    target_url: Option<String>,
}

impl GitOperations {
    fn review_store(&self, at: &Path) -> Result<PathBuf> {
        let root = git_text(at, &["rev-parse", "--show-toplevel"])
            .context("checkout is missing or is no longer a Git worktree")?;
        if canonical_existing(at)? != canonical_existing(Path::new(&root))? {
            bail!("path is no longer the root of this worktree");
        }
        let common = git_text(
            at,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let common = canonical_existing(Path::new(&common))?;
        if self.store != common.join("team-machine/git-operations") {
            bail!("checkout belongs to a different repository");
        }
        let dir = git_text(at, &["rev-parse", "--absolute-git-dir"])?;
        Ok(self.store.join("review").join(digest(dir.as_bytes())))
    }

    pub(crate) fn read_review(
        &self,
        at: &Path,
        base: Option<String>,
        forge: bool,
    ) -> Result<GitReview> {
        let store = self.review_store(at)?;
        let head = crate::git::head_fresh(at);
        let branch = branch(at);
        let remote = branch.as_deref().and_then(|name| push_target(at, name));
        let refs = git_text(
            at,
            &[
                "for-each-ref",
                "--format=%(refname)%09%(symref)",
                "--count=250",
                "refs/heads/",
                "refs/remotes/",
            ],
        )?
        .lines()
        .filter_map(|line| line.strip_suffix('\t').map(str::to_owned))
        .collect();
        let files = status(at)?
            .into_iter()
            .map(|(path, (xy, _))| (path, xy))
            .collect();
        let unpushed = head.as_ref().and_then(|_| {
            git_text(at, &["rev-list", "--count", "HEAD", "--not", "--remotes"])
                .ok()
                .and_then(|count| count.parse().ok())
        });
        let host_repo = branch
            .as_ref()
            .zip(remote.as_ref())
            .and_then(|(name, target)| {
                let url = git_text(at, &["remote", "get-url", &target.remote]).ok()?;
                github_repo(&url).map(|repo| (name, repo))
            });
        let compare_url = host_repo.as_ref().and_then(|(name, repo)| {
            let mut url =
                reqwest::Url::parse(&format!("https://github.com/{repo}/compare/")).ok()?;
            let mut segments = url.path_segments_mut().ok()?;
            segments.pop_if_empty().push(name);
            drop(segments);
            url.set_query(Some("expand=1"));
            Some(url.to_string())
        });
        let pull_request = if forge {
            host_repo.and_then(|(name, repo)| github_pr(at, name, &repo))
        } else {
            None
        };
        let receipts = ["commit", "push"]
            .into_iter()
            .filter_map(|kind| {
                let id: String = read_json(&store.join(kind)).ok()?;
                let row: ReviewOperation = read_json(&store.join(id)).ok()?;
                Some(row.receipt)
            })
            .collect();
        Ok(GitReview {
            head,
            branch,
            remote: remote.map(|target| target.remote),
            base,
            refs,
            files,
            unpushed,
            compare_url,
            pull_request,
            receipts,
        })
    }

    pub(crate) fn write_review(&self, at: &Path, request: ReviewRequest) -> Result<ReviewReceipt> {
        validate_request_id(&request.request_id)?;
        let store = self.review_store(at)?;
        fs::create_dir_all(&store)?;
        let _lock = RepoLock::acquire(&store.join("write.lock"))?;
        let id = format!(
            "{}.json",
            digest(format!("{}\0{}", self.actor, request.request_id).as_bytes())
        );
        let path = store.join(&id);
        let fingerprint = fingerprint(&request.action)?;
        if path.exists() {
            let previous: ReviewOperation = read_json(&path)?;
            if previous.fingerprint != fingerprint {
                bail!("request id was already used with a different payload");
            }
            return Ok(previous.receipt);
        }
        let (action, marker) = match request.action {
            ReviewAction::Commit { .. } => (ReviewKind::Commit, "commit"),
            ReviewAction::Push { .. } => (ReviewKind::Push, "push"),
        };
        let mut row = ReviewOperation {
            fingerprint,
            receipt: ReviewReceipt {
                action,
                state: OperationState::Running,
                sha: None,
                detail: None,
                updated_at_ms: now_ms(),
            },
        };
        atomic_json(&path, &row)?;
        atomic_json(&store.join(marker), &id)?;
        match perform(at, request.action) {
            Ok(sha) => {
                row.receipt.state = OperationState::Succeeded;
                row.receipt.sha = Some(sha);
            }
            Err(error) => {
                row.receipt.state = OperationState::Failed;
                row.receipt.detail = Some(crate::redaction::redact(&format!("{error:#}")));
            }
        }
        row.receipt.updated_at_ms = now_ms();
        atomic_json(&path, &row)?;
        Ok(row.receipt)
    }
}

fn perform(at: &Path, action: ReviewAction) -> Result<String> {
    match action {
        ReviewAction::Commit {
            head,
            branch: expected_branch,
            paths,
            message,
            session_id,
        } => {
            if head != crate::git::head_fresh(at) || expected_branch != branch(at) {
                bail!("Checkout changed. Refresh the review before committing.");
            }
            if paths.is_empty()
                || paths.len() > 512
                || message.trim().is_empty()
                || message.len() > 16_384
            {
                bail!("select files and enter a commit message");
            }
            let rows = status(at)?;
            let mut selected = BTreeSet::new();
            let mut untracked = Vec::new();
            for path in &paths {
                let (xy, renamed_from) = rows
                    .get(path)
                    .with_context(|| format!("{path} is no longer changed"))?;
                selected.insert(path.as_str());
                selected.extend(renamed_from.as_deref());
                if xy == "??" {
                    untracked.push(path.as_str());
                }
            }
            if !untracked.is_empty() {
                let mut args = vec!["--literal-pathspecs", "add", "--intent-to-add", "--"];
                args.extend(untracked);
                checked(at, &args, Stdio::null(), LOCAL)?;
            }
            let mut input = tempfile::tempfile()?;
            writeln!(input, "{}", message.trim())?;
            input.rewind()?;
            let mut args = vec!["--literal-pathspecs", "commit", "--only", "--file=-"];
            let trailer;
            if let Some(session_id) = session_id {
                trailer = format!("Team-Machine-Session: {session_id}");
                args.extend(["--trailer", &trailer]);
            }
            args.push("--");
            args.extend(selected);
            checked(at, &args, input.into(), WRITE)?;
            crate::git::head_fresh(at).context("commit finished but HEAD could not be read")
        }
        ReviewAction::Push {
            head,
            branch: expected_branch,
        } => {
            if crate::git::head_fresh(at).as_deref() != Some(&head)
                || branch(at).as_deref() != Some(&expected_branch)
            {
                bail!("Checkout changed. Refresh the review before pushing.");
            }
            let target =
                push_target(at, &expected_branch).context("configure a push remote first")?;
            let refspec = format!("{head}:{}", target.destination);
            checked(
                at,
                &["push", "--porcelain", "--", &target.remote, &refspec],
                Stdio::null(),
                WRITE,
            )?;
            Ok(head)
        }
    }
}

fn checked(at: &Path, args: &[&str], stdin: Stdio, timeout: Duration) -> Result<Output> {
    let output = run_git_with_stdin(at, args, stdin, timeout)?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = format!("{}\n{}", stderr.trim(), stdout.trim());
        bail!(
            "git {} failed\n{}",
            args[0],
            detail.trim().chars().take(8_000).collect::<String>()
        );
    }
    Ok(output)
}

fn git_text(at: &Path, args: &[&str]) -> Result<String> {
    let output = checked(at, args, Stdio::null(), LOCAL)?;
    Ok(String::from_utf8(output.stdout)?
        .trim_end_matches('\n')
        .to_owned())
}

type StatusRows = BTreeMap<String, (String, Option<String>)>;

fn status(at: &Path) -> Result<StatusRows> {
    let output = checked(
        at,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        Stdio::null(),
        LOCAL,
    )?;
    Ok(
        crate::git::porcelain_status_rows(std::str::from_utf8(&output.stdout)?)
            .map(|(code, path, source)| {
                (
                    path.to_owned(),
                    (code.to_owned(), source.map(str::to_owned)),
                )
            })
            .collect(),
    )
}

fn branch(at: &Path) -> Option<String> {
    git_text(at, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()
}

struct PushTarget {
    remote: String,
    destination: String,
}

fn push_target(at: &Path, branch: &str) -> Option<PushTarget> {
    let config = |key: &str| git_text(at, &["config", "--get", key]).ok();
    let tracking = config(&format!("branch.{branch}.remote")).filter(|name| name != ".");
    let remote = config(&format!("branch.{branch}.pushRemote"))
        .or_else(|| config("remote.pushDefault"))
        .or_else(|| tracking.clone())
        .or_else(|| {
            let remotes = git_text(at, &["remote"]).ok()?;
            remotes
                .lines()
                .find(|name| *name == "origin")
                .or_else(|| {
                    let mut names = remotes.lines();
                    names.next().filter(|_| names.next().is_none())
                })
                .map(str::to_owned)
        })?;
    Some(PushTarget {
        remote,
        destination: format!("refs/heads/{branch}"),
    })
}

fn github_repo(remote: &str) -> Option<String> {
    let path = if let Some(path) = remote.strip_prefix("git@github.com:") {
        path.to_owned()
    } else {
        let url = reqwest::Url::parse(remote).ok()?;
        if url.host_str() != Some("github.com") {
            return None;
        }
        url.path().trim_start_matches('/').to_owned()
    };
    let path = path.strip_suffix(".git").unwrap_or(&path);
    let (owner, repo) = path.split_once('/')?;
    [owner, repo]
        .iter()
        .all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
        .then(|| path.to_owned())
}

fn github_pr(at: &Path, branch: &str, repo: &str) -> Option<PullRequest> {
    let mut command = Command::new("gh");
    if let Some(path) = crate::headless_cli::path_with_login_tools() {
        command.env("PATH", path);
    }
    command
        .current_dir(at)
        .env("GH_PROMPT_DISABLED", "1")
        .args([
            "pr",
            "view",
            "--repo",
            repo,
            "--json",
            "url,title,number,state,baseRefName,headRefOid,statusCheckRollup",
            "--",
            branch,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = crate::session_resources::run_command_with_timeout(command, LOCAL).ok()?;
    output
        .status
        .success()
        .then(|| serde_json::from_slice(&output.stdout).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_commit_preserves_excluded_staging_through_failure_and_replay() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let at = temp.path().join("repo");
        fs::create_dir(&at).unwrap();
        let git = |args: &[&str]| git_text(&at, args).unwrap();
        git(&["init", "-q", "-b", "main"]);
        crate::test_env::isolate_git_hooks(&at);
        git(&["config", "user.name", "Example"]);
        git(&["config", "user.email", "example@example.test"]);
        git(&["config", "commit.gpgsign", "false"]);
        fs::write(at.join("selected"), "base\n").unwrap();
        fs::write(at.join("excluded"), "base\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        fs::write(at.join("selected"), "work\n").unwrap();
        fs::write(at.join("new => file"), "added\n").unwrap();
        fs::write(at.join("excluded"), "staged\n").unwrap();
        git(&["add", "excluded"]);
        fs::write(at.join("excluded"), "unstaged\n").unwrap();
        let project = ProjectRecord::derive(&at, Some("mc-review-test"));
        let service =
            || GitOperations::resolve(project.clone(), "mc-review-test", "person").unwrap();
        let commit = |id: &str| ReviewRequest {
            request_id: id.into(),
            action: ReviewAction::Commit {
                head: Some(base.clone()),
                branch: Some("main".into()),
                paths: vec!["selected".into(), "new => file".into()],
                message: "Review selected changes".into(),
                session_id: None,
            },
        };
        let hooks = at.join(".git/hooks");
        git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
        let hook = hooks.join("pre-commit");
        fs::write(&hook, "#!/bin/sh\necho review declined >&2\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
        let refused = service().write_review(&at, commit("refused")).unwrap();
        assert_eq!(refused.state, OperationState::Failed);
        assert!(refused.detail.unwrap().contains("review declined"));
        assert_eq!(git(&["rev-parse", "HEAD"]), base);
        assert_eq!(git(&["show", ":excluded"]), "staged");
        fs::remove_file(hook).unwrap();
        let receipt = service().write_review(&at, commit("accepted")).unwrap();
        assert_eq!(
            receipt.state,
            OperationState::Succeeded,
            "{:?}",
            receipt.detail
        );
        assert_eq!(git(&["show", "HEAD:new => file"]), "added");
        assert_eq!(git(&["show", "HEAD:selected"]), "work");
        assert_eq!(git(&["show", "HEAD:excluded"]), "base");
        assert_eq!(git(&["show", ":excluded"]), "staged");
        assert_eq!(
            fs::read_to_string(at.join("excluded")).unwrap(),
            "unstaged\n"
        );
        let head = git(&["rev-parse", "HEAD"]);
        let replay = service().write_review(&at, commit("accepted")).unwrap();
        assert_eq!(replay.sha.as_deref(), Some(head.as_str()));
        assert_eq!(service().read_review(&at, None, true).unwrap().remote, None);

        let remote = temp.path().join("remote.git");
        git(&["init", "--bare", "-q", remote.to_str().unwrap()]);
        git(&["remote", "add", "origin", remote.to_str().unwrap()]);
        let pushed = service()
            .write_review(
                &at,
                ReviewRequest {
                    request_id: "publish".into(),
                    action: ReviewAction::Push {
                        head: head.clone(),
                        branch: "main".into(),
                    },
                },
            )
            .unwrap();
        assert_eq!(
            pushed.state,
            OperationState::Succeeded,
            "{:?}",
            pushed.detail
        );
        assert_eq!(
            git_text(&remote, &["rev-parse", "refs/heads/main"]).unwrap(),
            head
        );
        let observed = service().read_review(&at, None, true).unwrap();
        assert_eq!(observed.files["excluded"], "MM");
        assert_eq!(observed.receipts.len(), 2);
        assert!(
            observed
                .receipts
                .iter()
                .all(|row| row.sha.as_deref() == Some(head.as_str()))
        );
    }
}
