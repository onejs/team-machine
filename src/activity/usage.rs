use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::Result;

use super::{Activity, ModelUsage};
use crate::events::Event;

#[derive(Default)]
struct Accumulator {
    messages: BTreeMap<String, ModelUsage>,
    legacy: BTreeSet<(u64, u64, u64, u64)>,
    total: Option<ModelUsage>,
}

impl Accumulator {
    fn observe(&mut self, event: &Event) {
        let Event::Activity {
            activity:
                Activity::ModelUsage {
                    usage,
                    provider_message_id,
                },
            ..
        } = event
        else {
            return;
        };
        let before = if let Some(id) = provider_message_id {
            let held = self.messages.entry(id.clone()).or_default();
            let before = *held;
            held.input_tokens = held.input_tokens.max(usage.input_tokens);
            held.cached_input_tokens = held.cached_input_tokens.max(usage.cached_input_tokens);
            held.output_tokens = held.output_tokens.max(usage.output_tokens);
            held.reasoning_output_tokens = held
                .reasoning_output_tokens
                .max(usage.reasoning_output_tokens);
            (before, *held)
        } else if self.legacy.insert((
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.output_tokens,
            usage.reasoning_output_tokens,
        )) {
            (ModelUsage::default(), *usage)
        } else {
            return;
        };
        let total = self.total.get_or_insert_default();
        total.input_tokens = total
            .input_tokens
            .saturating_add(before.1.input_tokens - before.0.input_tokens);
        total.cached_input_tokens = total
            .cached_input_tokens
            .saturating_add(before.1.cached_input_tokens - before.0.cached_input_tokens);
        total.output_tokens = total
            .output_tokens
            .saturating_add(before.1.output_tokens - before.0.output_tokens);
        total.reasoning_output_tokens = total
            .reasoning_output_tokens
            .saturating_add(before.1.reasoning_output_tokens - before.0.reasoning_output_tokens);
    }
}

pub(crate) fn totals(events: &[Event]) -> Option<ModelUsage> {
    let mut accumulator = Accumulator::default();
    for event in events {
        accumulator.observe(event);
    }
    accumulator.total
}

#[derive(Default)]
struct Cursor {
    offset: u64,
    seq: u64,
    modified: Option<std::time::SystemTime>,
    accumulator: Accumulator,
}

pub(crate) fn for_path(path: &Path) -> Result<Option<ModelUsage>> {
    static CACHE: OnceLock<Mutex<BTreeMap<PathBuf, Cursor>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if cache.len() >= 128 && !cache.contains_key(path) {
        cache.clear();
    }
    let cursor = cache.entry(path.to_path_buf()).or_default();
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let modified = metadata.modified().ok();
    if metadata.len() < cursor.offset
        || (metadata.len() == cursor.offset && modified != cursor.modified)
    {
        *cursor = Cursor::default();
    }
    if metadata.len() != cursor.offset {
        let mut usage = Vec::new();
        let (end_offset, end_seq) =
            crate::events::visit_indexed_suffix(path, cursor.offset, cursor.seq, |_, event, _| {
                if matches!(
                    event,
                    Event::Activity {
                        activity: Activity::ModelUsage { .. },
                        ..
                    }
                ) {
                    usage.push(event);
                }
            })?;
        for event in &usage {
            cursor.accumulator.observe(event);
        }
        cursor.offset = end_offset;
        cursor.seq = end_seq;
    }
    cursor.modified = modified;
    Ok(cursor.accumulator.total)
}
