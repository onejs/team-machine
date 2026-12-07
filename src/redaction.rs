use std::sync::OnceLock;

use regex::Regex;
use regex_automata::{
    Input, MatchKind, PatternSet,
    meta::{self, Cache},
    nfa::thompson::WhichCaptures,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

struct PatternSpec {
    kind: &'static str,
    regex: &'static str,
}

struct CompiledPatterns {
    set: SetMatcher,
    patterns: Vec<CompiledPattern>,
}

/// the pattern set with a fixed number of lazy DFA caches. the regex crate
/// keeps one cache per concurrent caller and never frees it, and each grows to
/// the limit below on token-like text (measured ~35 MB per thread), so the
/// daemon's response threads pinned gigabytes. callers share `SET_CACHES`
/// caches instead, taking a free one or waiting on their own slot.
struct SetMatcher {
    regex: meta::Regex,
    caches: Vec<std::sync::Mutex<(Cache, PatternSet)>>,
}

const SET_CACHES: usize = 4;

impl SetMatcher {
    fn new(patterns: &[&str]) -> Self {
        let regex = meta::Builder::new()
            .configure(
                meta::Config::new()
                    .nfa_size_limit(Some(10 << 20))
                    .hybrid_cache_capacity(32 << 20)
                    .match_kind(MatchKind::All)
                    .utf8_empty(true)
                    .which_captures(WhichCaptures::None),
            )
            .build_many(patterns)
            .expect("secret redaction RegexSet must compile");
        let pattern_len = regex.pattern_len();
        let caches = (0..SET_CACHES)
            .map(|_| std::sync::Mutex::new((regex.create_cache(), PatternSet::new(pattern_len))))
            .collect();
        Self { regex, caches }
    }

    fn with_cache<R>(&self, run: impl FnOnce(&meta::Regex, &mut Cache, &mut PatternSet) -> R) -> R {
        thread_local! {
            static HOME: usize = {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                std::thread::current().id().hash(&mut hasher);
                hasher.finish() as usize
            };
        }
        let home = HOME.with(|home| *home) % SET_CACHES;
        let mut slot = (0..SET_CACHES)
            .find_map(
                |offset| match self.caches[(home + offset) % SET_CACHES].try_lock() {
                    Ok(slot) => Some(slot),
                    Err(std::sync::TryLockError::Poisoned(error)) => Some(error.into_inner()),
                    Err(std::sync::TryLockError::WouldBlock) => None,
                },
            )
            .unwrap_or_else(|| {
                self.caches[home]
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            });
        let (cache, matched) = &mut *slot;
        run(&self.regex, cache, matched)
    }

    fn matches(&self, text: &str) -> PatternSet {
        self.with_cache(|regex, cache, _| {
            let mut matched = PatternSet::new(regex.pattern_len());
            regex.which_overlapping_matches_with(cache, &Input::new(text), &mut matched);
            matched
        })
    }

    fn matches_with(&self, cache: &mut Cache, text: &str) -> PatternSet {
        let mut matched = PatternSet::new(self.regex.pattern_len());
        self.regex
            .which_overlapping_matches_with(cache, &Input::new(text), &mut matched);
        matched
    }

    fn is_match_with(&self, cache: &mut Cache, matched: &mut PatternSet, text: &str) -> bool {
        if text.len() < MIN_PATTERN_LEN {
            return false;
        }
        matched.clear();
        self.regex
            .which_overlapping_matches_with(cache, &Input::new(text).earliest(true), matched);
        !matched.is_empty()
    }
}

/// shortest match across [`PATTERNS`] (`ya29.a` is 6 bytes); shorter strings
/// cannot match any pattern and skip the regex engine altogether.
const MIN_PATTERN_LEN: usize = 6;

struct CompiledPattern {
    kind: &'static str,
    regex: Regex,
}

// Ported from agentlogs' generated secret-patterns corpus:
// - exact high-signal provider prefixes are preserved directly;
// - connection strings, private-key headers, JWTs, bearer tokens, and
//   sensitive assignment shapes cover the generic corpus families;
// - the generated service-name-near-token rules are intentionally collapsed
//   into these provider/generic forms to avoid thousands of hot-path regexes;
// - no reference pattern in the corpus grep required lookaround/backrefs, so
//   there are no `SKIPPED (needs lookaround)` entries here.
// - every `\b` is ascii-only `(?-u:\b)`: unicode boundaries force the
//   PikeVM engine (~2 MB/s over the whole set), ascii ones run the lazy DFA
//   (~600 MB/s). ascii matches are a superset of unicode matches (a
//   non-ascii word char reads as a boundary), so this only ever redacts
//   MORE — the fail-closed direction for a secret scrubber. do not restore
//   bare `\b`: it costs ~40% of a core on a busy daemon.
const PATTERNS: &[PatternSpec] = &[
    PatternSpec {
        kind: "openai-project-key",
        regex: r"(?-u:\b)sk-proj-[A-Za-z0-9_-]{20,}(?-u:\b)",
    },
    PatternSpec {
        kind: "openai-api-key",
        regex: r"(?-u:\b)sk-[A-Za-z0-9]{20,}(?-u:\b)",
    },
    PatternSpec {
        kind: "anthropic-api-key",
        regex: r"(?-u:\b)sk-ant-[A-Za-z0-9_-]{20,}(?-u:\b)",
    },
    PatternSpec {
        kind: "cohere-api-key",
        regex: r"(?-u:\b)co-[A-Za-z0-9]{40,}(?-u:\b)",
    },
    PatternSpec {
        kind: "huggingface-token",
        regex: r"(?-u:\b)hf_[A-Za-z0-9]{34,}(?-u:\b)",
    },
    PatternSpec {
        kind: "replicate-token",
        regex: r"(?-u:\b)r8_[A-Za-z0-9]{40}(?-u:\b)",
    },
    PatternSpec {
        kind: "github-token",
        regex: r"(?-u:\b)github_pat_[0-9A-Za-z_]{20,}(?-u:\b)",
    },
    PatternSpec {
        kind: "github-token",
        regex: r"(?-u:\b)(?:ghp|gho|ghu|ghs)_[0-9A-Za-z]{36,255}(?-u:\b)",
    },
    PatternSpec {
        kind: "github-refresh-token",
        regex: r"(?-u:\b)ghr_[0-9A-Za-z]{76}(?-u:\b)",
    },
    PatternSpec {
        kind: "gitlab-token",
        regex: r"(?-u:\b)gl(?:pat|rt)-[A-Za-z0-9_=-]{16,}(?-u:\b)",
    },
    PatternSpec {
        kind: "aws-access-key",
        regex: r"(?-u:\b)(?:(?:A3T[A-Z0-9])|AKIA|ABIA|ACCA|AGPA|AIDA|AIPA|ANPA|ANVA|AROA|ASIA)[A-Z0-9]{16}(?-u:\b)",
    },
    PatternSpec {
        kind: "aws-appsync-key",
        regex: r"(?-u:\b)da2-[a-z0-9]{26}(?-u:\b)",
    },
    PatternSpec {
        kind: "alibaba-access-key",
        regex: r"(?-u:\b)LTAI[A-Za-z0-9]{17,21}(?-u:\b)",
    },
    PatternSpec {
        kind: "google-api-key",
        regex: r"(?-u:\b)AIza[0-9A-Za-z_-]{35}(?-u:\b)",
    },
    PatternSpec {
        kind: "google-oauth-token",
        regex: r"(?-u:\b)ya29\.[0-9A-Za-z_-]+(?-u:\b)",
    },
    PatternSpec {
        kind: "stripe-secret-key",
        regex: r"(?-u:\b)(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{24,34}(?-u:\b)",
    },
    PatternSpec {
        kind: "stripe-publishable-key",
        regex: r"(?-u:\b)pk_(?:live|test)_[0-9A-Za-z]{24,34}(?-u:\b)",
    },
    PatternSpec {
        kind: "meta-api-key",
        regex: r"(?-u:\b)LLM\|[A-Za-z0-9_.-]+\|[A-Za-z0-9_.-]+(?-u:\b)",
    },
    PatternSpec {
        kind: "slack-token",
        regex: r"(?-u:\b)xox[baprs]-[0-9A-Za-z-]{10,}(?-u:\b)",
    },
    PatternSpec {
        kind: "slack-webhook",
        regex: r"https://hooks\.slack\.com/services/[A-Za-z0-9_/-]{40,}",
    },
    PatternSpec {
        kind: "discord-bot-token",
        regex: r"(?-u:\b)[MN][A-Za-z0-9]{23}\.[A-Za-z0-9_-]{6}\.[A-Za-z0-9_-]{27}(?-u:\b)",
    },
    PatternSpec {
        kind: "discord-webhook",
        regex: r"https://discord(?:app)?\.com/api/webhooks/[0-9]+/[A-Za-z0-9_-]+",
    },
    PatternSpec {
        kind: "telegram-bot-token",
        regex: r"(?-u:\b)[0-9]{8,10}:[A-Za-z0-9_-]{35}(?-u:\b)",
    },
    PatternSpec {
        kind: "microsoft-teams-webhook",
        regex: r#"https://[A-Za-z0-9-]+\.webhook\.office\.com/webhookb2/[^\s'"<>]+"#,
    },
    PatternSpec {
        kind: "sendgrid-api-key",
        regex: r"(?-u:\b)SG\.[A-Za-z0-9_-]{20,24}\.[A-Za-z0-9_-]{39,50}(?-u:\b)",
    },
    PatternSpec {
        kind: "mailgun-api-key",
        regex: r"(?-u:\b)key-[0-9A-Za-z]{32}(?-u:\b)",
    },
    PatternSpec {
        kind: "mailchimp-api-key",
        regex: r"(?-u:\b)[0-9a-f]{32}-us[0-9]{1,2}(?-u:\b)",
    },
    PatternSpec {
        kind: "shopify-token",
        regex: r"(?-u:\b)shp(?:at|ca|pa|ss)_[0-9a-fA-F]{32}(?-u:\b)",
    },
    PatternSpec {
        kind: "dropbox-token",
        regex: r"(?-u:\b)sl\.[A-Za-z0-9_-]{20,140}(?-u:\b)",
    },
    PatternSpec {
        kind: "linear-api-key",
        regex: r"(?-u:\b)lin_api_[0-9A-Za-z]{40}(?-u:\b)",
    },
    PatternSpec {
        kind: "notion-token",
        regex: r"(?-u:\b)secret_[A-Za-z0-9]{43}(?-u:\b)",
    },
    PatternSpec {
        kind: "digitalocean-token",
        regex: r"(?-u:\b)dop_v1_[a-z0-9]{64}(?-u:\b)",
    },
    PatternSpec {
        kind: "new-relic-key",
        regex: r"(?-u:\b)NR(?:AA|II|IQ|RA|SP)-[A-Za-z0-9_-]{20,}(?-u:\b)",
    },
    PatternSpec {
        kind: "sentry-token",
        regex: r"(?i)(?-u:\b)sentry.{0,40}(?-u:\b)[a-f0-9]{64}(?-u:\b)",
    },
    PatternSpec {
        kind: "sentry-dsn",
        regex: r"https://[A-Za-z0-9]+@[a-z]+\.ingest\.sentry\.io/[0-9]+",
    },
    PatternSpec {
        kind: "databricks-token",
        regex: r"(?-u:\b)dapi[a-f0-9]{32}(?-u:\b)",
    },
    PatternSpec {
        kind: "datadog-token",
        regex: r"(?i)(?-u:\b)datadog.{0,40}(?-u:\b)[A-Za-z0-9-]{32,40}(?-u:\b)",
    },
    PatternSpec {
        kind: "cloudflare-token",
        regex: r"(?i)(?-u:\b)cloudflare.{0,40}(?-u:\b)[A-Za-z0-9_-]{40}(?-u:\b)",
    },
    PatternSpec {
        kind: "cloudinary-url",
        regex: r"cloudinary://[0-9]+:[A-Za-z0-9_.-]+@[A-Za-z0-9_.-]+",
    },
    PatternSpec {
        kind: "square-token",
        regex: r"(?-u:\b)sq0(?:atp|csp)-[0-9A-Za-z_-]{22,43}(?-u:\b)",
    },
    PatternSpec {
        kind: "twilio-token",
        regex: r"(?-u:\b)(?:AC|SK)[0-9a-fA-F]{32}(?-u:\b)",
    },
    PatternSpec {
        kind: "pypi-token",
        regex: r"(?-u:\b)pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{50,1000}(?-u:\b)",
    },
    PatternSpec {
        kind: "npm-token",
        regex: r"(?-u:\b)npm_[A-Za-z0-9]{36}(?-u:\b)",
    },
    PatternSpec {
        kind: "jwt",
        regex: r"(?-u:\b)eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_.+/=-]*(?-u:\b)",
    },
    PatternSpec {
        kind: "bearer-token",
        regex: r"(?i)(?-u:\b)Bearer\s+[A-Za-z0-9._~+/=-]{20,}(?-u:\b)",
    },
    PatternSpec {
        kind: "authorization-bearer",
        regex: r"(?i)(?-u:\b)authorization:\s*Bearer\s+[A-Za-z0-9._~+/=-]{20,}(?-u:\b)",
    },
    PatternSpec {
        kind: "jdbc-url",
        regex: r#"(?i)(?-u:\b)jdbc:[a-z0-9_]+://[^\s'"<>:@/]+:[^\s'"<>:@/]+@[^\s'"<>\\]+"#,
    },
    PatternSpec {
        kind: "database-url",
        // credentials stay in the authority; retain JSON's escaped closing quote.
        // a bounded scheme made every word start a counted candidate, which cut
        // the whole set's lazy DFA to ~20 MB/s; unbounded it runs ~115 MB/s.
        regex: r#"(?i)(?-u:\b)[a-z][a-z0-9+.-]{2,}://[^\s'"<>:@/]{1,80}:[^\s'"<>:@/]{3,80}@[^\s'"<>\\]+"#,
    },
    PatternSpec {
        kind: "private-key",
        regex: r"(?s)-----BEGIN (?:RSA |DSA |EC |OPENSSH |PGP )?PRIVATE KEY(?: BLOCK)?-----.*?-----END (?:RSA |DSA |EC |OPENSSH |PGP )?PRIVATE KEY(?: BLOCK)?-----",
    },
    PatternSpec {
        kind: "private-key",
        regex: r"-----BEGIN (?:RSA |DSA |EC |OPENSSH |PGP )?PRIVATE KEY(?: BLOCK)?-----",
    },
    PatternSpec {
        kind: "private-key",
        regex: r"-----BEGIN PGP PRIVATE KEY BLOCK-----",
    },
    PatternSpec {
        kind: "docker-registry-auth",
        regex: r#"auth":\s*"(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{4}|[A-Za-z0-9+/]{3}=|[A-Za-z0-9+/]{2}==)""#,
    },
    PatternSpec {
        kind: "generic-secret-assignment",
        regex: r#"(?im)(?P<keep>(?-u:\b)[A-Z0-9_-]*(?:API[_-]?KEY|APIKEY|TOKEN|SECRET|PASSWORD|PASSWD|PWD|CLIENT[_-]?SECRET|PRIVATE[_-]?KEY|ACCESS[_-]?KEY|AUTH[_-]?TOKEN|DATABASE[_-]?URL|REDIS[_-]?URL|WEBHOOK)[A-Z0-9_-]*["']?\s*[:=]\s*["']?)(?P<value>[^\s"'{}\[\]]{8,})"#,
    },
    PatternSpec {
        // shell `export`/`env`/`declare -x` lines: `NAME=value` with no quote or
        // colon before the name, so JSON fields stay with the pattern below. the
        // value may be single-quoted, zsh `$'...'`, double-quoted (or escaped
        // double-quoted inside raw JSON text) and may hold spaces; the
        // generic pattern would stop at the first space or quote. a bare
        // KEY/PAT/DSN name must be uppercase, or code (`key=lambda`) matches.
        // zsh and bash write an embedded apostrophe as adjacent fragments
        // (`'a'\''b'`, `'a'"'"'b'`), so the value is the whole run of them.
        kind: "shell-env-assignment",
        regex: r#"(?i)(?P<keep>(?-u:\b)(?:[A-Z0-9_]*(?:API[_-]?KEY|APIKEY|TOKEN|SECRET|PASSWORD|PASSWD|PWD|PRIVATE[_-]?KEY|ACCESS[_-]?KEY|DATABASE[_-]?URL|REDIS[_-]?URL|WEBHOOK|CREDENTIALS?|COOKIE|BEARER)[A-Z0-9_]*|(?-i:(?:[A-Z0-9_]*_)?(?:KEY|PAT|DSN)(?:_[A-Z0-9_]*)?))=)(?P<value>(?:\$'(?:[^'\\\n]|\\{1,2}'|\\.)*'|'[^'\n]+'|"[^"\\\n,]+"|\\"[^"\\]+\\"|["']?(?:[^\s"'\\;&|)`]|\\{1,2}'){6,})(?:'[^'\n]*'|\\{1,2}'|"'"|[^\s"'\\;&|)`]+)*)"#,
    },
];

fn compiled() -> &'static CompiledPatterns {
    static COMPILED: OnceLock<CompiledPatterns> = OnceLock::new();
    COMPILED.get_or_init(|| {
        // the combined set thrashes the default 2 MB lazy DFA cache on long
        // token-like runs (base64 in codex rollouts), and the regex crate then
        // gives up on the DFA for the PikeVM: 0.1 MB/s, which kept one
        // `artifacts final-sync` of a 283 MB rollout spinning for 20+ minutes.
        // a 32 MB cache holds ~20 MB/s on that file. it only grows as far as
        // an input needs, so ordinary transcripts still use a few MB.
        let set = SetMatcher::new(
            &PATTERNS
                .iter()
                .map(|pattern| pattern.regex)
                .collect::<Vec<_>>(),
        );
        let patterns = PATTERNS
            .iter()
            .map(|pattern| CompiledPattern {
                kind: pattern.kind,
                regex: Regex::new(pattern.regex).expect("secret redaction regex must compile"),
            })
            .collect();
        CompiledPatterns { set, patterns }
    })
}

