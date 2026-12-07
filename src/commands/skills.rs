//! `tm context skill` stages a project's skills into the global context repository.
//!
//! The context repository is the ONLY writer of harness skill directories
//! (`~/.claude/skills/<name>`, `~/.codex/skills/<name>`, and every other
//! configured target home). This command never touches those paths. It copies a
//! skill from the project's `.team-machine/skills/<name>` into
//! `<context>/skills/<name>`; `tm context publish` and `tm context deploy`
//! then materialize it on every machine.
//!
//! Each stage records a hash of what it wrote in `<context>/skills/<name>.staged`.
//! A staged copy that no longer matches that hash was edited in the context
//! repository instead of the project, and restaging would silently discard the
//! edit, so `add` refuses it until the edit moves into the project.
//!
//! Two writers to the same harness path is what this shape exists to prevent.
//! When `tm skill install` symlinked those directories itself, the context
//! materializer reported every one of them as a conflict, which froze
//! `tm run` for the whole machine.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::cli::SkillsRequest;

pub fn run(request: SkillsRequest) -> Result<i32> {
    match request {
        SkillsRequest::List { cwd, json } => list(cwd, json),
        SkillsRequest::Add {
            cwd,
            names,
            yes,
            dry_run,
            overwrite_context,
        } => {
            let _lock = crate::global_context::ContextLock::acquire("git")?;
            add(
                &crate::global_context::context_repo()?,
                cwd,
                names,
                yes,
                dry_run,
                overwrite_context,
            )
        }
    }
}

#[derive(Debug, Clone)]
struct ProjectSkill {
    name: String,
    path: PathBuf,
}

/// Where a project skill stands relative to the context repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextState {
    /// Not staged into the context repository at all.
    Absent,
    /// Staged and byte-identical to the project's copy.
    Current,
    /// Staged but the project's copy has moved on. This is the drift that once
    /// left the shipped skill a week behind the CLI it documents.
    Stale,
    /// The staged copy changed since it was last staged, so someone edited the
    /// context repository directly. Restaging would throw that edit away.
    Edited,
}

impl ContextState {
    fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Current => "current",
            Self::Stale => "STALE",
            Self::Edited => "EDITED",
        }
    }
}

#[derive(Serialize)]
struct ListRow {
    name: String,
    source: String,
    context: String,
    context_path: String,
}

fn list(cwd: Option<PathBuf>, json: bool) -> Result<i32> {
    let skills = project_skills(cwd.as_deref(), &[])?;
    let repo = crate::global_context::context_repo()?;
    let mut rows = Vec::new();
    for skill in &skills {
        let staged = staged_path(&repo, &skill.name);
        rows.push(ListRow {
            name: skill.name.clone(),
            source: skill.path.display().to_string(),
            context: context_state(&repo, &skill.name, &skill.path)?
                .label()
                .to_string(),
            context_path: staged.display().to_string(),
        });
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }

    println!("context {}", repo.display());
    println!("{:<24} {:<9} source", "skill", "context");
    for row in &rows {
        println!("{:<24} {:<9} {}", row.name, row.context, row.source);
    }
    if rows
        .iter()
        .any(|row| row.context == ContextState::Stale.label())
    {
        println!();
        println!(
            "a STALE skill is staged but behind its project copy; restage with `tm context skill add`"
        );
    }
    if rows
        .iter()
        .any(|row| row.context == ContextState::Edited.label())
    {
        println!();
        println!(
            "an EDITED skill was changed in the context repository; move the edit into the project copy (`diff -ru <context_path> <source>`), then restage with `--overwrite-context`"
        );
    }
    Ok(0)
}

