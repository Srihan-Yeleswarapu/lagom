// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom test`: run the file's `test` blocks on the interpreter.

use std::path::Path;

use super::args::{render_failure, source_path, CliError, CliResult};
use super::packages;

pub fn cmd_test(rest: &[String]) -> CliResult {
    let explicit = rest
        .iter()
        .any(|a| !a.starts_with('-') && Path::new(a).exists());
    if !explicit {
        let ctx = packages::context(Path::new("."));
        if ctx.is_virtual_workspace() {
            return Err(packages::workspace_error(&ctx));
        }
    }
    let path = source_path(rest)?;
    // `lagom test` sees the same merged program as `lagom run`/`build`: a package's dependencies declare functions the tests call.
    let src = packages::project_source(&path, explicit)?;
    // Fail fast on compile errors before any test runs.
    let fe = lagom_driver::frontend(&src).map_err(|e| render_failure(&path, &src, &e))?;
    let _ = fe;
    let results = lagom_driver::run_tests_interpreted(&src, None);
    if results.is_empty() {
        println!("no tests found — write one with:\n\ntest \"the name of what you are checking\"\n    check that 1 plus 1 is equal to 2");
        return Ok(());
    }
    let mut failed = 0;
    for t in &results {
        if t.passed {
            println!("PASS  {}", t.name);
        } else {
            failed += 1;
            println!("FAIL  {}", t.name);
            if let Some(msg) = &t.message {
                println!("      {msg}");
            }
            // The LOM failure report (26.5): a failing test explains itself, naming what the program was doing and where each value came from.
            if let Some(report) = &t.report {
                for line in report.lines() {
                    println!("      {line}");
                }
            }
        }
    }
    let passed = results.len() - failed;
    println!("\n{passed} passed, {failed} failed");
    if failed > 0 {
        Err(CliError::Message(String::new()))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_program(tag: &str, src: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "lagom_test_cmd_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("prog.lagom");
        std::fs::write(&p, src).unwrap();
        p
    }

    #[test]
    fn cmd_test_succeeds_when_all_tests_pass() {
        let p = temp_program(
            "pass",
            "test \"adds\"\n    check that 1 plus 1 is equal to 2\n\ntest \"multiplies\"\n    check that 2 times 3 is equal to 6\n",
        );
        assert!(cmd_test(&[p.to_str().unwrap().to_string()]).is_ok());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_test_fails_with_a_failed_test() {
        let p = temp_program(
            "fail",
            "test \"wrong\"\n    check that 1 is equal to 2\n",
        );
        match cmd_test(&[p.to_str().unwrap().to_string()]) {
            Err(CliError::Message(m)) => assert!(m.is_empty(), "the FAIL lines already printed: {m:?}"),
            other => panic!("a failing test must fail the command: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_test_with_no_tests_prints_hint_and_succeeds() {
        let p = temp_program("notests", "function f\n    returns number\n    gives back 1\n");
        assert!(cmd_test(&[p.to_str().unwrap().to_string()]).is_ok());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_test_reports_compile_errors_and_missing_files() {
        let broken = temp_program("broken", "test \"bad\"\n    check that nobody is equal to 1\n");
        match cmd_test(&[broken.to_str().unwrap().to_string()]) {
            Err(CliError::Compile(text)) => assert!(text.contains("ERROR on line 2"), "{text}"),
            other => panic!("{other:?}"),
        }
        let missing = broken.parent().unwrap().join("absent.lagom");
        match cmd_test(&[missing.to_str().unwrap().to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("no such file"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(broken.parent().unwrap());
    }
}
