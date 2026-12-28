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
    let initialized = data(run(&dir, &["--json", "init"]));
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
            "--json", "new", "task-a", "--goal", "ship it", "--owner", "agent-a",
        ],
    ));
    assert_eq!(created["data"]["phase"], "working");
    let listed = data(run(
        &dir,
        &["--json", "list", "--phase", "working", "--status", "active"],
    ));
    assert_eq!(listed["data"].as_array().unwrap().len(), 1);
    let shown = data(run(&dir, &["--json", "show", "task-a"]));
    assert!(
        shown["data"]["view"]
            .as_str()
            .unwrap()
            .contains("# Goal\nship it")
    );

    let reject = run(&dir, &["--json", "update", "task-a", "--done", "checked"]);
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
            "--json",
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
        &["--json", "resume", "task-a", "--owner", "agent-b"],
    ));
    assert_eq!(resumed["data"]["last_done_evidence"], "cmd:cargo test");
    assert_eq!(resumed["data"]["resume"], "cargo test");
    let finished = data(run(
        &dir,
        &["--json", "done", "task-a", "--evidence", "commit:abc"],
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
        &["--json", "list", "--stale", "--phase", "running_external"],
    ));
    assert_eq!(listed["data"][0]["stale_suspected"], true);
    fs::remove_dir_all(dir).unwrap();
}
