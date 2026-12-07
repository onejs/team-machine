//! `tm git why checkpoint create|inspect|list`, the M3a CLI surface over
//! [`crate::checkpoint`].

use super::truncate_one_line as truncate;
use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;

use crate::checkpoint::{self, Checkpoint};
use crate::cli::CheckpointRequest;

pub fn run(request: CheckpointRequest) -> Result<i32> {
    match request {
        CheckpointRequest::Create { rev, repo } => create(rev, repo),
        CheckpointRequest::Inspect { id, json } => inspect(id, json),
        CheckpointRequest::List { json } => list(json),
        CheckpointRequest::Fork { id, session, json } => fork(id, session, json),
    }
}

fn create(rev: String, repo: Option<PathBuf>) -> Result<i32> {
    let repo = repo.unwrap_or_else(|| PathBuf::from("."));
    let checkpoint = checkpoint::create(&repo, &rev)?;
    let path = checkpoint::write(&checkpoint)?;
    println!(
        "wrote checkpoint {} ({} linked session(s)) → {}",
        checkpoint.id,
        checkpoint.sessions.len(),
        path.display()
    );
    Ok(0)
}

fn inspect(id: String, json: bool) -> Result<i32> {
    let checkpoint = checkpoint::load(&id)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&checkpoint)?);
        return Ok(0);
    }
    render(&checkpoint)
}

fn render(checkpoint: &Checkpoint) -> Result<i32> {
    let mut out = io::stdout().lock();
    writeln!(out, "## checkpoint {}", checkpoint.id)?;
    writeln!(out, "commit:  {}", short(&checkpoint.commit_sha))?;
    writeln!(out, "subject: {}", checkpoint.commit_subject)?;
    writeln!(out, "repo:    {}", checkpoint.repo_root)?;
    writeln!(out)?;
    for bundle in &checkpoint.sessions {
        writeln!(
            out,
            "session {}  confidence {:.2}  ({} turn(s), {} change(s))",
            bundle.session_id,
            bundle.confidence,
            bundle.turns.len(),
            bundle.changes.len()
        )?;
        // surface the prompts that drove the linked session.
        for link in &checkpoint.attribution.links {
            if link.session_id == bundle.session_id {
                for prompt in &link.prompts {
                    writeln!(out, "    prompt: {}", truncate(prompt, 140))?;
                }
            }
        }
        for change in &bundle.changes {
            writeln!(
                out,
                "    change: {} {}",
                format!("{:?}", change.op).to_ascii_lowercase(),
                change.path
            )?;
        }
    }
    if checkpoint.sessions.is_empty() {
        writeln!(out, "(no linked sessions — attribution was unknown)")?;
    }
    out.flush()?;
    Ok(0)
}

fn list(json: bool) -> Result<i32> {
    let scope = crate::scope::resolve(&std::env::current_dir()?);
    let root = crate::paths::checkpoints_root(&scope)?;
    let mut ids = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            if entry.path().join("checkpoint.json").exists()
                && let Some(name) = entry.file_name().to_str()
            {
                ids.push(name.to_string());
            }
        }
    }
    ids.sort();

    if json {
        println!("{}", serde_json::to_string_pretty(&ids)?);
        return Ok(0);
    }
    let mut out = io::stdout().lock();
    writeln!(out, "## {} checkpoint(s) in scope {scope}", ids.len())?;
    for id in &ids {
        writeln!(out, "  {id}")?;
    }
    out.flush()?;
    Ok(0)
}

fn fork(id: String, session: Option<String>, json: bool) -> Result<i32> {
    let forked = checkpoint::fork(&id, session.as_deref())?;
    if json {
        println!("{}", serde_json::to_string_pretty(&forked)?);
        return Ok(0);
    }

    let mut out = io::stdout().lock();
    writeln!(
        out,
        "forked session {} from {} at event_seq {}",
        forked.id, forked.source_session_id, forked.event_seq
    )?;
    writeln!(out, "record:    {}", forked.record_path.display())?;
    writeln!(out, "events:    {}", forked.events_path.display())?;
    writeln!(out, "summaries: {}", forked.summaries_path.display())?;
    out.flush()?;
    Ok(0)
}

fn short(sha: &str) -> String {
    sha.chars().take(10).collect()
}
