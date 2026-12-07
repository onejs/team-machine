//! Inbox reads, replies and the shared publisher behind `tm share`.

use std::io::{self, IsTerminal, Read, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::inbox::{self, InboxItem, InboxKind, InboxPayload, InboxQuestionOption, NewInboxItem};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct MarkdownPost {
    pub title: Option<String>,
    pub body: Option<String>,
    pub thread: Option<String>,
    pub key: Option<String>,
    pub images: Vec<String>,
    pub severity: Option<String>,
    pub session_id: Option<String>,
    pub auto_open: bool,
    pub json: bool,
}

#[derive(Debug, Clone)]
pub struct AskRequest {
    pub question: String,
    pub options: Vec<String>,
    pub thread: Option<String>,
    pub timeout_seconds: u64,
    pub no_wait: bool,
    pub json: bool,
}

#[derive(Debug, Clone)]
pub enum InboxRequest {
    List {
        unread: bool,
        kind: Option<String>,
        thread: Option<String>,
        all: bool,
        json: bool,
    },
    Digest {
        unread: bool,
        all: bool,
        json: bool,
    },
    Show {
        item_id: String,
        json: bool,
    },
    Wait {
        item_id: String,
        timeout_seconds: u64,
        json: bool,
    },
    Read {
        item_id: String,
        unread: bool,
    },
    Answer {
        item_id: String,
        text: Option<String>,
        option_index: Option<usize>,
    },
    Withdraw {
        item_id: String,
        reason: String,
    },
    Mute {
        thread: String,
        unmute: bool,
    },
}

pub fn run_markdown_post(request: MarkdownPost) -> Result<i32> {
    let mut body = match request.body {
        Some(body) => body,
        None => read_stdin_body()?,
    };
    let title = match request.title {
        Some(title) => title,
        // Without an explicit title the first line is the title, which is how
        // every markdown document already works.
        None => body
            .lines()
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim_start_matches('#').trim().to_string())
            .filter(|line| !line.is_empty())
            .context("share needs a --title or a body whose first line can be one")?,
    };
    let mut images: Vec<inbox::InboxImageRef> = request
        .images
        .into_iter()
        .map(|share_id| inbox::InboxImageRef {
            share_id,
            mime_type: None,
        })
        .collect();
    let session_id = request
        .session_id
        .or_else(crate::authorization::current_session);
    if let Some(session_id) = session_id.as_deref()
        && let Ok(session_record) = crate::session::load_record_readonly(session_id)
    {
        crate::share::prepare_inbox_markdown_body(&session_record, &mut body, &mut images);
    }

    let item = inbox::post(NewInboxItem {
        kind: Some(InboxKind::Update),
        title,
        body,
        session_id,
        thread: request.thread,
        severity: request.severity,
        replace_key: request.key,
        payload: InboxPayload {
            auto_open: request.auto_open.then_some(true),
            images,
            ..InboxPayload::default()
        },
        ..NewInboxItem::default()
    })?;

    publish_or_warn(&item);
    deliver(&item)?;
    report(&item, request.json, "posted")
}

pub(crate) fn validate_new_question(question: &str) -> Result<()> {
    validate_question(question.trim())?;
    refuse_repeat_ask()
}

