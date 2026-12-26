use std::fs;
use std::io::ErrorKind;
use std::sync::Mutex;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

const RECENT_LIMIT: usize = 50;
static WRITES: Mutex<()> = Mutex::new(());

#[derive(Debug)]
pub enum Request {
    List {
        topic: Option<String>,
        active: bool,
    },
    Append {
        topic: String,
        kind: Kind,
        text: String,
    },
    Edit {
        id: String,
        text: String,
    },
    Remove {
        id: String,
    },
}

pub fn run_command(request: Request) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load_coordinator()?;
    let draft = match request {
        Request::List { topic, active } => {
            let updates: Vec<Update> = client.get_json("/api/fleet/policies")?;
            let topic = topic.map(|topic| topic.trim().to_lowercase());
            let entries: Vec<_> = if active {
                active_updates(&updates).collect()
            } else {
                updates.iter().rev().collect()
            };
            let matches: Vec<_> = entries
                .into_iter()
                .filter(|entry| {
                    topic
                        .as_ref()
                        .is_none_or(|topic| entry.draft.topic.to_lowercase() == *topic)
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&matches)?);
            return Ok(0);
        }
        Request::Append { topic, kind, text } => Draft {
            id: crate::federation::random_hex(16),
            topic,
            kind,
            text,
            replaces: None,
            removed: false,
        },
        Request::Edit { id, text } => revision(&client, id, Some(text))?,
        Request::Remove { id } => revision(&client, id, None)?,
    };
    let update: Update = client.post_json_idempotent("/api/fleet/policies", &draft)?;
    println!("{}", serde_json::to_string_pretty(&update)?);
    Ok(0)
}

fn revision(
    client: &crate::commands::federated::DaemonClient,
    id: String,
    text: Option<String>,
) -> Result<Draft> {
    let updates: Vec<Update> = client.get_json("/api/fleet/policies")?;
    let current = active_updates(&updates)
        .find(|entry| entry.draft.id == id)
        .context("policy is no longer active")?;
    let removed = text.is_none();
    Ok(Draft {
        id: crate::federation::random_hex(16),
        topic: current.draft.topic.clone(),
        kind: current.draft.kind,
        text: text.unwrap_or_default(),
        replaces: Some(id),
        removed,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Standing,
    Temporary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub id: String,
    pub topic: String,
    pub kind: Kind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub removed: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Draft {
    pub fn validate(&mut self) -> Result<()> {
        ensure!(
            !self.id.is_empty()
                && self.id.len() <= 128
                && self
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_:.".contains(&byte)),
            "invalid policy update id"
        );
        self.topic = self.topic.trim().into();
        self.text = self.text.trim().into();
        ensure!(
            !self.topic.is_empty() && self.topic.len() <= 256 && !self.topic.contains(['\r', '\n']),
            "enter a topic of up to 256 bytes"
        );
        ensure!(
            self.removed || (!self.text.is_empty() && self.text.len() <= 8192),
            "enter policy text of up to 8192 bytes"
        );
        ensure!(
            !self.removed || (self.replaces.is_some() && self.text.is_empty()),
            "a removal must reference an active policy"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    #[serde(flatten)]
    pub draft: Draft,
    pub created_at_ms: u64,
    pub author: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicySummary {
    pub standing: Vec<Update>,
    pub temporary: Vec<Update>,
    pub recent: Vec<Update>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetConfiguration {
    #[serde(default)]
    pub release: Option<String>,
    pub policies: Option<PolicySummary>,
    pub scheduled_commands: Option<Vec<crate::scheduled_commands::ScheduleDefinition>>,
    pub context: Option<ContextIndex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_pool: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machine_pools: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) automations: std::collections::BTreeMap<String, crate::tree::Automation>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) models: std::collections::BTreeMap<String, crate::tree::ModelListing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) local_status: Option<crate::local_health::AppStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) access: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_device_approval: Option<crate::cloud_devices::PendingApproval>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextIndex {
    pub state: String,
    pub desired: Option<String>,
    pub applied: Option<String>,
    pub selected_sets: Vec<String>,
    pub paths: Vec<String>,
}

pub fn configuration(
    machine_label: &str,
    machine_id: &str,
    participant: bool,
) -> FleetConfiguration {
    let snapshot = crate::config_engine::runtime_global_snapshot().ok();
    let engine = snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.engine.as_ref());
    FleetConfiguration {
        release: option_env!("TM_RELEASE_TAG").map(str::to_owned),
        machine_pool: engine
            .and_then(|engine| engine.value.machine_policy(machine_id, machine_label).pool),
        machine_pools: engine
            .map(|engine| engine.value.machine_pools.keys().cloned().collect())
            .unwrap_or_default(),
        automations: crate::tree::automations().unwrap_or_default(),
        models: crate::tree::models().unwrap_or_default(),
        local_status: crate::local_health::cached_status(),
        access: None,
        pending_device_approval: None,
        policies: if participant {
            read_synced_summary().unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read synced fleet policies");
                None
            })
        } else {
            summary().map(Some).unwrap_or_else(|error| {
                tracing::warn!(%error, "could not project fleet policies");
                None
            })
        },
        scheduled_commands: crate::scheduled_commands::schedule_definitions(
            machine_label,
            machine_id,
        )
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "could not project scheduled commands");
            None
        }),
        context: crate::global_context::projected_status()
            .ok()
            .map(|context| ContextIndex {
                state: context.state,
                desired: context.desired,
                applied: context.applied,
                selected_sets: context.selected_sets,
                paths: context.paths,
            }),
    }
}

