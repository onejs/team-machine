use aws_lc_rs::hmac;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Asset {
    path: &'static str,
    body: &'static [u8],
    brotli: Option<&'static [u8]>,
    gzip: Option<&'static [u8]>,
    /// content hash of `body`, quoted per encoding in the ETag
    etag: &'static str,
}

static ASSETS: &[Asset] = include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));
pub(crate) const LOGIN_PATH: &str = "/__tm/web";
pub(crate) const COOKIE_PREFIX: &str = "tm_web=";
const SESSION_SECONDS: u64 = 30 * 24 * 60 * 60;
const TICKET_LIFETIME: Duration = Duration::from_secs(60);
static LOGIN_TICKETS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

pub(crate) fn embedded() -> bool {
    !ASSETS.is_empty()
}

pub(crate) fn browser_session(headers: &HeaderMap, token: &str) -> Option<u64> {
    let cookie = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| {
            raw.split(';')
                .find_map(|cookie| cookie.trim().strip_prefix(COOKIE_PREFIX))
        })?;
    let (payload, signature) = cookie.rsplit_once('.')?;
    let (expires, _) = payload.split_once('.')?;
    let expires: u64 = expires.parse().ok()?;
    if expires <= crate::session::now_ms() / 1000 {
        return None;
    }
    let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
    let message = format!("tm-web-session-v1:{payload}");
    hmac::verify(&session_key(token), message.as_bytes(), &signature).ok()?;
    Some(expires)
}

fn session_key(token: &str) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, token.as_bytes())
}

fn session_cookie(token: &str, expires: u64) -> HeaderValue {
    let nonce = crate::federation::random_hex(16);
    let payload = format!("{expires}.{nonce}");
    let message = format!("tm-web-session-v1:{payload}");
    let signature = URL_SAFE_NO_PAD.encode(hmac::sign(&session_key(token), message.as_bytes()));
    HeaderValue::from_str(&format!(
        "{COOKIE_PREFIX}{payload}.{signature}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_SECONDS}"
    ))
    .expect("browser session cookie")
}

pub(crate) fn refresh_browser_session(expires: u64, token: &str, response: &mut Response) {
    let now = crate::session::now_ms() / 1000;
    if response.status().is_success() && expires.saturating_sub(now) < SESSION_SECONDS / 2 {
        response.headers_mut().append(
            header::SET_COOKIE,
            session_cookie(token, now + SESSION_SECONDS),
        );
    }
}

fn take_ticket(ticket: &str) -> bool {
    let mut tickets = LOGIN_TICKETS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    tickets.retain(|(_, issued)| issued.elapsed() < TICKET_LIFETIME);
    let Some(index) = tickets.iter().position(|(expected, _)| {
        crate::crypto::constant_time_eq(ticket.as_bytes(), expected.as_bytes())
    }) else {
        return false;
    };
    tickets.swap_remove(index);
    true
}

pub(crate) fn finish_login(query: Option<&str>, token: &str) -> Response {
    let mut headers = HeaderMap::new();
    if query
        .and_then(|query| query.strip_prefix("ticket="))
        .is_some_and(take_ticket)
    {
        let now = crate::session::now_ms() / 1000;
        headers.insert(
            header::SET_COOKIE,
            session_cookie(token, now + SESSION_SECONDS),
        );
    }
    headers.insert(header::LOCATION, HeaderValue::from_static("/"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    (StatusCode::SEE_OTHER, headers).into_response()
}

fn lookup(path: &str) -> Option<&'static Asset> {
    let index = ASSETS
        .binary_search_by_key(&path, |asset| asset.path)
        .ok()?;
    Some(&ASSETS[index])
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Encoding {
    Brotli,
    Gzip,
}

/// picks the preferred encoding the client accepts, honoring q-values and `*`.
fn accepted_encoding(header: Option<&str>) -> Option<Encoding> {
    let mut weights = [None; 3];
    for item in header.unwrap_or("").split(',') {
        let mut parts = item.split(';');
        let name = parts.next().unwrap_or("").trim();
        let weight = parts
            .find_map(|parameter| parameter.trim().strip_prefix("q="))
            .map_or(Some(1.0), |value| value.trim().parse::<f32>().ok());
        let slot = match name.to_ascii_lowercase().as_str() {
            "br" => 0,
            "gzip" => 1,
            "*" => 2,
            _ => continue,
        };
        weights[slot] = weight;
    }
    let wildcard = weights[2].unwrap_or(0.0);
    let brotli = weights[0].unwrap_or(wildcard);
    let gzip = weights[1].unwrap_or(wildcard);
    if brotli > 0.0 && brotli >= gzip {
        Some(Encoding::Brotli)
    } else if gzip > 0.0 {
        Some(Encoding::Gzip)
    } else {
        None
    }
}

/// one's bundler names everything under c/ and assets/ and each one-style-*.css
/// by content hash; the html documents, client.js and client.css keep stable
/// names across builds.
fn content_addressed(path: &str) -> bool {
    path.starts_with("c/") || path.starts_with("assets/") || path.starts_with("one-style-")
}

fn accepts_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| {
            accept
                .split(',')
                .any(|part| part.trim_start().starts_with("text/html"))
        })
}

pub(crate) fn public_local_asset(request: &Request) -> bool {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return false;
    }
    let path = request.uri().path();
    if embedded() {
        accepts_html(request.headers())
            || crate::url_encoding::decode(path, false)
                .is_some_and(|path| lookup(path.trim_start_matches('/')).is_some())
    } else {
        path == "/" && accepts_html(request.headers())
    }
}

