// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom fuzz` (26.3): deterministic stdin cases, a failing or hanging case
//! reported with its input and a replay command, and a clean exit otherwise.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn lagom(args: &[&str]) -> (i32, String) {
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe).args(args).output().expect("run lagom");
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .replace("\r\n", "\n"),
    )
}

fn write(src: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!(
        "lagom_fuzz_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

/// A program that never fails: the fuzzer reports no findings and exits 0.
#[test]
fn a_clean_program_reports_no_failures() {
    let path = write("say \"hello\"\n");
    let (code, text) = lagom(&["fuzz", path.to_str().unwrap(), "--runs", "2"]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("no failures in 2 cases"), "{text}");
}

/// A panic is a finding: the report names the case, quotes the input, and
/// gives a replay command for the same seed.
#[test]
fn a_panicking_case_is_reported_with_its_input() {
    let path = write("say 1 divided by 0\n");
    let (code, text) = lagom(&["fuzz", path.to_str().unwrap(), "--runs", "1"]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("fuzz found a failure"), "{text}");
    assert!(text.contains("case 0 of seed"), "{text}");
    assert!(text.contains("exit status: 101"), "{text}");
    assert!(text.contains("cannot divide by zero"), "{text}");
    assert!(text.contains("replay this case:"), "{text}");
    assert!(text.contains("--only 0"), "{text}");
}

/// The replay command carries the generation flags that affect the input,
/// so a case generated with a non-default line budget is reproducible.
#[test]
fn a_replay_command_includes_the_generation_flags() {
    let path = write("say 1 divided by 0\n");
    let (code, text) = lagom(&[
        "fuzz",
        path.to_str().unwrap(),
        "--runs",
        "1",
        "--max-lines",
        "3",
        "--timeout-ms",
        "250",
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("--max-lines 3"), "{text}");
    assert!(text.contains("--timeout-ms 250"), "{text}");
}

/// A path with spaces is quoted in the replay command; copying the command
/// must not split it into extra arguments.
#[test]
fn a_replay_quotes_a_path_with_spaces() {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "lagom_fuzz_spaces_{}_{}",
        std::process::id(),
        n
    ));
    fs::create_dir_all(&dir).expect("create spaced dir");
    let path = dir.join("main program.lagom");
    fs::write(&path, "say 1 divided by 0\n").expect("write program");
    let (code, text) = lagom(&["fuzz", path.to_str().unwrap(), "--runs", "1"]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("lagom fuzz '") && text.contains("main program.lagom'"),
        "the replay path must be one shell argument: {text}"
    );
}

/// A failure report larger than the pipe buffer is still read while the
/// child runs; it must be a finding, not a false timeout.
#[test]
fn a_large_failure_report_is_not_a_timeout() {
    let huge = "x".repeat(100_000);
    let path = write(&format!("make huge equal to \"{huge}\"\nsay 1 divided by 0\n"));
    let (code, text) = lagom(&[
        "fuzz",
        path.to_str().unwrap(),
        "--runs",
        "1",
        "--timeout-ms",
        "2000",
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("fuzz found a failure"), "{text}");
    assert!(!text.contains("timed out"), "large report blocked the child: {text}");
}

/// A hang is reported as a timeout instead of blocking the fuzzer.
#[test]
fn a_hanging_case_times_out() {
    let path = write("repeat while true\n    say \"spin\"\n");
    let (code, text) = lagom(&[
        "fuzz",
        path.to_str().unwrap(),
        "--only",
        "0",
        "--timeout-ms",
        "100",
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("timed out after"), "{text}");
    assert!(text.contains("--only 0"), "{text}");
}

/// `--only` replays exactly the chosen case, not a prefix.
#[test]
fn only_selects_the_named_case() {
    let path = write("say \"hello\"\n");
    let (code, text) = lagom(&[
        "fuzz",
        path.to_str().unwrap(),
        "--seed",
        "7",
        "--only",
        "12",
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("1 case"), "{text}");
}

/// Zero runs would prove nothing; `--only` is still one selected case.
#[test]
fn zero_runs_is_refused() {
    let path = write("say \"hello\"\n");
    let (code, text) = lagom(&["fuzz", path.to_str().unwrap(), "--runs", "0"]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("--runs 0") && text.contains("prove nothing"),
        "{text}"
    );
}

/// Compile errors surface before any fuzz case runs.
#[test]
fn a_broken_program_fails_before_fuzzing() {
    let path = write("say\n");
    let (code, text) = lagom(&["fuzz", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(!text.contains("fuzzing"), "{text}");
}