pub(crate) fn run_question(
    request: AskRequest,
    body: String,
    mut payload: InboxPayload,
    session_id: Option<String>,
) -> Result<i32> {
    let question = request.question.trim().to_string();
    payload.options = request
        .options
        .into_iter()
        .map(|label| InboxQuestionOption { label })
        .collect();
    payload.awaiting_answer = Some(!request.no_wait);
    let item = inbox::post(NewInboxItem {
        kind: Some(InboxKind::Question),
        title: question,
        body,
        thread: request.thread,
        session_id,
        payload,
        ..NewInboxItem::default()
    })?;
    let waiter = if request.no_wait {
        None
    } else {
        Some(inbox::acquire_waiter_lock(&item.item_id)?)
    };

    match publish_to_reader(&item)? {
        ReaderDelivery::Confirmed => {}
        // The row is durably queued and the federation session re-offers it
        // every heartbeat, so this is "not confirmed yet", not "will never
        // arrive". Refusing here is what threw away questions whose reader
        // could see them a minute later, and the reader's copy stayed behind
        // as an ask nobody was waiting on any more.
        ReaderDelivery::Queued => eprintln!(
            "queued {} for the coordinator inbox but it has not confirmed it yet; it is retried every 15s",
            item.item_id
        ),
    }
    deliver(&item)?;

    if request.no_wait {
        return report(&item, request.json, "asked");
    }
    wait_and_report(&item, request.timeout_seconds, request.json, waiter)
}

fn wait_and_report(
    item: &InboxItem,
    timeout_seconds: u64,
    json: bool,
    waiter: Option<inbox::WaiterLock>,
) -> Result<i32> {
    let answered = wait_for_answer(&item.item_id, timeout_seconds)?;
    if waiter.is_some() && answered.answered_at_ms.is_none() {
        inbox::stop_waiting(&item.item_id)?;
    }
    let code = report_answer(&answered, timeout_seconds, json)?;
    if let Some(waiter) = waiter {
        if code == 0 && stdout_reaches_reader() {
            inbox::acknowledge_waited_answer(item)?;
        }
        waiter.finish();
    }
    Ok(code)
}

fn stdout_reaches_reader() -> bool {
    use std::io::IsTerminal;
    use std::os::{fd::AsRawFd, unix::process::parent_id};

    let stdout = io::stdout();
    if parent_id() == 1 {
        return false;
    }
    if stdout.is_terminal() {
        return true;
    }
    let fd = stdout.as_raw_fd();
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return false;
    }
    match unsafe { stat.assume_init() }.st_mode & libc::S_IFMT {
        libc::S_IFIFO | libc::S_IFSOCK => true,
        libc::S_IFREG => is_claude_tool_capture(fd),
        _ => false,
    }
}

// claude spools bash stdout to a file in the native conversation's task directory.
fn is_claude_tool_capture(fd: i32) -> bool {
    let Some(conversation) = std::env::var_os("CLAUDE_CODE_SESSION_ID") else {
        return false;
    };
    let Some(path) = crate::process_env::open_fd_path(fd) else {
        return false;
    };
    let Some(tasks) = path.parent() else {
        return false;
    };
    if path.extension().is_none_or(|ext| ext != "output")
        || tasks.file_name().is_none_or(|name| name != "tasks")
    {
        return false;
    }
    let Some(native) = tasks.parent() else {
        return false;
    };
    let root = format!("claude-{}", unsafe { libc::geteuid() });
    native.file_name() == Some(conversation.as_os_str())
        && native.ancestors().nth(2).and_then(|p| p.file_name()) == Some(root.as_ref())
}

fn refuse_repeat_ask() -> Result<()> {
    let Some(session) = crate::authorization::current_session() else {
        return Ok(());
    };
    for open in inbox::list().into_iter().filter(|item| {
        item.has_pending_decision() && item.session_id.as_deref() == Some(session.as_str())
    }) {
        let record = crate::session::load_record(&session)?;
        if let Some(settled) = inbox::withdraw_after_chat(&open, &record)? {
            if settled.withdrawn.is_some() {
                publish_or_warn(&settled);
            }
            continue;
        }
        bail!(
            "{session} already has an open question {} (\"{}\"). Wait for it with `tm session inbox wait {}`.",
            open.item_id,
            open.title,
            open.item_id
        );
    }
    Ok(())
}

