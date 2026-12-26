use std::collections::{BTreeMap, BTreeSet};
use std::sync::{LazyLock, Mutex};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    events, paths,
    session::{self, SessionRecord, now_ms},
};

pub(crate) mod host;
pub(crate) mod member;
pub(crate) use member::{Packet, exchange, join};

pub(crate) static CHANGES: LazyLock<tokio::sync::watch::Sender<()>> =
    LazyLock::new(|| tokio::sync::watch::channel(()).0);
static WRITER: Mutex<()> = Mutex::new(());
static LEVELS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str::<Value>(crate::sync::schema::ZERO_SCHEMA_JSON)
        .expect("generated Zero schema")["accessLevels"]
        .take()
});

fn allows(level: &str, action: &str) -> bool {
    LEVELS[level]["allows"]
        .as_array()
        .is_some_and(|actions| actions.iter().any(|a| a == action))
}

fn id(prefix: &str) -> String {
    format!("{prefix}_{:032x}", rand::random::<u128>())
}

#[derive(Default, Serialize, Deserialize)]
struct Registry {
    revision: u64,
    #[serde(skip)]
    people: BTreeMap<String, String>,
    #[serde(skip)]
    policy: Value,
    invitations: BTreeMap<String, member::Invitation>,
    devices: BTreeMap<String, member::Device>,
    grants: Vec<Grant>,
    queue: Vec<member::Prompt>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Grant {
    person: String,
    scope: String,
    holder: Option<String>,
    project_name: Option<String>,
    helpers: bool,
    level: String,
    generation: String,
    since: u64,
    positions: BTreeMap<String, u64>,
}

fn policy_path() -> Result<(std::path::PathBuf, bool)> {
    let repo = crate::global_context::context_repo()?;
    if repo.join("context.toml").is_file() {
        let writer = crate::global_context::load_manifest()?.git.writer_machine;
        if !writer.is_empty() {
            ensure!(
                writer == crate::machine::Machine::load_or_init()?.id(),
                "manage sharing on the context writer {writer}"
            );
            return Ok((repo.join(crate::account_credentials::REGISTRY_SOURCE), true));
        }
    }
    Ok((
        paths::config_file(crate::account_credentials::REGISTRY_SOURCE)?,
        false,
    ))
}

fn load() -> Result<Registry> {
    let Some(mut db) = paths::read_json_opt::<Registry>(&paths::state_dir()?.join("access.json"))?
    else {
        return Ok(Registry::default());
    };
    let (file, _) = policy_path()?;
    let mut fleet = paths::read_json_opt::<Value>(&file)?.unwrap_or_default();
    db.policy = fleet["access"].take();
    if !db.policy.is_null() {
        db.people = serde_json::from_value(db.policy["people"].clone())?;
    }
    // restoring a config checkout cannot restore a device or a retired generation.
    db.devices.retain(|_, d| db.people.contains_key(&d.person));
    db.grants.retain(|g| {
        db.people.contains_key(&g.person)
            && g.holder
                .as_ref()
                .is_none_or(|holder| db.policy["bots"][&g.person][holder] == g.policy())
    });
    Ok(db)
}

impl Registry {
    fn publish_policy(&self) -> Result<()> {
        let mut bots = json!({});
        for grant in &self.grants {
            if let Some(holder) = &grant.holder {
                bots[&grant.person][holder] = grant.policy();
            }
        }
        let policy = json!({"people":self.people,"bots":bots});
        if policy == self.policy || (self.policy.is_null() && self.people.is_empty()) {
            return Ok(());
        }
        let (file, managed) = policy_path()?;
        let _lock = crate::global_context::ContextLock::acquire("git")?;
        let mut fleet = paths::read_json_opt::<Value>(&file)?.unwrap_or_else(|| json!({}));
        ensure!(
            fleet.is_object() && fleet["access"] == self.policy,
            "access configuration changed"
        );
        fleet["access"] = policy;
        if managed {
            crate::global_context::publish_registry_change_locked(&[(
                file,
                Some(serde_json::to_vec_pretty(&fleet)?),
            )])?;
        } else {
            paths::atomic_write_json_private(&file, &fleet)?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        paths::atomic_write_json_private(&paths::state_dir()?.join("access.json"), self)
    }

    fn retire(&mut self, person: &str) {
        self.people.remove(person);
        self.grants.retain(|g| g.person != person);
        self.devices.retain(|_, d| d.person != person);
        self.invitations.retain(|_, i| i.person != person);
    }

    fn commit(&mut self) -> Result<()> {
        self.publish_policy()?;
        self.revision += 1;
        self.queue.retain(|p| {
            self.devices.contains_key(&p.device)
                && self.grants.iter().any(|g| g.generation == p.generation)
        });
        self.save()?;
        CHANGES.send_replace(());
        Ok(())
    }
}

type Live = BTreeMap<String, SessionRecord>;

fn live() -> Result<Live> {
    Ok(session::list_records(session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?
    .into_iter()
    .filter(|r| r.successor_id.is_none() && r.harness != crate::harness::Harness::Shell)
    .map(|r| (r.id.clone(), r))
    .collect())
}

fn holder(r: &SessionRecord) -> Option<&str> {
    r.launch_receipt.as_ref()?.holder.as_deref()
}

fn descends(r: &SessionRecord, root: &str, live: &Live) -> bool {
    let mut r = r;
    for _ in 0..64 {
        let Some(parent) = r
            .launch_receipt
            .as_ref()
            .and_then(|l| l.launch_parent.as_deref())
        else {
            return false;
        };
        if parent == root {
            return true;
        }
        let Some(next) = live.get(parent) else {
            return false;
        };
        r = next;
    }
    false
}

fn project(reference: &str, live: &Live) -> Result<(String, String)> {
    let machine = crate::machine::this_machine_id();
    let mut names = BTreeMap::new();
    for r in live.values() {
        if let Some(id) = &r.project_id {
            names
                .entry(id.clone())
                .or_insert_with(|| crate::scope::project_name(std::path::Path::new(&r.cwd)));
        }
    }
    for p in crate::projects::configured_projects(machine.as_deref()) {
        names.insert(p.project_id, p.name);
    }
    if let Some(name) = names.remove(reference) {
        return Ok((reference.to_owned(), name));
    }
    let mut matches = names.into_iter().filter(|(_, name)| name == reference);
    let found = matches.next().context("project unavailable")?;
    ensure!(matches.next().is_none(), "ambiguous project, use its id");
    Ok(found)
}

impl Grant {
    fn policy(&self) -> Value {
        json!({"scope":self.scope,"level":self.level,"helpers":self.helpers})
    }

    fn new(person: String, scope: &str, level: String, live: &Live) -> Result<Self> {
        ensure!(allows(&level, "view"), "unknown access level");
        let (kind, reference) = scope
            .split_once(':')
            .context("use project:NAME_OR_ID, chat:ID, tree:ID or bot:ID")?;
        let mut binding = None;
        let mut project_name = None;
        let target = match kind {
            "project" => {
                let (id, name) = project(reference, live)?;
                project_name = Some(name);
                id
            }
            "item" => {
                let record = live.get(reference).context("chat unavailable")?;
                match (holder(record), &record.agent) {
                    (Some(identity), Some(agent)) => {
                        binding = Some(identity.to_owned());
                        agent.clone()
                    }
                    _ => reference.to_owned(),
                }
            }
            "bot" => {
                let mut matches = live
                    .values()
                    .filter(|r| r.agent.as_deref() == Some(reference) && holder(r).is_some());
                let record = matches.next().context("no official live holder")?;
                ensure!(matches.next().is_none(), "ambiguous bot scope");
                binding = holder(record).map(str::to_owned);
                reference.to_owned()
            }
            "chat" | "tree" => {
                let target = crate::succession::current(reference)?;
                ensure!(live.contains_key(&target), "chat unavailable");
                target
            }
            _ => bail!("use project:NAME_OR_ID, chat:ID, tree:ID or bot:ID"),
        };
        let kind = match kind {
            "item" if binding.is_some() => "bot",
            "item" => "chat",
            k => k,
        };
        let mut grant = Self {
            person,
            scope: format!("{kind}:{target}"),
            holder: binding,
            project_name,
            helpers: kind == "tree",
            level,
            generation: id("g"),
            since: now_ms(),
            positions: BTreeMap::new(),
        };
        grant.capture(live)?;
        Ok(grant)
    }

    fn root<'a>(&self, live: &'a Live) -> Option<&'a SessionRecord> {
        let (kind, target) = self.scope.split_once(':')?;
        match kind {
            "bot" => live.values().find(|r| {
                r.agent.as_deref() == Some(target)
                    && holder(r).is_some()
                    && holder(r) == self.holder.as_deref()
            }),
            "chat" => live.get(&crate::succession::current(target).ok()?),
            "tree" => live.get(target),
            _ => None,
        }
    }

