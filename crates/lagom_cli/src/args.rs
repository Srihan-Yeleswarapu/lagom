// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Shared CLI infrastructure: the error type every command returns, the source-file argument convention, flag reading, stdin capture, and the one place a front-end failure becomes user output.

use std::path::{Path, PathBuf};

use lagom_driver::{render_diagnostics_in, Verbosity, FrontendError};

/// A command's failure, and how `main` turns it into an exit code.
#[derive(Debug)]
pub enum CliError {
    /// A plain CLI-level problem (usage, missing files).
    Message(String),
    /// A compilation that stopped before code could run; the payload is the rendered diagnostics.
    Compile(String),
    /// A toolchain or environment failure (missing runtime, rustc, output path).
    /// This is the user's setup, not a compiler bug.
    Tool(String),
    /// Propagate the child program's exit code.
    Exit(u8),
}

pub type CliResult = Result<(), CliError>;

/// The file a command operates on: the argument, or `main.lagom` in the project directory the command is run from (33.1's `lagom new quiz && lagom run` flow).
pub fn source_path(rest: &[String]) -> Result<PathBuf, CliError> {
    // Flags (`--trace`, `--release`, `-o out`, …) never name the source.
    let mut args = rest.iter();
    let mut path = None;
    while let Some(a) = args.next() {
        if a == "-o" || a == "--target" {
            let _ = args.next();
        } else if !a.starts_with('-') {
            path = Some(PathBuf::from(a));
            break;
        }
    }
    let path = path.unwrap_or_else(|| PathBuf::from("main.lagom"));
    if !path.exists() {
        return Err(CliError::Message(format!(
            "no such file: {} — pass a .lagom file, or run from a project directory (try `lagom new <name>`).",
            path.display()
        )));
    }
    Ok(path)
}

pub fn read_source(path: &Path) -> Result<String, CliError> {
    std::fs::read_to_string(path)
        .map_err(|e| CliError::Message(format!("reading {}: {e}", path.display())))
}

/// Render a front-end failure the student way (26.2), with the file named.
pub fn render_failure(path: &Path, src: &str, e: &FrontendError) -> CliError {
    match e {
        FrontendError::Diagnostics(diags) => {
            let mode = diagnostics_mode(&rest_flags());
            CliError::Compile(render_diagnostics_in(
                &path.display().to_string(),
                src,
                diags,
                mode,
            ))
        }
        FrontendError::Internal { stage, message } => CliError::Message(format!(
            "internal compiler error in {stage}: {message}\nThis is a compiler bug, not your fault — please report it."
        )),
        FrontendError::Tool(message) => CliError::Tool(message.clone()),
    }
}

/// The diagnostics verbosity mode for this invocation (00 §26.2, docs/14 G-23).
/// A `--student`/`--normal`/`--expert` flag wins.
/// Otherwise the project's `Lagom.toml` `diagnostics = "…"` line sets it, and the default is student (what new projects get).
/// Unknown spellings fall back to student too: a config typo must not hide the fix/concept footers from a learner.
pub fn diagnostics_mode(rest: &[String]) -> Verbosity {
    for flag in ["--student", "--normal", "--expert"] {
        if rest.iter().any(|a| a == flag) {
            return Verbosity::parse(flag.trim_start_matches('-')).unwrap_or(Verbosity::Student);
        }
    }
    Verbosity::parse(&project_diagnostics_setting().unwrap_or_default())
        .unwrap_or(Verbosity::Student)
}

/// The raw command tail for `diagnostics_mode` (the CLI passes `rest` through everywhere else; `render_failure` is reached from many sites).
fn rest_flags() -> Vec<String> {
    std::env::args().skip(2).collect()
}

/// `diagnostics = "mode"` from `Lagom.toml` in the working directory.
fn project_diagnostics_setting() -> Option<String> {
    let text = std::fs::read_to_string("Lagom.toml").ok()?;
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("diagnostics") {
            let value = value.trim_start();
            let value = value.strip_prefix('=').map(str::trim_start).unwrap_or(value);
            let value = value.trim_matches('"').trim();
            return Some(value.to_string());
        }
    }
    None
}

/// `--release` and friends: simple boolean flags.
pub fn has_flag(rest: &[String], name: &str) -> bool {
    rest.iter().any(|a| a == name)
}

/// Lines from stdin, for the interpreter backend (`--trace`, tests).
pub fn read_stdin_lines() -> Vec<String> {
    use std::io::BufRead;
    let mut out = Vec::new();
    for line in std::io::stdin().lock().lines() {
        match line {
            Ok(l) => out.push(l),
            Err(_) => break,
        }
    }
    out
}

/// Print an interpreter RunOutcome the student way: the message, and on unhandled failures the LOM failure report (26.5.2).
pub fn report_outcome(outcome: lagom_interp::RunOutcome) -> CliResult {
    match outcome {
        lagom_interp::RunOutcome::Completed => Ok(()),
        lagom_interp::RunOutcome::Failed { message, report } => {
            eprintln!("{message}");
            if let Some(report) = report {
                eprintln!("\n{report}");
            }
            Err(CliError::Exit(1))
        }
        lagom_interp::RunOutcome::Panicked { message, report } => {
            eprintln!("{message}");
            if let Some(report) = report {
                eprintln!("\n{report}");
            }
            Err(CliError::Exit(101))
        }
    }
}

