// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! LOM replay tooling: `--record` writes a run record; `lagom replay` re-runs it and reports divergences.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "lagom_replay_{tag}_{}_{}",
        std::process::id(),
        n
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run(args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let exe = env!("CARGO_BIN_EXE_lagom");
    let mut cmd = Command::new(exe);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().expect("spawn lagom");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait lagom");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
    )
}

fn record(prog: &Path, rec: &Path, extra: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let mut args = vec![
        "run",
        "--trace",
        "--record",
        rec.to_str().unwrap(),
        prog.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    run(&args, stdin)
}

#[test]
fn record_then_replay_reproduces_a_program_with_functions_and_tasks() {
    let dir = temp_dir("roundtrip");
    let prog = dir.join("prog.lagom");
    let rec = dir.join("run.json");
    fs::write(
        &prog,
        "function double\n    takes number called n\n    returns number\n    gives back n times 2\n\nmake changing total equal to 0\nrepeat 3 times using i\n    set total to total plus double i\nsay total\nstart a task\n    say \"from task\"\nwait for all tasks\n",
    )
    .unwrap();
    let (code, out, err) = record(&prog, &rec, &[], None);
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("---- trace ----"), "{out}");
    assert!(out.contains("recorded the run to"), "{out}");
    assert!(rec.exists(), "record file must exist");
    let text = fs::read_to_string(&rec).unwrap();
    assert!(text.contains("\"format\": \"lagom-lom-trace\""), "{text}");
    assert!(text.contains("\"version\": 1"), "{text}");

    fs::remove_file(&prog).unwrap();
    let (code, out, err) = run(&["replay", rec.to_str().unwrap()], None);
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("---- replay of"), "{out}");
    assert!(out.contains("bound `total`"), "{out}");
    assert!(out.contains("started a task"), "{out}");
    assert!(out.contains("replay matches the recorded run"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn record_without_trace_flag_still_runs_on_the_interpreter() {
    let dir = temp_dir("implied");
    let prog = dir.join("prog.lagom");
    let rec = dir.join("run.json");
    fs::write(&prog, "make x equal to 7\nsay x\n").unwrap();
    let (code, out, err) = run(
        &["run", prog.to_str().unwrap(), "--record", rec.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("7"), "{out}");
    assert!(rec.exists());
    let (code, out, err) = run(&["replay", rec.to_str().unwrap()], None);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("replay matches the recorded run"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stdin_is_recorded_and_replayed() {
    let dir = temp_dir("stdin");
    let prog = dir.join("prog.lagom");
    let rec = dir.join("run.json");
    fs::write(&prog, "make name equal to ask \"who?\"\nsay \"hi {name}\"\n").unwrap();
    let (code, out, err) = record(&prog, &rec, &[], Some("ada\n"));
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("hi ada"), "{out}");
    let text = fs::read_to_string(&rec).unwrap();
    assert!(text.contains("\"ada\""), "{text}");
    let (code, out, err) = run(&["replay", rec.to_str().unwrap()], None);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("hi ada"), "replay must feed the recorded stdin:\n{out}");
    assert!(out.contains("replay matches the recorded run"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_seeded_random_run_replays_to_the_same_value() {
    let dir = temp_dir("random");
    let prog = dir.join("prog.lagom");
    let rec = dir.join("run.json");
    fs::write(&prog, "say random from 1 to 1000000\n").unwrap();
    let (code, out, err) = record(&prog, &rec, &["--seed", "12345"], None);
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    let text = fs::read_to_string(&rec).unwrap();
    assert!(text.contains("\"seed\": 12345"), "{text}");
    let printed = out.lines().next().unwrap().to_string();
    let (code, out, err) = run(&["replay", rec.to_str().unwrap()], None);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains(&printed), "the same random value must be reprinted:\n{out}");
    assert!(out.contains("seed 12345"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_tampered_record_reports_the_first_diverging_step() {
    let dir = temp_dir("tamper");
    let prog = dir.join("prog.lagom");
    let rec = dir.join("run.json");
    fs::write(&prog, "make a equal to 1\nmake b equal to 2\nmake c equal to a plus b\nsay c\n").unwrap();
    let (code, _, err) = record(&prog, &rec, &[], None);
    assert_eq!(code, 0, "{err}");
    let mut doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&rec).unwrap()).unwrap();
    let steps = doc["steps"].as_array_mut().unwrap();
    let first_bind = steps
        .iter_mut()
        .find(|s| s["step"] == "bind")
        .expect("a bind step");
    first_bind["value"] = serde_json::json!("999");
    fs::write(&rec, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    let (code, out, err) = run(&["replay", rec.to_str().unwrap()], None);
    assert_eq!(code, 1, "a diverging replay must exit 1\nstdout:\n{out}\nstderr:\n{err}");
    assert!(err.contains("diverged at step 1"), "{err}");
    assert!(err.contains("recorded:"), "{err}");
    assert!(err.contains("999"), "{err}");
    assert!(err.contains("replayed:"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn recorded_failure_run_replays_and_matches_its_end_status() {
    let dir = temp_dir("failed");
    let prog = dir.join("prog.lagom");
    let rec = dir.join("run.json");
    fs::write(
        &prog,
        "make xs equal to a list of 1\nsay xs at 5\n",
    )
    .unwrap();
    let (code, out, err) = record(&prog, &rec, &[], None);
    assert_eq!(code, 101, "the recorded panic still exits 101\nstdout:\n{out}\nstderr:\n{err}");
    let (code, out, err) = run(&["replay", rec.to_str().unwrap()], None);
    assert_eq!(code, 0, "a matching replay of a panicked run succeeds\nstdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("end: a panic:"), "{out}");
    assert!(out.contains("replay matches the recorded run"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn malformed_records_and_missing_arguments_fail_cleanly() {
    let dir = temp_dir("malformed");
    let bad = dir.join("bad.json");
    fs::write(&bad, "this is not json").unwrap();
    let (code, out, err) = run(&["replay", bad.to_str().unwrap()], None);
    assert_eq!(code, 1, "{out}\n{err}");
    assert!(err.contains("not valid JSON"), "{err}");
    assert!(err.contains("bad.json"), "{err}");
    fs::write(&bad, "{\"format\": \"lagom-lom-trace\", \"version\": 1}").unwrap();
    let (code, _, err) = run(&["replay", bad.to_str().unwrap()], None);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("`source_name` must be text"), "{err}");
    let (code, _, err) = run(&["replay"], None);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("usage: lagom replay <record>"), "{err}");
    let (code, _, err) = run(&["replay", dir.join("absent.json").to_str().unwrap()], None);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("reading") && err.contains("absent.json"), "{err}");
    let prog = dir.join("prog.lagom");
    fs::write(&prog, "say 1\n").unwrap();
    let (code, _, err) = run(&["run", prog.to_str().unwrap(), "--record"], None);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("`--record` needs a value"), "{err}");
    let (code, _, err) = run(&["run", prog.to_str().unwrap(), "--trace", "--seed", "zzz"], None);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("`--seed` needs a whole number"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn record_flag_does_not_swallow_the_source_argument() {
    let dir = temp_dir("args");
    let prog = dir.join("prog.lagom");
    let rec = dir.join("run.json");
    fs::write(&prog, "say \"ok\"\n").unwrap();
    let (code, out, err) = run(
        &[
            "run",
            "--seed",
            "99",
            "--record",
            rec.to_str().unwrap(),
            prog.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("ok"), "{out}");
    let _ = fs::remove_dir_all(&dir);
}
