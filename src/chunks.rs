use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::harness::Harness;
use crate::paths;

pub mod tags {
    //! Durable, searchable session topic tags a summary carries — the
    //! axis a human filters on ("show me all mobile work", "all design
    //! sessions"). Grounded in 3000 commits across the user's repos: work-TYPE
    //! is a poor filter axis (44% of commits are `fix`), so the vocab is
    //! domain/surface-first plus a few high-signal work-natures, and
    //! deliberately excludes generic fix/feat/chore (they would tag ~everything
    //! and filter nothing).

    // Domain / surface — where the work lives.
    pub const MOBILE: &str = "mobile";
    pub const DESKTOP: &str = "desktop";
    pub const WEB: &str = "web";
    pub const DATA: &str = "data";
    pub const INFRA: &str = "infra";
    pub const DESIGN: &str = "design";
    pub const AUTH: &str = "auth";
    pub const TERMINAL: &str = "terminal";
    // Nature of the work — only the high-signal ones worth filtering on.
    pub const PERF: &str = "perf";
    pub const REFACTOR: &str = "refactor";
    pub const TEST: &str = "test";
    pub const DOCS: &str = "docs";
    pub const RELEASE: &str = "release";
    pub const BUILD: &str = "build";

    /// Fold one model-emitted tag to a canonical vocab value, or "" when it
    /// matches nothing. Small models phrase a topic many ways
    /// ("ios"/"iphone"→mobile, "zero"/"sync"→data) — map the synonyms so search
    /// stays consistent instead of fragmenting across spellings.
    pub fn normalize(raw: &str) -> String {
        let key: String = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
            .collect();
        let key = key.split_whitespace().collect::<Vec<_>>().join("_");
        match key.as_str() {
            "mobile" | "ios" | "iphone" | "ipad" | "android" | "mobileapp" | "mobile_app"
            | "react_native" | "reactnative" | "expo" | "app" => MOBILE.to_string(),
            "desktop" | "gpui" | "native_shell" | "nativeshell" | "rngpui" | "metal" | "macos"
            | "mac" | "native" => DESKTOP.to_string(),
            "web" | "website" | "site" | "browser" | "dom" | "www" | "landing" | "marketing" => {
                WEB.to_string()
            }
            "data" | "database" | "db" | "zero" | "sync" | "federation" | "orez" | "sql"
            | "replication" | "schema" => DATA.to_string(),
            "infra" | "ci" | "cd" | "cicd" | "deploy" | "deployment" | "launch" | "runner"
            | "factory" | "ops" | "cloudflare" | "cf" | "railway" | "vercel" | "pipeline" => {
                INFRA.to_string()
            }
            "design" | "ui" | "ux" | "style" | "styling" | "theme" | "layout" | "visual"
            | "sheet" | "animation" | "css" => DESIGN.to_string(),
            "auth" | "authentication" | "authorization" | "security" | "login" | "oauth"
            | "token" | "permission" | "permissions" => AUTH.to_string(),
            "terminal" | "pty" | "tty" | "vt100" | "vt" | "emulator" | "shell" | "console" => {
                TERMINAL.to_string()
            }
            "perf" | "performance" | "optimization" | "optimize" | "speed" | "latency" | "fps"
            | "throughput" => PERF.to_string(),
            "refactor" | "refactoring" | "cleanup" | "dry" | "restructure" | "rewrite" | "tidy"
            | "dedupe" => REFACTOR.to_string(),
            "test" | "tests" | "testing" | "spec" | "qa" | "coverage" | "detox" | "e2e" => {
                TEST.to_string()
            }
            "docs" | "doc" | "documentation" | "readme" | "plans" | "plan" | "notes" | "guide" => {
                DOCS.to_string()
            }
            "release" | "publish" | "version" | "bump" | "canary" | "testflight" | "changelog"
            | "ship" => RELEASE.to_string(),
            "build" | "bundling" | "bundle" | "deps" | "dependencies" | "dependency"
            | "upgrade" | "compiler" | "packaging" | "tooling" | "toolchain" => BUILD.to_string(),
            _ => String::new(),
        }
    }

    /// Normalize a model-emitted tag list to canonical vocab: fold each, drop
    /// non-matches and duplicates, preserve order, cap at 3 (a session is about
    /// a few things, not everything).
    pub fn normalize_list<I, S>(raw: I) -> Vec<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut out: Vec<String> = Vec::new();
        for item in raw {
            let tag = normalize(item.as_ref());
            if tag.is_empty() || out.contains(&tag) {
                continue;
            }
            out.push(tag);
            if out.len() >= 3 {
                break;
            }
        }
        out
    }
}

pub mod waiting {
    //! What a session is waiting on, when its `status` is `watching` or
    //! `blocked` — the qualifier that turns "why isn't this moving?" into an
    //! answer at a glance ("watching · ci", "blocked · user"). Momentary, not
    //! durable: only meaningful paired with a fresh status, so it travels with
    //! `status` and is never carried forward on its own.
    pub const USER: &str = "user";
    pub const CI: &str = "ci";
    pub const AGENT: &str = "agent";
    pub const EXTERNAL: &str = "external";

