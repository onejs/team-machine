//! paths that open tasks declare in their text (handoffs, notes, bodies).
//! a sweep keeps a tree that an open task names, or that holds a named path,
//! until the task is done or canceled; only exact absolute paths count, so an
//! idle sibling the task never names stays reclaimable.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// every absolute path token in the records of open tasks, from the task
/// authority. `Err` means it could not be read, which callers treat as
/// "custody unknown".
pub(crate) fn open_task_paths() -> Result<Vec<PathBuf>> {
    let paths: Vec<String> = crate::task_store::custody_paths()?;
    Ok(paths.into_iter().map(PathBuf::from).collect())
}

pub(crate) fn declared_paths(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (start, _) in text.match_indices('/') {
        let boundary = text[..start]
            .chars()
            .next_back()
            .is_none_or(|before| before.is_whitespace() || "`'\"([=,<".contains(before));
        if !boundary {
            continue;
        }
        let token: String = text[start..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !"`'\"<>)]},;|".contains(*c))
            .collect();
        let token = token.trim_end_matches(['.', ':']);
        if token.matches('/').count() >= 2 {
            found.push(token.to_owned());
        }
    }
    found
}

/// the declared path that keeps `tree`: the tree itself or anything inside it.
pub(crate) fn declared_inside<'a>(declared: &'a [PathBuf], tree: &Path) -> Option<&'a PathBuf> {
    declared.iter().find(|path| path.starts_with(tree))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_exact_paths_and_keeps_ancestors_of_nested_ones() {
        let declared = declared_paths(
            "adopter owns `/vol/.scratch/run-a/out/deep/` and (/vol/.scratch/run-b).\nnot a/b/c or http://x/y",
        );
        assert_eq!(
            declared,
            ["/vol/.scratch/run-a/out/deep/", "/vol/.scratch/run-b"]
        );
        let declared: Vec<PathBuf> = declared.into_iter().map(PathBuf::from).collect();
        let kept = declared_inside(&declared, Path::new("/vol/.scratch/run-a"));
        assert!(kept.is_some());
        assert!(declared_inside(&declared, Path::new("/vol/.scratch/run-c")).is_none());
        assert!(declared_inside(&declared, Path::new("/vol/.scratch/run-b/out")).is_none());
    }
}
