use super::*;
use std::sync::{LazyLock, OnceLock};

#[derive(Clone, Serialize)]
struct Preview {
    title: String,
    text: String,
    image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    words: Option<usize>,
}

type PreviewCache = HashMap<String, Arc<tokio::sync::OnceCell<Preview>>>;
static PREVIEWS: OnceLock<tokio::sync::Mutex<PreviewCache>> = OnceLock::new();
const HTML_LIMIT: usize = 256 * 1024;

pub(super) async fn handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    axum::extract::Path(share_id): axum::extract::Path<String>,
    Query(query): Query<ShareWorkspaceQuery>,
) -> Result<axum::response::Response, ApiError> {
    let record = tokio::task::spawn_blocking({
        let share_id = share_id.clone();
        move || share::find_explicit_for_file_read(&share_id)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    let Some(record) = record else {
        let response = fetch_cloud_share(
            &state,
            &actor,
            &share_id,
            "preview",
            query.path.as_deref().unwrap_or(""),
        )
        .await?
        .ok_or_else(|| ApiError::not_found(format!("share {share_id}")))?;
        let response = require_success_status(response)?;
        return Ok(([(header::CONTENT_TYPE, "application/json")], response.body).into_response());
    };
    require_actor(
        &actor,
        crate::authorization::Action::SessionContentRead,
        &session_authorization_resource(&state, &record.session_id).await,
    )?;
    let key = format!("{share_id}:{}", query.path.as_deref().unwrap_or(""));
    let cache = PREVIEWS.get_or_init(Default::default);
    let cell = {
        let mut cache = cache.lock().await;
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.entry(key).or_default().clone()
    };
    let preview = cell
        .get_or_try_init(|| render_preview(record, query.path))
        .await?;
    Ok(axum::Json(preview.clone()).into_response())
}

async fn render_preview(
    record: share::ExplicitShareRecord,
    path: Option<String>,
) -> Result<Preview, ApiError> {
    let preview = if let Some(url) = record.url.as_deref() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::limited(4))
            .build()
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let (bytes, final_url, _) = bounded_fetch(&client, url, HTML_LIMIT).await?;
        let mut preview = html_preview(&String::from_utf8_lossy(&bytes), &record.title);
        if let Some(image) = preview.image.take()
            && let Ok(image_url) = final_url.join(&image)
            && let Ok((bytes, _, mime)) =
                bounded_fetch(&client, image_url.as_str(), 384 * 1024).await
            && mime.starts_with("image/")
        {
            preview.image = Some(format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            ));
        }
        preview
    } else {
        tokio::task::spawn_blocking(move || file_preview(&record, path.as_deref()))
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?
            .map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    Ok(preview)
}

async fn bounded_fetch(
    client: &reqwest::Client,
    url: &str,
    limit: usize,
) -> Result<(Vec<u8>, reqwest::Url, String), ApiError> {
    let url = reqwest::Url::parse(url).map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ApiError::bad_request("preview requires HTTP or HTTPS"));
    }
    let response = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let final_url = response.url().clone();
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .to_string();
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| ApiError::bad_request(e.to_string()))?;
        let remaining = limit.saturating_sub(bytes.len());
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if bytes.len() == limit {
            if mime.starts_with("image/") {
                return Err(ApiError::bad_request("preview image exceeds size limit"));
            }
            break;
        }
    }
    Ok((bytes, final_url, mime))
}