/// Print an answer the way `tm session inbox ask` does: the answer text (or the item as
/// JSON) and 0, or a no-answer note and 1 once the timeout ran out.
fn report_answer(item: &InboxItem, timeout_seconds: u64, json: bool) -> Result<i32> {
    match item.answer.as_deref() {
        Some(answer) => {
            let mut stdout = io::stdout().lock();
            if json {
                writeln!(stdout, "{}", serde_json::to_string_pretty(item)?)?;
            } else if let Some(text) =
                answer.strip_suffix("\n\n[This message was dictated via voice.]")
            {
                writeln!(stdout, "[This message was dictated via voice.]\n\n{text}")?;
            } else {
                writeln!(stdout, "{answer}")?;
            }
            stdout.flush()?;
            Ok(0)
        }
        None if item.withdrawn.is_some() => {
            eprintln!(
                "{} was withdrawn: {}",
                item.item_id,
                item.withdrawn.as_deref().unwrap_or_default()
            );
            Ok(1)
        }
        None => {
            eprintln!(
                "no answer after {timeout_seconds}s — the question is still in the inbox as {}",
                item.item_id
            );
            Ok(1)
        }
    }
}

/// reject command-shaped text before an ask can write or notify.
fn validate_question(question: &str) -> Result<()> {
    let mut words = question.split_whitespace();
    let Some(first) = words.next() else {
        bail!("ask needs a question");
    };
    let is_item_id = |word: &str| {
        word.strip_prefix("i-").is_some_and(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
    };
    if words.clone().next().is_none() && is_item_id(first) {
        bail!(
            "ask received an inbox item id as question text; use `tm session inbox wait {first}` to read its answer or `tm session inbox list --json` to find questions"
        );
    }
    if words.clone().next().is_none() && std::path::Path::new(first).is_file() {
        bail!(
            "the question text is the path of an existing file; pass the question itself, e.g. `tm share {first} --question \"...\"`, so the app shows the question and the file as its attachment"
        );
    }
    let is_flag = |word: &str| word.starts_with('-') && word.len() > 1;
    if matches!(first, "status" | "wait")
        && let Some(item_id) = words.clone().next().filter(|word| is_item_id(word))
        && words.clone().skip(1).all(is_flag)
    {
        let command = if first == "status" { "show" } else { "wait" };
        bail!(
            "ask received `{first}` and an inbox item id as question text; use `tm session inbox {command} {item_id}` to read the posted question"
        );
    }
    if !matches!(
        first,
        "list" | "show" | "read" | "answer" | "mute" | "digest" | "update" | "ask"
    ) {
        return Ok(());
    }
    let command_shape = words.clone().all(is_flag)
        || (matches!(first, "show" | "read" | "answer" | "mute")
            && words.next().is_some_and(is_item_id)
            && words.all(is_flag));
    if command_shape {
        bail!(
            "ask received inbox subcommand `{first}` as question text; you probably meant `tm session inbox {}`",
            question.trim()
        );
    }
    Ok(())
}

/// Poll the item until it carries an answer. One process waiting on one local
/// file costs nothing; there is no daemon round trip and nothing to reconnect
/// if the daemon restarts underneath it. Falls back to the permanent settlement
/// record if the row aged out of `items/` between polls.
pub(crate) fn wait_for_answer(item_id: &str, timeout_seconds: u64) -> Result<InboxItem> {
    let deadline = (timeout_seconds > 0)
        .then(|| std::time::Instant::now() + Duration::from_secs(timeout_seconds));
    let mut last_seen: Option<InboxItem> = None;
    loop {
        let item = match inbox::load(item_id) {
            Ok(item) => {
                last_seen = Some(item.clone());
                item
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
            {
                let Some(settled) = inbox::load_settlement(item_id)? else {
                    return Err(error);
                };
                let mut item = last_seen.unwrap_or_else(|| InboxItem {
                    item_id: settled.item_id.clone(),
                    kind: InboxKind::Question,
                    thread_key: String::new(),
                    thread_title: String::new(),
                    session_id: None,
                    machine_id: None,
                    project_id: None,
                    title: String::new(),
                    body: String::new(),
                    severity: None,
                    payload: None,
                    created_at_ms: settled.answered_at_ms,
                    read_at_ms: Some(settled.answered_at_ms),
                    answered_at_ms: None,
                    answer: None,
                    answer_data: None,
                    withdrawn: None,
                    muted: false,
                    repeat_count: 0,
                    last_repeat_ms: settled.answered_at_ms,
                    digest: String::new(),
                    escalated_at_ms: None,
                    escalated_kind: None,
                    escalated_ok: None,
                });
                item.answered_at_ms = Some(settled.answered_at_ms);
                item.answer = settled.answer;
                item.answer_data = settled.answer_data;
                item.withdrawn = settled.withdrawn;
                return Ok(item);
            }
            Err(error) => return Err(error),
        };
        if item.answered_at_ms.is_some() {
            return Ok(item);
        }
        if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            return Ok(item);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

pub fn run(request: InboxRequest) -> Result<i32> {
    match request {
        InboxRequest::List {
            unread,
            kind,
            thread,
            all,
            json,
        } => list(unread, kind.as_deref(), thread.as_deref(), all, json),
        InboxRequest::Digest { unread, all, json } => digest(unread, all, json),
        InboxRequest::Wait {
            item_id,
            timeout_seconds,
            json,
        } => {
            let item = inbox::load(&item_id)?;
            if item.kind != InboxKind::Question {
                bail!("{item_id} is a {}, not a question", item.kind.as_str());
            }
            let waiter = inbox::acquire_open_waiter(&item_id)?;
            wait_and_report(&item, timeout_seconds, json, waiter)
        }
        InboxRequest::Show { item_id, json } => {
            let item = match inbox::load(&item_id) {
                Ok(item) => item,
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
                {
                    if let Some(remote) = fetch_remote_item(&item_id) {
                        remote
                    } else if let Some(settled) = inbox::load_settlement(&item_id)? {
                        if json {
                            println!("{}", serde_json::to_string_pretty(&settled)?);
                        } else {
                            println!(
                                "question {} (row evicted, settled answer kept)",
                                settled.item_id
                            );
                            if let Some(title) = &settled.title {
                                println!("title: {title}");
                            }
                            if let Some(share_id) = &settled.share_id {
                                println!("share: {share_id}");
                            }
                            match &settled.withdrawn {
                                Some(reason) => println!("withdrawn: {reason}"),
                                None => {
                                    println!(
                                        "answered: {}",
                                        settled.answer.as_deref().unwrap_or("")
                                    );
                                    if let Some(data) = &settled.answer_data {
                                        println!("answer_data: {data}");
                                    }
                                }
                            }
                            println!("answered at: {}", settled.answered_at_ms);
                        }
                        return Ok(0);
                    } else {
                        return Err(error.context(format!(
                            "inbox item `{item_id}` was not found locally or on the fleet daemon"
                        )));
                    }
                }
                Err(error) => return Err(error),
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&item)?);
            } else {
                println!("{}  {}", item.kind.as_str(), item.title);
                println!("thread: {} ({})", item.thread_title, item.thread_key);
                if let Some(machine) = &item.machine_id {
                    println!("machine: {machine}");
                }
                if let Some(share_id) = item
                    .payload
                    .as_ref()
                    .and_then(|payload| payload.share_id.as_deref())
                {
                    println!("share: {share_id}");
                }
                match item.read_at_ms {
                    Some(read_at) => println!("read: {read_at}"),
                    None => println!("read: unread"),
                }
                if item.repeat_count > 0 {
                    println!("repeats: x{}", item.repeat_count + 1);
                }
                if let Some(answer) = &item.answer {
                    println!("answered: {answer}");
                }
                if let Some(data) = &item.answer_data {
                    println!("answer_data: {data}");
                }
                if let Some(reason) = &item.withdrawn {
                    println!("withdrawn: {reason}");
                }
                if !item.body.is_empty() {
                    println!("\n{}", item.body);
                }
            }
            // a person reading it is reading it; an agent checking on its own
            // question must not dismiss it before the owner has seen it, the
            // same exemption share views give agent sessions.
            if crate::authorization::current_session().is_none() {
                let _ = inbox::set_read(&item_id, true);
            }
            Ok(0)
        }
        InboxRequest::Read { item_id, unread } => {
            let item = inbox::set_read(&item_id, !unread)?;
            println!(
                "{} marked {}",
                item.item_id,
                if unread { "unread" } else { "read" }
            );
            Ok(0)
        }
        InboxRequest::Answer {
            item_id,
            text,
            option_index,
        } => answer_item(item_id, text, option_index),
        InboxRequest::Withdraw { item_id, reason } => {
            let session = crate::authorization::current_session();
            let item = inbox::withdraw(&item_id, &reason, session.as_deref())?;
            publish_or_warn(&item);
            println!("{} withdrawn: {reason}", item.item_id);
            Ok(0)
        }
        InboxRequest::Mute { thread, unmute } => {
            let touched = inbox::set_thread_muted(&thread, !unmute)?;
            println!(
                "{thread} {} ({touched} item(s) updated)",
                if unmute { "unmuted" } else { "muted" }
            );
            Ok(0)
        }
    }
}

/// Option index resolution lives here rather than being restated per caller, so
/// the CLI and the app agree on what "option 1" means.
pub fn resolve_answer(
    item: &InboxItem,
    text: Option<String>,
    option_index: Option<usize>,
) -> Result<String> {
    if let Some(reason) = &item.withdrawn {
        bail!(
            "{} was withdrawn by its asker ({reason}); there is no open decision to answer",
            item.item_id
        );
    }
    match (text, option_index) {
        (Some(text), None) => {
            if text.trim().is_empty() {
                bail!("answer text must not be empty");
            }
            Ok(text)
        }
        (None, Some(index)) => {
            let options = item
                .payload
                .as_ref()
                .map(|payload| payload.options.as_slice())
                .unwrap_or_default();
            let option = options.get(index).with_context(|| {
                format!(
                    "option index {index} is out of range for {} option(s)",
                    options.len()
                )
            })?;
            Ok(option.label.clone())
        }
        _ => bail!("answer needs exactly one of TEXT or --option-index"),
    }
}

/// Text output is a bounded summary. Threads arrive most urgent first, so the
/// top of the list is what needs attention; `--all` and `--json` print everything.
const DEFAULT_THREADS: usize = 15;
const DEFAULT_DIGEST_THREADS: usize = 40;
const DEFAULT_ITEMS_PER_THREAD: usize = 3;
const LIST_TITLE_CHARS: usize = 200;

/// Fetch one inbox item by question `item_id` or linked `share_id`, checking
/// local disk (items + settled-answers) first and then the fleet daemon.
pub(crate) fn fetch_item(id: &str) -> Result<Option<InboxItem>> {
    if let Some(item) = inbox::load_item_or_settled(id)? {
        return Ok(Some(item));
    }
    Ok(fetch_remote_item(id))
}

fn fetch_remote_item(id: &str) -> Option<InboxItem> {
    if id.is_empty() || id.contains('/') || id.contains('?') || id.contains('#') {
        return None;
    }
    let client = crate::commands::federated::DaemonClient::load_fleet()
        .or_else(|_| crate::commands::federated::DaemonClient::load())
        .ok()?;
    client.get_json(&format!("/api/inbox/{id}")).ok()
}

pub(crate) fn list_threads(
    unread: bool,
    kind: Option<&str>,
    thread: Option<&str>,
) -> Vec<inbox::InboxThread> {
    let items: Vec<InboxItem> = inbox::list()
        .into_iter()
        .filter(|item| !unread || item.is_unread())
        .filter(|item| kind.is_none_or(|kind| item.kind.as_str() == kind))
        .filter(|item| thread.is_none_or(|thread| item.thread_key == thread))
        .collect();

    inbox::threads(&items)
}

fn list(
    unread: bool,
    kind: Option<&str>,
    thread: Option<&str>,
    all: bool,
    json: bool,
) -> Result<i32> {
    let threads = list_threads(unread, kind, thread);
    if json {
        println!("{}", serde_json::to_string_pretty(&threads)?);
        return Ok(0);
    }
    if threads.is_empty() {
        println!("nothing needs you");
        return Ok(0);
    }
    let total_threads = threads.len();
    let total_items: usize = threads.iter().map(|thread| thread.items.len()).sum();
    let total_unread: usize = threads.iter().map(|thread| thread.unread).sum();
    let thread_limit = if all { total_threads } else { DEFAULT_THREADS };
    let item_limit = if all {
        usize::MAX
    } else {
        DEFAULT_ITEMS_PER_THREAD
    };
    let mut items_hidden = 0;
    let mut titles_cut = false;
    for thread in threads.iter().take(thread_limit) {
        let unread = if thread.unread > 0 {
            format!(" [{} unread]", thread.unread)
        } else {
            String::new()
        };
        let muted = if thread.muted { " (muted)" } else { "" };
        println!("{}{unread}{muted}", thread.title);
        let hidden = thread.items.len().saturating_sub(item_limit);
        items_hidden += hidden;
        if hidden > 0 {
            println!("    … {hidden} older item(s) hidden");
        }
        for item in &thread.items[hidden..] {
            let mark = if item.is_unread() { "*" } else { " " };
            let repeats = if item.repeat_count > 0 {
                format!(" x{}", item.repeat_count + 1)
            } else {
                String::new()
            };
            let blocked = if item.has_pending_decision() {
                " <- waiting on you"
            } else {
                ""
            };
            // a question's title can be its whole body; the list names it, `show` reads it.
            let (title, cut) = if all {
                (item.title.clone(), false)
            } else {
                crate::mailbox::truncate_preview(&item.title, LIST_TITLE_CHARS)
            };
            titles_cut |= cut;
            println!(
                "  {mark} {:<7} {:<10} {title}{repeats}{blocked}",
                item.kind.as_str(),
                item.item_id,
            );
        }
    }
    if total_threads > thread_limit || items_hidden > 0 || titles_cut {
        println!(
            "showing {} of {total_threads} threads, newest {DEFAULT_ITEMS_PER_THREAD} items each ({total_items} items, {total_unread} unread); `tm session inbox list --all` for everything, `tm session inbox digest` for one line per thread, --unread/--kind/--thread to narrow, `tm session inbox show <item>` for one item",
            total_threads.min(thread_limit)
        );
    }
    Ok(0)
}

/// One rolled-up line per thread: the short view a fresh coordinator reads
/// to see what it missed while it was gone. Read-only; nothing here marks
/// read, mutes, or evicts.
fn digest(unread_only: bool, all: bool, json: bool) -> Result<i32> {
    let items: Vec<InboxItem> = inbox::list()
        .into_iter()
        .filter(|item| !unread_only || item.is_unread())
        .collect();
    let rows = inbox::digest(&items);
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    if rows.is_empty() {
        println!("nothing needs you");
        return Ok(0);
    }
    let total: usize = rows.iter().map(|row| row.total).sum();
    let unread: usize = rows.iter().map(|row| row.unread).sum();
    let now = crate::session::now_ms();
    println!(
        "inbox digest: {unread} unread of {total} items in {} threads",
        rows.len()
    );
    let shown = if all {
        rows.len()
    } else {
        rows.len().min(DEFAULT_DIGEST_THREADS)
    };
    let total_threads = rows.len();
    for row in rows.into_iter().take(shown) {
        let blocked = if row.blocking_questions > 0 {
            format!(", {} blocking", row.blocking_questions)
        } else {
            String::new()
        };
        println!(
            "{} [{} unread of {}{blocked}] oldest {} — {}",
            row.title,
            row.unread,
            row.total,
            crate::commands::format_age(now.saturating_sub(row.oldest_ms)),
            row.latest_title
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(100)
                .collect::<String>(),
        );
    }
    if shown < total_threads {
        println!(
            "showing {shown} of {total_threads} threads; `tm session inbox digest --all` for every thread, --unread to narrow, or pipe to sed -n"
        );
    }
    Ok(0)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboxFederateResponse {
    accepted: bool,
}

/// Whether the machine the reader's app reads from holds this row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderDelivery {
    /// The coordinator confirms the row is in its inbox.
    Confirmed,
    /// Durably queued for the coordinator, not confirmed within the window.
    /// The federation session retries it every heartbeat, so this is a slow
    /// route rather than a dead one.
    Queued,
}

/// On a participant, hand the item to the coordinator inbox so the reader's
/// app can see it. Standalone and coordinator posts are already in the store
/// the app reads.
pub(crate) fn publish_to_reader(item: &InboxItem) -> Result<ReaderDelivery> {
    if crate::federation::Network::load()?.is_none() {
        return Ok(ReaderDelivery::Confirmed);
    }
    let client = crate::commands::federated::DaemonClient::load()
        .context("load daemon client to federate an inbox item")?;
    // Longer than the daemon's own wait for the coordinator's ack: it re-kicks
    // the queue while it waits, and giving up on the HTTP call first would
    // report a dead route for one that is still retrying.
    let response: InboxFederateResponse = match client.post_json_with_timeout(
        "/api/inbox/federate",
        &serde_json::json!({ "itemId": item.item_id }),
        Duration::from_secs(30),
    ) {
        Ok(response) => response,
        // The daemon was not listening (a restart window, a stale serve
        // record). Nothing queued the item, so nothing would ever retry it.
        // Write the same durable outbound copy the daemon's handler writes;
        // its federation session flushes it on connect and every heartbeat,
        // and the coordinator dedupes on the item id.
        Err(error) if daemon_unreachable(&error) => {
            inbox::queue_for_coordinator(item)
                .context("queue inbox item for the coordinator while the daemon is unreachable")?;
            return Ok(ReaderDelivery::Queued);
        }
        Err(error) => return Err(error.context("federate inbox item to the coordinator")),
    };
    Ok(if response.accepted {
        ReaderDelivery::Confirmed
    } else {
        ReaderDelivery::Queued
    })
}

/// Whether the request never got a daemon answer: refused or dropped
/// connection. A timeout is excluded because the daemon was there and has
/// already queued the item.
fn daemon_unreachable(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|error| error.is_connect() || (error.is_request() && !error.is_timeout()))
    })
}

