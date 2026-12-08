//! opt-in per-session "sites": an agent publishes a dev server (`tm share 3000`) so the app can browse it. unlike passive `local_servers` discovery, only an explicit share surfaces a port, reusing the same framework classifier for labels.
//! auto-expose: a listening port matching `sites.auto_expose_ports` is registered in memory under the synthetic session `"auto-local"`; it has no owning session, lives while the port listens, and is never written to the registry.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::local_servers::{Framework, LocalServerRecord};
use crate::paths;
use crate::session;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct SiteRecord {
    pub site_id: String,
    /// the session that exposed it. local owners require a live socket;
    /// owners absent from this machine retain the explicit-share window.
    pub session_id: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// defaults to the detected framework + port, e.g. "Vite · :3000".
    pub title: String,
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framework: Option<Framework>,
    pub exposed_at_ms: u64,
}

/// synthetic session id for sites the passive `local_servers` scanner auto-exposes.
pub const AUTO_SESSION_ID: &str = "auto-local";

fn site_id(session_id: &str, port: u16) -> String {
    format!("site-{session_id}-{port}")
}

/// auto-exposed sites have no session to make ids unique, so key them by machine too (like `local_servers`' `srv-<machine>-<port>`): the same port on two machines would mint one row id, the cloud rejects the second upsert as unowned, and that blocks the outbox cursor and every command acknowledgement.
pub(crate) fn auto_site_id(machine_id: Option<&str>, port: u16) -> String {
    format!("site-auto-{}-{port}", machine_id.unwrap_or("local"))
}

pub fn list_for_session(session_id: &str) -> Vec<SiteRecord> {
    let Ok(path) = paths::site_record_path(session_id) else {
        return Vec::new();
    };
    let Ok(bytes) = fs::read(&path) else {
        return Vec::new();
    };
    serde_json::from_slice::<Vec<SiteRecord>>(&bytes).unwrap_or_default()
}

pub fn read_all() -> Vec<SiteRecord> {
    let Ok(dir) = paths::sites_dir() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(bytes) = fs::read(&path)
            && let Ok(records) = serde_json::from_slice::<Vec<SiteRecord>>(&bytes)
        {
            out.extend(records);
        }
    }
    out.sort_by(|a, b| a.session_id.cmp(&b.session_id).then(a.port.cmp(&b.port)));
    out
}

/// a peer owner may have no local record; its routes keep the explicit-share window. runs off the async runtime because liveness probes and registry reads block.
pub fn read_live() -> Vec<SiteRecord> {
    let retention_ms = crate::share::completed_share_retention_ms();
    let all = read_all();
    let mut live = Vec::new();
    let mut retained_owners = BTreeSet::new();
    let now_ms = crate::events::now_ms();
    let _ = clear_session(AUTO_SESSION_ID);
    let mut verdict = std::collections::HashMap::new();
    for site in all {
        // auto-exposed sites come from the live scanner cache, never the durable registry.
        if site.session_id == AUTO_SESSION_ID {
            continue;
        }
        let alive = *verdict.entry(site.session_id.clone()).or_insert_with(|| {
            match session::load_record(&site.session_id) {
                Ok(record) => Some(session::is_record_live(&record)),
                // a site can serve here while its sharing session lives on a
                // peer. absence of a local record does not prove it ended.
                Err(_) => None,
            }
        });
        let keep = alive.unwrap_or_else(|| {
            retention_ms.is_none_or(|age| now_ms.saturating_sub(site.exposed_at_ms) <= age)
        });
        if keep {
            retained_owners.insert(site.session_id.clone());
            live.push(site);
        }
    }
    // remove known ended owners and unknown owners with no unexpired routes.
    for session_id in verdict.keys() {
        if !retained_owners.contains(session_id) {
            let _ = clear_session(session_id);
        }
    }
    live
}

/// probes the port once to label its framework; idempotent per (session, port).
/// loopback per RFC 6761: `localhost` reserves the whole `.localhost` tree, so vhost-style URLs like `example-app.localhost` are this machine too, not the viewer's.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.to_ascii_lowercase();
    if host == "localhost" || host == "::1" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<std::net::Ipv4Addr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub fn expose(
    session_id: &str,
    host: &str,
    port: u16,
    scheme: &str,
    title: Option<&str>,
) -> Result<SiteRecord> {
    let record = crate::commands::federated::resolve_session_record(session_id)
        .with_context(|| format!("load session record for {session_id}"))?;

    let framework = crate::local_servers::classify_port(port);
    let title = title
        .map(str::to_string)
        .unwrap_or_else(|| match framework {
            Some(fw) => format!("{} · :{port}", fw.label()),
            None => format!("localhost:{port}"),
        });

    let site = SiteRecord {
        site_id: site_id(session_id, port),
        session_id: session_id.to_string(),
        scope: record.scope.clone(),
        machine_id: crate::machine::this_machine_id().or_else(|| record.machine_id.clone()),
        project_id: record.project_id.clone(),
        title,
        scheme: scheme.to_string(),
        // the proxy must dial the host the server answers on: `example-app.localhost` serves different content than bare `localhost`.
        host: host.to_string(),
        port,
        url: format!("{scheme}://{host}:{port}"),
        framework,
        exposed_at_ms: crate::events::now_ms(),
    };

    let mut sites = list_for_session(session_id);
    sites.retain(|s| s.port != port);
    sites.push(site.clone());
    sites.sort_by_key(|s| s.port);
    write_session_sites(session_id, &sites)?;
    Ok(site)
}

