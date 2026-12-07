//! harness registration for the shared LaunchServices-owned CuaDriver daemon.

use std::ffi::OsString;

use anyhow::Result;
use serde_json::json;

pub(crate) fn inject_mcp(command: &[OsString]) -> Result<Vec<OsString>> {
    let mut result = command.to_vec();
    if !cfg!(target_os = "macos") {
        return Ok(result);
    }
    let executable = crate::paths::login_home_dir()?
        .join(".local/bin/cua-driver")
        .to_string_lossy()
        .into_owned();
    match crate::harness::Harness::detect(command) {
        crate::harness::Harness::Claude => {
            let position = command
                .iter()
                .skip(1)
                .position(|arg| arg.to_string_lossy().starts_with('-'))
                .map_or(command.len(), |position| position + 1);
            result.splice(
                position..position,
                [
                    OsString::from("--mcp-config"),
                    OsString::from(
                        json!({"mcpServers":{"cua-driver":{"command":executable,"args":["mcp"]}}})
                            .to_string(),
                    ),
                ],
            );
        }
        crate::harness::Harness::Codex => {
            let value = format!(
                "mcp_servers.cua-driver={{command={},args=[\"mcp\"]}}",
                toml::Value::String(executable)
            );
            result.splice(1..1, [OsString::from("-c"), OsString::from(value)]);
        }
        _ => {}
    }
    Ok(result)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn computer_driver_injection_preserves_harness_arguments() {
        {
            let command = ["claude", "a prompt", "--model", "test"].map(OsString::from);
            let result = inject_mcp(&command).unwrap();
            assert_eq!(&result[..2], &command[..2]);
            assert_eq!(result[2], "--mcp-config");
            let config: serde_json::Value =
                serde_json::from_str(&result[3].to_string_lossy()).unwrap();
            assert_eq!(config["mcpServers"]["cua-driver"]["args"], json!(["mcp"]));
            assert_eq!(
                config["mcpServers"]["cua-driver"]["command"],
                crate::paths::login_home_dir()
                    .unwrap()
                    .join(".local/bin/cua-driver")
                    .to_string_lossy()
                    .as_ref()
            );
            assert_eq!(&result[4..], &command[2..]);
        }

        {
            let command = ["codex", "--model", "test"].map(OsString::from);
            let result = inject_mcp(&command).unwrap();
            assert_eq!(result[0], command[0]);
            assert_eq!(result[1], "-c");
            let config: toml::Value = toml::from_str(&result[2].to_string_lossy()).unwrap();
            assert_eq!(
                config["mcp_servers"]["cua-driver"]["args"][0].as_str(),
                Some("mcp")
            );
            assert_eq!(
                config["mcp_servers"]["cua-driver"]["command"].as_str(),
                Some(
                    crate::paths::login_home_dir()
                        .unwrap()
                        .join(".local/bin/cua-driver")
                        .to_string_lossy()
                        .as_ref()
                )
            );
            assert_eq!(&result[3..], &command[1..]);
        }
    }
}