/// Redact secrets from arbitrary text. Returns the redacted string.
pub fn redact(input: &str) -> String {
    redact_counted(input).0
}

/// Same but reports how many matches were redacted (for telemetry/tests).
pub fn redact_counted(input: &str) -> (String, usize) {
    redact_with_origin(input, false)
}

/// for explicitly requested source files read directly from an authorized workspace.
/// never select this for shell output, transcripts, shares, or logs.
pub(crate) fn redact_source_file(input: &str) -> String {
    redact_with_origin(input, true).0
}

fn redact_with_origin(input: &str, source_file: bool) -> (String, usize) {
    if input.len() < MIN_PATTERN_LEN {
        return (input.to_string(), 0);
    }
    let compiled = compiled();
    let matches = compiled.set.matches(input);
    redact_matched(input, source_file, compiled, matches)
}

fn redact_with_cache(
    input: &str,
    source_file: bool,
    compiled: &CompiledPatterns,
    cache: &mut Cache,
) -> (String, usize) {
    let matches = compiled.set.matches_with(cache, input);
    redact_matched(input, source_file, compiled, matches)
}

fn redact_matched(
    input: &str,
    source_file: bool,
    compiled: &CompiledPatterns,
    matches: PatternSet,
) -> (String, usize) {
    if matches.is_empty() {
        return (input.to_string(), 0);
    }

    let mut output = input.to_string();
    let mut count = 0;
    for index in matches.iter() {
        let pattern = &compiled.patterns[index.as_usize()];
        if !pattern.regex.is_match(&output) {
            continue;
        }
        let replacement = format!("[REDACTED:{}]", pattern.kind);
        // only a direct source-file read may preserve expression operands.
        // identical text in shell output can contain a credential assignment.
        let haystack: &str = &output;
        output = pattern
            .regex
            .replace_all(&output, |caps: &regex::Captures<'_>| {
                // an assignment keeps its key and quotes so redacted JSON and
                // env lines still parse; a digit-only value is a count such
                // as `"input_tokens": 19676900`, unless the key itself is a
                // credential field (`TOKEN=123456789012`).
                let Some(value) = caps.name("value") else {
                    count += 1;
                    return replacement.clone();
                };
                if value
                    .as_str()
                    .trim_end_matches([',', ';'])
                    .bytes()
                    .all(|byte| byte.is_ascii_digit())
                    && !credential_field(
                        // a trailing numeric index (`PASSWORD_1`) is still the credential field
                        assignment_key(&caps["keep"])
                            .trim_end_matches(|cell: char| cell.is_ascii_digit())
                            .trim_end_matches(['_', '-']),
                    )
                {
                    return caps[0].to_string();
                }
                // source provenance comes from the file reader, never from
                // these expression shapes. literals still redact in source.
                if source_file
                    && is_code_operand(&caps["keep"], value.as_str())
                    && (continues_expression(haystack, caps.get(0))
                        || is_token_count_key(&caps["keep"]))
                {
                    return caps[0].to_string();
                }
                let bare = value.as_str().trim_matches(['\'', '"']);
                // `${expr}` and `$name` refer to a value held elsewhere
                let reference = bare.starts_with("${")
                    || bare.strip_prefix('$').is_some_and(|name| {
                        name.starts_with(|cell: char| cell.is_ascii_alphabetic() || cell == '_')
                            && name
                                .chars()
                                .all(|cell| cell.is_ascii_alphanumeric() || cell == '_')
                    });
                if reference || (bare.starts_with("[REDACTED:") && bare.ends_with(']')) {
                    return caps[0].to_string();
                }
                count += 1;
                // statement punctuation is not part of the secret: a value
                // the pattern glued to a trailing `,` or `;` (unquoted
                // `TOKEN=secret; cmd`) keeps that punctuation visible.
                let body = value.as_str().trim_end_matches([',', ';']);
                let punct = &value.as_str()[body.len()..];
                format!("{}{replacement}{punct}", &caps["keep"])
            })
            .into_owned();
    }
    (output, count)
}

