//! `tm finish-notice <session> --off|--on` — a parent's switch for the
//! automatic message a child sends when it finishes.
//!
//! Muting changes only that message. The finish still records the result and
//! handoff, cancels the child's waits and cleans up its resources, so a parent
//! reads the outcome with `tm wait` or `tm show`. A child's errors and launch
//! failures keep notifying.

use anyhow::{Context, Result, bail};

use crate::session;

#[derive(Debug, Clone)]
pub struct FinishNoticeRequest {
    pub session: String,
    pub off: bool,
    pub on: bool,
}

pub fn run(request: FinishNoticeRequest) -> Result<i32> {
    if request.off == request.on {
        bail!("pass exactly one of --off or --on");
    }
    let id = session::resolve_id(&request.session)
        .with_context(|| format!("no session `{}` on this machine", request.session))?;
    // an old id names the agent; the control lands on its current run.
    let id = crate::succession::current(&id)?;
    let muted = request.off;
    let record = session::mutate_record(&id, |record| {
        record.finish_notice_muted = muted;
        record.clone()
    })
    .with_context(|| {
        format!(
            "no local record for {id}; for a session on another machine run \
             `tm run --machine <machine> --wait -- tm finish-notice {id} --{}`",
            if muted { "off" } else { "on" }
        )
    })?;
    let parent = record
        .parent_id
        .as_deref()
        .or(record.spawner_id.as_deref())
        .unwrap_or("its launcher");
    if muted {
        println!(
            "{id}: routine finish notices to {parent} are off. The result is recorded (`tm wait`, `tm show`)"
        );
    } else {
        println!("{id}: routine finish notices to {parent} are on");
    }
    if record.finished_at_ms.is_some() && record.finish_notified_at_ms.is_some() {
        println!("it already finished; the change applies to its next finish");
    }
    Ok(0)
}