/// Publish an item the caller is not parked on (`tm share`, `tm session inbox update`).
///
/// Best-effort like the inbox write itself: the local row is already durable
/// and the queue retries, so a slow or absent coordinator must not fail the
/// command. A route that could not even be queued is worth seeing, because
/// nothing will retry it.
pub(crate) fn publish_or_warn(item: &InboxItem) {
    match publish_to_reader(item) {
        Ok(ReaderDelivery::Confirmed) => {}
        Ok(ReaderDelivery::Queued) => eprintln!(
            "posted; queued for the coordinator inbox, retried every heartbeat until it confirms"
        ),
        Err(error) => eprintln!("posted, but it will not reach the reader's inbox: {error:#}"),
    }
}

fn answer_item(item_id: String, text: Option<String>, option_index: Option<usize>) -> Result<i32> {
    match crate::commands::federated::DaemonClient::load() {
        Ok(client) => {
            let answered: InboxItem = client
                .post_json_with_timeout(
                    "/api/inbox/answer",
                    &serde_json::json!({
                        "id": item_id,
                        "text": text,
                        "optionIndex": option_index,
                    }),
                    Duration::from_secs(15),
                )
                .context("answer inbox item through the daemon")?;
            let answer = answered.answer.as_deref().unwrap_or_default();
            println!("{} answered: {answer}", answered.item_id);
            Ok(0)
        }
        Err(_) => {
            let item = inbox::load(&item_id)?;
            if inbox::origin_is_remote(&item) {
                bail!(
                    "answering {} needs a running daemon so the origin waiter on the other machine can receive it",
                    item.item_id
                );
            }
            let answer = resolve_answer(&item, text, option_index)?;
            let answered = inbox::record_answer(&item_id, &answer)?;
            println!("{} answered: {answer}", answered.item_id);
            Ok(0)
        }
    }
}

