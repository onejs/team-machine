use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::{
    CanonicalEvent, Policy, PolicyFile, PolicyInput, PrivilegeCaller, Rule, RuleFields, Verdict,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, schemars::JsonSchema)]
pub enum HookEvent {
    #[serde(rename = "tool.before")]
    ToolBefore,
    #[serde(rename = "tool.after")]
    ToolAfter,
    #[serde(rename = "prompt.submit")]
    PromptSubmit,
    #[serde(rename = "turn.stop")]
    TurnStop,
    #[serde(rename = "session.start")]
    SessionStart,
    #[serde(rename = "session.end")]
    SessionEnd,
    #[serde(rename = "notification")]
    Notification,
    #[serde(rename = "session.started")]
    SessionStarted,
    #[serde(rename = "session.ended")]
    SessionEnded,
    #[serde(rename = "session.state")]
    SessionState,
    #[serde(rename = "session.finished")]
    SessionFinished,
    #[serde(rename = "turn.started")]
    TurnStarted,
    #[serde(rename = "turn.ended")]
    TurnEnded,
    #[serde(rename = "question.asked")]
    QuestionAsked,
    #[serde(rename = "message.sent")]
    MessageSent,
    #[serde(rename = "session.action")]
    SessionAction,
    #[serde(rename = "share.created")]
    ShareCreated,
    #[serde(rename = "inbox.answered")]
    InboxAnswered,
    #[serde(rename = "task.create.before")]
    TaskCreateBefore,
    #[serde(rename = "task.update.before")]
    TaskUpdateBefore,
    #[serde(rename = "task.slots.before")]
    TaskSlotsBefore,
    #[serde(rename = "session.resume.before")]
    SessionResumeBefore,
    #[serde(rename = "task.updated")]
    TaskUpdated,
    #[serde(rename = "account.limited")]
    AccountLimited,
    #[serde(rename = "machine.pressure")]
    MachinePressure,
    #[serde(rename = "process.sampled")]
    ProcessSampled,
    #[serde(rename = "schedule")]
    Schedule,
    #[serde(rename = "standing")]
    Standing,
}

impl From<CanonicalEvent> for HookEvent {
    fn from(value: CanonicalEvent) -> Self {
        match value {
            CanonicalEvent::PreToolUse => Self::ToolBefore,
            CanonicalEvent::PostToolUse => Self::ToolAfter,
            CanonicalEvent::UserPromptSubmit => Self::PromptSubmit,
            CanonicalEvent::Stop => Self::TurnStop,
            CanonicalEvent::SessionStart => Self::SessionStart,
            CanonicalEvent::SessionEnd => Self::SessionEnd,
            CanonicalEvent::Notification => Self::Notification,
        }
    }
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ToolBefore => "tool.before",
            Self::ToolAfter => "tool.after",
            Self::PromptSubmit => "prompt.submit",
            Self::TurnStop => "turn.stop",
            Self::SessionStart => "session.start",
            Self::SessionEnd => "session.end",
            Self::Notification => "notification",
            Self::SessionStarted => "session.started",
            Self::SessionEnded => "session.ended",
            Self::SessionState => "session.state",
            Self::SessionFinished => "session.finished",
            Self::TurnStarted => "turn.started",
            Self::TurnEnded => "turn.ended",
            Self::QuestionAsked => "question.asked",
            Self::MessageSent => "message.sent",
            Self::SessionAction => "session.action",
            Self::ShareCreated => "share.created",
            Self::InboxAnswered => "inbox.answered",
            Self::TaskCreateBefore => "task.create.before",
            Self::TaskUpdateBefore => "task.update.before",
            Self::TaskSlotsBefore => "task.slots.before",
            Self::SessionResumeBefore => "session.resume.before",
            Self::TaskUpdated => "task.updated",
            Self::AccountLimited => "account.limited",
            Self::MachinePressure => "machine.pressure",
            Self::ProcessSampled => "process.sampled",
            Self::Schedule => "schedule",
            Self::Standing => "standing",
        }
    }

    pub fn is_synchronous(self) -> bool {
        self.harness_event().is_some()
            || matches!(
                self,
                Self::TaskCreateBefore
                    | Self::TaskUpdateBefore
                    | Self::TaskSlotsBefore
                    | Self::SessionResumeBefore
            )
    }

    pub fn harness_event(self) -> Option<CanonicalEvent> {
        Some(match self {
            Self::ToolBefore => CanonicalEvent::PreToolUse,
            Self::ToolAfter => CanonicalEvent::PostToolUse,
            Self::PromptSubmit => CanonicalEvent::UserPromptSubmit,
            Self::TurnStop => CanonicalEvent::Stop,
            Self::SessionStart => CanonicalEvent::SessionStart,
            Self::SessionEnd => CanonicalEvent::SessionEnd,
            Self::Notification => CanonicalEvent::Notification,
            _ => return None,
        })
    }
}