pub(crate) fn redact_bytes_counted(input: &[u8]) -> (Vec<u8>, usize) {
    if input.contains(&b'\0') {
        return (input.to_vec(), 0);
    }
    match std::str::from_utf8(input) {
        Ok(text) => {
            let (redacted, count) = redact_counted(text);
            if count == 0 {
                (input.to_vec(), 0)
            } else {
                (redacted.into_bytes(), count)
            }
        }
        Err(_) => {
            let text = String::from_utf8_lossy(input);
            let (redacted, count) = redact_counted(&text);
            if count == 0 {
                (input.to_vec(), 0)
            } else {
                (redacted.into_bytes(), count)
            }
        }
    }
}

pub(crate) fn redact_json_value(value: &mut Json) -> usize {
    let compiled = compiled();
    compiled
        .set
        .with_cache(|_, cache, matched| redact_json_value_with(value, compiled, cache, matched))
}

fn redact_json_value_with(
    value: &mut Json,
    compiled: &CompiledPatterns,
    cache: &mut Cache,
    matched: &mut PatternSet,
) -> usize {
    match value {
        Json::String(text) => {
            // every string of every API response passes through here; most
            // match nothing, and `redact_with_cache` copies its input either way.
            if !compiled.set.is_match_with(cache, matched, text) {
                return 0;
            }
            let (redacted, count) = redact_with_cache(text, false, compiled, cache);
            if count > 0 {
                *text = redacted;
            }
            count
        }
        Json::Array(values) => values
            .iter_mut()
            .map(|item| redact_json_value_with(item, compiled, cache, matched))
            .sum(),
        Json::Object(map) => {
            // a command-output page carries its bytes twice: the lossy text
            // lens (redacted, for old clients) and the exact base64 channel
            // (never redacted: exec output is byte-exact or loudly failed).
            let exact_bytes = map.contains_key("bytes_b64") && map.contains_key("text");
            map.iter_mut()
                .map(|(key, value)| {
                    if exact_bytes && key == "bytes_b64" {
                        return 0;
                    }
                    if matches!(value, Json::String(_)) && credential_field(key) {
                        *value = Json::String("[REDACTED:credential-field]".to_string());
                        1
                    } else {
                        redact_json_value_with(value, compiled, cache, matched)
                    }
                })
                .sum()
        }
        Json::Null | Json::Bool(_) | Json::Number(_) => 0,
    }
}

