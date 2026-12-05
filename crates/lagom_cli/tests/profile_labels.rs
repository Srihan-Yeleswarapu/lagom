// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom profile` must render user-facing labels that map to the user's
//! code: a student's functions print as themselves, a compiler-synthesized
//! lambda names its owner — with the internal name kept after it for
//! cross-reference against `--trace`. (Before this, the whole row was
//! `%lambda mains128 1 (100.0%)`.)

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Unique temp file per invocation — the tests run in parallel.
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

/// A task body lowers to a synthetic lambda; the profile row must name the
/// construct and its owner, not bare compiler internals.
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
    // The internal name stays for cross-reference with `--trace`.
    assert!(row.contains("[%lambda mains"), "row must keep the internal name: {row}");
}

/// Completed task bodies get their own per-task wall-clock view, with the
/// same friendly owner label and the internal name kept for `--trace`.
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

/// A task failure consumed by `keep going` is still visible in the per-task
/// view; the region completes normally.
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

/// Call counts are exact even after the bounded 256-event LOM ring has
/// evicted the oldest function-entry events: the profiled interpreter keeps
/// its own counters.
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

/// The profiler also reports inclusive wall-clock time beside the exact
/// call counts, with the same friendly labels.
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

/// A student's own function is never relabeled.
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
