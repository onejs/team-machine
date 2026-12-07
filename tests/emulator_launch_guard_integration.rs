//! An agent session boots an android emulator only on a serial it claimed
//! through scripts/sim-claim.sh: the `emulator` PATH shim (src/command_guard.sh)
//! and the pre-tool hook share one verdict. Fixtures only: a fake `emulator`
//! tripwire, a disposable claims file, HOME and TM_HOME; no android tooling.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use std::io::Write;

struct Fixture {
    _root: tempfile::TempDir,
    root: PathBuf,
    path: String,
    tripwire: PathBuf,
    claims: PathBuf,
    tm_home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().to_path_buf();
        // the shim skips PATH entries named git-guard when it looks for the real binary.
        let guard = base.join("git-guard");
        let sdk = base.join("sdk").join("emulator");
        let bin = base.join("bin");
        let tm_home = base.join("tm_home");
        for dir in [
            &guard,
            &sdk,
            &bin,
            &tm_home.join("sessions"),
            &base.join("home"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let tripwire = base.join("tripwire");
        let executable = |path: &Path, body: &str| {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        executable(
            &guard.join("emulator"),
            include_str!("../src/command_guard.sh"),
        );
        executable(
            &sdk.join("emulator"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
                tripwire.display()
            ),
        );
        fs::copy(env!("CARGO_BIN_EXE_tm"), bin.join("tm")).unwrap();
        let path = format!(
            "{}:{}:{}:/usr/bin:/bin",
            guard.display(),
            sdk.display(),
            bin.display()
        );
        Self {
            claims: base.join("sim-claims.tsv"),
            root: base,
            _root: root,
            path,
            tripwire,
            tm_home,
        }
    }

    fn record(&self, session: &str, body: &str) {
        fs::write(
            self.tm_home
                .join("sessions")
                .join(format!("{session}.json")),
            body,
        )
        .unwrap();
    }

    fn claim(&self, serial: &str, session: &str) {
        let mut rows = fs::read_to_string(&self.claims).unwrap_or_default();
        rows.push_str(&format!("{serial}\tAndroid\t{session}\t\t1760000000\n"));
        fs::write(&self.claims, rows).unwrap();
    }

    fn command(&self, program: &str, session: Option<&str>) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", self.root.join("home"))
            .env("TM_HOME", &self.tm_home)
            .env("SIM_CLAIM_FILE", &self.claims);
        if let Some(session) = session {
            command.env("TM_SESSION", session);
        }
        command
    }

    /// run `emulator <args>` through the PATH shim; returns the exit status
    /// and whether the launch reached the fake emulator.
    fn launch(&self, session: Option<&str>, args: &[&str]) -> (bool, Option<String>) {
        let _ = fs::remove_file(&self.tripwire);
        let output = self
            .command("/bin/sh", session)
            .arg("-c")
            .arg("emulator \"$@\"")
            .arg("emulator")
            .args(args)
            .output()
            .unwrap();
        let reached = fs::read_to_string(&self.tripwire).ok();
        if !output.status.success() {
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("emulator: refused"),
                "a refusal names the guardrail: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        (output.status.success(), reached)
    }

    /// the pre-tool verdict for one typed shell command.
    fn hook(&self, session: Option<&str>, typed: &str) -> String {
        let mut child = self
            .command(self.root.join("bin/tm").to_str().unwrap(), session)
            .args(["_policy-check", "--event", "PreToolUse", "--tool", "Bash"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(typed.as_bytes())
            .unwrap();
        let Output { stdout, .. } = child.wait_with_output().unwrap();
        let out: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        out["decision"].as_str().unwrap().to_string()
    }
}

#[test]
fn an_agent_launches_only_the_emulator_serial_it_claimed() {
    let fx = Fixture::new();
    fx.record("p1", r#"{"id":"p1","harness":"claude"}"#);
    fx.record("p2", r#"{"id":"p2","harness":"claude"}"#);
    fx.record(
        "s1",
        r#"{"id":"s1","harness":"shell","headless":true,"parent_id":"p1"}"#,
    );
    let launch = ["-avd", "pixel", "-port", "5560", "-no-window"];

    // unclaimed: refused before any process starts.
    assert_eq!(fx.launch(Some("p1"), &launch), (false, None));
    assert_eq!(
        fx.launch(Some("p1"), &["@pixel", "-port", "5560"]),
        (false, None)
    );

    // another live owner's serial stays theirs.
    fx.claim("emulator-5560", "p2");
    assert_eq!(fx.launch(Some("p1"), &launch), (false, None));
    let (ok, reached) = fx.launch(Some("p2"), &launch);
    assert!(ok);
    assert_eq!(
        reached.as_deref(),
        Some("-avd pixel -port 5560 -no-window\n")
    );

    // a launch must name the port of its claim: the default port picks a
    // serial nobody claimed, and a different port is a different serial.
    fx.claim("emulator-5562", "p1");
    assert_eq!(fx.launch(Some("p1"), &["-avd", "pixel"]), (false, None));
    assert_eq!(fx.launch(Some("p1"), &launch), (false, None));
    let (ok, reached) = fx.launch(Some("p1"), &["-avd", "pixel", "-ports", "5562,5563"]);
    assert!(ok);
    assert!(reached.is_some());

    // a headless `tm exec` shell launches on its parent's claim.
    assert!(fx.launch(Some("s1"), &["-avd", "pixel", "-port", "5562"]).0);

    // read-only tooling and a person's own shell pass unchanged.
    assert_eq!(
        fx.launch(Some("p1"), &["-list-avds"]),
        (true, Some("-list-avds\n".into()))
    );
    assert!(
        fx.launch(None, &["-avd", "pixel", "-port", "5570"])
            .1
            .is_some()
    );

    // the hook gives an absolute-path launch the same verdict.
    let sdk = fx.root.join("sdk/emulator/emulator");
    let typed = |port: u16| format!("{} -avd pixel -port {port} -no-window &", sdk.display());
    assert_eq!(fx.hook(Some("p1"), &typed(5570)), "block");
    assert_eq!(fx.hook(Some("p1"), &typed(5560)), "block");
    assert_eq!(fx.hook(Some("p1"), &typed(5562)), "allow");
    assert_eq!(
        fx.hook(Some("p1"), &format!("{} -list-avds", sdk.display())),
        "allow"
    );
    assert_eq!(fx.hook(None, &typed(5570)), "allow");
}