/// Serialize `value` directly to redacted JSON bytes in one pass without
/// allocating an intermediate `serde_json::Value` tree or round-tripping
/// through `from_value`. Caller must not pass command-output pages that rely on
/// the `bytes_b64` + `text` sibling exemption.
pub(crate) fn redact_to_json_bytes<T: Serialize>(value: &T) -> serde_json::Result<Vec<u8>> {
    let compiled = compiled();
    let mut out = Vec::with_capacity(1024);
    compiled.set.with_cache(|_, cache, matched| {
        let mut ser = serde_json::Serializer::new(&mut out);
        let state = std::cell::RefCell::new((cache, matched));
        RedactingSerialize {
            value,
            compiled,
            state: &state,
            mask_string: false,
        }
        .serialize(&mut ser)
    })?;
    Ok(out)
}

type RedactCacheState<'c> = std::cell::RefCell<(&'c mut Cache, &'c mut PatternSet)>;

struct RedactingSerialize<'a, 'c, T: Serialize + ?Sized> {
    value: &'a T,
    compiled: &'static CompiledPatterns,
    state: &'a RedactCacheState<'c>,
    mask_string: bool,
}

impl<T: Serialize + ?Sized> Serialize for RedactingSerialize<'_, '_, T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(RedactingSerializer {
            inner: serializer,
            compiled: self.compiled,
            state: self.state,
            mask_string: self.mask_string,
        })
    }
}

struct RedactingSerializer<'a, 'c, S> {
    inner: S,
    compiled: &'static CompiledPatterns,
    state: &'a RedactCacheState<'c>,
    mask_string: bool,
}

