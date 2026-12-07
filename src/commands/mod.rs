/// Compact relative age (`12s` / `4m` / `2h` / `3d`) shared by the list,
/// history and session-list renderers.
/// Clip to `max` chars, ending in an ellipsis when shortened.
pub(crate) fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let head: String = value.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

/// Collapse whitespace to one line, then clip to `max` chars.
pub(crate) fn truncate_one_line(value: &str, max: usize) -> String {
    truncate(&value.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

pub(crate) fn format_age(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86400 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86400)
    }
}

pub mod account;
pub mod account_login_audit;
pub mod alert;
pub mod artifacts;
mod artifacts_history;
pub mod attach;
pub mod attachments;
pub mod attribution;
pub mod canary;
pub mod cf_provision;
pub mod changes;
pub mod checkpoint;
pub mod cloud_command;
pub mod cloud_device;
pub mod cloud_spend;
pub mod cloud_writer;
pub mod connect;
pub mod context;
pub mod context_manager;
pub mod control_verbs;
pub mod daemon;
// systemd unit rendering, escaping, and state parsing are pure, so they compile
// and are unit-tested on every platform; only the module's `effects` submodule
// is Linux-only. That keeps macOS CI covering the escaping rules a Linux box
// depends on.
pub mod app_feedback;
pub mod compact_at;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod daemon_systemd;
pub mod daemon_tunnel;
pub mod doctor;
pub mod drift;
pub mod execution;
pub mod federated;
pub mod finish;
pub mod finish_notice;
pub mod gui;
pub mod handoff;
pub mod history;
pub mod inbox;
pub mod input;
pub mod latest;
pub mod list;
pub mod load;
pub mod machine;
pub mod mail;
pub(crate) mod mcp;
pub mod messenger;
pub mod messenger_ingress;
pub mod model_api;
pub mod network;
pub mod new;
pub mod origin;
pub mod output;
pub mod pause;
pub mod permissions;
pub mod pin;
pub mod prompts;
pub mod recovery;
pub mod release_update;
pub mod respawn;
pub mod resume;
pub mod retention;
pub mod scheduled_commands;
pub mod search;
pub mod secret;
pub mod session_settings;
pub mod setup;
pub mod setup_git;
pub mod setup_shell;
pub mod share;
pub mod skills;
pub mod source;
pub mod spawn;
pub mod spawn_files;
pub mod status;
pub mod summary;
pub mod tail;
pub mod tasks;
pub mod throttle;
pub mod transcript;
pub mod turns;
pub mod usage;
pub mod wait;
pub mod whoami;
pub mod window;
pub mod workflow;
pub mod worktree;
fn print_table<const N: usize>(rows: &[[String; N]]) {
    let mut widths = [0; N];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    for row in rows {
        let cells = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ");
        println!("{}", cells.trim_end());
    }
}