    /// Fold a model-emitted waiting-on value to a canonical value, or "" when
    /// it matches nothing / the session is not actually waiting.
    pub fn normalize(raw: &str) -> String {
        let key: String = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
            .collect();
        let key = key.split_whitespace().collect::<Vec<_>>().join("_");
        match key.as_str() {
            "user" | "you" | "human" | "owner" | "me" | "reply" | "answer" | "confirmation"
            | "decision" | "input" => USER.to_string(),
            "ci" | "build" | "tests" | "test" | "pipeline" | "github" | "actions" | "workflow"
            | "checks" => CI.to_string(),
            "agent" | "worker" | "subagent" | "coordinator" | "peer" | "another_agent"
            | "helper" | "reviewer" => AGENT.to_string(),
            "external" | "api" | "service" | "deploy" | "deployment" | "network" | "remote"
            | "upstream" | "third_party" | "server" => EXTERNAL.to_string(),
            _ => String::new(),
        }
    }
}

/// Fold a caller's requested `--tag` values to the canonical vocab so `--tag
/// ios` matches a session tagged `mobile`. An unrecognized tag is kept
/// lowercased (so it matches nothing rather than silently disabling the
/// filter), deduped, order preserved. Shared by `list` and `search`.
pub fn normalize_tag_filter(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in raw {
        let folded = tags::normalize(value);
        let tag = if folded.is_empty() {
            value.trim().to_ascii_lowercase()
        } else {
            folded
        };
        if !tag.is_empty() && !out.contains(&tag) {
            out.push(tag);
        }
    }
    out
}

/// Fold a requested `--waiting-on` value to the canonical vocab, keeping an
/// unrecognized value lowercased so it matches nothing. Shared by `list`/`search`.
pub fn normalize_waiting_filter(raw: Option<&str>) -> Option<String> {
    let value = raw?.trim();
    if value.is_empty() {
        return None;
    }
    let folded = waiting::normalize(value);
    Some(if folded.is_empty() {
        value.to_ascii_lowercase()
    } else {
        folded
    })
}

/// Whether a summary preview satisfies the (already-normalized) tag /
/// waiting-on filters. Tags are ANY-match (a session tagged `mobile` OR
/// `design` matches `--tag mobile --tag data`); waiting-on is exact. An absent
/// preview matches only the empty filter.
pub fn preview_matches_filter(
    preview: Option<&SummaryPreview>,
    want_tags: &[String],
    want_waiting: Option<&str>,
) -> bool {
    let empty: Vec<String> = Vec::new();
    let (tags, waiting) = preview
        .map(|preview| (&preview.tags, preview.waiting_on.as_str()))
        .unwrap_or((&empty, ""));
    if !want_tags.is_empty() && !want_tags.iter().any(|want| tags.contains(want)) {
        return false;
    }
    if let Some(target) = want_waiting
        && waiting != target
    {
        return false;
    }
    true
}

/// Where a summary segment was drawn from — lets a client tap a
/// summary sentence and expand it back to its source. Best-effort: a
/// segment may carry no source (it still renders, just isn't
/// tappable). See `remote.md` §6.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SegmentSource {
    /// A line range in the session's rendered+filtered transcript,
    /// absolute and 1-based. Resolve via `GET /api/sessions/<id>/source`.
    Transcript { from_line: u64, to_line: u64 },
    /// A seq range in the session's `activity.*` event stream.
    Activity { from_seq: u64, to_seq: u64 },
    /// A manual summary update (e.g. ticker update or probe).
    Manual {
        #[serde(default)]
        from_line: u64,
        #[serde(default)]
        to_line: u64,
    },
}

/// One unit of a segmented summary chunk: a piece of markdown plus an
/// optional pointer back to the source range it was drawn from.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Segment {
    pub md: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SegmentSource>,
}

