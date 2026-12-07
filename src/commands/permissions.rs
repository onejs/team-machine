//! macOS privacy grants belong to the installed daemon's TCC identity.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::io::IsTerminal;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PermissionStatus {
    pub executable: String,
    pub responsible_executable: String,
    pub accessibility: bool,
    pub screen_recording: bool,
    pub automation: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GrantRequest {
    pub confirm: String,
}

pub(crate) const GRANT_CONFIRMATION: &str = "request_mac_permissions";

pub fn run(grant: bool) -> Result<i32> {
    if grant {
        if std::env::var_os("TM_SESSION").is_some() || !std::io::stdin().is_terminal() {
            bail!("run `tm setup permissions grant` yourself in an interactive login terminal");
        }
        println!("Requesting macOS grants for the installed Team Machine daemon.");
    }
    let client = super::federated::DaemonClient::load()?;
    let status: PermissionStatus = if grant {
        client.post_json(
            "/api/permissions/grant",
            &GrantRequest {
                confirm: GRANT_CONFIRMATION.to_string(),
            },
        )?
    } else {
        client.get_json("/api/permissions")?
    };
    println!("TCC identity: {}", status.responsible_executable);
    if status.executable != status.responsible_executable {
        println!("daemon executable: {}", status.executable);
    }
    println!("Accessibility: {}", granted(status.accessibility));
    println!("Screen Recording: {}", granted(status.screen_recording));
    for (browser, permission) in &status.automation {
        println!("Automation → {browser}: {permission}");
    }
    // macOS can only ask for Automation while the target app is running
    if grant
        && status
            .automation
            .iter()
            .any(|(_, permission)| permission == "browser_not_running")
    {
        println!(
            "Open each browser marked browser_not_running, then run `tm setup permissions grant` again."
        );
    }
    if grant {
        println!("Run `tm setup permissions status` after answering the system prompts.");
    }
    Ok(0)
}

fn granted(value: bool) -> &'static str {
    if value { "allowed" } else { "not allowed" }
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

pub(crate) fn agent_screen_recording() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let agent = crate::tcc::cli_executable()
            .ok()?
            .with_file_name("tm-agent");
        (responsible_executable().ok()? == agent)
            .then(|| unsafe { CGPreflightScreenCaptureAccess() })
    }
    #[cfg(not(target_os = "macos"))]
    None
}

pub(crate) fn sample_agent_screen_recording() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        static SAMPLE: Mutex<Option<(Instant, Option<bool>)>> = Mutex::new(None);
        let mut sample = SAMPLE.lock().ok()?;
        if let Some((at, grant)) = *sample
            && at.elapsed() < Duration::from_secs(20)
        {
            return grant;
        }
        let grant = (|| {
            let agent = crate::tcc::cli_executable()
                .ok()?
                .with_file_name("tm-agent");
            if responsible_executable().ok()? != agent {
                return None;
            }
            // CoreGraphics can retain a denied result for the daemon's lifetime.
            let mut command = Command::new(agent);
            command
                .args(["machine", "load", "--agent-screen-recording"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            crate::tcc::disclaim_on_exec(&mut command).ok()?;
            let (child, deadline) = crate::session_resources::spawn_with_kill_deadline(
                &mut command,
                Duration::from_secs(3),
            )
            .ok()?;
            let output = child.wait_with_output();
            let timed_out = deadline.disarm();
            let output = output.ok()?;
            if timed_out || !output.status.success() {
                return None;
            }
            serde_json::from_slice(&output.stdout).ok().flatten()
        })();
        *sample = Some((Instant::now(), grant));
        grant
    }
    #[cfg(not(target_os = "macos"))]
    None
}

pub(crate) fn status() -> PermissionStatus {
    platform_status(false)
}

pub(crate) fn request_grants() -> Result<PermissionStatus> {
    let executable = std::env::current_exe()?;
    if !executable.ends_with(".deploy/tm") {
        bail!("privacy grants require the installed .deploy/tm daemon, not a development build");
    }
    if responsible_executable()? != executable {
        bail!("installed daemon is not its own TCC responsible process; refusing to prompt");
    }
    Ok(platform_status(true))
}

#[cfg(target_os = "macos")]
fn responsible_executable() -> Result<std::path::PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let responsible = crate::tcc::responsible_pid(std::process::id()) as libc::pid_t;
    if responsible <= 0 {
        bail!("macOS did not report a TCC responsible process");
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length =
        unsafe { libc::proc_pidpath(responsible, path.as_mut_ptr().cast(), path.len() as u32) };
    if length <= 0 {
        bail!("cannot resolve TCC responsible process {responsible}");
    }
    let path = CStr::from_bytes_until_nul(&path)?;
    Ok(std::path::PathBuf::from(OsStr::from_bytes(path.to_bytes())))
}

#[cfg(not(target_os = "macos"))]
fn responsible_executable() -> Result<std::path::PathBuf> {
    Ok(std::env::current_exe()?)
}

#[cfg(target_os = "macos")]
fn platform_status(prompt: bool) -> PermissionStatus {
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::CFString;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(
            options: core_foundation::dictionary::CFDictionaryRef,
        ) -> bool;
        static kAXTrustedCheckOptionPrompt: core_foundation::string::CFStringRef;
    }
    let accessibility = if prompt {
        // the option asks macOS to show its own Accessibility consent panel.
        let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
        let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
        unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) }
    } else {
        unsafe { AXIsProcessTrusted() }
    };
    let screen_recording = if prompt {
        unsafe { CGRequestScreenCaptureAccess() }
    } else {
        sample_agent_screen_recording()
            .unwrap_or_else(|| unsafe { CGPreflightScreenCaptureAccess() })
    };
    PermissionStatus {
        executable: std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|error| format!("unknown ({error})")),
        responsible_executable: responsible_executable()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|error| format!("unknown ({error})")),
        accessibility,
        screen_recording,
        automation: crate::agent_tabs::browser_automation_permissions(prompt),
    }
}

#[cfg(not(target_os = "macos"))]
fn platform_status(_prompt: bool) -> PermissionStatus {
    PermissionStatus {
        executable: std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|error| format!("unknown ({error})")),
        responsible_executable: responsible_executable()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|error| format!("unknown ({error})")),
        accessibility: false,
        screen_recording: false,
        automation: Vec::new(),
    }
}