    fn targets<'a>(&self, live: &'a Live) -> Vec<&'a SessionRecord> {
        if let Some(id) = self.scope.strip_prefix("project:") {
            return live
                .values()
                .filter(|r| r.project_id.as_deref() == Some(id))
                .collect();
        }
        let Some(root) = self.root(live) else {
            return vec![];
        };
        let mut targets = vec![root];
        if self.helpers {
            targets.extend(
                live.values()
                    .filter(|r| r.id != root.id && descends(r, &root.id, live)),
            );
        }
        targets
    }

    fn capture(&mut self, live: &Live) -> Result<()> {
        for r in self.targets(live) {
            if !self.positions.contains_key(&r.id) {
                self.positions
                    .insert(r.id.clone(), events::last_seq(&r.events_path)?);
            }
        }
        Ok(())
    }

    fn rows(&self, live: &Live) -> Vec<Value> {
        let targets = self.targets(live);
        let root = if self.project_name.is_some() {
            Some(&self.scope)
        } else {
            targets.first().map(|r| &r.id)
        };
        targets.iter().map(|r| json!({
            "person":self.person,"target":r.id,"scope":self.scope,"level":self.level,
            "helpers":self.helpers,"root":root,"since":self.since,"position":self.positions.get(&r.id).copied().unwrap_or_default(),
            "bot":holder(r).is_some(),
            "title":crate::redaction::redact(r.title.as_deref().or(r.slug.as_deref()).unwrap_or("Chat")),
            "state":r.state,"generation":self.generation
        })).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Edit {
    Invite {
        name: String,
        scope: Option<String>,
        level: String,
        expires: Option<String>,
    },
    Grant {
        person: String,
        scope: String,
        level: String,
    },
    Helpers {
        target: String,
        helpers: bool,
    },
    Revoke {
        person: String,
        scope: Option<String>,
    },
    Match {
        invite: String,
        number: u8,
    },
    List {
        person: Option<String>,
    },
    Join {
        link: String,
    },
    Device,
}

impl Registry {
    fn project(&self, person: Option<&str>) -> Result<Value> {
        let visible = |p: &str| person.is_none_or(|id| id == p);
        let live = if self.grants.is_empty() {
            Live::new()
        } else {
            live()?
        };
        let people: Vec<_> = self
            .people
            .iter()
            .filter(|(p, _)| visible(p))
            .map(|(id, name)| json!({"id":id,"name":name}))
            .collect();
        let grants: Vec<_> = self
            .grants
            .iter()
            .filter(|g| visible(&g.person))
            .flat_map(|g| {
                let mut rows = g.rows(&live);
                if let Some(title) = &g.project_name {
                    rows.push(json!({"person":g.person,"target":g.scope,"root":g.scope,"scope":g.scope,
                        "level":g.level,"title":title,"helpers":false,"since":g.since,"position":0}));
                }
                rows
            })
            .collect();
        let devices: Vec<_> = self
            .devices
            .iter()
            .filter(|(_, d)| visible(&d.person))
            .map(|(id, d)| json!({"id":id,"person":d.person}))
            .collect();
        let invites: Vec<_> = self
            .invitations
            .iter()
            .filter(|(_, i)| i.expires > now_ms() && visible(&i.person))
            .map(|(id, i)| i.row(id))
            .collect();
        Ok(
            json!({"people":people,"grants":grants,"devices":devices,"invites":invites,"revision":self.revision}),
        )
    }
}

pub(crate) fn projection() -> Result<Option<Value>> {
    let db = load()?;
    if db.revision == 0 {
        return Ok(None);
    }
    db.project(None).map(Some)
}

pub(crate) fn shared(session: &str) -> Result<bool> {
    let db = load()?;
    if db.grants.is_empty() {
        return Ok(false);
    }
    let live = live()?;
    Ok(db
        .grants
        .iter()
        .any(|g| g.targets(&live).iter().any(|r| r.id == session)))
}

pub(crate) fn apply(edit: Edit, revision: Option<u64>) -> Result<Value> {
    let _guard = WRITER
        .lock()
        .map_err(|_| anyhow::anyhow!("access writer unavailable"))?;
    let mut db = load()?;
    ensure!(
        revision.is_none_or(|n| n == db.revision),
        "sharing changed, reopen People"
    );
    let mut result = json!({"ok":true});
    match edit {
        Edit::List { person } => return db.project(person.as_deref()),
        Edit::Invite {
            name,
            scope,
            level,
            expires,
        } => {
            let name = name.trim();
            ensure!(
                !name.is_empty() && name.len() <= 100 && !name.contains(char::is_control),
                "invalid name"
            );
            let ttl = expires
                .as_deref()
                .map(tm_machine::time::parse_duration_ms)
                .transpose()?
                .unwrap_or(86_400_000);
            ensure!((1..=86_400_000).contains(&ttl), "invites expire within 24h");
            let person = id("p");
            let grant = scope
                .map(|s| Grant::new(person.clone(), &s, level, &live()?))
                .transpose()?;
            result = db.invite(person, name.to_owned(), grant, ttl)?;
        }
        Edit::Match { invite, number } => result = db.approve(&invite, number)?,
        Edit::Grant {
            person,
            scope,
            level,
        } => {
            ensure!(db.people.contains_key(&person), "unknown person");
            let live = live()?;
            let mut grant = Grant::new(person.clone(), &scope, level, &live)?;
            let root = grant.root(&live).map(|r| &r.id);
            if let Some(previous) = db.grants.iter_mut().find(|g| {
                g.person == person
                    && (g.scope == grant.scope
                        || root.is_some_and(|id| g.root(&live).is_some_and(|r| &r.id == id)))
            }) {
                if grant.holder.is_some() && grant.holder == previous.holder {
                    grant.helpers = previous.helpers;
                }
                let covered = previous.targets(&live);
                grant.positions.clear();
                for next in grant.targets(&live) {
                    if covered.iter().any(|r| r.id == next.id) {
                        grant.positions.insert(
                            next.id.clone(),
                            previous
                                .positions
                                .get(&next.id)
                                .copied()
                                .unwrap_or_default(),
                        );
                    }
                }
                grant.since = previous.since;
                grant.capture(&live)?;
                *previous = grant;
            } else {
                db.grants.push(grant);
            }
        }
        Edit::Helpers { target, helpers } => {
            let live = live()?;
            for grant in db
                .grants
                .iter_mut()
                .filter(|g| g.root(&live).is_some_and(|r| r.id == target))
            {
                if grant.helpers == helpers {
                    continue;
                }
                grant.helpers = helpers;
                grant.generation = id("g");
                if grant.holder.is_none() {
                    grant.scope = format!("{}:{target}", if helpers { "tree" } else { "chat" });
                }
                grant.positions.retain(|id, _| *id == target);
                grant.capture(&live)?;
            }
        }
        Edit::Revoke {
            person,
            scope: Some(scope),
        } => {
            let mut scope = scope;
            if let Some(name) = scope.strip_prefix("project:")
                && !db
                    .grants
                    .iter()
                    .any(|g| g.person == person && g.scope == scope)
            {
                let mut matches = db
                    .grants
                    .iter()
                    .filter(|g| g.person == person && g.project_name.as_deref() == Some(name));
                let resolved = matches
                    .next()
                    .context("project grant unavailable")?
                    .scope
                    .clone();
                ensure!(matches.next().is_none(), "ambiguous project, use its id");
                scope = resolved;
            }
            let count = db.grants.len();
            let current = |s: &str| {
                s.strip_prefix("chat:")
                    .and_then(|id| crate::succession::current(id).ok())
            };
            let target = current(&scope);
            db.grants.retain(|g| {
                g.person != person
                    || (g.scope != scope && (target.is_none() || current(&g.scope) != target))
            });
            ensure!(count != db.grants.len(), "grant unavailable");
        }
        Edit::Revoke {
            person,
            scope: None,
        } => {
            if db.people.contains_key(&person) {
                db.retire(&person)
            } else if db.devices.remove(&person).is_none() {
                ensure!(
                    db.invitations.remove(&person).is_some(),
                    "unknown invitation, device or person"
                );
            }
        }
        Edit::Join { .. } | Edit::Device => bail!("requires a device"),
    }
    db.commit()?;
    Ok(result)
}
