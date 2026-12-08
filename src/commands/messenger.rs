//! Configure and supervise external messenger transports.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use rand::{TryRngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};

const CONFIG_VERSION: u8 = 1;
const SETUP_VERSION: u8 = 1;
const TELEGRAM_SETUP_TTL_MS: u64 = 15 * 60 * 1000;

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum MessengerSetupRequest {
    #[command(about = "Connect a Slack bot to a session or configured agent")]
    AddSlack {
        #[arg(value_name = "ID")]
        id: String,
        #[arg(
            long,
            value_name = "TARGET",
            help = "Live session ID or slug, or a configured agent"
        )]
        session: String,
        #[arg(
            long = "team-id",
            value_name = "TEAM_ID",
            help = "Require the bot to belong to this Slack workspace"
        )]
        team_id: Option<String>,
        #[arg(
            long,
            value_name = "MEMBER_ID",
            help = "Use one private Slack DM with this member for messages, questions and shares"
        )]
        owner: Option<String>,
        #[arg(
            long = "allow-channel-posts",
            help = "Allow explicit top-level channel posts without an inbound thread"
        )]
        allow_channel_posts: bool,
        #[arg(
            long = "tokens-stdin",
            help = "Read Slack botToken and appToken as JSON from stdin"
        )]
        tokens_stdin: bool,
    },
    #[command(about = "Start pairing a Telegram bot")]
    AddTelegram {
        #[arg(
            long,
            value_name = "TARGET",
            help = "Live session ID or slug, or a configured agent"
        )]
        session: String,
        #[arg(long, help = "Read the Telegram bot token from stdin")]
        token_stdin: bool,
    },
    #[command(about = "Complete pairing after sending the Telegram connection command")]
    ConfirmTelegram { id: String },
    #[command(about = "Cancel a pending Telegram pairing")]
    CancelTelegram { id: String },
}

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum MessengerRequest {
    #[command(about = "Post a message through a configured messenger account")]
    Post {
        #[arg(value_name = "ID")]
        id: String,
        #[arg(
            long,
            value_name = "MESSAGE_ID",
            help = "Accepted inbound route to reply to in its own channel thread"
        )]
        route: Option<String>,
        #[arg(
            long,
            value_name = "CHANNEL_ID",
            conflicts_with = "route",
            help = "Channel for a top-level post (needs allowChannelPosts)"
        )]
        channel: Option<String>,
        #[arg(long = "text-stdin", help = "Read post text from stdin")]
        text_stdin: bool,
        #[arg(
            value_name = "TEXT",
            required_unless_present = "text_stdin",
            conflicts_with = "text_stdin",
            help = "Message text to post"
        )]
        text: Vec<String>,
    },
    #[command(about = "Change the Team Machine target for a configured bot")]
    Bind {
        #[arg(value_name = "ID")]
        id: String,
        #[arg(value_name = "SESSION")]
        session: String,
        #[arg(
            long,
            value_name = "CHANNEL",
            help = "Bind only this Slack channel to SESSION; other channels keep the account's binding"
        )]
        channel: Option<String>,
    },
    #[command(about = "List configured messenger identities without secrets")]
    List {
        #[arg(long, help = "Emit JSON")]
        json: bool,
    },
    #[command(about = "Remove a configured messenger identity")]
    Remove {
        #[arg(value_name = "ID")]
        id: String,
    },
    #[command(about = "Show bridge and account connection state")]
    Status {
        #[arg(long, help = "Emit JSON")]
        json: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MessengerConfig {
    pub version: u8,
    pub accounts: Vec<MessengerAccount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "platform", rename_all_fields = "camelCase", deny_unknown_fields)]
pub(crate) enum MessengerAccount {
    #[serde(rename = "telegram")]
    Telegram {
        id: String,
        session: String,
        bot_token: String,
        user_name: String,
        allowed_user_ids: Vec<String>,
        allowed_chat_ids: Vec<String>,
    },
    #[serde(rename = "slack")]
    Slack {
        id: String,
        session: String,
        bot_token: String,
        app_token: String,
        team_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        allow_channel_posts: bool,
        /// channel id to configured agent: a channel listed here reaches its
        /// own agent; every other channel reaches `session`.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        channel_agents: std::collections::BTreeMap<String, String>,
    },
}

impl MessengerAccount {
    pub(crate) fn id(&self) -> &str {
        match self {
            Self::Telegram { id, .. } | Self::Slack { id, .. } => id,
        }
    }

    pub(crate) fn session(&self) -> &str {
        match self {
            Self::Telegram { session, .. } | Self::Slack { session, .. } => session,
        }
    }

    /// the agent a message in `channel` reaches: the channel's own agent when
    /// one is set, else the account's binding.
    pub(crate) fn session_for_channel(&self, channel: Option<&str>) -> &str {
        match (self, channel) {
            (
                Self::Slack {
                    channel_agents,
                    session,
                    ..
                },
                Some(channel),
            ) => channel_agents.get(channel).unwrap_or(session),
            _ => self.session(),
        }
    }

    /// every agent this account can reach: its binding, then each channel's.
    pub(crate) fn bound_references(&self) -> Vec<&str> {
        let mut references = vec![self.session()];
        if let Self::Slack { channel_agents, .. } = self {
            for agent in channel_agents.values() {
                if !references.contains(&agent.as_str()) {
                    references.push(agent);
                }
            }
        }
        references
    }

    pub(crate) fn set_session(&mut self, new_session: String) {
        match self {
            Self::Telegram { session, .. } | Self::Slack { session, .. } => *session = new_session,
        }
    }

    pub(crate) fn platform(&self) -> &str {
        match self {
            Self::Telegram { .. } => "telegram",
            Self::Slack { .. } => "slack",
        }
    }

    pub(crate) fn bot_token(&self) -> &str {
        match self {
            Self::Telegram { bot_token, .. } | Self::Slack { bot_token, .. } => bot_token,
        }
    }

    pub(crate) fn allow_channel_posts(&self) -> bool {
        match self {
            Self::Slack {
                allow_channel_posts,
                ..
            } => *allow_channel_posts,
            _ => false,
        }
    }

