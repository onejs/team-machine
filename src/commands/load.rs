//! `tm machine load` CLI command.
//!
//! Inspects local load, governor status, paused jobs, and recent actions.

use anyhow::{Context, Result};

use super::federated::DaemonClient;
use crate::governor::LoadGovernorStatus;

#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub struct LoadRequest {
    #[arg(long, help = "Output machine and governor state as JSON")]
    pub json: bool,
    #[arg(long, help = "Inspect local machine directly without calling daemon")]
    pub local: bool,
    #[arg(long, conflicts_with_all = ["json", "local"], help = "Read only local VM memory pressure")]
    pub memory_pressure: bool,
    #[arg(long, hide = true, conflicts_with_all = ["json", "local", "memory_pressure"])]
    pub agent_screen_recording: bool,
}

pub(crate) fn daemon_status() -> Result<LoadGovernorStatus> {
    DaemonClient::load()?.get_json("/api/load")
}

pub fn run(request: LoadRequest) -> Result<i32> {
    if request.agent_screen_recording {
        println!(
            "{}",
            serde_json::json!(super::permissions::agent_screen_recording())
        );
        return Ok(0);
    }
    if request.memory_pressure {
        use crate::machine::MemoryPressureLevel;

        let pressure = crate::machine::current_vm_memory_pressure()
            .context("local VM memory pressure is unavailable")?;
        let level = match pressure {
            MemoryPressureLevel::Normal => "normal",
            MemoryPressureLevel::Warning => "warning",
            MemoryPressureLevel::Critical => "critical",
        };
        println!("{level}");
        return Ok(0);
    }
    if !request.local
        && let Ok(status) = daemon_status()
    {
        if request.json {
            println!("{}", serde_json::to_string_pretty(&status)?);
            return Ok(0);
        }
        print_status(&status);
        return Ok(0);
    }

    // Local-only sampling, or the daemon-offline fallback when the ask above
    // failed. --local never contacts the daemon, so it must not claim the
    // daemon is offline: that misreported a healthy daemon as down. Only the
    // failed ask earns "offline"; the deliberate skip reads "unqueried".
    let daemon = if request.local {
        "unqueried"
    } else {
        "offline"
    };
    let local_machine = crate::machine::Machine::load_or_init()?;
    let mut load = crate::machine::current_load();
    if let Some(load) = &mut load {
        load.agent_screen_recording = crate::commands::permissions::agent_screen_recording();
        load.disk_free_bytes = Some(crate::windows::disk_free_bytes(
            &crate::windows::local_policy()?,
        )?);
    }
    if request.json {
        let json = serde_json::json!({
            "machine_id": local_machine.id(),
            "machine_label": local_machine.label(),
            "load": load,
            "daemon": daemon,
        });
        println!("{}", serde_json::to_string_pretty(&json)?);
        return Ok(0);
    }

    println!(
        "machine   {} ({})",
        local_machine.id(),
        local_machine.label()
    );
    if let Some(load) = &load {
        println!("load      {}", format_load(load));
    }
    if request.local {
        println!("daemon    unqueried (local-only; governor status not requested)");
    } else {
        println!("daemon    offline (governor status unavailable)");
    }
    Ok(0)
}

fn print_status(status: &LoadGovernorStatus) {
    println!("machine   {} ({})", status.machine_id, status.machine_label);
    if let Some(load) = &status.load {
        println!("load      {}", format_load(load));
    }
    let gov = &status.governor;
    println!(
        "governor  enabled={}  floor={:.0}%  ceiling={:.0}%  window={}s  cooldown={}s",
        gov.enabled,
        gov.floor_idle_percent,
        gov.ceiling_peer_idle_percent,
        gov.sustained_window_seconds,
        gov.cooldown_seconds,
    );
    if let Some(start_ms) = gov.sustained_start_ms {
        let now = crate::events::now_ms();
        let elapsed = now.saturating_sub(start_ms) / 1000;
        println!(
            "sustained under floor for {elapsed}s (window {}s)",
            gov.sustained_window_seconds
        );
    } else {
        println!("sustained healthy (not under floor)");
    }
    println!("classes   {}", gov.heavy_classes.join(", "));
    let quota = match gov.idle_quota_healthy {
        Some(true) => "healthy",
        Some(false) => "unhealthy (alert suppressed)",
        None => "not checked yet",
    };
    println!(
        "idle      alert above {:.0}% mean over {}s, quota {quota}",
        gov.idle_alert_threshold_percent, gov.idle_alert_window_seconds,
    );
    let now = crate::events::now_ms();
    for window in &gov.idle_windows {
        println!(
            "  {} mean {:.1}% over {}s{}",
            window.machine_id,
            window.mean_idle_percent,
            now.saturating_sub(window.window_start_ms) / 1000,
            window
                .last_alert_ms
                .map(|at| format!(
                    ", alerted {} ago",
                    crate::commands::format_age(now.saturating_sub(at))
                ))
                .unwrap_or_default(),
        );
    }

    if gov.jobs.is_empty() {
        println!("jobs      none");
    } else {
        println!("jobs      {} governed job(s):", gov.jobs.len());
        let now = crate::events::now_ms();
        for job in &gov.jobs {
            let priority = match job.paused_at_ms {
                Some(at) => format!("paused for {}s", now.saturating_sub(at) / 1000),
                None => "running".to_string(),
            };
            println!(
                "  pid={} kind={} comm={} session={} (messaged {}s ago, {priority})",
                job.root_pid,
                job.heavy_kind,
                job.comm,
                job.session_id,
                now.saturating_sub(job.warned_at_ms) / 1000,
            );
        }
    }

    if gov.recent_actions.is_empty() {
        println!("actions   none");
    } else {
        println!("actions   {} recent action(s):", gov.recent_actions.len());
        for action in &gov.recent_actions {
            let age_ms = crate::events::now_ms().saturating_sub(action.ts_ms);
            println!(
                "  {:>4} ago  {:16}  pid={:<6} comm={:<14} session={}  reason: {}",
                crate::commands::format_age(age_ms),
                action.action,
                action.pid,
                action.comm,
                action.session_id,
                action.reason
            );
        }
    }
}

fn format_load(load: &crate::machine::MachineLoad) -> String {
    fn pct(v: Option<f64>) -> String {
        v.map_or_else(|| "?".to_string(), |v| format!("{v:.0}%"))
    }
    format!(
        "cpu_idle={} gpu_busy={} mem_available={} disk_free={} home_disk_free={} live_sessions={}",
        pct(load.cpu_idle_percent),
        pct(load.gpu_busy_percent),
        load.memory_available_bytes
            .map_or_else(|| "?".to_string(), |b| format!("{}MB", b / (1024 * 1024))),
        load.disk_free_bytes.map_or_else(
            || "?".to_string(),
            |b| format!("{}GiB", b / (1024 * 1024 * 1024))
        ),
        load.home_disk_free_bytes.map_or_else(
            || "?".to_string(),
            |b| format!("{}GiB", b / (1024 * 1024 * 1024))
        ),
        load.live_sessions
            .map_or_else(|| "?".to_string(), |s| s.to_string()),
    )
}