fn file_preview(record: &share::ExplicitShareRecord, child: Option<&str>) -> Result<Preview> {
    use std::io::Read;
    let path = share::resolve_explicit_child_path(record, child)?;
    let mime = share::mime_from_extension(&path);
    if mime == "application/pdf" {
        let size = fs::metadata(&path)?.len();
        #[cfg(target_os = "macos")]
        let (words, text) = {
            let content = std::process::Command::new("/usr/bin/mdls")
                .args(["-raw", "-name", "kMDItemTextContent"])
                .arg(&path)
                .output()
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok())
                .filter(|text| !text.trim().is_empty() && text.trim() != "(null)");
            let words = content.as_ref().map(|text| text.split_whitespace().count());
            (
                words,
                content.unwrap_or_else(|| format!("PDF document · {size} bytes")),
            )
        };
        #[cfg(not(target_os = "macos"))]
        let (words, text) = (None, format!("PDF document · {size} bytes"));
        return Ok(Preview {
            title: record.title.clone(),
            words,
            text: crate::redaction::redact(&text).chars().take(1600).collect(),
            image: None,
        });
    }
    if mime.starts_with("video/") {
        return Ok(Preview {
            title: record.title.clone(),
            words: None,
            text: String::new(),
            image: video_poster(&path),
        });
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)?
        .take(HTML_LIMIT as u64)
        .read_to_end(&mut bytes)?;
    let text = if mime == "text/html" {
        let mut preview = html_preview(
            &crate::redaction::redact(&String::from_utf8_lossy(&bytes)),
            &record.title,
        );
        preview.image = None;
        return Ok(preview);
    } else if mime.starts_with("text/") || share::mime_is_code(mime) || mime == "application/json" {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        bail!("no content preview for {mime}");
    };
    Ok(Preview {
        title: record.title.clone(),
        words: (!share::mime_is_code(mime) && mime != "application/json")
            .then(|| text.split_whitespace().count()),
        text: crate::redaction::redact(&text).chars().take(1600).collect(),
        image: None,
    })
}

// the card's poster frame, from the same Quick Look thumbnail Finder shows
#[cfg(target_os = "macos")]
fn video_poster(path: &std::path::Path) -> Option<String> {
    let out = tempfile::tempdir().ok()?;
    let made = std::process::Command::new("/usr/bin/qlmanage")
        .args(["-t", "-s", "640", "-o"])
        .arg(out.path())
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?
        .success();
    let name = format!("{}.png", path.file_name()?.to_string_lossy());
    let png = fs::read(out.path().join(name)).ok().filter(|_| made)?;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    ))
}

#[cfg(not(target_os = "macos"))]
fn video_poster(_path: &std::path::Path) -> Option<String> {
    None
}

fn html_preview(html: &str, fallback_title: &str) -> Preview {
    static META: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?is)<meta\b[^>]*>").unwrap());
    static ATTR: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?is)([\w:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).unwrap()
    });
    static TITLE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?is)<title\b[^>]*>(.*?)</title>").unwrap());
    static HIDDEN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?is)<(?:script|style|head|noscript)\b[^>]*>.*?</(?:script|style|head|noscript)>",
        )
        .unwrap()
    });
    static TAGS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?s)<[^>]*>").unwrap());
    let mut meta = HashMap::new();
    for tag in META.find_iter(html) {
        let attrs: HashMap<_, _> = ATTR
            .captures_iter(tag.as_str())
            .map(|cap| {
                (
                    cap[1].to_ascii_lowercase(),
                    html_escape::decode_html_entities(
                        cap.get(2)
                            .or_else(|| cap.get(3))
                            .or_else(|| cap.get(4))
                            .unwrap()
                            .as_str(),
                    )
                    .into_owned(),
                )
            })
            .collect();
        if let (Some(name), Some(content)) = (
            attrs.get("property").or_else(|| attrs.get("name")),
            attrs.get("content"),
        ) {
            meta.insert(name.to_ascii_lowercase(), content.clone());
        }
    }
    let title = meta
        .get("og:title")
        .or_else(|| meta.get("twitter:title"))
        .cloned()
        .or_else(|| {
            TITLE
                .captures(html)
                .map(|cap| html_escape::decode_html_entities(&cap[1]).into_owned())
        })
        .unwrap_or_else(|| fallback_title.to_string());
    let text = meta
        .get("og:description")
        .or_else(|| meta.get("description"))
        .cloned()
        .unwrap_or_else(|| {
            let visible = HIDDEN.replace_all(html, " ");
            let visible = TAGS.replace_all(&visible, " ");
            html_escape::decode_html_entities(&visible)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
    Preview {
        title: crate::redaction::redact(&title).chars().take(240).collect(),
        text: crate::redaction::redact(&text).chars().take(1600).collect(),
        words: None,
        image: meta
            .get("og:image")
            .or_else(|| meta.get("twitter:image"))
            .cloned(),
    }
}
