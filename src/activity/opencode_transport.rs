//! opencode live activity transport — injected local plugin + JSONL tail.
//!
//! OpenCode v2 loads plugin directories from config. Team Machine writes a
//! per-session plugin directory, appends it to OpenCode's inline config, and
//! tails the JSONL rows that plugin writes. This gives exact tool-call
//! boundaries, user messages, and edit metadata without scraping the TUI.
//!
//! The plugin translates the v2 hook/event vocabulary back into the v1 row
//! shapes [`OpenCodeNativeAdapter`] decodes, so the turn logic is unchanged:
//! the `prompt` hook becomes `chat.message`, text deltas become
//! `message.part.updated` rows carrying running totals, step boundaries
//! become `message.updated` rows, and execution boundaries close turns.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value as Json;

use super::{Activity, ActivitySink, OpenCodeNativeAdapter, TurnTracker};
use crate::events::{TurnStatus, TurnTrigger};

/// W1a row-level `source` for every opencode plugin activity / turn row.
const OPENCODE_SOURCE: &str = "opencode_plugin";

/// One row [`opencode_process_row`] decided to emit. Data, not direct sink
/// calls, so the turn logic is unit-testable without an event log.
#[derive(Debug, PartialEq)]
enum OpenCodeEmit {
    TurnStart {
        turn_id: String,
        native_turn_id: Option<String>,
        trigger: TurnTrigger,
    },
    TurnEnd {
        turn_id: String,
        status: TurnStatus,
        /// The failure reason on an errored turn, from the close event.
        error: Option<String>,
    },
    Activity {
        activity: Activity,
        turn_id: Option<String>,
    },
}

impl OpenCodeEmit {
    fn send_to(self, sink: &ActivitySink) {
        match self {
            OpenCodeEmit::TurnStart {
                turn_id,
                native_turn_id,
                trigger,
            } => sink.emit_turn_start(
                &turn_id,
                native_turn_id.as_deref(),
                trigger,
                OPENCODE_SOURCE,
            ),
            OpenCodeEmit::TurnEnd {
                turn_id,
                status: TurnStatus::Errored,
                error: Some(error),
            } => sink.emit_turn_failed(&turn_id, &error, OPENCODE_SOURCE),
            OpenCodeEmit::TurnEnd {
                turn_id, status, ..
            } => sink.emit_turn_end(&turn_id, status, OPENCODE_SOURCE),
            OpenCodeEmit::Activity { activity, turn_id } => sink.emit_with(
                activity,
                OPENCODE_SOURCE,
                crate::events::Confidence::Exact,
                turn_id.as_deref(),
            ),
        }
    }
}

/// Decode one opencode plugin-capture row into the turn-lifecycle and
/// activity rows it implies, advancing `tracker` and `adapter`.
///
/// OpenCode signals turn boundaries explicitly: a `chat.message` opens a
/// turn (the user message rides it); a `session.idle` / `session.error`
/// event closes it. Tool calls and file changes in between carry the open
/// turn id.
fn opencode_process_row(
    tracker: &mut TurnTracker,
    adapter: &mut OpenCodeNativeAdapter,
    value: &Json,
) -> Vec<OpenCodeEmit> {
    let mut out = Vec::new();
    let kind = value.get("kind").and_then(Json::as_str).unwrap_or("");

    // turn-open: a user chat message starts a fresh turn, closing any
    // previous one. The opencode message id is the native turn id.
    if kind == "chat.message" {
        let native = value
            .pointer("/input/messageID")
            .or_else(|| value.pointer("/message/id"))
            .or_else(|| value.pointer("/output/message/id"))
            .and_then(Json::as_str)
            .map(str::to_string);
        let (turn_id, previous) = tracker.open(native.as_deref());
        if let Some(turn_id) = previous {
            out.push(OpenCodeEmit::TurnEnd {
                turn_id,
                status: TurnStatus::Unknown,
                error: None,
            });
        }
        out.push(OpenCodeEmit::TurnStart {
            turn_id,
            native_turn_id: native,
            trigger: TurnTrigger::UserPrompt,
        });
    }

    // turn-close: the session went idle (turn done) or errored. Flush the
    // final assistant text first so it rides the turn it belongs to.
    // OpenCode v2 reports the same boundaries as execution events; the v1
    // names ride through for any server that still emits them.
    if kind == "event" {
        let end_status = match value.pointer("/event/type").and_then(Json::as_str) {
            Some("session.idle") | Some("session.execution.succeeded") => {
                Some(TurnStatus::Completed)
            }
            Some("session.error") | Some("session.execution.failed") => Some(TurnStatus::Errored),
            Some("session.execution.interrupted") => Some(TurnStatus::Interrupted),
            _ => None,
        };
        if let Some(status) = end_status {
            let turn_ref = tracker.current();
            for activity in adapter.decode_capture(value) {
                out.push(OpenCodeEmit::Activity {
                    activity,
                    turn_id: turn_ref.clone(),
                });
            }
            if let Some(turn_id) = tracker.close() {
                let error = if status == TurnStatus::Errored {
                    turn_failure_reason(value)
                } else {
                    None
                };
                out.push(OpenCodeEmit::TurnEnd {
                    turn_id,
                    status,
                    error,
                });
            }
            return out;
        }
    }

    // decode activities and ride them on the current turn.
    let turn_ref = tracker.current();
    for activity in adapter.decode_capture(value) {
        out.push(OpenCodeEmit::Activity {
            activity,
            turn_id: turn_ref.clone(),
        });
    }
    out
}