    pub(crate) fn private_owner(&self) -> Option<&str> {
        match self {
            Self::Slack { owner, .. } => owner.as_deref(),
            Self::Telegram {
                allowed_chat_ids,
                allowed_user_ids,
                ..
            } => {
                let [chat] = allowed_chat_ids.as_slice() else {
                    return None;
                };
                let [user] = allowed_user_ids.as_slice() else {
                    return None;
                };
                (chat == user).then_some(user.as_str())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicMessengerAccount {
    pub id: String,
    pub platform: String,
    pub session: String,
    pub user_name: String,
    pub allowed_user_ids: Vec<String>,
    pub allowed_chat_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TelegramSetupRequest {
    pub bot_token: String,
    pub session: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TelegramSetup {
    pub id: String,
    pub user_name: String,
    pub session: String,
    pub command: String,
    pub expires_at_ms: u64,
    #[serde(skip)]
    code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TelegramSetupPoll {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<TelegramSetup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<PublicMessengerAccount>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MessengerOverview {
    pub configured_accounts: Vec<PublicMessengerAccount>,
    pub pending_setups: Vec<TelegramSetup>,
    pub runtime: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TelegramSetupStore {
    version: u8,
    setups: Vec<PendingTelegramSetup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingTelegramSetup {
    id: String,
    session: String,
    bot_token: String,
    user_name: String,
    code: String,
    next_update_id: i64,
    #[serde(default)]
    discovered_user_id: Option<String>,
    #[serde(default)]
    discovered_chat_id: Option<String>,
    expires_at_ms: u64,
}

impl Default for TelegramSetupStore {
    fn default() -> Self {
        Self {
            version: SETUP_VERSION,
            setups: Vec::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct TelegramApiResponse<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TelegramBotIdentity {
    id: i64,
    username: String,
}

#[derive(Debug, Clone, Deserialize)]
struct TelegramUpdate {
    update_id: i64,
    message: Option<TelegramUpdateMessage>,
}

#[derive(Debug, Clone, Deserialize)]
struct TelegramUpdateMessage {
    text: Option<String>,
    from: Option<TelegramUpdateUser>,
    chat: TelegramUpdateChat,
}

#[derive(Debug, Clone, Deserialize)]
struct TelegramUpdateUser {
    id: i64,
    #[serde(default)]
    is_bot: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct TelegramUpdateChat {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    username: Option<String>,
}

impl Default for MessengerConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            accounts: Vec::new(),
        }
    }
}

pub fn run_setup(request: MessengerSetupRequest) -> Result<i32> {
    match request {
        MessengerSetupRequest::AddTelegram {
            session,
            token_stdin,
        } => {
            if !token_stdin {
                bail!("Pass the Telegram bot token through stdin with --token-stdin");
            }
            let session = checked_binding(&session)?;
            let mut bot_token = String::new();
            std::io::stdin()
                .read_to_string(&mut bot_token)
                .context("read Telegram bot token")?;
            let setup =
                messenger_runtime()?.block_on(start_telegram_setup(TelegramSetupRequest {
                    bot_token,
                    session,
                }))?;
            crate::tm_println!(
                "Open https://t.me/{}?start={} in Telegram and tap Start within 15 minutes.",
                setup.user_name,
                setup.code
            );
            println!("To pair in a private group instead, send {}", setup.command);
            println!("Then run tm setup messenger confirm-telegram {}", setup.id);
            Ok(0)
        }
        MessengerSetupRequest::ConfirmTelegram { id } => {
            let result = messenger_runtime()?.block_on(poll_telegram_setup(&id))?;
            if let Some(account) = result
                .account
                .filter(|account| account.platform == "telegram")
            {
                crate::tm_println!("Connected @{} to {}", account.user_name, account.session);
                return Ok(0);
            }
            if result.setup.is_some() {
                bail!(
                    "Waiting for Telegram. Tap Start or send the group command, then run tm setup messenger confirm-telegram {id} again"
                );
            }
            bail!(
                "No pending Telegram pairing for `{id}`. Run tm setup messenger add-telegram to start again"
            );
        }
        MessengerSetupRequest::CancelTelegram { id } => {
            cancel_telegram_setup(&id)?;
            crate::tm_println!("Canceled Telegram pairing for {id}");
            Ok(0)
        }
        MessengerSetupRequest::AddSlack {
            id,
            session,
            team_id,
            owner,
            allow_channel_posts,
            tokens_stdin,
        } => {
            if !tokens_stdin {
                bail!("Slack tokens are accepted only through --tokens-stdin as JSON");
            }
            let mut raw_tokens = String::new();
            std::io::stdin()
                .read_to_string(&mut raw_tokens)
                .context("read Slack tokens JSON from stdin")?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct SlackTokensInput {
                bot_token: String,
                app_token: String,
            }
            let parsed_tokens: SlackTokensInput = serde_json::from_str(&raw_tokens).context(
                "parse Slack tokens JSON from stdin (expected {\"botToken\": \"...\", \"appToken\": \"...\"})",
            )?;
            validate_account_id(&id)?;
            let session = checked_binding(&session)?;
            let bot_token = parsed_tokens.bot_token.trim().to_string();
            let app_token = parsed_tokens.app_token.trim().to_string();
            validate_slack_token(&bot_token, "xoxb-", "Slack bot token")?;
            validate_slack_token(&app_token, "xapp-", "Slack app token")?;
            let team_id = messenger_runtime()?.block_on(slack_installation(
                &bot_token,
                &app_token,
                team_id.as_deref(),
            ))?;
            let _guard = messenger_state_lock()?;
            let mut config = load_config()?.unwrap_or_default();
            if config.accounts.iter().any(|account| account.id() == id) {
                bail!("messenger account `{id}` already exists");
            }
            let account = MessengerAccount::Slack {
                id,
                session,
                bot_token,
                app_token,
                team_id,
                owner,
                allow_channel_posts,
                channel_agents: Default::default(),
            };
            let id = account.id().to_string();
            let session = account.session().to_string();
            config.accounts.push(account);
            save_new_account(&config)?;
            crate::tm_println!("added Slack account {id} bound to {session}");
            Ok(0)
        }
    }
}

pub fn run(request: MessengerRequest) -> Result<i32> {
    match request {
        MessengerRequest::Post {
            id,
            route,
            channel,
            text,
            text_stdin,
        } => {
            let body = if text_stdin {
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .context("read post text from stdin")?;
                buf
            } else if !text.is_empty() {
                text.join(" ")
            } else {
                bail!("messenger post text required via argument or --text-stdin");
            };
            let body = body.trim().to_string();
            if body.is_empty() {
                bail!("messenger post text cannot be empty");
            }
            let config = load_config()?.unwrap_or_default();
            let account = config
                .accounts
                .iter()
                .find(|account| account.id() == id)
                .with_context(|| format!("no messenger account `{id}`"))?;
            if let MessengerAccount::Slack {
                allow_channel_posts,
                ..
            } = account
                && route.is_none()
                && !allow_channel_posts
            {
                bail!(
                    "messenger account `{id}` does not permit top-level channel posts; --route is required"
                );
            }
            if route.is_some() == channel.is_some() {
                bail!("messenger post needs exactly one of --route or --channel");
            }
            crate::commands::messenger_ingress::post(
                &id,
                route.as_deref(),
                channel.as_deref(),
                &body,
            )
        }
        MessengerRequest::Bind {
            id,
            session,
            channel,
        } => {
            let binding = checked_binding(&session)?;
            let _guard = messenger_state_lock()?;
            let mut config = require_config()?;
            let account = config
                .accounts
                .iter_mut()
                .find(|account| account.id() == id)
                .with_context(|| format!("no messenger account `{id}`"))?;
            if let Some(channel) = channel {
                let MessengerAccount::Slack { channel_agents, .. } = account else {
                    bail!("only a Slack account binds a channel to its own agent");
                };
                validate_slack_channel(&channel, "channel")?;
                validate_slack_agent_reference(&binding, &id)?;
                channel_agents.insert(channel.clone(), binding.clone());
                save_config(&config)?;
                crate::tm_println!("bound messenger account {id} channel {channel} to {binding}");
                return Ok(0);
            }
            account.set_session(binding);
            let target = account.session().to_string();
            save_config(&config)?;
            crate::tm_println!("bound messenger account {id} to {target}");
            Ok(0)
        }
        MessengerRequest::List { json } => {
            let config = load_config()?.unwrap_or_default();
            if json {
                let accounts = config
                    .accounts
                    .iter()
                    .map(public_account)
                    .collect::<Vec<_>>();
                println!("{}", serde_json::to_string_pretty(&accounts)?);
            } else if config.accounts.is_empty() {
                crate::tm_println!("no messenger accounts configured");
            } else {
                for account in &config.accounts {
                    match account {
                        MessengerAccount::Telegram {
                            id,
                            user_name,
                            session,
                            allowed_user_ids,
                            allowed_chat_ids,
                            ..
                        } => {
                            crate::tm_println!(
                                "{} @{} -> {} ({} users, {} chats)",
                                id,
                                user_name,
                                session,
                                allowed_user_ids.len(),
                                allowed_chat_ids.len()
                            );
                        }
                        MessengerAccount::Slack {
                            id,
                            session,
                            channel_agents,
                            ..
                        } => {
                            crate::tm_println!(
                                "{} (every other member channel) -> {}",
                                id,
                                session
                            );
                            for (channel, agent) in channel_agents {
                                crate::tm_println!("{} channel {} -> {}", id, channel, agent);
                            }
                        }
                    }
                }
            }
            Ok(0)
        }
        MessengerRequest::Remove { id } => {
            remove_account(&id)?;
            crate::tm_println!("removed messenger account {id}");
            Ok(0)
        }
        MessengerRequest::Status { json } => status(json),
    }
}

fn messenger_runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start messenger setup runtime")
}

fn checked_binding(reference: &str) -> Result<String> {
    let reference = reference.trim();
    if reference.is_empty() {
        bail!("Choose a live session or configured agent");
    }
    let cwd = std::env::current_dir()?;
    let snapshot = crate::config_engine::runtime_snapshot(&cwd)?;
    if snapshot.invalid_agent_errors(reference).is_some() {
        bail!("Agent `{reference}` has invalid configuration. Run tm context check for details");
    }
    if let Some(agent) = snapshot.resolve_agent(reference) {
        if agent.value.definition.lifecycle.placement == crate::config_engine::Placement::Network {
            require_bridge_on_agent_host(&agent.qualified_id)?;
        }
        return Ok(agent.qualified_id.clone());
    }
    let machine = crate::agent_desired_state::this_machine_id()?;
    crate::commands::messenger_ingress::resolve_binding_reference(reference, &machine).with_context(
        || format!("`{reference}` is not a live session on this machine or a configured agent"),
    )
}

fn save_new_account(config: &MessengerConfig) -> Result<()> {
    validate_config(config)?;
    ensure_bridge_principal()?;
    save_owner_json(config_path()?, config)
}

fn ensure_bridge_principal() -> Result<()> {
    use crate::config_engine::PrincipalKind;

    let machine = crate::agent_desired_state::this_machine_id()?;
    let subject = crate::commands::messenger_ingress::messenger_bridge_subject(&machine);
    let snapshot = crate::config_engine::principal_global_snapshot()?;
    if snapshot
        .principal_by_identity(PrincipalKind::Service, Some(&subject))
        .is_some()
    {
        return Ok(());
    }

    let root = crate::paths::state_dir()?;
    let permission_name = "local-messenger-bridge";
    let permission = b"schema: 1\ngrants:\n  - { action: session.send, scope: network }\n  - { action: session.content.read, scope: network }\n";
    let principal = serde_yaml::to_string(&serde_json::json!({
        "schema": 1,
        "kind": "service",
        "subject": subject,
        "permissions": format!("global:{permission_name}"),
    }))?;
    for (directory, bytes) in [
        ("permissions", permission.as_slice()),
        ("principals", principal.as_bytes()),
    ] {
        let directory = root.join(directory);
        fs::create_dir_all(&directory)?;
        let path = directory.join(format!("{permission_name}.yaml"));
        let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
        staged.write_all(bytes)?;
        staged.as_file().sync_all()?;
        if let Err(error) = staged.persist_noclobber(&path)
            && (error.error.kind() != std::io::ErrorKind::AlreadyExists
                || fs::read(&path)? != bytes)
        {
            return Err(error).with_context(|| {
                format!(
                    "install messenger service configuration at {}",
                    path.display()
                )
            });
        }
        File::open(directory)?.sync_all()?;
    }
    crate::config_engine::refresh_runtime_global_snapshot()?;
    Ok(())
}

pub(crate) async fn supervise_daemon_runtime(mut shutdown: tokio::sync::oneshot::Receiver<()>) {
    let config = match config_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("[tm serve] messenger state directory: {error:#}");
            return;
        }
    };
    let state_dir = config
        .parent()
        .expect("messenger config has a state directory");
    while !config.is_file() {
        tokio::select! {
            _ = &mut shutdown => return,
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
    let runtime = match crate::commands::cloud_writer::installed_runtime() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("[tm serve] messenger runtime: {error:#}");
            return;
        }
    };
    let bun = crate::commands::cloud_writer::bun_program();
    let serve_info = match crate::paths::serve_info_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("[tm serve] messenger serve info: {error:#}");
            return;
        }
    };
    let mut budget = crate::supervisor::CrashBudget::new();
    let mut backoff = 1u64;
    loop {
        let started = Instant::now();
        let mut command = tokio::process::Command::new(&bun);
        command
            .arg(&runtime)
            .arg("--messenger")
            .env("TM_STATE_DIR", state_dir)
            .env("TM_MESSENGER_CONFIG", &config)
            .env(
                "TM_MESSENGER_TOKEN",
                crate::commands::messenger_ingress::register_service_token(),
            )
            .env("TM_SERVE_INFO", &serve_info)
            .env("TM_DAEMON_PID", std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let failure = match command.spawn() {
            Ok(mut child) => tokio::select! {
                status = child.wait() => match status {
                    Ok(status) => format!("runtime exited with {status}"),
                    Err(error) => format!("wait for runtime failed: {error}"),
                },
                _ = &mut shutdown => {
                    if let Some(pid) = child.id() {
                        // SAFETY: this is the direct child we just spawned.
                        let result = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
                        if result != 0 {
                            let error = std::io::Error::last_os_error();
                            if error.raw_os_error() != Some(libc::ESRCH) {
                                eprintln!("[tm serve] messenger shutdown signal: {error}");
                            }
                        }
                    }
                    match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => eprintln!("[tm serve] messenger shutdown wait: {error}"),
                        Err(_) => {
                            if let Err(error) = child.kill().await {
                                eprintln!("[tm serve] messenger forced shutdown: {error}");
                            }
                            let _ = child.wait().await;
                        }
                    }
                    return;
                }
            },
            Err(error) => format!("failed to spawn {}: {error}", runtime.display()),
        };
        // the same dependency rule the tunnel and the cloud writer apply. the
        // probe blocks, so it runs off the async worker.
        let network_up = tokio::task::spawn_blocking(crate::supervisor::network_is_reachable)
            .await
            .unwrap_or(true);
        if budget.record_exit(Instant::now(), "messenger", network_up) {
            if let Err(error) = crate::supervisor::escalate(state_dir, "messenger", &failure, false)
            {
                eprintln!("[tm serve] messenger crash escalation: {error:#}");
            }
            return;
        }
        if started.elapsed() >= crate::supervisor::CRASH_BUDGET_WINDOW {
            backoff = 1;
        }
        eprintln!("[tm serve] messenger {failure}; restarting in {backoff}s");
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
            _ = &mut shutdown => return,
        }
        backoff = (backoff * 2).min(32);
    }
}

pub(super) fn config_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("messenger.json"))
}

fn status_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("messenger-status.json"))
}

pub(crate) fn load_config() -> Result<Option<MessengerConfig>> {
    let path = config_path()?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let mode = fs::metadata(&path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        bail!("messenger config {} must have mode 0600", path.display());
    }
    let config: MessengerConfig =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    validate_config(&config)?;
    Ok(Some(config))
}

fn require_config() -> Result<MessengerConfig> {
    load_config()?.context("no messenger configuration; add an account first")
}

fn validate_config(config: &MessengerConfig) -> Result<()> {
    if config.version != CONFIG_VERSION {
        bail!("unsupported messenger config version {}", config.version);
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut tokens = std::collections::BTreeSet::new();
    let mut user_names = std::collections::BTreeSet::new();
    for account in &config.accounts {
        validate_account(account)?;
        if !ids.insert(account.id()) {
            bail!("duplicate messenger account id `{}`", account.id());
        }
        match account {
            MessengerAccount::Telegram {
                bot_token,
                user_name,
                ..
            } => {
                if !tokens.insert(bot_token) {
                    bail!("each messenger account needs a distinct Telegram bot token");
                }
                if !user_names.insert(user_name.to_ascii_lowercase()) {
                    bail!("duplicate Telegram bot username `{}`", user_name);
                }
            }
            MessengerAccount::Slack {
                bot_token,
                app_token,
                ..
            } => {
                if !tokens.insert(bot_token) {
                    bail!("each messenger account needs distinct tokens");
                }
                if !tokens.insert(app_token) {
                    bail!("each messenger account needs distinct tokens");
                }
            }
        }
    }
    Ok(())
}

fn validate_account(account: &MessengerAccount) -> Result<()> {
    match account {
        MessengerAccount::Telegram {
            id,
            session,
            bot_token,
            user_name,
            allowed_user_ids,
            allowed_chat_ids,
        } => {
            validate_account_id(id)?;
            if session.trim().is_empty() {
                bail!("messenger account `{id}` has an empty session binding");
            }
            validate_bot_token(bot_token, &format!("messenger account `{id}`"))?;
            if user_name.is_empty()
                || !user_name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                bail!("messenger account `{id}` has an invalid Telegram username");
            }
            if allowed_user_ids.is_empty()
                || !allowed_user_ids
                    .iter()
                    .all(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
            {
                bail!("messenger account `{id}` needs at least one numeric allowed user id");
            }
            if allowed_chat_ids.is_empty()
                || !allowed_chat_ids.iter().all(|id| {
                    id.strip_prefix('-')
                        .unwrap_or(id)
                        .bytes()
                        .all(|byte| byte.is_ascii_digit())
                        && id != "-"
                        && !id.is_empty()
                })
            {
                bail!("messenger account `{id}` needs at least one numeric allowed chat id");
            }
            Ok(())
        }
        MessengerAccount::Slack {
            id,
            session,
            bot_token,
            app_token,
            team_id,
            owner,
            allow_channel_posts,
            channel_agents,
        } => {
            validate_account_id(id)?;
            if session.trim().is_empty() {
                bail!("messenger account `{id}` has an empty session binding");
            }
            if let Some(owner) = owner {
                if !owner.starts_with(['U', 'W'])
                    || owner.len() < 2
                    || !owner
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
                {
                    bail!("--owner needs a Slack member ID");
                }
                if *allow_channel_posts || !channel_agents.is_empty() {
                    bail!(
                        "Slack account `{id}` uses a private DM. Channel posting and bindings require a channel account"
                    );
                }
            }
            for (channel, agent) in channel_agents {
                validate_slack_channel(channel, "channel agent channel")?;
                validate_slack_agent_reference(agent, id)?;
            }
            validate_slack_token(
                bot_token,
                "xoxb-",
                &format!("messenger account `{id}` botToken"),
            )?;
            validate_slack_token(
                app_token,
                "xapp-",
                &format!("messenger account `{id}` appToken"),
            )?;
            validate_slack_workspace(team_id, &format!("messenger account `{id}` teamId"))?;
            Ok(())
        }
    }
}

fn validate_account_id(id: &str) -> Result<()> {
    if id.is_empty()
        || !id.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (index > 0 && matches!(byte, b'_' | b'-'))
        })
    {
        bail!(
            "messenger account id `{id}` must use lowercase letters, digits, hyphens, or underscores"
        );
    }
    Ok(())
}

