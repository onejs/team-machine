use std::net::TcpStream;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::cli::GuiRequest;

pub fn run(request: GuiRequest) -> Result<i32> {
    if crate::web_assets::embedded() {
        ensure!(
            request.args.is_empty(),
            "web server arguments require a source build"
        );
        let info = crate::serve::ServeInfo::load()?;
        let addr = crate::serve::loopback_reachable_addr(info.addr.parse()?);
        ensure!(
            addr.ip().is_loopback(),
            "the embedded web app opens over loopback"
        );
        let token = info.token.context("local daemon has no bearer token")?;
        let login = format!("http://{addr}{}", crate::web_assets::LOGIN_PATH);
        let ticket = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()?
            .post(&login)
            .bearer_auth(token)
            .send()?
            .error_for_status()?
            .text()?;
        ensure!(
            ticket.len() == 64 && ticket.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "daemon returned an invalid browser ticket"
        );
        super::share::open_target(&format!("{login}?ticket={ticket}"))?;
        return Ok(0);
    }

    // local-only: a Team Machine worktree serves its own gui, anywhere else gets the
    // checkout the running binary sits in (resolved at runtime, since release
    // binaries are cut from throwaway worktrees).
    let worktree_gui = std::env::current_dir()
        .ok()
        .and_then(|cwd| crate::scope::git_toplevel(&cwd))
        .filter(|root| root.join("Cargo.toml").is_file() && root.join("src").is_dir())
        .map(|root| root.join("gui"));
    let Some(gui_dir) = worktree_gui
        .into_iter()
        .chain(crate::paths::repo_dir("gui"))
        .find(|dir| dir.join("package.json").is_file())
    else {
        bail!(
            "`tm app open` expected gui/package.json in the current Team Machine checkout or the one containing the running binary"
        );
    };

    // the web dev server uses 4280 + PORT_OFFSET
    let port = 4280
        + std::env::var("PORT_OFFSET")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(0);
    let url = format!("http://localhost:{port}");
    if TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(150))
        .is_ok()
    {
        println!("web app already running: {url}");
        return Ok(0);
    }
    println!("web app: {url}");

    let mut command = Command::new("bun");
    command
        .arg("run")
        .arg("dev")
        .args(request.args)
        .current_dir(&gui_dir);
    // the daemon requires its bearer token even on loopback, so hand the web app
    // the running daemon's address and token. no daemon yet leaves the app on its
    // localhost default until one is up.
    if let Ok(info) = crate::serve::ServeInfo::load() {
        let host_port = info
            .addr
            .replace("0.0.0.0:", "127.0.0.1:")
            .replace("[::]:", "127.0.0.1:");
        command.env("TM_URL", format!("http://{host_port}"));
        if let Some(token) = info.token {
            command.env("VITE_TM_TOKEN", token);
        }
    }

    let status = command
        .status()
        .with_context(|| format!("launch web dev server from {}", gui_dir.display()))?;
    match status.code() {
        Some(code) => Ok(code),
        None => bail!("web dev server exited without a status code"),
    }
}
