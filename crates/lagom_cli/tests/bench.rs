// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom bench` (00 §26.3, doc 09 §6): warmup + samples timing for the native whole-process and interpreter evaluator paths.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn bench(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_lagom"))
        .arg("bench")
        .args(args)
        .output()
        .expect("run lagom bench");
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
    let path = std::env::temp_dir().join(format!("lagom_bench_{}_{}.lagom", std::process::id(), n));
    fs::write(&path, src).expect("write benchmark program");
    path
}

#[test]
fn interpreter_bench_reports_stats_and_discards_output() {
    let path = write(concat!(
        "make changing total equal to 0\n",
        "repeat 20 times using i\n",
        "    increase total by i\n",
        "say \"MARKER {total}\"\n",
    ));
    let (code, text) = bench(&[
        path.to_str().unwrap(),
        "--interpreter",
        "--runs",
        "3",
        "--warmup",
        "1",
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("interpreter release"), "{text}");
    assert!(text.contains("warmup: 1 run, samples: 3, seed 1"), "{text}");
    assert!(text.contains("median:"), "{text}");
    assert!(text.contains("(D-8)"), "{text}");
    assert!(
        !text.contains("MARKER"),
        "the program's output must be discarded:\n{text}"
    );
}

#[test]
fn native_bench_times_whole_process_runs() {
    let path = write("say \"MARKER\"\n");
    let (code, text) = bench(&[path.to_str().unwrap(), "--runs", "2", "--warmup", "0"]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("native release"), "{text}");
    assert!(
        text.contains("warmup: 0 runs, samples: 2, seed 1"),
        "{text}"
    );
    assert!(text.contains("including startup"), "{text}");
    assert!(
        !text.contains("MARKER"),
        "the program's output must be discarded:\n{text}"
    );
}

#[test]
fn compile_bench_times_the_compiler_without_running_or_requiring_stdin() {
    let path = write("say ask \"name?\"\n");
    let (code, text) = bench(&[
        path.to_str().unwrap(),
        "--compile",
        "--runs",
        "2",
        "--warmup",
        "0",
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("bench compile") && text.contains("native release"), "{text}");
    assert!(text.contains("samples: 2"), "{text}");
    assert!(text.contains("front end + codegen"), "{text}");
    assert!(
        !text.contains("reads input"),
        "compile mode must not refuse stdin: {text}"
    );
    assert!(text.contains("median:"), "{text}");
}

#[test]
fn compile_bench_rejects_the_interpreter_flag() {
    let path = write("say \"hello\"\n");
    let (code, text) = bench(&[
        path.to_str().unwrap(),
        "--compile",
        "--interpreter",
        "--runs",
        "1",
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("cannot be combined"), "{text}");
}

#[test]
fn bench_refuses_programs_that_need_input() {
    let path = write("say ask \"name?\"\n");
    let (code, text) = bench(&[path.to_str().unwrap(), "--runs", "1"]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("reads input with `ask`"), "{text}");
    assert!(text.contains("cannot wait for a person"), "{text}");
}

#[test]
fn bench_needs_at_least_one_sample() {
    let path = write("say \"hello\"\n");
    let (code, text) = bench(&[path.to_str().unwrap(), "--runs", "0"]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("at least 1"), "{text}");
}

#[test]
fn a_failing_run_stops_the_benchmark() {
    let path = write("make xs equal to a list of 1\nsay xs at 5\n");
    let (code, text) = bench(&[
        path.to_str().unwrap(),
        "--interpreter",
        "--runs",
        "1",
        "--warmup",
        "0",
    ]);
    let _ = fs::remove_file(&path);
    assert_ne!(code, 0, "{text}");
    assert!(
        text.contains("past the end") || text.contains("index"),
        "{text}"
    );
}
