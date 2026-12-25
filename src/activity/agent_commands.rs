//! the slash commands and skills a session offers, for the composer's menu. ACP agents announce theirs; claude and codex are read here, and neither read starts a turn.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::session::AgentCommand;

/// these open a dialog only the terminal can show, and it would hold the chat until someone closed it there. without an argument `goal` does too, but the menu leaves room to type one.
const TERMINAL_ONLY: [&str; 7] = [
    "autocompact",
    "config",
    "effort",
    "mcp",
    "model",
    "skill-doctor",
    "usage",
];

/// the list syncs to every client with its session, and a row shows one line of it.
const DESCRIPTION_CHARS: usize = 90;

/// codex keeps its own commands in its terminal and offers no list of them. these are the ones that open no picker.
const CODEX_COMMANDS: [(&str, &str); 2] = [
    ("compact", "Summarize the conversation to free up context"),
    (
        "init",
        "Create an AGENTS.md file with instructions for Codex",
    ),
];

pub fn record_claude_commands(
    session_id: String,
    claude: OsString,
    env: BTreeMap<String, String>,
    cwd: PathBuf,
) {
    std::thread::spawn(move || {
        let mut command = Command::new(claude);
        command
            .args(["-p", "--input-format", "stream-json"])
            .args(["--output-format", "stream-json", "--verbose"])
            .args(["--no-session-persistence", "--strict-mcp-config"])
            .current_dir(cwd);
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_none_or(|key| !env.contains_key(key)) {
                command.env_remove(key);
            }
        }
        command.envs(env);
        let request =
            br#"{"type":"control_request","request_id":"commands","request":{"subtype":"initialize"}}"#;
        let commands = match crate::session_resources::run_captured_with_kill_deadline(
            &mut command,
            &[request.as_slice(), b"\n"].concat(),
            Duration::from_secs(30),
        ) {
            Ok(captured) => decode_commands(&captured.output.stdout),
            Err(error) => {
                crate::tm_eprintln!("could not list claude's commands: {error}");
                return;
            }
        };
        if commands.is_empty() {
            crate::tm_eprintln!("claude listed no commands");
            return;
        }
        record_commands(&session_id, commands);
    });
}

/// `result` is the app-server's reply to the terminal's own `skills/list`.
pub(super) fn record_codex_commands(session_id: String, result: &Value) {
    let skills = result["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["skills"].as_array())
        .flatten()
        .filter(|skill| skill["enabled"] == true)
        .filter_map(|skill| {
            Some(AgentCommand {
                name: skill["name"].as_str()?.to_owned(),
                description: summary(
                    skill
                        .pointer("/interface/shortDescription")
                        .and_then(Value::as_str)
                        .or_else(|| skill["description"].as_str())
                        .unwrap_or_default(),
                ),
            })
        });
    let commands = CODEX_COMMANDS
        .map(|(name, description)| AgentCommand {
            name: name.to_owned(),
            description: description.to_owned(),
        })
        .into_iter()
        .chain(skills)
        .collect();
    std::thread::spawn(move || record_commands(&session_id, commands));
}

/// codex runs a skill named as `$skill` in a message, where the menu, like every other agent's, writes `/skill`.
pub fn codex_skill_prompt(session_id: &str, text: &str) -> anyhow::Result<Option<String>> {
    let command = text.trim_start_matches('/');
    let name = command.split_whitespace().next().unwrap_or_default();
    let skill = !CODEX_COMMANDS.iter().any(|(builtin, _)| *builtin == name)
        && crate::session::load_record(session_id)?
            .agent_commands
            .iter()
            .any(|command| command.name == name);
    Ok(skill.then(|| format!("${command}")))
}

fn record_commands(session_id: &str, commands: Vec<AgentCommand>) {
    if let Err(error) = crate::session::mutate_record(session_id, |record| {
        record.agent_commands = commands;
    }) {
        crate::tm_eprintln!("could not record the agent's commands: {error:#}");
    }
}

fn summary(description: &str) -> String {
    crate::commands::truncate_one_line(description, DESCRIPTION_CHARS)
}

fn decode_commands(stdout: &[u8]) -> Vec<AgentCommand> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|row| {
            let commands = row.pointer("/response/response/commands")?.as_array()?;
            Some(commands.iter().filter_map(decode_command).collect())
        })
        .unwrap_or_default()
}

fn decode_command(command: &Value) -> Option<AgentCommand> {
    let name = command["name"].as_str()?;
    let description = command["description"].as_str().unwrap_or_default();
    let builtin = command["builtin"] == true;
    if builtin
        && (TERMINAL_ONLY.contains(&name)
            || name.starts_with("__")
            || name == "workflow-launch-exec"
            || description.starts_with("(removed)"))
    {
        return None;
    }
    let ending = command["descriptionEnding"].as_str().unwrap_or_default();
    let description = command["menuDescription"]
        .as_str()
        .unwrap_or_else(|| description.strip_suffix(ending).unwrap_or(description));
    Some(AgentCommand {
        name: name.to_owned(),
        description: summary(description),
    })
}
