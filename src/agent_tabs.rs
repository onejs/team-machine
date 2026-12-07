//! Ledger shim and non-prompting access to browser tabs.

use std::path::PathBuf;

use anyhow::Result;

pub(crate) const OPEN_SHIM: &str = include_str!("agent_tabs_open.sh");

pub fn ledger_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("opened-urls.tsv"))
}

/// the shim with the ledger path baked in, for `git_guard::session_env`.
pub(crate) fn open_shim() -> Result<String> {
    let ledger = ledger_path()?;
    Ok(OPEN_SHIM.replace(
        "@LEDGER@",
        &format!("'{}'", ledger.to_string_lossy().replace('\'', "'\\''")),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Tab {
    window: i64,
    index: i64,
    url: String,
    front: bool,
}

fn parse_tab_listing(text: &str) -> Vec<Tab> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let window = fields.next()?.trim().parse().ok()?;
            let index = fields.next()?.trim().parse().ok()?;
            let url = fields.next()?.to_string();
            let front = fields.next()?.trim() == "true";
            Some(Tab {
                window,
                index,
                url,
                front,
            })
        })
        .collect()
}

struct Browser {
    app: &'static str,
    bundle_id: &'static str,
    /// AppleScript expression for a window's selected tab index.
    selected_index: &'static str,
}

const BROWSERS: &[Browser] = &[
    Browser {
        app: "Safari",
        bundle_id: "com.apple.Safari",
        selected_index: "index of current tab of w",
    },
    Browser {
        app: "Google Chrome",
        bundle_id: "com.google.Chrome",
        selected_index: "active tab index of w",
    },
];

fn list_script(browser: &Browser) -> String {
    format!(
        r#"tell application "{app}"
  set out to ""
  set frontId to -1
  try
    set frontId to id of front window
  end try
  repeat with w in windows
    try
      set wid to id of w
      set sel to {selected}
      set i to 0
      repeat with t in tabs of w
        set i to i + 1
        set u to URL of t
        if u is missing value then set u to ""
        set out to out & wid & tab & i & tab & u & tab & ((wid = frontId) and (i = sel)) & linefeed
      end repeat
    end try
  end repeat
  return out
end tell"#,
        app = browser.app,
        selected = browser.selected_index,
    )
}

fn close_script(browser: &Browser) -> String {
    format!(
        r#"on run argv
  set closed to 0
  tell application "{app}"
    repeat with k from 1 to (count argv) by 3
      try
        set w to window id ((item k of argv) as integer)
        set t to tab ((item (k + 1) of argv) as integer) of w
        if (URL of t) is (item (k + 2) of argv) then
          close t
          set closed to closed + 1
        end if
      end try
    end repeat
  end tell
  return closed
end run"#,
        app = browser.app,
    )
}

