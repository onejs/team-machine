//! Cloudflare REST provisioning for locally managed named tunnels.

use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value as Json, json};

const API_BASE: &str = "https://api.cloudflare.com/client/v4";

#[derive(Debug, Clone)]
pub struct ProvisionRequest {
    pub api_token: String,
    pub account_id: Option<String>,
    pub domain: String,
    pub hostname: Option<String>,
    pub tunnel_name: Option<String>,
    pub credentials_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ProvisionedTunnel {
    pub account_id: String,
    pub zone_id: String,
    pub tunnel_id: String,
    pub tunnel_name: String,
    pub hostname: String,
    pub dns_record_id: String,
    pub credentials_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CfRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Json>,
}

pub fn provision(input: ProvisionRequest) -> Result<ProvisionedTunnel> {
    let api_token = required("api token", &input.api_token)?.to_string();
    let domain = normalize_domain(&input.domain)?;
    let hostname = match input.hostname {
        Some(hostname) => normalize_hostname(&hostname)?,
        None => format!("team-machine.{domain}"),
    };
    if hostname != domain && !hostname.ends_with(&format!(".{domain}")) {
        bail!("hostname {hostname:?} is not under Cloudflare zone {domain:?}");
    }
    let tunnel_name = match input.tunnel_name {
        Some(name) => required("tunnel name", &name)?.to_string(),
        None => default_tunnel_name(&hostname),
    };

    let client = CloudflareClient::new(api_token)?;
    let zone = client.resolve_zone(&domain, input.account_id.as_deref())?;
    let account_id = match input.account_id {
        Some(account) => {
            let account = required("account", &account)?.to_string();
            let zone_account_id = zone.account_id()?;
            if account != zone_account_id {
                bail!(
                    "zone {domain} belongs to account {}, not requested account {account}",
                    zone_account_id
                );
            }
            account
        }
        None => zone.account_id()?,
    };

    let tunnel = client.create_tunnel(&account_id, &tunnel_name)?;
    let token = client.fetch_tunnel_token(&account_id, &tunnel.id)?;
    let credentials = decode_tunnel_token(&token, &tunnel.name)?;
    if credentials.account_tag != account_id {
        bail!(
            "Cloudflare token account {} did not match created tunnel account {}",
            credentials.account_tag,
            account_id
        );
    }
    if credentials.tunnel_id != tunnel.id {
        bail!(
            "Cloudflare token tunnel {} did not match created tunnel {}",
            credentials.tunnel_id,
            tunnel.id
        );
    }

    let credentials_path = input
        .credentials_path
        .unwrap_or(default_credentials_path(&tunnel.id)?);
    write_credentials_file(&credentials_path, &credentials)
        .with_context(|| format!("write {}", credentials_path.display()))?;

    let dns = client.upsert_dns_cname(&zone.id, &hostname, &tunnel.id)?;
    Ok(ProvisionedTunnel {
        account_id,
        zone_id: zone.id,
        tunnel_id: tunnel.id,
        tunnel_name: tunnel.name,
        hostname,
        dns_record_id: dns.id,
        credentials_path,
    })
}

pub fn default_credentials_path(tunnel_id: &str) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join(".cloudflared")
        .join(format!("{tunnel_id}.json")))
}

fn normalize_domain(domain: &str) -> Result<String> {
    let domain = required("domain", domain)?
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if domain.contains('/') || domain.contains(':') || !domain.contains('.') {
        bail!("expected a zone domain like example.com, got {domain:?}");
    }
    Ok(domain)
}

fn normalize_hostname(hostname: &str) -> Result<String> {
    let hostname = required("hostname", hostname)?
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if hostname.contains('/') || hostname.contains(':') || !hostname.contains('.') {
        bail!("expected a hostname like team-machine.example.com, got {hostname:?}");
    }
    Ok(hostname)
}

fn required<'a>(name: &str, value: &'a str) -> Result<&'a str> {
    let value = value.trim();
    if value.is_empty() {
        bail!("{name} cannot be empty");
    }
    Ok(value)
}

fn default_tunnel_name(hostname: &str) -> String {
    format!("team-machine-{}", hostname.replace('.', "-"))
}

fn write_credentials_file(path: &PathBuf, credentials: &TunnelCredentials) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path)?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(credentials)?)?;
    file.write_all(b"\n")?;
    Ok(())
}

#[derive(Debug)]
struct CloudflareClient {
    api_token: String,
    http: reqwest::blocking::Client,
}

impl CloudflareClient {
    fn new(api_token: String) -> Result<Self> {
        Ok(Self {
            api_token,
            http: crate::http::blocking(Duration::from_secs(30))?,
        })
    }

    fn resolve_zone(&self, domain: &str, account_id: Option<&str>) -> Result<Zone> {
        let mut zones: Vec<Zone> = self.send(build_list_zones_request(&self.api_token, domain)?)?;
        zones.retain(|zone| zone.name.eq_ignore_ascii_case(domain));
        if let Some(account_id) = account_id {
            zones.retain(|zone| matches!(zone.account_id(), Ok(id) if id == account_id));
        }
        match zones.len() {
            0 => bail!("Cloudflare zone {domain:?} was not found for this token"),
            1 => Ok(zones.remove(0)),
            _ => bail!("Cloudflare returned multiple zones named {domain:?}"),
        }
    }

