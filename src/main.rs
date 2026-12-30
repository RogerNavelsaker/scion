use anyhow::{Result, bail};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use rhizome::{completions::CompletionShell, doctor};
use rhizome::{
    index, jsonl,
    lock::{FileLock, LockMode},
    output::{Envelope, ErrorCode, ExitCode, OutputArgs, OutputMode, emit_failure},
    ui::{self, Icon, Style},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command as ProcessCommand,
    time::Duration as StdDuration,
};
use turso::Database;

const ROOT: &str = ".scion";
const LOG: &str = "handoffs.jsonl";
const TODOS_LOG: &str = "todos.jsonl";
const DB: &str = "index.db";
const INDEX_SCHEMA_VERSION: u32 = 1;
const LEASE_MINUTES: i64 = 30;
const EXTERNAL_HOURS: i64 = 24;
const STOP_GUARD_THROTTLE_SECONDS: i64 = 60;
const STOP_GUARD_CACHE: &str = ".stop-guard.json";

#[derive(Debug)]
struct CliError {
    code: ExitCode,
    message: String,
    human_message: Option<String>,
}
impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(f)
    }
}
impl std::error::Error for CliError {}
fn cli_error(code: ExitCode, message: impl Into<String>) -> anyhow::Error {
    CliError {
        code,
        message: message.into(),
        human_message: None,
    }
    .into()
}

