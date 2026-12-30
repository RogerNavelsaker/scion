use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

fn project(name: &str) -> PathBuf {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("scion-cli-{name}-{}-{n}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    path
}
fn run(dir: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scion"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}
fn data(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn lifecycle_init_new_list_show_update_resume_done() {
    let dir = project("lifecycle");
    let initialized = data(run(&dir, &["--format", "json", "init"]));
    assert_eq!(initialized["ok"], true);
    assert!(dir.join(".scion/handoffs.jsonl").exists());
    assert!(
        fs::read_to_string(dir.join(".gitignore"))
            .unwrap()
            .contains(".scion/index.db*")
    );

    let created = data(run(
        &dir,
        &[
            "--format", "json", "new", "task-a", "--goal", "ship it", "--owner", "agent-a",
        ],
    ));
    assert_eq!(created["data"]["phase"], "working");
    let listed = data(run(
        &dir,
        &["--format", "json", "list", "--phase", "working", "--status", "active"],
    ));
    assert_eq!(listed["data"].as_array().unwrap().len(), 1);
    let shown = data(run(&dir, &["--format", "json", "show", "task-a"]));
    assert!(
        shown["data"]["view"]
            .as_str()
            .unwrap()
            .contains("# Goal\nship it")
    );
    let view = shown["data"]["view"].as_str().unwrap();
    for section in [
        "# Goal",
        "# Now",
        "# Done",
        "# Next",
        "# Gotchas",
        "# Resume",
    ] {
        assert!(view.contains(section), "missing section {section}");
    }
    for field in [
        "task:",
        "status:",
        "phase:",
        "owner:",
        "updated:",
        "lease_until:",
        "expected_until:",
        "project:",
    ] {
        assert!(
            view.starts_with("---\n") && view.contains(field),
            "missing frontmatter {field}"
        );
    }

    let reject = run(&dir, &["--format", "json", "update", "task-a", "--done", "checked"]);
    assert!(!reject.status.success());
    let error: Value = serde_json::from_slice(&reject.stdout).unwrap();
    assert_eq!(error["ok"], false);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--evidence")
    );
    let updated = data(run(
        &dir,
        &[
            "--format", "json",
            "update",
            "task-a",
            "--now",
            "running",
            "--done",
            "checked",
            "--evidence",
            "cmd:cargo test",
            "--next",
            "review PR",
            "--resume",
            "cargo test",
        ],
    ));
    assert_eq!(updated["data"]["done"][0]["evidence"], "cmd:cargo test");
    let resumed = data(run(
        &dir,
        &[
            "--format", "json", "resume", "task-a", "--owner", "agent-b", "--force",
        ],
    ));
    assert_eq!(resumed["data"]["last_done_evidence"], "cmd:cargo test");
    assert_eq!(resumed["data"]["resume"], "cargo test");
    assert_eq!(
        resumed["data"]["takeover_steps"].as_array().unwrap().len(),
        4
    );
    assert_eq!(
        resumed["data"]["record_before_takeover"]["owner"],
        "agent-a"
    );
    assert_eq!(resumed["data"]["handoff"]["owner"], "agent-b");
    assert_eq!(
        data(run(&dir, &["--format", "json", "check", "--stop-guard", "task-a"]))["data"]["allowed"],
        true
    );
    let finished = data(run(
        &dir,
        &["--format", "json", "done", "task-a", "--evidence", "commit:abc"],
    ));
    assert_eq!(finished["data"]["status"], "done");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn list_reports_stale_suspected_from_expired_external_deadline() {
    let dir = project("stale");
    fs::create_dir_all(dir.join(".scion")).unwrap();
    let record = r#"{"task":"old","status":"active","phase":"running_external","owner":"agent","updated":"2020-01-01T00:00:00+00:00","lease_until":"2020-01-01T00:00:00+00:00","expected_until":"2020-01-01T00:00:00+00:00","project":"p","goal":"g","now":"","done":[],"next":[],"gotchas":[],"resume":"continue"}"#;
    fs::write(dir.join(".scion/handoffs.jsonl"), format!("{record}\n")).unwrap();
    let listed = data(run(
        &dir,
        &["--format", "json", "list", "--stale", "--phase", "running_external"],
    ));
    assert_eq!(listed["data"][0]["stale_suspected"], true);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stale_check_uses_phase_deadline_and_does_not_expire_waiting_or_blocked() {
    let dir = project("phase-stale");
    fs::create_dir_all(dir.join(".scion")).unwrap();
    let records = [
        ("working-old", "working", "2020-01-01T00:00:00+00:00", "2020-01-01T00:00:00+00:00"),
        ("external-future", "running_external", "2020-01-01T00:00:00+00:00", "2099-01-01T00:00:00+00:00"),
        ("waiting-old", "waiting_user", "2020-01-01T00:00:00+00:00", "2020-01-01T00:00:00+00:00"),
        ("blocked-old", "blocked", "2020-01-01T00:00:00+00:00", "2020-01-01T00:00:00+00:00"),
    ].into_iter().map(|(task, phase, lease, expected)| format!(
        r#"{{"task":"{task}","status":"active","phase":"{phase}","owner":"a","updated":"2020-01-01T00:00:00+00:00","lease_until":"{lease}","expected_until":"{expected}","project":"p","goal":"g","now":"n","done":[],"next":["cmd"],"gotchas":[],"resume":"cmd"}}"#
    )).collect::<Vec<_>>().join("\n");
    fs::write(dir.join(".scion/handoffs.jsonl"), records).unwrap();
    let checked = data(run(&dir, &["--format", "json", "check", "--stale-check"]));
    let items = checked["data"]["items"].as_array().unwrap();
    let stale = |task: &str| {
        items.iter().find(|x| x["task"] == task).unwrap()["stale_suspected"]
            .as_bool()
            .unwrap()
    };
    assert!(stale("working-old"));
    assert!(!stale("external-future"));
    assert!(!stale("waiting-old"));
    assert!(!stale("blocked-old"));
    assert_eq!(checked["data"]["takeover"], "never automatic");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stop_guard_blocks_incomplete_handoff_and_done_requires_evidence() {
    let dir = project("guard");
    data(run(&dir, &["--format", "json", "new", "guarded", "--goal", "finish"]));
    let guard = run(&dir, &["--format", "json", "check", "--stop-guard", "guarded"]);
    assert!(!guard.status.success());
    let result: Value = serde_json::from_slice(&guard.stdout).unwrap();
    assert_eq!(result["ok"], false);

    let missing_evidence = run(&dir, &["--format", "json", "update", "guarded", "--done", "verified"]);
    assert!(!missing_evidence.status.success());
    let error: Value = serde_json::from_slice(&missing_evidence.stdout).unwrap();
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--evidence")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn doctor_reports_missing_store_and_completions_generate_shell_script() {
    let dir = project("doctor-completions");
    let report = data(run(&dir, &["--format", "json", "doctor"]));
    assert_eq!(report["data"]["store_root_exists"], false);
    assert_eq!(report["data"]["lock_writable"], false);
    assert_eq!(report["data"]["index_fresh"], false);

    let completions = run(&dir, &["completions", "bash"]);
    assert!(completions.status.success());
    let script = String::from_utf8(completions.stdout).unwrap();
    assert!(script.contains("scion"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn concurrent_updates_preserve_all_entries_and_history() {
    let dir = project("concurrent");
    data(run(&dir, &["--format", "json", "new", "t", "--goal", "g"]));
    let mut children = Vec::new();
    for i in 0..12 {
        children.push(
            Command::new(env!("CARGO_BIN_EXE_scion"))
                .current_dir(&dir)
                .args(["--format", "json", "update", "t", "--next", &format!("step-{i}")])
                .spawn()
                .unwrap(),
        );
    }
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let history = data(run(&dir, &["--format", "json", "history", "t"]));
    assert_eq!(history["data"].as_array().unwrap().len(), 13);
    assert_eq!(history["data"][12]["next"].as_array().unwrap().len(), 12);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn concurrent_todo_writes_preserve_all_items() {
    let dir = project("concurrent-todos");
    let mut children = Vec::new();
    for i in 0..12 {
        children.push(
            Command::new(env!("CARGO_BIN_EXE_scion"))
                .current_dir(&dir)
                .args(["--format", "json", "todo", "add", &format!("item-{i}")])
                .spawn()
                .unwrap(),
        );
    }
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let listed = data(run(&dir, &["--format", "json", "todo", "list"]));
    assert_eq!(listed["data"].as_array().unwrap().len(), 12);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn status_reports_initialized_handoffs_and_todos() {
    let dir = project("status");
    let res = data(run(&dir, &["--format", "json", "status"]));
    assert_eq!(res["data"]["initialized"], false);
    assert_eq!(res["data"]["handoffs"], 0);
    assert_eq!(res["data"]["todos"], 0);

    data(run(&dir, &["--format", "json", "new", "t1", "--goal", "g"]));
    data(run(&dir, &["--format", "json", "todo", "add", "item-1"]));
    let res = data(run(&dir, &["--format", "json", "status"]));
    assert_eq!(res["data"]["initialized"], true);
    assert_eq!(res["data"]["handoffs"], 1);
    assert_eq!(res["data"]["todos"], 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn lease_terminal_status_and_output_flags() {
    let dir = project("lease");
    data(run(&dir, &["--format", "json", "new", "t", "--goal", "g"]));
    let blocked = run(&dir, &["--format", "json", "resume", "t", "--owner", "other"]);
    assert_eq!(blocked.status.code(), Some(4));
    assert_eq!(
        serde_json::from_slice::<Value>(&blocked.stdout).unwrap()["ok"],
        false
    );
    data(run(
        &dir,
        &["--format", "json", "resume", "t", "--owner", "other", "--force"],
    ));
    let invalid = run(&dir, &["--format", "json", "done", "t", "--evidence", "nonsense"]);
    assert_eq!(invalid.status.code(), Some(2));
    data(run(
        &dir,
        &[
            "--format", "json",
            "update",
            "t",
            "--status",
            "failed",
            "--expected-until",
            "2020-01-01T00:00:00Z",
        ],
    ));
    let checked = data(run(&dir, &["--format", "json", "check", "--stale-check", "t"]));
    assert_eq!(checked["data"]["items"][0]["stale_suspected"], false);
    let missing = run(&dir, &["show", "missing", "--format", "json"]);
    assert_eq!(missing.status.code(), Some(3));
    assert_eq!(
        serde_json::from_slice::<Value>(&missing.stdout).unwrap()["ok"],
        false
    );
    let bad_args = run(&dir, &["--format", "json", "new"]);
    assert_eq!(bad_args.status.code(), Some(2));
    assert_eq!(
        serde_json::from_slice::<Value>(&bad_args.stdout).unwrap()["ok"],
        false
    );
    assert!(run(&dir, &["--version"]).status.success());
    assert!(run(&dir, &["--format", "table", "list"]).status.success());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stop_guard_throttles_details_without_allowing_stop_and_resets() {
    let dir = project("guard-throttle");
    data(run(&dir, &["--format", "json", "init"]));
    assert!(
        fs::read_to_string(dir.join(".gitignore"))
            .unwrap()
            .contains(".scion/.stop-guard.json")
    );
    data(run(&dir, &["--format", "json", "new", "one", "--goal", "g"]));
    data(run(&dir, &["--format", "json", "new", "two", "--goal", "g"]));
    let check = |task: &str| {
        let output = run(&dir, &["--format", "json", "check", "--stop-guard", task]);
        assert_eq!(output.status.code(), Some(4));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(check("one").contains("Now is empty"));
    assert!(check("one").contains("suppressed"));
    let cache_path = dir.join(".scion/.stop-guard.json");
    let mut cache: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    for notice in cache.as_object_mut().unwrap().values_mut() {
        notice["emitted_at"] = 0.into();
    }
    fs::write(&cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();
    assert!(check("one").contains("Now is empty"));
    assert!(check("two").contains("Now is empty"));
    data(run(&dir, &["--format", "json", "update", "one", "--now", "work"]));
    assert!(check("one").contains("Next has no runnable item"));
    data(run(
        &dir,
        &["--format", "json", "update", "one", "--next", "run", "--resume", "go"],
    ));
    data(run(&dir, &["--format", "json", "check", "--stop-guard", "one"]));
    data(run(&dir, &["--format", "json", "update", "one", "--clear-next"]));
    assert!(check("one").contains("Next has no runnable item"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn typed_errors_and_human_command_output() {
    let dir = project("output");
    let human = |args: &[&str]| {
        let mut flags = vec!["--format", "table"];
        flags.extend_from_slice(args);
        let out = run(&dir, &flags);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(human(&["init"]).contains("Initialized"));
    assert!(human(&["new", "not found", "--goal", "goal"]).contains("Created handoff"));
    let conflict = run(&dir, &["--format", "json", "new", "not found", "--goal", "g"]);
    assert_eq!(conflict.status.code(), Some(4));
    let missing = run(&dir, &["--format", "json", "show", "invalid task"]);
    assert_eq!(missing.status.code(), Some(3));
    let invalid = run(
        &dir,
        &["--format", "json", "update", "not found", "--phase", "missing"],
    );
    assert_eq!(invalid.status.code(), Some(2));
    assert!(human(&["list"]).contains("Stale"));
    assert!(human(&["history", "not found"]).contains("Updated"));
    assert!(human(&["check", "--open-nudge"]).contains("Check: open-nudge"));
    assert!(human(&["doctor"]).contains("Doctor"));
    assert!(human(&["show", "not found"]).contains("# Goal"));
    assert!(human(&["update", "not found", "--now", "work"]).contains("Updated handoff"));
    assert!(
        human(&["resume", "not found", "--owner", "other", "--force"]).contains("Last evidence")
    );
    assert!(human(&["done", "not found", "--evidence", "cmd:test"]).contains("Completed handoff"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn takeover_guards_update_and_done_by_owner() {
    let dir = project("owner-guard");
    data(run(&dir, &["--format", "json", "init"]));
    data(run(
        &dir,
        &["--format", "json", "new", "t", "--goal", "g", "--owner", "a"],
    ));
    data(run(
        &dir,
        &["--format", "json", "resume", "t", "--owner", "b", "--force"],
    ));
    let env_conflict = Command::new(env!("CARGO_BIN_EXE_scion"))
        .current_dir(&dir)
        .env("SCION_OWNER", "a")
        .args(["--format", "json", "update", "t", "--now", "stale"])
        .output()
        .unwrap();
    assert_eq!(env_conflict.status.code(), Some(4));
    data(run(
        &dir,
        &["--format", "json", "update", "t", "--owner", "b", "--now", "current"],
    ));
    for args in [
        vec!["--format", "json", "update", "t", "--owner", "a", "--now", "stale"],
        vec![
            "--format", "json",
            "done",
            "t",
            "--owner",
            "a",
            "--evidence",
            "commit:abc",
        ],
    ] {
        assert_eq!(run(&dir, &args).status.code(), Some(4));
        let mut forced = args;
        forced.push("--force");
        data(run(&dir, &forced));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn git_clipboard_intents_and_evidence() {
    let dir = project("git-features");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-b", "first"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    fs::write(dir.join("tracked"), "first\nsecond\n").unwrap();
    git(&["add", "tracked"]);
    git(&["commit", "-m", "initial"]);
    let head = git(&["rev-parse", "HEAD"]);
    data(run(&dir, &["--format", "json", "init"]));
    let created = data(run(&dir, &["--format", "json", "new", "t", "--goal", "goal"]));
    assert_eq!(created["data"]["git"]["branch"], "first");
    assert_eq!(created["data"]["git"]["head"], head);
    assert_eq!(created["data"]["git"]["dirty"], true);
    data(run(&dir, &["--format", "json", "pin", "t", "keep invariant"]));
    let show = data(run(&dir, &["--format", "json", "show", "t"]));
    assert!(
        show["data"]["view"]
            .as_str()
            .unwrap()
            .contains("1. keep invariant")
    );
    let nudge = data(run(&dir, &["--format", "json", "check", "--open-nudge", "t"]));
    assert_eq!(
        nudge["data"]["items"][0]["active_clipboard"][0],
        "keep invariant"
    );
    assert!(!run(&dir, &["unpin", "t", "0"]).status.success());
    data(run(&dir, &["--format", "json", "unpin", "t", "1"]));
    let intent = data(run(&dir, &["--format", "json", "intent", "t", "dangerous command"]));
    assert_eq!(intent["data"]["intent_id"], 1);
    git(&["checkout", "-b", "second"]);
    fs::write(dir.join("tracked"), "changed\n").unwrap();
    git(&["add", "tracked"]);
    git(&["commit", "-m", "change"]);
    let resumed = data(run(
        &dir,
        &["--format", "json", "resume", "t", "--owner", "other", "--force"],
    ));
    assert_eq!(resumed["data"]["git_divergence"]["branch_changed"], true);
    assert_eq!(resumed["data"]["git_divergence"]["head_changed"], true);
    assert_eq!(
        resumed["data"]["pending_intents"][0]["cmd"],
        "dangerous command"
    );
    data(run(
        &dir,
        &[
            "--format", "json",
            "outcome",
            "t",
            "1",
            "--exit",
            "0",
            "--evidence",
            "file:tracked:1",
        ],
    ));
    assert!(
        !run(&dir, &["outcome", "t", "1", "--exit", "0"])
            .status
            .success()
    );
    let updated = data(run(
        &dir,
        &[
            "--format", "json",
            "update",
            "t",
            "--done",
            "committed",
            "--evidence",
            &format!("commit:{head}"),
        ],
    ));
    assert_eq!(updated["data"]["git"]["branch"], "second");
    assert_eq!(updated["data"]["git"]["head"], git(&["rev-parse", "HEAD"]));
    assert_eq!(updated["data"]["git"]["dirty"], true);
    data(run(
        &dir,
        &[
            "--format", "json",
            "update",
            "t",
            "--done",
            "stored",
            "--evidence",
            "store:handoffs.jsonl",
        ],
    ));
    data(run(
        &dir,
        &[
            "--format", "json",
            "update",
            "t",
            "--done",
            "missing",
            "--evidence",
            "file:tracked:99",
        ],
    ));
    data(run(
        &dir,
        &[
            "--format", "json",
            "update",
            "t",
            "--done",
            "command",
            "--evidence",
            "cmd:touch SHOULD_NOT_EXIST",
        ],
    ));
    let checked_output = run(&dir, &["--format", "json", "verify-evidence", "t"]);
    assert!(!checked_output.status.success());
    let checked: Value = serde_json::from_slice(&checked_output.stdout).unwrap();
    assert_eq!(checked["ok"], false);
    let msg = checked["error"]["message"].as_str().unwrap();
    assert!(msg.contains("\"verified\":false"));
    assert!(msg.contains("\"status\":\"missing\""));
    assert!(!dir.join("SHOULD_NOT_EXIST").exists());
    let resumed = data(run(
        &dir,
        &["--format", "json", "resume", "t", "--owner", "other", "--force"],
    ));
    assert!(
        resumed["data"]["pending_intents"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn todo_lifecycle_filtering_and_formats() {
    let dir = project("todo");
    assert!(run(&dir, &["init"]).status.success());

    let added1 = data(run(&dir, &["--format", "json", "todo", "add", "Write tests"]));
    assert_eq!(added1["data"]["id"], "t-1");
    assert_eq!(added1["data"]["status"], "open");
    assert!(added1["data"]["task_id"].is_null());

    let added2 = data(run(
        &dir,
        &[
            "--format",
            "json",
            "todo",
            "add",
            "Fix bug",
            "--task",
            "handoff-1",
        ],
    ));
    assert_eq!(added2["data"]["id"], "t-2");
    assert_eq!(added2["data"]["task_id"], "handoff-1");

    let list_open = data(run(&dir, &["--format", "json", "todo", "list"]));
    assert_eq!(list_open["data"].as_array().unwrap().len(), 2);

    let list_task = data(run(
        &dir,
        &["--format", "json", "todo", "list", "--task", "handoff-1"],
    ));
    let task_items = list_task["data"].as_array().unwrap();
    assert_eq!(task_items.len(), 1);
    assert_eq!(task_items[0]["id"], "t-2");

    let done = data(run(&dir, &["--format", "json", "todo", "done", "t-1"]));
    assert_eq!(done["data"]["status"], "done");

    let list_open_after_done = data(run(&dir, &["--format", "json", "todo", "list"]));
    assert_eq!(list_open_after_done["data"].as_array().unwrap().len(), 1);

    let list_all = data(run(&dir, &["--format", "json", "todo", "list", "--all"]));
    assert_eq!(list_all["data"].as_array().unwrap().len(), 2);

    let reopened = data(run(&dir, &["--format", "json", "todo", "reopen", "t-1"]));
    assert_eq!(reopened["data"]["status"], "open");

    let dropped = data(run(&dir, &["--format", "json", "todo", "drop", "t-2"]));
    assert_eq!(dropped["data"]["status"], "dropped");

    let table_out = run(&dir, &["--format", "table", "todo", "list"]);
    assert!(table_out.status.success());
    let table_str = String::from_utf8_lossy(&table_out.stdout);
    assert!(table_str.contains("t-1"));
    assert!(table_str.contains("Write tests"));

    let toon_out = run(&dir, &["--format", "toon", "todo", "list"]);
    assert!(toon_out.status.success());
    let toon_str = String::from_utf8_lossy(&toon_out.stdout);
    assert!(toon_str.contains("ok: true"));
    assert!(toon_str.contains("t-1"));
}

#[test]
fn verify_evidence_rejects_path_traversal_and_emits_failure() {
    let dir = project("verify-evidence-traversal");
    data(run(&dir, &["--format", "json", "init"]));
    data(run(
        &dir,
        &["--format", "json", "new", "task-ev", "--goal", "check"],
    ));
    data(run(
        &dir,
        &[
            "--format",
            "json",
            "update",
            "task-ev",
            "--done",
            "escape",
            "--evidence",
            "file:../../etc/passwd:1",
        ],
    ));
    data(run(
        &dir,
        &[
            "--format",
            "json",
            "update",
            "task-ev",
            "--done",
            "abs",
            "--evidence",
            "file:/etc/passwd:1",
        ],
    ));

    let out = run(&dir, &["--format", "json", "verify-evidence", "task-ev"]);
    assert!(!out.status.success());
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], false);
    let msg = body["error"]["message"].as_str().unwrap();
    assert!(msg.contains("missing"), "expected missing in {msg}");
}

#[test]
fn uninitialized_list_and_failing_update_do_not_create_store() {
    let dir = project("uninitialized-readonly");
    let listed = data(run(&dir, &["--format", "json", "list"]));
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["data"].as_array().unwrap().len(), 0);
    assert!(!dir.join(".scion").exists());

    let out = run(
        &dir,
        &["--format", "json", "update", "missing-task", "--now", "x"],
    );
    assert!(!out.status.success());
    let err: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err["ok"], false);
    assert!(!dir.join(".scion").exists());
}

#[test]
fn capabilities_includes_nested_todo_subcommands() {
    let dir = project("capabilities-todo");
    let caps = data(run(&dir, &["--format", "json", "capabilities"]));
    let text = serde_json::to_string(&caps).unwrap();
    assert!(text.contains("todo"));
    assert!(text.contains("add"));
}

#[test]
fn pin_respects_owner_and_force() {
    let dir = project("pin-owner-force");
    data(run(&dir, &["--format", "json", "init"]));
    data(run(
        &dir,
        &[
            "--format", "json", "new", "task-pin", "--goal", "pin", "--owner", "alice",
        ],
    ));

    let denied = run(
        &dir,
        &[
            "--format", "json", "pin", "task-pin", "inv-1", "--owner", "bob",
        ],
    );
    assert!(!denied.status.success());

    let forced = data(run(
        &dir,
        &[
            "--format", "json", "pin", "task-pin", "inv-1", "--owner", "bob", "--force",
        ],
    ));
    assert_eq!(forced["ok"], true);
    assert_eq!(
        forced["data"]["active_clipboard"].as_array().unwrap(),
        &[Value::String("inv-1".into())]
    );
}

#[test]
fn merge_driver_clean_and_conflict() {
    let dir = project("merge-driver");
    let base = dir.join("base.jsonl");
    let ours = dir.join("ours.jsonl");
    let theirs = dir.join("theirs.jsonl");

    fs::write(&base, "{\"id\":\"1\",\"title\":\"a\"}\n").unwrap();
    fs::write(
        &ours,
        "{\"id\":\"1\",\"title\":\"a\"}\n{\"id\":\"2\",\"title\":\"b\"}\n",
    )
    .unwrap();
    fs::write(
        &theirs,
        "{\"id\":\"1\",\"title\":\"a\"}\n{\"id\":\"3\",\"title\":\"c\"}\n",
    )
    .unwrap();

    let clean = run(
        &dir,
        &[
            "merge-driver",
            base.to_str().unwrap(),
            ours.to_str().unwrap(),
            theirs.to_str().unwrap(),
        ],
    );
    assert!(
        clean.status.success(),
        "{}",
        String::from_utf8_lossy(&clean.stderr)
    );
    let merged = fs::read_to_string(&ours).unwrap();
    assert!(merged.contains("\"id\":\"1\""));
    assert!(merged.contains("\"id\":\"2\""));
    assert!(merged.contains("\"id\":\"3\""));

    fs::write(&ours, "{\"id\":\"1\",\"title\":\"ours\"}\n").unwrap();
    fs::write(&theirs, "{\"id\":\"1\",\"title\":\"theirs\"}\n").unwrap();
    let conflict = run(
        &dir,
        &[
            "merge-driver",
            base.to_str().unwrap(),
            ours.to_str().unwrap(),
            theirs.to_str().unwrap(),
        ],
    );
    assert_eq!(conflict.status.code(), Some(4));
}

#[test]
fn init_writes_gitattributes_and_git_config() {
    let dir = project("init-gitattributes");
    let git_init = Command::new("git")
        .arg("init")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(git_init.status.success());

    fs::write(
        dir.join(".gitattributes"),
        ".scion/todos.jsonl merge=union\n",
    )
    .unwrap();
    data(run(&dir, &["--format", "json", "init"]));

    let ga = fs::read_to_string(dir.join(".gitattributes")).unwrap();
    assert!(ga.contains(".scion/todos.jsonl merge=scion-jsonl"));
    assert!(ga.contains(".scion/handoffs.jsonl merge=union"));
    assert!(!ga.contains(".scion/todos.jsonl merge=union"));

    let driver = Command::new("git")
        .args(["config", "--get", "merge.scion-jsonl.driver"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(driver.status.success());
    assert_eq!(
        String::from_utf8_lossy(&driver.stdout).trim(),
        "scion merge-driver %O %A %B %P"
    );
}

#[test]
fn doctor_reports_merge_strategy_status() {
    let dir = project("doctor-merge-strategy");
    let git_init = Command::new("git")
        .arg("init")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(git_init.status.success());

    data(run(&dir, &["--format", "json", "init"]));
    let doc = data(run(&dir, &["--format", "json", "doctor"]));
    assert_eq!(doc["data"]["todos_merge_attr"], "scion-jsonl");
    assert_eq!(
        doc["data"]["merge_driver"],
        "scion merge-driver %O %A %B %P"
    );
}