impl Segment {
    /// The flat-markdown join of an ordered segment list — the value
    /// that backs `SummaryChunk::body`.
    pub fn join_body(segments: &[Segment]) -> String {
        segments
            .iter()
            .map(|s| s.md.trim_end())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Render a raw PTY byte slice into clean, filtered, deduped lines — the
/// one canonical transcript-cleaning pipeline, shared by the summarizer
/// and the `/api/sessions/<id>/source` expansion endpoint so a chunk's
/// line numbers resolve identically wherever they are read.
pub fn clean_transcript(bytes: &[u8], harness: Harness) -> Vec<String> {
    let rendered = crate::terminal_engine::render_inferred(bytes);
    let rows = rendered.all_rows();
    let filtered = crate::harness_filter::filter_rows(harness, &rows);
    crate::terminal_engine::dedupe(&filtered)
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SummaryChunk {
    pub seq: u64,
    pub ts_ms: u64,
    /// PTY transcript offset the worker had reached when this chunk was
    /// produced. Lets a consumer correlate a chunk to bytes of source.
    pub since_pty_offset: u64,
    pub until_pty_offset: u64,
    /// raw event-log range this condensed chunk advances over. `event_seq`
    /// is the 1-based `events.jsonl` row index used by WS replay and
    /// `/source?kind=activity`. when `since_event_seq > until_event_seq`,
    /// the chunk advances over no new raw rows and keeps the cursor at
    /// `until_event_seq`.
    #[serde(default)]
    pub since_event_seq: u64,
    #[serde(default)]
    pub until_event_seq: u64,
    /// High-fidelity markdown body — the main payload a downstream
    /// consumer (review agent, UI) should read. Empty for legacy chunks
    /// produced before this field existed; renderer falls back to the
    /// bullet fields in that case.
    #[serde(default)]
    pub body: String,
    /// Ordered segments of this summary, each optionally linked back to
    /// the source range it was drawn from (`remote.md` §6). `body` is
    /// the flat join of these. Empty for chunks produced before this
    /// field existed — clients fall back to `body`.
    #[serde(default)]
    pub segments: Vec<Segment>,
    /// How this chunk was produced. `passthrough` means the cleaned PTY
    /// text was written directly (cheap, deterministic, no LLM call);
    /// `model` means a summarizer model compressed it.
    #[serde(default = "default_source")]
    pub source: String,
    /// Legacy bullet fields. Still parsed for back-compat with older
    /// chunks; new chunks should populate `body` instead.
    #[serde(default)]
    pub current_state: Vec<String>,
    #[serde(default)]
    pub new_activity: Vec<String>,
    /// One-line headline, derived. Useful for listing UIs. STABLE across
    /// chunks — it's the durable session-work title used for the session
    /// tab/list, not "what's new in this post".
    #[serde(default)]
    pub headline: String,
    /// Compact generated slug for dense overview/list rows. New model chunks
    /// carry this explicitly; legacy chunks derive it from `headline` at preview
    /// time.
    #[serde(default)]
    pub slug: String,
    /// One-line "what's NEW in THIS post" — distinct from the durable
    /// `headline`. A feed showing one post per chunk reads as N distinct
    /// titles instead of N copies of the stable session title. Empty for
    /// legacy chunks; renderers fall back to `headline`.
    #[serde(default)]
    pub delta_title: String,
    /// How many near-identical monitor-loop posts this chunk has absorbed
    /// (heartbeat coalescing). `0` means a normal single post; `>0` means
    /// this chunk's `ts_ms`/offsets were bumped in place this many times
    /// instead of appending a fresh near-duplicate.
    #[serde(default)]
    pub repeat_count: u32,
    /// Optional free-form notes from the model (e.g. blocked-on, questions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Ready-to-tap quick replies the summarizer proposes when the worker's
    /// latest output invites a short user response (a question, a decision, a
    /// confirmation). Phrased as the USER replying to the worker. 2-6 short
    /// options; empty when no response is warranted. NEVER rendered into the
    /// summary body/markdown, this is UI-only, so `tm show summary` and any
    /// agent reading the rolling summary never see it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_replies: Vec<String>,
    /// Semantic session posture the summarizer judged for this turn — one of
    /// the `status::*` canonical values. Drives the overview "needs you" signal.
    /// Empty for passthrough/legacy chunks (posture unknown). See `status`.
    #[serde(default)]
    pub status: String,
    /// The summarizer's confidence in `status`, 0.0..=1.0. 0 when unknown.
    #[serde(default)]
    pub status_confidence: f32,
    /// Durable, searchable topic tags for this session — canonical `tags::*`
    /// values, up to 3, the axis a human filters on. Empty for
    /// passthrough/legacy chunks; carried forward at preview time.
    #[serde(default)]
    pub tags: Vec<String>,
    /// When `status` is `watching`/`blocked`, what the session is waiting on
    /// (a canonical `waiting::*` value, else ""). Qualifies the posture for
    /// scanning; momentary, so it travels with `status`, never alone.
    #[serde(default)]
    pub waiting_on: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, utoipa::ToSchema)]
pub struct SummaryPreview {
    pub seq: u64,
    pub ts_ms: u64,
    pub headline: String,
    /// Compact generated slug for dense overview/list rows.
    #[serde(default)]
    pub slug: String,
    /// "What's NEW in this latest post" — distinct from the durable, title-like
    /// `headline` (which a remote board would otherwise just echo as the title).
    /// Empty for legacy chunks that predate the field.
    #[serde(default)]
    pub delta_title: String,
    /// A bounded preview of the latest summary's CONTENT (the rolling-summary
    /// body), so a remote board/overview can show what each session is actually
    /// doing — not only its title. Capped so a many-session list stays small.
    #[serde(default)]
    pub body: String,
    /// Ready-to-tap quick replies from the latest chunk (see
    /// `SummaryChunk::suggested_replies`). Drives the mobile composer's
    /// quick-reply chip bar; empty when the latest post invites no response.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_replies: Vec<String>,
    /// Semantic session posture the summarizer judged for the latest turn (one
    /// of `status::*`, or "" when unknown). Drives the overview attention signal.
    #[serde(default)]
    pub status: String,
    /// Confidence in `status`, 0.0..=1.0. 0 when unknown.
    #[serde(default)]
    pub status_confidence: f32,
    /// Durable topic tags for this session (canonical `tags::*`, up to 3),
    /// carried forward from the most recent chunk that set them. Drives CLI
    /// `list --tag` search.
    #[serde(default)]
    pub tags: Vec<String>,
    /// What the session is waiting on when `status` is `watching`/`blocked`
    /// (canonical `waiting::*`, else ""). Carried together with `status`.
    #[serde(default)]
    pub waiting_on: String,
}

impl SummaryPreview {
    pub fn from_chunk(chunk: &SummaryChunk) -> Self {
        let headline = preview_headline(chunk);
        SummaryPreview {
            seq: chunk.seq,
            ts_ms: chunk.ts_ms,
            slug: preview_slug(chunk, &headline),
            headline,
            delta_title: chunk.delta_title.trim().to_string(),
            body: preview_body(chunk),
            suggested_replies: chunk.suggested_replies.clone(),
            status: chunk.status.clone(),
            status_confidence: chunk.status_confidence,
            tags: chunk.tags.clone(),
            waiting_on: chunk.waiting_on.clone(),
        }
    }
}

fn preview_slug(chunk: &SummaryChunk, headline: &str) -> String {
    let explicit = chunk.slug.trim();
    if !explicit.is_empty()
        && let Some(slug) = crate::title::session_slug_from_title(explicit)
    {
        return slug;
    }
    crate::title::session_slug_from_title(headline).unwrap_or_default()
}

/// A bounded, header-stripped preview of a chunk's rendered content — the first
/// few meaningful lines of the rolling summary, for an overview card. Capped by
/// both line count and total length so a 40-session `/api/sessions` response
/// can't balloon.
fn preview_body(chunk: &SummaryChunk) -> String {
    const MAX_LINES: usize = 8;
    const MAX_CHARS: usize = 600;
    let rendered = chunk.render_markdown();
    let mut out = String::new();
    let mut lines = 0;
    for line in rendered.lines() {
        let trimmed = line.trim();
        // skip blanks and markdown section headers ("## current state") — keep
        // only the substantive content lines.
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if lines >= MAX_LINES || out.len() + trimmed.len() > MAX_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(trimmed);
        lines += 1;
    }
    out
}

fn default_source() -> String {
    "model".to_string()
}

impl SummaryChunk {
    /// Render this chunk for the `tm show summary` view. Prefers the
    /// new markdown `body` field; falls back to the legacy bullet
    /// shape for older chunks that don't have one.
    pub fn render_markdown(&self) -> String {
        if !self.body.trim().is_empty() {
            let mut s = self.body.trim_end().to_string();
            s.push('\n');
            return s;
        }
        let mut out = String::new();
        if !self.current_state.is_empty() {
            out.push_str("## current state\n");
            for b in &self.current_state {
                out.push_str(&format!("- {}\n", b));
            }
        }
        if !self.new_activity.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("## new activity\n");
            for b in &self.new_activity {
                out.push_str(&format!("- {}\n", b));
            }
        }
        if let Some(notes) = &self.notes {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("## notes\n");
            out.push_str(notes.trim());
            out.push('\n');
        }
        out
    }
}

/// Normalize a chunk body for heartbeat-repeat detection: lowercase, drop
/// digits (counters, elapsed seconds, percentages), collapse all runs of
/// non-alphanumerics to a single space. Two monitor-loop posts that differ
/// only by an advancing counter ("waited 12s" vs "waited 47s") normalize to
/// the same string.
fn normalize_for_repeat(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut prev_space = false;
    for ch in body.chars() {
        if ch.is_ascii_digit() {
            // a digit is counter/timestamp noise — treat as a separator so
            // "12s" and "47s" both collapse to "s".
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// True when `new_body` is a monitor-loop repeat of `prev_body` — the same
/// recurring status that only advanced a counter/timestamp. Conservative:
/// requires a non-trivial normalized body (so two empties don't coalesce) and
/// exact normalized equality (a new fact changes words, not just digits).
pub fn is_heartbeat_repeat(prev_body: &str, new_body: &str) -> bool {
    let a = normalize_for_repeat(prev_body);
    if a.is_empty() {
        return false;
    }
    a == normalize_for_repeat(new_body)
}

/// Append `chunk` to the log, OR — when it's a monitor-loop heartbeat repeat
/// of the immediately-preceding chunk — bump that previous chunk in place
/// (advance its cursors/ts, increment `repeat_count`) instead of writing a
/// near-identical new post. The single append path shared by both summarizer
/// implementations. Returns the chunk that now sits at the tail (the appended
/// one, or the bumped previous one) so the caller can emit the right event.
pub fn append_or_coalesce(log: &ChunkLog, chunk: &SummaryChunk) -> Result<SummaryChunk> {
    let prev = log.read_tail(1)?.pop();
    if let Some(prev) = prev
        && is_heartbeat_repeat(&prev.body, &chunk.body)
    {
        let mut merged = prev.clone();
        merged.ts_ms = chunk.ts_ms;
        merged.until_pty_offset = chunk.until_pty_offset.max(prev.until_pty_offset);
        merged.until_event_seq = chunk.until_event_seq.max(prev.until_event_seq);
        merged.repeat_count = prev.repeat_count.saturating_add(1);
        // Keep the freshest quick replies: the newest post reflects the current
        // fork the user is looking at, even when the body coalesced as a repeat.
        merged.suggested_replies = chunk.suggested_replies.clone();
        // Same for posture — a coalesced heartbeat should report the latest
        // status (e.g. a monitor loop that flips watching→done), not the stale
        // one from the first post in the run. waiting_on travels with status.
        merged.status = chunk.status.clone();
        merged.status_confidence = chunk.status_confidence;
        merged.waiting_on = chunk.waiting_on.clone();
        // Tags are durable — refresh from the newest post, but never blank them
        // (a coalesced repaint that emitted no tags should keep the prior set).
        if !chunk.tags.is_empty() {
            merged.tags = chunk.tags.clone();
        }
        log.rewrite_last(&merged)?;
        return Ok(merged);
    }
    log.append(chunk)?;
    Ok(chunk.clone())
}

/// One sidecar write for a session: a new title, a summary post, or both. A
/// title replaces only the one derived from the first prompt.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionNotesWrite {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<SummaryPost>,
    /// the last event the summary covers, the `through_seq` of the transcript
    /// read it came from. 0 keeps the previous cursor.
    #[serde(default)]
    pub through_seq: u64,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SummaryPost {
    pub headline: String,
    #[serde(default)]
    pub body: String,
    /// folded onto the canonical topic tags that search filters on.
    #[serde(default)]
    pub topics: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionNotesWritten {
    pub title: Option<String>,
    pub chunk: Option<SummaryChunk>,
}

const HEADLINE_MAX_CHARS: usize = 120;

/// Write a sidecar's title and summary into the stores `tm list`, `tm show
/// summary`, search and the app already read.
pub fn write_session_notes(
    record: &crate::session::SessionRecord,
    write: SessionNotesWrite,
) -> Result<SessionNotesWritten> {
    let title = match write.title.as_deref() {
        Some(raw) => Some(
            crate::title::generated_title_capped(raw, 80)
                .context("title is empty after cleanup")?,
        ),
        None => None,
    };
    let post = match write.summary {
        Some(post) => {
            let headline = crate::title::generated_title_capped(&post.headline, HEADLINE_MAX_CHARS)
                .context("summary headline is empty after cleanup")?;
            Some((headline, post))
        }
        None => None,
    };
    if title.is_none() && post.is_none() {
        bail!("write needs a title or a summary");
    }
    let title = match title {
        Some(title) => crate::session::replace_prompt_title(record, title)?,
        None => None,
    };
    let Some((headline, post)) = post else {
        return Ok(SessionNotesWritten { title, chunk: None });
    };
    let log = ChunkLog::open(chunks_path(&record.scope, &record.id)?)?;
    let prev = log.read_tail(1)?.pop();
    let prev_until = prev.as_ref().map_or(0, |chunk| chunk.until_event_seq);
    let chunk = SummaryChunk {
        seq: log.next_seq()?,
        ts_ms: crate::events::now_ms(),
        since_pty_offset: 0,
        until_pty_offset: 0,
        since_event_seq: prev_until + 1,
        until_event_seq: write.through_seq.max(prev_until),
        body: post.body.trim().to_string(),
        segments: Vec::new(),
        source: "sidecar".to_string(),
        current_state: Vec::new(),
        new_activity: Vec::new(),
        headline,
        slug: String::new(),
        delta_title: String::new(),
        repeat_count: 0,
        notes: None,
        suggested_replies: Vec::new(),
        status: String::new(),
        status_confidence: 0.0,
        tags: tags::normalize_list(&post.topics),
        waiting_on: String::new(),
    };
    let chunk = append_or_coalesce(&log, &chunk)?;
    write_markdown_mirror(record, &log)?;
    crate::events::EventLog::create(record.events_path.clone())?.write(
        &crate::events::Event::Summary {
            ts_ms: chunk.ts_ms,
            path: log.path().display().to_string(),
        },
    )?;
    Ok(SessionNotesWritten {
        title,
        chunk: Some(chunk),
    })
}

fn write_markdown_mirror(record: &crate::session::SessionRecord, log: &ChunkLog) -> Result<()> {
    let all = log.read_all()?;
    let Some(latest) = all.last() else {
        return Ok(());
    };
    let mut md = format!("# Team Machine summary: {}\n\n", record.id);
    md.push_str(&latest.render_markdown());
    md.push_str("\n---\n## history\n");
    for chunk in all.iter().rev() {
        md.push_str(&format!("- [#{:04}] {}\n", chunk.seq, chunk.headline));
    }
    if let Some(parent) = record.summary_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = record.summary_path.with_extension("md.tmp");
    std::fs::write(&tmp, md.as_bytes())?;
    std::fs::rename(&tmp, &record.summary_path)?;
    Ok(())
}

pub fn chunks_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    Ok(chunks_path_from_summary_path(&paths::summary_path(
        scope, session_id,
    )?))
}

pub fn chunks_path_read_only(scope: &str, session_id: &str) -> Result<PathBuf> {
    paths::validate_scope(scope)?;
    paths::validate_session_id(session_id)?;
    Ok(chunks_path_from_summary_path(
        &paths::state_dir()?
            .join("scopes")
            .join(scope)
            .join("summaries")
            .join(format!("{session_id}.md")),
    ))
}

pub fn chunks_path_from_summary_path(summary_path: &Path) -> PathBuf {
    summary_path.with_extension("summaries.jsonl")
}

pub fn latest_preview(scope: &str, session_id: &str) -> Result<Option<SummaryPreview>> {
    let path = chunks_path(scope, session_id)?;
    latest_preview_at(&path)
}

pub fn latest_preview_read_only(scope: &str, session_id: &str) -> Result<Option<SummaryPreview>> {
    let path = chunks_path_read_only(scope, session_id)?;
    latest_preview_at(&path)
}

fn latest_preview_at(path: &Path) -> Result<Option<SummaryPreview>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let len = file.metadata()?.len();
    let mut end = len;
    let mut suffix = Vec::new();
    const CHUNK: u64 = 64 * 1024;
    // The preview is the newest chunk with a real headline. Its posture
    // (`status` + `waiting_on`) and `tags`, though, may be empty on a
    // passthrough/interim chunk — the summarizer only judges them at a turn
    // boundary. So we CARRY the most recent real values forward instead of
    // blanking the overview every time a short line scrolls by. Posture and
    // waiting_on travel together (waiting_on only qualifies a fresh status);
    // tags are durable and carried independently. `base` is the headline
    // chunk; keep scanning older chunks only until both are filled.
    let mut base: Option<SummaryPreview> = None;
    while end > 0 {
        let start = end.saturating_sub(CHUNK);
        file.seek(SeekFrom::Start(start))?;
        let mut chunk = vec![0; (end - start) as usize];
        file.read_exact(&mut chunk)?;
        chunk.extend_from_slice(&suffix);
        suffix = chunk;
        end = start;

        let parse_start = if start == 0 {
            0
        } else {
            match suffix.iter().position(|byte| *byte == b'\n') {
                Some(pos) => pos + 1,
                None => continue,
            }
        };
        let text = String::from_utf8_lossy(&suffix[parse_start..]);
        for chunk in text
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<SummaryChunk>(line).ok())
        {
            match &mut base {
                None => {
                    let preview = SummaryPreview::from_chunk(&chunk);
                    if preview.headline.trim().is_empty() {
                        continue;
                    }
                    base = Some(preview);
                }
                Some(base) => {
                    // Fill the base's missing posture from the newest older
                    // chunk that has one — status, confidence, and the
                    // waiting_on that qualifies it travel together.
                    if base.status.trim().is_empty() && !chunk.status.trim().is_empty() {
                        base.status = chunk.status.clone();
                        base.status_confidence = chunk.status_confidence;
                        base.waiting_on = chunk.waiting_on.clone();
                    }
                    // Fill missing tags independently — they're durable.
                    if base.tags.is_empty() && !chunk.tags.is_empty() {
                        base.tags = chunk.tags.clone();
                    }
                }
            }
            if base.as_ref().is_some_and(carry_settled) {
                return Ok(base.take());
            }
        }
    }
    // Ran out of history without filling everything — return the base headline
    // chunk with whatever posture/tags we did carry (missing ones stay empty).
    Ok(base)
}

/// The preview has carried everything it can: both a posture (`status`) and
/// topic `tags`. `waiting_on` rides with `status`, so it needs no separate
/// check. A session that legitimately never emitted tags never settles and
/// falls through to the end-of-history return, which is correct.
fn carry_settled(preview: &SummaryPreview) -> bool {
    !preview.status.trim().is_empty() && !preview.tags.is_empty()
}

fn preview_headline(chunk: &SummaryChunk) -> String {
    if let Some(line) = valid_preview_line(chunk.headline.trim()) {
        return line.to_string();
    }
    if let Some(line) = first_nonempty_line(&chunk.body)
        && let Some(line) = valid_preview_line(line)
    {
        return line.to_string();
    }
    for segment in &chunk.segments {
        if let Some(line) = first_nonempty_line(&segment.md)
            && let Some(line) = valid_preview_line(line)
        {
            return line.to_string();
        }
    }
    if let Some(line) = chunk.new_activity.iter().find_map(|line| {
        let trimmed = line.trim();
        valid_preview_line(trimmed)
    }) {
        return line.to_string();
    }
    if let Some(line) = chunk.current_state.iter().find_map(|line| {
        let trimmed = line.trim();
        valid_preview_line(trimmed)
    }) {
        return line.to_string();
    }
    if let Some(notes) = &chunk.notes
        && let Some(line) = first_nonempty_line(notes)
        && let Some(line) = valid_preview_line(line)
    {
        return line.to_string();
    }
    let rendered = chunk.render_markdown();
    rendered
        .lines()
        .map(str::trim)
        .find_map(|line| {
            if line.starts_with('#') {
                None
            } else {
                valid_preview_line(line)
            }
        })
        .or_else(|| rendered.lines().map(str::trim).find_map(valid_preview_line))
        .unwrap_or("")
        .to_string()
}

fn first_nonempty_line(value: &str) -> Option<&str> {
    value.lines().map(str::trim).find(|line| !line.is_empty())
}

fn valid_preview_line(line: &str) -> Option<&str> {
    let line = line.trim();
    if line.is_empty() || is_bad_preview_headline(line) {
        None
    } else {
        Some(line)
    }
}

fn is_bad_preview_headline(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "(ready)"
            | "(no notable activity)"
            | "summarize"
            | "yes, i trust this folder ✔"
            | "yes, i trust this folder"
    ) {
        return true;
    }
    if is_placeholder_only(line) {
        return true;
    }
    lower.contains("claude code v")
        || lower.contains("/model to switch")
        || crate::harness_filter::is_usage_limit_banner(line)
        || lower.contains("ctrl+g to edit")
        || lower == "openai codex"
        || lower.contains("opencode includes free models")
        || lower.contains("ctrl+p commands")
}

fn is_placeholder_only(value: &str) -> bool {
    let mut saw = false;
    for ch in value.chars() {
        if ch.is_whitespace() || ch.is_control() {
            continue;
        }
        if matches!(
            ch,
            '.' | '…'
                | '⋯'
                | '⋮'
                | '︙'
                | '⁝'
                | '•'
                | '·'
                | '∙'
                | '⋅'
                | '⠇'
                | '┃'
                | '|'
                | '*'
                | '_'
                | '-'
                | '–'
                | '—'
                | '▎'
                | '▐'
                | '▛'
                | '█'
                | '▜'
                | '▌'
                | '╹'
                | '▀'
                | '▣'
                | '⬖'
        ) {
            saw = true;
            continue;
        }
        return false;
    }
    saw
}

#[derive(Clone)]
pub struct ChunkLog {
    path: PathBuf,
}

impl ChunkLog {
    pub fn open(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        // touch
        let _ = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        Ok(ChunkLog { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn next_seq(&self) -> Result<u64> {
        let last = self.read_tail(1)?.pop().map_or(0, |chunk| chunk.seq);
        Ok(last + 1)
    }

    pub fn append(&self, chunk: &SummaryChunk) -> Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        let line = serde_json::to_string(chunk).context("serialize chunk")?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        Ok(())
    }

    /// Replace the last chunk in the log with `chunk`. Used by heartbeat
    /// coalescing to bump a recurring monitor-loop post in place instead of
    /// appending a near-identical new one. The file is small, so we read all,
    /// swap the last, and rewrite atomically via a temp file.
    pub fn rewrite_last(&self, chunk: &SummaryChunk) -> Result<()> {
        let mut all = self.read_all()?;
        if all.is_empty() {
            return self.append(chunk);
        }
        *all.last_mut().expect("non-empty") = chunk.clone();
        let mut body = String::new();
        for c in &all {
            body.push_str(&serde_json::to_string(c).context("serialize chunk")?);
            body.push('\n');
        }
        let tmp = self.path.with_extension("summaries.tmp");
        std::fs::write(&tmp, body.as_bytes())
            .with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("rename into {}", self.path.display()))?;
        Ok(())
    }

    pub fn read_all(&self) -> Result<Vec<SummaryChunk>> {
        Self::read_all_at(&self.path)
    }

    /// Read every chunk without touching the filesystem: no parent-dir
    /// creation, no empty-file creation. Repair and search passes inspect
    /// state they must not mutate; only the writer path uses [`Self::open`].
    pub fn read_all_at(path: &Path) -> Result<Vec<SummaryChunk>> {
        let file = match File::open(path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => bail!("open {}: {err}", path.display()),
        };
        let mut out = Vec::new();
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            // Be lenient: skip malformed lines rather than refuse to load.
            match serde_json::from_str::<SummaryChunk>(&line) {
                Ok(chunk) => out.push(chunk),
                Err(err) => {
                    eprintln!(
                        "Team Machine: dropping malformed chunk line in {}: {err}",
                        path.display()
                    );
                }
            }
        }
        Ok(out)
    }