fn add(
    repo: &Path,
    cwd: Option<PathBuf>,
    names: Vec<String>,
    yes: bool,
    dry_run: bool,
    overwrite_context: bool,
) -> Result<i32> {
    if !repo.join("context.toml").is_file() {
        bail!(
            "no context repository at {}; stage skills on the context writer",
            repo.display()
        );
    }

    // With no names, restage everything already in the context repository. That
    // makes "the staged copies are behind the project" a one-command fix instead
    // of a per-skill chore nobody remembers to do.
    let all = project_skills(cwd.as_deref(), &[])?;
    let selected = if names.is_empty() {
        let staged = all
            .iter()
            .filter(|skill| staged_path(repo, &skill.name).is_dir())
            .cloned()
            .collect::<Vec<_>>();
        if staged.is_empty() {
            bail!(
                "no skills are staged in {}; name one to add",
                repo.display()
            );
        }
        staged
    } else {
        project_skills(cwd.as_deref(), &names)?
    };

    let mut copies = Vec::new();
    let mut edited = Vec::new();
    for skill in &selected {
        let staged = staged_path(repo, &skill.name);
        let state = context_state(repo, &skill.name, &skill.path)?;
        if state == ContextState::Edited {
            edited.push(format!(
                "- {}: diff -ru {} {}",
                skill.name,
                staged.display(),
                skill.path.display()
            ));
        }
        if state != ContextState::Current {
            copies.push((skill.clone(), staged));
        }
    }

    if !edited.is_empty() && !overwrite_context {
        bail!(
            "these staged skills were edited in the context repository, and restaging would discard those edits:\n{}\nmove each edit into the project copy, then rerun with --overwrite-context",
            edited.join("\n")
        );
    }

    println!("stage into {}:", repo.display());
    for (skill, staged) in &copies {
        let verb = if staged.is_dir() { "restage" } else { "stage" };
        println!("- {verb} {} -> {}", skill.path.display(), staged.display());
    }
    let mut stale_stamps = false;
    for skill in &selected {
        let staged = staged_path(repo, &skill.name);
        if staged.is_dir()
            && fs::read_to_string(stamp_path(repo, &skill.name)).ok() != Some(tree_hash(&staged)?)
        {
            stale_stamps = true;
        }
    }
    if copies.is_empty() && !stale_stamps {
        println!("- nothing to do; every selected skill is already staged");
        return Ok(0);
    }
    if dry_run {
        println!("dry run: no files changed");
        return Ok(0);
    }
    if !yes {
        if !io::stdin().is_terminal() {
            bail!("skill add needs --yes when stdin is not interactive");
        }
        if !confirm("Apply this staging plan?", true)? {
            bail!("skill add cancelled");
        }
    }

    for (skill, staged) in &copies {
        replace_tree(&skill.path, staged)?;
    }
    // stamp every selected skill, including ones already current, so a later
    // in-place edit of the staged copy is detectable
    for skill in &selected {
        let staged = staged_path(repo, &skill.name);
        fs::write(stamp_path(repo, &skill.name), tree_hash(&staged)?)
            .with_context(|| format!("write stage stamp for {}", skill.name))?;
    }

    println!(
        "staged {} skill(s) into the context repository",
        selected.len()
    );
    println!("next: `tm context publish` then `tm context deploy` to materialize on every machine");
    Ok(0)
}

fn staged_path(repo: &Path, name: &str) -> PathBuf {
    repo.join("skills").join(name)
}

fn stamp_path(repo: &Path, name: &str) -> PathBuf {
    repo.join("skills").join(format!("{name}.staged"))
}

/// A skill staged before stamps existed has no stamp, so an in-place edit can't
/// be told apart from project drift; it reads as EDITED until someone checks
/// the diff and restages with `--overwrite-context`.
fn context_state(repo: &Path, name: &str, source: &Path) -> Result<ContextState> {
    let staged = staged_path(repo, name);
    if !staged.is_dir() {
        return Ok(ContextState::Absent);
    }
    if trees_match(source, &staged)? {
        return Ok(ContextState::Current);
    }
    let stamp = fs::read_to_string(stamp_path(repo, name)).ok();
    if stamp.as_deref() == Some(tree_hash(&staged)?.as_str()) {
        Ok(ContextState::Stale)
    } else {
        Ok(ContextState::Edited)
    }
}

