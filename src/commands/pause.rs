//! `tm session pause` / `tm session pause --off`: hold everything automated for a session, or let it flow again.
//! Both go through the daemon route the app uses, so the session row updates at once.

use anyhow::{Context, Result};

use crate::pause::{PauseOp, PauseResult};
use crate::session;

#[derive(Debug, Clone)]
pub struct PauseRequest {
    /// Session id, slug, alias, or agent id.
    pub session: String,
    pub op: PauseOp,
    pub json: bool,
}

pub fn run(request: PauseRequest) -> Result<i32> {
    let Ok(id) = session::resolve_id(&request.session) else {
        return set_agent_without_session(&request);
    };
    let id = crate::succession::current(&id)?;
    let client = crate::commands::federated::DaemonClient::load_for_session(&id)?;
    let result: PauseResult = client.post_json(
        &crate::commands::federated::session_path(&id, "pause"),
        &serde_json::json!({ "op": request.op }),
    )?;
    if request.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else if result.paused {
        println!(
            "paused {}: nothing automated reaches it; {} message(s) held. resume with: tm session pause {} --off",
            result.session, result.backlog, request.session
        );
    } else if result.backlog > 0 {
        println!(
            "resumed {}: {} held message(s) wait in the app to send or clear",
            result.session, result.backlog
        );
    } else {
        println!(
            "resumed {}: {} held message(s) delivered",
            result.session, result.delivered
        );
    }
    Ok(0)
}

/// An agent paused while no session holds it keeps only its desired state, so
/// `tm profile start` refuses until that state itself flips.
fn set_agent_without_session(request: &PauseRequest) -> Result<i32> {
    use crate::agent_desired_state::{self as desired, DesiredRuntimeState};
    let qualified =
        crate::agents::resolve_control_target(&std::env::current_dir()?, &request.session)
            .with_context(|| format!("no session or agent named `{}`", request.session))?;
    let state = match request.op {
        PauseOp::Pause => DesiredRuntimeState::Paused,
        PauseOp::Resume => DesiredRuntimeState::Running,
        PauseOp::Take => anyhow::bail!("`{}` has no session holding mail", request.session),
    };
    desired::set(&qualified, &desired::this_machine_id()?, state)?;
    println!(
        "{qualified}: no live session; desired state is now {state:?}, start it with: tm profile start {qualified}"
    );
    Ok(0)
}