fn validate_slack_agent_reference(session: &str, account_id: &str) -> Result<()> {
    let trimmed = session.trim();
    let valid_prefix = if let Some(rest) = trimmed.strip_prefix("global:") {
        Some(rest)
    } else {
        trimmed.strip_prefix("project:")
    };
    if let Some(agent_name) = valid_prefix
        && !agent_name.is_empty()
        && agent_name.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (index > 0 && matches!(byte, b'_' | b'-'))
        })
    {
        return Ok(());
    }
    bail!(
        "Slack account `{account_id}` needs a configured agent (`global:<name>` or `project:<name>`)"
    );
}

// the bridge delivers to and posts for sessions on its own machine, and a
// network agent runs only on the network host.
fn require_bridge_on_agent_host(agent: &str) -> Result<()> {
    if let Some((qualified, host)) = crate::agents::network_lane_host(agent)?
        && host != crate::agent_desired_state::this_machine_id()?
    {
        bail!(
            "`{qualified}` runs on the network host {host}; configure this messenger account on that machine instead"
        );
    }
    Ok(())
}

fn validate_slack_token(token: &str, prefix: &str, label: &str) -> Result<()> {
    let trimmed = token.trim();
    if trimmed.is_empty() || !trimmed.starts_with(prefix) {
        bail!("{label} must start with `{prefix}`");
    }
    Ok(())
}