    fn create_tunnel(&self, account_id: &str, tunnel_name: &str) -> Result<CreatedTunnel> {
        self.send(build_create_tunnel_request(
            &self.api_token,
            account_id,
            tunnel_name,
        ))
    }

    fn fetch_tunnel_token(&self, account_id: &str, tunnel_id: &str) -> Result<String> {
        self.send(build_tunnel_token_request(
            &self.api_token,
            account_id,
            tunnel_id,
        ))
    }

    fn upsert_dns_cname(
        &self,
        zone_id: &str,
        hostname: &str,
        tunnel_id: &str,
    ) -> Result<DnsRecord> {
        let records = self.list_dns_records(zone_id, hostname)?;
        match records.as_slice() {
            [] => self.send(build_create_dns_cname_request(
                &self.api_token,
                zone_id,
                hostname,
                tunnel_id,
            )),
            [record] => self.send(build_update_dns_cname_request(
                &self.api_token,
                zone_id,
                &record.id,
                hostname,
                tunnel_id,
            )),
            _ => bail!(
                "multiple DNS records already exist for {hostname}; remove extras before provisioning a CNAME"
            ),
        }
    }

    fn list_dns_records(&self, zone_id: &str, hostname: &str) -> Result<Vec<DnsRecord>> {
        self.send(build_list_dns_records_request(
            &self.api_token,
            zone_id,
            hostname,
        )?)
    }

    fn send<T: DeserializeOwned>(&self, req: CfRequest) -> Result<T> {
        let mut builder = self.http.request(req.method.clone(), &req.url);
        for (name, value) in &req.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = req.body {
            builder = builder.json(&body);
        }
        let response = builder
            .send()
            .with_context(|| format!("call Cloudflare API {}", req.url))?;
        let status = response.status();
        let text = response.text().context("read Cloudflare API response")?;
        let parsed = parse_cf_envelope(&text);
        match (status.is_success(), parsed) {
            (true, Ok(result)) => Ok(result),
            (false, Ok(_)) => bail!("Cloudflare API returned HTTP {status} for {}", req.url),
            (_, Err(err)) => Err(err)
                .with_context(|| format!("Cloudflare API returned HTTP {status} for {}", req.url)),
        }
    }
}

fn build_create_tunnel_request(api_token: &str, account_id: &str, tunnel_name: &str) -> CfRequest {
    cloudflare_request(
        Method::POST,
        format!("{API_BASE}/accounts/{account_id}/cfd_tunnel"),
        api_token,
        Some(json!({
            "name": tunnel_name,
            "config_src": "local",
        })),
    )
}

fn build_tunnel_token_request(api_token: &str, account_id: &str, tunnel_id: &str) -> CfRequest {
    cloudflare_request(
        Method::GET,
        format!("{API_BASE}/accounts/{account_id}/cfd_tunnel/{tunnel_id}/token"),
        api_token,
        None,
    )
}

fn build_list_zones_request(api_token: &str, domain: &str) -> Result<CfRequest> {
    let mut url = Url::parse(&format!("{API_BASE}/zones"))?;
    url.query_pairs_mut()
        .append_pair("name", domain)
        .append_pair("per_page", "50");
    Ok(cloudflare_request(
        Method::GET,
        url.to_string(),
        api_token,
        None,
    ))
}

fn build_list_dns_records_request(
    api_token: &str,
    zone_id: &str,
    hostname: &str,
) -> Result<CfRequest> {
    let mut url = Url::parse(&format!("{API_BASE}/zones/{zone_id}/dns_records"))?;
    url.query_pairs_mut()
        .append_pair("name", hostname)
        .append_pair("per_page", "50");
    Ok(cloudflare_request(
        Method::GET,
        url.to_string(),
        api_token,
        None,
    ))
}

fn build_create_dns_cname_request(
    api_token: &str,
    zone_id: &str,
    hostname: &str,
    tunnel_id: &str,
) -> CfRequest {
    cloudflare_request(
        Method::POST,
        format!("{API_BASE}/zones/{zone_id}/dns_records"),
        api_token,
        Some(dns_cname_body(hostname, tunnel_id)),
    )
}

fn build_update_dns_cname_request(
    api_token: &str,
    zone_id: &str,
    record_id: &str,
    hostname: &str,
    tunnel_id: &str,
) -> CfRequest {
    cloudflare_request(
        Method::PUT,
        format!("{API_BASE}/zones/{zone_id}/dns_records/{record_id}"),
        api_token,
        Some(dns_cname_body(hostname, tunnel_id)),
    )
}