pub(crate) async fn serve(request: Request) -> Response {
    if request.uri().path() == LOGIN_PATH && request.method() == Method::POST {
        let mut tickets = LOGIN_TICKETS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        tickets.retain(|(_, issued)| issued.elapsed() < TICKET_LIFETIME);
        if tickets.len() >= 64 {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let ticket = crate::federation::random_hex(32);
        tickets.push((ticket.clone(), Instant::now()));
        return ([(header::CACHE_CONTROL, "no-store")], ticket).into_response();
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let Some(decoded) = crate::url_encoding::decode(request.uri().path(), false) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = decoded.trim_start_matches('/');
    let accepts_html = accepts_html(request.headers());
    let asset = lookup(path).or_else(|| {
        if path.is_empty() {
            return lookup("index.html");
        }
        if accepts_html {
            let path = path.trim_end_matches('/');
            lookup(&format!("{path}/index.html"))
                .or_else(|| lookup(&format!("{path}.html")))
                .or_else(|| lookup("index.html"))
        } else {
            None
        }
    });
    let Some(asset) = asset else {
        if path.is_empty() && accepts_html {
            return Html(
                r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark"><title>Open Team Machine</title>
<main style="max-width:36rem;margin:12vh auto;padding:0 1.5rem;font:1rem system-ui">
<h1>Open Team Machine</h1><p>Run <code>tm app open</code> on this machine to open the workspace.</p>
</main></html>"#,
            )
            .into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    };
    let headers = request.headers();
    let accepted = accepted_encoding(
        headers
            .get(header::ACCEPT_ENCODING)
            .and_then(|value| value.to_str().ok()),
    );
    let (encoding, body) = match (accepted, asset.brotli, asset.gzip) {
        (Some(Encoding::Brotli), Some(body), _) => (Some("br"), body),
        (Some(Encoding::Gzip), _, Some(body)) => (Some("gzip"), body),
        _ => (None, asset.body),
    };
    let etag = match encoding {
        Some(encoding) => format!("\"{}-{encoding}\"", asset.etag),
        None => format!("\"{}\"", asset.etag),
    };
    let mut response = Response::builder().header(header::ETAG, &etag).header(
        header::CACHE_CONTROL,
        if content_addressed(asset.path) {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        },
    );
    if asset.brotli.is_some() || asset.gzip.is_some() {
        response = response.header(header::VARY, "Accept-Encoding");
    }
    let revalidated = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|tags| {
            tags.split(',').any(|tag| {
                let tag = tag.trim().trim_start_matches("W/");
                tag == "*" || tag == etag
            })
        });
    if revalidated {
        return response
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .expect("static response headers");
    }
    if let Some(encoding) = encoding {
        response = response.header(header::CONTENT_ENCODING, encoding);
    }
    let mime = crate::share::mime_from_extension(std::path::Path::new(asset.path));
    let content_type = match mime {
        "text/html" => "text/html; charset=utf-8",
        "text/css" => "text/css; charset=utf-8",
        "text/javascript" => "text/javascript; charset=utf-8",
        "application/javascript" => "application/javascript; charset=utf-8",
        "application/json" => "application/json; charset=utf-8",
        other => other,
    };
    response
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, body.len())
        .body(if request.method() == Method::HEAD {
            Body::empty()
        } else {
            Body::from(body)
        })
        .expect("static response headers")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn browser_logins_are_independent_and_renew_with_the_same_daemon_key() {
        async fn ticket() -> String {
            let request = Request::builder()
                .method(Method::POST)
                .uri(LOGIN_PATH)
                .body(Body::empty())
                .unwrap();
            let bytes = axum::body::to_bytes(serve(request).await.into_body(), 64)
                .await
                .unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        }

        fn browser_headers(response: Response) -> HeaderMap {
            let mut headers = HeaderMap::new();
            let cookie = response.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
            headers
        }

        let first = format!("ticket={}", ticket().await);
        let second = format!("ticket={}", ticket().await);
        let key = "isolated-daemon-key";
        let first_headers = browser_headers(finish_login(Some(&first), key));
        let second_headers = browser_headers(finish_login(Some(&second), key));
        assert_ne!(first_headers, second_headers);
        assert!(browser_session(&first_headers, key).is_some());
        assert!(browser_session(&second_headers, key).is_some());
        assert!(browser_session(&first_headers, "rotated-key").is_none());
        assert!(
            !finish_login(Some(&first), key)
                .headers()
                .contains_key(header::SET_COOKIE)
        );

        let now = crate::session::now_ms() / 1000;
        let mut response = StatusCode::OK.into_response();
        refresh_browser_session(now + 30, key, &mut response);
        assert!(browser_session(&browser_headers(response), key).unwrap() >= now + SESSION_SECONDS);
    }

    #[test]
    fn accept_encoding_prefers_brotli_and_honors_weights() {
        let cases = [
            (Some("gzip, deflate, br, zstd"), Some(Encoding::Brotli)),
            (Some("gzip, deflate"), Some(Encoding::Gzip)),
            (Some("br;q=0.5, gzip"), Some(Encoding::Gzip)),
            (Some("br;q=0, gzip;q=0"), None),
            (Some("*"), Some(Encoding::Brotli)),
            (Some("*;q=0.2, br;q=0"), Some(Encoding::Gzip)),
            (Some("identity"), None),
            (None, None),
        ];
        for (header, expected) in cases {
            assert_eq!(accepted_encoding(header), expected, "{header:?}");
        }
    }
}