pub struct OpenCodeTransport {
    plugin_dir: PathBuf,
    capture_path: PathBuf,
    data_dir: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl OpenCodeTransport {
    pub fn start(
        session_id: &str,
        scope: &str,
        base_config_content: Option<&str>,
        sink: ActivitySink,
    ) -> Result<(Self, Vec<(String, OsString)>)> {
        let (plugin_dir, capture_path) = write_capture_plugin_file(session_id)?;
        std::fs::write(&capture_path, b"")
            .with_context(|| format!("failed to initialize {}", capture_path.display()))?;
        // OpenCode keeps snapshots, shell output and logs under
        // XDG_DATA_HOME, apart from the database bound to the durable session.
        let data_dir = crate::paths::opencode_data_dir(session_id)?;
        if data_dir.exists() {
            std::fs::remove_dir_all(&data_dir)
                .with_context(|| format!("clear stale {}", data_dir.display()))?;
        }
        let opencode_dir = data_dir.join("opencode");
        std::fs::create_dir_all(&opencode_dir)
            .with_context(|| format!("create {}", opencode_dir.display()))?;
        // opencode appends its name to XDG_DATA_HOME. Team Machine
        // passes the Go key through OPENCODE_API_KEY, but other providers still
        // read auth.json, so keep a private copy for this session.
        let shared_auth = PathBuf::from(crate::paths::expand_home(
            "~/.local/share/opencode/auth.json",
        ));
        if shared_auth.is_file() {
            std::fs::copy(&shared_auth, opencode_dir.join("auth.json")).with_context(|| {
                format!(
                    "copy {} into {}",
                    shared_auth.display(),
                    opencode_dir.display()
                )
            })?;
        }

        let mut env = build_opencode_env(&plugin_dir, base_config_content)?;
        let database = crate::paths::raw_session_dir(scope, session_id)?.join("opencode.db");
        env.push(("OPENCODE_DB".to_string(), database.into_os_string()));
        env.push((
            "XDG_DATA_HOME".to_string(),
            OsString::from(data_dir.to_string_lossy().to_string()),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_capture_tailer(
            session_id.to_string(),
            capture_path.clone(),
            Arc::clone(&stop),
            sink,
        );

        Ok((
            OpenCodeTransport {
                plugin_dir,
                capture_path,
                data_dir,
                stop,
                handle: Some(handle),
            },
            env,
        ))
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_dir_all(&self.plugin_dir);
        let _ = std::fs::remove_file(&self.capture_path);
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

pub fn write_capture_plugin_file(session_id: &str) -> Result<(PathBuf, PathBuf)> {
    let plugin_dir = crate::paths::opencode_capture_plugin_dir(session_id)?;
    let capture_path = crate::paths::opencode_capture_path(session_id)?;
    std::fs::create_dir_all(&plugin_dir)
        .with_context(|| format!("failed to create {}", plugin_dir.display()))?;
    let capture_json = serde_json::to_string(&capture_path.to_string_lossy())
        .context("serialize opencode capture path")?;
    // the Team Machine binary the plugin shells out to for a policy verdict
    // (roles.md §4), using the same path that launched this session.
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(crate::paths::BINARY_NAME));
    let exe_json = serde_json::to_string(&exe.to_string_lossy())
        .context("serialize Team Machine binary path")?;
    let watchdog_ms = tm_policy::hooks::PROVIDER_WATCHDOG_SECS * 1000;
    let plugin = format!(
        r#"import {{ appendFileSync }} from "node:fs";
import {{ spawnSync }} from "node:child_process";

const CAPTURE_PATH = {capture_json};
const TEAM_MACHINE_EXE = {exe_json};
// v2 bus events worth capturing. the turn-lifecycle names are translated to
// the v1 row shapes the Team Machine decoder reads (see the switch below);
// the v1 names ride through for any server that still emits them.
const INTERESTING_EVENTS = new Set([
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
  "session.step.started",
  "session.step.ended",
  "session.text.delta",
  "session.text.ended",
  "permission.asked",
  "permission.replied",
  "session.diff",
  "session.created",
  "session.updated",
  "session.idle",
  "session.error",
  "file.edited",
  "message.updated",
  "message.part.updated"
]);

function emit(base, kind, payload) {{
  try {{
    const row = {{
      kind,
      ts: Date.now(),
      directory: base.directory,
      worktree: base.worktree,
      project: base.project,
      ...payload
    }};
    appendFileSync(CAPTURE_PATH, JSON.stringify(row) + "\n");
  }} catch (_) {{
  }}
}}

// OpenCode v2 plugin object. deliberately no @opencode/plugin import: a
// file:// plugin has no node_modules to resolve it from, and the server only
// reads id/setup off the default export (verified against v2.0.11).
export default {{
  id: "team-machine-capture",
  async setup(ctx) {{
    const base = {{
      directory: ctx.location?.directory ?? null,
      worktree: ctx.location?.directory ?? null,
      project: ctx.location?.project?.id ?? null
    }};
    // effective model per assistant message: step.ended carries tokens but
    // no model, so step.started records it for the later rows.
    const stepModels = new Map();
    // running text per assistant message + ordinal: v2 streams incremental
    // deltas while the decoder replaces full part text, so every emitted row
    // carries the running total.
    const partTexts = new Map();

    // the TUI can select another model even when the server has our default.
    // pin the runner's selection before admission and refuse a different
    // primary route before it can send credentials or prompt text upstream.
    const configuredModel = JSON.parse(process.env.OPENCODE_CONFIG_CONTENT ?? "{{}}").model;
    if (configuredModel) {{
      const slash = configuredModel.indexOf("/");
      if (slash < 1 || slash === configuredModel.length - 1) {{
        throw new Error("Team Machine requires an OpenCode model in provider/model format");
      }}
      const providerID = configuredModel.slice(0, slash);
      const [id, variant] = configuredModel.slice(slash + 1).split('#');
      const model = {{ providerID, id, ...(variant ? {{ variant }} : {{}}) }};
      await ctx.session.hook("prompt", async (event) => {{
        await ctx.session.switchModel({{ sessionID: event.sessionID, model }});
      }});
      await ctx.session.hook("model.request", (event) => {{
        if (event.kind === "primary" &&
            (event.model.providerID !== providerID || event.model.id !== id)) {{
          throw new Error(`Team Machine requested ${{configuredModel}} but OpenCode selected ${{event.model.providerID}}/${{event.model.id}}; refusing the provider request`);
        }}
      }});
    }}

    try {{
      await ctx.session.hook("prompt", (event) => {{
        // capture must never break admission: a throw here aborts the
        // prompt, so a bug in row construction only logs.
        try {{
          emit(base, "chat.message", {{
            input: {{ sessionID: event.sessionID ?? null, messageID: event.messageID ?? null }},
            message: {{ id: event.messageID ?? null, sessionID: event.sessionID ?? null }},
            parts: [{{ type: "text", text: event.prompt?.text ?? "" }}]
          }});
        }} catch (captureError) {{
          console.error("[team-machine] prompt capture failed:", captureError?.message ?? captureError);
        }}
      }});
    }} catch (error) {{
      console.error("[team-machine] prompt hook unavailable:", error?.message ?? error);
    }}

    try {{
      await ctx.tool.hook("execute.before", (event) => {{
        const input = (event && event.input) || {{}};
        // capture must never break the tool (only the policy gate below
        // throws on purpose), so a bug in row construction only logs.
        try {{
          emit(base, "tool.execute.before", {{
            input: {{ tool: event.tool ?? "tool", sessionID: event.sessionID ?? null, callID: event.id ?? null }},
            args: input
          }});
        }} catch (captureError) {{
          console.error("[team-machine] tool capture failed:", captureError?.message ?? captureError);
        }}
        // policy gate (roles.md §4): ask Team Machine for a verdict; throwing
        // here aborts the tool before it runs. fail-open on any probe error
        // so a dead/slow Team Machine never blocks a tool the policy didn't deny.
        let blockReason = null;
        try {{
          const cmd = input.command ?? JSON.stringify(input ?? {{}});
          const res = spawnSync(TEAM_MACHINE_EXE, [
            "_policy-check",
            "--event", "tool.execute.before",
            "--tool", String(event.tool ?? ""),
            "--cwd", base.directory ?? "."
          ], {{ input: cmd, encoding: "utf8", timeout: {watchdog_ms} }});
          if (res.status === 0 && res.stdout) {{
            const verdict = JSON.parse(res.stdout.trim());
            if (verdict.decision === "block") {{
              blockReason = verdict.reason || "blocked by Team Machine policy";
            }}
          }}
        }} catch (_) {{
        }}
        if (blockReason) throw new Error("Team Machine policy: " + blockReason);
      }});
      await ctx.tool.hook("execute.after", (event) => {{
        try {{
          const result = (event && event.result) || {{}};
          const output = result.output || {{}};
          emit(base, "tool.execute.after", {{
            input: {{ tool: event.tool ?? "tool", sessionID: event.sessionID ?? null, callID: event.id ?? null }},
            args: (event && event.input) || {{}},
            output: {{
              status: event.status ?? "",
              success: event.status === "completed",
              exitCode: output.exit ?? result.metadata?.exit ?? null,
              error: event.status === "error" ? (result.error ?? true) : null
            }}
          }});
        }} catch (captureError) {{
          console.error("[team-machine] tool capture failed:", captureError?.message ?? captureError);
        }}
      }});
    }} catch (error) {{
      console.error("[team-machine] tool hooks unavailable:", error?.message ?? error);
    }}

    try {{
      const controller = new AbortController();
      const stream = (async () => {{
        try {{
          for await (const event of ctx.event.subscribe({{ signal: controller.signal }})) {{
            // one bad event must not kill the stream: skip it loudly.
            try {{
              if (!event || !INTERESTING_EVENTS.has(event.type)) continue;
              const data = event.data ?? {{}};
              switch (event.type) {{
              case "session.step.started": {{
                // role row first: the decoder only buffers parts for a
                // message it has seen as assistant.
                const mid = data.assistantMessageID ?? null;
                const model = data.model;
                const modelID = model && model.id ? ((model.providerID ? model.providerID + "/" : "") + model.id) : null;
                if (mid && modelID) stepModels.set(mid, modelID);
                emit(base, "event", {{ event: {{
                  type: "message.updated",
                  properties: {{ info: {{ id: mid, role: "assistant", modelID, time: {{}} }} }}
                }}}});
                break;
              }}
              case "session.text.delta": {{
                const mid = data.assistantMessageID ?? null;
                const key = (mid ?? "") + ":" + (data.ordinal ?? 0);
                partTexts.set(key, (partTexts.get(key) ?? "") + (data.delta ?? ""));
                emit(base, "event", {{ event: {{
                  type: "message.part.updated",
                  properties: {{ part: {{ type: "text", messageID: mid, id: key, text: partTexts.get(key) }} }}
                }}}});
                break;
              }}
              case "session.text.ended": {{
                const mid = data.assistantMessageID ?? null;
                const key = (mid ?? "") + ":" + (data.ordinal ?? 0);
                if (typeof data.text === "string") partTexts.set(key, data.text);
                emit(base, "event", {{ event: {{
                  type: "message.part.updated",
                  properties: {{ part: {{ type: "text", messageID: mid, id: key, text: partTexts.get(key) ?? "" }} }}
                }}}});
                emit(base, "event", {{ event: {{
                  type: "message.updated",
                  properties: {{ info: {{ id: mid, role: "assistant", modelID: (mid && stepModels.get(mid)) || null, time: {{ completed: event.created ?? Date.now() }} }} }}
                }}}});
                break;
              }}
              case "session.step.ended": {{
                const mid = data.assistantMessageID ?? null;
                const tokens = data.tokens ?? {{}};
                const cache = tokens.cache ?? {{}};
                emit(base, "event", {{ event: {{
                  type: "message.updated",
                  properties: {{ info: {{ id: mid, role: "assistant", modelID: (mid && stepModels.get(mid)) || null, time: {{ completed: event.created ?? Date.now() }}, tokens: {{ input: tokens.input ?? 0, output: tokens.output ?? 0, reasoning: tokens.reasoning ?? 0, cache: {{ read: cache.read ?? 0 }} }} }} }}
                }}}});
                break;
              }}
              default:
                emit(base, "event", {{ event }});
            }}
            }} catch (eventError) {{
              console.error("[team-machine] event skipped:", eventError?.message ?? eventError);
            }}
          }}
        }} catch (_) {{
        }}
      }})();
      void stream;
      return () => controller.abort();
    }} catch (error) {{
      console.error("[team-machine] event stream unavailable:", error?.message ?? error);
    }}
  }}
}};
"#
    );
    let module_path = plugin_dir.join("index.mjs");
    std::fs::write(&module_path, plugin)
        .with_context(|| format!("failed to write {}", module_path.display()))?;
    Ok((plugin_dir, capture_path))
}

/// Merge the capture plugin into the config the child would otherwise get:
/// the launch plan's `OPENCODE_CONFIG_CONTENT` when the runner sets one (the
/// opencode model lives there), else the ambient value, else an empty object.
/// The merged value replaces the launch value at spawn, so both the model and
/// the plugin reach the child. Reading ambient only silently drops the model
/// from the merged value, and letting the raw launch value clobber the merged
/// one silently unloads the capture plugin — either way no turn rows flow and
/// every spawn gate false-negatives.
fn build_opencode_env(
    plugin_dir: &Path,
    base_config_content: Option<&str>,
) -> Result<Vec<(String, OsString)>> {
    let raw = base_config_content
        .map(str::to_string)
        .or_else(|| std::env::var("OPENCODE_CONFIG_CONTENT").ok());
    let mut config = raw
        .and_then(|raw| serde_json::from_str::<Json>(&raw).ok())
        .filter(Json::is_object)
        .unwrap_or_else(|| serde_json::json!({}));

    let object = config
        .as_object_mut()
        .expect("config initialized as object");
    object.insert(
        "$schema".to_string(),
        Json::String("https://opencode.ai/config.json".to_string()),
    );
    object.insert("autoupdate".to_string(), Json::Bool(false));
    object.insert("share".to_string(), Json::String("disabled".to_string()));
    let plugin = object
        .entry("plugins".to_string())
        .or_insert_with(|| Json::Array(Vec::new()));
    if !plugin.is_array() {
        *plugin = Json::Array(Vec::new());
    }
    let plugin_uri = Json::String(file_uri(plugin_dir));
    let plugins = plugin.as_array_mut().expect("plugin coerced to array");
    if !plugins.iter().any(|value| value == &plugin_uri) {
        plugins.push(plugin_uri);
    }

    let go_api_key = required_go_api_key(&config)?;
    let mut env = vec![
        (
            "OPENCODE_CONFIG_CONTENT".to_string(),
            OsString::from(serde_json::to_string(&config)?),
        ),
        (
            "OPENCODE_DISABLE_AUTOUPDATE".to_string(),
            OsString::from("1"),
        ),
        (
            "OPENCODE_DISABLE_LSP_DOWNLOAD".to_string(),
            OsString::from("1"),
        ),
    ];
    if let Some(key) = go_api_key {
        env.push(("OPENCODE_API_KEY".to_string(), OsString::from(key)));
    }
    Ok(env)
}

/// Why a launch with this `OPENCODE_CONFIG_CONTENT` cannot start on this
/// machine, so runner selection skips it and a group falls through instead of
/// handing out a session that fails at launch.
pub(crate) fn launch_blocker(config_content: &str) -> Option<String> {
    let config = serde_json::from_str::<Json>(config_content).ok()?;
    required_go_api_key(&config)
        .err()
        .map(|error| format!("{error:#}"))
}

/// The Go key a launch must inject, `None` when it needs none.
///
/// v2.0.11 ignores auth.json and honors `OPENCODE_API_KEY` instead. A Go
/// model without it does not error — opencode silently substitutes a free
/// contributor model — so a configured Go model requires the key and fails
/// closed without one. An ambient key (operator export, explicit runner env)
/// wins; the child inherits it. Anything else (bare TUI, free Zen model) is
/// untouched.
fn required_go_api_key(config: &Json) -> Result<Option<String>> {
    let needs_go_auth = config
        .get("model")
        .and_then(Json::as_str)
        .is_some_and(|model| model.starts_with("opencode-go/"));
    let ambient = std::env::var("OPENCODE_API_KEY").is_ok_and(|value| !value.trim().is_empty());
    if !needs_go_auth || ambient {
        return Ok(None);
    }
    read_opencode_api_key()
        .with_context(|| {
            "opencode-go model selected but Go auth is missing (without it opencode silently falls back to a free contributor model)"
        })
        .map(Some)
}

/// opencode types its provider errors, so a quota refusal needs no banner
/// matching: v2 closes the turn with `session.execution.failed` whose
/// `error.type` is `provider.quota` (e.g. "Go usage limit exceeded").
fn quota_refusal_message(value: &Json) -> Option<&str> {
    if value.pointer("/event/type").and_then(Json::as_str) != Some("session.execution.failed") {
        return None;
    }
    let error = value.pointer("/event/data/error")?;
    if error.get("type").and_then(Json::as_str) != Some("provider.quota") {
        return None;
    }
    error.get("message").and_then(Json::as_str)
}

/// The failure reason a turn-close event carries, so an errored turn names
/// its cause instead of reading as a bare failure. v2 reports
/// `session.execution.failed` with `data.error` (`{type, message}`); the v1
/// `session.error` shape is unversioned, so its payload is probed
/// defensively and an unknown shape stays reason-less.
fn turn_failure_reason(value: &Json) -> Option<String> {
    let event_type = value.pointer("/event/type").and_then(Json::as_str)?;
    if !matches!(event_type, "session.error" | "session.execution.failed") {
        return None;
    }
    for error in [
        value.pointer("/event/data/error"),
        value.pointer("/event/properties/error"),
        value.pointer("/event/error"),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(message) = error.as_str().filter(|text| !text.trim().is_empty()) {
            return Some(message.trim().to_string());
        }
        let message = error
            .get("message")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let kind = error
            .get("type")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty());
        match (message, kind) {
            (Some(message), Some(kind)) if !message.contains(kind) => {
                return Some(format!("{kind}: {message}"));
            }
            (Some(message), _) => return Some(message.to_string()),
            (None, Some(kind)) => return Some(kind.to_string()),
            (None, None) => {}
        }
    }
    None
}

/// The Go API key from the machine-local v1 auth store every fleet machine
/// seeded (`{"opencode"|"opencode-go": {"type": "api", "key": ...}}`). One key
/// serves both catalogs; the `opencode` entry is read first.
fn read_opencode_api_key() -> Result<String> {
    let path = PathBuf::from(crate::paths::expand_home(
        "~/.local/share/opencode/auth.json",
    ));
    let raw = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let parsed: Json =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    for provider in ["opencode", "opencode-go"] {
        let key = parsed
            .get(provider)
            .and_then(|entry| entry.get("key"))
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty());
        if let Some(key) = key {
            return Ok(key.to_string());
        }
    }
    bail!(
        "{} has no usable `opencode` or `opencode-go` api key",
        path.display()
    );
}

fn spawn_capture_tailer(
    session_id: String,
    capture_path: PathBuf,
    stop: Arc<AtomicBool>,
    sink: ActivitySink,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut offset = 0_u64;
        let mut adapter = OpenCodeNativeAdapter::new();
        let mut tracker = TurnTracker::new(&session_id);
        loop {
            drain_capture_file(
                &session_id,
                &capture_path,
                &mut offset,
                &mut adapter,
                &mut tracker,
                &sink,
            );
            if stop.load(Ordering::SeqCst) {
                drain_capture_file(
                    &session_id,
                    &capture_path,
                    &mut offset,
                    &mut adapter,
                    &mut tracker,
                    &sink,
                );
                // the session is ending — close any still-open turn.
                if let Some(turn_id) = tracker.close() {
                    sink.emit_turn_end(&turn_id, TurnStatus::Unknown, OPENCODE_SOURCE);
                }
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    })
}

fn drain_capture_file(
    session_id: &str,
    capture_path: &Path,
    offset: &mut u64,
    adapter: &mut OpenCodeNativeAdapter,
    tracker: &mut TurnTracker,
    sink: &ActivitySink,
) {
    let bytes = match std::fs::read(capture_path) {
        Ok(bytes) => bytes,
        Err(_) => return,
    };
    let len = bytes.len() as u64;
    let start = if *offset > len { 0 } else { *offset } as usize;
    *offset = len;
    let slice = &bytes[start..];
    for line in String::from_utf8_lossy(slice).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Json>(trimmed) else {
            continue;
        };
        if let Some(message) = quota_refusal_message(&value)
            && let Err(error) =
                crate::session::record_quota_refusal_for_session(session_id, message, true)
        {
            crate::note!("opencode quota refusal not recorded: {error:#}");
        }
        if value.pointer("/event/type").and_then(Json::as_str)
            == Some("session.execution.succeeded")
            && let Err(error) = crate::session::clear_runner_quota_refusal_for_session(session_id)
        {
            crate::note!("opencode runner hold not cleared: {error:#}");
        }
        for emit in opencode_process_row(tracker, adapter, &value) {
            emit.send_to(sink);
        }
    }
}

fn file_uri(path: &Path) -> String {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = path.to_string_lossy();
    let mut out = String::from("file://");
    for byte in raw.bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'-' | b'_' | b'~');
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_transport_decodes_turns_and_preserves_database_ownership() {
        // A full v2 turn through the translated rows: prompt hook opens the
        // turn, step/text rows stream the assistant reply, the tool call rides
        // it, step tokens become usage, and the execution boundary closes it.
        // Row shapes are captured from a live v2.0.11 `run` (two steps, one
        // shell call), not hand-written.
        {
            let rows = [
                serde_json::json!({
                    "kind": "chat.message",
                    "input": {"sessionID": "ses_f3ca63273ffe0zkpFyUdDlyECZ", "messageID": "msg_0c359cde70010rD726Tr3kxqpN"},
                    "message": {"id": "msg_0c359cde70010rD726Tr3kxqpN", "sessionID": "ses_f3ca63273ffe0zkpFyUdDlyECZ"},
                    "parts": [{"type": "text", "text": "\"run the shell command `echo REAL-TEMPLATE-MARKER` using bash and then reply REALTPL-OK\""}]
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "message.updated", "properties": {"info": {"id": "msg_0c359ce4b001krg6cm0tPyPcMb", "role": "assistant", "modelID": "opencode/muse-spark-1.3-contributor-free", "time": {}}}}
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "message.part.updated", "properties": {"part": {"type": "text", "messageID": "msg_0c359ce4b001krg6cm0tPyPcMb", "id": "msg_0c359ce4b001krg6cm0tPyPcMb:0", "text": "Will run that echo command now."}}}
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "message.updated", "properties": {"info": {"id": "msg_0c359ce4b001krg6cm0tPyPcMb", "role": "assistant", "modelID": "opencode/muse-spark-1.3-contributor-free", "time": {"completed": 1789983200000i64}}}}
                }),
                serde_json::json!({
                    "kind": "tool.execute.before",
                    "input": {"tool": "shell", "sessionID": "ses_f3ca63273ffe0zkpFyUdDlyECZ", "callID": "call_01a0c359d3b576db95f096d9fc962956"},
                    "args": {"command": "echo REAL-TEMPLATE-MARKER"}
                }),
                serde_json::json!({
                    "kind": "tool.execute.after",
                    "input": {"tool": "shell", "sessionID": "ses_f3ca63273ffe0zkpFyUdDlyECZ", "callID": "call_01a0c359d3b576db95f096d9fc962956"},
                    "args": {"command": "echo REAL-TEMPLATE-MARKER"},
                    "output": {"status": "completed", "success": true, "exitCode": 0, "error": null}
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "message.updated", "properties": {"info": {"id": "msg_0c359ce4b001krg6cm0tPyPcMb", "role": "assistant", "modelID": "opencode/muse-spark-1.3-contributor-free", "time": {"completed": 1789983200001i64}, "tokens": {"input": 11550, "output": 72, "reasoning": 76, "cache": {"read": 0}}}}}
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "message.updated", "properties": {"info": {"id": "msg_0c359d525001W0F1kjZz9JHRY0", "role": "assistant", "modelID": "opencode/muse-spark-1.3-contributor-free", "time": {}}}}
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "message.part.updated", "properties": {"part": {"type": "text", "messageID": "msg_0c359d525001W0F1kjZz9JHRY0", "id": "msg_0c359d525001W0F1kjZz9JHRY0:0", "text": "REALTPL-OK"}}}
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "message.updated", "properties": {"info": {"id": "msg_0c359d525001W0F1kjZz9JHRY0", "role": "assistant", "modelID": "opencode/muse-spark-1.3-contributor-free", "time": {"completed": 1789983200002i64}}}}
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "message.updated", "properties": {"info": {"id": "msg_0c359d525001W0F1kjZz9JHRY0", "role": "assistant", "modelID": "opencode/muse-spark-1.3-contributor-free", "time": {"completed": 1789983200003i64}, "tokens": {"input": 229, "output": 15, "reasoning": 21, "cache": {"read": 11505}}}}}
                }),
                serde_json::json!({
                    "kind": "event",
                    "event": {"type": "session.execution.succeeded", "data": {"sessionID": "ses_f3ca63273ffe0zkpFyUdDlyECZ"}}
                }),
            ];
            let mut tracker = TurnTracker::new("ses");
            let mut adapter = OpenCodeNativeAdapter::new();
            let mut emitted = Vec::new();
            for row in &rows {
                emitted.extend(opencode_process_row(&mut tracker, &mut adapter, row));
            }
            use crate::activity::{Activity, ModelUsage, ToolResult, ToolStatus};
            assert_eq!(
            emitted,
            vec![
                OpenCodeEmit::TurnStart {
                    turn_id: "turn-ses-1".into(),
                    native_turn_id: Some("msg_0c359cde70010rD726Tr3kxqpN".into()),
                    trigger: TurnTrigger::UserPrompt,
                },
                OpenCodeEmit::Activity {
                    activity: Activity::UserMessage {
                        text: "\"run the shell command `echo REAL-TEMPLATE-MARKER` using bash and then reply REALTPL-OK\"".into(),
                        session_id: Some("ses_f3ca63273ffe0zkpFyUdDlyECZ".into()),
                        message_id: Some("msg_0c359cde70010rD726Tr3kxqpN".into()),
                    },
                    turn_id: Some("turn-ses-1".into()),
                },
                OpenCodeEmit::Activity {
                    activity: Activity::AssistantMessage {
                        text: "Will run that echo command now.".into(),
                        model: Some("opencode/muse-spark-1.3-contributor-free".into()),
                        effort: None,
                    },
                    turn_id: Some("turn-ses-1".into()),
                },
                OpenCodeEmit::Activity {
                    activity: Activity::ToolCall {
                        call_id: Some("call_01a0c359d3b576db95f096d9fc962956".into()),
                        tool: "shell".into(),
                        args_preview: "echo REAL-TEMPLATE-MARKER".into(),
                        status: ToolStatus::Running,
                        result: None,
                    },
                    turn_id: Some("turn-ses-1".into()),
                },
                OpenCodeEmit::Activity {
                    activity: Activity::ToolCall {
                        call_id: Some("call_01a0c359d3b576db95f096d9fc962956".into()),
                        tool: "shell".into(),
                        args_preview: "echo REAL-TEMPLATE-MARKER".into(),
                        status: ToolStatus::Done,
                        result: Some(ToolResult::Ok { exit_code: Some(0) }),
                    },
                    turn_id: Some("turn-ses-1".into()),
                },
                OpenCodeEmit::Activity {
                    activity: Activity::ModelUsage {
                        usage: ModelUsage {
                            input_tokens: 11550,
                            cached_input_tokens: 0,
                            output_tokens: 72,
                            reasoning_output_tokens: 76,
                        },
                        provider_message_id: Some("msg_0c359ce4b001krg6cm0tPyPcMb".into()),
                    },
                    turn_id: Some("turn-ses-1".into()),
                },
                OpenCodeEmit::Activity {
                    activity: Activity::AssistantMessage {
                        text: "REALTPL-OK".into(),
                        model: Some("opencode/muse-spark-1.3-contributor-free".into()),
                        effort: None,
                    },
                    turn_id: Some("turn-ses-1".into()),
                },
                OpenCodeEmit::Activity {
                    activity: Activity::ModelUsage {
                        usage: ModelUsage {
                            input_tokens: 11734,
                            cached_input_tokens: 11505,
                            output_tokens: 15,
                            reasoning_output_tokens: 21,
                        },
                        provider_message_id: Some("msg_0c359d525001W0F1kjZz9JHRY0".into()),
                    },
                    turn_id: Some("turn-ses-1".into()),
                },
                OpenCodeEmit::TurnEnd {
                    turn_id: "turn-ses-1".into(),
                    status: TurnStatus::Completed,
                    error: None,
                },
            ]
        );
        }

        {
            let home = tempfile::tempdir().unwrap();
            let mut env = crate::test_env::EnvGuard::new();
            env.set_var("HOME", home.path());
            env.set_var("TM_HOME", home.path());
            let start = || {
                let events =
                    crate::events::EventLog::create(home.path().join("events.jsonl")).unwrap();
                OpenCodeTransport::start("n001", "repo", Some("{}"), ActivitySink::new(events))
                    .unwrap()
            };

            let (transport, vars) = start();
            let database = PathBuf::from(env_value(&vars, "OPENCODE_DB").unwrap());
            std::fs::write(&database, b"conversation").unwrap();
            transport.shutdown();

            let (resumed, vars) = start();
            assert_eq!(
                PathBuf::from(env_value(&vars, "OPENCODE_DB").unwrap()),
                database
            );
            assert_eq!(std::fs::read(database).unwrap(), b"conversation");
            resumed.shutdown();
        }

        // a Go model with no usable key fails closed instead of launching into
        // a silent contributor-model fallback.
        {
            let mut _guard = crate::test_env::EnvGuard::new();
            let home = tempfile::tempdir().expect("home");
            _guard.set_var("HOME", home.path());
            _guard.remove_var("OPENCODE_API_KEY");
            _guard.remove_var("OPENCODE_CONFIG_CONTENT");

            let err = build_opencode_env(
                Path::new("/tmp/tm-test-opencode-plugin"),
                Some(r#"{"model":"opencode-go/deepseek-v4.1-flash"}"#),
            )
            .expect_err("missing auth must fail");
            assert!(
                err.to_string().contains("silently falls back"),
                "error must name the fallback it prevents: {err}"
            );

            // an auth file with no usable key fails the same way.
            write_auth_json(home.path(), r#"{"opencode": {"type": "api"}}"#);
            let err = build_opencode_env(
                Path::new("/tmp/tm-test-opencode-plugin"),
                Some(r#"{"model":"opencode-go/deepseek-v4.1-flash"}"#),
            )
            .expect_err("keyless auth must fail");
            assert!(format!("{err:#}").contains("no usable"), "{err:#}");
        }
    }

    fn write_auth_json(home: &std::path::Path, body: &str) {
        let dir = home.join(".local/share/opencode");
        std::fs::create_dir_all(&dir).expect("auth dir");
        std::fs::write(dir.join("auth.json"), body).expect("auth file");
    }

    fn env_value(env: &[(String, OsString)], key: &str) -> Option<String> {
        env.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.to_string_lossy().to_string())
    }
}