/// `previous` (the `/api/sites` cache) only keeps `exposed_at_ms` stable across ticks, avoiding spurious `site.updated` events.
pub fn auto_exposed_sites_from_servers(
    servers: &[LocalServerRecord],
    ports: &[u16],
    previous: &[SiteRecord],
    now_ms: u64,
) -> Vec<SiteRecord> {
    let ports: BTreeSet<u16> = ports.iter().copied().collect();
    if ports.is_empty() {
        return Vec::new();
    }

    let previous_exposed_at: BTreeMap<u16, u64> = previous
        .iter()
        .filter(|site| site.session_id == AUTO_SESSION_ID)
        .map(|site| (site.port, site.exposed_at_ms))
        .collect();

    let mut by_port = BTreeMap::new();
    for server in servers {
        if !ports.contains(&server.port) {
            continue;
        }
        let exposed_at_ms = previous_exposed_at
            .get(&server.port)
            .copied()
            .unwrap_or(now_ms);
        by_port.insert(server.port, auto_site_from_server(server, exposed_at_ms));
    }
    by_port.into_values().collect()
}

fn auto_site_from_server(server: &LocalServerRecord, exposed_at_ms: u64) -> SiteRecord {
    SiteRecord {
        site_id: auto_site_id(server.machine_id.as_deref(), server.port),
        session_id: AUTO_SESSION_ID.to_string(),
        scope: "auto".to_string(),
        machine_id: server.machine_id.clone(),
        project_id: server.project_id.clone(),
        title: format!("{} · :{}", server.framework.label(), server.port),
        scheme: server.scheme.clone(),
        host: server.host.clone(),
        port: server.port,
        url: server.url.clone(),
        framework: Some(server.framework),
        exposed_at_ms,
    }
}

pub fn clear_session(session_id: &str) -> Result<()> {
    let path = paths::site_record_path(session_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("remove {}", path.display())),
    }
}

fn write_session_sites(session_id: &str, sites: &[SiteRecord]) -> Result<()> {
    let path = paths::site_record_path(session_id)?;
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(sites).context("serialize sites")?;
    fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("rename into {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_session_sites_survive_reconcile_with_bounded_retention() -> Result<()> {
        let (_env, _dir) = crate::test_env::EnvGuard::temp_state_home();
        let retention_ms = 2_592_000_000;
        let config = crate::paths::config_dir()?;
        std::fs::create_dir_all(&config)?;
        std::fs::write(
            config.join("defaults.yaml"),
            format!("inbox: {{completed_share_retention_ms: {retention_ms}}}\n"),
        )?;
        let now_ms = crate::events::now_ms();
        let peer = "ab-peer-site";
        let fresh = SiteRecord {
            site_id: site_id(peer, 8769),
            session_id: peer.into(),
            scope: "test".into(),
            machine_id: Some("mc-local".into()),
            project_id: None,
            title: "peer report".into(),
            scheme: "http".into(),
            host: "localhost".into(),
            port: 8769,
            url: "http://localhost:8769".into(),
            framework: None,
            exposed_at_ms: now_ms - 1_000,
        };
        let mut expired = fresh.clone();
        expired.port = 8770;
        expired.site_id = site_id(peer, expired.port);
        expired.exposed_at_ms = now_ms - retention_ms - 1;
        let expired_owner = "ab-expired-peer-site";
        let mut expired_only = expired.clone();
        expired_only.session_id = expired_owner.into();
        expired_only.site_id = site_id(expired_owner, expired_only.port);
        write_session_sites(expired_owner, &[expired_only])?;
        write_session_sites(peer, &[expired, fresh.clone()])?;

        assert_eq!(read_live(), vec![fresh.clone()]);
        assert!(list_for_session(peer).contains(&fresh));
        assert!(!paths::site_record_path(expired_owner)?.exists());
        assert_eq!(read_live().len(), 1, "reconcile must preserve the route");
        Ok(())
    }

    // the round-trip is the pure core; expose() needs a live port, covered by daemon integration tests.

    #[test]
    fn automatic_sites_use_configured_ports_and_distinct_machine_identities() {
        {
            // two machines on the same dev port must not mint the same cloud row id: the loser's upsert is refused as unowned and wedges its outbox cursor.
            let servers = |machine: &str| {
                vec![LocalServerRecord {
                    machine_id: Some(machine.to_string()),
                    ..local_server("vite", 5173, Framework::Vite)
                }]
            };
            let left = auto_exposed_sites_from_servers(&servers("mc-left"), &[5173], &[], 10);
            let right = auto_exposed_sites_from_servers(&servers("mc-right"), &[5173], &[], 10);

            assert_ne!(left[0].site_id, right[0].site_id);
        }

        {
            let servers = vec![
                local_server("vite", 5173, Framework::Vite),
                local_server("api", 4242, Framework::Unknown),
            ];
            let sites = auto_exposed_sites_from_servers(&servers, &[5173, 3000], &[], 10);

            assert_eq!(sites.len(), 1);
            assert_eq!(sites[0].site_id, "site-auto-mc-test-5173");
            assert_eq!(sites[0].session_id, AUTO_SESSION_ID);
            assert_eq!(sites[0].scope, "auto");
            assert_eq!(sites[0].title, "Vite · :5173");
            assert_eq!(sites[0].framework, Some(Framework::Vite));
            assert_eq!(sites[0].exposed_at_ms, 10);
        }
    }

    fn local_server(id: &str, port: u16, framework: Framework) -> LocalServerRecord {
        LocalServerRecord {
            server_id: id.to_string(),
            machine_id: Some("mc-test".to_string()),
            project_id: Some("proj-test".to_string()),
            pid: 42,
            cwd: Some("/tmp/project".to_string()),
            scheme: "http".to_string(),
            host: "localhost".to_string(),
            port,
            framework,
            name: Some("project".to_string()),
            url: format!("http://localhost:{port}"),
            bundle_url: None,
            hmr_url: None,
            last_seen_ms: 1,
        }
    }
}
