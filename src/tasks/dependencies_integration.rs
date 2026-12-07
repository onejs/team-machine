use crate::tasks::{self, TaskPatch, TaskRecord, TaskStatus};

#[test]
fn task_dependency_edits_reject_cycles_and_publish_unblocks() {
    {
        let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
        let dir = tempfile::tempdir().unwrap();
        let create = |title: &str, parent: Option<&TaskRecord>| {
            tasks::create(
                dir.path(),
                None,
                TaskPatch {
                    title: Some(title.into()),
                    parent_id: parent.map(|task| task.id.clone()),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let lane = create("lane", None);
        let series = create("series", Some(&lane));
        let piece = create("piece", Some(&series));
        let peer = create("peer", None);
        let depends_on = |task: &TaskRecord, blocker: &TaskRecord| {
            tasks::apply_patch(
                dir.path(),
                &task.id,
                TaskPatch {
                    add_blockers: vec![blocker.id.clone()],
                    ..Default::default()
                },
            )
        };

        let error = depends_on(&lane, &piece).unwrap_err().to_string();
        assert!(error.contains("dependency cycle") && error.contains(&piece.id));
        depends_on(&peer, &piece).unwrap();
        let error = depends_on(&series, &peer).unwrap_err().to_string();
        assert!(error.contains("dependency cycle") && error.contains(&peer.id));
        let error = tasks::apply_patch(
            dir.path(),
            &series.id,
            TaskPatch {
                parent_id: Some(peer.id.clone()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("dependency cycle") && error.contains(&peer.id));
        let series = tasks::load_record_for_read(dir.path(), &series.id).unwrap();
        assert!(series.blockers().is_empty());
        assert_eq!(series.parent_id.as_deref(), Some(lane.id.as_str()));
    }

    {
        let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
        let dir = tempfile::tempdir().unwrap();
        let make = |id: &str| {
            let record: TaskRecord =
                serde_json::from_value(serde_json::json!({"id": id, "title": id})).unwrap();
            tasks::write_record(dir.path(), &record).unwrap();
            record
        };
        let a = make("t-a");
        let b = make("t-b");
        let edge = |blocker: &str| TaskPatch {
            add_blockers: vec![blocker.into()],
            ..Default::default()
        };
        tasks::apply_patch(dir.path(), &b.id, edge(&a.id)).unwrap();
        let c = tasks::create(
            dir.path(),
            None,
            TaskPatch {
                title: Some("dependent".into()),
                status: Some(TaskStatus::Blocked),
                add_blockers: vec![b.id.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(c.blockers(), [b.id.clone()]);
        let ordinary_record: TaskRecord =
            serde_json::from_value(serde_json::to_value(&c).unwrap()).unwrap();
        tasks::write_record(dir.path(), &ordinary_record).unwrap();
        assert_eq!(
            tasks::load_record_for_read(dir.path(), &c.id)
                .unwrap()
                .blockers(),
            [b.id.clone()]
        );
        tasks::apply_patch(dir.path(), &c.id, edge(&b.id)).unwrap();
        assert!(
            tasks::apply_patch(dir.path(), &a.id, edge(&c.id))
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
        assert!(tasks::apply_patch(dir.path(), &a.id, edge(&a.id)).is_err());
        assert!(tasks::apply_patch(dir.path(), &a.id, edge("t-missing")).is_err());
        let mut snapshot = tasks::scan(dir.path(), None);
        tasks::dependency_statuses(&mut snapshot);
        assert_eq!(
            snapshot.iter().find(|t| t.id == b.id).unwrap().status,
            TaskStatus::Blocked
        );
        let before = std::fs::read(dir.path().join(format!("{}.md", b.id))).unwrap();
        tasks::apply_patch(
            dir.path(),
            &a.id,
            TaskPatch {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();
        let mut snapshot = tasks::scan(dir.path(), None);
        tasks::dependency_statuses(&mut snapshot);
        assert_eq!(
            snapshot.iter().find(|t| t.id == b.id).unwrap().status,
            TaskStatus::Open
        );
        assert_eq!(
            before,
            std::fs::read(dir.path().join(format!("{}.md", b.id))).unwrap()
        );
        let stale = tasks::load_record_for_read(dir.path(), &c.id).unwrap();
        let removed = tasks::apply_patch(
            dir.path(),
            &c.id,
            TaskPatch {
                remove_blockers: vec![b.id.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(removed.blockers().is_empty());
        assert!(
            super::merge_records(stale.clone(), removed.clone())
                .blockers()
                .is_empty()
        );
        assert!(
            removed
                .field_marks
                .contains_key(&format!("blocker_removed:{}", b.id))
        );
        let readded = tasks::apply_patch(dir.path(), &c.id, edge(&b.id)).unwrap();
        assert_eq!(readded.blockers(), [b.id.clone()]);
        assert_eq!(
            super::merge_records(removed, readded.clone()).blockers(),
            [b.id.clone()]
        );
        tasks::apply_patch(
            dir.path(),
            &b.id,
            TaskPatch {
                status: Some(TaskStatus::Canceled),
                ..Default::default()
            },
        )
        .unwrap();
        let mut snapshot = tasks::scan(dir.path(), None);
        tasks::dependency_statuses(&mut snapshot);
        assert_eq!(
            snapshot.iter().find(|t| t.id == c.id).unwrap().status,
            TaskStatus::Open
        );
        let mut loaded = tasks::load_record_for_read(dir.path(), &c.id).unwrap();
        loaded.status = TaskStatus::Canceled;
        tasks::write_record(dir.path(), &loaded).unwrap();
        assert_eq!(
            tasks::load_record_for_read(dir.path(), &c.id)
                .unwrap()
                .status,
            TaskStatus::Canceled
        );
    }
}
