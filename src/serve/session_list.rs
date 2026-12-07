use super::*;

// --- /api/sessions ---------------------------------------------------------

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct SessionsQuery {
    pub(super) scope: Option<String>,
    #[serde(default)]
    pub(super) all: bool,
    #[serde(default)]
    pub(super) ended: bool,
    /// Include at most this many recently-stopped sessions (most recent first)
    /// alongside the live ones. The GUI sidebar's "inactive" band wants the
    /// last handful of exits, not the full `ended=true` history (thousands).
    /// Ignored when `ended=true` already returns everything.
    #[serde(default)]
    pub(super) recent_exited: usize,
    /// Only consider sessions that stopped at or after this timestamp when
    /// filling `recent_exited`. The count above bounds the answer but not the
    /// work: without a time bound the owner sorts every archive it has ever
    /// written and parses up to `recent_exited` of them, and `tm list` then
    /// showed the newest thirty minutes of that. Callers that want a window
    /// send it, and the owner scans only the archives inside it.
    #[serde(default)]
    pub(super) recent_exited_since_ms: Option<u64>,
    #[serde(default)]
    pub(super) kind: SessionKindFilter,
    /// Optional owner-side archive bounds for machine-targeted history.
    pub(super) since_ms: Option<u64>,
    pub(super) limit: Option<usize>,
    pub(super) model: Option<String>,
    pub(super) session: Option<String>,
    #[serde(default)]
    pub(super) closed_only: bool,
    pub(super) snapshot: Option<String>,
    pub(super) offset: Option<usize>,
    page_size: Option<usize>,
    max_results: Option<usize>,
    #[serde(default)]
    keep_snapshot: bool,
    /// Return only identity, parent and liveness fields for launch preflight.
    #[serde(default)]
    pub(super) lineage: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct FederatedSessionListRequest {
    pub(super) scope: Option<String>,
    pub(super) all: bool,
    pub(super) ended: bool,
    pub(super) recent_exited: usize,
    #[serde(default)]
    pub(super) recent_exited_since_ms: Option<u64>,
    pub(super) kind: SessionKindFilter,
    pub(super) since_ms: Option<u64>,
    pub(super) limit: Option<usize>,
    pub(super) model: Option<String>,
    pub(super) session: Option<String>,
    pub(super) closed_only: bool,
    #[serde(default)]
    pub(super) complete: bool,
    #[serde(default)]
    pub(super) lineage: bool,
    #[serde(default)]
    pub(super) history_page: Option<SessionHistoryPageOptions>,
}

impl From<SessionsQuery> for FederatedSessionListRequest {
    fn from(query: SessionsQuery) -> Self {
        Self {
            scope: query.scope,
            all: query.all,
            ended: query.ended,
            recent_exited: query.recent_exited,
            recent_exited_since_ms: query.recent_exited_since_ms,
            kind: query.kind,
            since_ms: query.since_ms,
            limit: query.limit,
            model: query.model,
            session: query.session,
            closed_only: query.closed_only,
            complete: false,
            lineage: query.lineage,
            history_page: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum SessionKindFilter {
    #[default]
    Worker,
    All,
}

pub(super) fn load_local_session_records(
    query: &FederatedSessionListRequest,
) -> Result<Vec<SessionRecord>> {
    let filter = ScopeFilter {
        scope: query.scope.as_deref(),
        all_scopes: query.all || query.scope.is_none(),
        include_exited: query.ended,
    };
    let mut records = match query.since_ms {
        Some(since_ms) if query.complete && query.ended => {
            let mut records = session::list_records_complete(ScopeFilter {
                scope: filter.scope,
                all_scopes: filter.all_scopes,
                include_exited: false,
            })?;
            records.extend(session::list_recent_exited_records_complete(
                ScopeFilter {
                    scope: filter.scope,
                    all_scopes: filter.all_scopes,
                    include_exited: true,
                },
                Some(since_ms),
            )?);
            records
        }
        _ if query.complete => session::list_records_complete(filter)?,
        Some(since_ms) if query.ended => session::list_records_since(filter, since_ms)?,
        _ => session::list_records(filter)?,
    };
    if !query.ended && query.recent_exited > 0 {
        let archive_filter = ScopeFilter {
            scope: query.scope.as_deref(),
            all_scopes: query.all || query.scope.is_none(),
            include_exited: true,
        };
        records.extend(if query.complete {
            session::list_recent_exited_records_complete(
                archive_filter,
                query.recent_exited_since_ms,
            )?
        } else {
            session::list_recent_exited_records(
                archive_filter,
                query.recent_exited,
                query.recent_exited_since_ms,
            )?
        });
    }
    if query.complete && (query.ended || query.recent_exited > 0) {
        records.sort_by_cached_key(|record| {
            (
                record.id.clone(),
                std::cmp::Reverse((
                    !matches!(record.state, crate::state::State::Exited),
                    record.exited_at_ms,
                )),
            )
        });
        records.dedup_by(|left, right| left.id == right.id);
    }
    cap_recent_exited_records(&mut records, query.recent_exited, query.ended);
    records.retain(|record| {
        SessionQueryValues::from_record(record).matches(query)
            && (!query.closed_only || !session::is_record_live(record))
    });
    records.sort_by_cached_key(|record| {
        std::cmp::Reverse(
            record
                .exited_at_ms
                .unwrap_or(record.last_state_change_ms.max(record.started_at_ms)),
        )
    });
    if let Some(limit) = query.limit {
        records.truncate(limit.min(5_000));
    }
    Ok(records)
}

struct SessionQueryValues<'a> {
    kind: SessionKind,
    window_end: u64,
    model: Option<&'a str>,
    id: &'a str,
    slug: Option<&'a str>,
    harness_session_id: Option<&'a str>,
}

impl<'a> SessionQueryValues<'a> {
    fn from_record(record: &'a SessionRecord) -> Self {
        Self {
            kind: record.kind,
            window_end: record
                .exited_at_ms
                .unwrap_or(record.last_state_change_ms.max(record.started_at_ms)),
            model: record.model.as_deref(),
            id: &record.id,
            slug: record.slug.as_deref(),
            harness_session_id: record.harness_session_id.as_deref(),
        }
    }

    fn from_history(record: &'a session::history::HistoryRecord) -> Self {
        Self {
            kind: record.kind,
            window_end: record.window_end,
            model: record.model.as_deref(),
            id: &record.id,
            slug: record.slug.as_deref(),
            harness_session_id: record.harness_session_id.as_deref(),
        }
    }

    fn matches(&self, query: &FederatedSessionListRequest) -> bool {
        query.kind.matches(self.kind)
            && query.since_ms.is_none_or(|since| self.window_end >= since)
            && query
                .model
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .is_none_or(|model| {
                    self.model
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .contains(&model.to_ascii_lowercase())
                })
            && query
                .session
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .is_none_or(|reference| {
                    self.id == reference
                        || self.slug == Some(reference)
                        || self.harness_session_id == Some(reference)
                })
    }
}

#[derive(Clone)]
struct HistoryCandidate {
    metadata: Arc<session::history::HistoryRecord>,
    live_record: Option<Box<SessionRecord>>,
}

impl HistoryCandidate {
    fn read(&self) -> Result<SessionRecord> {
        match &self.live_record {
            Some(record) => Ok(record.as_ref().clone()),
            None => self.metadata.read()?.with_context(|| {
                format!(
                    "history archive `{}` was removed after the snapshot",
                    self.metadata.id
                )
            }),
        }
    }
}

fn load_local_history_records(
    query: &FederatedSessionListRequest,
    max_results: Option<usize>,
) -> Result<(Vec<HistoryCandidate>, usize)> {
    let filter = ScopeFilter {
        scope: query.scope.as_deref(),
        all_scopes: query.all || query.scope.is_none(),
        include_exited: false,
    };
    let live = session::list_records_complete(ScopeFilter {
        scope: filter.scope,
        all_scopes: filter.all_scopes,
        include_exited: false,
    })?;
    let mut candidates = HashMap::new();
    for record in live {
        let metadata = Arc::new(session::history::HistoryRecord::from_record(
            &record,
            PathBuf::new(),
            None,
        ));
        candidates.insert(
            record.id.clone(),
            HistoryCandidate {
                metadata,
                live_record: Some(Box::new(record)),
            },
        );
    }
    if query.ended || query.recent_exited > 0 {
        for metadata in session::history::records(
            filter,
            if query.ended {
                query.since_ms
            } else {
                query.recent_exited_since_ms
            },
        )? {
            let key =
                |record: &session::history::HistoryRecord| (!record.exited, record.exited_at_ms);
            let replace = candidates
                .get(&metadata.id)
                .is_none_or(|old| key(&metadata) > key(&old.metadata));
            if replace {
                candidates.insert(
                    metadata.id.clone(),
                    HistoryCandidate {
                        metadata,
                        live_record: None,
                    },
                );
            }
        }
    }
    let mut candidates = candidates.into_values().collect::<Vec<_>>();
    let shadowed = candidates
        .iter()
        .filter_map(|candidate| candidate.metadata.shadowed_wrapper_id.as_ref())
        .collect::<HashSet<_>>();
    let shadowed = shadowed.into_iter().cloned().collect::<HashSet<_>>();
    candidates.retain(|candidate| !shadowed.contains(&candidate.metadata.id));
    if !query.ended && query.recent_exited > 0 {
        let mut live = Vec::new();
        let mut stopped = Vec::new();
        for candidate in candidates {
            if candidate.metadata.live()? {
                live.push(candidate);
            } else {
                stopped.push(candidate);
            }
        }
        stopped.sort_by_key(|candidate| {
            std::cmp::Reverse(
                candidate
                    .metadata
                    .exited_at_ms
                    .unwrap_or(candidate.metadata.last_state_change_ms),
            )
        });
        stopped.truncate(query.recent_exited);
        live.extend(stopped);
        candidates = live;
    }
    let mut matching = Vec::new();
    for candidate in candidates {
        if SessionQueryValues::from_history(&candidate.metadata).matches(query)
            && (!query.closed_only || !candidate.metadata.live()?)
        {
            matching.push(candidate);
        }
    }
    matching.sort_by(|left, right| {
        (right.metadata.sort_at_ms, &right.metadata.id)
            .cmp(&(left.metadata.sort_at_ms, &left.metadata.id))
    });
    let total = matching.len();
    if let Some(limit) = max_results {
        matching.truncate(limit);
    }
    Ok((matching, total))
}

impl SessionKindFilter {
    pub(super) fn matches(self, kind: SessionKind) -> bool {
        match self {
            SessionKindFilter::Worker => matches!(kind, SessionKind::Worker),
            SessionKindFilter::All => true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct SessionControls {
    /// General prompt/message injection through `POST /send` or WS `send`.
    pub(super) send: bool,
    /// Slash-command injection through `POST /command` or WS `command`.
    pub(super) command: bool,
    /// Question-answer injection through `POST /answer` or WS `answer`.
    pub(super) answer: bool,
    /// `answer` currently accepts `option_index` / `option_label` selectors.
    pub(super) answer_options: bool,
    /// Terminal lens attach/input/resize is available for this session.
    pub(super) terminal: bool,
    /// Session termination through `POST /stop`.
    pub(super) stop: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub(super) struct SessionView {
    #[serde(flatten)]
    pub(super) record: SessionRecord,
    /// The session's owning process/control socket is reachable now.
    pub(super) live: bool,
    /// The session is owned by this daemon, not a federated peer.
    pub(super) local: bool,
    /// Controls currently available for this session on the REST/WS surface.
    pub(super) controls: SessionControls,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) last_state_event: Option<Json>,
    /// Evidence behind fleet liveness. Local rows are socket probes; remote
    /// rows are leases and never claim the weaker observation is `live`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) liveness: Option<crate::fleet::Liveness>,
    /// How this session ended, owner-side, when it has exited. Carries the
    /// stop/interrupt receipt (actor, action, reason, timestamp) so `tm show
    /// record --machine` and federated observers read the same words as the
    /// owner's local `tm show record`. Absent for live sessions and for
    /// non-owned projections the owner never rendered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) termination: Option<crate::events::TerminationAttribution>,
    /// The session's most recent interrupt receipt, if any. Interrupts leave
    /// the session live, so this is how an observer sees them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_interrupt: Option<crate::events::TerminationAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lifecycle_cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) lifecycle: Option<Json>,
    /// Task whose board receives this agent's updates. Rendered only by the
    /// owner's single-session view, so `tm task inbox --session` can read it
    /// for a session on another host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) inbox_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) paused: Option<bool>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompleteSessionViews {
    pub(super) sessions: Vec<SessionView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SessionHistoryPageOptions {
    snapshot: Option<String>,
    offset: usize,
    page_size: usize,
    max_results: Option<usize>,
    keep_snapshot: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct SessionHistoryPage {
    pub(super) snapshot: Option<String>,
    pub(super) total: usize,
    pub(super) sessions: Vec<SessionView>,
    pub(super) next_offset: Option<usize>,
}

struct HistorySnapshot {
    actor_id: String,
    machine_id: String,
    touched: Instant,
    records: Arc<Vec<HistoryCandidate>>,
    total: usize,
}

static HISTORY_SNAPSHOTS: std::sync::LazyLock<StdMutex<HashMap<String, HistorySnapshot>>> =
    std::sync::LazyLock::new(Default::default);

pub(super) fn local_history_page(
    state: &AppState,
    actor: &crate::authorization::Actor,
    mut query: FederatedSessionListRequest,
) -> Result<SessionHistoryPage> {
    let page = query
        .history_page
        .take()
        .context("history page options missing")?;
    if page.page_size == 0 || page.page_size > 512 {
        bail!("history page size must be between 1 and 512");
    }
    let (snapshot_id, records, total) = if let Some(id) = page.snapshot {
        let mut snapshots = HISTORY_SNAPSHOTS
            .lock()
            .expect("history snapshot lock poisoned");
        let snapshot = snapshots.get_mut(&id).context("history snapshot expired")?;
        if snapshot.actor_id != actor.id || snapshot.machine_id != state.machine_id.as_ref() {
            bail!("history snapshot does not belong to this reader");
        }
        snapshot.touched = Instant::now();
        (Some(id), Arc::clone(&snapshot.records), snapshot.total)
    } else {
        if page.offset != 0 {
            bail!("first history page must start at zero");
        }
        query.complete = true;
        query.limit = None;
        let (records, total) = load_local_history_records(&query, page.max_results)?;
        let records = Arc::new(records);
        let snapshot_id = if page.keep_snapshot && !records.is_empty() {
            let id = federation::random_hex(16);
            let mut snapshots = HISTORY_SNAPSHOTS
                .lock()
                .expect("history snapshot lock poisoned");
            snapshots.retain(|_, snapshot| snapshot.touched.elapsed() < Duration::from_secs(180));
            if snapshots.len() >= 8
                && let Some(oldest) = snapshots
                    .iter()
                    .min_by_key(|(_, snapshot)| snapshot.touched)
                    .map(|(id, _)| id.clone())
            {
                snapshots.remove(&oldest);
            }
            snapshots.insert(
                id.clone(),
                HistorySnapshot {
                    actor_id: actor.id.clone(),
                    machine_id: state.machine_id.to_string(),
                    touched: Instant::now(),
                    records: Arc::clone(&records),
                    total,
                },
            );
            Some(id)
        } else {
            None
        };
        (snapshot_id, records, total)
    };
    if page.offset > records.len() {
        bail!("history page offset exceeds snapshot");
    }
    let requested_end = page
        .offset
        .saturating_add(page.page_size)
        .min(records.len());
    let mut views = Vec::new();
    let mut bytes = 0usize;
    for candidate in &records[page.offset..requested_end] {
        let mut record = candidate.read()?;
        if !SessionQueryValues::from_record(&record).matches(&query) {
            bail!("history archive `{}` changed after the snapshot", record.id);
        }
        normalize_local_record_identity(&mut record, state);
        session::enrich_latest_summary_read_only(&mut record);
        session::enrich_derived_from_events(&mut record);
        let live = session::is_record_live(&record);
        let mut view = session_view(record, live, true, None);
        project_session_views_for_actor(actor, std::slice::from_mut(&mut view));
        let size = serde_json::to_vec(&view)?.len();
        if size > 1024 * 1024 {
            bail!("session `{}` exceeds the history page size", view.record.id);
        }
        if bytes + size > 1024 * 1024 {
            break;
        }
        bytes += size;
        views.push(view);
    }
    let end = page.offset + views.len();
    let next_offset = (end < records.len() && snapshot_id.is_some()).then_some(end);
    if next_offset.is_none()
        && let Some(id) = snapshot_id.as_ref()
    {
        HISTORY_SNAPSHOTS
            .lock()
            .expect("history snapshot lock poisoned")
            .remove(id);
    }
    Ok(SessionHistoryPage {
        snapshot: snapshot_id,
        total,
        sessions: views,
        next_offset,
    })
}

pub(super) fn session_view(
    mut record: SessionRecord,
    live: bool,
    local: bool,
    last_state_event: Option<Json>,
) -> SessionView {
    if local {
        session::enrich_pty_retention(&mut record);
    }
    let controls = session_controls(&record, live, local);
    let lifecycle = local
        .then(|| {
            crate::events::read_cause_history(&record.events_path)
                .ok()
                .flatten()
        })
        .flatten();
    let lifecycle_cause = lifecycle
        .as_ref()
        .and_then(|history| history.display_cause())
        .map(|receipt| receipt.summary());
    let lifecycle = lifecycle.and_then(|history| serde_json::to_value(history).ok());
    SessionView {
        record,
        live,
        local,
        controls,
        last_state_event,
        termination: None,
        last_interrupt: None,
        lifecycle_cause,
        lifecycle,
        inbox_task: None,
        paused: None,
        liveness: local.then(|| crate::fleet::Liveness::local(live, crate::session::now_ms())),
    }
}

pub(super) fn project_session_views_for_actor(
    actor: &crate::authorization::Actor,
    views: &mut [SessionView],
) {
    let now_ms = session::now_ms();
    for view in views {
        let resource = crate::authorization::Resource::session_record(&view.record);
        let can_read_content = crate::authorization::authorize(
            actor,
            crate::authorization::Action::SessionContentRead,
            &resource,
            now_ms,
        )
        .allowed;
        let can_send = crate::authorization::authorize(
            actor,
            crate::authorization::Action::SessionSend,
            &resource,
            now_ms,
        )
        .allowed;
        let can_control = crate::authorization::authorize(
            actor,
            crate::authorization::Action::SessionControl,
            &resource,
            now_ms,
        )
        .allowed;
        let can_stop = crate::authorization::authorize(
            actor,
            crate::authorization::Action::SessionStop,
            &resource,
            now_ms,
        )
        .allowed;
        view.controls.send &= can_send;
        view.controls.command &= can_control;
        view.controls.answer &= can_control;
        view.controls.answer_options &= can_control;
        view.controls.terminal &= can_read_content;
        view.controls.stop &= can_stop;
        // bearer hashes are authorization state, not an API projection.
        // callers receive the decisions above, never the grant.
        session::clear_authorization_fields_for_output(&mut view.record);
        if can_read_content {
            continue;
        }
        view.lifecycle_cause = None;
        view.lifecycle = None;
        view.termination = None;
        view.last_interrupt = None;
        // a fleet observer gets state and ownership metadata only. these fields
        // are derived from prompts, terminal bytes, files, or provider secrets.
        view.record.command.clear();
        view.record.cwd.clear();
        view.record.pending_question = None;
        view.record.latest_summary = None;
        view.record.title = None;
        view.record.slug = None;
        view.record.harness_session_id = None;
        view.record.socket_path = PathBuf::new();
        view.record.pty_log_path = PathBuf::new();
        view.record.events_path = PathBuf::new();
        view.record.summary_path = PathBuf::new();
        view.record.exit_reason = None;
        view.record.claude_config_dir = None;
        view.record.provider_env.clear();
        view.record.launch_account = None;
        view.last_state_event = None;
    }
}

#[cfg(test)]
mod backend_identity_projection_tests {
    use super::*;

    fn observer_actor() -> crate::authorization::Actor {
        let now = session::now_ms();
        crate::authorization::Actor {
            reply_source_session: None,
            claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind: crate::authorization::ActorKind::AgentSession,
            id: "p-observer".to_string(),
            grants: Vec::new(),
            issued_at_ms: now,
            expires_at_ms: now + 1_000,
            machine_id: None,
            project_id: None,
            parent_id: None,
            team_run_id: None,
        }
    }

    fn backend_receipt(
        provider_id: &str,
        runner_id: &str,
        model: &str,
    ) -> crate::config_engine::LaunchReceipt {
        crate::config_engine::LaunchReceipt {
            lane_task: None,
            task_id: None,
            compact_at: None,
            schema: 1,
            route_id: format!("route-{runner_id}"),
            machine_id: "mc-test".to_string(),
            project_id: None,
            catalog_revision: "rev".to_string(),
            capability_revision: "rev".to_string(),
            harness_descriptor_revision: "rev".to_string(),
            provider_id: provider_id.to_string(),
            runner_id: runner_id.to_string(),
            harness: "claude".to_string(),
            transport_kind: "pty".to_string(),
            account_ref: None,
            permission_set: None,
            model_permission_floor: None,
            model: Some(model.to_string()),
            effort: None,
            reasoning: None,
            compaction: None,
            mode: "control".to_string(),
            sandbox: None,
            mcp_policy: None,
            attachment_policy: None,
            support_snapshot: std::collections::BTreeMap::new(),
            descriptor_hash: "rev".to_string(),
            resolved_at_ms: 1,
            usage: None,
            cost_usd: None,
            budget: None,
            runner_group: None,
            selection: None,
            contributor_repo: None,
            effort_is_explicit: None,
        }
    }

    fn backend_schema(provider: &str, label: &str) -> crate::config_engine::ResolvedRunnerSchema {
        crate::config_engine::ResolvedRunnerSchema {
            presentation: crate::config_engine::RunnerPresentation {
                provider: Some(provider.to_string()),
                label: label.to_string(),
                description: None,
                icon: None,
                create_session: true,
            },
            options: std::collections::BTreeMap::new(),
        }
    }

    fn muse_view() -> SessionView {
        let mut record: SessionRecord = serde_json::from_str(
            r#"{
                "id": "ab-muse", "pid": 1, "command": ["claude"],
                "cwd": "/tmp/proj", "scope": "proj", "harness": "claude",
                "state": "running", "awaiting_answer": false, "started_at_ms": 1,
                "socket_path": "/tmp/ab-muse.sock", "pty_log_path": "/tmp/ab-muse.pty.log",
                "events_path": "/tmp/ab-muse.events.jsonl", "summary_path": "/tmp/ab-muse.md"
            }"#,
        )
        .expect("record");
        record.kind = session::SessionKind::Worker;
        record.model = Some("muse-spark-1.3-contributor".to_string());
        record.runner = Some("muse".to_string());
        record.runner_schema = Some(backend_schema("meta", "Muse"));
        record.launch_receipt = Some(backend_receipt(
            "meta",
            "muse",
            "muse-spark-1.3-contributor",
        ));
        record.provider_env = [
            (
                "ANTHROPIC_BASE_URL".to_string(),
                "https://api.meta.ai/claude".to_string(),
            ),
            (
                "ANTHROPIC_AUTH_TOKEN".to_string(),
                "never-render-this-secret".to_string(),
            ),
            (
                "ANTHROPIC_DEFAULT_OPUS_MODEL".to_string(),
                "muse-spark-1.3-contributor".to_string(),
            ),
        ]
        .into_iter()
        .collect();
        SessionView {
            record,
            live: true,
            local: true,
            controls: SessionControls {
                send: true,
                command: true,
                answer: true,
                answer_options: true,
                terminal: true,
                stop: true,
            },
            last_state_event: None,
            termination: None,
            last_interrupt: None,
            lifecycle_cause: None,
            lifecycle: None,
            inbox_task: None,
            paused: None,
            liveness: Some(crate::fleet::Liveness::local(true, session::now_ms())),
        }
    }

    #[test]
    fn fleet_observer_projection_keeps_backend_identity_without_secrets() {
        let actor = observer_actor();
        let mut views = vec![muse_view()];
        project_session_views_for_actor(&actor, &mut views);
        let record = &views[0].record;
        // observer projection strips provider secrets...
        assert!(record.provider_env.is_empty());
        // ...while the authoritative runner metadata survives the peer boundary.
        assert!(record.launch_receipt.is_some());
        assert!(record.runner_schema.is_some());
        assert_eq!(session::backend_provider(record), "meta");
        assert_eq!(
            session::backend_model(record).as_deref(),
            Some("muse-spark-1.3-contributor")
        );
        let json = serde_json::to_string(&views[0]).expect("serialize view");
        assert!(!json.contains("never-render-this-secret"), "{json}");
    }
}

pub(super) fn session_controls(record: &SessionRecord, live: bool, local: bool) -> SessionControls {
    let worker = record.kind == session::SessionKind::Worker;
    let live_worker = live && worker && !matches!(record.state, crate::state::State::Exited);
    let answer = live_worker && record.awaiting_answer;
    let answer_options = answer
        && record
            .pending_question
            .as_ref()
            .and_then(|question| question.options.as_ref())
            .is_some_and(|options| !options.is_empty());
    let terminal_available = local
        && worker
        && (live_worker
            || std::fs::metadata(&record.pty_log_path).is_ok_and(|meta| meta.is_file()));
    SessionControls {
        send: live_worker && record.harness != crate::harness::Harness::Shell,
        command: live_worker
            && record.runner_mode == Some(crate::config_engine::RunnerMode::Control),
        answer,
        answer_options,
        terminal: terminal_available,
        stop: live_worker,
    }
}

fn cap_recent_exited_records(records: &mut Vec<SessionRecord>, recent_exited: usize, ended: bool) {
    if ended || recent_exited == 0 || recent_exited >= records.len() {
        return;
    }
    let mut live = Vec::with_capacity(records.len());
    let mut stopped = Vec::new();
    for record in std::mem::take(records) {
        if session::is_record_live(&record) {
            live.push(record);
        } else {
            stopped.push(record);
        }
    }
    stopped.sort_by_key(|record| {
        std::cmp::Reverse(record.exited_at_ms.unwrap_or(record.last_state_change_ms))
    });
    stopped.truncate(recent_exited);
    live.extend(stopped);
    *records = live;
}

/// Normalize a LOCAL session record's identity fields on read. Records are
/// written once at spawn and never rewritten, so two identity fields drift and
/// must be recomputed against the live machine before the record is served:
///
/// * `machine_id` — older records were written before the machine id settled.
/// * `project_id` — derived from the repo root commit + machine. A record
///   written before its machine_id was stamped (or under an older id scheme)
///   hashed against a different key, so the SAME repo surfaced under several
///   `proj-…` ids and showed up as duplicate folders in the project picker.
///   Re-deriving here keeps one repo = one project, consistently across
///   `/api/sessions`, `/api/projects`, and `/api/projects/{id}/sessions`.
/// * `worktree_id` — primary/plain worktree ids embed the project id, so they
///   must be recomputed with the normalized project or tree-rail/grouping
///   surfaces keep the same split under a different key.
///
/// Remote (peer-mirrored) records are never passed here — the coordinator can't
/// derive a project from a path it can't see, so they keep the id their owning
/// daemon computed.
pub(super) fn normalize_local_record_identity(record: &mut SessionRecord, state: &AppState) {
    let machine_id = state.machine_id.to_string();
    let previous_project_id = record.project_id.clone().filter(|id| !id.is_empty());
    let previous_worktree_id = record.worktree_id.clone().filter(|id| !id.is_empty());
    record.machine_id = Some(machine_id);
    let cwd = FsPath::new(&record.cwd);
    if previous_project_id.is_some()
        && previous_worktree_id.is_some()
        && matches!(record.state, crate::state::State::Exited)
    {
        // removed worktrees stay removed: a census would otherwise stat the
        // cwd of every exited session it carries on each poll.
        static MISSING: std::sync::LazyLock<StdMutex<HashMap<String, Instant>>> =
            std::sync::LazyLock::new(Default::default);
        let missing = || MISSING.lock().unwrap_or_else(|error| error.into_inner());
        if missing()
            .get(&record.cwd)
            .is_some_and(|at| at.elapsed() < LOCAL_RECORD_IDENTITY_CACHE_TTL)
        {
            return;
        }
        if !cwd.exists() {
            let mut missing = missing();
            if missing.len() >= LOCAL_RECORD_IDENTITY_CACHE_CAP {
                missing.retain(|_, at| at.elapsed() < LOCAL_RECORD_IDENTITY_CACHE_TTL);
            }
            missing.insert(record.cwd.clone(), Instant::now());
            return;
        }
    }

    let cached = state
        .local_record_identity_cache
        .lock()
        .expect("local record identity cache lock poisoned")
        .get(&record.cwd)
        .filter(|identity| {
            identity.stable || identity.cached_at.elapsed() < LOCAL_RECORD_IDENTITY_CACHE_TTL
        })
        .cloned();
    let identity = if let Some(cached) = cached {
        cached
    } else {
        let project = crate::projects::ProjectRecord::derive(cwd, record.machine_id.as_deref());
        let project_changed = previous_project_id.as_deref() != Some(project.project_id.as_str());
        let worktree_id = if project_changed || previous_worktree_id.is_none() {
            crate::worktrees::worktree_id_for_cwd(&project, cwd)
        } else {
            previous_worktree_id
                .clone()
                .expect("present worktree identity checked above")
        };
        let identity = CachedLocalRecordIdentity {
            cached_at: Instant::now(),
            // a committed repository's root commit and checkout path define
            // these ids for the life of the daemon. Only an uncommitted or
            // non-Git directory needs the repair pass to check again, such as
            // when a session initializes its repository after launch.
            stable: project.root_commit.is_some(),
            project_id: project.project_id,
            worktree_id,
        };
        let mut cache = state
            .local_record_identity_cache
            .lock()
            .expect("local record identity cache lock poisoned");
        if cache.len() >= LOCAL_RECORD_IDENTITY_CACHE_CAP {
            cache.retain(|_, cached| {
                cached.stable || cached.cached_at.elapsed() < LOCAL_RECORD_IDENTITY_CACHE_TTL
            });
        }
        if cache.len() < LOCAL_RECORD_IDENTITY_CACHE_CAP {
            cache.insert(record.cwd.clone(), identity.clone());
        }
        identity
    };
    record.project_id = Some(identity.project_id);
    record.worktree_id = Some(identity.worktree_id);
}

pub(super) async fn local_session_views(
    state: &AppState,
    query: FederatedSessionListRequest,
) -> Result<Vec<SessionView>, ApiError> {
    let blocking_state = state.clone();
    let mut views = tokio::task::spawn_blocking(move || {
        let records = load_local_session_records(&query)?;
        Ok::<_, anyhow::Error>(
            records
                .into_iter()
                .map(|mut record| {
                    normalize_local_record_identity(&mut record, &blocking_state);
                    if !query.lineage {
                        session::enrich_latest_summary(&mut record);
                        session::enrich_session_list_from_events(&mut record);
                    }
                    let live = session::is_record_live(&record);
                    session_view(record, live, true, None)
                })
                .collect::<Vec<_>>(),
        )
    })
    .await
    .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
    .map_err(ApiError::from)?;
    views.sort_by_key(|view| view.record.started_at_ms);
    Ok(views)
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
struct SessionLineage {
    id: String,
    parent_id: Option<String>,
    state: crate::state::State,
    live: bool,
}

impl SessionLineage {
    fn from_record(record: &SessionRecord, live: bool) -> Self {
        Self {
            id: record.id.clone(),
            parent_id: record.parent_id.clone(),
            state: record.state,
            live,
        }
    }
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum SessionsResponse {
    Views(Vec<SessionView>),
    Lineage(Vec<SessionLineage>),
}

fn mirrored_session_live_for_query(
    record: &SessionRecord,
    query: &FederatedSessionListRequest,
    peer_online: bool,
) -> Option<bool> {
    if query
        .scope
        .as_ref()
        .is_some_and(|scope| &record.scope != scope)
        || !query.kind.matches(record.kind)
    {
        return None;
    }
    let live = peer_online && !matches!(record.state, crate::state::State::Exited);
    (query.ended || live).then_some(live)
}

#[utoipa::path(get, path = "/api/sessions", tag = "sessions",
    params(SessionsQuery),
    responses((status = 200, body = SessionsResponse)))]
pub(super) async fn sessions_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Query(q): Query<SessionsQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::Network,
    )?;
    let query = FederatedSessionListRequest::from(q);
    if query.lineage {
        let local_query = query.clone();
        let mut rows = tokio::task::spawn_blocking(move || {
            let records = load_local_session_records(&local_query)?;
            Ok::<_, anyhow::Error>(
                records
                    .into_iter()
                    .map(|record| {
                        let live = session::is_record_live(&record);
                        (
                            record.started_at_ms,
                            SessionLineage::from_record(&record, live),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .await
        .map_err(|e| ApiError::internal(format!("blocking task join: {e}")))?
        .map_err(ApiError::from)?;
        if state.coordinator {
            let peers = state.peers.read().await;
            for peer in peers.values() {
                let mirror = peer.sessions.read().await;
                for record in mirror.values() {
                    let Some(live) =
                        mirrored_session_live_for_query(record, &query, peer.is_online())
                    else {
                        continue;
                    };
                    rows.push((
                        record.started_at_ms,
                        SessionLineage::from_record(record, live),
                    ));
                }
            }
        }
        rows.sort_by_key(|(started_at_ms, _)| *started_at_ms);
        let lineage = rows.into_iter().map(|(_, row)| row).collect();
        return redact_json_response(&SessionsResponse::Lineage(lineage));
    }
    let mut views = local_session_views(&state, query.clone()).await?;

    // Coordinator: union in every connected peer's mirrored sessions.
    // `/api/sessions` sees local + per-peer remote sessions (remote.md §7
    // "the coordinator-side merge").
    if state.coordinator {
        let peers = state.peers.read().await;
        for peer in peers.values() {
            let mirror = peer.sessions.read().await;
            for rec in mirror.values() {
                let Some(live) = mirrored_session_live_for_query(rec, &query, peer.is_online())
                else {
                    continue;
                };
                views.push(session_view(rec.clone(), live, false, None));
            }
        }
    }
    views.sort_by_key(|view| view.record.started_at_ms);
    project_session_views_for_actor(&actor, &mut views);
    redact_json_response(&SessionsResponse::Views(views))
}

/// Return one machine's authoritative local session store. Live federation
/// mirrors deliberately stay small; explicit machine history must query the
/// owner so ended sessions do not silently disappear.
pub(super) async fn machine_sessions_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    Query(q): Query<SessionsQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    if machine_id == state.machine_id.as_ref() {
        let mut views = local_session_views(&state, FederatedSessionListRequest::from(q)).await?;
        project_session_views_for_actor(&actor, &mut views);
        return redact_json_response(&views);
    }
    if state.reads_fleet_from_cloud() {
        let since_ms = q.since_ms;
        let limit = q.limit.unwrap_or(crate::fleet::MAX_SESSIONS_PER_MACHINE);
        let model = q.model.clone();
        let session_filter = q.session.clone();
        let closed_only = q.closed_only;
        let mut snapshot = cloud_fleet_snapshot(
            &state,
            &actor,
            &FleetSnapshotQuery {
                machine: Some(machine_id),
                ended: q.ended,
                recent_exited: q.recent_exited,
                recent_exited_since_ms: q.recent_exited_since_ms,
                kind: q.kind,
                scope: q.scope.clone(),
            },
        )
        .await
        .map_err(|error| match error {
            FleetHandlerError::Api(error) => error,
            FleetHandlerError::Fleet(error) => fleet_error_to_api(error),
        })?;
        snapshot.sessions.retain(|view| {
            since_ms.is_none_or(|cutoff| view.record.last_state_change_ms >= cutoff)
                && model
                    .as_deref()
                    .is_none_or(|model| view.record.model.as_deref() == Some(model))
                && session_filter.as_deref().is_none_or(|reference| {
                    view.record.id == reference
                        || view.record.slug.as_deref() == Some(reference)
                        || view.record.id.starts_with(reference)
                })
                && (!closed_only || matches!(view.record.state, crate::state::State::Exited))
        });
        snapshot
            .sessions
            .sort_by_key(|view| std::cmp::Reverse(view.record.last_state_change_ms));
        snapshot.sessions.truncate(limit);
        return redact_json_response(&snapshot.sessions);
    }
    if !state.coordinator {
        return Err(ApiError::bad_request(
            "machine-targeted session history must be queried through the coordinator",
        ));
    }
    let peer = {
        let peers = state.peers.read().await;
        peers
            .get(&machine_id)
            .filter(|peer| peer.is_online())
            .cloned()
            .ok_or_else(|| ApiError::not_found(format!("machine `{machine_id}` is not online")))?
    };
    let payload = peer_data_request(
        &peer,
        &actor,
        "__machine_sessions__",
        DataRequestKind::SessionList,
        serde_json::to_value(FederatedSessionListRequest::from(q))
            .map_err(|err| ApiError::internal(format!("encode session query: {err}")))?,
    )
    .await
    .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "list remote machine sessions"))?;
    let mut views: Vec<SessionView> = serde_json::from_value(payload)
        .map_err(|err| ApiError::internal(format!("decode peer sessions: {err}")))?;
    for view in &mut views {
        view.local = false;
        view.record.machine_id = Some(machine_id.clone());
    }
    project_session_views_for_actor(&actor, &mut views);
    redact_json_response(&views)
}

pub(super) async fn machine_complete_sessions_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    Query(q): Query<SessionsQuery>,
) -> Result<RedactedJsonResponse, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let mut query = FederatedSessionListRequest::from(q);
    query.complete = true;
    let mut views = if machine_id == state.machine_id.as_ref() {
        local_session_views(&state, query).await?
    } else {
        if !state.coordinator {
            return Err(ApiError::bad_request(
                "machine census requires the coordinator",
            ));
        }
        let peer = {
            let peers = state.peers.read().await;
            peers
                .get(&machine_id)
                .filter(|peer| peer.is_online())
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(format!("machine `{machine_id}` is not online"))
                })?
        };
        if !peer.supports_session_census() {
            return Err(ApiError::bad_request(format!(
                "machine `{machine_id}` runs an older daemon without complete session census"
            )));
        }
        let payload = peer_data_request(
            &peer,
            &actor,
            &format!("__machine_census__{}", actor.id),
            DataRequestKind::SessionList,
            serde_json::to_value(query)
                .map_err(|err| ApiError::internal(format!("encode session census: {err}")))?,
        )
        .await
        .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "read remote machine census"))?;
        let response: CompleteSessionViews = serde_json::from_value(payload)
            .map_err(|err| ApiError::internal(format!("decode remote machine census: {err}")))?;
        response.sessions
    };
    for view in &mut views {
        view.local = machine_id == state.machine_id.as_ref();
        view.record.machine_id = Some(machine_id.clone());
    }
    project_session_views_for_actor(&actor, &mut views);
    redact_json_response(&CompleteSessionViews { sessions: views })
}

pub(super) async fn machine_history_page_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    Query(q): Query<SessionsQuery>,
) -> Result<axum::Json<SessionHistoryPage>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let page = SessionHistoryPageOptions {
        snapshot: q.snapshot.clone(),
        offset: q.offset.unwrap_or(0),
        page_size: q.page_size.unwrap_or(128),
        max_results: q.max_results,
        keep_snapshot: q.keep_snapshot,
    };
    let mut query = FederatedSessionListRequest::from(q);
    query.history_page = Some(page);
    let mut response = if machine_id == state.machine_id.as_ref() {
        let local_state = state.clone();
        let local_actor = actor.clone();
        tokio::task::spawn_blocking(move || local_history_page(&local_state, &local_actor, query))
            .await
            .map_err(|error| ApiError::internal(format!("history page task: {error}")))?
            .map_err(ApiError::from)?
    } else {
        if !state.coordinator {
            return Err(ApiError::bad_request(
                "machine history requires the coordinator",
            ));
        }
        let peer = {
            let peers = state.peers.read().await;
            peers
                .get(&machine_id)
                .filter(|peer| peer.is_online())
                .cloned()
                .ok_or_else(|| {
                    ApiError::not_found(format!("machine `{machine_id}` is not online"))
                })?
        };
        if !peer.supports_paged_history() {
            return Err(ApiError::bad_request(format!(
                "machine `{machine_id}` runs an older daemon without paged history"
            )));
        }
        let payload = peer_data_request(
            &peer,
            &actor,
            &format!("__machine_history__{}", actor.id),
            DataRequestKind::SessionList,
            serde_json::to_value(query)
                .map_err(|error| ApiError::internal(format!("encode history page: {error}")))?,
        )
        .await
        .map_err(|error| error.api(StatusCode::BAD_GATEWAY, "read remote history page"))?;
        serde_json::from_value::<SessionHistoryPage>(payload)
            .map_err(|error| ApiError::internal(format!("decode remote history page: {error}")))?
    };
    for view in &mut response.sessions {
        view.local = machine_id == state.machine_id.as_ref();
        view.record.machine_id = Some(machine_id.clone());
    }
    project_session_views_for_actor(&actor, &mut response.sessions);
    Ok(axum::Json(redact_response(response)?))
}

#[derive(Deserialize, utoipa::IntoParams)]
pub(super) struct ProjectSessionsQuery {
    #[serde(default)]
    pub(super) kind: SessionKindFilter,
}