#[derive(Parser)]
#[command(
    name = "scion",
    about = "Git-native live-state handoff and session continuation CLI",
    version
)]
struct Cli {
    #[command(flatten)]
    output: OutputArgs,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Init,
    Status,
    Doctor,
    MergeDriver {
        base: PathBuf,
        ours: PathBuf,
        theirs: PathBuf,
        path: Option<PathBuf>,
    },
    Capabilities,
    Completions {
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    New {
        task: String,
        #[arg(long)]
        goal: String,
        #[arg(long, default_value = "local")]
        project: String,
        #[arg(long, default_value = "agent")]
        owner: String,
    },
    List {
        #[arg(long)]
        phase: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        stale: bool,
    },
    History {
        task: String,
    },
    Show {
        task: String,
    },
    Update {
        task: String,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        phase: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        expected_until: Option<String>,
        #[arg(long)]
        clear_next: bool,
        #[arg(long)]
        clear_gotchas: bool,
        #[arg(long)]
        now: Option<String>,
        #[arg(long)]
        done: Option<String>,
        #[arg(long)]
        evidence: Option<String>,
        #[arg(long)]
        next: Option<String>,
        #[arg(long)]
        gotchas: Option<String>,
        #[arg(long)]
        resume: Option<String>,
    },
    Resume {
        task: String,
        #[arg(long)]
        owner: String,
        #[arg(long)]
        force: bool,
    },
    Check {
        #[arg(long, conflicts_with_all = ["stop_guard", "open_nudge"])]
        stale_check: bool,
        #[arg(long, conflicts_with_all = ["stale_check", "open_nudge"])]
        stop_guard: bool,
        #[arg(long, conflicts_with_all = ["stale_check", "stop_guard"])]
        open_nudge: bool,
        task: Option<String>,
    },
    Pin {
        task: String,
        invariant: String,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        force: bool,
    },
    Unpin {
        task: String,
        index: usize,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        force: bool,
    },
    Intent {
        task: String,
        cmd: String,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        force: bool,
    },
    Outcome {
        task: String,
        intent_id: u64,
        #[arg(long)]
        exit: i32,
        #[arg(long)]
        evidence: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        force: bool,
    },
    VerifyEvidence {
        task: String,
    },
    Done {
        task: String,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        evidence: String,
    },
    Todo {
        #[command(subcommand)]
        action: TodoAction,
    },
}
#[derive(Subcommand)]
enum TodoAction {
    Add {
        text: String,
        #[arg(long)]
        task: Option<String>,
    },
    List {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        all: bool,
    },
    Done {
        id: String,
    },
    Reopen {
        id: String,
    },
    Drop {
        id: String,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Active,
    Done,
    Failed,
    Cancelled,
    Superseded,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum TodoStatus {
    #[default]
    Open,
    Done,
    Dropped,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct TodoItem {
    id: String,
    text: String,
    status: TodoStatus,
    task_id: Option<String>,
    created_at: String,
    updated_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Working,
    RunningExternal,
    WaitingUser,
    Blocked,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct DoneItem {
    item: String,
    evidence: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct GitState {
    branch: Option<String>,
    head: Option<String>,
    dirty: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct IntentRecord {
    id: u64,
    cmd: String,
    outcome: Option<IntentOutcome>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct IntentOutcome {
    exit: i32,
    evidence: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Handoff {
    task: String,
    status: Status,
    phase: Phase,
    owner: String,
    updated: String,
    lease_until: String,
    expected_until: String,
    project: String,
    goal: String,
    now: String,
    done: Vec<DoneItem>,
    next: Vec<String>,
    gotchas: Vec<String>,
    resume: String,
    #[serde(default)]
    git: Option<GitState>,
    #[serde(default)]
    active_clipboard: Vec<String>,
    #[serde(default)]
    intents: Vec<IntentRecord>,
}
#[derive(Clone, Debug, Serialize)]
struct Listed {
    #[serde(flatten)]
    handoff: Handoff,
    stale_suspected: bool,
}

fn now() -> DateTime<FixedOffset> {
    Utc::now().fixed_offset()
}
fn stamp(t: DateTime<FixedOffset>) -> String {
    t.to_rfc3339()
}
fn parse_phase(s: &str) -> Result<Phase> {
    match s {
        "working" => Ok(Phase::Working),
        "running_external" => Ok(Phase::RunningExternal),
        "waiting_user" => Ok(Phase::WaitingUser),
        "blocked" => Ok(Phase::Blocked),
        _ => Err(cli_error(ExitCode::Usage, format!("invalid phase: {s}"))),
    }
}
fn parse_status(s: &str) -> Result<Status> {
    match s {
        "active" => Ok(Status::Active),
        "done" => Ok(Status::Done),
        "failed" => Ok(Status::Failed),
        "cancelled" => Ok(Status::Cancelled),
        "superseded" => Ok(Status::Superseded),
        _ => Err(cli_error(ExitCode::Usage, format!("invalid status: {s}"))),
    }
}
fn phase_name(phase: &Phase) -> &'static str {
    match phase {
        Phase::Working => "working",
        Phase::RunningExternal => "running_external",
        Phase::WaitingUser => "waiting_user",
        Phase::Blocked => "blocked",
    }
}
fn status_name(status: &Status) -> &'static str {
    match status {
        Status::Active => "active",
        Status::Done => "done",
        Status::Failed => "failed",
        Status::Cancelled => "cancelled",
        Status::Superseded => "superseded",
    }
}
fn store_dir() -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    let root = rhizome::find_store_root(&cwd, ROOT).unwrap_or(cwd);
    Ok(root.join(ROOT))
}
fn store_path(name: &str) -> Result<PathBuf> {
    Ok(store_dir()?.join(name))
}
fn ensure_layout() -> Result<()> {
    let dir = store_dir()?;
    fs::create_dir_all(&dir)?;
    let log = dir.join(LOG);
    OpenOptions::new().create(true).append(true).open(log)?;
    Ok(())
}
fn records_locked(lock_held: bool) -> Result<Vec<Handoff>> {
    let log = store_path(LOG)?;
    if !log.exists() {
        return Ok(Vec::new());
    }
    let _guard = if !lock_held {
        Some(FileLock::acquire(
            store_path(".lock")?,
            LockMode::Shared,
            StdDuration::from_secs(5),
        )?)
    } else {
        None
    };
    let mut r = jsonl::open_jsonl(log)?;
    let mut out = Vec::new();
    while let Some(h) = r.read_next::<Handoff>()? {
        out.push(h);
    }
    Ok(out)
}
fn latest_all() -> Result<Vec<Handoff>> {
    latest_all_locked(false)
}
fn latest_all_locked(lock_held: bool) -> Result<Vec<Handoff>> {
    let mut latest = std::collections::BTreeMap::new();
    for h in records_locked(lock_held)? {
        latest.insert(h.task.clone(), h);
    }
    Ok(latest.into_values().collect())
}
fn find(task: &str) -> Result<Handoff> {
    latest_all()?
        .into_iter()
        .find(|h| h.task == task)
        .ok_or_else(|| cli_error(ExitCode::NotFound, format!("task not found: {task}")))
}
#[cfg(test)]
fn append(h: &Handoff) -> Result<()> {
    if h.done.iter().any(|d| d.evidence.trim().is_empty()) {
        bail!("every Done item requires non-empty evidence");
    }
    ensure_layout()?;
    let _guard = FileLock::acquire(
        store_path(".lock")?,
        LockMode::Exclusive,
        StdDuration::from_secs(5),
    )?;
    let mut f = OpenOptions::new().append(true).open(store_path(LOG)?)?;
    serde_json::to_writer(&mut f, h)?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    Ok(())
}
fn exclusive_lock() -> Result<FileLock> {
    ensure_layout()?;
    Ok(FileLock::acquire(
        store_path(".lock")?,
        LockMode::Exclusive,
        StdDuration::from_secs(5),
    )?)
}
fn find_locked(task: &str) -> Result<Handoff> {
    latest_all_locked(true)?
        .into_iter()
        .find(|h| h.task == task)
        .ok_or_else(|| cli_error(ExitCode::NotFound, format!("task not found: {task}")))
}
fn validate_evidence(evidence: &str) -> Result<()> {
    let (scheme, value) = evidence
        .split_once(':')
        .ok_or_else(|| cli_error(ExitCode::Usage, "invalid evidence: expected scheme:value"))?;
    if !matches!(scheme, "store" | "commit" | "url" | "file" | "cmd") || value.trim().is_empty() {
        return Err(cli_error(
            ExitCode::Usage,
            "invalid evidence: expected non-empty store:, commit:, url:, file:, or cmd: reference",
        ));
    }
    Ok(())
}
fn append_locked(h: &Handoff) -> Result<()> {
    if h.done.iter().any(|d| d.evidence.trim().is_empty()) {
        bail!("every Done item requires non-empty evidence");
    }
    ensure_layout()?;
    let mut buf = serde_json::to_vec(h)?;
    buf.push(b'\n');
    let mut f = OpenOptions::new().append(true).open(store_path(LOG)?)?;
    f.write_all(&buf)?;
    f.sync_all()?;
    Ok(())
}
fn read_todos_locked(lock_held: bool) -> Result<Vec<TodoItem>> {
    let path = store_path(TODOS_LOG)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let _guard = if !lock_held {
        Some(FileLock::acquire(
            store_path(".lock")?,
            LockMode::Shared,
            StdDuration::from_secs(5),
        )?)
    } else {
        None
    };
    let mut r = jsonl::open_jsonl(path)?;
    let mut items = Vec::new();
    while let Some(item) = r.read_next::<TodoItem>()? {
        items.push(item);
    }
    Ok(items)
}
fn write_todos_locked(items: &[TodoItem]) -> Result<()> {
    let path = store_path(TODOS_LOG)?;
    jsonl::atomic_write_jsonl(&path, items)?;
    Ok(())
}
fn next_todo_id(items: &[TodoItem]) -> String {
    let max_num = items
        .iter()
        .filter_map(|item| item.id.strip_prefix("t-")?.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    format!("t-{}", max_num + 1)
}
fn transition_todo(id: &str, new_status: TodoStatus) -> Result<TodoItem> {
    if !store_path(TODOS_LOG)?.exists() {
        return Err(cli_error(ExitCode::NotFound, format!("todo not found: {id}")));
    }
    let _lock = exclusive_lock()?;
    let mut items = read_todos_locked(true)?;
    let ts = stamp(now());
    let updated = {
        let item = items
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or_else(|| cli_error(ExitCode::NotFound, format!("todo not found: {id}")))?;
        item.status = new_status;
        item.updated_at = ts;
        item.clone()
    };
    write_todos_locked(&items)?;
    Ok(updated)
}
async fn rebuild() -> Result<Database> {
    ensure_layout()?;
    let _guard = FileLock::acquire(
        store_path(".lock")?,
        LockMode::Exclusive,
        StdDuration::from_secs(5),
    )?;
    let entries = latest_all_locked(true)?
        .into_iter()
        .map(|h| {
            Ok(index::SourceRecord {
                id: h.task.clone(),
                content: serde_json::to_string(&h)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let temp = store_path(".index-source.jsonl")?;
    let mut serialized = Vec::new();
    for entry in &entries {
        serde_json::to_writer(&mut serialized, entry)?;
        serialized.push(b'\n');
    }
    if fs::read(&temp).ok().as_deref() != Some(serialized.as_slice()) {
        jsonl::atomic_write_jsonl(&temp, &entries)?;
    }
    let db = index::rebuild_if_changed_with_schema_version(
        store_path(DB)?,
        &[index::Source { path: temp }],
        INDEX_SCHEMA_VERSION,
    )
    .await?
    .0;
    Ok(db)
}
fn expired(raw: &str) -> bool {
    DateTime::parse_from_rfc3339(raw)
        .map(|t| t < now())
        .unwrap_or(false)
}
fn stale(h: &Handoff) -> bool {
    if h.status != Status::Active {
        return false;
    }
    match h.phase {
        Phase::Working => expired(&h.lease_until),
        Phase::RunningExternal => expired(&h.expected_until),
        _ => false,
    }
}
async fn list(
    phase: Option<String>,
    status: Option<String>,
    only_stale: bool,
) -> Result<Vec<Listed>> {
    if !store_path(LOG)?.exists() {
        return Ok(Vec::new());
    }
    let db = rebuild().await?;
    let conn = db.connect()?;
    let mut rows = conn
        .query("SELECT content FROM records ORDER BY id", ())
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let h: Handoff = serde_json::from_str(&row.get::<String>(0)?)?;
        let is_stale = stale(&h);
        if phase.as_deref().is_some_and(|p| p != phase_name(&h.phase))
            || status
                .as_deref()
                .is_some_and(|s| s != status_name(&h.status))
            || (only_stale && !is_stale)
        {
            continue;
        }
        out.push(Listed {
            handoff: h,
            stale_suspected: is_stale,
        });
    }
    Ok(out)
}
fn git_output(args: &[&str]) -> Option<String> {
    let root = store_dir().ok()?.parent()?.to_path_buf();
    let output = ProcessCommand::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
fn git_state() -> Option<GitState> {
    let head = git_output(&["rev-parse", "--verify", "HEAD"]);
    git_output(&["rev-parse", "--git-dir"])?;
    let branch = git_output(&["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let dirty = !git_output(&["status", "--porcelain", "--untracked-files=normal"])?.is_empty();
    Some(GitState {
        branch,
        head,
        dirty,
    })
}
fn verify_ref(reference: &str) -> (String, String) {
    let Some((scheme, value)) = reference.split_once(':') else {
        return ("invalid".into(), "invalid reference".into());
    };
    let root = store_dir()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let exists = match scheme {
        "file" => {
            let Some((path, line)) = value.rsplit_once(':') else {
                return ("missing".into(), "expected file:path:line".into());
            };
            let rel = Path::new(path);
            !rel.is_absolute()
                && rel
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                && line
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .is_some_and(|n| {
                        fs::read_to_string(root.join(rel))
                            .is_ok_and(|contents| contents.lines().count() >= n)
                    })
        }
        "store" => {
            let path = Path::new(value);
            !path.is_absolute()
                && path
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                && store_dir().is_ok_and(|dir| dir.join(path).exists())
        }
        "commit" => git_output(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{value}^{{commit}}"),
        ])
        .is_some(),
        "cmd" | "url" => return ("unverified".into(), "scheme is not checked".into()),
        _ => return ("invalid".into(), "unsupported scheme".into()),
    };
    (
        if exists { "verified" } else { "missing" }.into(),
        String::new(),
    )
}
fn render(h: &Handoff) -> String {
    format!(
        "---\ntask: {}\nstatus: {}\nphase: {}\nowner: {}\nupdated: {}\nlease_until: {}\nexpected_until: {}\nproject: {}\n---\n\n# Goal\n{}\n\n# Now\n{}\n\n# Done\n{}\n\n# Next\n{}\n\n# Gotchas\n{}\n\n# Resume\n{}\n\n# [ACTIVE_CLIPBOARD]\n{}\n",
        h.task,
        status_name(&h.status),
        phase_name(&h.phase),
        h.owner,
        h.updated,
        h.lease_until,
        h.expected_until,
        h.project,
        h.goal,
        empty(&h.now),
        items_done(&h.done),
        items(&h.next),
        items(&h.gotchas),
        h.resume,
        if h.active_clipboard.is_empty() {
            "- (none)".into()
        } else {
            h.active_clipboard
                .iter()
                .enumerate()
                .map(|(i, v)| format!("{}. {}", i + 1, v))
                .collect::<Vec<_>>()
                .join("\n")
        }
    )
}
fn empty(s: &str) -> &str {
    if s.is_empty() { "(empty)" } else { s }
}
fn items(xs: &[String]) -> String {
    if xs.is_empty() {
        "- (none)".into()
    } else {
        xs.iter()
            .map(|x| format!("- {x}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}
fn items_done(xs: &[DoneItem]) -> String {
    if xs.is_empty() {
        "- (none)".into()
    } else {
        xs.iter()
            .map(|x| format!("- {} — evidence: {}", x.item, x.evidence))
            .collect::<Vec<_>>()
            .join("\n")
    }
}
fn guard_owner(h: &Handoff, owner: Option<&str>, force: bool) -> Result<()> {
    let env_owner = std::env::var("SCION_OWNER").ok();
    let owner = owner.or(env_owner.as_deref());
    if !force && owner.is_some_and(|owner| owner != h.owner) {
        return Err(cli_error(
            ExitCode::Conflict,
            format!(
                "task {} is owned by {}; use --force to override",
                h.task, h.owner
            ),
        ));
    }
    Ok(())
}
fn renew(h: &mut Handoff) {
    let t = now();
    h.updated = stamp(t);
    h.lease_until = stamp(t + Duration::minutes(LEASE_MINUTES));
    h.expected_until = stamp(t + Duration::hours(EXTERNAL_HOURS));
}
#[derive(Serialize, Deserialize)]
struct GuardNotice {
    details: String,
    emitted_at: i64,
}

// Called with the store lock held, so simultaneous checks share one throttle window.
fn throttle_stop_guard(task: Option<&str>, details: &str) -> Result<bool> {
    let path = store_path(STOP_GUARD_CACHE)?;
    let mut notices: std::collections::BTreeMap<String, GuardNotice> = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let key = serde_json::to_string(&task)?;
    let timestamp = now().timestamp();
    let suppressed = notices.get(&key).is_some_and(|notice| {
        notice.details == details
            && timestamp >= notice.emitted_at
            && timestamp - notice.emitted_at < STOP_GUARD_THROTTLE_SECONDS
    });
    if !suppressed {
        notices.retain(|_, notice| {
            timestamp >= notice.emitted_at
                && timestamp - notice.emitted_at < STOP_GUARD_THROTTLE_SECONDS
        });
        notices.insert(
            key,
            GuardNotice {
                details: details.to_owned(),
                emitted_at: timestamp,
            },
        );
        jsonl::atomic_write(&path, &serde_json::to_vec(&notices)?)?;
    }
    Ok(suppressed)
}
fn clear_stop_guard_notice(task: Option<&str>) -> Result<()> {
    let path = store_path(STOP_GUARD_CACHE)?;
    if !path.exists() {
        return Ok(());
    }
    let bytes = fs::read(&path)?;
    let mut notices: std::collections::BTreeMap<String, GuardNotice> =
        serde_json::from_slice(&bytes)?;
    let key = serde_json::to_string(&task)?;
    if notices.remove(&key).is_some() {
        let data = serde_json::to_vec(&notices)?;
        jsonl::atomic_write(&path, &data)?;
    }
    Ok(())
}
async fn execute(command: Command) -> Result<serde_json::Value> {
    match command {
        Command::Status => {
            let root = store_dir();
            let initialized = root.as_ref().is_ok_and(|r| r.join(LOG).exists());
            let handoffs = if initialized {
                latest_all()?.len()
            } else {
                0
            };
            let todos = if root.as_ref().is_ok_and(|r| r.join(TODOS_LOG).exists()) {
                read_todos_locked(false)?.len()
            } else {
                0
            };
            Ok(serde_json::json!({
                "initialized": initialized,
                "handoffs": handoffs,
                "todos": todos,
            }))
        }
        Command::Doctor => {
            let root = store_dir()?;
            let source = root.join(".index-source.jsonl");
            let report = doctor::doctor(
                &root,
                root.join(".lock"),
                root.join(DB),
                &[index::Source { path: source }],
                INDEX_SCHEMA_VERSION,
            )
            .await?;
            let repo_root = root.parent().unwrap_or(Path::new("."));
            let todos_merge_attr = std::process::Command::new("git")
                .arg("-C")
                .arg(repo_root)
                .args(["check-attr", "merge", "--", ".scion/todos.jsonl"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .and_then(|s| {
                    s.lines()
                        .next()
                        .and_then(|l| l.split(": ").last())
                        .map(|v| v.trim().to_string())
                })
                .unwrap_or_else(|| "unspecified".to_string());
            let merge_driver = std::process::Command::new("git")
                .arg("-C")
                .arg(repo_root)
                .args(["config", "--get", "merge.scion-jsonl.driver"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Ok(serde_json::json!({
                "store_root_exists": report.store_root_exists,
                "lock_writable": report.lock_writable,
                "index_fresh": report.index_fresh,
                "schema_version": report.schema_version,
                "todos_merge_attr": todos_merge_attr,
                "merge_driver": merge_driver,
            }))
        }
        Command::MergeDriver {
            base,
            ours,
            theirs,
            path: _,
        } => {
            let base_str = fs::read_to_string(&base)?;
            let ours_str = fs::read_to_string(&ours)?;
            let theirs_str = fs::read_to_string(&theirs)?;
            match rhizome::merge::merge_jsonl_3way(&base_str, &ours_str, &theirs_str) {
                Ok(merged) => {
                    rhizome::jsonl::atomic_write(&ours, merged.as_bytes())?;
                    Ok(serde_json::Value::Null)
                }
                Err(err) => {
                    eprintln!("scion merge-driver: {err}");
                    Err(cli_error(ExitCode::Conflict, err.to_string()))
                }
            }
        }
        Command::Capabilities => Ok(serde_json::Value::Null),
        Command::Completions { shell } => {
            let mut command = cli_command();
            let mut output = Vec::new();
            rhizome::completions::generate_completions(&mut command, shell, &mut output);
            Ok(serde_json::json!({"__completion_script": String::from_utf8(output)?}))
        }
        Command::Init => {
            ensure_layout()?;
            let root = store_dir()?
                .parent()
                .unwrap_or(Path::new("."))
                .to_path_buf();
            let gi = root.join(".gitignore");
            let current = fs::read_to_string(&gi).unwrap_or_default();
            let mut s = current.clone();
            for entry in [
                ".scion/index.db*",
                ".scion/.index-source.jsonl",
                ".scion/.lock",
                ".scion/.stop-guard.json",
            ] {
                if !s.lines().any(|line| line.trim() == entry) {
                    if !s.is_empty() && !s.ends_with('\n') {
                        s.push('\n');
                    }
                    s.push_str(entry);
                    s.push('\n');
                }
            }
            if s != current {
                fs::write(gi, s)?;
            }

            let ga = root.join(".gitattributes");
            let current_ga = fs::read_to_string(&ga).unwrap_or_default();
            let mut lines: Vec<String> = current_ga
                .lines()
                .filter(|line| {
                    let trimmed = line.trim();
                    !trimmed.starts_with(".scion/todos.jsonl ")
                        && !trimmed.starts_with(".scion/handoffs.jsonl ")
                })
                .map(ToString::to_string)
                .collect();
            lines.push(".scion/todos.jsonl merge=scion-jsonl".to_string());
            lines.push(".scion/handoffs.jsonl merge=union".to_string());
            let new_ga = format!("{}\n", lines.join("\n"));
            if new_ga != current_ga {
                rhizome::jsonl::atomic_write(&ga, new_ga.as_bytes())?;
            }

            let in_git = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["rev-parse", "--git-dir"])
                .output()
                .is_ok_and(|out| out.status.success());
            if in_git {
                let _ = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args([
                        "config",
                        "merge.scion-jsonl.name",
                        "scion JSONL 3-way merge",
                    ])
                    .output();
                let _ = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args([
                        "config",
                        "merge.scion-jsonl.driver",
                        "scion merge-driver %O %A %B %P",
                    ])
                    .output();
            }

            Ok(serde_json::json!({"initialized":true,"path":ROOT}))
        }
        Command::New {
            task,
            goal,
            project,
            owner,
        } => {
            if task.trim().is_empty() || goal.trim().is_empty() {
                return Err(cli_error(
                    ExitCode::Usage,
                    "task and goal must be non-empty",
                ));
            }
            ensure_layout()?;
            let _guard = exclusive_lock()?;
            if latest_all_locked(true)?.iter().any(|h| h.task == task) {
                return Err(cli_error(
                    ExitCode::Conflict,
                    format!("task already exists: {task}"),
                ));
            }
            let t = now();
            let h = Handoff {
                task,
                status: Status::Active,
                phase: Phase::Working,
                owner,
                updated: stamp(t),
                lease_until: stamp(t + Duration::minutes(LEASE_MINUTES)),
                expected_until: stamp(t + Duration::hours(EXTERNAL_HOURS)),
                project,
                goal,
                now: String::new(),
                done: vec![],
                next: vec![],
                gotchas: vec![],
                resume: String::new(),
                git: git_state(),
                active_clipboard: vec![],
                intents: vec![],
            };
            append_locked(&h)?;
            Ok(serde_json::to_value(h)?)
        }
        Command::List {
            phase,
            status,
            stale,
        } => {
            if let Some(p) = phase.as_deref() {
                parse_phase(p)?;
            }
            if let Some(s) = status.as_deref() {
                parse_status(s)?;
            }
            Ok(serde_json::to_value(list(phase, status, stale).await?)?)
        }
        Command::History { task } => {
            let records: Vec<_> = records_locked(false)?
                .into_iter()
                .filter(|h| h.task == task)
                .collect();
            if records.is_empty() {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            Ok(serde_json::to_value(records)?)
        }
        Command::Show { task } => Ok(serde_json::json!({"task":task,"view":render(&find(&task)?)})),
        Command::Update {
            task,
            owner,
            force,
            phase,
            status,
            expected_until,
            clear_next,
            clear_gotchas,
            now: current,
            done,
            evidence,
            next,
            gotchas,
            resume,
        } => {
            if !store_path(LOG)?.exists() {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            let _guard = exclusive_lock()?;
            let mut h = find_locked(&task)?;
            guard_owner(&h, owner.as_deref(), force)?;
            if let Some(status) = status {
                h.status = parse_status(&status)?;
            }
            if clear_next {
                h.next.clear();
            }
            if clear_gotchas {
                h.gotchas.clear();
            }
            if let Some(p) = phase {
                h.phase = parse_phase(&p)?;
            }
            if let Some(n) = current {
                h.now = n;
            }
            if let Some(d) = done {
                let e = evidence.filter(|x| !x.trim().is_empty()).ok_or_else(|| {
                    cli_error(
                        ExitCode::Usage,
                        "--evidence with non-empty value is required when adding --done",
                    )
                })?;
                validate_evidence(&e)?;
                h.done.push(DoneItem {
                    item: d,
                    evidence: e,
                });
            } else if evidence.is_some() {
                return Err(cli_error(ExitCode::Usage, "--evidence requires --done"));
            }
            if let Some(n) = next {
                h.next.push(n);
            }
            if let Some(g) = gotchas {
                h.gotchas.push(g);
            }
            if let Some(r) = resume {
                h.resume = r;
            }
            renew(&mut h);
            if let Some(deadline) = expected_until {
                DateTime::parse_from_rfc3339(&deadline).map_err(|_| {
                    cli_error(
                        ExitCode::Usage,
                        "invalid --expected-until (expected RFC 3339)",
                    )
                })?;
                h.expected_until = deadline;
            }
            h.git = git_state();
            append_locked(&h)?;
            Ok(serde_json::to_value(h)?)
        }
        Command::Resume { task, owner, force } => {
            if !store_path(LOG)?.exists() {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            let _guard = FileLock::acquire(
                store_path(".lock")?,
                LockMode::Exclusive,
                StdDuration::from_secs(5),
            )?;
            let mut h = latest_all_locked(true)?
                .into_iter()
                .find(|h| h.task == task)
                .ok_or_else(|| cli_error(ExitCode::NotFound, format!("task not found: {task}")))?;
            if h.status != Status::Active {
                return Err(cli_error(
                    ExitCode::Conflict,
                    format!("cannot resume terminal task: {task}"),
                ));
            }
            if !force && !expired(&h.lease_until) {
                return Err(cli_error(
                    ExitCode::Conflict,
                    format!("active lease for task {task}; use --force to resume"),
                ));
            }
            let read_record = serde_json::to_value(&h)?;
            let previous_git = h.git.clone();
            let current_git = git_state();
            let git_divergence = serde_json::json!({"branch_changed": previous_git.as_ref().zip(current_git.as_ref()).map(|(a,b)| a.branch != b.branch), "head_changed": previous_git.as_ref().zip(current_git.as_ref()).map(|(a,b)| a.head != b.head), "previous": previous_git, "current": current_git});
            h.git = current_git;
            h.owner = owner;
            h.phase = Phase::Working;
            renew(&mut h);
            append_locked(&h)?;
            let evidence = h
                .done
                .last()
                .map(|d| d.evidence.clone())
                .unwrap_or_else(|| "(no Done evidence yet)".into());
            Ok(
                serde_json::json!({"handoff":h,"last_done_evidence":evidence,"resume":h.resume,"takeover_steps":["read whole record","acquired exclusive flock","updated owner and renewed updated/lease_until","re-verify last Done evidence before Next"],"record_before_takeover":read_record,"git_divergence":git_divergence,"pending_intents":h.intents.iter().filter(|i| i.outcome.is_none()).collect::<Vec<_>>()}),
            )
        }
        Command::Pin {
            task,
            invariant,
            owner,
            force,
        } => {
            if invariant.trim().is_empty() {
                return Err(cli_error(ExitCode::Usage, "invariant must be non-empty"));
            }
            if !store_path(LOG)?.exists() {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            let _guard = exclusive_lock()?;
            let mut h = find_locked(&task)?;
            guard_owner(&h, owner.as_deref(), force)?;
            h.active_clipboard.push(invariant);
            renew(&mut h);
            append_locked(&h)?;
            Ok(serde_json::to_value(h)?)
        }
        Command::Unpin {
            task,
            index,
            owner,
            force,
        } => {
            if !store_path(LOG)?.exists() {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            let _guard = exclusive_lock()?;
            let mut h = find_locked(&task)?;
            guard_owner(&h, owner.as_deref(), force)?;
            if index == 0 || index > h.active_clipboard.len() {
                return Err(cli_error(
                    ExitCode::Usage,
                    "pin index out of range (indices start at 1)",
                ));
            }
            h.active_clipboard.remove(index - 1);
            renew(&mut h);
            append_locked(&h)?;
            Ok(serde_json::to_value(h)?)
        }
        Command::Intent {
            task,
            cmd,
            owner,
            force,
        } => {
            if cmd.trim().is_empty() {
                return Err(cli_error(ExitCode::Usage, "command must be non-empty"));
            }
            if !store_path(LOG)?.exists() {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            let _guard = exclusive_lock()?;
            let mut h = find_locked(&task)?;
            guard_owner(&h, owner.as_deref(), force)?;
            let id = h.intents.last().map_or(1, |i| i.id + 1);
            h.intents.push(IntentRecord {
                id,
                cmd,
                outcome: None,
            });
            renew(&mut h);
            append_locked(&h)?;
            Ok(serde_json::json!({"intent_id": id, "handoff": h}))
        }
        Command::Outcome {
            task,
            intent_id,
            exit,
            evidence,
            owner,
            force,
        } => {
            if let Some(ref e) = evidence {
                validate_evidence(e)?;
            }
            if !store_path(LOG)?.exists() {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            let _guard = exclusive_lock()?;
            let mut h = find_locked(&task)?;
            guard_owner(&h, owner.as_deref(), force)?;
            let intent = h
                .intents
                .iter_mut()
                .find(|i| i.id == intent_id)
                .ok_or_else(|| cli_error(ExitCode::NotFound, "intent not found"))?;
            if intent.outcome.is_some() {
                return Err(cli_error(
                    ExitCode::Conflict,
                    "intent already has an outcome",
                ));
            }
            intent.outcome = Some(IntentOutcome { exit, evidence });
            renew(&mut h);
            append_locked(&h)?;
            Ok(serde_json::to_value(h)?)
        }
        Command::VerifyEvidence { task } => {
            let h = find(&task)?;
            let refs = h.done.iter().map(|d| &d.evidence).chain(
                h.intents
                    .iter()
                    .filter_map(|i| i.outcome.as_ref()?.evidence.as_ref()),
            );
            let results: Vec<_> = refs
                .map(|r| {
                    let (status, detail) = verify_ref(r);
                    serde_json::json!({"reference":r,"status":status,"detail":detail})
                })
                .collect();
            Ok(
                serde_json::json!({"task": task, "verified": results.iter().all(|r| r["status"] == "verified"), "results": results}),
            )
        }
        Command::Check {
            stale_check,
            stop_guard,
            open_nudge,
            task,
        } => {
            if !stale_check && !stop_guard && !open_nudge {
                return Err(cli_error(
                    ExitCode::Usage,
                    "choose --stale-check, --stop-guard or --open-nudge",
                ));
            }
            let log_exists = store_path(LOG)?.exists();
            let _guard = if stop_guard && log_exists {
                Some(exclusive_lock()?)
            } else {
                None
            };
            let handoffs = if !log_exists {
                Vec::new()
            } else if stop_guard {
                latest_all_locked(true)?
            } else {
                latest_all()?
            };
            let selected: Vec<_> = handoffs
                .into_iter()
                .filter(|h| task.as_deref().is_none_or(|t| t == h.task))
                .collect();
            if let Some(task) = task.as_deref()
                && !selected.iter().any(|h| h.task == task)
            {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            if open_nudge {
                let open: Vec<_> = selected
                    .into_iter()
                    .filter(|h| h.status == Status::Active)
                    .collect();
                Ok(serde_json::json!({"check":"open-nudge", "items":open}))
            } else if stale_check {
                let results: Vec<_> = selected.iter().map(|h| serde_json::json!({
                    "task": h.task,
                    "stale_suspected": stale(h),
                    "phase": phase_name(&h.phase),
                    "deadline": if h.phase == Phase::RunningExternal { &h.expected_until } else { &h.lease_until }
                })).collect();
                Ok(
                    serde_json::json!({"check":"stale-check","items":results,"takeover":"never automatic"}),
                )
            } else {
                let results: Vec<_> = selected.iter().map(|h| {
                    let mut reasons = Vec::new();
                    if h.status == Status::Active && h.now.trim().is_empty() { reasons.push("Now is empty"); }
                    if h.status == Status::Active && h.next.is_empty() { reasons.push("Next has no runnable item"); }
                    if h.status == Status::Active && h.resume.trim().is_empty() { reasons.push("Resume has no literal first command"); }
                    if h.done.iter().any(|d| d.evidence.trim().is_empty()) { reasons.push("Done item lacks evidence"); }
                    serde_json::json!({"task":h.task,"allowed":reasons.is_empty(),"reasons":reasons})
                }).collect();
                let allowed = results.iter().all(|r| r["allowed"] == true);
                if !allowed {
                    let details = serde_json::to_string(&results)?;
                    let throttled = throttle_stop_guard(task.as_deref(), &details).unwrap_or(false);
                    let message = if throttled {
                        "stop-guard blocked (repeated details suppressed)".to_owned()
                    } else {
                        format!("stop-guard blocked: {details}")
                    };
                    let human_message = if throttled {
                        message.clone()
                    } else {
                        let rows = results
                            .iter()
                            .filter(|v| v["allowed"] == false)
                            .map(|v| {
                                let task = v["task"].as_str().unwrap_or("");
                                let reasons = v["reasons"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|v| v.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                format!("{task}: {reasons}")
                            })
                            .collect::<Vec<_>>();
                        format!("stop-guard blocked\n{}", ui::list(&rows))
                    };
                    return Err(CliError {
                        code: ExitCode::Conflict,
                        message,
                        human_message: Some(human_message),
                    }
                    .into());
                }
                clear_stop_guard_notice(task.as_deref())?;
                Ok(serde_json::json!({"check":"stop-guard","allowed":true,"items":results}))
            }
        }
        Command::Done {
            task,
            evidence,
            owner,
            force,
        } => {
            if evidence.trim().is_empty() {
                return Err(cli_error(ExitCode::Usage, "--evidence must be non-empty"));
            }
            validate_evidence(&evidence)?;
            if !store_path(LOG)?.exists() {
                return Err(cli_error(
                    ExitCode::NotFound,
                    format!("task not found: {task}"),
                ));
            }
            let _guard = exclusive_lock()?;
            let mut h = find_locked(&task)?;
            guard_owner(&h, owner.as_deref(), force)?;
            h.status = Status::Done;
            h.done.push(DoneItem {
                item: "Task completed".into(),
                evidence,
            });
            renew(&mut h);
            append_locked(&h)?;
            Ok(serde_json::to_value(h)?)
        }
        Command::Todo { action } => match action {
            TodoAction::Add { text, task } => {
                let text = text.trim().to_owned();
                if text.is_empty() {
                    return Err(cli_error(ExitCode::Usage, "todo text cannot be empty"));
                }
                let _lock = exclusive_lock()?;
                let mut items = read_todos_locked(true)?;
                let ts = stamp(now());
                let item = TodoItem {
                    id: next_todo_id(&items),
                    text,
                    status: TodoStatus::Open,
                    task_id: task,
                    created_at: ts.clone(),
                    updated_at: ts,
                };
                items.push(item.clone());
                write_todos_locked(&items)?;
                Ok(serde_json::to_value(item)?)
            }
            TodoAction::List { task, all } => {
                let items = read_todos_locked(false)?;
                let filtered: Vec<TodoItem> = items
                    .into_iter()
                    .filter(|item| {
                        let task_ok = task
                            .as_deref()
                            .is_none_or(|t| item.task_id.as_deref() == Some(t));
                        let status_ok = all || item.status == TodoStatus::Open;
                        task_ok && status_ok
                    })
                    .collect();
                Ok(serde_json::to_value(filtered)?)
            }
            TodoAction::Done { id } => Ok(serde_json::to_value(transition_todo(&id, TodoStatus::Done)?)?),
            TodoAction::Reopen { id } => Ok(serde_json::to_value(transition_todo(&id, TodoStatus::Open)?)?),
            TodoAction::Drop { id } => Ok(serde_json::to_value(transition_todo(&id, TodoStatus::Dropped)?)?),
        },
    }
}
fn human_output(command: &str, value: &serde_json::Value) -> String {
    let style = Style::for_stdout();
    let string = |v: &serde_json::Value, key: &str| {
        v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_owned()
    };
    match command {
        "init" => format!("{} {}", style.ok("Initialized"), string(value, "path")),
        "status" => format!(
            "initialized: {}\nhandoffs: {}\ntodos: {}",
            value["initialized"].as_bool().unwrap_or(false),
            value["handoffs"].as_u64().unwrap_or(0),
            value["todos"].as_u64().unwrap_or(0),
        ),
        "new" | "update" | "done" => {
            let heading = match command {
                "new" => "Created handoff",
                "update" => "Updated handoff",
                _ => "Completed handoff",
            };
            let h: Handoff = serde_json::from_value(value.clone()).expect("handoff result");
            format!(
                "{}\n{}",
                style.heading(&format!(
                    "{} {heading}",
                    style.icon(if command == "done" {
                        Icon::Done
                    } else {
                        Icon::Active
                    })
                )),
                render(&h)
            )
        }
        "show" => string(value, "view"),
        "resume" => {
            let h: Handoff =
                serde_json::from_value(value["handoff"].clone()).expect("resume handoff");
            let steps = value["takeover_steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            format!(
                "{}\n{}\n{}\n{}\n{}\nGit divergence: {}\nPending intents: {}",
                style.heading("Resumed handoff"),
                render(&h),
                style.heading("Last evidence"),
                string(value, "last_done_evidence"),
                ui::list(&steps),
                value["git_divergence"],
                value["pending_intents"]
            )
        }
        "list" | "history" => {
            let rows = value
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    let mut row = ["task", "status", "phase", "owner"]
                        .iter()
                        .map(|key| string(item, key))
                        .collect::<Vec<_>>();
                    row.push(if command == "history" {
                        string(item, "updated")
                    } else if item["stale_suspected"] == true {
                        "yes".to_owned()
                    } else {
                        "no".to_owned()
                    });
                    row
                })
                .collect::<Vec<_>>();
            let last = if command == "history" {
                "Updated"
            } else {
                "Stale"
            };
            format!(
                "{}\n{}",
                style.heading(if command == "history" {
                    "History"
                } else {
                    "Handoffs"
                }),
                ui::table(&["Task", "Status", "Phase", "Owner", last], &rows)
            )
        }
        "doctor" => {
            let fields: Vec<(String, String)> = [
                "store_root_exists",
                "lock_writable",
                "index_fresh",
                "schema_version",
                "todos_merge_attr",
                "merge_driver",
            ]
            .iter()
            .map(|key| {
                (
                    key.replace('_', " "),
                    value
                        .get(key)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "unknown".into()),
                )
            })
            .collect();
            let refs = fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect::<Vec<_>>();
            ui::sections(&[(&style.heading("Doctor"), &refs)])
        }
        "check" => {
            let kind = string(value, "check");
            let items = value["items"].as_array().into_iter().flatten();
            let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match kind.as_str() {
                "open-nudge" => (
                    vec!["Task", "Status", "Phase", "Owner", "[ACTIVE_CLIPBOARD]"],
                    items
                        .map(|v| {
                            let mut row: Vec<String> = ["task", "status", "phase", "owner"]
                                .iter()
                                .map(|key| string(v, key))
                                .collect();
                            row.push(
                                v["active_clipboard"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .enumerate()
                                    .filter_map(|(i, x)| {
                                        x.as_str().map(|s| format!("{}. {}", i + 1, s))
                                    })
                                    .collect::<Vec<_>>()
                                    .join("; "),
                            );
                            row
                        })
                        .collect(),
                ),
                "stale-check" => (
                    vec!["Task", "Phase", "Stale", "Deadline"],
                    items
                        .map(|v| {
                            vec![
                                string(v, "task"),
                                string(v, "phase"),
                                if v["stale_suspected"] == true {
                                    "yes".into()
                                } else {
                                    "no".into()
                                },
                                string(v, "deadline"),
                            ]
                        })
                        .collect(),
                ),
                _ => (
                    vec!["Task", "Allowed", "Reasons"],
                    items
                        .map(|v| {
                            vec![
                                string(v, "task"),
                                if v["allowed"] == true {
                                    "yes".into()
                                } else {
                                    "no".into()
                                },
                                v["reasons"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|x| x.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", "),
                            ]
                        })
                        .collect(),
                ),
            };
            format!(
                "{}\n{}",
                style.heading(&format!("Check: {kind}")),
                ui::table(&headers, &rows)
            )
        }
        "pin" | "unpin" | "outcome" => {
            let h: Handoff = serde_json::from_value(value.clone()).expect("handoff result");
            render(&h)
        }
        "intent" => {
            let id = value["intent_id"].as_u64().unwrap_or_default();
            let h: Handoff =
                serde_json::from_value(value["handoff"].clone()).expect("handoff result");
            format!("{}\n{}", style.ok(&format!("Intent #{id}")), render(&h))
        }
        "verify-evidence" => {
            let task = string(value, "task");
            let verified = value["verified"].as_bool().unwrap_or(false);
            let rows = value["results"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    vec![
                        string(r, "reference"),
                        string(r, "status"),
                        string(r, "detail"),
                    ]
                })
                .collect::<Vec<_>>();
            let header = if verified {
                style.ok(&format!("Evidence verified: {task}"))
            } else {
                style.err(&format!("Evidence failed: {task}"))
            };
            format!(
                "{}\n{}",
                header,
                ui::table(&["Reference", "Status", "Detail"], &rows)
            )
        }
        "todo-list" => {
            let rows = value
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    vec![
                        string(item, "id"),
                        string(item, "status"),
                        string(item, "task_id"),
                        string(item, "text"),
                        string(item, "updated_at"),
                    ]
                })
                .collect::<Vec<_>>();
            format!(
                "{}\n{}",
                style.heading("Todos"),
                ui::table(&["ID", "Status", "Task", "Text", "Updated"], &rows)
            )
        }
        "todo-add" | "todo-done" | "todo-reopen" | "todo-drop" => {
            let id = string(value, "id");
            let status = string(value, "status");
            let text = string(value, "text");
            format!("{} {} [{}] {}", style.ok("Todo"), id, status, text)
        }
        _ => String::new(),
    }
}
fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Init => "init",
        Command::Status => "status",
        Command::Doctor => "doctor",
        Command::MergeDriver { .. } => "merge-driver",
        Command::Capabilities => "capabilities",
        Command::Completions { .. } => "completions",
        Command::New { .. } => "new",
        Command::List { .. } => "list",
        Command::History { .. } => "history",
        Command::Show { .. } => "show",
        Command::Update { .. } => "update",
        Command::Resume { .. } => "resume",
        Command::Check { .. } => "check",
        Command::Done { .. } => "done",
        Command::Pin { .. } => "pin",
        Command::Unpin { .. } => "unpin",
        Command::Intent { .. } => "intent",
        Command::Outcome { .. } => "outcome",
        Command::VerifyEvidence { .. } => "verify-evidence",
        Command::Todo { action } => match action {
            TodoAction::Add { .. } => "todo-add",
            TodoAction::List { .. } => "todo-list",
            TodoAction::Done { .. } => "todo-done",
            TodoAction::Reopen { .. } => "todo-reopen",
            TodoAction::Drop { .. } => "todo-drop",
        },
    }
}
fn cli_command() -> clap::Command {
    ["robot", "format", "quiet"]
        .into_iter()
        .fold(Cli::command(), |cmd, name| {
            cmd.mut_arg(name, |arg| arg.global(true))
        })
}
async fn run() -> Result<ExitCode> {
    let cli = match cli_command().try_get_matches() {
        Ok(matches) => Cli::from_arg_matches(&matches)?,
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            error.exit()
        }
        Err(error) => {
            let args: Vec<String> = std::env::args().skip(1).collect();
            let mode = OutputMode::for_stdout(&args).unwrap_or(OutputMode::Json);
            if mode == OutputMode::Table {
                error.print()?;
            } else {
                emit_failure(mode, ErrorCode::Usage, error.to_string(), false)?;
            }
            return Ok(ExitCode::Usage);
        }
    };
    let mode = cli.output.resolve();
    let quiet = cli.output.quiet;
    let command = command_name(&cli.command);
    let result = execute(cli.command).await;
    match result {
        Ok(value) => {
            let missing_evidence = command == "verify-evidence"
                && value["results"].as_array().is_some_and(|results| {
                    results
                        .iter()
                        .any(|r| r["status"] == "missing" || r["status"] == "invalid")
                });
            if quiet {
                if missing_evidence {
                    return Ok(ExitCode::General);
                }
                return Ok(ExitCode::Success);
            }
            if command == "capabilities" {
                let schema = rhizome::capabilities::from_clap("scion", &cli_command());
                println!(
                    "{}",
                    rhizome::capabilities::format_capabilities(&schema, mode)?
                );
                return Ok(ExitCode::Success);
            }
            if let Some(script) = value
                .get("__completion_script")
                .and_then(serde_json::Value::as_str)
            {
                print!("{script}");
                return Ok(ExitCode::Success);
            }
            match mode {
                OutputMode::Json | OutputMode::Robot | OutputMode::Toon => {
                    if missing_evidence {
                        println!(
                            "{}",
                            Envelope::<serde_json::Value>::failure(
                                "general",
                                format!("evidence verification failed: {}", value),
                            )
                            .serialize(mode)?
                        );
                    } else {
                        println!("{}", Envelope::success(value).serialize(mode)?);
                    }
                }
                OutputMode::Table => {
                    println!("{}", human_output(command, &value));
                }
            }
            if missing_evidence {
                return Ok(ExitCode::General);
            }
            Ok(ExitCode::Success)
        }
        Err(e) => {
            let message = format!("{e:#}");
            let code = e
                .downcast_ref::<CliError>()
                .map_or(ExitCode::General, |error| error.code);
            if mode != OutputMode::Table {
                let error_code = match code {
                    ExitCode::Usage => ErrorCode::Usage,
                    ExitCode::NotFound => ErrorCode::NotFound,
                    ExitCode::Conflict => ErrorCode::Conflict,
                    _ => ErrorCode::General,
                };
                emit_failure(mode, error_code, &message, quiet)?;
            } else if !quiet {
                eprintln!(
                    "{}",
                    ui::diagnostic(
                        ui::DiagnosticLevel::Error,
                        e.downcast_ref::<CliError>()
                            .and_then(|error| error.human_message.as_deref())
                            .unwrap_or(&message),
                        Style::for_stderr()
                    )
                );
            }
            Ok(code)
        }
    }
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(code) => std::process::ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("{err:#}");
            std::process::ExitCode::from(ExitCode::General as u8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Handoff {
        Handoff {
            task: "t1".into(),
            status: Status::Active,
            phase: Phase::Working,
            owner: "agent".into(),
            updated: "2026-01-01T00:00:00+00:00".into(),
            lease_until: "2026-01-01T00:00:00+00:00".into(),
            expected_until: "2026-01-01T00:00:00+00:00".into(),
            project: "p".into(),
            goal: "goal".into(),
            now: "work".into(),
            done: vec![],
            next: vec!["run tests".into()],
            gotchas: vec![],
            resume: "cargo test".into(),
            git: None,
            active_clipboard: vec![],
            intents: vec![],
        }
    }

    #[test]
    fn phase_and_status_names_match_cli_values() {
        assert_eq!(phase_name(&Phase::RunningExternal), "running_external");
        assert_eq!(parse_phase("waiting_user").unwrap(), Phase::WaitingUser);
        assert_eq!(status_name(&Status::Superseded), "superseded");
    }

    #[test]
    fn done_items_require_evidence_and_show_in_handoff() {
        let mut h = sample();
        h.done.push(DoneItem {
            item: "checked".into(),
            evidence: "   ".into(),
        });
        assert!(append(&h).is_err());
        h.done[0].evidence = "cmd:cargo test".into();
        let view = render(&h);
        assert!(view.contains("# Goal\ngoal"));
        assert!(view.contains("# Done\n- checked — evidence: cmd:cargo test"));
        assert!(view.contains("# Resume\ncargo test"));
    }

    #[test]
    fn stale_uses_phase_specific_deadline() {
        let mut h = sample();
        assert!(stale(&h));
        h.phase = Phase::WaitingUser;
        assert!(!stale(&h));
        h.phase = Phase::RunningExternal;
        assert!(stale(&h));
        for status in [
            Status::Done,
            Status::Failed,
            Status::Cancelled,
            Status::Superseded,
        ] {
            h.status = status;
            assert!(!stale(&h));
        }
    }

    #[test]
    fn toon_format_serializes_cli_envelope_as_toon() {
        let mode = OutputMode::for_stdout(["--format", "toon"]).unwrap();
        let output = Envelope::success(serde_json::json!({"status": "ok"}))
            .serialize(mode)
            .unwrap();
        assert!(output.contains("ok: true"));
        assert!(output.contains("data:"));
        assert!(output.contains("status: \"ok\""));
        assert!(!output.starts_with('{'));
    }

    #[test]
    fn todo_id_generation_and_serde_defaults() {
        assert_eq!(next_todo_id(&[]), "t-1");
        let items = vec![
            TodoItem {
                id: "t-1".into(),
                text: "first".into(),
                ..Default::default()
            },
            TodoItem {
                id: "t-3".into(),
                text: "third".into(),
                ..Default::default()
            },
        ];
        assert_eq!(next_todo_id(&items), "t-4");

        let parsed: TodoItem = serde_json::from_str(r#"{"id":"t-2","text":"minimal"}"#).unwrap();
        assert_eq!(parsed.status, TodoStatus::Open);
        assert_eq!(parsed.task_id, None);
    }
}
