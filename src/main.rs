use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use clap::{CommandFactory, Parser, Subcommand};
use rhizome::{completions::CompletionShell, doctor};
use rhizome::{
    index, jsonl,
    lock::{FileLock, LockMode},
    output::{Envelope, ExitCode, OutputMode},
    ui::{self, Style},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::Duration as StdDuration,
};
use turso::Database;

const ROOT: &str = ".scion";
const LOG: &str = "handoffs.jsonl";
const DB: &str = "index.db";
const INDEX_SCHEMA_VERSION: u32 = 1;
const LEASE_MINUTES: i64 = 30;
const EXTERNAL_HOURS: i64 = 24;

#[derive(Parser)]
#[command(
    name = "scion",
    about = "Git-native live-state handoff and session continuation CLI"
)]
struct Cli {
    #[arg(long, global = true, conflicts_with = "robot")]
    json: bool,
    #[arg(long, global = true)]
    robot: bool,
    #[arg(long, global = true, value_name = "FORMAT")]
    format: Option<String>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Init,
    Doctor,
    Completions {
        shell: String,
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
    Show {
        task: String,
    },
    Update {
        task: String,
        #[arg(long)]
        phase: Option<String>,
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
    },
    Check {
        #[arg(long, conflicts_with = "stop_guard")]
        stale_check: bool,
        #[arg(long, conflicts_with = "stale_check")]
        stop_guard: bool,
        task: Option<String>,
    },
    Done {
        task: String,
        #[arg(long)]
        evidence: String,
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
        _ => bail!("invalid phase: {s}"),
    }
}
fn parse_status(s: &str) -> Result<Status> {
    match s {
        "active" => Ok(Status::Active),
        "done" => Ok(Status::Done),
        "failed" => Ok(Status::Failed),
        "cancelled" => Ok(Status::Cancelled),
        "superseded" => Ok(Status::Superseded),
        _ => bail!("invalid status: {s}"),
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
    if !log.exists() {
        OpenOptions::new().create_new(true).write(true).open(log)?;
    }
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
        .ok_or_else(|| anyhow!("task not found: {task}"))
}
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
fn append_locked(h: &Handoff) -> Result<()> {
    if h.done.iter().any(|d| d.evidence.trim().is_empty()) {
        bail!("every Done item requires non-empty evidence");
    }
    ensure_layout()?;
    let mut f = OpenOptions::new().append(true).open(store_path(LOG)?)?;
    serde_json::to_writer(&mut f, h)?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    Ok(())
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
fn render(h: &Handoff) -> String {
    format!(
        "---\ntask: {}\nstatus: {}\nphase: {}\nowner: {}\nupdated: {}\nlease_until: {}\nexpected_until: {}\nproject: {}\n---\n\n# Goal\n{}\n\n# Now\n{}\n\n# Done\n{}\n\n# Next\n{}\n\n# Gotchas\n{}\n\n# Resume\n{}\n",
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
        h.resume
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
fn renew(h: &mut Handoff) {
    let t = now();
    h.updated = stamp(t);
    h.lease_until = stamp(t + Duration::minutes(LEASE_MINUTES));
    h.expected_until = stamp(t + Duration::hours(EXTERNAL_HOURS));
}
async fn execute(command: Command) -> Result<serde_json::Value> {
    match command {
        Command::Doctor => {
            let root = store_dir()?;
            let source = root.join(".index-source.jsonl");
            let report = doctor::doctor(
                &root,
                doctor::default_lock_path(&root),
                root.join(DB),
                &[index::Source { path: source }],
                INDEX_SCHEMA_VERSION,
            )
            .await?;
            Ok(serde_json::json!({
                "store_root_exists": report.store_root_exists,
                "lock_writable": report.lock_writable,
                "index_fresh": report.index_fresh,
                "schema_version": report.schema_version,
            }))
        }
        Command::Completions { shell } => {
            let shell = match shell.as_str() {
                "bash" => CompletionShell::Bash,
                "zsh" => CompletionShell::Zsh,
                "fish" => CompletionShell::Fish,
                "nushell" => CompletionShell::Nushell,
                "powershell" => CompletionShell::PowerShell,
                _ => bail!("unsupported shell: {shell}"),
            };
            let mut command = Cli::command();
            let mut output = Vec::new();
            rhizome::completions::generate_completions(&mut command, shell, &mut output);
            Ok(serde_json::json!({"__completion_script": String::from_utf8(output)?}))
        }
        Command::Init => {
            ensure_layout()?;
            let gi = store_dir()?
                .parent()
                .unwrap_or(Path::new("."))
                .join(".gitignore");
            let current = fs::read_to_string(&gi).unwrap_or_default();
            let mut s = current.clone();
            for entry in [
                ".scion/index.db*",
                ".scion/.index-source.jsonl",
                ".scion/.lock",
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
            Ok(serde_json::json!({"initialized":true,"path":ROOT}))
        }
        Command::New {
            task,
            goal,
            project,
            owner,
        } => {
            if task.trim().is_empty() || goal.trim().is_empty() {
                bail!("task and goal must be non-empty")
            }
            ensure_layout()?;
            if latest_all()?.iter().any(|h| h.task == task) {
                bail!("task already exists: {task}")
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
            };
            append(&h)?;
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
        Command::Show { task } => Ok(serde_json::json!({"task":task,"view":render(&find(&task)?)})),
        Command::Update {
            task,
            phase,
            now: current,
            done,
            evidence,
            next,
            gotchas,
            resume,
        } => {
            let mut h = find(&task)?;
            if let Some(p) = phase {
                h.phase = parse_phase(&p)?;
            }
            if let Some(n) = current {
                h.now = n;
            }
            if let Some(d) = done {
                let e = evidence.filter(|x| !x.trim().is_empty()).ok_or_else(|| {
                    anyhow!("--evidence with non-empty value is required when adding --done")
                })?;
                h.done.push(DoneItem {
                    item: d,
                    evidence: e,
                });
            } else if evidence.is_some() {
                bail!("--evidence requires --done")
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
            append(&h)?;
            Ok(serde_json::to_value(h)?)
        }
        Command::Resume { task, owner } => {
            let _guard = FileLock::acquire(
                store_path(".lock")?,
                LockMode::Exclusive,
                StdDuration::from_secs(5),
            )?;
            let mut h = latest_all_locked(true)?
                .into_iter()
                .find(|h| h.task == task)
                .ok_or_else(|| anyhow!("task not found: {task}"))?;
            let read_record = serde_json::to_value(&h)?;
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
                serde_json::json!({"handoff":h,"last_done_evidence":evidence,"resume":h.resume,"takeover_steps":["read whole record","acquired exclusive flock","updated owner and renewed updated/lease_until","re-verify last Done evidence before Next"],"record_before_takeover":read_record}),
            )
        }
        Command::Check {
            stale_check,
            stop_guard,
            task,
        } => {
            if !stale_check && !stop_guard {
                bail!("choose --stale-check or --stop-guard");
            }
            let handoffs = latest_all()?;
            let selected: Vec<_> = handoffs
                .into_iter()
                .filter(|h| task.as_deref().is_none_or(|t| t == h.task))
                .collect();
            if let Some(task) = task.as_deref()
                && !selected.iter().any(|h| h.task == task)
            {
                bail!("task not found: {task}");
            }
            if stale_check {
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
                    bail!("stop-guard blocked: {}", serde_json::to_string(&results)?);
                }
                Ok(serde_json::json!({"check":"stop-guard","allowed":true,"items":results}))
            }
        }
        Command::Done { task, evidence } => {
            if evidence.trim().is_empty() {
                bail!("--evidence must be non-empty")
            }
            let mut h = find(&task)?;
            h.status = Status::Done;
            h.done.push(DoneItem {
                item: "Task completed".into(),
                evidence,
            });
            renew(&mut h);
            append(&h)?;
            Ok(serde_json::to_value(h)?)
        }
    }
}
async fn run() -> Result<()> {
    let cli = Cli::parse();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = OutputMode::for_stdout(&args).map_err(|e| anyhow!(e))?;
    let _selected_by_clap = (cli.json, cli.robot, cli.format.as_deref());
    let result = execute(cli.command).await;
    match result {
        Ok(value) => {
            if let Some(script) = value
                .get("__completion_script")
                .and_then(serde_json::Value::as_str)
            {
                print!("{script}");
                return Ok(());
            }
            match mode {
                OutputMode::Json => println!("{}", Envelope::success(value).to_json()?),
                OutputMode::Robot => println!("{}", serde_json::to_string(&value)?),
                OutputMode::Toon => println!("{}", Envelope::success(value).serialize(mode)?),
                OutputMode::Human => {
                    if let Some(view) = value.get("view") {
                        println!("{}", view.as_str().unwrap_or_default());
                    } else {
                        println!("{}", serde_json::to_string_pretty(&value)?);
                    }
                }
            }
            Ok(())
        }
        Err(e) => {
            if mode == OutputMode::Json {
                println!(
                    "{}",
                    Envelope::<serde_json::Value>::failure("error", format!("{e:#}")).to_json()?
                );
            } else {
                eprintln!(
                    "{}",
                    ui::diagnostic(
                        ui::DiagnosticLevel::Error,
                        &format!("{e:#}"),
                        Style::for_stdout()
                    )
                );
            }
            std::process::exit(ExitCode::General as i32)
        }
    }
}
#[tokio::main]
async fn main() -> Result<()> {
    run().await.context("scion command failed")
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
}