fn validate_slack_workspace(team_id: &str, label: &str) -> Result<()> {
    let trimmed = team_id.trim();
    if trimmed.starts_with('T')
        && trimmed.len() > 1
        && trimmed[1..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        Ok(())
    } else {
        bail!("{label} must be a valid Slack workspace ID (e.g. T0123456789)");
    }
}

async fn slack_installation(
    bot_token: &str,
    app_token: &str,
    expected: Option<&str>,
) -> Result<String> {
    #[derive(Deserialize)]
    struct SlackCheck {
        ok: bool,
        error: Option<String>,
        team_id: Option<String>,
        user_id: Option<String>,
        bot_id: Option<String>,
    }

    async fn check(method: &str, token: &str, label: &str) -> Result<SlackCheck> {
        let response = messenger_http_client()
            .post(format!("https://slack.com/api/{method}"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Slack did not answer while checking the {label}"))?;
        let status = response.status();
        let result = response.json::<SlackCheck>().await.map_err(|_| {
            anyhow::anyhow!(
                "Slack returned an unreadable response while checking the {label} ({status})"
            )
        })?;
        if !status.is_success() || !result.ok {
            let reason = result
                .error
                .as_deref()
                .filter(|code| {
                    code.len() <= 80
                        && code.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                        })
                })
                .unwrap_or("request_failed");
            bail!("Slack rejected the {label} ({reason})");
        }
        Ok(result)
    }

    let identity = check("auth.test", bot_token, "bot token").await?;
    let team = identity
        .team_id
        .context("Slack did not identify the bot's workspace")?;
    validate_slack_workspace(&team, "Slack workspace")?;
    if identity.bot_id.is_none() || identity.user_id.is_none() {
        bail!("Slack did not identify an installed bot for this token");
    }
    if let Some(expected) = expected.map(str::trim)
        && expected != team
    {
        bail!("Slack bot belongs to workspace {team}. Check the bot token or --team-id");
    }
    check(
        "apps.connections.open",
        app_token,
        "app-level token for Socket Mode",
    )
    .await?;
    Ok(team)
}