pub fn read() -> Result<Vec<Update>> {
    let path = crate::paths::state_dir()?.join("fleet-policy-log.json");
    match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

pub fn summary() -> Result<PolicySummary> {
    let updates = read()?;
    let (standing, temporary) = active_updates(&updates)
        .cloned()
        .partition(|entry| entry.draft.kind == Kind::Standing);
    let recent = updates.into_iter().rev().take(RECENT_LIMIT).collect();
    Ok(PolicySummary {
        standing,
        temporary,
        recent,
    })
}

pub fn synced_summary_path() -> Result<std::path::PathBuf> {
    Ok(crate::paths::state_dir()?.join("fleet-policies-synced.json"))
}

pub fn read_synced_summary() -> Result<Option<PolicySummary>> {
    let path = synced_summary_path()?;
    crate::paths::read_json_opt(&path)
}

pub fn write_synced_summary(summary: &PolicySummary) -> Result<()> {
    let path = synced_summary_path()?;
    let bytes = serde_json::to_vec_pretty(summary).context("encode synced fleet policies")?;
    crate::paths::atomic_write_private(&path, &bytes)
}

pub fn active_summary(participant: bool) -> Result<Option<PolicySummary>> {
    if participant {
        read_synced_summary()
    } else {
        Ok(Some(summary()?))
    }
}

fn active_updates(updates: &[Update]) -> impl Iterator<Item = &Update> {
    let mut topics = std::collections::HashSet::new();
    let mut replaced = std::collections::HashSet::new();
    updates.iter().rev().filter(move |entry| {
        let draft = &entry.draft;
        if let Some(id) = &draft.replaces {
            replaced.insert(id.as_str());
        }
        let current = match draft.kind {
            Kind::Standing => topics.insert(draft.topic.to_lowercase()),
            Kind::Temporary => !replaced.contains(draft.id.as_str()),
        };
        current && !draft.removed
    })
}

pub enum AppendOutcome {
    Saved(Update),
    Conflict(&'static str),
}

pub fn append(draft: Draft, author: &str) -> Result<AppendOutcome> {
    let _lock = WRITES
        .lock()
        .map_err(|_| anyhow::anyhow!("policy log lock poisoned"))?;
    let mut updates = read()?;
    if let Some(existing) = updates.iter().find(|entry| entry.draft.id == draft.id) {
        return Ok(if existing.draft == draft && existing.author == author {
            AppendOutcome::Saved(existing.clone())
        } else {
            AppendOutcome::Conflict("Policy update ID already used")
        });
    }
    if let Some(id) = &draft.replaces
        && !active_updates(&updates).any(|entry| {
            entry.draft.id == *id
                && entry.draft.topic == draft.topic
                && entry.draft.kind == draft.kind
        })
    {
        return Ok(AppendOutcome::Conflict(
            "Policy changed. Reopen it to edit the latest version.",
        ));
    }
    let update = Update {
        draft,
        created_at_ms: crate::session::now_ms(),
        author: author.to_owned(),
    };
    updates.push(update.clone());
    let path = crate::paths::state_dir()?.join("fleet-policy-log.json");
    let bytes = serde_json::to_vec_pretty(&updates).context("encode fleet policy history")?;
    crate::paths::atomic_write_private(&path, &bytes)?;
    Ok(AppendOutcome::Saved(update))
}
