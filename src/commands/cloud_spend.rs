//! Inspect and deliberately override the cloud write circuit.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpendResponse {
    #[serde(rename = "networkID")]
    network_id: String,
    #[serde(default)]
    previous: Option<SpendStatus>,
    status: SpendStatus,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpendStatus {
    source: String,
    limits: SpendLimits,
    usage: SpendUsage,
    retry_at_ms: SpendRetry,
    updated_at_ms: Option<u64>,
    updated_by: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpendLimits {
    window_ms: u64,
    window_units: u64,
    day_ms: u64,
    day_units: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpendUsage {
    window_started_ms: u64,
    window_units: u64,
    day_started_ms: u64,
    day_units: u64,
}

#[derive(Debug, Deserialize)]
struct SpendRetry {
    window: Option<u64>,
    day: Option<u64>,
}

pub fn inspect(json: bool) -> Result<i32> {
    request(reqwest::Method::GET, None, json)
}

pub fn set(window_units: u64, day_units: u64, confirm_network: &str, json: bool) -> Result<i32> {
    let config = operator_config()?;
    require_confirmation(&config.network_id, confirm_network)?;
    request_with_config(
        &config,
        reqwest::Method::PUT,
        Some(serde_json::json!({
            "confirmNetworkID": config.network_id,
            "windowUnits": window_units,
            "dayUnits": day_units,
        })),
        json,
    )
}

pub fn reset(confirm_network: &str, json: bool) -> Result<i32> {
    let config = operator_config()?;
    require_confirmation(&config.network_id, confirm_network)?;
    request_with_config(
        &config,
        reqwest::Method::DELETE,
        Some(serde_json::json!({ "confirmNetworkID": config.network_id })),
        json,
    )
}

fn request(method: reqwest::Method, body: Option<serde_json::Value>, json: bool) -> Result<i32> {
    let config = operator_config()?;
    request_with_config(&config, method, body, json)
}

fn request_with_config(
    config: &crate::cloud_outbox::CloudWriterConfig,
    method: reqwest::Method,
    body: Option<serde_json::Value>,
    json: bool,
) -> Result<i32> {
    let bytes = operator_request(config, "spend", method, body)?;
    if json {
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).context("decode cloud spend response")?;
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }
    let response: SpendResponse =
        serde_json::from_slice(&bytes).context("decode cloud spend response")?;
    println!("cloud spend {}", response.network_id);
    if let Some(previous) = &response.previous {
        print_status("previous", previous);
        print_status("current", &response.status);
    } else {
        print_status("current", &response.status);
    }
    Ok(0)
}

pub(crate) fn task_writes(paused: Option<bool>, confirm: Option<&str>) -> Result<i32> {
    #[derive(Deserialize)]
    struct TaskWriteState {
        #[serde(rename = "networkID")]
        network_id: String,
        paused: bool,
    }

    let config = operator_config()?;
    let (method, body) = if let Some(paused) = paused {
        require_confirmation(
            &config.network_id,
            confirm.context("--confirm is required")?,
        )?;
        (
            reqwest::Method::PUT,
            Some(serde_json::json!({ "confirmNetworkID": config.network_id, "paused": paused })),
        )
    } else {
        (reqwest::Method::GET, None)
    };
    let bytes = operator_request(&config, "task-writes", method, body)?;
    let result: TaskWriteState =
        serde_json::from_slice(&bytes).context("decode cloud task write state")?;
    anyhow::ensure!(
        result.network_id == config.network_id
            && paused.is_none_or(|paused| result.paused == paused),
        "cloud task write state did not confirm the requested change"
    );
    println!(
        "cloud task writes are {} on {}",
        if result.paused { "paused" } else { "enabled" },
        result.network_id
    );
    Ok(0)
}

fn operator_request(
    config: &crate::cloud_outbox::CloudWriterConfig,
    route: &str,
    method: reqwest::Method,
    body: Option<serde_json::Value>,
) -> Result<Vec<u8>> {
    let token = config
        .enrollment_auth_token
        .as_deref()
        .context("cloud control requires this network's operator credential")?;
    let client = crate::http::blocking(Duration::from_secs(30))?;
    let mut request = client
        .request(
            method,
            format!("{}/{route}", config.origin.trim_end_matches('/')),
        )
        .bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request
        .send()
        .with_context(|| format!("request cloud {route}"))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .with_context(|| format!("read cloud {route} response"))?;
    if !status.is_success() {
        bail!(
            "cloud {route} request failed ({status}): {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    Ok(bytes.to_vec())
}

fn operator_config() -> Result<crate::cloud_outbox::CloudWriterConfig> {
    let config = crate::cloud_outbox::CloudWriterConfig::load_installed()?
        .context("cloud writer is not configured")?;
    if !config.approves_device_enrollments || config.enrollment_auth_token.is_none() {
        bail!("cloud control is available only on the network's operator machine");
    }
    Ok(config)
}

fn require_confirmation(network_id: &str, confirmed: &str) -> Result<()> {
    if confirmed != network_id {
        bail!("--confirm must equal the target network id `{network_id}`");
    }
    Ok(())
}

fn print_status(label: &str, status: &SpendStatus) {
    println!("  {label}: {}", status.source);
    println!(
        "    window: {}/{} units since {} ({} ms)",
        status.usage.window_units,
        status.limits.window_units,
        status.usage.window_started_ms,
        status.limits.window_ms
    );
    println!(
        "    day:    {}/{} units since {} ({} ms)",
        status.usage.day_units,
        status.limits.day_units,
        status.usage.day_started_ms,
        status.limits.day_ms
    );
    if let Some(retry) = status.retry_at_ms.window {
        println!("    window retry at: {retry}");
    }
    if let Some(retry) = status.retry_at_ms.day {
        println!("    day retry at: {retry}");
    }
    if let (Some(updated_at), Some(updated_by)) = (status.updated_at_ms, &status.updated_by) {
        println!("    override: {updated_by} at {updated_at}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_accepts_the_edge_network_id_contract() {
        let response: SpendResponse = serde_json::from_value(serde_json::json!({
            "networkID": "net-one",
            "status": {
                "source": "compiled-default",
                "limits": {
                    "windowMs": 300_000,
                    "windowUnits": 10_000,
                    "dayMs": 86_400_000,
                    "dayUnits": 100_000
                },
                "usage": {
                    "windowStartedMs": 0,
                    "windowUnits": 0,
                    "dayStartedMs": 0,
                    "dayUnits": 0
                },
                "retryAtMs": { "window": null, "day": null },
                "updatedAtMs": null,
                "updatedBy": null
            }
        }))
        .unwrap();

        assert_eq!(response.network_id, "net-one");
    }
}