pub(crate) fn validate_slack_channel(channel_id: &str, label: &str) -> Result<()> {
    let trimmed = channel_id.trim();
    if (trimmed.starts_with('C') || trimmed.starts_with('G'))
        && trimmed.len() > 1
        && trimmed[1..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        Ok(())
    } else {
        bail!("{label} must be a valid Slack channel ID (e.g. C0123456789)");
    }
}

fn validate_bot_token(bot_token: &str, label: &str) -> Result<()> {
    let Some((bot_id, secret)) = bot_token.split_once(':') else {
        bail!("{label} has an invalid Telegram bot token");
    };
    if bot_id.is_empty()
        || !bot_id.bytes().all(|byte| byte.is_ascii_digit())
        || secret.is_empty()
        || !secret
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        bail!("{label} has an invalid Telegram bot token");
    }
    Ok(())
}

fn save_config(config: &MessengerConfig) -> Result<()> {
    validate_config(config)?;
    save_owner_json(config_path()?, config)
}

fn save_owner_json<T: Serialize>(path: PathBuf, value: &T) -> Result<()> {
    let parent = path
        .parent()
        .context("messenger config path has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let staged = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .with_context(|| format!("create {}", staged.display()))?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o600))?;
    fs::rename(&staged, &path).with_context(|| format!("replace {}", path.display()))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn pending_setup_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("messenger-pending.json"))
}

fn load_pending_setups() -> Result<TelegramSetupStore> {
    let path = pending_setup_path()?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TelegramSetupStore::default());
        }
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let mode = fs::metadata(&path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        bail!("messenger setup {} must have mode 0600", path.display());
    }
    let store: TelegramSetupStore =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    if store.version != SETUP_VERSION {
        bail!("unsupported messenger setup version {}", store.version);
    }
    Ok(store)
}

fn save_pending_setups(store: &TelegramSetupStore) -> Result<()> {
    let path = pending_setup_path()?;
    if store.setups.is_empty() {
        match fs::remove_file(&path) {
            Ok(()) => {
                if let Some(parent) = path.parent() {
                    File::open(parent)?.sync_all()?;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove {}", path.display()));
            }
        }
        return Ok(());
    }
    save_owner_json(path, store)
}

fn public_setup(setup: &PendingTelegramSetup) -> TelegramSetup {
    TelegramSetup {
        id: setup.id.clone(),
        user_name: setup.user_name.clone(),
        session: setup.session.clone(),
        command: format!("/connect@{} {}", setup.user_name, setup.code),
        expires_at_ms: setup.expires_at_ms,
        code: setup.code.clone(),
    }
}

struct MessengerStateLock {
    _process_guard: std::sync::MutexGuard<'static, ()>,
    file: File,
}

impl Drop for MessengerStateLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn messenger_state_lock() -> Result<MessengerStateLock> {
    static PROCESS_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    let process_guard = PROCESS_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .map_err(|_| anyhow::anyhow!("messenger state lock poisoned"))?;
    let path = crate::paths::state_dir()?.join("messenger.lock");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("secure {}", path.display()))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("lock {}", path.display()));
    }
    Ok(MessengerStateLock {
        _process_guard: process_guard,
        file,
    })
}

fn messenger_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .expect("fixed Telegram HTTP client configuration must build")
    })
}

fn telegram_api_url(bot_token: &str, method: &str) -> Result<String> {
    let base = match std::env::var("TM_TELEGRAM_API_BASE") {
        Ok(base) => {
            let parsed = reqwest::Url::parse(&base)
                .map_err(|_| anyhow::anyhow!("TM_TELEGRAM_API_BASE is not a valid URL"))?;
            let loopback = parsed.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case("localhost")
                    || host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|address| address.is_loopback())
            });
            if !matches!(parsed.scheme(), "http" | "https") || !loopback {
                bail!("TM_TELEGRAM_API_BASE must use HTTP or HTTPS on a loopback host");
            }
            base
        }
        Err(_) => "https://api.telegram.org".to_string(),
    };
    Ok(format!(
        "{}/bot{bot_token}/{method}",
        base.trim_end_matches('/')
    ))
}

async fn telegram_call<T: for<'de> Deserialize<'de>>(
    bot_token: &str,
    method: &str,
    body: serde_json::Value,
) -> Result<T> {
    let response = messenger_http_client()
        .post(telegram_api_url(bot_token, method)?)
        .json(&body)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Telegram did not answer"))?;
    let status = response.status();
    let envelope: TelegramApiResponse<T> = response
        .json()
        .await
        .map_err(|_| anyhow::anyhow!("Telegram returned an unreadable response"))?;
    if !status.is_success() || !envelope.ok {
        bail!(
            "{}",
            envelope
                .description
                .map(|description| description.replace(bot_token, "[redacted]"))
                .unwrap_or_else(|| format!("Telegram request failed with {status}"))
        );
    }
    envelope
        .result
        .context("Telegram response did not contain a result")
}

async fn telegram_identity(bot_token: &str) -> Result<TelegramBotIdentity> {
    telegram_call(bot_token, "getMe", serde_json::json!({})).await
}

async fn telegram_updates(bot_token: &str, offset: i64) -> Result<Vec<TelegramUpdate>> {
    telegram_call(
        bot_token,
        "getUpdates",
        serde_json::json!({
            "allowed_updates": ["message"],
            "limit": 100,
            "offset": offset,
            "timeout": 0,
        }),
    )
    .await
}

