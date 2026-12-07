//! batch the post-commit index repair and dirty-owner reconciliation.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};

#[derive(PartialEq, Eq)]
struct Entry {
    mode: Vec<u8>,
    blob: Vec<u8>,
}

struct Change {
    before: Entry,
    after: Entry,
    unmerged: bool,
}

fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = super::git_command()
        .current_dir(repo)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()?;
    if !out.status.success() {
        bail!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(out.stdout)
}

fn changes(raw: &[u8]) -> Result<HashMap<Vec<u8>, Change>> {
    let mut records = raw.split(|&b| b == 0);
    let mut result = HashMap::new();
    while let Some(header) = records.next().filter(|r| !r.is_empty()) {
        let fields: Vec<_> = header.split(|&b| b == b' ').collect();
        if fields.len() != 5 || !fields[0].starts_with(b":") {
            bail!("invalid raw git diff header");
        }
        let path = records.next().context("missing raw git diff path")?;
        result.insert(
            path.to_vec(),
            Change {
                before: Entry {
                    mode: fields[0][1..].to_vec(),
                    blob: fields[2].to_vec(),
                },
                after: Entry {
                    mode: fields[1].to_vec(),
                    blob: fields[3].to_vec(),
                },
                unmerged: fields[4] == b"U",
            },
        );
    }
    Ok(result)
}

pub(crate) fn reconcile() -> Result<()> {
    let cwd = std::env::current_dir()?;
    let Some(repo) = crate::git::toplevel(&cwd) else {
        return Ok(());
    };
    let session = std::env::var("TM_SESSION").ok().filter(|s| !s.is_empty());
    reconcile_repo(&repo, session.as_deref())
}

pub(super) fn reconcile_repo(repo: &Path, session: Option<&str>) -> Result<()> {
    let sha = git(repo, &["rev-parse", "HEAD"])?;
    let sha = std::str::from_utf8(&sha)?.trim();
    // like the old hook, a root or merge commit without a diff-tree delta
    // has no paths to reconcile. disable rename detection to get both paths.
    let committed = changes(&git(
        repo,
        &[
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-commit-id",
            sha,
        ],
    )?)?;
    if committed.is_empty() {
        return Ok(());
    }
    if session.is_some() {
        let dirty = git(
            repo,
            &[
                "diff",
                "--no-ext-diff",
                "--no-renames",
                "--name-only",
                "-z",
                sha,
                "--",
            ],
        )?;
        let dirty: HashSet<_> = dirty.split(|&b| b == 0).collect();
        let staged = changes(&git(
            repo,
            &[
                "diff-index",
                "--cached",
                "--raw",
                "-z",
                "--no-abbrev",
                "--no-renames",
                sha,
                "--",
            ],
        )?)?;
        let mut repair = Vec::new();
        for (path, change) in &committed {
            if !dirty.contains(path.as_slice())
                && change.before.blob != change.after.blob
                && staged
                    .get(path)
                    .is_some_and(|index| !index.unmerged && index.after == change.before)
            {
                // use HEAD's known entry instead of staging whatever a
                // concurrent worktree writer may have just put on disk.
                repair.extend_from_slice(&change.after.mode);
                repair.push(b' ');
                repair.extend_from_slice(&change.after.blob);
                repair.push(b'\t');
                repair.extend_from_slice(path);
                repair.push(0);
            }
        }
        if !repair.is_empty() {
            let mut child = super::git_command()
                .current_dir(repo)
                .args(["update-index", "-z", "--index-info"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;
            let write = child.stdin.take().unwrap().write_all(&repair);
            let out = child.wait_with_output()?;
            write?;
            if !out.status.success() {
                bail!("git update-index: {}", String::from_utf8_lossy(&out.stderr));
            }
        }
    }
    if let Some(primary) = crate::policy::find_primary_repo_root(repo) {
        // ownership keys are UTF-8 JSON strings. never conflate a non-UTF-8
        // git path with a different key via lossy conversion.
        let paths: Vec<_> = committed
            .keys()
            .filter_map(|p| std::str::from_utf8(p).ok())
            .collect();
        crate::policy::clear_dirty_owners(&primary, &paths, session)?;
    }
    Ok(())
}