fn dns_cname_body(hostname: &str, tunnel_id: &str) -> Json {
    json!({
        "type": "CNAME",
        "name": hostname,
        "content": format!("{tunnel_id}.cfargotunnel.com"),
        "proxied": true,
    })
}

fn cloudflare_request(
    method: Method,
    url: String,
    api_token: &str,
    body: Option<Json>,
) -> CfRequest {
    CfRequest {
        method,
        url,
        headers: vec![(
            "Authorization".to_string(),
            format!("Bearer {}", api_token.trim()),
        )],
        body,
    }
}

fn parse_cf_envelope<T: DeserializeOwned>(text: &str) -> Result<T> {
    let envelope: CloudflareEnvelope<T> =
        serde_json::from_str(text).context("parse Cloudflare response envelope")?;
    if !envelope.success {
        bail!("{}", cf_error_message(&envelope.errors));
    }
    envelope
        .result
        .ok_or_else(|| anyhow!("Cloudflare response missing result"))
}

fn cf_error_message(errors: &[CloudflareError]) -> String {
    let messages: Vec<&str> = errors
        .iter()
        .map(|err| err.message.trim())
        .filter(|msg| !msg.is_empty())
        .collect();
    if messages.is_empty() {
        "Cloudflare API request failed".to_string()
    } else {
        messages.join("; ")
    }
}

fn decode_tunnel_token(token: &str, tunnel_name: &str) -> Result<TunnelCredentials> {
    let mut padded = token.trim().to_string();
    let padding = (4 - padded.len() % 4) % 4;
    padded.extend(std::iter::repeat_n('=', padding));
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(padded)
        .context("decode Cloudflare tunnel token")?;
    let claims: TunnelTokenClaims =
        serde_json::from_slice(&bytes).context("parse Cloudflare tunnel token")?;
    Ok(TunnelCredentials {
        account_tag: claims.account_tag,
        tunnel_id: claims.tunnel_id,
        tunnel_name: tunnel_name.to_string(),
        tunnel_secret: claims.tunnel_secret,
    })
}

#[derive(Debug, Deserialize)]
struct CloudflareEnvelope<T> {
    success: bool,
    #[serde(default)]
    errors: Vec<CloudflareError>,
    result: Option<T>,
}

#[derive(Debug, Deserialize)]
struct CloudflareError {
    message: String,
}

#[derive(Debug, Deserialize)]
struct Zone {
    id: String,
    name: String,
    #[serde(default)]
    account: Option<ZoneAccount>,
}

impl Zone {
    fn account_id(&self) -> Result<String> {
        self.account
            .as_ref()
            .map(|account| account.id.clone())
            .context("Cloudflare zone response missing account.id")
    }
}

#[derive(Debug, Deserialize)]
struct ZoneAccount {
    id: String,
}

#[derive(Debug, Deserialize)]
struct CreatedTunnel {
    id: String,
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TunnelCredentials {
    #[serde(rename = "AccountTag")]
    account_tag: String,
    #[serde(rename = "TunnelID")]
    tunnel_id: String,
    #[serde(rename = "TunnelName")]
    tunnel_name: String,
    #[serde(rename = "TunnelSecret")]
    tunnel_secret: String,
}

#[derive(Debug, Deserialize)]
struct TunnelTokenClaims {
    #[serde(rename = "a")]
    account_tag: String,
    #[serde(rename = "t")]
    tunnel_id: String,
    #[serde(rename = "s")]
    tunnel_secret: String,
}

#[derive(Debug, Clone, Deserialize)]
struct DnsRecord {
    id: String,
    #[allow(dead_code)]
    name: Option<String>,
    #[allow(dead_code)]
    content: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloudflare_provisioning_decodes_credentials_and_keeps_them_private() {
        {
            let text = r#"{
            "success": true,
            "errors": [],
            "messages": [],
            "result": { "id": "abc", "name": "team-machine.example.com" }
        }"#;
            let value: Json = parse_cf_envelope(text).unwrap();
            assert_eq!(value["id"], "abc");
            assert_eq!(value["name"], "team-machine.example.com");
        }

        {
            let token = base64::engine::general_purpose::STANDARD
                .encode(r#"{"a":"acct123","t":"tun123","s":"secret123"}"#);
            let creds = decode_tunnel_token(&token, "team-machine-example").unwrap();
            assert_eq!(creds.account_tag, "acct123");
            assert_eq!(creds.tunnel_id, "tun123");
            assert_eq!(creds.tunnel_name, "team-machine-example");
            assert_eq!(creds.tunnel_secret, "secret123");
        }
    }

    #[cfg(unix)]
    #[test]
    fn cf_provision_tightens_existing_credentials_permissions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("credentials.json");
        fs::write(&path, b"old secret")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        let credentials = TunnelCredentials {
            account_tag: "account".into(),
            tunnel_id: "tunnel".into(),
            tunnel_name: "name".into(),
            tunnel_secret: "new secret".into(),
        };

        write_credentials_file(&path, &credentials)?;

        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        let saved: TunnelCredentials = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(saved.tunnel_secret, "new secret");
        Ok(())
    }
}
