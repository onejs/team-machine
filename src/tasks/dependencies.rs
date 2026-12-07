use super::*;

pub(super) fn edge_removed(marks: &BTreeMap<String, u64>, id: &str) -> bool {
    let added = marks
        .get(&format!("blocker_added:{id}"))
        .copied()
        .unwrap_or(0);
    marks
        .get(&format!("blocker_removed:{id}"))
        .is_some_and(|removed| *removed > added)
}

pub(super) fn reaches(dir: &Path, start: TaskRecord, target: &str) -> Result<bool> {
    let mut pending = vec![start];
    let mut visited = BTreeSet::new();
    while let Some(task) = pending.pop() {
        let blockers = task.blockers();
        let parent = task.parent_id.as_deref();
        if task.id == target || parent == Some(target) || blockers.iter().any(|id| id == target) {
            return Ok(true);
        }
        if !visited.insert(task.id) {
            continue;
        }
        let edges = blockers
            .iter()
            .map(|id| (id.as_str(), true))
            .chain(parent.map(|id| (id, false)));
        for (id, required) in edges {
            if !visited.contains(id) {
                let related = load_related_task(dir, id)?;
                anyhow::ensure!(
                    related.is_some() || !required,
                    "blocker `{id}` does not exist in this task lane; use its full task id and fetch the lane first"
                );
                pending.extend(related);
            }
        }
    }
    Ok(false)
}

pub(super) fn patch_edges(
    dir: &Path,
    record: &mut TaskRecord,
    additions: Vec<String>,
    removals: Vec<String>,
) -> Result<()> {
    if additions.is_empty() && removals.is_empty() {
        return Ok(());
    }
    for id in &removals {
        paths::validate_task_id(id)?;
    }
    for id in &additions {
        paths::validate_task_id(id)?;
        if removals.contains(id) {
            continue;
        }
        anyhow::ensure!(id != &record.id, "task `{id}` cannot block itself");
        let blocker = load_record_for_read(dir, id).with_context(|| {
            format!("validate blocker `{id}` in this task lane. Use its full task id and fetch the lane first")
        })?;
        anyhow::ensure!(
            !reaches(dir, blocker, &record.id)?,
            "dependency cycle: task `{id}` already depends on `{}` through blockers or task parents",
            record.id
        );
    }
    for (ids, removing) in [(&additions, false), (&removals, true)] {
        for id in ids {
            let added = format!("blocker_added:{id}");
            let removed = format!("blocker_removed:{id}");
            let previous = record
                .field_marks
                .get(&added)
                .copied()
                .unwrap_or(0)
                .max(record.field_marks.get(&removed).copied().unwrap_or(0));
            record.field_marks.insert(
                if removing { removed } else { added },
                now_ms().max(previous.saturating_add(1)),
            );
        }
    }
    if record.status == TaskStatus::Blocked {
        record.status = TaskStatus::Open;
        stamp_mark(record, MARK_STATUS);
    }
    Ok(())
}

pub fn dependency_statuses(records: &mut [TaskRecord]) {
    dependency_statuses_with(records, &BTreeSet::new());
}

/// [`dependency_statuses`] where `outside` names terminal blockers that are
/// not among `records`.
pub fn dependency_statuses_with(records: &mut [TaskRecord], outside: &BTreeSet<String>) {
    let mut terminal: BTreeSet<_> = records
        .iter()
        .filter(|t| t.status.is_terminal())
        .map(|t| t.id.clone())
        .collect();
    terminal.extend(outside.iter().cloned());
    for task in records {
        let blockers = task.blockers();
        if task.status.is_terminal() || blockers.is_empty() {
            continue;
        }
        if blockers.iter().any(|id| !terminal.contains(id)) {
            task.status = TaskStatus::Blocked;
        } else if task.status == TaskStatus::Blocked {
            task.status = TaskStatus::Open;
        }
    }
}