fn key_is_credential<K: Serialize + ?Sized>(key: &K) -> bool {
    struct KeySniffer;

    #[derive(Debug)]
    struct SniffError;
    impl std::fmt::Display for SniffError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("key sniff")
        }
    }
    impl std::error::Error for SniffError {}
    impl serde::ser::Error for SniffError {
        fn custom<T: std::fmt::Display>(_msg: T) -> Self {
            Self
        }
    }

    impl serde::Serializer for KeySniffer {
        type Ok = bool;
        type Error = SniffError;
        type SerializeSeq = serde::ser::Impossible<bool, SniffError>;
        type SerializeTuple = serde::ser::Impossible<bool, SniffError>;
        type SerializeTupleStruct = serde::ser::Impossible<bool, SniffError>;
        type SerializeTupleVariant = serde::ser::Impossible<bool, SniffError>;
        type SerializeMap = serde::ser::Impossible<bool, SniffError>;
        type SerializeStruct = serde::ser::Impossible<bool, SniffError>;
        type SerializeStructVariant = serde::ser::Impossible<bool, SniffError>;

        fn serialize_str(self, v: &str) -> Result<bool, SniffError> {
            Ok(credential_field(v))
        }
        fn serialize_newtype_struct<T: Serialize + ?Sized>(
            self,
            _name: &'static str,
            value: &T,
        ) -> Result<bool, SniffError> {
            value.serialize(self)
        }
        fn serialize_unit_variant(
            self,
            _name: &'static str,
            _variant_index: u32,
            variant: &'static str,
        ) -> Result<bool, SniffError> {
            Ok(credential_field(variant))
        }
        fn serialize_bool(self, _: bool) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_i8(self, _: i8) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_i16(self, _: i16) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_i32(self, _: i32) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_i64(self, _: i64) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_i128(self, _: i128) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_u8(self, _: u8) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_u16(self, _: u16) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_u32(self, _: u32) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_u64(self, _: u64) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_u128(self, _: u128) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_f32(self, _: f32) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_f64(self, _: f64) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_char(self, _: char) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_none(self) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<bool, SniffError> {
            v.serialize(self)
        }
        fn serialize_unit(self) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<bool, SniffError> {
            Ok(false)
        }
        fn serialize_newtype_variant<T: Serialize + ?Sized>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<bool, SniffError> {
            Err(SniffError)
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, SniffError> {
            Err(SniffError)
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, SniffError> {
            Err(SniffError)
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, SniffError> {
            Err(SniffError)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, SniffError> {
            Err(SniffError)
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, SniffError> {
            Err(SniffError)
        }
        fn serialize_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStruct, SniffError> {
            Err(SniffError)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, SniffError> {
            Err(SniffError)
        }
    }

    key.serialize(KeySniffer).unwrap_or(false)
}

impl<'a, 'c, S: serde::Serializer> serde::Serializer for RedactingSerializer<'a, 'c, S> {
    type Ok = S::Ok;
    type Error = S::Error;
    type SerializeSeq = RedactingCompound<'a, 'c, S::SerializeSeq>;
    type SerializeTuple = RedactingCompound<'a, 'c, S::SerializeTuple>;
    type SerializeTupleStruct = RedactingCompound<'a, 'c, S::SerializeTupleStruct>;
    type SerializeTupleVariant = RedactingCompound<'a, 'c, S::SerializeTupleVariant>;
    type SerializeMap = RedactingMap<'a, 'c, S::SerializeMap>;
    type SerializeStruct = RedactingCompound<'a, 'c, S::SerializeStruct>;
    type SerializeStructVariant = RedactingCompound<'a, 'c, S::SerializeStructVariant>;

    fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_bool(v)
    }
    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_i8(v)
    }
    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_i16(v)
    }
    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_i32(v)
    }
    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_i64(v)
    }
    fn serialize_i128(self, v: i128) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_i128(v)
    }
    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_u8(v)
    }
    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_u16(v)
    }
    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_u32(v)
    }
    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_u64(v)
    }
    fn serialize_u128(self, v: u128) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_u128(v)
    }
    fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_f32(v)
    }
    fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_f64(v)
    }
    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        if self.mask_string {
            self.inner.serialize_str("[REDACTED:credential-field]")
        } else {
            self.inner.serialize_char(v)
        }
    }
    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        if self.mask_string {
            return self.inner.serialize_str("[REDACTED:credential-field]");
        }
        let mut guard = self.state.borrow_mut();
        let (cache, matched) = &mut *guard;
        if !self.compiled.set.is_match_with(cache, matched, v) {
            drop(guard);
            return self.inner.serialize_str(v);
        }
        let (redacted, count) = redact_with_cache(v, false, self.compiled, cache);
        drop(guard);
        if count > 0 {
            self.inner.serialize_str(&redacted)
        } else {
            self.inner.serialize_str(v)
        }
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_bytes(v)
    }
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_none()
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_some(&RedactingSerialize {
            value,
            compiled: self.compiled,
            state: self.state,
            mask_string: self.mask_string,
        })
    }
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_unit()
    }
    fn serialize_unit_struct(self, name: &'static str) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_unit_struct(name)
    }
    fn serialize_unit_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        if self.mask_string {
            return self.inner.serialize_str("[REDACTED:credential-field]");
        }
        let mut guard = self.state.borrow_mut();
        let (cache, matched) = &mut *guard;
        if !self.compiled.set.is_match_with(cache, matched, variant) {
            drop(guard);
            return self
                .inner
                .serialize_unit_variant(name, variant_index, variant);
        }
        let (redacted, count) = redact_with_cache(variant, false, self.compiled, cache);
        drop(guard);
        if count > 0 {
            self.inner.serialize_str(&redacted)
        } else {
            self.inner
                .serialize_unit_variant(name, variant_index, variant)
        }
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_newtype_struct(
            name,
            &RedactingSerialize {
                value,
                compiled: self.compiled,
                state: self.state,
                mask_string: self.mask_string,
            },
        )
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        self.inner.serialize_newtype_variant(
            name,
            variant_index,
            variant,
            &RedactingSerialize {
                value,
                compiled: self.compiled,
                state: self.state,
                mask_string: credential_field(variant),
            },
        )
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Ok(RedactingCompound {
            inner: self.inner.serialize_seq(len)?,
            compiled: self.compiled,
            state: self.state,
        })
    }
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Ok(RedactingCompound {
            inner: self.inner.serialize_tuple(len)?,
            compiled: self.compiled,
            state: self.state,
        })
    }
    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Ok(RedactingCompound {
            inner: self.inner.serialize_tuple_struct(name, len)?,
            compiled: self.compiled,
            state: self.state,
        })
    }
    fn serialize_tuple_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Ok(RedactingCompound {
            inner: self
                .inner
                .serialize_tuple_variant(name, variant_index, variant, len)?,
            compiled: self.compiled,
            state: self.state,
        })
    }
    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Ok(RedactingMap {
            inner: self.inner.serialize_map(len)?,
            compiled: self.compiled,
            state: self.state,
            mask_next: false,
        })
    }
    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Ok(RedactingCompound {
            inner: self.inner.serialize_struct(name, len)?,
            compiled: self.compiled,
            state: self.state,
        })
    }
    fn serialize_struct_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        Ok(RedactingCompound {
            inner: self
                .inner
                .serialize_struct_variant(name, variant_index, variant, len)?,
            compiled: self.compiled,
            state: self.state,
        })
    }
    fn collect_str<T: std::fmt::Display + ?Sized>(
        self,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        self.serialize_str(&value.to_string())
    }
}

struct RedactingCompound<'a, 'c, C> {
    inner: C,
    compiled: &'static CompiledPatterns,
    state: &'a RedactCacheState<'c>,
}

impl<C: serde::ser::SerializeSeq> serde::ser::SerializeSeq for RedactingCompound<'_, '_, C> {
    type Ok = C::Ok;
    type Error = C::Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.inner.serialize_element(&RedactingSerialize {
            value,
            compiled: self.compiled,
            state: self.state,
            mask_string: false,
        })
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.inner.end()
    }
}

impl<C: serde::ser::SerializeTuple> serde::ser::SerializeTuple for RedactingCompound<'_, '_, C> {
    type Ok = C::Ok;
    type Error = C::Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.inner.serialize_element(&RedactingSerialize {
            value,
            compiled: self.compiled,
            state: self.state,
            mask_string: false,
        })
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.inner.end()
    }
}

