//! `tm setup pin` commands for setting and inspecting human PIN credentials.

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::human_auth::{biometrics_available, clear_pin, load_pin, save_pin};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinAction {
    Set,
    Status { json: bool },
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinRequest {
    pub action: PinAction,
}

#[derive(Debug, Serialize)]
struct PinStatusOutput {
    biometrics_available: bool,
    pin_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at_ms: Option<u64>,
}

pub fn run(request: PinRequest) -> Result<i32> {
    match request.action {
        PinAction::Set => {
            let p1 = rpassword::prompt_password("New PIN (min 4 characters): ")
                .context("read new PIN")?;
            if p1.trim().len() < 4 {
                bail!("PIN must be at least 4 characters long");
            }
            let p2 =
                rpassword::prompt_password("Confirm PIN: ").context("read PIN confirmation")?;
            if p1 != p2 {
                bail!("PINs do not match");
            }
            save_pin(&p1)?;
            println!("PIN configured successfully.");
            if let Ok(repo) = crate::global_context::context_repo()
                && repo.join("accounts").is_dir()
            {
                println!("Note: run `tm context publish` to deploy this PIN across your fleet.");
            }
            Ok(0)
        }
        PinAction::Status { json } => {
            let bio = biometrics_available();
            let pin_record = load_pin()?;
            let has_pin = pin_record.is_some();
            let updated_at_ms = pin_record.as_ref().map(|r| r.updated_at_ms);

            if json {
                let out = PinStatusOutput {
                    biometrics_available: bio,
                    pin_configured: has_pin,
                    updated_at_ms,
                };
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!(
                    "Biometrics (Touch ID): {}",
                    if bio { "available" } else { "unavailable" }
                );
                if let Some(record) = pin_record {
                    println!(
                        "PIN: configured (updated {})",
                        crate::timeutil::format_timestamp_utc(record.updated_at_ms)
                    );
                } else {
                    println!("PIN: not configured");
                }
            }
            Ok(0)
        }
        PinAction::Clear => {
            clear_pin()?;
            println!("PIN cleared.");
            Ok(0)
        }
    }
}