    /// Read at most the newest `limit` valid JSONL records without scanning an
    /// unbounded history prefix. Summary projection is a bounded UI cache, so
    /// its I/O must be bounded by the rows it retains too.
    pub fn read_tail(&self, limit: usize) -> Result<Vec<SummaryChunk>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => bail!("open {}: {err}", self.path.display()),
        };
        let mut end = file.metadata()?.len();
        let mut suffix = Vec::new();
        const READ_CHUNK: u64 = 64 * 1024;

        loop {
            let start = end.saturating_sub(READ_CHUNK);
            file.seek(SeekFrom::Start(start))?;
            let mut bytes = vec![0; (end - start) as usize];
            file.read_exact(&mut bytes)?;
            bytes.extend_from_slice(&suffix);
            suffix = bytes;

            let parse_start = if start == 0 {
                0
            } else {
                match suffix.iter().position(|byte| *byte == b'\n') {
                    Some(position) => position + 1,
                    None => {
                        end = start;
                        continue;
                    }
                }
            };
            let mut parsed = String::from_utf8_lossy(&suffix[parse_start..])
                .lines()
                .rev()
                .filter_map(|line| serde_json::from_str::<SummaryChunk>(line).ok())
                .take(limit)
                .collect::<Vec<_>>();
            if parsed.len() == limit || start == 0 {
                parsed.reverse();
                return Ok(parsed);
            }
            end = start;
        }
    }

    pub fn read_since_event_seq(&self, last_event_seq: u64) -> Result<Vec<SummaryChunk>> {
        Ok(self
            .read_all()?
            .into_iter()
            .filter(|chunk| {
                if chunk.since_event_seq == 0 && chunk.until_event_seq == 0 {
                    last_event_seq == 0
                } else {
                    chunk.until_event_seq > last_event_seq
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_store_preserves_paths_and_reads_legacy_and_recent_segments() {
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let log = ChunkLog::open(dir.path().join("tail.jsonl")).expect("chunk log");
            let chunk = |seq, body: String| SummaryChunk {
                seq,
                ts_ms: seq,
                since_pty_offset: 0,
                until_pty_offset: seq,
                since_event_seq: 0,
                until_event_seq: seq,
                body,
                segments: Vec::new(),
                source: "model".into(),
                current_state: Vec::new(),
                new_activity: Vec::new(),
                slug: format!("chunk-{seq}"),
                headline: format!("chunk {seq}"),
                delta_title: String::new(),
                repeat_count: 0,
                notes: None,
                suggested_replies: Vec::new(),
                status: String::new(),
                status_confidence: 0.0,
                tags: Vec::new(),
                waiting_on: String::new(),
            };
            log.append(&chunk(1, "old ".repeat(40_000)))
                .expect("large prefix");
            log.append(&chunk(2, "second".into())).expect("second");
            log.append(&chunk(3, "third".into())).expect("third");

            assert_eq!(
                log.read_tail(2)
                    .expect("bounded tail")
                    .into_iter()
                    .map(|chunk| chunk.seq)
                    .collect::<Vec<_>>(),
                vec![2, 3],
            );
            assert!(log.read_tail(0).expect("empty tail").is_empty());
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let path = chunks_path("scope", "ab-preview").expect("chunks path");
            let log = ChunkLog::open(path).expect("chunk log");

            log.append(&SummaryChunk {
                seq: 1,
                ts_ms: 11,
                since_pty_offset: 0,
                until_pty_offset: 0,
                since_event_seq: 1,
                until_event_seq: 1,
                body: String::new(),
                segments: Vec::new(),
                source: "model".into(),
                current_state: vec![],
                new_activity: vec![],
                slug: "first-summary".into(),
                headline: "first".into(),
                delta_title: String::new(),
                repeat_count: 0,
                notes: None,
                suggested_replies: Vec::new(),
                status: String::new(),
                status_confidence: 0.0,
                tags: Vec::new(),
                waiting_on: String::new(),
            })
            .expect("append first");
            log.append(&SummaryChunk {
                seq: 2,
                ts_ms: 22,
                since_pty_offset: 0,
                until_pty_offset: 0,
                since_event_seq: 2,
                until_event_seq: 2,
                body: "\nlatest body line\nmore detail\n".into(),
                segments: Vec::new(),
                source: "model".into(),
                current_state: vec![],
                new_activity: vec![],
                slug: String::new(),
                headline: "   ".into(),
                delta_title: String::new(),
                repeat_count: 0,
                notes: None,
                suggested_replies: Vec::new(),
                status: String::new(),
                status_confidence: 0.0,
                tags: Vec::new(),
                waiting_on: String::new(),
            })
            .expect("append second");

            let preview = latest_preview("scope", "ab-preview")
                .expect("preview")
                .expect("latest preview");
            assert_eq!(
                preview,
                SummaryPreview {
                    seq: 2,
                    ts_ms: 22,
                    headline: "latest body line".into(),
                    slug: "latest-body-line".into(),
                    delta_title: String::new(),
                    // the content preview now carries the rolling-summary body, not
                    // just the one-line headline.
                    body: "latest body line\nmore detail".into(),
                    suggested_replies: Vec::new(),
                    status: String::new(),
                    status_confidence: 0.0,
                    tags: Vec::new(),
                    waiting_on: String::new(),
                }
            );
            assert!(latest_preview("scope", "missing").unwrap().is_none());
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();

            assert!(chunks_path("scope", "ab-safe").is_ok());
            assert!(chunks_path("scope", "../escape").is_err());
        }

        {
            // A chunk JSON predating the `segments` field still deserializes.
            let legacy = r#"{"seq":1,"ts_ms":1,"since_pty_offset":0,"until_pty_offset":9,"body":"hi","headline":"h"}"#;
            let chunk: SummaryChunk = serde_json::from_str(legacy).unwrap();
            assert!(chunk.segments.is_empty());
            assert_eq!(chunk.since_event_seq, 0);
            assert_eq!(chunk.until_event_seq, 0);

            let with = SummaryChunk {
                seq: 2,
                ts_ms: 2,
                since_pty_offset: 0,
                until_pty_offset: 9,
                since_event_seq: 5,
                until_event_seq: 9,
                body: "a\n\nb".into(),
                segments: vec![
                    Segment {
                        md: "a".into(),
                        source: Some(SegmentSource::Transcript {
                            from_line: 1,
                            to_line: 3,
                        }),
                    },
                    Segment {
                        md: "b".into(),
                        source: Some(SegmentSource::Activity {
                            from_seq: 5,
                            to_seq: 7,
                        }),
                    },
                    Segment {
                        md: "c".into(),
                        source: Some(SegmentSource::Manual {
                            from_line: 1,
                            to_line: 1,
                        }),
                    },
                ],
                source: "model".into(),
                current_state: vec![],
                new_activity: vec![],
                slug: String::new(),
                headline: "h".into(),
                delta_title: String::new(),
                repeat_count: 0,
                notes: None,
                suggested_replies: Vec::new(),
                status: String::new(),
                status_confidence: 0.0,
                tags: Vec::new(),
                waiting_on: String::new(),
            };
            let back: SummaryChunk =
                serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
            assert_eq!(back.since_event_seq, 5);
            assert_eq!(back.until_event_seq, 9);
            assert_eq!(back.segments.len(), 3);
            assert_eq!(Segment::join_body(&back.segments), "a\n\nb\n\nc");
            assert!(matches!(
                back.segments[0].source,
                Some(SegmentSource::Transcript {
                    from_line: 1,
                    to_line: 3
                })
            ));
            assert!(matches!(
                back.segments[1].source,
                Some(SegmentSource::Activity {
                    from_seq: 5,
                    to_seq: 7
                })
            ));
            assert!(matches!(
                back.segments[2].source,
                Some(SegmentSource::Manual {
                    from_line: 1,
                    to_line: 1
                })
            ));
        }
    }
}