impl<C: serde::ser::SerializeTupleStruct> serde::ser::SerializeTupleStruct
    for RedactingCompound<'_, '_, C>
{
    type Ok = C::Ok;
    type Error = C::Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.inner.serialize_field(&RedactingSerialize {
            value,
            compiled: self.compiled,
            state: self.state,
            mask_string: false,
        })
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.inner.end()
    }
}

impl<C: serde::ser::SerializeTupleVariant> serde::ser::SerializeTupleVariant
    for RedactingCompound<'_, '_, C>
{
    type Ok = C::Ok;
    type Error = C::Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.inner.serialize_field(&RedactingSerialize {
            value,
            compiled: self.compiled,
            state: self.state,
            mask_string: false,
        })
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.inner.end()
    }
}

impl<C: serde::ser::SerializeStruct> serde::ser::SerializeStruct for RedactingCompound<'_, '_, C> {
    type Ok = C::Ok;
    type Error = C::Error;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.inner.serialize_field(
            key,
            &RedactingSerialize {
                value,
                compiled: self.compiled,
                state: self.state,
                mask_string: credential_field(key),
            },
        )
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.inner.end()
    }
}

impl<C: serde::ser::SerializeStructVariant> serde::ser::SerializeStructVariant
    for RedactingCompound<'_, '_, C>
{
    type Ok = C::Ok;
    type Error = C::Error;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.inner.serialize_field(
            key,
            &RedactingSerialize {
                value,
                compiled: self.compiled,
                state: self.state,
                mask_string: credential_field(key),
            },
        )
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.inner.end()
    }
}

struct RedactingMap<'a, 'c, M> {
    inner: M,
    compiled: &'static CompiledPatterns,
    state: &'a RedactCacheState<'c>,
    mask_next: bool,
}

impl<M: serde::ser::SerializeMap> serde::ser::SerializeMap for RedactingMap<'_, '_, M> {
    type Ok = M::Ok;
    type Error = M::Error;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Self::Error> {
        self.mask_next = key_is_credential(key);
        self.inner.serialize_key(key)
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
        let mask_string = std::mem::take(&mut self.mask_next);
        self.inner.serialize_value(&RedactingSerialize {
            value,
            compiled: self.compiled,
            state: self.state,
            mask_string,
        })
    }
    fn serialize_entry<K: Serialize + ?Sized, V: Serialize + ?Sized>(
        &mut self,
        key: &K,
        value: &V,
    ) -> Result<(), Self::Error> {
        let mask_string = key_is_credential(key);
        self.inner.serialize_entry(
            key,
            &RedactingSerialize {
                value,
                compiled: self.compiled,
                state: self.state,
                mask_string,
            },
        )
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.inner.end()
    }
}

/// recognizes operands only after the caller has established source provenance.
fn is_code_operand(keep: &str, value: &str) -> bool {
    if keep.ends_with('"') || keep.ends_with('\'') {
        return false;
    }
    let operand = value.trim_end_matches([',', ';']);
    !operand.is_empty()
        && operand
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic() || byte == b'_')
}

/// true when the text right after an assignment match continues with a
/// complete arithmetic operation on the same line (`frameToken + 1`): the
/// value feeds an expression in an explicitly requested source file.
/// punctuation alone never authenticates code: the operator spacing must
/// be symmetric (`x + 1` or `x+1`, never shell `secret /path` or `secret
/// --flag`) and the right-hand side must open a real operand. only
/// arithmetic operators count: `|` and `&` also pipe and background
/// shell commands, so a secret before them keeps redacting (fail closed).
fn continues_expression(haystack: &str, matched: Option<regex::Match<'_>>) -> bool {
    let Some(whole) = matched else {
        return false;
    };
    let after = haystack.get(whole.end()..).unwrap_or("");
    let trimmed = after.trim_start_matches([' ', '\t']);
    let space_before = trimmed.len() != after.len();
    let Some(operator) = trimmed.as_bytes().first() else {
        return false;
    };
    if !matches!(operator, b'+' | b'-' | b'*' | b'/' | b'%') {
        return false;
    }
    let rest = &trimmed[1..];
    // `//` and `/*` open comments, never division.
    if *operator == b'/' && rest.starts_with(['/', '*']) {
        return false;
    }
    let operand = rest.trim_start_matches([' ', '\t']);
    if (operand.len() != rest.len()) != space_before {
        return false;
    }
    let Some(first) = operand.as_bytes().first() else {
        return false;
    };
    if !(first.is_ascii_alphanumeric() || *first == b'_') {
        return false;
    }
    let mut width = 1;
    while width < operand.len()
        && (operand.as_bytes()[width].is_ascii_alphanumeric() || operand.as_bytes()[width] == b'_')
    {
        width += 1;
    }
    // a finished operation ends the statement, closes it, chains another
    // operator, or pipes onward. the peek consumes nothing, so a skipped
    // operand can never hide a later secret on its line.
    match operand[width..]
        .trim_start_matches([' ', '\t'])
        .as_bytes()
        .first()
    {
        None => true,
        Some(b'\n' | b'\r') => true,
        Some(b',' | b';' | b')' | b'}' | b']') => true,
        Some(b'+' | b'-' | b'*' | b'/' | b'%') => true,
        Some(b'|' | b'&') => true,
        Some(_) => false,
    }
}

/// the key of a generic-secret-assignment `keep` capture, without its
/// quotes, separator or surrounding whitespace.
fn assignment_key(keep: &str) -> &str {
    keep.trim_matches(|cell: char| {
        cell == '=' || cell == ':' || cell == '"' || cell == '\'' || cell.is_whitespace()
    })
}

/// true when a generic-secret-assignment key names a token count
/// (`tokenCount`, `token_count`): counts hold numbers, matching the
/// existing digit-only value guard and the `token_count` exclusion in
/// the credential-field tests. words split on `_`/`-` and camel humps,
/// so `TOKEN_ACCOUNT` (whose `COUNT` comes from `ACCOUNT`) is not a
/// count and keeps redacting. never matches plain `token`/`count`.
fn is_token_count_key(keep: &str) -> bool {
    let bytes = assignment_key(keep).as_bytes();
    if bytes.is_empty() || !bytes[bytes.len() - 1].is_ascii_alphabetic() {
        return false;
    }
    // the last word starts after the final separator or camel hump.
    let mut start = bytes.len() - 1;
    while start > 0
        && bytes[start - 1].is_ascii_alphabetic()
        && !(bytes[start].is_ascii_uppercase() && bytes[start - 1].is_ascii_lowercase())
    {
        start -= 1;
    }
    if !bytes[start..].eq_ignore_ascii_case(b"count") {
        return false;
    }
    // some earlier word must be exactly `token`.
    let head = &bytes[..start];
    let mut index = 0;
    while index < head.len() {
        if !head[index].is_ascii_alphabetic() {
            index += 1;
            continue;
        }
        let word = index;
        index += 1;
        while index < head.len()
            && head[index].is_ascii_alphabetic()
            && !(head[index].is_ascii_uppercase() && head[index - 1].is_ascii_lowercase())
        {
            index += 1;
        }
        if head[word..index].eq_ignore_ascii_case(b"token") {
            return true;
        }
    }
    false
}

