//! tasks: the durable work unit (`plans/tasks-feature.md`). a task outlives its session.
//! open tasks in a git-backed lane live at `refs/team-machine/tasks/<id>`; closed ones move to `refs/team-machine/task-archive` on compaction. a cache under the repo's common git dir keeps records fast to read; the daemon projects it into Zero.
//! the cli and daemon rest both write through the functions here, one writer: load, mutate and atomic cache write happen under the task's `.lock`.
//! a claim is liveness-based, not a ttl: `claimed_by` holds only while that session's control socket is reachable. a dead holder's claim releases at the next reconcile and `in_progress` reverts to `open`.
//! session ids are machine-namespaced, so an unknown holder may be live elsewhere: only the claim's own machine (`claimed_by_machine`) releases it, except that any peer releases claims of a revoked machine.
//! cache locks cover file io only; ref publishes run after release under a repo-local ref lock, and network waits never hold it. git lock files are never removed here.
//! remote sync never blocks a command: writes land locally and the daemon runs one lane sync per lane ([`publish_in_process`]): throttled fetch, per-field last-writer-wins merge, lease-guarded push with bounded retry. sync failures go to the lane's sync log and print as a warning after the command's own result. cache-miss lookups and claims do wait for a targeted fetch.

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
