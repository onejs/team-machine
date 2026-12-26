use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::harness::Harness;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionSkill {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub fn skill_dirs(
    harness: Harness,
    account_home: Option<&str>,
    claude_config_dir: Option<&str>,
    cwd: &str,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut project = |names: &[&str]| {
        for ancestor in walk_up(cwd) {
            for name in names {
                dirs.push(ancestor.join(name));
            }
        }
    };
    match harness {
        Harness::Claude => {
            project(&[".claude/skills", ".agents/skills"]);
            for home in [claude_config_dir, account_home].into_iter().flatten() {
                dirs.push(PathBuf::from(home).join("skills"));
            }
            if let Some(home) = home_dir() {
                dirs.push(home.join(".claude/skills"));
            }
        }
        Harness::Codex => {
            project(&[".codex/skills", ".agents/skills"]);
            if let Some(home) = account_home {
                dirs.push(PathBuf::from(home).join("skills"));
                dirs.push(PathBuf::from(home).join("skills/.system"));
            }
            if let Some(home) = home_dir() {
                dirs.push(home.join(".codex/skills"));
                dirs.push(home.join(".codex/skills/.system"));
            }
        }
        Harness::Agy => {
            project(&[".agents/skills"]);
            let account_root = account_home.map(|path| {
                let path = PathBuf::from(path);
                if path.file_name().is_some_and(|n| n == "antigravity-cli")
                    && path
                        .parent()
                        .and_then(|p| p.file_name())
                        .is_some_and(|n| n == ".gemini")
                {
                    path.parent()
                        .and_then(|p| p.parent())
                        .map(Path::to_path_buf)
                        .unwrap_or(path)
                } else {
                    path
                }
            });
            for home in [account_root, home_dir()].into_iter().flatten() {
                dirs.push(home.join(".gemini/config/skills"));
                dirs.push(home.join(".agents/skills"));
            }
        }
        Harness::Grok => {
            project(&[".grok/skills", ".claude/skills"]);
            if let Some(home) = account_home {
                dirs.push(PathBuf::from(home).join("skills"));
            }
            if let Some(home) = home_dir() {
                dirs.push(home.join(".grok/skills"));
                dirs.push(home.join(".claude/skills"));
            }
        }
        Harness::Pi => project(&[".agents/skills"]),
        Harness::Muse => {
            project(&[".claude/skills", ".agents/skills"]);
            if let Some(home) = account_home {
                let home = PathBuf::from(home);
                dirs.push(home.join("config/muse/skills"));
                dirs.push(home.join("skills"));
            }
            if let Some(home) = home_dir() {
                dirs.push(home.join(".config/muse/skills"));
                dirs.push(home.join(".muse/skills"));
            }
        }
        Harness::OpenCode => {
            project(&[".opencode/skills", ".claude/skills", ".agents/skills"]);
            if let Some(home) = home_dir() {
                dirs.push(home.join(".config/opencode/skills"));
            }
        }
        Harness::Fx | Harness::Shell | Harness::Other => {}
    }
    dirs
}

fn walk_up(cwd: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut current = Path::new(cwd);
    for _ in 0..12 {
        out.push(current.to_path_buf());
        match current.parent() {
            Some(parent) if parent != current => current = parent,
            _ => break,
        }
    }
    out
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn discover(dirs: &[PathBuf]) -> Vec<SessionSkill> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || seen.contains(&name) {
                continue;
            }
            let skill_file = entry.path().join("SKILL.md");
            if !skill_file.is_file() {
                continue;
            }
            seen.insert(name.clone());
            let description = std::fs::read_to_string(&skill_file)
                .ok()
                .and_then(|text| frontmatter_description(&text));
            out.push(SessionSkill { name, description });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn frontmatter_description(text: &str) -> Option<String> {
    const MAX_DESCRIPTION_CHARS: usize = 160;
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut description: Option<String> = None;
    let mut folded = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if folded {
            if trimmed.is_empty() || !line.starts_with([' ', '\t']) {
                break;
            }
            if let Some(current) = description.as_mut() {
                current.push(' ');
                current.push_str(trimmed);
            }
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        if key.trim() != "description" {
            continue;
        }
        let value = value.trim();
        if value == ">" || value == ">-" || value == "|" || value == "|-" {
            description = Some(String::new());
            folded = true;
            continue;
        }
        let single = value.trim_matches('"').trim_matches('\'').trim();
        if single.is_empty() {
            continue;
        }
        description = Some(single.to_string());
        break;
    }
    description.map(|text| {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.chars().count() > MAX_DESCRIPTION_CHARS {
            text.chars().take(MAX_DESCRIPTION_CHARS).collect()
        } else {
            text
        }
    })
}

/// sessions in different checkouts still share home and ancestor skill dirs.
const FINGERPRINT_REUSE: Duration = if cfg!(test) {
    Duration::from_secs(5)
} else {
    Duration::from_secs(30)
};
const FINGERPRINT_CAPACITY: usize = 4096;

pub fn fingerprint(dirs: &[PathBuf]) -> u64 {
    type Memo = Mutex<HashMap<PathBuf, (Instant, u64)>>;
    static MEMO: LazyLock<Memo> = LazyLock::new(Default::default);
    let now = Instant::now();
    let mut hasher = DefaultHasher::new();
    let mut memo = MEMO.lock().unwrap_or_else(|error| error.into_inner());
    for dir in dirs {
        let cached = memo
            .get(dir)
            .filter(|(at, _)| now.saturating_duration_since(*at) < FINGERPRINT_REUSE)
            .map(|(_, value)| *value);
        let value = if let Some(value) = cached {
            value
        } else {
            drop(memo);
            let value = fingerprint_dir(dir);
            memo = MEMO.lock().unwrap_or_else(|error| error.into_inner());
            if memo.len() >= FINGERPRINT_CAPACITY {
                memo.retain(|_, (at, _)| now.saturating_duration_since(*at) < FINGERPRINT_REUSE);
            }
            if memo.len() < FINGERPRINT_CAPACITY {
                memo.insert(dir.clone(), (now, value));
            }
            value
        };
        dir.hash(&mut hasher);
        value.hash(&mut hasher);
    }
    hasher.finish()
}

fn fingerprint_dir(dir: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    std::fs::metadata(dir)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .hash(&mut hasher);
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut names: Vec<_> = entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names.hash(&mut hasher);
        for name in names {
            std::fs::metadata(dir.join(name).join("SKILL.md"))
                .ok()
                .and_then(|meta| meta.modified().ok())
                .hash(&mut hasher);
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_discovery_parses_supported_descriptions() {
        {
            let root = tempfile::tempdir().expect("tempdir");
            let alpha = root.path().join("alpha");
            let beta = root.path().join("beta");
            std::fs::create_dir_all(&alpha).expect("mkdir alpha");
            std::fs::create_dir_all(&beta).expect("mkdir beta");
            std::fs::write(
                alpha.join("SKILL.md"),
                "---\nname: alpha\ndescription: Does the alpha thing.\n---\n# alpha\n",
            )
            .expect("write alpha");
            std::fs::write(beta.join("SKILL.md"), "# beta, no frontmatter\n").expect("write beta");
            std::fs::create_dir_all(root.path().join("empty")).expect("mkdir empty");
            let found = discover(&[root.path().to_path_buf()]);
            assert_eq!(
                found,
                vec![
                    SessionSkill {
                        name: "alpha".to_string(),
                        description: Some("Does the alpha thing.".to_string()),
                    },
                    SessionSkill {
                        name: "beta".to_string(),
                        description: None,
                    },
                ]
            );
        }

        {
            assert_eq!(
                frontmatter_description("---\ndescription: >-\n  Line one\n  line two.\n---\n"),
                Some("Line one line two.".to_string())
            );
            assert_eq!(
                frontmatter_description("---\ndescription: \"Quoted one.\"\n---\n"),
                Some("Quoted one.".to_string())
            );
            assert_eq!(frontmatter_description("# no frontmatter\n"), None);
        }

        {
            let dirs = skill_dirs(
                Harness::Agy,
                Some("/profiles/acct/.gemini/antigravity-cli"),
                None,
                "/repo/sub",
            );
            assert!(dirs.contains(&PathBuf::from("/repo/sub/.agents/skills")));
            assert!(dirs.contains(&PathBuf::from("/profiles/acct/.gemini/config/skills")));
            assert!(dirs.contains(&PathBuf::from("/profiles/acct/.agents/skills")));
        }
    }
}
