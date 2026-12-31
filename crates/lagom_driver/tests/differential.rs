// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Differential backend tests: every validation program must match on interpreter and native (dev + release).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SEED: u64 = 42;

fn validation_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../validation")
        .canonicalize()
        .expect("validation dir")
}

struct Case {
    name: &'static str,
    stdin: String,
    fixtures: &'static [(&'static str, &'static str)],
}

fn cases() -> Vec<Case> {
    // guesses 1..=100: the game ends for any seeded secret
    let guesses = {
        let mut s = String::new();
        for n in 1..=100 {
            s.push_str(&n.to_string());
            s.push('\n');
        }
        s
    };
            // eleven `look`s: lamp oil hits zero at 10, so the loop exits for every seed
    let looks = "look\n".repeat(11);
    vec![
        Case { name: "smoke", stdin: String::new(), fixtures: &[] },
        // two numbers and a division pin the decimal rendering
        Case { name: "calculator", stdin: "3\n14\ndivide\n".into(), fixtures: &[] },
        Case { name: "quiz", stdin: "12\nparis\n12\n".into(), fixtures: &[] },
        Case { name: "guessing_game", stdin: guesses, fixtures: &[] },
        Case { name: "text_adventure", stdin: looks, fixtures: &[] },
        // rows cover good, missing-file, and malformed paths
        Case {
            name: "file_organizer",
            stdin: String::new(),
            fixtures: &[
                (
                    "organize_manifest.txt",
                    "notes.txt|documents\nshopping.txt|home\nmissing.txt|home\noops\n",
                ),
                ("notes.txt", "meeting notes\n"),
                ("shopping.txt", "apples\nbread\n"),
            ],
        },
        // rows: quoted comma and a ragged row (refusal path)
        Case {
            name: "csv_parser",
            stdin: String::new(),
            fixtures: &[(
                "csv_input.csv",
                "name,age,city\ngrace,26,dhaka\n\"ada, queen\",36,england\nbo,12\n",
            )],
        },
        // 11.3 iterable walk exercises the class poll on both backends
        Case { name: "iterator", stdin: String::new(), fixtures: &[] },
        // D-35 numeric suite: integer fold must agree across backends
        Case { name: "d35_overflow", stdin: String::new(), fixtures: &[] },
    ]
}

/// CLI exit codes: completed 0, failed 1, panic 101.
fn outcome_code(outcome: &lagom_interp::RunOutcome) -> i32 {
    match outcome {
        lagom_interp::RunOutcome::Completed => 0,
        lagom_interp::RunOutcome::Failed { .. } => 1,
        lagom_interp::RunOutcome::Panicked { .. } => 101,
    }
}

/// Run the program on the interpreter in `dir` with the pinned seed and stdin.
fn run_interpreted_in(src: &str, stdin: Vec<String>, dir: &Path) -> (Vec<String>, i32, String) {
    let mut fe = match lagom_driver::frontend(src) {
        Ok(fe) => fe,
        Err(e) => panic!("the corpus program must front-end: {e:?}"),
    };
    let mut it = lagom_interp::Interp::dev(&mut fe.mir);
    it.host = lagom_interp::Host::with_seed(stdin, SEED);
    it.host.workdir = dir.to_path_buf();
    let outcome = it.run(&fe.mir, src);
    let host = std::mem::replace(&mut it.host, lagom_interp::Host::new(Vec::new()));
    (
        host.stdout,
        outcome_code(&outcome),
        match outcome {
            lagom_interp::RunOutcome::Completed => String::new(),
            lagom_interp::RunOutcome::Failed { message, .. } => message,
            lagom_interp::RunOutcome::Panicked { message, .. } => message,
        },
    )
}

/// Build and run the native backend in `mode` inside `dir`; returns (exit code, stdout).
fn run_native_in(src: &str, name: &str, dev: bool, dir: &Path, stdin: &str) -> (i32, String) {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let out = std::env::temp_dir().join(format!(
        "lagom_diff_{}_{}_bin{}",
        name,
        std::process::id(),
        suffix
    ));
    let _ = std::fs::remove_file(&out);
    let exe = lagom_driver::build_native(src, &out, dev, true)
        .unwrap_or_else(|e| panic!("building `{name}` ({dev}) failed: {e:?}"));
    let mut child = Command::new(&exe)
        .env("LAGOM_SEED", SEED.to_string())
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the native executable");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let result = child.wait_with_output().expect("wait for the native run");
    (
        result.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&result.stdout).into_owned(),
    )
}

/// Every corpus program matches across backends (net programs are in net_validation.rs).
#[test]
fn validation_corpus_agrees_on_every_backend() {
    let corpus = validation_dir();
    let cases = cases();
    let mut checked = 0;

    for case in cases {
        let dir = std::env::temp_dir().join(format!(
            "lagom_diff_{}_{}",
            case.name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("sandbox dir");
        for (file, content) in case.fixtures {
            std::fs::write(dir.join(file), content).expect("fixture");
        }
        let src = std::fs::read_to_string(corpus.join(format!("{}.lagom", case.name)))
            .expect("corpus source");

        let (interp_out, interp_code, interp_message) =
            run_interpreted_in(&src, script_lines(&case.stdin), &dir);
        let (dev_code, dev_out) = run_native_in(&src, case.name, true, &dir, &case.stdin);
        let (rel_code, rel_out) = run_native_in(&src, case.name, false, &dir, &case.stdin);

        // interpreter buffers `say` fragments and `--trace` adds newlines; compare newline-normalized text and exit code
        fn canonical(a: &str) -> String {
            a.chars().filter(|c| *c != '\n').collect()
        }
        let interp_bytes = interp_out.concat();
        assert!(
            canonical(&interp_bytes) == canonical(&dev_out) && canonical(&dev_out) == canonical(&rel_out),
            "{}: interpreter, native dev and native release must print the same.\n  interpreter: {:?}\n  native dev:  {:?}\n  native rel:  {:?}",
            case.name,
            interp_out,
            dev_out,
            rel_out
        );
        assert_eq!(
            interp_code, dev_code,
            "{}: exit codes must agree ({}). {}",
            case.name, interp_code, interp_message
        );
        assert_eq!(dev_code, rel_code, "{}: native dev vs release exit codes", case.name);
        checked += 1;
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!(
            "lagom_diff_{}_{}_bin{}",
            case.name,
            std::process::id(),
            if cfg!(windows) { ".exe" } else { "" }
        )));
    }
    assert!(checked == 9, "expected the 9-program corpus, found {checked}");
}

fn script_lines(stdin: &str) -> Vec<String> {
    let mut lines: Vec<String> = stdin.lines().map(|l| l.to_string()).collect();
    if stdin.is_empty() {
        lines.clear();
    }
    lines
}
