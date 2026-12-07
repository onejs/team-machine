use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct CompactAtRequest {
    pub session: String,
    pub tokens: u64,
    pub json: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct CompactAtStatus {
    pub session: String,
    pub compact_at: u64,
    pub applied_compact_at: Option<u64>,
    pub application: String,
}

pub fn run(request: CompactAtRequest) -> Result<i32> {
    if request.tokens == 0 {
        bail!("compact_at must be greater than zero");
    }
    let id = crate::session::resolve_id(&request.session).unwrap_or(request.session);
    // an old id names the agent; the control lands on its current run.
    let id = crate::succession::current(&id)?;
    let client = crate::commands::federated::DaemonClient::load_for_session(&id)?;
    let status: CompactAtStatus = client.post_json(
        &crate::commands::federated::session_path(&id, "compact-at"),
        &serde_json::json!({"tokens": request.tokens}),
    )?;
    if request.json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        println!(
            "{}: compact at {} tokens; {}",
            status.session, status.compact_at, status.application
        );
    }
    Ok(0)
}

pub(crate) fn apply(id: &str, tokens: u64) -> Result<CompactAtStatus> {
    if tokens == 0 {
        bail!("compact_at must be greater than zero");
    }
    crate::session::mutate_record(id, |record| {
        let support = crate::launch_plan::compaction_support(record.harness.as_str());
        if support.starts_with("no native") {
            bail!("{support}; session limit unchanged");
        }
        if let Some(setting) = record
            .launch_receipt
            .as_ref()
            .and_then(|r| r.compaction.as_ref())
            && tokens >= setting.context_window
        {
            bail!(
                "compact_at must be below context_window ({})",
                setting.context_window
            );
        }
        record.compact_at = Some(tokens);
        record.compact_at_override = Some(tokens);
        Ok(CompactAtStatus {
            session: id.to_string(),
            compact_at: tokens,
            applied_compact_at: record.launch_receipt.as_ref().and_then(|r| r.compact_at),
            application: "applies on next harness resume or respawn; running harness is unchanged"
                .to_string(),
        })
    })
    .with_context(|| format!("update compaction limit for {id}"))?
}