fn telegram_setup_lock() -> Result<crate::session_id::FileLock> {
    let path = crate::paths::state_dir()?.join("telegram-setup.lock");
    crate::session_id::FileLock::try_acquire(&path)?
        .context("Telegram pairing is already running. Try again when it finishes")
}

fn next_update_id(updates: &[TelegramUpdate], current: i64) -> i64 {
    updates
        .iter()
        .map(|update| update.update_id.saturating_add(1))
        .max()
        .unwrap_or(current)
        .max(current)
}

fn telegram_connection(
    updates: &[TelegramUpdate],
    user_name: &str,
    code: &str,
) -> Option<(String, String)> {
    let addressed = format!("/connect@{user_name}");
    updates.iter().find_map(|update| {
        let message = update.message.as_ref()?;
        let from = message.from.as_ref()?;
        if from.is_bot {
            return None;
        }
        match message.chat.kind.as_str() {
            "private" if message.chat.id == from.id => {}
            "group" | "supergroup" if message.chat.username.is_none() => {}
            _ => return None,
        }
        let mut words = message.text.as_deref()?.split_whitespace();
        let command = words.next()?;
        let supplied_code = words.next()?;
        let private_command = message.chat.kind == "private"
            && (command.eq_ignore_ascii_case("/start") || command.eq_ignore_ascii_case("/connect"));
        if words.next().is_some()
            || supplied_code != code
            || !(command.eq_ignore_ascii_case(&addressed) || private_command)
        {
            return None;
        }
        Some((from.id.to_string(), message.chat.id.to_string()))
    })
}

fn setup_code() -> String {
    let mut bytes = [0u8; 12];
    OsRng
        .try_fill_bytes(&mut bytes)
        .expect("operating-system CSPRNG failed");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn account_id(
    user_name: &str,
    bot_id: i64,
    config: &MessengerConfig,
    pending: &TelegramSetupStore,
) -> String {
    let base = user_name.to_ascii_lowercase();
    if !config.accounts.iter().any(|account| account.id() == base)
        && !pending.setups.iter().any(|setup| setup.id == base)
    {
        return base;
    }
    format!("{base}-{bot_id}")
}

fn expire_pending_setups(store: &mut TelegramSetupStore, now_ms: u64) -> bool {
    let before = store.setups.len();
    store.setups.retain(|setup| setup.expires_at_ms > now_ms);
    store.setups.len() != before
}

pub(crate) async fn start_telegram_setup(request: TelegramSetupRequest) -> Result<TelegramSetup> {
    let bot_token = request.bot_token.trim().to_string();
    let session = request.session.trim().to_string();
    validate_bot_token(&bot_token, "Telegram setup")?;
    if session.is_empty() {
        bail!("choose a Team Machine target");
    }
    let _setup_guard = telegram_setup_lock()?;
    let preflight_token = bot_token.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let _guard = messenger_state_lock()?;
        let config = load_config()?.unwrap_or_default();
        if config
            .accounts
            .iter()
            .any(|account| account.bot_token() == preflight_token)
        {
            bail!("that Telegram bot is already configured");
        }
        let mut pending = load_pending_setups()?;
        if expire_pending_setups(&mut pending, crate::session::now_ms()) {
            save_pending_setups(&pending)?;
        }
        if !pending.setups.is_empty() {
            bail!("finish or cancel the current Telegram setup first");
        }
        Ok(())
    })
    .await
    .context("Telegram setup preflight task failed")??;

    let identity = telegram_identity(&bot_token).await?;
    let user_name = identity.username.trim_start_matches('@');
    if user_name.is_empty()
        || !user_name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        bail!("Telegram did not return a valid bot username");
    }
    let user_name = user_name.to_string();
    tokio::task::spawn_blocking(move || -> Result<TelegramSetup> {
        let _guard = messenger_state_lock()?;
        let config = load_config()?.unwrap_or_default();
        if config
            .accounts
            .iter()
            .any(|account| account.bot_token() == bot_token)
        {
            bail!("that Telegram bot is already configured");
        }
        if config.accounts.iter().any(|account| match account {
            MessengerAccount::Telegram {
                user_name: existing_name,
                ..
            } => existing_name.eq_ignore_ascii_case(&user_name),
            _ => false,
        }) {
            bail!("@{user_name} is already configured");
        }
        let mut pending = load_pending_setups()?;
        if expire_pending_setups(&mut pending, crate::session::now_ms()) {
            save_pending_setups(&pending)?;
        }
        if !pending.setups.is_empty() {
            bail!("finish or cancel the current Telegram setup first");
        }
        let setup = PendingTelegramSetup {
            id: account_id(&user_name, identity.id, &config, &pending),
            session,
            bot_token,
            user_name,
            code: setup_code(),
            next_update_id: 0,
            discovered_user_id: None,
            discovered_chat_id: None,
            expires_at_ms: crate::session::now_ms().saturating_add(TELEGRAM_SETUP_TTL_MS),
        };
        let public = public_setup(&setup);
        pending.setups.push(setup);
        save_pending_setups(&pending)?;
        Ok(public)
    })
    .await
    .context("Telegram setup save task failed")?
}