/// Apply the reader's policy to a freshly posted item: sound it if a rule asks
/// for a push, hand it to an agent if a rule asks for that.
///
/// Both decisions belong to the reader. The sender already said everything it
/// legitimately knows by the time it gets here.
pub(crate) fn deliver(item: &InboxItem) -> Result<()> {
    let config = crate::config::Config::load()?;
    let decision = inbox::decide(item, &config.inbox, crate::session::now_ms());

    if decision.notify == crate::config::InboxNotify::Push {
        // Deliberately not `alert::deliver`. That posts to `/api/alerts`, and
        // every alert becomes an inbox item, so pushing a question this way
        // would draw a second row of kind `alert` saying the same thing and
        // hand it to the alert escalation rules. The ping and the row are
        // different things: this asks the daemon to ping, nothing more.
        //
        // A ping that fails to leave is not worth failing the post over: the
        // item is already durable and already in the app's list.
        if let Err(error) = crate::commands::federated::DaemonClient::load().and_then(|client| {
            client.post_json_with_timeout::<_, serde_json::Value>(
                "/api/inbox/notify",
                &serde_json::json!({ "itemId": item.item_id }),
                Duration::from_secs(5),
            )
        }) {
            eprintln!("posted, but the notification did not go out: {error:#}");
        }
    }

    if let Some(target) = decision.escalate_to {
        match inbox::escalate(item, &target) {
            Ok(Some(session_id)) => eprintln!("escalated to {session_id}"),
            Ok(None) => {}
            Err(error) => eprintln!("escalation failed: {error:#}"),
        }
    }
    Ok(())
}

