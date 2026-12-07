//! Tasks — the durable, git-friendly work unit (`plans/tasks-feature.md`).
//!
//! A session is ephemeral; a **Task** outlives it. Solo lanes store task files
//! locally. In a Git-backed lane, open tasks have a hidden ref (`refs/team-machine/tasks/<id>`)
//! pointing directly at their markdown blob. Explicit compaction moves closed
//! tasks into `refs/team-machine/task-archive`, with one `<id>.md` blob per record.
//! Later edits use independent refs and merge with that archive snapshot.
//! A cache under the repository's
//! common Git directory keeps the records fast and hand-inspectable without
//! touching the worktree. The daemon scans that cache on its own bounded
//! interval and projects rows into Zero (`src/sync/writer.rs`) exactly the way
//! `local_servers`/`sites` do; the CLI
//! (`src/commands/tasks.rs`) and daemon REST both route their writes through the
//! functions here, so there is one implementation of the file format.
//!
//! Phase 1 talks to the File store directly — there is deliberately **no
//! `TaskBackend` trait yet**. That seam waits until Phase 2 when GitHub is its
//! second implementation, so we never ship a one-backend abstraction that
//! bit-rots (the prior-art mistake catalogued in the design doc).
//!
//! Claim/lease is **liveness-based**, not a TTL: a task's `claimed_by` is valid
//! exactly as long as that session is live (`session::is_record_live` — control
//! socket reachability, the same source of truth `list`/GUI use). A claim held
//! by a dead/reaped session auto-releases on the next reconcile and any
//! `in_progress` reverts to `open`, so work never gets stuck under a ghost.
//!
//! Session ids are machine-namespaced, so a holder unknown on this machine is
//! a live session somewhere else — absence is not death, and the sweep keeps
//! such claims. Each claim names its holder's machine (`claimed_by_machine`);
//! only that machine's verdict releases the holder, except when the holder
//! machine was revoked from the fleet, whose orphaned claims any peer releases.
//!
//! All task mutations use one single-writer path: load + mutate + atomic cache
//! write happens while holding the task's `.lock` file. The CLI, REST API,
//! and GUI all call these functions, so concurrent
//! `task update`/`task link` calls merge against the newest file instead of
//! overwriting each other's provenance.
//!
//! Cache locks cover file IO only. Ref publishes run after they release,
//! serialized by a repository local-ref lock with bounded admission. Tracking
//! updates and fetches share a separate lock; network waits never hold the
//! local-ref lock. Expected-old transactions and push leases still arbitrate
//! independent Git writers. Git lock files are never removed by this module.
//!
//! Ordinary remote sync never blocks a command. Writes land locally (cache +
//! ref) and return; the local daemon runs the one lane sync on an in-process
//! per-lane queue ([`publish_in_process`]): throttled fetch, merge,
//! lease-guarded push with a bounded fetch-merge-retry loop. A CLI process asks
//! the daemon to queue it (`POST /api/task-lane-sync`) and never publishes
//! itself. The merge is per scalar field, last-writer-wins by field mark, so
//! concurrent edits to different fields converge instead of the newest record
//! dropping the other's change. The hidden `_task-sync` command runs one sync
//! in the foreground for operators and tests.
//! Sync failures append to the lane's sync log tagged with
//! the task ids they concern, and each command flushes that log as a warning
//! only AFTER printing its own result, so a failed push is never silent and
//! never lands ahead of the result line. Reads serve last-fetched state and
//! say how fresh it is. The daemon's 30-second mirror runs the same engine
//! inline on its blocking thread, so the cache read that follows sees fresh
//! remote state.
//! Cache-miss lookups and claims do wait for targeted remote fetches; lookups
//! report the lane and snapshot age before waiting, without reconciling the
//! rest of the project first.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::events::now_ms;
use crate::paths;
use crate::session;

pub(crate) mod board;
mod dependencies;
mod notes;
pub use dependencies::{dependency_statuses, dependency_statuses_with};
#[cfg(test)]
mod dependencies_integration;

mod record;
pub use record::*;
mod write;
pub use write::*;
mod git;
pub use git::*;
mod lanes;
pub use lanes::*;
mod refs;
pub(crate) use refs::*;
mod lane_sync;
pub(crate) use lane_sync::*;
mod merge;
pub(crate) use merge::*;
mod push;
pub(crate) use push::*;
mod notes_sync;
use notes_sync::*;
mod publish;
pub use publish::*;
mod locate;
pub use locate::*;
mod scan;
pub use scan::*;
mod claims;
pub use claims::*;
mod slot_state;
pub(crate) use slot_state::*;
#[cfg(test)]
mod tests;
