// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The `lagom` CLI (M0), shipped as one binary like Go's toolchain (00 §26.1).
//!
//! `main.rs` is dispatch only: arg parsing, the command table, and the exit-code mapping.
//! Every command lives in its own module with one `cmd_*` entry point.
//! `help` owns the usage text and version line; `words` owns its flag handling.
//! Shared plumbing (the error type, the source-file convention, stdin, failure rendering) lives in `args`.
//! `doc|play|add| profile` are M1+ (doc 09/10); unknown commands say so and point at the command list.

mod args;
mod bench;
mod check;
mod doc_cmd;
mod explain;
mod explain_cmd;
mod fmt;
mod fmt_cmd;
mod fuzz;
mod bind;
mod dap;
mod debug;
mod teaching;
mod audit;
mod help;
mod license;
mod lsp;
mod new;
mod packages;
mod play;
mod profile;
mod registry;
mod run;
mod template;
mod test;
mod uninstall;
mod words;

use std::process::ExitCode;

use args::CliError;
use help::usage;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Message(msg)) => {
            eprintln!("{msg}");
            ExitCode::from(1)
        }
        Err(CliError::Compile(msg)) => {
            eprint!("{msg}");
            ExitCode::from(1)
        }
        // The user's toolchain or environment failed, not the compiler.
        // Say so plainly and exit 1.
        Err(CliError::Tool(msg)) => {
            eprintln!("{msg}");
            ExitCode::from(1)
        }
        // Native exit codes propagate (unhandled failure = 1, panic = 101).
        Err(CliError::Exit(code)) => ExitCode::from(code),
    }
}

fn dispatch(args: &[String]) -> Result<(), CliError> {
    let Some(cmd) = args.first() else {
        return Err(CliError::Message(usage()));
    };
    let rest = &args[1..];
    match cmd.as_str() {
        "run" => run::cmd_run(rest),
        "play" => play::cmd_play(rest),
        "doc" => doc_cmd::cmd_doc(rest),
        "add" => packages::cmd_add(rest),
        "remove" => packages::cmd_remove(rest),
        "publish" => registry::cmd_publish(rest),
        "profile" => profile::cmd_profile(rest),
        "bench" => bench::cmd_bench(rest),
        "fuzz" => fuzz::cmd_fuzz(rest),
        "bind" => bind::cmd_bind(rest),
        "debug" => debug::cmd_debug(rest),
        "audit" => audit::cmd_audit(rest),
        "build" => run::cmd_build(rest),
        "test" => test::cmd_test(rest),
        "check" => check::cmd_check(rest),
        "fmt" => fmt_cmd::cmd_fmt(rest),
        "new" => new::cmd_new(rest),
        "words" => words::cmd_words(rest),
        "lsp" => lsp::cmd_lsp(rest),
        "uninstall" => uninstall::cmd_uninstall(rest),
        "explain" => explain_cmd::cmd_explain(rest),
        "version" | "--version" | "-V" => help::cmd_version(),
        "license" => license::cmd_license(),
        "help" | "--help" | "-h" => help::cmd_help(),
        other => Err(CliError::Message(format!(
            "unknown command `{other}`.\n\n{}",
            usage()
        ))),
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn quiet(args: Vec<String>) -> Result<(), CliError> {
        // Commands print to stdout in tests; capture is not needed for correctness.
        catch_unwind(AssertUnwindSafe(|| dispatch(&args))).expect("dispatch must not panic")
    }

    #[test]
    fn bare_invocation_prints_usage_as_an_error() {
        match quiet(args(&[])).unwrap_err() {
            CliError::Message(m) => {
                assert!(m.starts_with("usage: lagom"), "{m}");
                assert!(m.contains("commands:"), "{m}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unknown_commands_name_themselves_and_show_usage() {
        match quiet(args(&["frobnicate"])).unwrap_err() {
            CliError::Message(m) => {
                assert!(m.contains("unknown command `frobnicate`"), "{m}");
                assert!(m.contains("usage: lagom"), "{m}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn help_version_and_license_aliases_succeed() {
        for invocation in [
            vec!["help"],
            vec!["--help"],
            vec!["-h"],
            vec!["version"],
            vec!["--version"],
            vec!["-V"],
            vec!["license"],
            vec!["words"],
            vec!["words", "--types"],
            vec!["explain"],
            vec!["explain", "E0344"],
            vec!["explain", "R001"],
            vec!["bind", "--help"],
            vec!["bench", "--help"],
            vec!["fuzz", "--help"],
            vec!["audit", "--help"],
            vec!["publish", "--help"],
        ] {
            assert!(quiet(args(&invocation)).is_ok(), "{invocation:?} should succeed");
        }
    }

    #[test]
    fn explain_unknown_and_missing_arguments_fail_cleanly() {
        match quiet(args(&["explain", "ZZZ999"])).unwrap_err() {
            CliError::Message(m) => {
                assert!(m.contains("no write-up for `ZZZ999`"), "{m}");
                assert!(m.contains("Known codes"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        match quiet(args(&["new"])).unwrap_err() {
            CliError::Message(m) => assert!(m.contains("usage: lagom new <name>"), "{m}"),
            other => panic!("{other:?}"),
        }
        match quiet(args(&["check", "/definitely/not/here.lagom"])).unwrap_err() {
            CliError::Message(m) => assert!(m.contains("no such file"), "{m}"),
            other => panic!("{other:?}"),
        }
    }
}
