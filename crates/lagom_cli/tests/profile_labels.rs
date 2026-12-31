// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom profile` labels map to user code: user functions print as themselves, synthetic lambdas name their owner.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn profile(src: &str) -> String {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!("lagom_prof_{}_{}.lagom", std::process::id(), n));
    fs::write(&path, src).expect("write profile program");
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe).arg("profile").arg(&path).output().expect("run lagom profile");
    let _ = fs::remove_dir_all(path.parent().unwrap().join("target"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .replace("\r\n", "\n");
    let _ = fs::remove_file(&path);
    text
}

#[test]
fn synthetic_lambda_row_names_the_owner_and_keeps_the_internal_name() {
    let src = "\
class counter
    has count of type number

make b equal to a new counter with count 1

start a task
    set count of b to 42

wait for all tasks
say count of b
";
    let text = profile(src);
    let row = text
        .lines()
        .find(|l| l.contains("100.0%"))
        .unwrap_or_else(|| panic!("no profile row in:\n{text}"));
    assert!(row.contains("a lambda in `main`"), "row must name the owner: {row}");
    assert!(row.contains("[%lambda mains"), "row must keep the internal name: {row}");
}

#[test]
fn task_runs_report_the_per_task_view() {
    let src = "\
start a task
    say \"from task\"
wait for all tasks
";
    let text = profile(src);
    assert!(text.contains("task runs (1)"), "{text}");
    assert!(text.contains("task 1: a lambda in `main`"), "{text}");
    assert!(text.contains("[%lambda mains"), "{text}");
    assert!(text.contains("from task"), "{text}");
}

#[test]
fn task_runs_mark_a_kept_going_failure() {
    let src = "\
start a task keep going
    fail with \"handled\"
wait for all tasks
say \"done\"
";
    let text = profile(src);
    assert!(text.contains("task runs (1)"), "{text}");
    assert!(text.contains("task 1: a lambda in `main`"), "{text}");
    assert!(text.contains(" (failed)"), "{text}");
    assert!(
        text.lines().any(|line| line == "done"),
        "the region still completes:\n{text}"
    );
}

#[test]
fn call_counts_are_exact_past_the_event_ring_capacity() {
    let src = "\
function tick
    takes number called n
    returns number
    gives back n plus 1

make changing total equal to 0
repeat 300 times using i
    set total to tick total
say total
";
    let text = profile(src);
    assert!(
        text.contains("function calls (300 total"),
        "counts must survive ring eviction:\n{text}"
    );
    let row = text
        .lines()
        .find(|line| line.contains("[tick]"))
        .unwrap_or_else(|| panic!("no tick row in:\n{text}"));
    assert!(row.contains("300"), "{row}");
}

#[test]
fn function_time_reports_inclusive_time() {
    let src = "\
function double
    takes number called n
    returns number
    gives back n times 2

say double 21
";
    let text = profile(src);
    let time_block = text
        .split_once("function time (inclusive, slowest first):")
        .map(|(_, block)| block)
        .unwrap_or_else(|| panic!("no function-time block in:\n{text}"));
    let row = time_block
        .lines()
        .find(|line| line.contains("[double]"))
        .unwrap_or_else(|| panic!("no double time row in:\n{text}"));
    assert!(row.contains("double"), "{row}");
    assert!(row.contains("runs"), "{row}");
}

#[test]
fn student_function_prints_as_itself() {
    let src = "\
function double
    takes number called n
    returns number
    gives back n times 2

say double 21
";
    let text = profile(src);
    assert!(text.contains("double"), "student fn row must print its own name:\n{text}");
    assert!(!text.contains("%lambda"), "no synthetic names on the surface:\n{text}");
}
