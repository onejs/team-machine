use super::*;

pub(super) async fn global_context_watch_loop(state: AppState) {
    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(128);
    let mut watcher =
        match notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if let Ok(event) = &event
                && event.paths.iter().all(|path| {
                    path.components()
                        .any(|component| component.as_os_str() == ".git")
                })
            {
                return;
            }
            let _ = event_tx.try_send(event);
        }) {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::warn!("global context watcher unavailable: {error}");
                return;
            }
        };
    let paths = match tokio::task::spawn_blocking(crate::global_context::watch_paths).await {
        Ok(Ok(paths)) => paths,
        Ok(Err(error)) => {
            tracing::debug!("global context watcher paths unavailable: {error:#}");
            Vec::new()
        }
        Err(error) => {
            tracing::warn!("global context watcher path task failed: {error}");
            Vec::new()
        }
    };
    let mut polled = context_polled_fingerprints(&paths);
    let mut registered = HashMap::new();
    let watched = register_context_watch_paths(&mut watcher, &mut registered, paths);
    if watched == 0 && polled.is_empty() {
        tracing::debug!("global context watcher has no existing roots");
        return;
    }
    let mut fanned_commit = reconcile_context_fleet(&state, None).await;
    let mut target_poll = time::interval_at(
        time::Instant::now() + Duration::from_secs(5),
        Duration::from_secs(5),
    );
    target_poll.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        let changed = tokio::select! {
            event = event_rx.recv() => {
                match event {
                    Some(Ok(event)) => event.paths.iter().any(|path| {
                        registered.keys().any(|root| {
                            (path == root || path.starts_with(root))
                                && !path.components().any(|component| component.as_os_str() == ".git")
                        })
                    }),
                    Some(Err(error)) => {
                        tracing::debug!("global context watcher received an error: {error}");
                        false
                    }
                    None => {
                        tracing::debug!("global context watcher stopped");
                        return;
                    }
                }
            }
            _ = target_poll.tick() => {
                match tokio::task::spawn_blocking(crate::global_context::watch_paths).await {
                    Ok(Ok(paths)) => {
                        let next = context_polled_fingerprints(&paths);
                        let changed = next != polled;
                        polled = next;
                        let _ = register_context_watch_paths(&mut watcher, &mut registered, paths);
                        changed
                    }
                    Ok(Err(error)) => {
                        tracing::debug!("global context watcher paths unavailable: {error:#}");
                        false
                    }
                    Err(error) => {
                        tracing::warn!("global context watcher path task failed: {error}");
                        false
                    }
                }
            }
        };
        if !changed {
            continue;
        }
        if let Ok(Ok(paths)) = tokio::task::spawn_blocking(crate::global_context::watch_paths).await
        {
            polled = context_polled_fingerprints(&paths);
            let _ = register_context_watch_paths(&mut watcher, &mut registered, paths);
        }
        let debounce = tokio::task::spawn_blocking(|| {
            crate::global_context::load_manifest()
                .map(|manifest| manifest.git.debounce_seconds)
                .unwrap_or(5)
                .clamp(1, 300)
        })
        .await
        .unwrap_or(5);
        time::sleep(Duration::from_secs(debounce)).await;
        while event_rx.try_recv().is_ok() {}
        if let Some(commit) = reconcile_context_fleet(&state, fanned_commit.as_deref()).await {
            fanned_commit = Some(commit);
        }
    }
}

fn context_polled_fingerprints(
    paths: &[crate::global_context::ContextWatchPath],
) -> Vec<(PathBuf, Option<(u64, u128)>)> {
    paths
        .iter()
        .filter_map(|spec| spec.filter.as_ref())
        .map(|path| {
            let fingerprint = fs::metadata(path).ok().map(|metadata| {
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos())
                    .unwrap_or_default();
                (metadata.len(), modified)
            });
            (canonical_context_watch_path(path), fingerprint)
        })
        .collect()
}

fn register_context_watch_paths(
    watcher: &mut notify::RecommendedWatcher,
    registered: &mut HashMap<PathBuf, RecursiveMode>,
    paths: Vec<crate::global_context::ContextWatchPath>,
) -> usize {
    let mut watched = 0;
    for spec in paths {
        // Harness homes contain high-churn provider session data. Poll the
        // exact managed file instead of asking macOS FSEvents to watch its
        // parent directory; FSEvents is recursive even for this narrow intent.
        if spec.filter.is_some() {
            continue;
        }
        let root = if spec.path.exists() {
            spec.path
        } else if spec.filter.as_ref() == Some(&spec.path) {
            spec.path
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
        } else {
            continue;
        };
        let root = canonical_context_watch_path(&root);
        if !root.exists() {
            continue;
        }
        let mode = if spec.recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        if let Some(registered_mode) = registered.get_mut(&root) {
            if *registered_mode != mode && watcher.watch(&root, mode).is_ok() {
                *registered_mode = mode;
            }
            continue;
        }
        if watcher.watch(&root, mode).is_ok() {
            registered.insert(root, mode);
            watched += 1;
        }
    }
    watched
}

fn canonical_context_watch_path(path: &FsPath) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    path.parent()
        .and_then(|parent| fs::canonicalize(parent).ok())
        .and_then(|parent| path.file_name().map(|name| parent.join(name)))
        .unwrap_or_else(|| path.to_path_buf())
}

async fn reconcile_context_fleet(state: &AppState, fanned_commit: Option<&str>) -> Option<String> {
    if !crate::global_context::manifest_path().is_ok_and(|path| path.is_file()) {
        return None;
    }
    let outcome = tokio::task::spawn_blocking(|| {
        let _lock = crate::global_context::ContextLock::acquire("git")?;
        crate::global_context::reconcile_watched_change_locked()
    })
    .await;
    match outcome {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::warn!("global context reconciliation failed: {error:#}");
            return None;
        }
        Err(error) => {
            tracing::warn!("global context reconciliation task failed: {error}");
            return None;
        }
    }
    if !state.coordinator {
        return None;
    }
    let online: HashMap<_, _> = state
        .peers
        .read()
        .await
        .values()
        .cloned()
        .map(|peer| (peer.machine_id.clone(), peer))
        .collect();
    let paired = match tokio::task::spawn_blocking(crate::federation::PeerRecord::load_all).await {
        Ok(Ok(paired)) => paired,
        Ok(Err(error)) => {
            tracing::warn!("load context fanout peers failed: {error:#}");
            return None;
        }
        Err(error) => {
            tracing::warn!("load context fanout peers task failed: {error}");
            return None;
        }
    };
    let machines: HashSet<_> = paired
        .into_iter()
        .map(|peer| peer.machine_id)
        .chain(online.keys().cloned())
        .filter(|id| id != state.machine_id.as_ref())
        .collect();
    let previous = fanned_commit.map(str::to_owned);
    let local_machine = state.machine_id.to_string();
    let prepared = tokio::task::spawn_blocking(move || {
        crate::global_context::prepare_context_fanout(machines, previous.as_deref(), &local_machine)
    })
    .await;
    let (commit, pending, complete) = match prepared {
        Ok(Ok(Some(prepared))) => prepared,
        Ok(Ok(None)) => return None,
        Ok(Err(error)) => {
            tracing::warn!("prepare context fanout failed: {error:#}");
            return None;
        }
        Err(error) => {
            tracing::warn!("prepare context fanout task failed: {error}");
            return None;
        }
    };
    futures::future::join_all(pending.into_iter().filter_map(|machine| {
        online
            .get(&machine)
            .cloned()
            .map(|peer| reconcile_pending_context_for_peer(state.clone(), peer))
    }))
    .await;
    complete.then_some(commit)
}
