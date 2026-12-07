mod attach;
pub mod menu;

pub use attach::AttachPhases;
pub(crate) use attach::log_attach_event;

pub fn attach_record(
    record: &crate::session::SessionRecord,
    started: std::time::Instant,
    phases: AttachPhases,
) -> anyhow::Result<()> {
    attach::attach(&record.id, &record.socket_path, started, phases)
}

pub fn attach_remote<F>(
    session_id: &str,
    bridge_url: &str,
    refresh_bridge_url: F,
    started: std::time::Instant,
    phases: AttachPhases,
) -> anyhow::Result<()>
where
    F: FnMut() -> anyhow::Result<String>,
{
    attach::attach_remote(session_id, bridge_url, refresh_bridge_url, started, phases)
}

pub use attach::OwnerDial;

pub fn probe_owner_terminal(
    websocket_url: &str,
    machine_id: &str,
    machine_token: &str,
    keypair: &crate::machine::Keypair,
    timeout: std::time::Duration,
) -> OwnerDial {
    attach::probe_owner_terminal(websocket_url, machine_id, machine_token, keypair, timeout)
}

pub fn attach_federated_coordinator(
    session_id: &str,
    websocket_url: &str,
    machine_id: &str,
    machine_token: &str,
    keypair: &crate::machine::Keypair,
    started: std::time::Instant,
    phases: AttachPhases,
) -> anyhow::Result<()> {
    attach::attach_federated_coordinator(
        session_id,
        websocket_url,
        machine_id,
        machine_token,
        keypair,
        started,
        phases,
    )
}

pub fn attach_daemon_terminal(
    session_id: &str,
    websocket_url: &str,
    actor_credentials: Option<&(String, String)>,
    started: std::time::Instant,
    phases: AttachPhases,
) -> anyhow::Result<()> {
    attach::attach_daemon_terminal(
        session_id,
        websocket_url,
        actor_credentials,
        started,
        phases,
    )
}
