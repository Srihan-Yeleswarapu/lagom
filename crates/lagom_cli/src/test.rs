// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom test` — run the file's `test` blocks on the interpreter.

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
    // `lagom test` sees the same merged program as `lagom run`/`build`:
    // a package's dependencies declare functions the tests call.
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
            // The LOM failure report (26.5): a failing test explains itself —
            // what the program was doing, where each value came from.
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