const HARNESS_EVENTS: [CanonicalEvent; 7] = [
    CanonicalEvent::PreToolUse,
    CanonicalEvent::PostToolUse,
    CanonicalEvent::UserPromptSubmit,
    CanonicalEvent::Stop,
    CanonicalEvent::SessionStart,
    CanonicalEvent::SessionEnd,
    CanonicalEvent::Notification,
];

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct Hook {
    pub id: String,
    #[serde(rename = "on")]
    pub event: HookEvent,
    #[serde(flatten)]
    pub operation: HookOperation,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum HookOperation {
    Action(RuleFields),
    Run {
        run: Vec<String>,
        #[serde(flatten)]
        options: HookOptions,
    },
    /// a tree file (`schedules/`, `events/`, `rules/`) whose default export runs
    Module {
        module: PathBuf,
        #[serde(flatten)]
        options: HookOptions,
    },
    Workflow {
        workflow: String,
        #[serde(flatten)]
        options: HookOptions,
    },
}

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct HookOptions {
    pub machines: Vec<String>,
    pub env: std::collections::BTreeMap<String, String>,
    pub cwd: Option<String>,
    pub every: Option<HookDuration>,
    #[schemars(with = "Option<String>")]
    pub cron: Option<crate::cron::Cron>,
    pub timeout: Option<HookDuration>,
    pub notify: Option<String>,
    pub notify_success: bool,
    pub required: bool,
    pub background: bool,
}

#[derive(Debug, Clone, Copy, schemars::JsonSchema)]
pub struct HookDuration(#[schemars(with = "String")] pub Duration);

impl<'de> Deserialize<'de> for HookDuration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let input = String::deserialize(deserializer)?;
        let millis =
            tm_machine::time::parse_duration_ms(&input).map_err(serde::de::Error::custom)?;
        if millis == 0 {
            return Err(serde::de::Error::custom("hook duration must be positive"));
        }
        Ok(Self(Duration::from_millis(millis)))
    }
}

#[derive(Debug, Clone, schemars::JsonSchema)]
pub struct HookFile {
    pub hooks: Vec<Hook>,
    #[schemars(flatten)]
    pub(crate) policy: PolicyFile,
}

impl HookFile {
    /// a compiled tree's hooks and policy sections, `{ hooks: [...], <section>: ... }`
    pub fn from_value(path: &Path, document: Value) -> Result<Self> {
        let result = Self::decode(path, document);
        result.with_context(|| format!("read hooks from {}", path.display()))
    }

    fn decode(path: &Path, mut document: Value) -> Result<Self> {
        let fields = document
            .as_object_mut()
            .context("expected a hooks mapping")?;
        let hooks = fields.remove("hooks").unwrap_or(Value::Array(Vec::new()));
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        let mut rules = Vec::new();
        for (index, value) in hooks
            .as_array()
            .context("hooks must be a list")?
            .iter()
            .enumerate()
        {
            let operations = ["action", "run", "module", "workflow"]
                .into_iter()
                .filter(|key| value.get(*key).is_some())
                .count();
            ensure!(
                operations == 1,
                "hook {} must specify exactly one of action, run, module, workflow",
                index + 1
            );
            let entry: Hook = serde_json::from_value(value.clone())
                .with_context(|| format!("invalid hook {}", index + 1))?;
            ensure!(
                !entry.id.is_empty()
                    && entry
                        .id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)),
                "hook {} needs an id containing letters, digits, hyphens, underscores or dots",
                index + 1
            );
            ensure!(
                seen.insert(entry.id.clone()),
                "duplicate hook id `{}`",
                entry.id
            );
            if entry.event == HookEvent::Standing {
                ensure!(
                    matches!(&entry.operation, HookOperation::Module { options, .. } if options.timeout.is_none()),
                    "always-running schedule `{}` takes no timeout",
                    entry.id
                );
            }
            match &entry.operation {
                HookOperation::Action(fields) => rules.push(Rule {
                    on: vec![entry.event.harness_event().with_context(|| {
                        format!(
                            "hook `{}` specifies an action for an asynchronous event",
                            entry.id
                        )
                    })?],
                    fields: fields.clone(),
                }),
                HookOperation::Run { run, options } => {
                    ensure!(
                        run.first()
                            .is_some_and(|program| !program.trim().is_empty()),
                        "hook `{}` needs a program to run",
                        entry.id
                    );
                    entry.check_schedule(options)?;
                }
                HookOperation::Module { module, options } => {
                    ensure!(
                        module.is_absolute(),
                        "hook `{}` names a module by a relative path",
                        entry.id
                    );
                    entry.check_schedule(options)?;
                }
                HookOperation::Workflow { workflow, options } => {
                    ensure!(
                        !workflow.trim().is_empty(),
                        "hook `{}` needs a workflow id",
                        entry.id
                    );
                    entry.check_schedule(options)?;
                }
            }
            entries.push(entry);
        }
        ensure!(
            !fields.contains_key("rule"),
            "rules belong in the hooks list"
        );
        let mut policy = tm_machine::config_file::parse::<PolicyFile>(document, path)?.value;
        crate::validate_policy_settings(&policy)?;
        Policy::check_rules(&rules)?;
        policy.rules = rules;
        Ok(Self {
            hooks: entries,
            policy,
        })
    }
}

