//! read an existing cloud command through the requesting machine's local daemon.

use anyhow::{Result, ensure};

pub fn show(command_id: &str, json: bool) -> Result<i32> {
    ensure!(
        !command_id.is_empty()
            && command_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "command id must contain only letters, digits, hyphens or underscores"
    );
    let client = crate::commands::federated::DaemonClient::load_without_waiting()?;
    let response: crate::fleet::CommandResponse = client.get_json_with_timeout(
        &format!("/api/cloud/commands/{command_id}"),
        std::time::Duration::from_secs(10),
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        println!("cloud command {}", response.command_id);
        if let Some(acknowledged_at_ms) = response.acknowledged_at_ms {
            println!("owner acknowledged at: {acknowledged_at_ms}");
        }
        if response.state == crate::fleet::CommandState::AckedApplied {
            println!("acked-applied");
            if let Some(result) = &response.result {
                println!("{}", serde_json::to_string_pretty(result)?);
            }
        }
    }
    if response.state == crate::fleet::CommandState::Pending {
        eprintln!(
            "no owner acknowledgement is available; the receipt may be pending or missing from \
             this requesting machine's view; execution is unconfirmed"
        );
        return Ok(crate::fleet::FleetErrorCode::EnqueuedUnacknowledged.cli_exit());
    }
    match response.require_applied() {
        Ok(_) => Ok(0),
        Err(error) => {
            eprintln!("{error}");
            Ok(error.code.cli_exit())
        }
    }
}
