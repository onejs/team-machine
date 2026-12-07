#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn isolated(executable: impl AsRef<std::ffi::OsStr>, home: &Path) -> Command {
    let mut command = Command::new(executable);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", home)
        .env("TM_HOME", home.join("state"))
        .env("ZDOTDIR", home)
        .env_remove("BASH_ENV")
        .env_remove("SSH_CONNECTION")
        .current_dir(home);
    command
}

fn identity(pid: u32) -> Option<(u64, u64)> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info);
    // safety: the kernel writes one BSD process record into this buffer.
    let bytes = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size as i32,
        )
    };
    (bytes as usize == size && info.pbi_status != libc::SZOMB as u32)
        .then_some((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

struct Fixture {
    directory: tempfile::TempDir,
    binary: PathBuf,
    owned: Vec<(u32, (u64, u64))>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("tm");
        std::fs::copy(env!("CARGO_BIN_EXE_tm"), &binary).unwrap();
        let output = isolated(&binary, directory.path())
            .args([
                "setup", "shell", "--yes", "--shell", "zsh", "--wrap", "codex",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "isolated setup: {output:?}");
        Self {
            directory,
            binary,
            owned: Vec::new(),
        }
    }

    fn transport(&self, source: &str) -> Command {
        // the parent represents sshd's command owner. the generated zsh
        // startup hook runs unchanged before the caller's command executes.
        let mut command = isolated("/usr/bin/python3", self.directory.path());
        command
            .args(["-c", "import subprocess,sys; child=subprocess.Popen(['/bin/zsh','-c','exec /usr/bin/python3 -c \"$TM_SSH_FIXTURE\" first \"two words\"'],start_new_session=True); sys.exit(child.wait())"])
            .env("SSH_CONNECTION", "127.0.0.1 12345 127.0.0.1 22")
            .env("TM_SSH_FIXTURE", source);
        command
    }

    fn remember(&mut self, pid: u32) {
        self.owned
            .push((pid, identity(pid).expect("fixture process is live")));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for &(pid, start) in &self.owned {
            if identity(pid) == Some(start) {
                // safety: only fixture pids with their original start identity.
                unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            }
        }
    }
}

struct Transport(Child);
impl Drop for Transport {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn generated_ssh_startup_reaps_canceled_work_and_preserves_normal_commands() {
    let mut fixture = Fixture::new();
    let source = r#"import json,os,signal,subprocess,sys
signal.signal(signal.SIGHUP,signal.SIG_IGN)
child=subprocess.Popen([sys.executable,'-c',"import signal,time; signal.signal(signal.SIGHUP,signal.SIG_IGN); signal.signal(signal.SIGTERM,signal.SIG_IGN); print('ready',flush=True); time.sleep(300)"],stdout=subprocess.PIPE,text=True)
assert child.stdout.readline().strip()=='ready'
print(json.dumps({'root':os.getpid(),'child':child.pid}),flush=True)
child.wait()
"#;
    let mut transport = Transport(
        fixture
            .transport(source)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut receipt = String::new();
    BufReader::new(transport.0.stdout.take().unwrap())
        .read_line(&mut receipt)
        .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&receipt).unwrap();
    let root = receipt["root"].as_u64().unwrap() as u32;
    let child = receipt["child"].as_u64().unwrap() as u32;
    fixture.remember(root);
    fixture.remember(child);
    transport.0.kill().unwrap();
    transport.0.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while identity(root).is_some() || identity(child).is_some() {
        assert!(
            Instant::now() < deadline,
            "canceled processes survived: root {root} {:?}, child {child} {:?}",
            identity(root),
            identity(child)
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    for code in [0, 7] {
        let source = format!(
            "import json,sys; print(json.dumps({{'input':sys.stdin.read(),'args':sys.argv[1:]}})); sys.exit({code})"
        );
        let mut command = fixture
            .transport(&source)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        command
            .stdin
            .take()
            .unwrap()
            .write_all(b"input with spaces\n")
            .unwrap();
        let output = command.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["input"], "input with spaces\n");
        assert_eq!(value["args"], serde_json::json!(["first", "two words"]));
    }

    let source = "import subprocess,sys; child=subprocess.Popen([sys.executable,'-c','import time; time.sleep(300)'],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True); print(child.pid,flush=True)";
    let output = fixture.transport(source).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let background: u32 = String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    fixture.remember(background);
    assert!(
        identity(background).is_some(),
        "normal detached launch must remain live"
    );

    let refused = isolated(&fixture.binary, fixture.directory.path())
        .args([
            "_ssh-owner",
            &background.to_string(),
            &std::process::id().to_string(),
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        identity(background).is_some(),
        "refused ownership must not signal a foreign root"
    );
}
