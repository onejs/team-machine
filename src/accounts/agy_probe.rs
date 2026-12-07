//! Antigravity revalidation probe. [`probe_model_turn`] spends one minimal
//! `agy --print` turn against one model, so an explicit `tm account refresh`
//! can revalidate a quota refusal the provider already lifted; only an
//! explicit refresh runs it, because each run spends a sliver of the window
//! it measures. It bounds the whole exchange and always reaps the child.
//! The `/usage` reading lives in harness/agy.ts.

use std::collections::BTreeMap;
use std::process::ExitStatus;
use std::time::Duration;

use anyhow::{Result, bail};

use super::{apply_probe_env, real_cli_command, run_bounded_probe};

/// What one revalidation turn proved about the probed model.
pub(crate) enum AgyProbeOutcome {
    /// The provider served the turn: the model's quota is back.
    Available,
    /// The provider refused the turn for quota. The message is the refusal
    /// line, which names the reset when the provider gives one.
    Refused { message: String },
}

/// Run one minimal turn on `model` (`None` is the default model, what a bare
/// run launches). Bounded by `timeout` for the whole exchange, descendants
/// and pipe reads included; the child is always reaped before returning.
pub(crate) fn probe_model_turn(
    env: &BTreeMap<String, String>,
    model: Option<&str>,
    timeout: Duration,
) -> Result<AgyProbeOutcome> {
    let mut command = real_cli_command("agy");
    if let Some(model) = model {
        command.arg("--model").arg(model);
    }
    // no --effort: orchestrator models reject the flag, and a two-token reply
    // costs the same at any effort
    command.arg("--print").arg("Reply with exactly: ok");
    apply_probe_env(&mut command, env.clone());
    let (status, stdout, stderr) = run_bounded_probe(command, timeout, "agy --print probe")?;
    classify(status, &stdout, &stderr)
}

fn classify(status: ExitStatus, stdout: &str, stderr: &str) -> Result<AgyProbeOutcome> {
    // the provider's refusal wins over the exit code: a banner on a zero
    // exit still refuses the model. a failed turn without one is only ever
    // inconclusive, never availability.
    let banner = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find(|line| crate::harness_filter::is_hard_provider_limit(line));
    if let Some(line) = banner {
        return Ok(AgyProbeOutcome::Refused {
            message: line.to_string(),
        });
    }
    if status.success() {
        return Ok(AgyProbeOutcome::Available);
    }
    bail!(
        "agy --print probe exited {status}: {}",
        stderr
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .unwrap_or("(no output)")
            .trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn exited(code: i32) -> ExitStatus {
        ExitStatus::from_raw(code << 8)
    }

    #[test]
    fn agy_quota_parser_distinguishes_refusals_from_discussion() {
        // The exact banner a live probe meets on a capped model (r32337,
        // 2026-09-16): the refusal line carries its own reset countdown.
        {
            let banner = "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h58m25s.";
            let outcome = classify(exited(1), "", banner).expect("banner classifies");
            assert!(
                matches!(outcome, AgyProbeOutcome::Refused { message } if message == banner),
                "the banner must re-record, not clear"
            );
        }

        // Ordinary prose about quotas is not a provider refusal, so it must
        // never keep a reset model refused.
        {
            let outcome = classify(exited(0), "we reached our quota of tests for today", "")
                .expect("prose classifies");
            assert!(matches!(outcome, AgyProbeOutcome::Available));
        }
    }
}