pub(crate) async fn poll_telegram_setup(id: &str) -> Result<TelegramSetupPoll> {
    let _setup_guard = telegram_setup_lock()?;
    let setup_id = id.to_string();
    let (snapshot, terminal) = tokio::task::spawn_blocking(move || -> Result<_> {
        let _guard = messenger_state_lock()?;
        let mut pending = load_pending_setups()?;
        let config = load_config()?.unwrap_or_default();
        if let Some(account) = config
            .accounts
            .iter()
            .find(|account| account.id() == setup_id)
        {
            let before = pending.setups.len();
            pending.setups.retain(|setup| setup.id != setup_id);
            if pending.setups.len() != before {
                save_pending_setups(&pending)?;
            }
            return Ok((
                None,
                Some(TelegramSetupPoll {
                    state: "connected".to_string(),
                    setup: None,
                    account: Some(public_account(account)),
                }),
            ));
        }
        if expire_pending_setups(&mut pending, crate::session::now_ms()) {
            save_pending_setups(&pending)?;
        }
        if let Some(setup) = pending.setups.iter().find(|setup| setup.id == setup_id) {
            Ok((Some(setup.clone()), None))
        } else {
            Ok((
                None,
                Some(TelegramSetupPoll {
                    state: "expired".to_string(),
                    setup: None,
                    account: None,
                }),
            ))
        }
    })
    .await
    .context("Telegram setup read task failed")??;
    if let Some(terminal) = terminal {
        return Ok(terminal);
    }
    let snapshot = snapshot.context("Telegram setup disappeared while reading it")?;

    let (next, connection) = match (
        snapshot.discovered_user_id.clone(),
        snapshot.discovered_chat_id.clone(),
    ) {
        (Some(user_id), Some(chat_id)) => (snapshot.next_update_id, Some((user_id, chat_id))),
        _ => {
            let updates = telegram_updates(&snapshot.bot_token, snapshot.next_update_id).await?;
            (
                next_update_id(&updates, snapshot.next_update_id),
                telegram_connection(&updates, &snapshot.user_name, &snapshot.code),
            )
        }
    };

    let setup_id = id.to_string();
    let discovered = connection.clone();
    let progress = tokio::task::spawn_blocking(move || -> Result<TelegramSetupPoll> {
        let _guard = messenger_state_lock()?;
        let config = load_config()?.unwrap_or_default();
        let mut pending = load_pending_setups()?;
        if let Some(account) = config
            .accounts
            .iter()
            .find(|account| account.id() == setup_id)
        {
            let before = pending.setups.len();
            pending.setups.retain(|setup| setup.id != setup_id);
            if pending.setups.len() != before {
                save_pending_setups(&pending)?;
            }
            return Ok(TelegramSetupPoll {
                state: "connected".to_string(),
                setup: None,
                account: Some(public_account(account)),
            });
        }
        if expire_pending_setups(&mut pending, crate::session::now_ms()) {
            save_pending_setups(&pending)?;
        }
        let Some(index) = pending.setups.iter().position(|setup| setup.id == setup_id) else {
            return Ok(TelegramSetupPoll {
                state: "expired".to_string(),
                setup: None,
                account: None,
            });
        };
        pending.setups[index].next_update_id = next;
        if let Some((user_id, chat_id)) = discovered {
            pending.setups[index].discovered_user_id = Some(user_id);
            pending.setups[index].discovered_chat_id = Some(chat_id);
        }
        let setup = public_setup(&pending.setups[index]);
        save_pending_setups(&pending)?;
        Ok(TelegramSetupPoll {
            state: "waiting".to_string(),
            setup: Some(setup),
            account: None,
        })
    })
    .await
    .context("Telegram setup progress task failed")??;
    if connection.is_none() || progress.state != "waiting" {
        return Ok(progress);
    }

    let _ = telegram_updates(&snapshot.bot_token, next).await?;

    let setup_id = id.to_string();
    tokio::task::spawn_blocking(move || -> Result<TelegramSetupPoll> {
        let _guard = messenger_state_lock()?;
        let mut config = load_config()?.unwrap_or_default();
        let mut pending = load_pending_setups()?;
        if let Some(account) = config
            .accounts
            .iter()
            .find(|account| account.id() == setup_id)
        {
            let before = pending.setups.len();
            pending.setups.retain(|setup| setup.id != setup_id);
            if pending.setups.len() != before {
                save_pending_setups(&pending)?;
            }
            return Ok(TelegramSetupPoll {
                state: "connected".to_string(),
                setup: None,
                account: Some(public_account(account)),
            });
        }
        if expire_pending_setups(&mut pending, crate::session::now_ms()) {
            save_pending_setups(&pending)?;
        }
        let Some(index) = pending.setups.iter().position(|setup| setup.id == setup_id) else {
            return Ok(TelegramSetupPoll {
                state: "expired".to_string(),
                setup: None,
                account: None,
            });
        };
        let setup = pending.setups[index].clone();
        let user_id = setup
            .discovered_user_id
            .clone()
            .context("Telegram setup lost its discovered user")?;
        let chat_id = setup
            .discovered_chat_id
            .clone()
            .context("Telegram setup lost its discovered chat")?;
        let account = MessengerAccount::Telegram {
            id: setup.id,
            session: setup.session,
            bot_token: setup.bot_token,
            user_name: setup.user_name,
            allowed_user_ids: vec![user_id],
            allowed_chat_ids: vec![chat_id],
        };
        config.accounts.push(account.clone());
        save_new_account(&config)?;
        pending.setups.remove(index);
        save_pending_setups(&pending)?;
        Ok(TelegramSetupPoll {
            state: "connected".to_string(),
            setup: None,
            account: Some(public_account(&account)),
        })
    })
    .await
    .context("Telegram setup completion task failed")?
}

pub(crate) fn cancel_telegram_setup(id: &str) -> Result<()> {
    let _setup_guard = telegram_setup_lock()?;
    let _guard = messenger_state_lock()?;
    let mut pending = load_pending_setups()?;
    let before = pending.setups.len();
    pending.setups.retain(|setup| setup.id != id);
    if pending.setups.len() == before {
        bail!("no pending Telegram setup `{id}`");
    }
    save_pending_setups(&pending)
}

pub(crate) fn remove_account(id: &str) -> Result<()> {
    let _guard = messenger_state_lock()?;
    let mut config = require_config()?;
    let before = config.accounts.len();
    config.accounts.retain(|account| account.id() != id);
    if config.accounts.len() == before {
        bail!("no messenger account `{id}`");
    }
    save_config(&config)
}

fn public_account(account: &MessengerAccount) -> PublicMessengerAccount {
    match account {
        MessengerAccount::Telegram {
            id,
            session,
            user_name,
            allowed_user_ids,
            allowed_chat_ids,
            ..
        } => PublicMessengerAccount {
            id: id.clone(),
            platform: "telegram".to_string(),
            session: session.clone(),
            user_name: user_name.clone(),
            allowed_user_ids: allowed_user_ids.clone(),
            allowed_chat_ids: allowed_chat_ids.clone(),
        },
        MessengerAccount::Slack { id, session, .. } => PublicMessengerAccount {
            id: id.clone(),
            platform: "slack".to_string(),
            session: session.clone(),
            user_name: id.clone(),
            allowed_user_ids: Vec::new(),
            allowed_chat_ids: Vec::new(),
        },
    }
}

