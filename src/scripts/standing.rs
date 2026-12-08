use std::collections::HashMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write as _;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;
use tm_policy::hooks::{HookEvent, HookOperation, HookOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::commands::workflow::{ScriptRunOptions, bun_script_command};
use crate::hooks::{HookEnvelope, runner};
use crate::scheduled_commands::ScheduleEntry;

pub(crate) type Transitions = broadcast::Sender<Arc<HookEnvelope>>;

pub(crate) struct Runtime {
    pub(crate) address: SocketAddr,
    pub(crate) token: Option<Arc<str>>,
    pub(crate) transitions: Transitions,
}

#[derive(Default)]
pub(crate) struct Running(HashMap<String, (String, JoinHandle<()>)>);

impl Drop for Running {
    fn drop(&mut self) {
        for (_, task) in self.0.values() {
            task.abort();
        }
    }
}

impl Running {
    pub(crate) fn reconcile(&mut self, entries: &[ScheduleEntry], runtime: &Arc<Runtime>) {
        let mut desired = HashMap::new();
        for entry in entries {
            match Script::resolve(entry) {
                Ok(script) => {
                    if let Err(error) = crate::log_rotation::rotate_if_needed(
                        &script.directory.join("output.log"),
                        crate::log_rotation::MAX_LOG_BYTES,
                    ) {
                        tracing::warn!(id = %entry.key, "rotate standing script log: {error:#}");
                    }
                    desired.insert(entry.key.clone(), script);
                }
                Err(error) => tracing::warn!(id = %entry.key, "resolve standing script: {error:#}"),
            }
        }
        self.0.retain(|id, (revision, task)| {
            if !task.is_finished()
                && desired
                    .get(id)
                    .is_some_and(|script| script.revision == *revision)
            {
                desired.remove(id);
                true
            } else {
                task.abort();
                false
            }
        });
        for (id, script) in desired {
            let revision = script.revision.clone();
            let runtime = runtime.clone();
            self.0
                .insert(id, (revision, tokio::spawn(script.supervise(runtime))));
        }
    }
}

struct Script {
    id: String,
    path: PathBuf,
    options: HookOptions,
    cwd: PathBuf,
    directory: PathBuf,
    client: PathBuf,
    revision: String,
}

impl Script {
    fn resolve(entry: &ScheduleEntry) -> Result<Self> {
        let HookOperation::Module { module, options } = &entry.hook.operation else {
            anyhow::bail!("an always-running schedule needs a module");
        };
        let sha256 = crate::crypto::sha256_hex(
            &std::fs::read(module).with_context(|| format!("read {}", module.display()))?,
        );
        let event = HookEnvelope::new(HookEvent::Standing, 0, None, ())?;
        let cwd = runner::cwd(options, &event, &entry.base)?;
        let directory = crate::paths::state_dir()?
            .join("scripts/standing")
            .join(format!("hook-{}", entry.key));
        let revision = crate::crypto::sha256_hex(
            format!("{:?}\n{}\n{:?}\n{:?}", module, sha256, options, cwd,).as_bytes(),
        );
        Ok(Self {
            id: entry.hook.id.clone(),
            path: module.clone(),
            options: options.clone(),
            cwd,
            directory,
            client: super::package_dir()?.join("src/client.ts"),
            revision,
        })
    }

    async fn supervise(self, runtime: Arc<Runtime>) {
        let mut delay = Duration::from_secs(1);
        loop {
            let start = Instant::now();
            if let Err(error) = self.run(&runtime).await {
                tracing::warn!(script = %self.id, "standing script restarting: {error:#}");
            }
            if start.elapsed() > Duration::from_secs(60) {
                delay = Duration::from_secs(1);
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(60));
        }
    }

    async fn run(&self, runtime: &Runtime) -> Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.directory)?;
        let Some(_lock) =
            crate::session_id::FileLock::try_acquire(&self.directory.join("runner.lock"))?
        else {
            return Ok(());
        };
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.directory.join("output.log"))?;
        writeln!(log, "[team-machine] starting {}", self.path.display())?;
        let mut events = runtime.transitions.subscribe();
        let mut command = tokio::process::Command::from(bun_script_command(&ScriptRunOptions {
            cwd: &self.cwd,
            timeout: Duration::ZERO,
            env: &self.options.env,
            background: self.options.background,
            clean_schedule_env: true,
            scheduled_id: None,
            hook_id: Some(&self.id),
            hook_event: Some(HookEvent::Standing.as_str()),
            session_id: None,
        })?);
        // pass standing mode as an argument so child processes spawned by the script cannot inherit it.
        command.args(["--", "--standing"]).process_group(0);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .kill_on_drop(true)
            .spawn()
            .context("start Bun standing script")?;
        let mut group = ProcessGroup(child.id());
        let mut stdin = child.stdin.take().context("standing script stdin")?;
        let address = crate::serve::loopback_reachable_addr(runtime.address);
        let start = json!({
            "path": self.path,
            "ctx": super::script_context(Path::new(&self.cwd)),
            "baseUrl": format!("http://{address}"),
            "token": runtime.token.as_deref(),
            "stateDirectory": self.directory,
            "clientPath": self.client,
        });
        let send = async {
            stdin.write_all(format!("{start}\n").as_bytes()).await?;
            loop {
                let event = events
                    .recv()
                    .await
                    .context("standing script fell behind the event stream")?;
                let mut event = (*event).clone();
                event.hook.clone_from(&self.id);
                let mut payload = serde_json::to_value(event)?;
                crate::redaction::redact_json_value(&mut payload);
                tokio::time::timeout(
                    Duration::from_secs(10),
                    stdin.write_all(format!("{payload}\n").as_bytes()),
                )
                .await
                .context("standing script stopped reading events")??;
            }
        };
        tokio::select! {
            status = child.wait() => {
                group.0 = None;
                let status = status?;
                writeln!(log, "[team-machine] exited: {status}")?;
                anyhow::bail!("{status}")
            }
            result = send => result,
        }
    }
}

struct ProcessGroup(Option<u32>);

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // the unreaped child still owns its process group.
            unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
        }
    }
}