#[cfg(test)]
mod args_coverage {
    use super::*;
    use lagom_diagnostics::{Diagnostic, Severity, Span};

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn temp_program(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lagom_args_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let p = dir.join("prog.lagom");
        std::fs::write(&p, "say \"hi\"\n").expect("write program");
        p
    }

    #[test]
    fn has_flag_matches_only_the_exact_flag() {
        let list = args(&["--release", "--trace", "file.lagom"]);
        assert!(has_flag(&list, "--release"));
        assert!(has_flag(&list, "--trace"));
        assert!(!has_flag(&list, "--rel"));
        assert!(!has_flag(&list, "release"));
        assert!(!has_flag(&list, "--pdb"));
        assert!(!has_flag(&[], "--release"));
    }

    #[test]
    fn source_path_finds_the_positional_file_and_skips_flag_values() {
        let p = temp_program("skipflags");
        let text = p.to_str().unwrap();
        let found = source_path(&args(&["-o", "out", text])).expect("path after -o value");
        assert_eq!(found, p);
        let found = source_path(&args(&["--target", "x86_64-unknown-linux-gnu", text]))
            .expect("path after --target value");
        assert_eq!(found, p);
        let found = source_path(&args(&["--release", "--trace", text])).expect("path after flags");
        assert_eq!(found, p);
        let found = source_path(&args(&[text, "--release"])).expect("path before flags");
        assert_eq!(found, p);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn source_path_reports_a_missing_file_with_a_hint() {
        let missing = std::env::temp_dir().join("definitely_missing_lagom_source_12345.lagom");
        let err = source_path(&args(&[missing.to_str().unwrap()])).unwrap_err();
        match err {
            CliError::Message(m) => {
                assert!(m.contains("no such file"), "{m}");
                assert!(m.contains("lagom new"), "{m}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn source_path_defaults_to_main_lagom_and_reports_when_absent() {
        // The test process runs from crates/lagom_cli, which has no main.lagom.
        if Path::new("main.lagom").exists() {
            return;
        }
        let err = source_path(&[]).unwrap_err();
        match err {
            CliError::Message(m) => assert!(m.contains("main.lagom"), "{m}"),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn read_source_returns_text_or_a_reading_message() {
        let p = temp_program("read");
        assert_eq!(read_source(&p).unwrap(), "say \"hi\"\n");
        let missing = p.parent().unwrap().join("absent.lagom");
        match read_source(&missing).unwrap_err() {
            CliError::Message(m) => assert!(m.starts_with("reading ") && m.contains("absent.lagom"), "{m}"),
            other => panic!("unexpected error: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn diagnostics_mode_reads_the_flags_with_student_first_precedence() {
        assert_eq!(diagnostics_mode(&args(&["--normal"])), Verbosity::Normal);
        assert_eq!(diagnostics_mode(&args(&["--expert"])), Verbosity::Expert);
        assert_eq!(diagnostics_mode(&args(&["--student"])), Verbosity::Student);
        // The loop checks student, then normal, then expert: a mixed invocation is student.
        assert_eq!(
            diagnostics_mode(&args(&["--expert", "--student"])),
            Verbosity::Student
        );
        assert_eq!(
            diagnostics_mode(&args(&["--expert", "--normal"])),
            Verbosity::Normal
        );
        // Unknown flags fall through to the (absent) project setting, then student.
        if !Path::new("Lagom.toml").exists() {
            assert_eq!(diagnostics_mode(&args(&["--unknown"])), Verbosity::Student);
            assert_eq!(diagnostics_mode(&[]), Verbosity::Student);
        }
    }

    #[test]
    fn render_failure_handles_diagnostics_internal_and_tool_errors() {
        let mut d = Diagnostic::error("E0104", "something broke", Span::new(0, 3));
        d.severity = Severity::Error;
        let err = render_failure(
            Path::new("t.lagom"),
            "abc\n",
            &FrontendError::Diagnostics(vec![d]),
        );
        match err {
            CliError::Compile(text) => {
                assert!(text.contains("ERROR on line 1"), "{text}");
                assert!(text.contains("something broke"), "{text}");
            }
            other => panic!("expected Compile, got {other:?}"),
        }
        let err = render_failure(
            Path::new("t.lagom"),
            "",
            &FrontendError::Internal {
                stage: "MIR verify",
                message: "bad block".into(),
            },
        );
        match err {
            CliError::Message(m) => {
                assert!(m.contains("internal compiler error in MIR verify: bad block"), "{m}");
                assert!(m.contains("compiler bug"), "{m}");
            }
            other => panic!("expected Message, got {other:?}"),
        }
        match render_failure(
            Path::new("t.lagom"),
            "",
            &FrontendError::Tool("no rustc".into()),
        ) {
            CliError::Tool(m) => assert_eq!(m, "no rustc"),
            other => panic!("expected Tool, got {other:?}"),
        }
    }

    #[test]
    fn report_outcome_maps_each_outcome_to_its_exit_code() {
        assert!(report_outcome(lagom_interp::RunOutcome::Completed).is_ok());
        match report_outcome(lagom_interp::RunOutcome::Failed {
            message: "boom".into(),
            report: None,
        }) {
            Err(CliError::Exit(1)) => {}
            other => panic!("failed must exit 1, got {other:?}"),
        }
        match report_outcome(lagom_interp::RunOutcome::Panicked {
            message: "trap".into(),
            report: Some("details".into()),
        }) {
            Err(CliError::Exit(101)) => {}
            other => panic!("panic must exit 101, got {other:?}"),
        }
    }
}