fn tree_hash(root: &Path) -> Result<String> {
    let mut files = Vec::new();
    collect_files(root, root, &mut files)?;
    files.sort();
    let mut hasher = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    for rel in files {
        let bytes = fs::read(root.join(&rel))?;
        hasher.update(rel.to_string_lossy().as_bytes());
        hasher.update(&[0]);
        hasher.update(&bytes.len().to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(crate::crypto::hex(hasher.finish().as_ref()))
}

/// Replace the staged copy wholesale. The project's copy wins; a local edit to
/// the staged copy is not preserved, which is the intended upgrade behavior for
/// a skill that ships with the CLI it documents.
fn replace_tree(source: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    if fs::symlink_metadata(dest).is_ok() {
        let meta = fs::symlink_metadata(dest)
            .with_context(|| format!("read metadata for {}", dest.display()))?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            fs::remove_dir_all(dest).with_context(|| format!("remove {}", dest.display()))?;
        } else {
            fs::remove_file(dest).with_context(|| format!("remove {}", dest.display()))?;
        }
    }
    copy_tree(source, dest)
}

fn copy_tree(source: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest).with_context(|| format!("create {}", dest.display()))?;
    for entry in fs::read_dir(source).with_context(|| format!("read {}", source.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        let meta = fs::symlink_metadata(&from)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            copy_tree(&from, &to)?;
        } else if meta.is_file() {
            fs::copy(&from, &to)
                .with_context(|| format!("copy {} -> {}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

fn project_skills(cwd: Option<&Path>, names: &[String]) -> Result<Vec<ProjectSkill>> {
    for name in names {
        validate_skill_name(name)?;
    }
    let cwd = cwd
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let bundle = crate::bundle::find_bundle(&cwd)
        .with_context(|| format!("no .tm bundle found from {}", cwd.display()))?;
    let skills_dir = bundle.join("skills");
    let mut skills = Vec::new();
    for entry in fs::read_dir(&skills_dir)
        .with_context(|| format!("read project skills dir {}", skills_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() || !path.join("SKILL.md").is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if names.is_empty() || names.iter().any(|wanted| wanted == &name) {
            skills.push(ProjectSkill {
                name,
                path: fs::canonicalize(&path)
                    .with_context(|| format!("canonicalize {}", path.display()))?,
            });
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    if !names.is_empty() {
        for name in names {
            if !skills.iter().any(|skill| &skill.name == name) {
                bail!(
                    "project skill `{name}` was not found in {}",
                    skills_dir.display()
                );
            }
        }
    }
    if skills.is_empty() {
        bail!("no project skills found in {}", skills_dir.display());
    }
    Ok(skills)
}

fn validate_skill_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("invalid skill name `{name}`");
    }
    Ok(())
}

fn trees_match(source: &Path, dest: &Path) -> Result<bool> {
    if !dest.is_dir() || fs::symlink_metadata(dest)?.file_type().is_symlink() {
        return Ok(false);
    }
    let mut source_files = Vec::new();
    let mut dest_files = Vec::new();
    collect_files(source, source, &mut source_files)?;
    collect_files(dest, dest, &mut dest_files)?;
    source_files.sort();
    dest_files.sort();
    if source_files != dest_files {
        return Ok(false);
    }
    for rel in source_files {
        if fs::read(source.join(&rel))? != fs::read(dest.join(&rel))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            out.push(path.strip_prefix(root)?.to_path_buf());
        }
    }
    Ok(())
}

fn confirm(prompt: &str, default: bool) -> Result<bool> {
    let suffix = if default { "[Y/n]" } else { "[y/N]" };
    print!("{prompt} {suffix} ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let value = line.trim().to_ascii_lowercase();
    Ok(match value.as_str() {
        "" => default,
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill_dir(root: &Path, name: &str, body: &str) -> PathBuf {
        let path = root.join(".team-machine").join("skills").join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("SKILL.md"), body).unwrap();
        path
    }

    fn context_dir(root: &Path) -> PathBuf {
        let repo = root.join("context");
        fs::create_dir_all(repo.join("skills")).unwrap();
        fs::write(repo.join("context.toml"), "version = 1\n").unwrap();
        repo
    }

    fn stage(repo: &Path, source: &Path, name: &str) {
        let staged = staged_path(repo, name);
        replace_tree(source, &staged).unwrap();
        fs::write(stamp_path(repo, name), tree_hash(&staged).unwrap()).unwrap();
    }

    #[test]
    fn skill_updates_refuse_drift_and_unsafe_paths() {
        {
            let tmp = tempfile::tempdir().unwrap();
            let repo = context_dir(tmp.path());
            let source = skill_dir(tmp.path(), "demo", "one\n");
            let state = || context_state(&repo, "demo", &source).unwrap();

            assert_eq!(state(), ContextState::Absent);

            stage(&repo, &source, "demo");
            assert_eq!(state(), ContextState::Current);

            // the project moved on; the staged copy is exactly what was staged
            fs::write(source.join("SKILL.md"), "two\n").unwrap();
            assert_eq!(state(), ContextState::Stale);

            // someone also edited the staged copy in place
            fs::write(
                staged_path(&repo, "demo").join("SKILL.md"),
                "context edit\n",
            )
            .unwrap();
            assert_eq!(state(), ContextState::Edited);

            // a staged copy with no stamp can't prove it is untouched
            stage(&repo, &source, "demo");
            fs::remove_file(stamp_path(&repo, "demo")).unwrap();
            fs::write(source.join("SKILL.md"), "three\n").unwrap();
            assert_eq!(state(), ContextState::Edited);
        }

        {
            let tmp = tempfile::tempdir().unwrap();
            let repo = context_dir(tmp.path());
            let source = skill_dir(tmp.path(), "demo", "one\n");
            stage(&repo, &source, "demo");
            let staged_skill = staged_path(&repo, "demo").join("SKILL.md");
            fs::write(&staged_skill, "context edit\n").unwrap();
            fs::write(source.join("SKILL.md"), "two\n").unwrap();
            let refused = add(
                &repo,
                Some(tmp.path().to_path_buf()),
                vec!["demo".to_string()],
                true,
                false,
                false,
            );
            assert!(refused.is_err());
            assert_eq!(fs::read_to_string(&staged_skill).unwrap(), "context edit\n");

            add(
                &repo,
                Some(tmp.path().to_path_buf()),
                vec!["demo".to_string()],
                true,
                false,
                true,
            )
            .unwrap();
            assert_eq!(fs::read_to_string(&staged_skill).unwrap(), "two\n");
            assert_eq!(
                context_state(&repo, "demo", &source).unwrap(),
                ContextState::Current
            );
        }
    }
}
