use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub const SCHEMA: u64 = 1;

#[derive(Debug, Clone, Serialize)]
pub struct Warning {
    pub path: PathBuf,
    pub pointer: String,
    pub message: String,
}

type Reports = BTreeMap<PathBuf, Vec<Warning>>;
static REPORTS: OnceLock<Mutex<Reports>> = OnceLock::new();

pub struct Document<T> {
    pub value: T,
    raw: Value,
    unknown: Vec<String>,
}

fn pointer(path: &serde_ignored::Path<'_>) -> String {
    use serde_ignored::Path;
    match path {
        Path::Root => String::new(),
        Path::Map { parent, key } => format!(
            "{}/{}",
            pointer(parent),
            key.replace('~', "~0").replace('/', "~1")
        ),
        Path::Seq { parent, index } => format!("{}/{index}", pointer(parent)),
        Path::Some { parent }
        | Path::NewtypeStruct { parent }
        | Path::NewtypeVariant { parent } => pointer(parent),
    }
}

#[derive(Debug)]
pub struct DecodeLocation {
    pub path: PathBuf,
    pub pointer: String,
}

impl std::fmt::Display for DecodeLocation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "cannot read {}{}; run `tm context check` to locate the value to repair",
            self.path.display(),
            self.pointer,
        )
    }
}

pub fn parse<T: DeserializeOwned>(raw: Value, path: &Path) -> Result<Document<T>> {
    parse_with(raw.clone(), path, &raw)
}

pub fn parse_with_sources<T: DeserializeOwned>(
    raw: Value,
    path: &Path,
    source: impl Fn(&str) -> Option<PathBuf>,
) -> Result<Document<T>> {
    parse_with_prefix(raw.clone(), path, &raw, "", source)
}

pub fn parse_nested<T: DeserializeOwned>(raw: Value, path: &Path, prefix: &str) -> Result<T> {
    Ok(parse_with_prefix(raw.clone(), path, &raw, prefix, |_| None)?.value)
}

pub fn parse_with<'de, T, D>(raw: Value, path: &Path, deserializer: D) -> Result<Document<T>>
where
    T: DeserializeOwned,
    D: serde::Deserializer<'de>,
    D::Error: std::error::Error + Send + Sync + 'static,
{
    parse_with_prefix(raw, path, deserializer, "", |_| None)
}

fn parse_with_prefix<'de, T, D>(
    raw: Value,
    path: &Path,
    deserializer: D,
    prefix: &str,
    source: impl Fn(&str) -> Option<PathBuf>,
) -> Result<Document<T>>
where
    T: DeserializeOwned,
    D: serde::Deserializer<'de>,
    D::Error: std::error::Error + Send + Sync + 'static,
{
    let schema = raw
        .get("schema")
        .map(|value| {
            value
                .as_u64()
                .filter(|schema| *schema > 0)
                .context("schema must be a positive integer")
        })
        .transpose()?
        .unwrap_or(SCHEMA);
    let mut unknown = Vec::new();
    let mut record_unknown = |path: serde_ignored::Path<'_>| unknown.push(pointer(&path));
    let deserializer = serde_ignored::Deserializer::new(deserializer, &mut record_unknown);
    let value = serde_path_to_error::deserialize(deserializer).map_err(|error| {
        let mut pointer = prefix.to_string();
        for segment in error.path() {
            use serde_path_to_error::Segment;
            let key = match segment {
                Segment::Seq { index } => index.to_string(),
                Segment::Map { key } => key.replace('~', "~0").replace('/', "~1"),
                Segment::Enum { variant } => variant.replace('~', "~0").replace('/', "~1"),
                Segment::Unknown => break,
            };
            pointer.push('/');
            pointer.push_str(&key);
        }
        let path = source(&pointer).unwrap_or_else(|| path.to_path_buf());
        anyhow::Error::new(error.into_inner()).context(DecodeLocation { path, pointer })
    })?;
    unknown.sort();
    unknown.dedup();
    let mut warnings = unknown
        .iter()
        .filter(|key| key.as_str() != "/schema")
        .map(|key| {
            let pointer = format!("{prefix}{key}");
            Warning {
                path: source(&pointer).unwrap_or_else(|| path.to_path_buf()),
                pointer,
                message: "unknown configuration key retained; ignored by this binary".to_string(),
            }
        })
        .collect::<Vec<_>>();
    if schema > SCHEMA {
        warnings.push(Warning {
            path: source("/schema").unwrap_or_else(|| path.to_path_buf()),
            pointer: "/schema".to_string(),
            message: format!(
                "schema {schema} is newer than supported schema {SCHEMA}; loading known keys"
            ),
        });
    }
    let mut reports = REPORTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if prefix.is_empty() {
        reports.insert(path.to_path_buf(), Vec::new());
    }
    for warning in warnings {
        reports
            .entry(warning.path.clone())
            .or_default()
            .push(warning);
    }
    Ok(Document {
        value,
        raw,
        unknown,
    })
}

impl<T: Serialize + DeserializeOwned> Document<T> {
    pub fn into_value_and_raw(self) -> (T, Value) {
        (self.value, self.raw)
    }

    pub fn updated(&self) -> Result<Value> {
        self.preserve_unknown(serde_json::to_value(&self.value)?)
    }

    pub fn preserve_unknown(&self, mut updated: Value) -> Result<Value> {
        let before = serde_json::to_value(&self.value)?;
        for pointer in &self.unknown {
            let Some((parent, key)) = pointer.rsplit_once('/') else {
                continue;
            };
            let key = key.replace("~1", "/").replace("~0", "~");
            let mut prefix = String::new();
            for segment in parent.split('/').skip(1) {
                let key = segment.replace("~1", "/").replace("~0", "~");
                if before.pointer(&format!("{prefix}/{segment}")).is_none()
                    && let Some(object) =
                        updated.pointer_mut(&prefix).and_then(Value::as_object_mut)
                {
                    object
                        .entry(key)
                        .or_insert_with(|| Value::Object(Default::default()));
                }
                prefix.push('/');
                prefix.push_str(segment);
            }
            if let Some(object) = updated.pointer_mut(parent).and_then(Value::as_object_mut)
                && let Some(value) = self.raw.pointer(pointer)
            {
                object.insert(key, value.clone());
            }
        }
        if let Some(object) = updated.as_object_mut() {
            object.insert(
                "schema".to_string(),
                self.raw
                    .get("schema")
                    .cloned()
                    .unwrap_or(Value::from(SCHEMA)),
            );
        }
        Ok(updated)
    }
}

pub fn warnings() -> Vec<Warning> {
    REPORTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .values()
        .flatten()
        .cloned()
        .collect()
}