fn credential_field(key: &str) -> bool {
    // lowercase with `-` read as `_`, compared in place: this runs for every
    // string-valued key of every redacted response.
    let normalize = |byte: u8| {
        if byte == b'-' {
            b'_'
        } else {
            byte.to_ascii_lowercase()
        }
    };
    let key = key.as_bytes();
    [
        "api_key",
        "apikey",
        "auth_token",
        "access_token",
        "refresh_token",
        "oauth_token",
        "session_token",
        "client_secret",
        "shared_secret",
        "private_key",
        "secret_key",
        "secret_key_base",
        "access_key",
        "signing_key",
        "session_key",
        "encryption_key",
        "password",
        "passwd",
        "token",
        "token_hash",
        "secret",
        "database_url",
        "redis_url",
        "webhook",
        "webhook_url",
    ]
    .iter()
    .any(|suffix| {
        let Some(split) = key.len().checked_sub(suffix.len()) else {
            return false;
        };
        let (prefix, tail) = key.split_at(split);
        tail.iter()
            .zip(suffix.as_bytes())
            .all(|(byte, expected)| normalize(*byte) == *expected)
            && prefix.last().is_none_or(|byte| normalize(*byte) == b'_')
    })
}

/// Redact secret values from an environment variable map.
///
/// Keys identified as credential fields (e.g. tokens, API keys, secrets, passwords)
/// have their values masked with `[REDACTED:credential-field]`.
/// Non-credential keys have any embedded secret patterns masked via [`redact`],
/// leaving normal environment values unchanged. All keys are preserved.
pub fn redact_env_map(
    env: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    env.iter()
        .map(|(key, value)| {
            let redacted_value = if credential_field(key) {
                "[REDACTED:credential-field]".to_string()
            } else {
                redact(value)
            };
            (key.clone(), redacted_value)
        })
        .collect()
}