pub(crate) fn messenger_overview() -> Result<MessengerOverview> {
    let (configured_accounts, pending_setups) = {
        let _guard = messenger_state_lock()?;
        let config = load_config()?.unwrap_or_default();
        let mut pending = load_pending_setups()?;
        if expire_pending_setups(&mut pending, crate::session::now_ms()) {
            save_pending_setups(&pending)?;
        }
        (
            config.accounts.iter().map(public_account).collect(),
            pending.setups.iter().map(public_setup).collect(),
        )
    };
    let path = status_path()?;
    let mut runtime: Option<serde_json::Value> = match fs::read(&path) {
        Ok(bytes) => Some(
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    if let Some(serde_json::Value::Object(runtime)) = runtime.as_mut() {
        let live = runtime
            .get("pid")
            .and_then(serde_json::Value::as_u64)
            .and_then(|pid| u32::try_from(pid).ok())
            .is_some_and(crate::session::pid_is_live);
        runtime.insert("live".to_string(), serde_json::Value::Bool(live));
    }
    Ok(MessengerOverview {
        configured_accounts,
        pending_setups,
        runtime,
    })
}

fn status(json: bool) -> Result<i32> {
    let overview = messenger_overview()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&overview)?);
    } else if let Some(runtime) = overview.runtime {
        let state = if runtime
            .get("live")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            runtime
                .get("state")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
        } else {
            "stopped"
        };
        crate::tm_println!("messenger runtime: {state}");
        if let Some(error) = runtime.get("error").and_then(serde_json::Value::as_str) {
            crate::tm_println!("{error}");
        }
        for account in runtime
            .get("accounts")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = account
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let target = account
                .get("sessionId")
                .and_then(serde_json::Value::as_str)
                .or_else(|| account.get("session").and_then(serde_json::Value::as_str))
                .unwrap_or("unresolved");
            let state = account
                .get("state")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            crate::tm_println!("{id}: {state} -> {target}");
            if let Some(error) = account.get("error").and_then(serde_json::Value::as_str) {
                crate::tm_println!("  {error}");
            }
        }
    } else {
        crate::tm_println!(
            "messenger runtime has not reported yet ({} configured accounts)",
            overview.configured_accounts.len()
        );
    }
    if !json {
        if let Some(state) = crate::commands::messenger_ingress::load_messenger_state()? {
            let mut queued = std::collections::BTreeMap::<&str, (usize, usize)>::new();
            for route in state.routes.values() {
                match route.status.as_deref() {
                    Some("pending") => queued.entry(&route.account_id).or_default().0 += 1,
                    Some("accepted") if route.outbound_text.is_some() => {
                        queued.entry(&route.account_id).or_default().1 += 1;
                    }
                    _ => {}
                }
            }
            for (id, (incoming, outgoing)) in queued {
                crate::tm_println!(
                    "{id}: {incoming} incoming and {outgoing} outgoing messages waiting for delivery"
                );
            }
        }
        for setup in overview.pending_setups {
            crate::tm_println!(
                "@{} pairing pending. Run tm setup messenger confirm-telegram {} after sending the connection command",
                setup.user_name,
                setup.id
            );
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_ingress_checks_account_scope_and_safe_routes() {
        {
            let mut account = MessengerAccount::Telegram {
                id: "agent_a".to_string(),
                session: "global:research".to_string(),
                bot_token: "123456:secret_token".to_string(),
                user_name: "agent_a_bot".to_string(),
                allowed_user_ids: vec!["123".to_string()],
                allowed_chat_ids: Vec::new(),
            };
            assert!(validate_account(&account).is_err());
            account = MessengerAccount::Telegram {
                id: "agent_a".to_string(),
                session: "global:research".to_string(),
                bot_token: "123456:secret_token".to_string(),
                user_name: "agent_a_bot".to_string(),
                allowed_user_ids: Vec::new(),
                allowed_chat_ids: vec!["-100456".to_string()],
            };
            assert!(validate_account(&account).is_err());
        }

        {
            let mut guard = crate::test_env::EnvGuard::new();
            guard.set_var("TM_TELEGRAM_API_BASE", "https://telegram-proxy.example");
            assert!(telegram_api_url("123:secret", "getMe").is_err());
            guard.set_var("TM_TELEGRAM_API_BASE", "http://127.0.0.1:54321");
            assert_eq!(
                telegram_api_url("123:secret", "getMe").unwrap(),
                "http://127.0.0.1:54321/bot123:secret/getMe"
            );
        }

        {
            assert_eq!(
                telegram_connection(
                    &[telegram_update("/start setup-code", "supergroup", None)],
                    "agent_a_bot",
                    "setup-code"
                ),
                None
            );
            assert_eq!(
                telegram_connection(
                    &[telegram_update(
                        "/connect@agent_a_bot wrong",
                        "supergroup",
                        None
                    )],
                    "agent_a_bot",
                    "setup-code"
                ),
                None
            );
            assert_eq!(
                telegram_connection(
                    &[telegram_update(
                        "/connect@agent_a_bot setup-code",
                        "private",
                        None
                    )],
                    "agent_a_bot",
                    "setup-code"
                ),
                None
            );
            assert_eq!(
                telegram_connection(
                    &[telegram_update(
                        "/connect@agent_a_bot setup-code",
                        "supergroup",
                        Some("public_group")
                    )],
                    "agent_a_bot",
                    "setup-code"
                ),
                None
            );
            assert_eq!(
                telegram_connection(
                    &[telegram_update("/connect setup-code", "supergroup", None)],
                    "agent_a_bot",
                    "setup-code"
                ),
                None
            );
        }

        {
            let mut second = telegram_update("ignored", "supergroup", None);
            second.update_id = 87;
            assert_eq!(
                next_update_id(&[telegram_update("ignored", "group", None), second], 10),
                88
            );
        }
    }

    fn slack_account_fixture() -> MessengerAccount {
        MessengerAccount::Slack {
            id: "demo-app_partner".to_string(),
            session: "global:triumph".to_string(),
            bot_token: "xoxb-12345-67890-abcdef".to_string(),
            app_token: "xapp-1-A0123456789-9876543210-fedcba".to_string(),
            team_id: "T0123456789".to_string(),
            owner: None,
            allow_channel_posts: true,
            channel_agents: Default::default(),
        }
    }

    #[test]
    fn slack_delivery_uses_only_the_configured_channel_and_redacts_secrets() {
        {
            let mut account = slack_account_fixture();
            if let MessengerAccount::Slack {
                ref mut channel_agents,
                ..
            } = account
            {
                channel_agents.insert(
                    "C0PARTNER01".to_string(),
                    "global:demo-app-sunsama".to_string(),
                );
            }
            validate_account(&account).unwrap();
            assert_eq!(
                account.session_for_channel(Some("C0PARTNER01")),
                "global:demo-app-sunsama"
            );
            assert_eq!(
                account.session_for_channel(Some("C0OTHER0001")),
                "global:triumph"
            );
            assert_eq!(account.session_for_channel(None), "global:triumph");
            assert_eq!(
                account.bound_references(),
                vec!["global:triumph", "global:demo-app-sunsama"]
            );
            let json = serde_json::to_value(&account).unwrap();
            assert_eq!(
                json["channelAgents"]["C0PARTNER01"],
                "global:demo-app-sunsama"
            );

            if let MessengerAccount::Slack {
                ref mut channel_agents,
                ..
            } = account
            {
                channel_agents.insert(
                    "D0DIRECT001".to_string(),
                    "global:demo-app-sunsama".to_string(),
                );
            }
            assert!(
                validate_account(&account).is_err(),
                "a direct-message channel is refused"
            );
        }

        {
            let account = slack_account_fixture();
            let public = public_account(&account);
            assert_eq!(public.id, "demo-app_partner");
            assert_eq!(public.platform, "slack");
            assert_eq!(public.session, "global:triumph");
            assert_eq!(public.user_name, "demo-app_partner");
            assert!(public.allowed_user_ids.is_empty());
            assert!(public.allowed_chat_ids.is_empty());

            let public_json = serde_json::to_string(&public).unwrap();
            assert!(!public_json.contains("botToken"));
            assert!(!public_json.contains("appToken"));
            assert!(!public_json.contains("xoxb-"));
            assert!(!public_json.contains("xapp-"));
        }
    }

    fn telegram_update(text: &str, chat_kind: &str, chat_username: Option<&str>) -> TelegramUpdate {
        TelegramUpdate {
            update_id: 41,
            message: Some(TelegramUpdateMessage {
                text: Some(text.to_string()),
                from: Some(TelegramUpdateUser {
                    id: 123,
                    is_bot: false,
                }),
                chat: TelegramUpdateChat {
                    id: -100456,
                    kind: chat_kind.to_string(),
                    username: chat_username.map(str::to_string),
                },
            }),
        }
    }
}
