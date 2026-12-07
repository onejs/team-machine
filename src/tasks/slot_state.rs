use super::*;

pub(crate) const TASK_SLOTS_EXTRA_KEY: &str = "slots";

impl TaskRecord {
    pub(crate) fn slot_park(&self) -> Option<&serde_json::Value> {
        self.extra
            .get("slot_park")
            .filter(|park| park["reason"].is_string())
    }

    pub(crate) fn slot_released(&self, lane: &str) -> bool {
        self.extra
            .get("slot_release")
            .and_then(|release| release["lane"].as_str())
            == Some(lane)
            || self.claimed_by.is_some()
            || claim_states(self)
                .iter()
                .any(|claim| claim.holder.is_some())
    }

    pub(super) fn write_slot_state(&mut self, key: &str, mut state: serde_json::Value) {
        let previous = self
            .extra
            .get(key)
            .and_then(|state| state["updated_at"].as_u64());
        state["updated_at"] = now_ms()
            .max(previous.unwrap_or_default().saturating_add(1))
            .into();
        self.extra.insert(key.to_string(), state);
    }

    pub(crate) fn release_for_slots(&mut self, lane: &str) -> Result<bool> {
        anyhow::ensure!(
            self.parent_id.as_deref() == Some(lane)
                && self.slot_rule().is_none()
                && !self.status.is_terminal(),
            "`{}` is not an open series under lane `{lane}`",
            self.id,
        );
        anyhow::ensure!(
            self.slot_park().is_none(),
            "series `{}` is parked. Unpark it before releasing it",
            self.id,
        );
        if self.slot_released(lane) {
            return Ok(false);
        }
        self.write_slot_state("slot_release", serde_json::json!({ "lane": lane }));
        Ok(true)
    }

    pub(crate) fn slot_rule(&self) -> Option<&serde_json::Value> {
        self.extra
            .get(TASK_SLOTS_EXTRA_KEY)
            .filter(|value| value["removed"].as_bool() != Some(true))
    }
}

pub(crate) fn release_slot_series(dir: &Path, lane: &str, ids: &[String]) -> Result<()> {
    for id in ids {
        load_record_for_read(dir, id)?.release_for_slots(lane)?;
    }
    for id in ids {
        mutate_record(dir, id, |record| record.release_for_slots(lane))?;
    }
    publish_acked(dir, ids)
}

pub(crate) fn write_slot_rule(
    dir: &Path,
    task_id: &str,
    rule: serde_json::Value,
    stamp_override: Option<u64>,
) -> Result<()> {
    write_slot_rule_inner(dir, task_id, rule, stamp_override, None)
}

pub(crate) fn write_slot_rule_for_task(
    dir: &Path,
    expected: &TaskRecord,
    rule: serde_json::Value,
) -> Result<()> {
    write_slot_rule_inner(dir, &expected.id, rule, None, Some(expected))
}

pub(super) fn write_slot_rule_inner(
    dir: &Path,
    task_id: &str,
    rule: serde_json::Value,
    stamp_override: Option<u64>,
    expected: Option<&TaskRecord>,
) -> Result<()> {
    anyhow::ensure!(
        materialize_lookup_task(dir, task_id)?,
        "task `{task_id}` does not exist in this task lane"
    );
    let record = mutate_record(dir, task_id, |record| {
        let current = record.extra.get(TASK_SLOTS_EXTRA_KEY);
        if let Some(expected) = expected {
            // only the rule itself is the precondition: a cloud-backed
            // task's mutate follows its parent to the parent's lane, so the
            // record here can legitimately carry another lane copy's
            // status, parent and claim than the copy the caller read.
            // comparing those refused every slot write for such a task
            // ("lane ownership or slot rule changed" from one cwd, success
            // from the other). a changed rule still refuses.
            anyhow::ensure!(
                current == expected.extra.get(TASK_SLOTS_EXTRA_KEY),
                "lane ownership or slot rule changed. Retry the command"
            );
        }
        if stamp_override.is_some() && current.is_some() {
            return Ok(false);
        }
        let mut updated = rule.clone();
        if let Some(map) = updated.as_object_mut() {
            let stamp = stamp_override.unwrap_or_else(|| {
                let previous = current
                    .and_then(|value| value["updated_at"].as_u64())
                    .unwrap_or_default();
                now_ms().max(previous.saturating_add(1))
            });
            map.insert("updated_at".to_string(), serde_json::json!(stamp));
        }
        if current.is_some_and(|existing| {
            let mut a = existing.clone();
            let mut b = updated.clone();
            if let Some(m) = a.as_object_mut() {
                m.remove("updated_at");
            }
            if let Some(m) = b.as_object_mut() {
                m.remove("updated_at");
            }
            a == b
        }) {
            return Ok(false);
        }
        record
            .extra
            .insert(TASK_SLOTS_EXTRA_KEY.to_string(), updated);
        Ok(true)
    })?;
    let _ = publish_acked(dir, std::slice::from_ref(&record.id));
    Ok(())
}
