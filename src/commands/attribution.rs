//! `tm git why commit <commit>`, `tm git why line <path:line>`, `tm git why commits <session>`:
//! the M2 attribution CLI surface over [`crate::attribution`].

use super::truncate_one_line as truncate;
use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::attribution::{self, SessionLink, WhyResult};
use crate::cli::{CommitsRequest, ExplainRequest, WhyRequest};

pub fn run_why(request: WhyRequest) -> Result<i32> {
    // Resolve to the git toplevel so the session-scope filter (which compares
    // absolute session cwds) works. Without this the default `.` never
    // `starts_with` an absolute cwd and every session is dropped → "unknown".
    let start = request.repo.clone().unwrap_or_else(|| PathBuf::from("."));
    let repo = crate::git::toplevel(&start)
        .or_else(|| std::fs::canonicalize(&start).ok())
        .unwrap_or(start);
    let result = attribution::why(&repo, &request.rev)?;
    emit_why(&result, request.json)
}

pub fn run_explain(request: ExplainRequest) -> Result<i32> {
    let (path, line) = parse_target(&request.target)?;
    let explained = attribution::explain(&path, line)?;

    if request.json {
        let value = serde_json::json!({
            "target": request.target,
            "explained": explained,
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }

    match explained {
        attribution::Explained::Uncommitted { path, line } => {
            // Honest: the line is dirty, so blaming a commit would be a lie.
            println!("## explain {path}:{line} → working tree (uncommitted)");
            println!(
                "line {line} is changed in the working tree (not yet committed) — \
                 no commit attribution yet."
            );
            println!(
                "see the edit with `git diff -- {path}`, or which session owns it \
                 with `tm show changes <session>`."
            );
            Ok(0)
        }
        attribution::Explained::Committed {
            sha,
            dirty_file,
            why,
        } => {
            println!("## explain {}:{} → {}", path.display(), line, short(&sha));
            if dirty_file {
                println!(
                    "note: {} has uncommitted changes — blame is for line {line} as it \
                     last stood in HEAD, which may differ from the line you see now.",
                    path.display()
                );
            }
            emit_why(&why, false)
        }
    }
}

pub fn run_commits(request: CommitsRequest) -> Result<i32> {
    // resolve live and archived records locally, then through the daemon.
    // preserve the caller's reference until resolution chooses the record id.
    let record = crate::commands::federated::resolve_session_record(&request.session)?;
    let id = record.id.clone();
    let links = attribution::commits_for_record(&record, request.limit)?;

    if request.json {
        println!("{}", serde_json::to_string_pretty(&links)?);
        return Ok(0);
    }

    let mut out = io::stdout().lock();
    writeln!(
        out,
        "## commits linked to session {id} ({} shown)",
        links.len()
    )?;
    for link in &links {
        writeln!(
            out,
            "{}  {:.2}  {}",
            short(&link.sha),
            link.confidence,
            link.subject
        )?;
        for reason in &link.reasons {
            writeln!(out, "    - {reason}")?;
        }
    }
    out.flush()?;
    Ok(0)
}

/// Render a [`WhyResult`] as text or JSON.
fn emit_why(result: &WhyResult, json: bool) -> Result<i32> {
    if json {
        println!("{}", serde_json::to_string_pretty(result)?);
        return Ok(0);
    }

    let mut out = io::stdout().lock();
    writeln!(out, "## why {}", short(&result.sha))?;
    writeln!(out, "subject: {}", result.subject)?;
    writeln!(out, "repo: {}", result.repo_root)?;
    if let Some(identity) = &result.identity {
        // both ids, intelligible in either direction: the authored original
        // and the newest landed copy, never one silently standing for both.
        if identity.originals.len() == 1 && identity.originals[0] == result.sha {
            writeln!(
                out,
                "identity: authored {} landed as {} ({}), ticket {}, record {}",
                short(&identity.originals[0]),
                short(&identity.landed),
                identity.kind,
                identity.ticket,
                short(&identity.record),
            )?;
        } else {
            writeln!(
                out,
                "identity: {} carries authored {} ({}), ticket {}, record {}",
                short(&identity.requested),
                identity
                    .originals
                    .iter()
                    .map(|sha| short(sha))
                    .collect::<Vec<_>>()
                    .join(", "),
                identity.kind,
                identity.ticket,
                short(&identity.record),
            )?;
        }
        if !identity.aliases.is_empty() {
            writeln!(
                out,
                "aliases: {}",
                identity
                    .aliases
                    .iter()
                    .map(|sha| short(sha))
                    .collect::<Vec<_>>()
                    .join(", ")
            )?;
        }
    }
    if let Some(workflow) = &result.workflow {
        writeln!(
            out,
            "workflow: {} ({})",
            workflow.workflow_id, workflow.run_id
        )?;
        if !workflow.worker_session_ids.is_empty() {
            writeln!(
                out,
                "workflow worker(s): {}",
                workflow.worker_session_ids.join(", ")
            )?;
        }
    }
    writeln!(out)?;

    let (strong, weak): (Vec<&SessionLink>, Vec<&SessionLink>) =
        result.links.iter().partition(|link| link.strong);

    if result.is_unknown() {
        writeln!(
            out,
            "unknown: no Team Machine session links to this commit with usable confidence."
        )?;
    } else {
        writeln!(out, "linked session(s):")?;
        for link in strong.iter().take(MAX_LINKS) {
            writeln!(
                out,
                "  {}  confidence {:.2}",
                link.session_id, link.confidence
            )?;
            for reason in &link.reasons {
                writeln!(out, "    - {reason}")?;
            }
            if !link.prompts.is_empty() {
                writeln!(out, "    prompts:")?;
                for prompt in link.prompts.iter().take(MAX_PROMPTS) {
                    writeln!(out, "      • {}", truncate(prompt, 160))?;
                }
                if link.prompts.len() > MAX_PROMPTS {
                    writeln!(out, "      … +{} more", link.prompts.len() - MAX_PROMPTS)?;
                }
            }
        }
        if strong.len() > MAX_LINKS {
            writeln!(
                out,
                "  … +{} more link(s) (use --json for all)",
                strong.len() - MAX_LINKS
            )?;
        }
    }

    if !weak.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "weak file-overlap candidates (not causal evidence; prompts via `tm show prompts <session>`):"
        )?;
        for link in weak.iter().take(MAX_LINKS) {
            writeln!(
                out,
                "  {}  ({:.2})  {}  [{} prompt(s)]",
                link.session_id,
                link.confidence,
                link.reasons.join("; "),
                link.prompt_count
            )?;
        }
        if weak.len() > MAX_LINKS {
            writeln!(
                out,
                "  … +{} more candidate(s) (use --json for all)",
                weak.len() - MAX_LINKS
            )?;
        }
    }
    out.flush()?;
    Ok(0)
}

/// Cap the human render so a busy repo doesn't dump hundreds of links /
/// prompts. `--json` keeps every link; only a strong link carries prompt text.
const MAX_LINKS: usize = 10;
const MAX_PROMPTS: usize = 8;

/// Split a `path:line` target. The path may itself contain colons on some
/// platforms, so the line number is taken from the final `:` segment.
fn parse_target(target: &str) -> Result<(PathBuf, usize)> {
    let (path, line) = target
        .rsplit_once(':')
        .with_context(|| format!("expected PATH:LINE, got `{target}`"))?;
    let line: usize = line
        .parse()
        .with_context(|| format!("`{line}` is not a line number in `{target}`"))?;
    if line == 0 {
        anyhow::bail!("line numbers are 1-based; got 0");
    }
    Ok((PathBuf::from(path), line))
}

fn short(sha: &str) -> String {
    sha.chars().take(10).collect()
}
