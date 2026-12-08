//! `tm session` — local session and machine identity.
//!
//! Returns the current `$TM_SESSION` identity (session id, slug when recorded,
//! parent id) and local machine identity (machine id and user-assigned label)
//! without contacting cloud endpoints, making model calls, exposing keys/secrets,
//! or mutating session/machine lifecycle.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub struct WhoamiRequest {
    #[arg(long, help = "Output identity as JSON")]
    pub json: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WhoamiOutput {
    pub session_id: Option<String>,
    pub slug: Option<String>,
    pub parent_id: Option<String>,
    pub machine_id: String,
    pub machine_label: String,
}

pub fn run(request: WhoamiRequest) -> Result<i32> {
    let output = resolve_identity()?;
    if request.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        print_human(&output);
    }
    Ok(0)
}

pub fn resolve_identity() -> Result<WhoamiOutput> {
    let session_id = match std::env::var_os("TM_SESSION") {
        None => None,
        Some(raw) => {
            let val = raw
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("TM_SESSION is not valid UTF-8"))?;
            if val.is_empty() {
                bail!("TM_SESSION must not be empty");
            }
            crate::paths::validate_session_id(val)
                .with_context(|| format!("malformed TM_SESSION `{val}`"))?;
            Some(val.to_string())
        }
    };

    let (slug, parent_id) = match &session_id {
        Some(id) => match crate::session::load_live_record(id) {
            Ok(record) => (
                record.slug.filter(|s| !s.trim().is_empty()),
                record.parent_id.filter(|s| !s.trim().is_empty()),
            ),
            Err(_) => (None, None),
        },
        None => (None, None),
    };

    let machine = crate::machine::Machine::load_existing().context("loading machine identity")?;
    let machine_id = machine.id().to_string();
    let machine_label = machine.label().to_string();

    Ok(WhoamiOutput {
        session_id,
        slug,
        parent_id,
        machine_id,
        machine_label,
    })
}

pub fn format_human(output: &WhoamiOutput) -> String {
    let mut out = String::new();
    if let Some(session_id) = &output.session_id {
        out.push_str(&format!("session   {session_id}\n"));
        if let Some(slug) = &output.slug {
            out.push_str(&format!("slug      {slug}\n"));
        }
        if let Some(parent_id) = &output.parent_id {
            out.push_str(&format!("parent    {parent_id}\n"));
        }
    } else {
        out.push_str("session   no current session\n");
    }
    out.push_str(&format!(
        "machine   {} ({})\n",
        output.machine_id, output.machine_label
    ));
    out
}

fn print_human(output: &WhoamiOutput) {
    print!("{}", format_human(output));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::EnvGuard;
    use std::fs;

    #[test]
    fn whoami_requires_a_valid_session_identity() {
        {
            let mut guard = EnvGuard::new();
            guard.set_var("TM_SESSION", "bad session id with spaces");
            let err = resolve_identity().expect_err("malformed session id with spaces must fail");
            assert!(err.to_string().contains("malformed TM_SESSION"));

            guard.set_var("TM_SESSION", "../traversal");
            let err = resolve_identity().expect_err("path traversal in TM_SESSION must fail");
            assert!(err.to_string().contains("malformed TM_SESSION"));

            guard.set_var("TM_SESSION", "");
            let err = resolve_identity().expect_err("empty TM_SESSION must fail");
            assert!(err.to_string().contains("must not be empty"));
        }

        {
            let mut guard = EnvGuard::new();
            let home = tempfile::tempdir().expect("isolated home");
            guard.set_var("TM_HOME", home.path());
            guard.set_var("TM_SESSION", "p042");
            crate::machine::Machine::load_or_init().expect("initialize test machine identity");

            let sessions_dir = home.path().join("sessions");
            fs::create_dir_all(&sessions_dir).expect("create sessions dir");
            let record = serde_json::json!({
                "id": "p042",
                "pid": std::process::id(),
                "command": ["sh"],
                "cwd": home.path().to_string_lossy(),
                "scope": "test",
                "harness": "shell",
                "started_at_ms": 1000,
                "slug": "inspect-identity",
                "parent_id": "p001",
                "state": "running"
            });
            fs::write(
                sessions_dir.join("p042.json"),
                serde_json::to_vec(&record).unwrap(),
            )
            .expect("write session record");

            let identity = resolve_identity().expect("resolve identity with record");
            assert_eq!(identity.session_id.as_deref(), Some("p042"));
            assert_eq!(identity.slug.as_deref(), Some("inspect-identity"));
            assert_eq!(identity.parent_id.as_deref(), Some("p001"));

            let json = serde_json::to_value(&identity).expect("serialize identity");
            assert_eq!(json["session_id"], "p042");
            assert_eq!(json["slug"], "inspect-identity");
            assert_eq!(json["parent_id"], "p001");
        }
    }
}