fn osascript(script: &str, args: &[String]) -> Result<String> {
    let mut command = std::process::Command::new("/usr/bin/osascript");
    command
        .arg("-e")
        .arg(script)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = crate::session_resources::run_command_with_timeout(
        command,
        std::time::Duration::from_secs(2),
    )?;
    if !output.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Automation {
    Allowed,
    NotRunning,
    Denied(i32),
    Unknown,
}

#[cfg(target_os = "macos")]
mod apple_events {
    #[repr(C)]
    pub struct AEDesc {
        descriptor_type: u32,
        data_handle: *mut std::ffi::c_void,
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        pub fn AECreateDesc(
            type_code: u32,
            data: *const std::ffi::c_void,
            size: isize,
            result: *mut AEDesc,
        ) -> i16;
        pub fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
        pub fn AEDeterminePermissionToAutomateTarget(
            target: *const AEDesc,
            event_class: u32,
            event_id: u32,
            ask_user_if_needed: u8,
        ) -> i32;
    }

    pub fn empty() -> AEDesc {
        AEDesc {
            descriptor_type: 0,
            data_handle: std::ptr::null_mut(),
        }
    }
}

/// whether this process may already send Apple events to `bundle_id`,
/// asked without ever showing the consent dialog.
#[cfg(target_os = "macos")]
fn automation_native(bundle_id: &str, ask_user_if_needed: bool) -> Automation {
    const TYPE_APPLICATION_BUNDLE_ID: u32 = u32::from_be_bytes(*b"bund");
    const TYPE_WILDCARD: u32 = u32::from_be_bytes(*b"****");
    const PROC_NOT_FOUND: i32 = -600;
    let mut desc = apple_events::empty();
    let created = unsafe {
        apple_events::AECreateDesc(
            TYPE_APPLICATION_BUNDLE_ID,
            bundle_id.as_ptr().cast(),
            bundle_id.len() as isize,
            &mut desc,
        )
    };
    if created != 0 {
        return Automation::Denied(created as i32);
    }
    let status = unsafe {
        apple_events::AEDeterminePermissionToAutomateTarget(
            &desc,
            TYPE_WILDCARD,
            TYPE_WILDCARD,
            u8::from(ask_user_if_needed),
        )
    };
    unsafe {
        apple_events::AEDisposeDesc(&mut desc);
    }
    match status {
        0 => Automation::Allowed,
        PROC_NOT_FOUND => Automation::NotRunning,
        other => Automation::Denied(other),
    }
}

#[cfg(not(target_os = "macos"))]
fn automation_native(_bundle_id: &str, _ask_user_if_needed: bool) -> Automation {
    Automation::NotRunning
}

pub(crate) fn run_automation_probe(
    bundle_id: &str,
    ask: bool,
    action: Option<&str>,
) -> Result<i32> {
    let Some(action) = action else {
        let status = automation_native(bundle_id, ask);
        println!("{}", serde_json::to_string(&status)?);
        return Ok(0);
    };
    let browser = BROWSERS
        .iter()
        .find(|browser| browser.bundle_id == bundle_id)
        .ok_or_else(|| anyhow::anyhow!("unknown browser {bundle_id}"))?;
    let status = automation_native(bundle_id, false);
    match action {
        "list" => {
            let tabs = if status == Automation::Allowed {
                Some(parse_tab_listing(&osascript(&list_script(browser), &[])?))
            } else {
                None
            };
            println!("{}", serde_json::json!({ "status": status, "tabs": tabs }));
        }
        "close" => {
            anyhow::ensure!(
                status == Automation::Allowed,
                "browser automation unavailable: {status:?}"
            );
            let tabs: Vec<Tab> = serde_json::from_reader(std::io::stdin().lock())?;
            let args: Vec<String> = tabs
                .into_iter()
                .flat_map(|tab| [tab.window.to_string(), tab.index.to_string(), tab.url])
                .collect();
            print!("{}", osascript(&close_script(browser), &args)?);
        }
        _ => anyhow::bail!("unknown tab action {action}"),
    }
    Ok(0)
}

#[cfg(target_os = "macos")]
fn automation(bundle_id: &str, ask: bool) -> Automation {
    let Ok(exe) = std::env::current_exe() else {
        return Automation::Unknown;
    };
    automation_with_binary(&exe, bundle_id, ask)
}

#[cfg(target_os = "macos")]
fn automation_with_binary(exe: &std::path::Path, bundle_id: &str, ask: bool) -> Automation {
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "_automation-probe",
        bundle_id,
        if ask { "true" } else { "false" },
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    // explicit human permission requests keep time to answer their consent prompt.
    let budget = std::time::Duration::from_secs(if ask { 120 } else { 2 });
    crate::session_resources::run_command_with_timeout(cmd, budget)
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| serde_json::from_slice(&output.stdout).ok())
        .unwrap_or(Automation::Unknown)
}

/// Query the same browser targets the tab tracker uses. Only the explicit
/// permission-grant command may set `ask_user_if_needed`.
#[cfg(target_os = "macos")]
pub(crate) fn browser_automation_permissions(ask_user_if_needed: bool) -> Vec<(String, String)> {
    BROWSERS
        .iter()
        .map(|browser| {
            let status = match automation(browser.bundle_id, ask_user_if_needed) {
                Automation::Allowed => "allowed".to_string(),
                Automation::NotRunning => "browser_not_running".to_string(),
                Automation::Denied(code) => format!("denied ({code})"),
                Automation::Unknown => "unknown".to_string(),
            };
            (browser.app.to_string(), status)
        })
        .collect()
}