fn report(item: &InboxItem, json: bool, verb: &str) -> Result<i32> {
    if json {
        println!("{}", serde_json::to_string_pretty(item)?);
    } else {
        println!("{verb} {} to {}", item.item_id, item.thread_title);
    }
    Ok(0)
}

fn read_stdin_body() -> Result<String> {
    let mut stdin = std::io::stdin();
    if stdin.is_terminal() {
        bail!("no body: pass --body, or pipe markdown on stdin");
    }
    let mut body = String::new();
    stdin.read_to_string(&mut body).context("read stdin")?;
    Ok(body.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::validate_question;

    #[test]
    fn question_validation_distinguishes_a_question_from_a_command() {
        {
            for question in [
                "list",
                "show",
                "read",
                "answer",
                "mute",
                "digest",
                "update",
                "ask",
                "show i-1790593679172-74514-0",
                "read i-1790593679172-74514-0",
                "answer i-1790593679172-74514-0",
                "i-1790593679172-74514-0",
                "status i-1790593679172-74514-0",
                "wait i-1790593679172-74514-0",
            ] {
                assert!(validate_question(question).is_err(), "{question}");
            }
        }

        {
            for question in [
                "Can I deploy?",
                "Should I show the diff?",
                "listings are missing?",
                "showcase this?",
                "list?",
                "List the choices?",
                "May I ask you something?",
                "update the docs now or after the deploy?",
                "answer: should we keep X?",
                "answer should we keep X?",
                "show i-123 now or later?",
                "read i-123?",
                "list the choices now?",
                "ask whether we should deploy?",
                "status i-123 now or later?",
                "wait i-123 until tomorrow?",
                "status of the deploy?",
                "wait for approval?",
            ] {
                validate_question(question).unwrap();
            }
            assert!(validate_question(" \n\t").is_err());
        }
    }
}
