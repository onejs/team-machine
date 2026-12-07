//! In-process host for the vendored fx headless ACP core.
//!
//! The Zig core owns the agent loop and ACP session state. Rust owns provider
//! transport and credentials; no provider secret is stored in the core.

use std::path::Path;
use std::ptr::NonNull;

use anyhow::{Context, Result, anyhow, bail};

#[repr(C)]
struct FxCoreOptions {
    provider: u8,
    model: *const u8,
    model_len: usize,
    home: *const u8,
    home_len: usize,
    workspace_root: *const u8,
    workspace_root_len: usize,
    gateway_chat_url: *const u8,
    gateway_chat_url_len: usize,
    effort: *const u8,
    effort_len: usize,
    allow_native_tools: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FxProvider {
    Gateway = 0,
    Codex = 1,
    Grok = 2,
}

pub(crate) struct FxCoreConfig<'a> {
    pub(crate) provider: FxProvider,
    pub(crate) model: Option<&'a str>,
    pub(crate) effort: Option<&'a str>,
    pub(crate) home: &'a Path,
    pub(crate) workspace_root: &'a Path,
    pub(crate) gateway_chat_url: &'a str,
    pub(crate) allow_native_tools: bool,
}

enum FxCoreHandle {}

unsafe extern "C" {
    fn fx_core_create(options: *const FxCoreOptions, error_code: *mut i32) -> *mut FxCoreHandle;
    fn fx_core_write(handle: *mut FxCoreHandle, data: *const u8, len: usize) -> i32;
    fn fx_core_close_input(handle: *mut FxCoreHandle) -> i32;
    fn fx_core_output_available(handle: *mut FxCoreHandle) -> isize;
    fn fx_core_drain(handle: *mut FxCoreHandle, output: *mut u8, capacity: usize) -> isize;
    fn fx_core_fetch_available(handle: *mut FxCoreHandle, body_len: *mut usize) -> isize;
    fn fx_core_take_fetch(
        handle: *mut FxCoreHandle,
        metadata: *mut u8,
        metadata_len: usize,
        body: *mut u8,
        body_len: usize,
    ) -> isize;
    fn fx_core_fetch_active(handle: *mut FxCoreHandle, fetch_handle: i32) -> i32;
    fn fx_core_start_fetch_response(
        handle: *mut FxCoreHandle,
        fetch_handle: i32,
        status: u16,
        retry_after_seconds: i32,
    ) -> i32;
    fn fx_core_push_fetch_response(
        handle: *mut FxCoreHandle,
        fetch_handle: i32,
        data: *const u8,
        len: usize,
    ) -> i32;
    fn fx_core_finish_fetch(handle: *mut FxCoreHandle, fetch_handle: i32) -> i32;
    fn fx_core_fail_fetch(handle: *mut FxCoreHandle, fetch_handle: i32) -> i32;
    fn fx_core_abort_fetch(handle: *mut FxCoreHandle) -> i32;
    fn fx_core_exited(handle: *mut FxCoreHandle) -> i32;
    fn fx_core_exit_code(handle: *mut FxCoreHandle) -> i32;
    fn fx_core_destroy(handle: *mut FxCoreHandle);
}

pub(crate) struct FxCore {
    handle: NonNull<FxCoreHandle>,
    input_closed: bool,
}

// The handle has one Rust owner. The core synchronizes all state shared with
// its worker thread.
unsafe impl Send for FxCore {}