pub(crate) fn redact_json<T>(value: T) -> serde_json::Result<T>
where
    T: Serialize + DeserializeOwned,
{
    let mut json = serde_json::to_value(&value)?;
    if redact_json_value(&mut json) == 0 {
        return Ok(value);
    }
    serde_json::from_value(json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_redaction_covers_urls_json_and_environment_without_losing_shape() {
        {
            // the waited-output byte channel must survive secret-looking
            // content: exec output is byte-exact or the command fails loudly.
            // the lossy text lens keeps its redaction for old clients.
            let secret = "ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
            let mut value = serde_json::json!({
                "raw": {
                    "machine_id": "mc-1",
                    "state": "exited",
                    "text": secret,
                    "bytes_b64": secret,
                    "exit_code": 0,
                }
            });
            let count = redact_json_value(&mut value);
            assert!(count > 0, "the text lens still redacts");
            assert_eq!(
                value["raw"]["bytes_b64"], secret,
                "bytes channel must stay exact"
            );
            assert_ne!(value["raw"]["text"], secret);
        }

        {
            let mut value = serde_json::json!({
                "message": "token=abc123def456ghi789",
                "nested": ["safe", "ghp_abcdefghijklmnopqrstuvwxyz0123456789AB"]
            });

            let count = redact_json_value(&mut value);

            assert_eq!(count, 2);
            assert_eq!(
                value["message"],
                "token=[REDACTED:generic-secret-assignment]"
            );
            assert_eq!(value["nested"][0], "safe");
            assert_eq!(value["nested"][1], "[REDACTED:github-token]");
        }

        {
            #[derive(Serialize)]
            enum Kind {
                Normal,
                ApiKey(String),
                Pair {
                    client_secret: Option<String>,
                    note: String,
                },
            }
            #[derive(Serialize)]
            struct Sample {
                short: &'static str,
                token: String,
                token_count: u64,
                optional_api_key: Option<String>,
                missing_api_key: Option<String>,
                embedded: String,
                kinds: Vec<Kind>,
                extra: std::collections::BTreeMap<String, String>,
            }
            let sample = Sample {
                short: "ok",
                token: "plain-secret-val".into(),
                token_count: 42,
                optional_api_key: Some("another-secret".into()),
                missing_api_key: None,
                embedded: "key sk-ant-abcdefghij1234567890XYZ here".into(),
                kinds: vec![
                    Kind::Normal,
                    Kind::ApiKey("nested-secret".into()),
                    Kind::Pair {
                        client_secret: Some("cs-value".into()),
                        note: "ya29.abc123 and ok".into(),
                    },
                ],
                extra: std::collections::BTreeMap::from([
                    ("github_token".into(), "raw".into()),
                    ("safe".into(), "hello".into()),
                    ("leak".into(), "Bearer 12345678901234567890ab".into()),
                ]),
            };

            let streamed =
                String::from_utf8(redact_to_json_bytes(&sample).expect("streamed redact")).unwrap();
            let mut via_value = serde_json::to_value(&sample).expect("to_value");
            redact_json_value(&mut via_value);
            let expected =
                String::from_utf8(serde_json::to_vec(&via_value).expect("to_vec")).unwrap();

            assert_eq!(streamed, expected);
            assert!(streamed.contains("[REDACTED:credential-field]"));
            assert!(streamed.contains("[REDACTED:anthropic-api-key]"));
            assert!(streamed.contains("[REDACTED:google-oauth-token]"));
            assert!(streamed.contains("[REDACTED:bearer-token]"));
            assert!(!streamed.contains("plain-secret-val"));
            assert!(!streamed.contains("sk-ant-"));
        }

        {
            let cases = [
                (
                    "openai api_key=sk-1234567890abcdefghijklmnopqrstuvwxyz",
                    "[REDACTED:openai-api-key]",
                ),
                (
                    "anthropic sk-ant-abcdefghijklmnopqrstuvwxyz1234567890",
                    "[REDACTED:anthropic-api-key]",
                ),
                ("aws AKIA1234567890ABCDEF", "[REDACTED:aws-access-key]"),
                (
                    "github ghp_abcdefghijklmnopqrstuvwxyz0123456789AB",
                    "[REDACTED:github-token]",
                ),
                (
                    "stripe sk_live_1234567890abcdefghijklmn",
                    "[REDACTED:stripe-secret-key]",
                ),
                (
                    "slack xoxb-123456789012-123456789012-123456789012-abcdef1234567890abcdef1234567890",
                    "[REDACTED:slack-token]",
                ),
                (
                    "google AIzaabcdefghijklmnopqrstuvwxyz123456789",
                    "[REDACTED:google-api-key]",
                ),
                (
                    "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.signature",
                    "[REDACTED:jwt]",
                ),
                (
                    "database mysql://alice:supersecret@db.example.com:3306/app",
                    "[REDACTED:database-url]",
                ),
                (
                    "env SECRET_TOKEN=abc123def456ghi789",
                    "[REDACTED:generic-secret-assignment]",
                ),
                (
                    "pem -----BEGIN OPENSSH PRIVATE KEY-----",
                    "[REDACTED:private-key]",
                ),
            ];

            for (input, placeholder) in cases {
                let (redacted, count) = redact_counted(input);
                assert!(
                    redacted.contains(placeholder),
                    "{input:?} redacted to {redacted:?}, expected {placeholder}"
                );
                assert!(count > 0, "{input:?} did not report a redaction");
            }
        }

        {
            for url in [
                "mysql://alice:supersecret@db.example.com:3306/app",
                "jdbc:postgresql://alice:supersecret@db.example.com/app",
            ] {
                let input = serde_json::to_string(&serde_json::json!({
                    "nested": {"html": format!("<a href=\"{url}\">database</a>")},
                    "safe": "unchanged"
                }))
                .unwrap();
                let (redacted, count) = redact_counted(&input);
                let parsed: serde_json::Value = serde_json::from_str(&redacted)
                    .unwrap_or_else(|error| panic!("{error}: {redacted}"));
                assert_eq!(count, 1);
                assert!(!redacted.contains("supersecret"));
                let kind = if url.starts_with("jdbc:") {
                    "jdbc-url"
                } else {
                    "database-url"
                };
                assert_eq!(
                    parsed["nested"]["html"],
                    format!("<a href=\"[REDACTED:{kind}]\">database</a>")
                );
                assert_eq!(parsed["safe"], "unchanged");
            }
        }

        {
            use std::collections::BTreeMap;
            let mut env = BTreeMap::new();
            env.insert(
                "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
                "sk-ant-acc01-secret-oauth-token".to_string(),
            );
            env.insert(
                "ANTHROPIC_API_KEY".to_string(),
                "sk-ant-api03-my-api-key".to_string(),
            );
            env.insert(
                "OPENAI_API_KEY".to_string(),
                "sk-proj-my-openai-key".to_string(),
            );
            env.insert(
                "OPENAI_APIKEY".to_string(),
                "sk-proj-my-openai-key2".to_string(),
            );
            env.insert("GEMINI_API_KEY".to_string(), "my-gemini-key".to_string());
            env.insert(
                "AWS_SECRET_ACCESS_KEY".to_string(),
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            );
            env.insert(
                "DATABASE_URL".to_string(),
                "postgres://user:pass@localhost:5432/db".to_string(),
            );
            env.insert("POSTGRES_PASSWORD".to_string(), "supersecret".to_string());
            env.insert("APP_SECRET".to_string(), "shhh".to_string());
            env.insert(
                "GITHUB_TOKEN".to_string(),
                "ghp_123456789012345678901234567890123456".to_string(),
            );
            // Non-credential keys:
            env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
            env.insert("HOME".to_string(), "/Users/test".to_string());
            env.insert(
                "CLAUDE_CONFIG_DIR".to_string(),
                "/Users/test/.claude".to_string(),
            );
            env.insert("TM_CONFIG_REVISION".to_string(), "42".to_string());
            env.insert("TM_RUNNER_MODE".to_string(), "pty".to_string());
            env.insert(
                "ANTHROPIC_BASE_URL".to_string(),
                "https://provider.example".to_string(),
            );
            env.insert("MAX_TOKENS".to_string(), "8192".to_string());
            env.insert("TOKEN_EXPIRY".to_string(), "1726159200".to_string());
            // Non-credential key with embedded secret:
            env.insert(
                "CUSTOM_AUTH_HEADER".to_string(),
                "Bearer sk-proj-12345678901234567890".to_string(),
            );

            let redacted = redact_env_map(&env);

            assert_eq!(
                redacted["CLAUDE_CODE_OAUTH_TOKEN"],
                "[REDACTED:credential-field]"
            );
            assert_eq!(redacted["ANTHROPIC_API_KEY"], "[REDACTED:credential-field]");
            assert_eq!(redacted["OPENAI_API_KEY"], "[REDACTED:credential-field]");
            assert_eq!(redacted["OPENAI_APIKEY"], "[REDACTED:credential-field]");
            assert_eq!(redacted["GEMINI_API_KEY"], "[REDACTED:credential-field]");
            assert_eq!(
                redacted["AWS_SECRET_ACCESS_KEY"],
                "[REDACTED:credential-field]"
            );
            assert_eq!(redacted["DATABASE_URL"], "[REDACTED:credential-field]");
            assert_eq!(redacted["POSTGRES_PASSWORD"], "[REDACTED:credential-field]");
            assert_eq!(redacted["APP_SECRET"], "[REDACTED:credential-field]");
            assert_eq!(redacted["GITHUB_TOKEN"], "[REDACTED:credential-field]");

            assert_eq!(redacted["PATH"], "/usr/bin:/bin");
            assert_eq!(redacted["HOME"], "/Users/test");
            assert_eq!(redacted["CLAUDE_CONFIG_DIR"], "/Users/test/.claude");
            assert_eq!(redacted["TM_CONFIG_REVISION"], "42");
            assert_eq!(redacted["TM_RUNNER_MODE"], "pty");
            assert_eq!(redacted["ANTHROPIC_BASE_URL"], "https://provider.example");
            assert_eq!(redacted["MAX_TOKENS"], "8192");
            assert_eq!(redacted["TOKEN_EXPIRY"], "1726159200");

            assert!(redacted["CUSTOM_AUTH_HEADER"].contains("[REDACTED:"));
            assert_eq!(redacted.len(), env.len());
        }

        {
            let secrets = [
                "zzsyntheticvalue12345",
                "zzsynthetic value with spaces 12345",
                "zzsynthetic\\nvalue 12345",
                "zz{syn}[thetic]value'12345",
            ];
            let dump = [
                "SERVICE_API_TOKEN='zzsynthetic value with spaces 12345'",
                "SERVICE_API_TOKEN=$'zzsynthetic\\nvalue 12345'",
                "export SERVICE_PASSWORD=\"zzsynthetic value with spaces 12345\"",
                "declare -x SERVICE_KEY=\"zzsyntheticvalue12345\"",
                "SERVICE_PAT=zzsyntheticvalue12345",
                "SERVICE_CREDENTIALS=zzsyntheticvalue12345",
                "service_cookie=zzsyntheticvalue12345",
                "SERVICE_TOKEN=zz{syn}[thetic]value'12345",
            ]
            .join("\n");
            let redacted = redact(&dump);
            for needle in [
                "zzsynthetic",
                "zzsyntheticvalue",
                "value 12345",
                "thetic]value",
            ] {
                assert!(!redacted.contains(needle), "{needle} leaked: {redacted}");
            }
            assert_eq!(redacted.lines().count(), 8);
            let _ = secrets;
        }
    }
}
