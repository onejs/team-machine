use super::*;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn seed_git_repo(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q"]);
    crate::test_env::isolate_git_hooks(repo);
    git(repo, &["config", "user.email", "tasks@test.local"]);
    git(repo, &["config", "user.name", "Task Test"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("README.md"), "seed\n").unwrap();
    git(repo, &["add", "README.md"]);
    git(repo, &["commit", "-qm", "seed"]);
    git_task_fixture(repo);
}

fn sample() -> TaskRecord {
    TaskRecord {
        id: "t-abc-1".to_string(),
        title: "Fix send tap regression".to_string(),
        status: TaskStatus::InProgress,
        body: "Repro: build 61, tapping send does nothing.\nAcceptance: tap sends.".to_string(),
        active_form: Some("Fixing send tap regression".to_string()),
        owner_status: None,
        placement: None,
        assignees: vec!["ab-mr00fogr-44978".to_string()],
        labels: vec!["mobile".to_string(), "regression".to_string()],
        priority: Some(3),
        parent_id: None,
        project: Some("proj-x".to_string()),
        origin_project: Some("proj-x".to_string()),
        backend: "file".to_string(),
        claimed_by: Some("ab-mr00fogr-44978".to_string()),
        claimed_at: Some(123),
        claimed_by_machine: Some("mc-test-holder".to_string()),
        sessions: vec!["ab-mr00fogr-44978".to_string()],
        commits: vec!["6e77f8b2".to_string()],
        recovery_ref: None,
        evidence: TaskEvidence::default(),
        created_at: 100,
        updated_at: 200,
        links: Vec::new(),
        extra: BTreeMap::new(),
        field_marks: BTreeMap::new(),
    }
}

#[test]
fn task_reads_discard_retired_extra() {
    let record = sample();
    let mut stored = serde_json::to_value(&record).unwrap();
    stored["extra"] = serde_json::json!({
        "lane_memory": {"text": "", "updated_at": 100},
        "queue_order": {"value": 2.0, "updated_at": 200}
    });
    let yaml = serde_yaml::to_string(&stored).unwrap();
    for loaded in [
        parse(&format!("---\n{yaml}---\n")).unwrap(),
        serde_json::from_value(stored).unwrap(),
    ] {
        assert_eq!(loaded.extra.len(), 1);
        assert_eq!(loaded.queue_order(), Some(2.0));
    }
}

#[test]
fn task_mirror_reuses_bookkeeping_changes_and_observes_claim_edits() {
    let dir = tempfile::tempdir().unwrap();
    let mut record = sample();
    revert_claim_in_place(&mut record);
    write_cache_record(dir.path(), &record).unwrap();
    let before = mirror_scan(dir.path(), Some("project"));
    assert!(!mirror_scan_has_claims(dir.path()));

    fs::write(dir.path().join(".notes-sync-stamp"), "1").unwrap();
    let directory = fs::File::open(dir.path()).unwrap();
    directory
        .set_modified(SystemTime::now() - Duration::from_secs(10))
        .unwrap();
    let after = mirror_scan(dir.path(), Some("project"));
    assert!(Arc::ptr_eq(&before.records, &after.records));

    record.claimed_by = Some("claimant".into());
    write_cache_record(dir.path(), &record).unwrap();
    assert!(mirror_scan_has_claims(dir.path()));

    revert_claim_in_place(&mut record);
    let path = paths::task_record_path(dir.path(), &record.id).unwrap();
    fs::write(&path, to_file_string(&record).unwrap()).unwrap();
    mirror_scan_cache()
        .lock()
        .unwrap()
        .get_mut(dir.path())
        .unwrap()
        .verified_at -= MIRROR_RESCAN;
    assert!(!mirror_scan_has_claims(dir.path()));

    fs::remove_file(path).unwrap();
    assert!(mirror_scan(dir.path(), Some("project")).records.is_empty());
}

#[test]
fn task_merge_preserves_latest_revisions_and_claim_authority() {
    {
        let mut left = sample();
        let mut right = left.clone();
        let mut requests = Vec::new();
        for index in 0..40 {
            let patch = TaskPatch {
                title: Some(format!("title {index}")),
                ..Default::default()
            };
            let request =
                UpdateRequest::new(&format!("t-request-{index}"), &patch, None, false).unwrap();
            record_update_request(
                if index % 2 == 0 {
                    &mut left
                } else {
                    &mut right
                },
                &request,
            );
            requests.push(request);
        }
        let left = parse(&to_file_string(&left).unwrap()).unwrap();
        let right = parse(&to_file_string(&right).unwrap()).unwrap();
        for merged in [
            merge_records(left.clone(), right.clone()),
            merge_records(right.clone(), left.clone()),
        ] {
            let merged = parse(&to_file_string(&merged).unwrap()).unwrap();
            for request in &requests {
                assert!(update_already_applied(&merged, Some(request)).unwrap());
            }
            let conflicting = UpdateRequest::new(
                "t-request-0",
                &TaskPatch {
                    title: Some("different".into()),
                    ..Default::default()
                },
                None,
                false,
            )
            .unwrap();
            assert!(update_already_applied(&merged, Some(&conflicting)).is_err());
        }
    }

    // An unlinked commit stays unlinked when a stale copy that still lists
    // it merges back in, concurrent unrelated links survive the same merge,
    // and a link made after the unlink wins again.
    {
        let dir = tempfile::tempdir().unwrap();
        let created = create(
            dir.path(),
            None,
            TaskPatch {
                title: Some("stale merge".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let bad = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let keep = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let concurrent = "cccccccccccccccccccccccccccccccccccccccc";
        link_commit(dir.path(), &created.id, bad).unwrap();
        link_commit(dir.path(), &created.id, keep).unwrap();
        let stale = load_record(dir.path(), &created.id).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let unlinked = unlink_commit(dir.path(), &created.id, bad).unwrap();
        assert_eq!(unlinked.commits, [keep]);
        for (first, second) in [
            (stale.clone(), unlinked.clone()),
            (unlinked.clone(), stale.clone()),
        ] {
            assert_eq!(
                merge_records(first, second).commits,
                [keep],
                "the stale copy must not bring the unlinked sha back"
            );
        }
        let mut fork = stale.clone();
        fork.commits.push(concurrent.to_string());
        let merged = merge_records(unlinked.clone(), fork);
        assert!(!merged.commits.contains(&bad.to_string()));
        assert!(merged.commits.contains(&keep.to_string()));
        assert!(merged.commits.contains(&concurrent.to_string()));
        std::thread::sleep(std::time::Duration::from_millis(2));
        let relinked = link_commit(dir.path(), &created.id, bad).unwrap();
        let mut merged = merge_records(unlinked, relinked).commits;
        merged.sort();
        assert_eq!(merged, [bad, keep]);
    }

    {
        let tmp = tempfile::tempdir().unwrap();
        let task = create(
            tmp.path(),
            None,
            TaskPatch {
                title: Some("contested".into()),
                ..Default::default()
            },
        )
        .unwrap();
        claim_unheld(tmp.path(), &task.id, "s-first", None).unwrap();
        let error = claim_unheld(tmp.path(), &task.id, "s-second", None).unwrap_err();
        assert!(format!("{error:#}").contains("claimed by s-first"));
        assert_eq!(
            load_record(tmp.path(), &task.id)
                .unwrap()
                .claimed_by
                .as_deref(),
            Some("s-first")
        );
        // the holder reclaiming its own task is a no-op, and a release frees it
        claim_unheld(tmp.path(), &task.id, "s-first", None).unwrap();
        release(tmp.path(), &task.id).unwrap();
        claim_unheld(tmp.path(), &task.id, "s-second", None).unwrap();
        // a spawner hands its own claim to the session it launches, and
        // no other spawner can hand over a claim it does not hold
        claim_unheld(tmp.path(), &task.id, "s-child", Some("s-second")).unwrap();
        let error =
            claim_unheld(tmp.path(), &task.id, "s-other-child", Some("s-other")).unwrap_err();
        assert!(format!("{error:#}").contains("claimed by s-child"));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let record = create(
            dir.path(),
            None,
            TaskPatch {
                title: Some("succession".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let before = claim_unheld(dir.path(), &record.id, "predecessor", None).unwrap();
        let mut transfers = Vec::new();
        transfer_claim(
            dir.path(),
            &record.id,
            "predecessor",
            "successor",
            &mut transfers,
        )
        .unwrap();
        let after = load_record(dir.path(), &record.id).unwrap();
        assert_eq!(after.claimed_by.as_deref(), Some("successor"));
        assert!(after.sessions.contains(&"successor".into()));
        apply_patch(
            dir.path(),
            &record.id,
            TaskPatch {
                body: Some("foreign body".into()),
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
        rollback_claim_transfer(&transfers[0]).unwrap();
        let restored = load_record(dir.path(), &record.id).unwrap();
        assert_eq!(restored.claimed_by, before.claimed_by);
        assert_eq!(restored.claimed_at, before.claimed_at);
        assert_eq!(restored.body, "foreign body");
        assert_eq!(restored.status, TaskStatus::Blocked);
        transfer_claim(
            dir.path(),
            &record.id,
            "predecessor",
            "successor",
            &mut transfers,
        )
        .unwrap();
        release(dir.path(), &record.id).unwrap();
        claim_unheld(dir.path(), &record.id, "foreign-owner", None).unwrap();
        let foreign = load_record(dir.path(), &record.id).unwrap();
        rollback_claim_transfer(&transfers[1]).unwrap();
        assert_eq!(load_record(dir.path(), &record.id).unwrap(), foreign);
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let record = create(
            dir.path(),
            None,
            TaskPatch {
                title: Some("changed owner".into()),
                ..Default::default()
            },
        )
        .unwrap();
        claim_unheld(dir.path(), &record.id, "foreign", None).unwrap();
        let mut transfers = Vec::new();
        let path = paths::task_record_path(dir.path(), &record.id).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(
            transfer_claim(
                dir.path(),
                &record.id,
                "predecessor",
                "successor",
                &mut transfers
            )
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(transfers.is_empty());
        release(dir.path(), &record.id).unwrap();
        claim_unheld(dir.path(), &record.id, "predecessor", None).unwrap();
        apply_patch(
            dir.path(),
            &record.id,
            TaskPatch {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();
        let before = fs::read(&path).unwrap();
        assert!(
            transfer_claim(
                dir.path(),
                &record.id,
                "predecessor",
                "successor",
                &mut transfers
            )
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(transfers.is_empty());
    }
}

#[test]
fn task_lookup_resolves_canonical_id_and_rejects_ambiguous_prefixes() {
    {
        assert_eq!(
            OwnerReport::parse("WoRkInG implementing the fix").unwrap(),
            OwnerReport::Working("implementing the fix".into())
        );
        assert_eq!(
            OwnerReport::parse("working").unwrap(),
            OwnerReport::Working(String::new())
        );
        assert_eq!(OwnerStatus::parse("blocked").unwrap().display(), "blocked");
        assert!(OwnerStatus::parse("working: implementing the fix").is_err());
        let blocked = OwnerStatus::parse("blocked: waiting on CI").expect("parse");
        assert_eq!(blocked.state, OwnerState::Blocked);
        assert_eq!(blocked.text, "waiting on CI");
        assert!(blocked.updated_at > 0);
        // the colon is optional; case does not matter.
        let needs = OwnerStatus::parse("Needs review from Alex").expect("parse");
        assert_eq!(needs.state, OwnerState::Needs);
        assert_eq!(needs.text, "review from Alex");
        let landed = OwnerStatus::parse("LANDED: 6e77f8b2 on main").expect("parse");
        assert_eq!(landed.state, OwnerState::Landed);
        for bad in [
            "flying: somewhere",
            "needs",
            "needs:",
            "landed:   ",
            "blocked: first\nsecond",
            "needs: has\rcarriage",
            "",
        ] {
            assert!(
                OwnerStatus::parse(bad).is_err(),
                "accepted a bad owner line: {bad:?}"
            );
        }
        let long = format!("landed: {}", "x".repeat(OWNER_STATUS_MAX_LEN + 1));
        assert!(OwnerStatus::parse(&long).is_err());
        let max = format!("landed: {}", "x".repeat(OWNER_STATUS_MAX_LEN));
        assert_eq!(
            OwnerStatus::parse(&max).expect("max").text.len(),
            OWNER_STATUS_MAX_LEN
        );
    }

    {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("current");
        let configured = temp.path().join("other-project");
        lookup_fixture(&configured, "t-prefix-123");
        let (dir, id) =
            locate_in_lanes(vec![primary], "t-prefix", || Ok(vec![configured.clone()])).unwrap();
        assert_eq!(id, "t-prefix-123");
        apply_patch(
            &dir,
            &id,
            TaskPatch {
                title: Some("Updated via resolved prefix".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            load_record(&dir, "t-prefix-123").unwrap().title,
            "Updated via resolved prefix"
        );
        assert!(!paths::task_record_path(&dir, "t-prefix").unwrap().exists());
    }

    {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("current");
        let configured = temp.path().join("other-project");
        lookup_fixture(&primary, "t-prefix-123");
        lookup_fixture(&configured, "t-prefix-456");
        let error = locate_in_lanes(vec![primary], "t-prefix", || Ok(vec![configured]))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "ambiguous task prefix `t-prefix`: t-prefix-123, t-prefix-456"
        );
    }
}

#[test]
fn task_storage_keeps_updates_and_recovers_concurrent_publication() {
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let created = create(
            dir.path(),
            Some("proj-x"),
            TaskPatch {
                title: Some("Do a thing".to_string()),
                add_labels: vec!["infra".to_string()],
                ..Default::default()
            },
        )
        .expect("create");
        assert_eq!(created.status, TaskStatus::Open);
        assert_eq!(created.project.as_deref(), Some("proj-x"));

        // the file exists and scan finds exactly it.
        let scanned = scan(dir.path(), Some("proj-x"));
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].id, created.id);
        assert_eq!(scanned[0].origin_project.as_deref(), Some("proj-x"));
        assert!(scanned[0].is_cloud_authority());
        let remote = scan(dir.path(), Some("proj-y"));
        assert_eq!(remote[0].project.as_deref(), Some("proj-y"));
        assert_eq!(remote[0].origin_project.as_deref(), Some("proj-x"));
        assert!(!remote[0].is_cloud_authority());

        // update mutates and persists.
        let updated = apply_patch(
            dir.path(),
            &created.id,
            TaskPatch {
                status: Some(TaskStatus::Blocked),
                add_labels: vec!["infra".to_string(), "urgent".to_string()],
                ..Default::default()
            },
        )
        .expect("update");
        assert_eq!(updated.status, TaskStatus::Blocked);
        // "infra" was already present — union dedupes.
        assert_eq!(
            updated.labels,
            vec!["infra".to_string(), "urgent".to_string()]
        );
    }

    {
        use std::sync::Arc;
        use std::thread;

        let dir = tempfile::tempdir().expect("tempdir");
        let lane = Arc::new(dir.path().to_path_buf());
        let created = create(
            &lane,
            None,
            TaskPatch {
                title: Some("Contended".to_string()),
                body: Some("Start.".to_string()),
                ..Default::default()
            },
        )
        .expect("create");
        let id = created.id.clone();
        // every writer goes through the real load + mutate + write under the
        // task lock, so no append may drop another's paragraph.
        let handles: Vec<_> = (0..8)
            .map(|n| {
                let (lane, id) = (Arc::clone(&lane), id.clone());
                thread::spawn(move || {
                    apply_patch(
                        &lane,
                        &id,
                        TaskPatch {
                            append_body: Some(format!("note-{n}")),
                            ..Default::default()
                        },
                    )
                    .expect("concurrent append")
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("append thread");
        }
        let body = load_record(&lane, &id).unwrap().body;
        let mut paragraphs: Vec<&str> = body.split("\n\n").collect();
        paragraphs.sort_unstable();
        let mut expected = vec!["Start."];
        let notes: Vec<String> = (0..8).map(|n| format!("note-{n}")).collect();
        expected.extend(notes.iter().map(String::as_str));
        expected.sort_unstable();
        assert_eq!(paragraphs, expected);
    }

    // The full lease matrix on the pure decision: live always keeps, dead
    // releases only its own machine's sessions, unknown keeps unless its
    // attributed machine is revoked.
    {
        let revoked = |machine: &str| machine == "mc-gone";
        let live = HolderLiveness::Live;
        let dead_self = HolderLiveness::Dead {
            machine_id: Some("mc-self".to_string()),
        };
        let dead_legacy = HolderLiveness::Dead { machine_id: None };
        let dead_foreign = HolderLiveness::Dead {
            machine_id: Some("mc-foreign".to_string()),
        };
        let dead_gone = HolderLiveness::Dead {
            machine_id: Some("mc-gone".to_string()),
        };
        let unknown = HolderLiveness::Unknown;
        // live holders keep their claim whatever the attribution says.
        assert!(!claim_should_release(
            Some("mc-self"),
            &live,
            Some("mc-self"),
            &revoked
        ));
        assert!(!claim_should_release(
            Some("mc-foreign"),
            &live,
            Some("mc-self"),
            &revoked
        ));
        // dead holders release when the session is ours.
        assert!(claim_should_release(
            Some("mc-self"),
            &dead_self,
            Some("mc-self"),
            &revoked
        ));
        assert!(claim_should_release(
            None,
            &dead_legacy,
            Some("mc-self"),
            &revoked
        ));
        // a dead record owned elsewhere is that machine's verdict to make.
        assert!(!claim_should_release(
            Some("mc-foreign"),
            &dead_foreign,
            Some("mc-self"),
            &revoked
        ));
        assert!(claim_should_release(
            Some("mc-gone"),
            &dead_gone,
            Some("mc-self"),
            &revoked
        ));
        // unknown holders keep the claim: absence is not death.
        assert!(!claim_should_release(
            None,
            &unknown,
            Some("mc-self"),
            &revoked
        ));
        assert!(!claim_should_release(
            Some("mc-self"),
            &unknown,
            Some("mc-self"),
            &revoked
        ));
        assert!(!claim_should_release(
            Some("mc-foreign"),
            &unknown,
            Some("mc-self"),
            &revoked
        ));
        // unless the attributed machine is positively gone.
        assert!(claim_should_release(
            Some("mc-gone"),
            &unknown,
            Some("mc-self"),
            &revoked
        ));
        // without a self identity the home comparison degrades to keeping,
        // but the revoked fallback still releases true orphans.
        assert!(!claim_should_release(
            Some("mc-self"),
            &dead_self,
            None,
            &revoked
        ));
        assert!(claim_should_release(
            Some("mc-gone"),
            &unknown,
            None,
            &revoked
        ));
    }
}

// claim-only view of the shared ownership transfer, for receipt tests.
fn transfer_claim(
    dir: &Path,
    task_id: &str,
    predecessor: &str,
    successor: &str,
    transfers: &mut Vec<ClaimTransfer>,
) -> Result<()> {
    // the census saw the predecessor's claim; the writer re-checks it.
    let mut observed = load_record(dir, task_id)?;
    observed.claimed_by = Some(predecessor.to_string());
    transfer_ownership(
        dir,
        &observed,
        predecessor,
        successor,
        None,
        transfers,
        &mut Vec::new(),
    )
    .map(|_| ())
}

#[test]
fn task_batch_ref_conflict_preserves_all_records() {
    if crate::test_env::run_in_isolated_process() {
        return;
    }
    let (_env, _home) = crate::test_env::EnvGuard::isolated_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    seed_git_repo(&repo);
    let dir = project_dir_for_cwd(&repo);
    let lane = git_lane(&dir).unwrap();
    let mut updates = Vec::new();
    for title in ["first", "second"] {
        let mut record = create(
            &dir,
            None,
            TaskPatch {
                title: Some(title.into()),
                add_assignees: vec!["coholder".into()],
                ..Default::default()
            },
        )
        .unwrap();
        record.body = "batch edit".into();
        stamp_mark(&mut record, MARK_BODY);
        updates.push(record);
    }
    let first_ref = format!("{TASK_REF_PREFIX}{}", updates[0].id);
    let second_ref = format!("{TASK_REF_PREFIX}{}", updates[1].id);
    let second_before = git(&repo, &["rev-parse", &second_ref]);
    let mut competitor = load_record(&dir, &updates[0].id).unwrap();
    competitor.assignees.push("concurrent-holder".into());
    stamp_mark(&mut competitor, "assigned:concurrent-holder");
    let competitor_oid = hash_task_blob(&lane, &competitor).unwrap();
    let real_git = first_unguarded_git(temp.path()).unwrap();
    let gate = GitGate::install().unwrap();
    let worker_lane = lane.clone();
    let worker_updates = updates.clone();
    let mut raced = false;
    let error = gate.run_observing_git(
        &dir,
        move |_| Ok(update_task_storage_once(&worker_lane, &worker_updates, false).unwrap_err()),
        |args| {
            if !raced && args.ends_with("update-ref --stdin") {
                let output = Command::new(&real_git)
                    .arg(format!("--git-dir={}", lane.git_dir.display()))
                    .args(["update-ref", &first_ref, &competitor_oid])
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
                raced = true;
            }
        },
    );
    assert!(raced);
    assert!(!is_git_timeout(&error));
    drop(gate);
    assert_eq!(git(&repo, &["rev-parse", &first_ref]), competitor_oid);
    assert_eq!(git(&repo, &["rev-parse", &second_ref]), second_before);
    {
        let _expired = TaskWriteDeadline(WRITE_DEADLINE.replace(Some(WriteDeadline {
            at: Instant::now(),
            budget: Duration::ZERO,
        })));
        let error = update_task_storage(&lane, &updates, false).unwrap_err();
        assert!(is_git_timeout(&error));
    }
    assert_eq!(git(&repo, &["rev-parse", &first_ref]), competitor_oid);
    assert_eq!(git(&repo, &["rev-parse", &second_ref]), second_before);
    {
        let _deadline = task_write_deadline();
        update_task_storage(&lane, &updates, false).unwrap();
    }
    for record in updates {
        let stored = parse(&git(
            &repo,
            &["show", &format!("{TASK_REF_PREFIX}{}", record.id)],
        ))
        .unwrap();
        assert_eq!(stored.body, "batch edit");
        assert!(stored.assignees.contains(&"coholder".into()));
        if stored.id == competitor.id {
            assert!(stored.assignees.contains(&"concurrent-holder".into()));
        }
    }
}

fn archive_test_lanes(temp: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let source = temp.join("source");
    let remote = temp.join("remote.git");
    let clone = temp.join("clone");
    seed_git_repo(&source);
    git(temp, &["init", "-q", "--bare", remote.to_str().unwrap()]);
    git(
        &source,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&source, &["push", "-qu", "origin", "HEAD:refs/heads/main"]);
    git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(
        temp,
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git_task_fixture(&clone);
    (source, remote, clone)
}

/// Converge one task's ref onto the remote through the real engine, then
/// assert it landed. Deterministic in a single call: test triggers spawn
/// this test binary (which no-ops), so nothing races the inline sync,
/// and the engine's own refresh-merge-retry converges the lease races a
/// test step can construct.
fn sync_push_and_expect_landed_for_test(dir: &Path, task_id: &str) {
    let lane = git_lane(dir).expect("git lane marker");
    let remote = lane.remote.clone().expect("test lane remote");
    let task_ref = format!("{TASK_REF_PREFIX}{task_id}");
    lane_sync_full(dir, &lane, &[task_id.to_string()]).expect("lane sync converges");
    let local = git_stdout(&lane, &["rev-parse", "--verify", &task_ref])
        .unwrap()
        .expect("local ref");
    let landed = git_output(&lane, &["ls-remote", &remote, &task_ref])
        .map(|output| String::from_utf8_lossy(&output.stdout).contains(&local))
        .unwrap_or(false);
    assert!(landed, "task {task_id} never landed on {remote}");
}

fn lookup_fixture(dir: &Path, id: &str) {
    let mut record = sample();
    record.id = id.into();
    write_record(dir, &record).unwrap();
}

#[test]
fn locate_for_cwd_fetches_a_task_pushed_from_another_clone() {
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let remote = temp.path().join("remote.git");
    let clone = temp.path().join("clone");
    seed_git_repo(&source);
    git(
        temp.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    git(
        &source,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&source, &["push", "-qu", "origin", "HEAD:refs/heads/main"]);
    git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(
        temp.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(
        &clone,
        &[
            "config",
            "--add",
            "remote.origin.fetch",
            &format!("+{}", task_fetch_refspec("origin")),
        ],
    );

    git_task_fixture(&clone);
    let clone_dir = project_dir_for_mirror(&clone);
    let clone_lane = git_lane(&clone_dir).unwrap();
    assert!(!fetch_due(&clone_lane, "origin"));

    let source_lane = project_dir_for_cwd(&source);
    let task = create(
        &source_lane,
        None,
        TaskPatch {
            title: Some("Arrive through an on-miss fetch".into()),
            ..Default::default()
        },
    )
    .unwrap();
    sync_push_and_expect_landed_for_test(&source_lane, &task.id);

    // a fresh lane snapshot cannot contain a task published after that fetch.
    assert!(!fetch_due(&clone_lane, "origin"));
    assert!(find_cached(std::slice::from_ref(&clone_dir), &task.id).is_none());
    let (found, resolved_id) = locate_for_cwd(&clone, &task.id)
        .expect("locate_for_cwd must fetch on a cache miss before giving up");
    let record = load_record(&found, &resolved_id).unwrap();
    assert_eq!(record.title, "Arrive through an on-miss fetch");
}

thread_local! {
    pub(super) static BEFORE_LOCAL_REF_LOCK: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

static HOLE_TAG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// a loopback endpoint whose caller controls when pending Git requests end.
/// the path is unique per hole, so a test can tell its own Git's request
/// apart from any foreign connection the box delivers to the same port.
/// returns the listener, the remote url, and the request prefix our Git sends.
fn black_hole() -> (std::net::TcpListener, String, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind black hole");
    let port = listener.local_addr().expect("black hole port").port();
    let tag = HOLE_TAG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = format!("/hang-{}-{tag}.git", std::process::id());
    let url = format!("http://127.0.0.1:{port}{path}");
    (listener, url, format!("GET {path}/info/refs?"))
}

/// wait, bounded by `budget`, for our own Git's request on a black hole.
/// the first accepted connection is not necessarily Git's: the daemon's
/// local-server scan silently gates every listening loopback port
/// (connect + close, zero bytes), so a foreign first connection is routine
/// rather than a failure. skip anything that is not our exact request and
/// keep waiting; exhausting the budget fails loudly with what was seen, so
/// a Git that never sends still fails instead of hanging. a connection
/// silent past a few seconds is not our Git (it sends on connect), so each
/// read is capped well inside the remaining budget to keep draining.
async fn accept_git_request(
    listener: &tokio::net::TcpListener,
    expected_prefix: &str,
    budget: Duration,
) -> (std::net::TcpStream, String) {
    use tokio::io::AsyncBufReadExt;

    let deadline = Instant::now() + budget;
    let mut skipped: Vec<String> = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!(
                "timed out after {budget:?} waiting for {expected_prefix:?}; skipped: {skipped:?}"
            );
        }
        let (stream, peer) = match tokio::time::timeout(remaining, listener.accept()).await {
            Ok(Ok((stream, peer))) => (stream, peer),
            Ok(Err(error)) => panic!("black hole accept failed: {error}"),
            Err(_) => continue,
        };
        let mut reader = tokio::io::BufReader::new(stream);
        let mut line = String::new();
        let read_budget = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(5));
        match tokio::time::timeout(read_budget, reader.read_line(&mut line)).await {
            Ok(Ok(_)) if line.starts_with(expected_prefix) => {
                let stream = reader.into_inner().into_std().unwrap();
                stream.set_nonblocking(false).unwrap();
                return (stream, line);
            }
            Ok(Ok(_)) => {
                line.truncate(120);
                if skipped.len() < 50 {
                    skipped.push(format!("{peer} sent {line:?}"));
                }
            }
            Ok(Err(error)) => {
                if skipped.len() < 50 {
                    skipped.push(format!("{peer} read error: {error}"));
                }
            }
            Err(_) => {
                if skipped.len() < 50 {
                    skipped.push(format!("{peer} read timed out"));
                }
            }
        }
    }
}

#[test]
fn task_write_returns_without_waiting_on_a_stalled_remote() {
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    let _env = crate::test_env::EnvGuard::new();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    seed_git_repo(&repo);
    git(&repo, &["config", "http.proxy", ""]);
    let (hole, url, expected_prefix) = black_hole();
    git(&repo, &["remote", "add", "origin", &url]);
    let lane = project_dir_for_cwd(&repo);
    let git_lane = git_lane(&lane).expect("lane marker");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap();
    hole.set_nonblocking(true).unwrap();
    std::thread::scope(|scope| {
        let worker =
            scope.spawn(|| task_sync_worker(&git_lane.git_dir, git_lane.remote.as_deref(), &[]));
        let (stalled, request) = runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(hole).unwrap();
            accept_git_request(&listener, &expected_prefix, Duration::from_secs(10)).await
        });
        // the listener is gone, so subsequent requests fail instead of hanging.
        assert!(
            request.starts_with(&expected_prefix),
            "our git's request: {request}"
        );
        assert!(!worker.is_finished(), "sync must still be stalled");

        let task = create(
            &lane,
            None,
            TaskPatch {
                title: Some("Return while sync is stalled".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!worker.is_finished(), "create waited for sync");
        apply_patch(
            &lane,
            &task.id,
            TaskPatch {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!worker.is_finished(), "patch waited for sync");
        link_session(&lane, &task.id, "ab-fast-1").unwrap();
        assert!(!worker.is_finished(), "link waited for sync");
        let back = load_record(&lane, &task.id).unwrap();
        assert_eq!(back.status, TaskStatus::InProgress);
        assert!(back.sessions.contains(&"ab-fast-1".to_string()));
        // drop, not shutdown: shutdown fails with ENOTCONN on macos once git
        // has closed its end, while dropping still sends git EOF.
        drop(stalled);
        assert_eq!(worker.join().unwrap(), 1, "closed remote must fail sync");
    });
}

#[test]
fn sync_worker_delivers_a_detached_write() {
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let remote = temp.path().join("remote.git");
    seed_git_repo(&source);
    git(
        temp.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    git(
        &source,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    let lane = project_dir_for_cwd(&source);
    let task = create(
        &lane,
        None,
        TaskPatch {
            title: Some("Arrive detached".into()),
            ..Default::default()
        },
    )
    .unwrap();
    // The write returned after local IO (its trigger spawned this test
    // binary, which no-ops). Running the worker body — the same code the
    // detached production worker runs — converges the ref.
    let git_lane = git_lane(&lane).expect("lane marker");
    let code = task_sync_worker(
        &git_lane.git_dir,
        git_lane.remote.as_deref(),
        &[task.id.clone()],
    );
    assert_eq!(code, 0);
    let task_ref = format!("{TASK_REF_PREFIX}{}", task.id);
    let landed = Command::new("git")
        .arg("-C")
        .arg(&remote)
        .args(["rev-parse", "--verify", &task_ref])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    assert!(landed, "the worker lands the ref");
}

#[test]
fn claim_receipt_binds_canonical_requested_identity() {
    if crate::test_env::run_in_isolated_process() {
        return;
    }
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    for mode in [
        "canonical",
        "metadata",
        "foreign",
        "stale-time",
        "stale-mark",
        "machine",
        "patch",
        "unconfirmed",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (source, remote, _) = archive_test_lanes(temp.path());
        let dir = project_dir_for_cwd(&source);
        let task = create(
            &dir,
            None,
            TaskPatch {
                title: Some("before claim".into()),
                add_labels: vec!["alpha".into(), "beta".into()],
                ..Default::default()
            },
        )
        .unwrap();
        publish_acked(&dir, std::slice::from_ref(&task.id)).unwrap();
        let target = format!("{TASK_REF_PREFIX}{}", task.id);
        let hooks = remote.join("hooks");
        git(
            &remote,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        let hook = hooks.join("pre-receive");
        let requests = remote.join("requests");
        // this competing writer publishes the received candidate before the
        // original receive-pack commits its old-value transaction.
        fs::write(&hook, format!(r#"#!/usr/bin/env python3
import os, pathlib, re, subprocess, sys
mode = {mode:?}
source = {source:?}
remote = pathlib.Path({remote:?})
for line in sys.stdin:
    old, new, target = line.split()
    # the claim's archive fence rides in the same atomic push
    if not target.startswith('refs/team-machine/tasks/'):
        continue
    text = subprocess.check_output(['git', 'cat-file', 'blob', new], text=True)
    with (remote / 'requests').open('a') as log:
        log.write(text + '\nRECEIVED\n')
    if mode == 'canonical':
        changed = text.replace('labels:\n- alpha\n- beta\n', 'labels:\n- beta\n- alpha\n')
    elif mode in ('metadata', 'unconfirmed'):
        changed = text.replace('labels:\n', 'labels:\n- peer-write\n', 1)
    elif mode == 'foreign':
        changed = text.replace('claimed_by: claim-requester\n', 'claimed_by: claim-other\n')
    elif mode == 'stale-time':
        changed = re.sub(r'(?m)^claimed_at: \d+$', 'claimed_at: 0', text)
    elif mode == 'stale-mark':
        changed = re.sub(r'(?m)^  claim: \d+$', '  claim: 0', text)
    elif mode == 'machine':
        changed = text.replace('claimed_at:', 'claimed_by_machine: other-machine\nclaimed_at:', 1)
    elif mode == 'patch':
        changed = text.replace('title: requested claim\n', 'title: other title\n')
        changed = re.sub(r'(?m)^  title: \d+$', '  title: 0', changed)
    assert changed != text, mode
    # objects received by this push are quarantined. the independent writer
    # creates its own normal object before moving the real remote ref.
    env = {{key: value for key, value in os.environ.items()
           if key not in ('GIT_OBJECT_DIRECTORY', 'GIT_ALTERNATE_OBJECT_DIRECTORIES', 'GIT_QUARANTINE_PATH')}}
    oid = subprocess.check_output(['git', 'hash-object', '-w', '--stdin'], input=changed, text=True, env=env).strip()
    subprocess.run(['git', 'update-ref', target, oid, old], env=env, check=True)
    if mode == 'unconfirmed':
        subprocess.run(['git', '--git-dir', source + '/.git', 'config', 'remote.origin.uploadpack', 'false'], env=env, check=True)
"#, mode=mode, source=source.to_str().unwrap(), remote=remote.to_str().unwrap())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let result = claim_with_patch(
            &dir,
            &task.id,
            "claim-requester",
            None,
            TaskPatch {
                title: Some("requested claim".into()),
                ..Default::default()
            },
            false,
        );
        let received = fs::read_to_string(&requests).unwrap_or_else(|error| {
            panic!("{mode}: claim hook receipt missing: {error}; claim result: {result:?}")
        });
        let first = parse(received.split("\nRECEIVED\n").next().unwrap()).unwrap();
        let published = parse(&git(&remote, &["cat-file", "-p", &target])).unwrap();
        if matches!(mode, "canonical" | "metadata") {
            let accepted = result.unwrap_or_else(|error| panic!("{mode}: {error:#}"));
            assert_eq!(accepted.claimed_by, first.claimed_by);
            assert_eq!(accepted.claimed_at, first.claimed_at);
            assert_eq!(accepted.claimed_by_machine, first.claimed_by_machine);
            assert_eq!(mark_of(&accepted, MARK_CLAIM), mark_of(&first, MARK_CLAIM));
            assert_eq!(accepted.title, "requested claim");
            assert!(records_converged(&accepted, &published));
            assert_eq!(
                received.matches("\nRECEIVED\n").count(),
                1,
                "same requested claim is not republished"
            );
            if mode == "metadata" {
                assert!(accepted.labels.contains(&"peer-write".to_string()));
            }
        } else {
            let error =
                result.expect_err("a different or unconfirmed claim must not be acknowledged");
            let error = format!("{error:#}");
            if mode == "foreign" {
                assert!(error.contains("claimed by claim-other"), "{error}");
                assert_eq!(published.claimed_by.as_deref(), Some("claim-other"));
            } else if mode == "unconfirmed" {
                assert!(error.contains("unconfirmed"), "{error}");
                assert_eq!(load_record(&dir, &task.id).unwrap().claimed_by, None);
            } else {
                assert_eq!(
                    received.matches("\nRECEIVED\n").count(),
                    MAX_PUSH_ATTEMPTS as usize,
                    "existing bounded retry count: {mode}: {error}"
                );
            }
        }
    }
}

/// two real replicas of one remote, with a published task each can address.
struct RequestFixture {
    _temp: tempfile::TempDir,
    a: PathBuf,
    b: PathBuf,
    remote: PathBuf,
    a_cwd: PathBuf,
    id: String,
}

fn request_fixture() -> RequestFixture {
    let temp = tempfile::tempdir().unwrap();
    let (source, remote, clone) = archive_test_lanes(temp.path());
    let a = project_dir_for_cwd(&source);
    let b = project_dir_for_cwd(&clone);
    let task = create(
        &a,
        None,
        TaskPatch {
            title: Some("request authority".into()),
            body: Some("base".into()),
            ..Default::default()
        },
    )
    .unwrap();
    sync_push_and_expect_landed_for_test(&a, &task.id);
    RequestFixture {
        _temp: temp,
        a,
        b,
        remote,
        a_cwd: source,
        id: task.id,
    }
}

fn requested(id: &str, patch: TaskPatch, claim: Option<&str>, release: bool) -> TaskPatch {
    TaskPatch {
        request: Some(UpdateRequest::new(id, &patch, claim, release).unwrap()),
        ..patch
    }
}

fn append_request(request: &str, text: &str) -> TaskPatch {
    requested(
        request,
        TaskPatch {
            append_body: Some(text.into()),
            ..Default::default()
        },
        None,
        false,
    )
}

fn remote_record(fixture: &RequestFixture) -> TaskRecord {
    parse(&git(
        &fixture.remote,
        &[
            "cat-file",
            "-p",
            &format!("{TASK_REF_PREFIX}{}", fixture.id),
        ],
    ))
    .unwrap()
}

/// run both replicas' closures at once, returning their results.
fn race<T: Send>(left: impl FnOnce() -> T + Send, right: impl FnOnce() -> T + Send) -> (T, T) {
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let left = scope.spawn(|| {
            barrier.wait();
            left()
        });
        let right = scope.spawn(|| {
            barrier.wait();
            right()
        });
        (left.join().unwrap(), right.join().unwrap())
    })
}

#[test]
fn racing_replicas_apply_one_request_once_and_refuse_a_reused_id() {
    if crate::test_env::run_in_isolated_process() {
        return;
    }
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    let f = request_fixture();
    // the same request from two replicas at once: one landed append, and
    // both callers are told it succeeded.
    for round in 0..3 {
        let id = format!("same-{round}");
        let (left, right) = race(
            || apply_patch(&f.a, &f.id, append_request(&id, "once")),
            || apply_patch(&f.b, &f.id, append_request(&id, "once")),
        );
        left.unwrap();
        right.unwrap();
        let body = remote_record(&f).body;
        assert_eq!(body.matches("once").count(), round + 1, "{body}");
    }
    // the same id with different payloads: exactly one wins, the other
    // is refused and its text never reaches origin.
    let (left, right) = race(
        || apply_patch(&f.a, &f.id, append_request("reused", "left-text")),
        || apply_patch(&f.b, &f.id, append_request("reused", "right-text")),
    );
    assert_eq!(
        left.is_ok() as u8 + right.is_ok() as u8,
        1,
        "{left:?} {right:?}"
    );
    let error = left.err().or(right.err()).unwrap().to_string();
    assert!(
        error.contains("already used for a different update"),
        "{error}"
    );
    let body = remote_record(&f).body;
    assert_eq!(
        body.contains("left-text") as u8 + body.contains("right-text") as u8,
        1,
        "{body}"
    );
}

#[test]
fn racing_claims_with_different_requests_have_one_winner() {
    if crate::test_env::run_in_isolated_process() {
        return;
    }
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    let f = request_fixture();
    let (left, right) = race(
        || {
            claim_with_patch(
                &f.a,
                &f.id,
                "s-left",
                None,
                requested("c-left", TaskPatch::default(), Some("s-left"), false),
                false,
            )
        },
        || {
            claim_with_patch(
                &f.b,
                &f.id,
                "s-right",
                None,
                requested("c-right", TaskPatch::default(), Some("s-right"), false),
                false,
            )
        },
    );
    assert_eq!(
        left.is_ok() as u8 + right.is_ok() as u8,
        1,
        "{left:?} {right:?}"
    );
    let loser = left
        .as_ref()
        .err()
        .or(right.as_ref().err())
        .unwrap()
        .to_string();
    assert!(loser.contains("is claimed by"), "{loser}");
    let winner = if left.is_ok() { "s-left" } else { "s-right" };
    assert_eq!(remote_record(&f).claimed_by.as_deref(), Some(winner));
}

#[test]
fn archive_fence_rejects_a_claim_when_the_archive_moves_during_push() {
    if crate::test_env::run_in_isolated_process() {
        return;
    }
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    let f = request_fixture();
    apply_patch(
        &f.a,
        &f.id,
        requested(
            "close",
            TaskPatch {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
            None,
            false,
        ),
    )
    .unwrap();
    archive_closed(&f.a_cwd).unwrap();
    let lane = git_lane(&f.b).unwrap();
    fetch_task_refs(&lane, "origin", &f.id).unwrap();
    let observed = read_remote_task(&lane, "origin", &f.id).unwrap();
    assert!(observed.live.is_empty());
    let mut peer = observed.record.unwrap();
    fs::create_dir_all(&f.b).unwrap();
    write_cache_record(&f.b, &peer).unwrap();
    claim_in_place(&mut peer, "peer", None);
    let blob = hash_task_blob(&lane, &peer).unwrap();
    let tree = git_input(
        &lane,
        &["mktree"],
        format!("100644 blob {blob}\t{}.md\n", f.id).as_bytes(),
    )
    .unwrap();
    let staged = git_output(
        &lane,
        &["push", "origin", &format!("{tree}:refs/test/peer-archive")],
    )
    .unwrap();
    assert!(staged.status.success());
    let hook = f.remote.join("hooks/pre-receive");
    fs::write(&hook, format!("#!/bin/sh\nunset GIT_QUARANTINE_PATH GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES\ngit update-ref {} {tree} {} || exit 1\nrm -- \"$0\"\n", lane.archive_ref(), observed.archive)).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let reopen = TaskPatch {
        status: Some(TaskStatus::Open),
        ..Default::default()
    };
    let error =
        claim_with_patch(&f.b, &f.id, "contender", None, reopen.clone(), false).unwrap_err();
    assert!(!hook.exists(), "the competing archive update did not run");
    assert_eq!(git(&f.remote, &["rev-parse", lane.archive_ref()]), tree);
    // the fenced push loses, the claim re-reads the moved archive and
    // refuses because the peer already owns the task.
    assert!(
        format!("{error:#}").contains("is claimed by peer"),
        "{error:#}"
    );
    let target = format!("{TASK_REF_PREFIX}{}", f.id);
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(&f.remote)
            .args(["rev-parse", "--verify", "--quiet", &target])
            .status()
            .unwrap()
            .success()
    );
    let error = claim_with_patch(&f.b, &f.id, "contender", None, reopen, false).unwrap_err();
    assert!(
        format!("{error:#}").contains("is claimed by peer"),
        "{error:#}"
    );
}

#[test]
fn task_fetch_is_independent_of_unrelated_refs_and_fetch_head() {
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    let temp = tempfile::tempdir().unwrap();
    let (source, remote, clone) = archive_test_lanes(temp.path());
    let source_dir = project_dir_for_cwd(&source);
    let task = create(
        &source_dir,
        None,
        TaskPatch {
            title: Some("fetch only lane objects".into()),
            ..Default::default()
        },
    )
    .unwrap();
    sync_push_and_expect_landed_for_test(&source_dir, &task.id);
    let clone_dir = project_dir_for_cwd(&clone);
    let lane = git_lane(&clone_dir).unwrap();
    // a source-history ref with a missing object must not participate in
    // the task fetch's connectivity check. ordinary fetch still rejects it.
    let unrelated = lane.git_dir.join("refs/check-commit/greens/fixture");
    fs::create_dir_all(unrelated.parent().unwrap()).unwrap();
    let missing = "f".repeat(40);
    fs::write(&unrelated, format!("{missing}\n")).unwrap();
    let sentinel = b"ordinary fetch receipt\n";
    fs::write(lane.git_dir.join("FETCH_HEAD"), sentinel).unwrap();
    fetch_refs_oneshot(&lane, "origin").unwrap();
    let tracking = format!("{TASK_REMOTE_REF_PREFIX}origin/tasks/{}", task.id);
    assert_eq!(
        git(&clone, &["cat-file", "-p", &tracking]),
        git(
            &remote,
            &["cat-file", "-p", &format!("{TASK_REF_PREFIX}{}", task.id)]
        )
    );
    // unchanged fetches and pruning use the same scoped path.
    fetch_refs_oneshot(&lane, "origin").unwrap();
    git(
        &remote,
        &["update-ref", "-d", &format!("{TASK_REF_PREFIX}{}", task.id)],
    );
    fetch_refs_oneshot(&lane, "origin").unwrap();
    assert_eq!(
        git_stdout(&lane, &["rev-parse", "--verify", &tracking]).unwrap(),
        None
    );
    assert_eq!(fs::read(lane.git_dir.join("FETCH_HEAD")).unwrap(), sentinel);
    assert_eq!(fs::read_to_string(&unrelated).unwrap().trim(), missing);
}

#[test]
fn concurrent_publish_and_lane_sync_converge_through_the_lease() {
    // no publish lock serializes a command with the lane sync anymore
    // (a lock held across the network hung an unrelated update for 17m
    // on stowe-64): both push under leases, the loser refetches and
    // retries, and the ref lands exactly once.
    if crate::test_env::run_in_isolated_process() {
        return;
    }
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    let temp = tempfile::tempdir().unwrap();
    let (source, remote, _) = archive_test_lanes(temp.path());
    let dir = project_dir_for_cwd(&source);
    let task = create(
        &dir,
        None,
        TaskPatch {
            title: Some("raced".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let target = format!("{TASK_REF_PREFIX}{}", task.id);
    let ids = std::slice::from_ref(&task.id);
    let worker_dir = dir.clone();
    let worker_id = task.id.clone();
    let syncing = std::thread::spawn(move || {
        let lane = git_lane(&worker_dir).unwrap();
        for _ in 0..8 {
            let _ = lane_sync_full(&worker_dir, &lane, &[worker_id.clone()]);
        }
    });
    publish_acked(&dir, ids).expect("publication converges past the racing sync");
    syncing.join().expect("the racing sync finishes");
    let lane = git_lane(&dir).unwrap();
    lane_sync_full(&dir, &lane, &[]).unwrap();
    assert_eq!(
        git(&remote, &["rev-parse", &target]),
        git(&source, &["rev-parse", &target]),
        "the raced ref lands exactly once at the local oid"
    );
}

#[test]
fn mutation_publication_ack_fails_when_origin_refuses_and_keeps_outbox() {
    let temp = tempfile::tempdir().unwrap();
    let (source, remote, _) = archive_test_lanes(temp.path());
    let dir = project_dir_for_cwd(&source);
    let hooks = remote.join("hooks");
    git(
        &remote,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    let hook = hooks.join("pre-receive");
    fs::write(&hook, "#!/bin/sh\ncat >/dev/null\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let task = create(
        &dir,
        None,
        TaskPatch {
            title: Some("refused".into()),
            ..Default::default()
        },
    )
    .unwrap();
    apply_patch(
        &dir,
        &task.id,
        TaskPatch {
            title: Some("refused edit".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let target = format!("{TASK_REF_PREFIX}{}", task.id);
    let ids = std::slice::from_ref(&task.id);
    let error = publish_acked(&dir, ids).expect_err("refused push must not ack");
    assert!(format!("{error:#}").contains("not published"), "{error:#}");
    assert!(
        !git(&source, &["ls-remote", "origin"]).contains(&target),
        "origin must not hold a refused ref"
    );
    let local = git(&source, &["rev-parse", &target]);
    assert_eq!(
        load_record(&dir, &task.id).unwrap().title,
        "refused edit",
        "the local write survives for the outbox"
    );

    fs::remove_file(&hook).unwrap();
    publish_acked(&dir, ids).expect("accepted push acks");
    assert!(
        git(&source, &["ls-remote", "origin"]).contains(&format!("{local}\t{target}")),
        "origin holds the acked ref at the local oid"
    );
}

#[test]
fn merge_quarantines_a_locked_ref_and_publishes_the_rest() {
    use std::io::BufRead;
    // a locked local ref must not prevent a leased publication of its
    // ordinary cached fields, or give an unverified claim a receipt.
    let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
    crate::task_ref_locks::set_test_process_table(Some(String::new()));
    let temp = tempfile::tempdir().unwrap();
    let (source, remote, _clone) = archive_test_lanes(temp.path());
    let dir = project_dir_for_cwd(&source);
    let lane = git_lane(&dir).unwrap();
    let stuck = create(
        &dir,
        None,
        TaskPatch {
            title: Some("stuck".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let moving = create(
        &dir,
        None,
        TaskPatch {
            title: Some("moving".into()),
            ..Default::default()
        },
    )
    .unwrap();
    publish_acked(&dir, &[stuck.id.clone(), moving.id.clone()]).unwrap();
    // move both caches ahead of their refs so the merge must install both.
    for id in [&stuck.id, &moving.id] {
        let mut record = load_record(&dir, id).unwrap();
        let at = record.updated_at + 1;
        record.title = format!("{} v2", record.title);
        record.field_marks.insert(MARK_TITLE.to_string(), at);
        record.updated_at = at;
        write_cache_record(&dir, &record).unwrap();
    }
    // a real prepared transaction owns the local ref throughout the push.
    let stuck_ref = format!("{TASK_REF_PREFIX}{}", stuck.id);
    let lock = lane.git_dir.join(format!("{stuck_ref}.lock"));
    let before = git(&source, &["rev-parse", &stuck_ref]);
    let mut writer = Command::new("git")
        .arg("-C")
        .arg(&source)
        .args(["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = writer.stdin.take().unwrap();
    let mut output = std::io::BufReader::new(writer.stdout.take().unwrap());
    write!(
        input,
        "start\nupdate {stuck_ref} {before} {before}\nprepare\n"
    )
    .unwrap();
    input.flush().unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "start: ok");
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "prepare: ok");
    assert!(lock.exists());
    let mut cached = load_record(&dir, &stuck.id).unwrap();
    write_claim_state(&mut cached, Some("unverified".into()), None, |_| Some(1));
    write_cache_record(&dir, &cached).unwrap();
    let stale = task_push_plan(&lane, std::slice::from_ref(&stuck.id), false)
        .unwrap()
        .unwrap();
    let mut concurrent = read_task_blob(&lane, &before).unwrap();
    concurrent.body = "concurrent remote edit".into();
    concurrent
        .field_marks
        .insert(MARK_BODY.into(), concurrent.updated_at + 2);
    write_claim_state(&mut concurrent, Some("rightful".into()), None, |_| Some(2));
    // history alone is not a receipt for a later release.
    let mut unconfirmed_release = concurrent.clone();
    write_claim_state(&mut unconfirmed_release, None, None, |_| None);
    concurrent.field_marks.extend(
        unconfirmed_release
            .field_marks
            .iter()
            .filter(|(key, _)| key.starts_with(MARK_CLAIM_STATE))
            .map(|(key, value)| (key.clone(), *value)),
    );
    let concurrent_oid = hash_task_blob(&lane, &concurrent).unwrap();
    git(
        &source,
        &["push", "origin", &format!("+{concurrent_oid}:{stuck_ref}")],
    );
    assert!(push_plan(&lane, &stale).is_err(), "a stale lease must fail");
    assert_eq!(git(&remote, &["rev-parse", &stuck_ref]), concurrent_oid);
    // the pass reports the quarantine but still publishes the free ref.
    let error = lane_sync_full(&dir, &lane, &[]).expect_err("quarantine must be reported");
    let text = format!("{error:#}");
    assert!(text.contains("quarantined"), "unexpected: {text}");
    assert!(text.contains(&stuck.id), "unexpected: {text}");
    assert!(lock.exists(), "the lock is never touched");
    let moving_ref = format!("{TASK_REF_PREFIX}{}", moving.id);
    let moving_oid = git(&source, &["rev-parse", &moving_ref]);
    assert_eq!(
        git(&remote, &["rev-parse", &moving_ref]),
        moving_oid,
        "the free ref lands despite the locked one"
    );
    assert_eq!(
        git(&source, &["rev-parse", &stuck_ref]),
        before,
        "the stuck ref keeps its old oid"
    );
    assert!(
        load_record(&dir, &stuck.id).unwrap().title.ends_with("v2"),
        "the stuck cache stays the outbox"
    );
    let published = parse(&git(&remote, &["cat-file", "-p", &stuck_ref])).unwrap();
    assert!(
        published.title.ends_with("v2"),
        "cached fields must publish"
    );
    assert_eq!(published.body, "concurrent remote edit");
    assert_eq!(published.claimed_by.as_deref(), Some("rightful"));
    assert_eq!(claim_states(&published), claim_states(&concurrent));
    // the original writer must still be able to commit its prepared ref.
    writeln!(input, "commit").unwrap();
    drop(input);
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "commit: ok");
    assert!(writer.wait().unwrap().success());
    lane_sync_full(&dir, &lane, &[]).expect("lane converges after the writer commits");
    assert_eq!(
        git(&remote, &["rev-parse", &stuck_ref]),
        git(&source, &["rev-parse", &stuck_ref]),
        "the stuck ref lands after its lock clears"
    );
}

#[test]
fn merge_keeps_each_sides_latest_field() {
    // Two writers touch different scalar fields: the merge keeps both, and
    // the fold order (cache, local, remote) cannot change the outcome.
    {
        let mut a = sample();
        a.body = "A's repro steps".to_string();
        a.field_marks.insert(MARK_BODY.to_string(), 300);
        a.updated_at = 300;
        let mut b = sample();
        b.status = TaskStatus::Done;
        b.field_marks.insert(MARK_STATUS.to_string(), 400);
        b.updated_at = 400;
        for (first, second) in [(a.clone(), b.clone()), (b.clone(), a.clone())] {
            let merged = merge_records(first, second);
            assert_eq!(merged.body, "A's repro steps");
            assert_eq!(merged.status, TaskStatus::Done);
            assert_eq!(merged.title, sample().title);
        }
        assert_eq!(
            merge_records(a.clone(), b.clone()),
            merge_records(b.clone(), a.clone()),
            "the merge is commutative"
        );
    }

    // Two machines claim the same open task without seeing each other: the
    // sync keeps the first claimant in either merge order, and merging the
    // result with the later claimant's stale record again keeps it.
    {
        let first = claimed_sample("s-first", 300, &["s-first"]);
        let later = claimed_sample("s-later", 400, &["s-later"]);
        for (x, y) in [
            (first.clone(), later.clone()),
            (later.clone(), first.clone()),
        ] {
            let merged = merge_records(x, y);
            assert_eq!(merged.claimed_by.as_deref(), Some("s-first"));
            assert_eq!(merged.claimed_at, Some(300));
            let again = merge_records(merged.clone(), later.clone());
            assert_eq!(again.claimed_by.as_deref(), Some("s-first"));
            assert_eq!(
                merge_records(later.clone(), merged).claimed_by.as_deref(),
                Some("s-first")
            );
        }
    }

    // a and b claim concurrently from an unheld base; c claims after a's
    // release without having seen b. Every grouping and order picks c, and
    // replaying the stale concurrent claimant changes nothing.
    {
        let a = state(300, Some("a"), ClaimPred::First);
        let b = state(400, Some("b"), ClaimPred::First);
        let release = state(450, None, of(&a));
        let c = state(500, Some("c"), of(&release));
        let records = [
            with_states(&[a.clone()]),
            with_states(&[b.clone()]),
            with_states(&[a, release, c]),
        ];
        for folded in folds(&records) {
            assert_eq!(folded.claimed_by.as_deref(), Some("c"));
            assert_eq!(folded.claimed_by_machine.as_deref(), Some("mc-c"));
            let replay = merge_records(folded, records[1].clone());
            assert_eq!(replay.claimed_by.as_deref(), Some("c"));
        }
    }

    // a worker whose task was released and claimed by another session keeps
    // running wedged; its late `--status done` or `--release` must not
    // overwrite the new holder's state, while notes, people and sessions
    // that never held the task still write.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let task = create(
            dir.path(),
            None,
            TaskPatch {
                title: Some("fenced".into()),
                ..Default::default()
            },
        )
        .expect("create");
        claim_unheld(dir.path(), &task.id, "w-old", None).expect("first claim");
        release_with_patch(dir.path(), &task.id, TaskPatch::default()).expect("release");
        claim_unheld(dir.path(), &task.id, "w-new", None).expect("second claim");
        let by = |editor: &str| TaskPatch {
            editor: Some(editor.to_string()),
            ..Default::default()
        };
        let done_by = |editor: &str| TaskPatch {
            status: Some(TaskStatus::Done),
            ..by(editor)
        };
        let error = apply_patch(dir.path(), &task.id, done_by("w-old")).expect_err("fenced");
        assert!(format!("{error:#}").contains("reassigned"), "{error:#}");
        release_with_patch(dir.path(), &task.id, by("w-old")).expect_err("fenced release");
        let noted = apply_patch(
            dir.path(),
            &task.id,
            TaskPatch {
                note: Some("still here".into()),
                ..by("w-old")
            },
        )
        .expect("a note is not a status change");
        assert_eq!(noted.claimed_by.as_deref(), Some("w-new"));
        assert_eq!(noted.status, TaskStatus::InProgress);
        apply_patch(dir.path(), &task.id, done_by("w-bystander")).expect("never held it");
        apply_patch(
            dir.path(),
            &task.id,
            TaskPatch {
                status: Some(TaskStatus::Open),
                ..by(EDITOR_PERSON)
            },
        )
        .expect("a person overrides");
        let done = apply_patch(dir.path(), &task.id, done_by("w-new")).expect("holder");
        assert_eq!(done.status, TaskStatus::Done);
    }
}

fn claimed_sample(holder: &str, at: u64, sessions: &[&str]) -> TaskRecord {
    let mut r = sample();
    r.claimed_by = Some(holder.to_string());
    r.claimed_at = Some(at);
    r.field_marks.insert(MARK_CLAIM.to_string(), at);
    r.sessions = sessions.iter().map(|s| s.to_string()).collect();
    r.status = TaskStatus::InProgress;
    r.updated_at = at;
    r
}

fn unheld() -> TaskRecord {
    let mut r = sample();
    r.claimed_by = None;
    r.claimed_at = None;
    r.claimed_by_machine = None;
    r.field_marks.clear();
    r.sessions.clear();
    r.status = TaskStatus::Open;
    r
}

fn state(mark: u64, holder: Option<&str>, pred: ClaimPred) -> ClaimState {
    ClaimState::new(
        mark,
        holder.map(str::to_string),
        holder.map(|h| format!("mc-{h}")),
        holder.map(|_| mark),
        pred,
    )
}

fn of(state: &ClaimState) -> ClaimPred {
    ClaimPred::Of(state.id.clone())
}

/// a record holding exactly these claim states, resolved with no
/// published authority.
fn with_states(states: &[ClaimState]) -> TaskRecord {
    let mut r = unheld();
    let set: BTreeSet<ClaimState> = states.iter().cloned().collect();
    let winner = claim_winner(&set, None);
    install_claim(&mut r, &set, winner.as_ref());
    r
}

/// every order and both groupings of three records, folded.
fn folds(records: &[TaskRecord; 3]) -> Vec<TaskRecord> {
    let mut out = Vec::new();
    for (x, y, z) in [
        (0, 1, 2),
        (0, 2, 1),
        (1, 0, 2),
        (1, 2, 0),
        (2, 0, 1),
        (2, 1, 0),
    ] {
        let (x, y, z) = (&records[x], &records[y], &records[z]);
        out.push(merge_records(
            merge_records(x.clone(), y.clone()),
            z.clone(),
        ));
        out.push(merge_records(
            x.clone(),
            merge_records(y.clone(), z.clone()),
        ));
    }
    out
}

/// A `git` that gates every invocation on a fifo: it logs the argv, then
/// blocks until the test thread asserts no task lock is held and releases
/// it. Lane git is strictly sequential (no op spawns two at once), so one
/// release per logged line pairs each gate round with its invocation.
struct GitGate {
    _env: crate::test_env::EnvGuard,
    log: PathBuf,
    fifo: PathBuf,
}

impl GitGate {
    fn install() -> Result<Self> {
        let mut env = crate::test_env::EnvGuard::new();
        let temp = tempfile::tempdir()?;
        // a `git-guard`-named dir, like production: a real guard on PATH
        // skips the fake by pattern instead of accepting it as real git.
        let bin = temp.path().join("git-guard");
        fs::create_dir(&bin)?;
        let log = temp.path().join("git.log");
        let fifo = temp.path().join("git.fifo");
        use std::os::unix::ffi::OsStrExt;
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_bytes())?;
        if unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) } != 0 {
            bail!("mkfifo {} failed", fifo.display());
        }
        let fake = bin.join("git");
        fs::write(
            &fake,
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$TM_TEST_GIT_LOG\"\nIFS= read -r _ < \"$TM_TEST_GIT_FIFO\"\nexec \"$TM_TEST_REAL_GIT\" \"$@\"\n",
        )?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))?;
        let real = first_unguarded_git(&bin).context("find a system git")?;
        let path = std::env::join_paths(std::iter::once(bin.clone()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))?;
        env.set_var("PATH", path);
        env.set_var("TM_TEST_GIT_LOG", &log);
        env.set_var("TM_TEST_GIT_FIFO", &fifo);
        env.set_var("TM_TEST_REAL_GIT", &real);
        // front.sh reorders PATH under every sh; absolute execs below are
        // immune, but a fixed PATH keeps the gate deterministic.
        env.remove_var("BASH_ENV");
        env.keep_tempdir(temp);
        Ok(Self {
            _env: env,
            log,
            fifo,
        })
    }

    fn run_observing_git<T: Send + 'static>(
        &self,
        dir: &Path,
        op: impl FnOnce(&Path) -> Result<T> + Send + 'static,
        mut before_git: impl FnMut(&str),
    ) -> T {
        fs::write(&self.log, b"").unwrap();
        let dir = dir.to_path_buf();
        let worker_dir = dir.clone();
        let handle = std::thread::spawn(move || op(&worker_dir));
        let start = Instant::now();
        let mut released = 0usize;
        let result = loop {
            let invocations = fs::read_to_string(&self.log)
                .map(|content| content.lines().count())
                .unwrap_or(0);
            while released < invocations {
                assert_no_task_locks_held(&dir, "gated git");
                let log = fs::read_to_string(&self.log).unwrap();
                before_git(log.lines().nth(released).unwrap());
                fs::write(&self.fifo, b"x\n").expect("release gated git");
                released += 1;
            }
            if handle.is_finished() {
                break handle.join();
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "gated op timed out after {released} git calls"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let result = result
            .expect("the gated op thread panicked")
            .expect("the gated op failed");
        let log = fs::read_to_string(&self.log).unwrap_or_default();
        let invocations = log.lines().count();
        assert_eq!(
            released, invocations,
            "every gated git call is released exactly once; gated argv:\n{log}"
        );
        assert!(
            invocations > 0,
            "the case ran no git; the lock probe is vacuous"
        );
        result
    }
}

/// First `git` on PATH outside any `git-guard` dir and outside `exclude`:
/// the system git the gate passes through to.
fn first_unguarded_git(exclude: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.file_name().and_then(|name| name.to_str()) != Some("git-guard"))
        .map(|dir| dir.join("git"))
        .find(|candidate| {
            !candidate.starts_with(exclude)
                && fs::metadata(candidate)
                    .is_ok_and(|meta| !meta.is_dir() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// Every `.*.lock` in the lane must be acquirable: none of the task,
/// publish, archive, fetch, or sync-error locks may be held. The lane
/// sync and notes sync locks are sync-serialization by design (workers
/// and the mirror only; bounded network inside) and are excluded.
fn assert_no_task_locks_held(dir: &Path, context: &str) {
    let mut held = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_prefix('.'))
                .and_then(|name| name.strip_suffix(".lock"))
            else {
                continue;
            };
            if matches!(
                id,
                "lane-sync"
                    | "lane-sync-waiter"
                    | "notes-sync"
                    | "notes-turn"
                    | "notes-turn-waiter"
            ) {
                continue;
            }
            match try_lock_task_file(dir, id) {
                Ok(Some(_free)) => {}
                Ok(None) => held.push(id.to_string()),
                // unreadable locks prove nothing (the lane sync's own
                // rule); only a positively held lock fails the probe.
                Err(_) => {}
            }
        }
    }
    assert!(
        held.is_empty(),
        "{context} ran while task locks were held: {held:?}"
    );
}

#[test]
fn rejected_note_archive_push_keeps_live_notes_and_published_archive_is_monotonic() {
    use std::os::unix::fs::PermissionsExt;

    let (_env, _home) = crate::test_env::EnvGuard::isolated_home();
    let temp = tempfile::tempdir().unwrap();
    let (source, remote, _) = archive_test_lanes(temp.path());
    let (dir, lane) = lane_target(&source);
    let lane = lane.unwrap();
    ensure_lane_marker(&dir, &lane).unwrap();
    let (shard, _) = notes_shard("origin").unwrap();

    let mut record = sample();
    let note_id = format!("{:020}:test:{}", now_ms(), notes::machine_tag());
    let live_key = format!("{TASK_NOTE_PREFIX}{note_id}");
    let flushed_key = format!("{TASK_NOTE_FLUSHED_PREFIX}{note_id}");
    let text = "keep this note until its archive lands";
    record.extra.insert(live_key.clone(), text.into());
    write_cache_record(&dir, &record).unwrap();
    publish_ref_record(&dir, &record).unwrap();
    let task_ref = format!("{TASK_REF_PREFIX}{}", record.id);
    git(&source, &["push", "origin", &task_ref]);

    let old_tree = git_input(&lane, &["mktree"], b"").unwrap();
    let hooks = remote.join("hooks");
    git(
        &remote,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    let hook = hooks.join("pre-receive");
    fs::write(
        &hook,
        "#!/bin/sh\ncat >/dev/null\necho attempt >> notes-push-attempts\necho 'ERROR: The key you are authenticating with has been marked as read only.' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

    let error = sync_lane_notes(&dir, &lane, None).unwrap_err();
    assert!(error.is::<NotesPushReadOnly>());
    assert!(!notes_sync_due(&dir));
    sync_lane_notes(&dir, &lane, None).unwrap();
    assert_eq!(
        fs::read_to_string(remote.join("notes-push-attempts")).unwrap(),
        "attempt\n"
    );
    for live in [
        load_record(&dir, &record.id).unwrap(),
        parse(&git(&source, &["cat-file", "-p", &task_ref])).unwrap(),
        parse(&git(&remote, &["cat-file", "-p", &task_ref])).unwrap(),
    ] {
        assert_eq!(
            live.extra.get(&live_key).and_then(|v| v.as_str()),
            Some(text)
        );
        assert!(!live.field_marks.contains_key(&flushed_key));
    }

    fs::remove_file(hook).unwrap();
    fs::File::open(dir.join(NOTES_READ_ONLY_MARKER))
        .unwrap()
        .set_modified(SystemTime::now() - NOTES_READ_ONLY_RETRY)
        .unwrap();
    sync_lane_notes(&dir, &lane, None).unwrap();
    let archived = load_record(&dir, &record.id).unwrap();
    assert!(archived.field_marks.contains_key(&flushed_key));
    assert!(!archived.extra.contains_key(&live_key));
    let marker = git_input(
        &lane,
        &["hash-object", "--stdin"],
        format!("team-machine task notes {}", record.id).as_bytes(),
    )
    .unwrap();
    let show = ["notes", &format!("--ref={shard}"), "show", &marker];
    let original_archive = git(&remote, &show);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&original_archive).unwrap()["text"],
        text
    );

    // a concurrent git notes add can use an old tree and the newer ref as parent.
    let confirmed = git(&remote, &["rev-parse", &shard]);
    let stale = git(
        &source,
        &[
            "commit-tree",
            &old_tree,
            "-p",
            &confirmed,
            "-m",
            "stale notes tree",
        ],
    );
    git(&source, &["update-ref", NOTES_REF, &stale, &confirmed]);
    sync_notes_for_lane(&lane, "origin").unwrap();
    assert_eq!(git(&remote, &show), original_archive);
    let notes = notes::read(&dir, &archived).unwrap();
    assert!(notes.missing.is_none());
    assert_eq!(notes.entries.get(&note_id).map(String::as_str), Some(text));
}

#[test]
fn concurrent_six_host_notes_writers_converge_in_one_pass() {
    use std::os::unix::fs::PermissionsExt;
    let (_env, _home) = crate::test_env::EnvGuard::isolated_home();
    let root = tempfile::tempdir().expect("tempdir");
    let remote = root.path().join("remote.git");
    let run_git = |cwd: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(
        root.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    let seed = root.path().join("seed");
    fs::create_dir_all(&seed).unwrap();
    run_git(&seed, &["init", "-q"]);
    run_git(&seed, &["config", "user.name", "Test"]);
    run_git(&seed, &["config", "user.email", "test@example.com"]);
    run_git(&seed, &["commit", "--allow-empty", "-qm", "init"]);
    run_git(
        &seed,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run_git(&seed, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    let target_oid = run_git(&seed, &["rev-parse", "HEAD"]);

    let mut clones = Vec::new();
    for idx in 0..6 {
        let clone = root.path().join(format!("clone-{idx}"));
        run_git(
            root.path(),
            &[
                "clone",
                "-q",
                remote.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        run_git(&clone, &["config", "user.name", "Test"]);
        run_git(&clone, &["config", "user.email", "test@example.com"]);
        // install a failing client pre-push hook to verify internal notes pushes bypass it
        let hook = clone.join(".git/hooks/pre-push");
        fs::write(
            &hook,
            "#!/bin/sh\necho client-pre-push-must-not-run >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        // sync once while remote has no notes so .fetch-notes-origin is fresh (<30s)
        sync_notes(&clone, "origin").unwrap();
        clones.push(clone);
    }

    // seed advances remote notes AFTER all 6 clones marked .fetch-notes-origin fresh,
    // reproducing stale tracking_oid on Attempt 1 plus 6-way simultaneous CAS contention.
    run_git(
        &seed,
        &[
            "notes",
            "--ref=team-machine",
            "append",
            "-m",
            "{\"id\":\"seed\",\"text\":\"from-seed\"}",
            &target_oid,
        ],
    );
    sync_notes(&seed, "origin").unwrap();

    for (idx, clone) in clones.iter().enumerate() {
        run_git(
            clone,
            &[
                "notes",
                "--ref=team-machine",
                "append",
                "-m",
                &format!("{{\"id\":\"writer-{idx}\",\"text\":\"note-{idx}\"}}"),
                &target_oid,
            ],
        );
    }

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(clones.len()));
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for clone in &clones {
            let barrier = barrier.clone();
            handles.push(scope.spawn(move || {
                barrier.wait();
                sync_notes(clone, "origin")
            }));
        }
        for handle in handles {
            handle
                .join()
                .unwrap()
                .expect("every concurrent host converges");
        }
    });

    let verifier = root.path().join("verifier");
    run_git(
        root.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            verifier.to_str().unwrap(),
        ],
    );
    sync_notes(&verifier, "origin").unwrap();
    let shown = run_git(
        &verifier,
        &["notes", "--ref=team-machine", "show", &target_oid],
    );
    assert!(shown.contains("from-seed"), "missing seed note: {shown}");
    for idx in 0..6 {
        assert!(
            shown.contains(&format!("note-{idx}")),
            "missing writer-{idx} note: {shown}"
        );
    }
}

#[test]
fn notes_push_releases_lane_lock_and_survives_mid_push_local_append() {
    use std::os::unix::fs::PermissionsExt;
    let (_env, _home) = crate::test_env::EnvGuard::isolated_home();
    let root = tempfile::tempdir().expect("tempdir");
    let remote = root.path().join("remote.git");
    let run_git = |cwd: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(
        root.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    let seed = root.path().join("seed");
    fs::create_dir_all(&seed).unwrap();
    run_git(&seed, &["init", "-q"]);
    run_git(&seed, &["commit", "--allow-empty", "-qm", "init"]);
    run_git(
        &seed,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run_git(&seed, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    let target_oid = run_git(&seed, &["rev-parse", "HEAD"]);

    let clone = root.path().join("clone");
    run_git(
        root.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    run_git(&clone, &["config", "user.name", "Test"]);
    run_git(&clone, &["config", "user.email", "test@example.com"]);
    git_task_fixture(&clone);
    let dir = project_dir_for_write(&clone).unwrap();
    let task = create(
        &dir,
        None,
        TaskPatch {
            title: Some("notes lock release fixture".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let lane = git_lane(&dir).unwrap();
    lane_sync_full(&dir, &lane, std::slice::from_ref(&task.id)).unwrap();

    // Advance remote notes from seed so Attempt 1 gets a stale-info rejection.
    run_git(
        &seed,
        &[
            "notes",
            "--ref=team-machine",
            "append",
            "-m",
            "{\"id\":\"seed\",\"text\":\"from-seed\"}",
            &target_oid,
        ],
    );
    sync_notes(&seed, "origin").unwrap();

    // Stage a local note on clone before lane_sync_full runs.
    run_git(
        &clone,
        &[
            "notes",
            "--ref=team-machine",
            "append",
            "-m",
            "{\"id\":\"before\",\"text\":\"before-sync\"}",
            &target_oid,
        ],
    );

    // Reject Attempt 1 to exercise retry state, pause Attempt 2 in pre-receive,
    // and refuse any Attempt 3 in the same loop so chasing mid-push local appends fails.
    let rejected_once = root.path().join("notes-push-rejected-once");
    let started = root.path().join("notes-push-started");
    let release = root.path().join("notes-push-release");
    let allow_more = root.path().join("notes-push-allow-more");
    let hook = remote.join("hooks/pre-receive");
    let (shard, _) = notes_shard("origin").unwrap();
    let script = format!(
        "#!/bin/sh\nwhile read old new ref; do\n  if [ \"$ref\" = \"{shard}\" ]; then\n    if [ ! -e \"{}\" ]; then\n      touch \"{}\"\n      echo 'cannot lock ref simulated race' >&2\n      exit 1\n    fi\n    if [ -e \"{}\" ] && [ ! -e \"{}\" ]; then\n      echo 'unexpected extra push in same sync pass' >&2\n      exit 1\n    fi\n    touch \"{}\"\n    i=0\n    while [ ! -e \"{}\" ] && [ $i -lt 500 ]; do\n      sleep 0.02\n      i=$((i + 1))\n    done\n  fi\ndone\n",
        rejected_once.display(),
        rejected_once.display(),
        started.display(),
        allow_more.display(),
        started.display(),
        release.display()
    );
    fs::write(&hook, script).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

    // Within the notes throttle window, a task sync returns immediately without pushing notes.
    assert!(!notes_sync_due(&dir));
    lane_sync_full(&dir, &lane, &[]).unwrap();
    assert!(!rejected_once.exists());
    fs::remove_file(dir.join(NOTES_SYNC_MARKER)).unwrap();

    std::thread::scope(|scope| {
        let sync_dir = dir.clone();
        let sync_lane = lane.clone();
        let handle = scope.spawn(move || lane_sync_full(&sync_dir, &sync_lane, &[]));

        let deadline = Instant::now() + Duration::from_secs(15);
        while !started.exists() {
            if handle.is_finished() {
                let early = handle.join().unwrap();
                panic!("lane_sync_full exited before reaching pre-receive: {early:?}");
            }
            assert!(
                Instant::now() < deadline,
                "notes push never reached pre-receive"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // `lane-sync` must already be released while `notes_sync` is blocked in network push.
        assert!(
            try_lock_task_file(&dir, "lane-sync").unwrap().is_some(),
            "lane-sync lock stayed held during notes push"
        );
        assert!(
            hold_fenced_unpublished_refs(&dir).is_some(),
            "error-clearing snapshot could not acquire lane-sync during notes push"
        );

        // Simulate a concurrent post-commit note landing locally while push is in flight.
        let tip = run_git(&clone, &["rev-parse", NOTES_REF]);
        run_git(&clone, &["update-ref", "refs/notes/tm-mid-push", &tip]);
        run_git(
            &clone,
            &[
                "notes",
                "--ref=tm-mid-push",
                "append",
                "-m",
                "{\"id\":\"during\",\"text\":\"during-push\"}",
                &target_oid,
            ],
        );
        let moved = run_git(&clone, &["rev-parse", "refs/notes/tm-mid-push"]);
        run_git(&clone, &["update-ref", NOTES_REF, &moved, &tip]);
        run_git(&clone, &["update-ref", "-d", "refs/notes/tm-mid-push"]);

        fs::write(&release, "1").unwrap();
        handle.join().unwrap().expect(
            "lane sync succeeds once its batch lands even when a new local note arrived mid-push",
        );
    });

    fs::write(&allow_more, "1").unwrap();
    sync_notes(&clone, "origin").unwrap();

    let verifier = root.path().join("verifier");
    run_git(
        root.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            verifier.to_str().unwrap(),
        ],
    );
    sync_notes(&verifier, "origin").unwrap();
    let shown = run_git(
        &verifier,
        &["notes", "--ref=team-machine", "show", &target_oid],
    );
    assert!(shown.contains("from-seed"), "missing seed note: {shown}");
    assert!(
        shown.contains("before-sync"),
        "missing before-sync note: {shown}"
    );
    assert!(
        shown.contains("during-push"),
        "missing mid-push note after follow-up sync: {shown}"
    );
}

#[test]
fn reconcile_stale_cloud_cache_evicts_moved_and_updates_closed_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let key = "github.com/org/contrast";
    let make_record = |id: &str, status: TaskStatus, updated_at: u64| {
        let mut record: TaskRecord = serde_json::from_value(serde_json::json!({
            "id": id,
            "title": id,
            "status": status.as_str(),
            "created_at": 1,
            "updated_at": updated_at
        }))
        .unwrap();
        record.field_marks.insert("status".into(), updated_at);
        record
    };
    let fleet_task = |project: &str, version: u64, record: &TaskRecord| crate::fleet::FleetTask {
        id: record.id.clone(),
        project: project.to_string(),
        version,
        status: record.status.as_str().to_string(),
        claimed_by: None,
        updated_at: record.updated_at,
        record: to_file_string(record).unwrap(),
    };
    let cache = |version: u64, record: &TaskRecord| {
        cache_cloud_record(
            dir.path(),
            &crate::task_store::VersionedTask {
                record: record.clone(),
                version,
            },
        )
        .unwrap();
    };

    cache(3, &make_record("t-moved", TaskStatus::Open, 100));
    cache(3, &make_record("t-closed-here", TaskStatus::Open, 100));
    cache(3, &make_record("t-still-open", TaskStatus::Open, 100));
    cache(5, &make_record("t-newer-local", TaskStatus::Open, 300));
    write_record(
        dir.path(),
        &make_record("t-unversioned", TaskStatus::Open, 100),
    )
    .unwrap();

    let moved = fleet_task(
        "github.com/org/team-machine",
        9,
        &make_record("t-moved", TaskStatus::Canceled, 200),
    );
    let closed_here = fleet_task(
        key,
        7,
        &make_record("t-closed-here", TaskStatus::Canceled, 200),
    );
    let older_moved = fleet_task(
        "github.com/org/team-machine",
        4,
        &make_record("t-newer-local", TaskStatus::Canceled, 200),
    );

    let seen = std::collections::HashSet::from(["t-still-open".to_string()]);
    reconcile_stale_cloud_cache_with(dir.path(), key, SystemTime::now(), &seen, |id| {
        Ok(match id {
            "t-moved" => Some(moved.clone()),
            "t-closed-here" => Some(closed_here.clone()),
            "t-newer-local" => Some(older_moved.clone()),
            other => panic!("unexpected store lookup for `{other}`"),
        })
    })
    .unwrap();

    assert!(
        !dir.path().join("t-moved.md").exists(),
        "moved cloud task should be evicted from old lane cache"
    );
    assert_eq!(
        load_record(dir.path(), "t-closed-here").unwrap().status,
        TaskStatus::Canceled
    );
    assert_eq!(
        load_record(dir.path(), "t-still-open").unwrap().status,
        TaskStatus::Open
    );
    assert_eq!(
        load_record(dir.path(), "t-newer-local").unwrap().status,
        TaskStatus::Open,
        "local cloud copy with a higher version must not be evicted"
    );
    assert_eq!(
        load_record(dir.path(), "t-unversioned").unwrap().status,
        TaskStatus::Open,
        "unpublished non-cloud file must not be touched"
    );
}