impl FxCore {
    pub(crate) fn new(config: FxCoreConfig<'_>) -> Result<Self> {
        let home = config
            .home
            .to_str()
            .with_context(|| format!("fx home is not UTF-8: {}", config.home.display()))?;
        let workspace_root = config.workspace_root.to_str().with_context(|| {
            format!(
                "fx workspace root is not UTF-8: {}",
                config.workspace_root.display()
            )
        })?;
        let model = config.model.unwrap_or("");
        let effort = config.effort.unwrap_or("");
        let options = FxCoreOptions {
            provider: config.provider as u8,
            model: model.as_ptr(),
            model_len: model.len(),
            home: home.as_ptr(),
            home_len: home.len(),
            workspace_root: workspace_root.as_ptr(),
            workspace_root_len: workspace_root.len(),
            gateway_chat_url: config.gateway_chat_url.as_ptr(),
            gateway_chat_url_len: config.gateway_chat_url.len(),
            effort: effort.as_ptr(),
            effort_len: effort.len(),
            allow_native_tools: u8::from(config.allow_native_tools),
        };
        let mut error_code = 0;
        // SAFETY: every option points to a live byte slice for the duration of
        // the call. The Zig constructor copies all option bytes it retains.
        let handle = unsafe { fx_core_create(&options, &mut error_code) };
        let handle = NonNull::new(handle)
            .ok_or_else(|| anyhow!("fx core creation failed with code {error_code}"))?;
        Ok(Self {
            handle,
            input_closed: false,
        })
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if self.input_closed {
            bail!("fx core input is closed");
        }
        // SAFETY: the core copies `bytes` before returning and the handle is
        // exclusively borrowed through `&mut self`.
        let result = unsafe { fx_core_write(self.handle.as_ptr(), bytes.as_ptr(), bytes.len()) };
        if result != 0 {
            bail!("fx core write failed with code {result}");
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn close_input(&mut self) -> Result<()> {
        if self.input_closed {
            return Ok(());
        }
        // SAFETY: the handle is live and exclusively borrowed.
        let result = unsafe { fx_core_close_input(self.handle.as_ptr()) };
        if result != 0 {
            bail!("fx core close failed with code {result}");
        }
        self.input_closed = true;
        Ok(())
    }

    pub(crate) fn drain_output(&mut self) -> Result<Vec<u8>> {
        // SAFETY: the handle is live and exclusively borrowed.
        let available = unsafe { fx_core_output_available(self.handle.as_ptr()) };
        if available < 0 {
            bail!("fx core output query failed with code {available}");
        }
        if available == 0 {
            return Ok(Vec::new());
        }
        let mut output = vec![0; available as usize];
        // SAFETY: `output` is writable for its full capacity and remains live
        // until the copy completes.
        let read =
            unsafe { fx_core_drain(self.handle.as_ptr(), output.as_mut_ptr(), output.len()) };
        if read < 0 {
            bail!("fx core drain failed with code {read}");
        }
        output.truncate(read as usize);
        Ok(output)
    }

    pub(crate) fn take_fetch_request(&mut self) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        let mut body_len = 0;
        // SAFETY: the handle is live and body_len is writable.
        let available = unsafe { fx_core_fetch_available(self.handle.as_ptr(), &mut body_len) };
        if available < 0 {
            bail!("fx core fetch query failed with code {available}");
        }
        if available == 0 {
            return Ok(None);
        }
        let mut metadata = vec![0; available as usize];
        let mut body = vec![0; body_len];
        // SAFETY: both buffers are writable for their full capacity.
        let read = unsafe {
            fx_core_take_fetch(
                self.handle.as_ptr(),
                metadata.as_mut_ptr(),
                metadata.len(),
                body.as_mut_ptr(),
                body.len(),
            )
        };
        if read < 0 {
            bail!("fx core fetch take failed with code {read}");
        }
        if read == 0 {
            return Ok(None);
        }
        Ok(Some((metadata, body)))
    }

    pub(crate) fn fetch_active(&mut self, fetch_handle: i32) -> Result<bool> {
        // SAFETY: the handle is live and exclusively borrowed.
        check_fetch_operation("active", unsafe {
            fx_core_fetch_active(self.handle.as_ptr(), fetch_handle)
        })
    }

    pub(crate) fn start_fetch_response(
        &mut self,
        fetch_handle: i32,
        status: u16,
        retry_after_seconds: Option<i32>,
    ) -> Result<bool> {
        // SAFETY: the handle is live and exclusively borrowed.
        let result = unsafe {
            fx_core_start_fetch_response(
                self.handle.as_ptr(),
                fetch_handle,
                status,
                retry_after_seconds.unwrap_or(-1),
            )
        };
        check_fetch_operation("start", result)
    }

    pub(crate) fn push_fetch_response(&mut self, fetch_handle: i32, bytes: &[u8]) -> Result<bool> {
        // SAFETY: the core copies `bytes` before returning.
        let result = unsafe {
            fx_core_push_fetch_response(
                self.handle.as_ptr(),
                fetch_handle,
                bytes.as_ptr(),
                bytes.len(),
            )
        };
        check_fetch_operation("push", result)
    }

    pub(crate) fn finish_fetch(&mut self, fetch_handle: i32) -> Result<bool> {
        // SAFETY: the handle is live and exclusively borrowed.
        let result = unsafe { fx_core_finish_fetch(self.handle.as_ptr(), fetch_handle) };
        check_fetch_operation("finish", result)
    }

    pub(crate) fn abort_fetch(&mut self) -> Result<()> {
        // SAFETY: the handle is live and exclusively borrowed. The core owns
        // the active fetch state and wakes its waiting provider stream.
        let result = unsafe { fx_core_abort_fetch(self.handle.as_ptr()) };
        if result != 0 {
            bail!("fx core fetch abort failed with code {result}");
        }
        Ok(())
    }

    pub(crate) fn fail_fetch(&mut self, fetch_handle: i32) -> Result<bool> {
        // SAFETY: the handle is live and exclusively borrowed.
        let result = unsafe { fx_core_fail_fetch(self.handle.as_ptr(), fetch_handle) };
        check_fetch_operation("fail", result)
    }

    pub(crate) fn exited(&mut self) -> Result<bool> {
        // SAFETY: the handle is live and exclusively borrowed.
        match unsafe { fx_core_exited(self.handle.as_ptr()) } {
            0 => Ok(false),
            1 => Ok(true),
            code => bail!("fx core exit query failed with code {code}"),
        }
    }

    pub(crate) fn exit_code(&mut self) -> Result<i32> {
        // SAFETY: the handle is live and exclusively borrowed.
        let code = unsafe { fx_core_exit_code(self.handle.as_ptr()) };
        if code < 0 {
            bail!("fx core exit-code query failed with code {code}");
        }
        Ok(code)
    }
}

fn check_fetch_operation(operation: &str, result: i32) -> Result<bool> {
    match result {
        1 => Ok(true),
        // The provider consumer may close as soon as it has parsed the
        // protocol's terminal event, before the HTTP body itself reaches EOF.
        // Treat that normal early-close race as ownership having ended.
        0 => Ok(false),
        2 => bail!("fx core fetch {operation} hit backpressure"),
        code => bail!("fx core fetch {operation} failed with code {code}"),
    }
}

impl Drop for FxCore {
    fn drop(&mut self) {
        if !self.input_closed {
            // SAFETY: this is the final exclusive access before destroy.
            let _ = unsafe { fx_core_close_input(self.handle.as_ptr()) };
        }
        // SAFETY: this handle was created by `fx_core_create` and is destroyed
        // exactly once here. Destroy joins the Zig runtime thread.
        unsafe { fx_core_destroy(self.handle.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};

    use super::{FxCore, FxCoreConfig};

    #[test]
    fn embedded_core_loads_global_and_repository_instructions_into_provider_request() {
        fn request(core: &mut FxCore, id: u64, method: &str, params: Value) -> Value {
            let mut bytes = serde_json::to_vec(&json!({
                "jsonrpc": "2.0", "id": id, "method": method, "params": params,
            }))
            .unwrap();
            bytes.push(b'\n');
            core.write(&bytes).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut output = Vec::new();
            loop {
                output.extend(core.drain_output().unwrap());
                for line in output.split(|b| *b == b'\n') {
                    if let Ok(value) = serde_json::from_slice::<Value>(line)
                        && value["id"] == id
                    {
                        assert!(value.get("error").is_none(), "{value}");
                        return value["result"].clone();
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "missing ACP response: {}",
                    String::from_utf8_lossy(&output)
                );
                thread::yield_now();
            }
        }

        for has_global in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().join("native-home");
            let workspace = root.path().join("workspace");
            std::fs::create_dir_all(home.join(".fx")).unwrap();
            std::fs::create_dir_all(&workspace).unwrap();
            if has_global {
                let start = "FX_GLOBAL_CONTRACT_MARKER\n";
                let end = "FX_GLOBAL_CONTRACT_END_MARKER\n";
                std::fs::write(
                    home.join(".fx/AGENTS.md"),
                    format!(
                        "{start}{}{end}",
                        "x".repeat(
                            crate::harness_contract::MAX_CONTRACT_BYTES - start.len() - end.len()
                        )
                    ),
                )
                .unwrap();
            }
            std::fs::write(workspace.join("AGENTS.md"), "FX_REPOSITORY_RULES_MARKER\n").unwrap();
            let mut core = FxCore::new(FxCoreConfig {
                provider: super::FxProvider::Gateway,
                model: Some("runner:luna-low"),
                effort: Some("low"),
                home: &home,
                workspace_root: &workspace,
                gateway_chat_url: "http://127.0.0.1:9/never-called",
                allow_native_tools: false,
            })
            .unwrap();
            request(&mut core, 1, "initialize", json!({"protocolVersion": 1}));
            let session = request(&mut core, 2, "session/new", json!({"mcpServers": []}));
            let mut prompt = serde_json::to_vec(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "session/prompt",
                "params": {"sessionId": session["sessionId"], "prompt": [{"type": "text", "text": "offline context capture"}]},
            })).unwrap();
            prompt.push(b'\n');
            core.write(&prompt).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let captured = loop {
                if let Some((_, body)) = core.take_fetch_request().unwrap() {
                    break body;
                }
                if Instant::now() >= deadline {
                    core.abort_fetch().unwrap();
                    panic!(
                        "missing provider request: {}",
                        String::from_utf8_lossy(&core.drain_output().unwrap())
                    );
                }
                thread::yield_now();
            };
            core.abort_fetch().unwrap();
            core.close_input().unwrap();
            let body = String::from_utf8(captured).unwrap();
            assert_eq!(
                body.contains("FX_GLOBAL_CONTRACT_MARKER"),
                has_global,
                "native global input differs from selected home: {has_global}"
            );
            assert!(
                body.contains("FX_REPOSITORY_RULES_MARKER"),
                "native repository input is missing"
            );
            assert_eq!(
                body.contains("FX_GLOBAL_CONTRACT_END_MARKER"),
                has_global,
                "native global input was truncated"
            );
            println!(
                "native Fx request: global_present={has_global}, repository_present=true, external_requests=0"
            );
        }
    }
}