// native provider adapters need time to deliver the verdict after an executable hook expires.
pub const PROVIDER_WATCHDOG_SECS: u64 = 305;
const MAX_SYNC_TIMEOUT: Duration = Duration::from_secs(300);

impl Hook {
    /// the tree file this hook runs, when it runs one
    pub fn module(&self) -> Option<&Path> {
        match &self.operation {
            HookOperation::Module { module, .. } => Some(module),
            _ => None,
        }
    }

    pub fn test_action(
        &self,
        input: &PolicyInput<'_>,
        caller: Option<&PrivilegeCaller>,
    ) -> Result<Verdict> {
        let HookOperation::Action(fields) = &self.operation else {
            anyhow::bail!("hook `{}` does not use a built-in action", self.id);
        };
        let policy = Policy::compile(vec![Rule {
            on: vec![input.event],
            fields: fields.clone(),
        }])?;
        Ok(policy.evaluate_for(input, caller))
    }

    fn check_schedule(&self, options: &HookOptions) -> Result<()> {
        let configured = usize::from(options.every.is_some()) + usize::from(options.cron.is_some());
        if self.event == HookEvent::Schedule {
            ensure!(
                configured == 1,
                "schedule hook `{}` needs one of every or cron",
                self.id
            );
        } else {
            if self.event.is_synchronous() {
                ensure!(
                    options
                        .timeout
                        .is_none_or(|timeout| timeout.0 <= MAX_SYNC_TIMEOUT),
                    "synchronous hook `{}` timeout must be at most 5m",
                    self.id
                );
            }
            ensure!(
                configured == 0,
                "hook `{}` declares a schedule on another event",
                self.id
            );
        }
        Ok(())
    }
}

pub fn convert_legacy_policy(raw: &str, layer_id: &str) -> Result<Value> {
    Policy::from_toml(raw)?;
    let mut document = serde_json::to_value(toml::from_str::<toml::Table>(raw)?)?;
    let fields = document.as_object_mut().context("expected policy table")?;
    ensure!(
        !fields.contains_key("hooks"),
        "legacy policy already has a hooks key"
    );
    let mut hooks = Vec::new();
    if let Some(rules) = fields.remove("rule") {
        let Value::Array(rules) = rules else {
            anyhow::bail!("expected legacy policy rule list");
        };
        for (index, rule) in rules.into_iter().enumerate() {
            let Value::Object(mut fields) = rule else {
                anyhow::bail!("expected legacy policy rule");
            };
            let events: Vec<CanonicalEvent> = fields
                .remove("on")
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            let events = if events.is_empty() {
                &HARNESS_EVENTS
            } else {
                events.as_slice()
            };
            for event in HARNESS_EVENTS.iter().filter(|event| events.contains(event)) {
                let name = serde_json::to_value(HookEvent::from(*event))?;
                let event_id = name.as_str().expect("hook event serializes as a string");
                let mut hook = fields.clone();
                hook.insert(
                    "id".into(),
                    format!("legacy-{layer_id}-{}-{event_id}", index + 1).into(),
                );
                hook.insert("on".into(), name);
                hooks.push(Value::Object(hook));
            }
        }
    }
    fields.insert("hooks".into(), Value::Array(hooks));
    Ok(document)
}
