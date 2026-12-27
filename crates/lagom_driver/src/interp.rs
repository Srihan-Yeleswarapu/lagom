// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The interpreter back end (tests; LOM failure reports).
//! It runs the program's script body or its `test` blocks on the MIR in dev mode, where the LOM probes are live and an unhandled failure produces the failure report.
//! It shares the front end with the native backend, so semantics cannot drift.
//!
//! Every entry point is a projection of one execution core (`run_full`), which front-ends the source, runs it once, and returns the host (output), the outcome, and the instrumented interpreter (the LOM ring).
//! The projections exist so each caller reads as its intent; none of them runs the program twice.

use crate::pipeline::{self, Frontend, FrontendError};
use lagom_mir;

/// The execution core.
/// Runs an already-front-ended program once and returns the host (buffered output), the run outcome, and the interpreter itself.
/// In dev mode the interpreter owns the LOM event ring (26.5's probes) and the entry frame's final named locals (26.4's REPL data).
/// Every other runner in this module is a projection of this one; none runs the program twice.
/// Callers that already front-ended (an entry check, a compile timer) hand the `Frontend` here instead of paying for it again.
pub fn run_fe(
    fe: Frontend,
    src: &str,
    stdin: Vec<String>,
    seed: Option<u64>,
) -> (lagom_interp::Host, lagom_interp::RunOutcome, lagom_interp::Interp) {
    run_fe_with_profile(fe, src, stdin, seed, false)
}

/// The profiled projection: the same one execution as [`run_fe`], with per-function inclusive timing enabled before the program starts.
/// Only `lagom profile` uses this; ordinary dev/debug runs pay no clock cost.
pub fn run_fe_profiled(
    fe: Frontend,
    src: &str,
    stdin: Vec<String>,
    seed: Option<u64>,
) -> (lagom_interp::Host, lagom_interp::RunOutcome, lagom_interp::Interp) {
    run_fe_with_profile(fe, src, stdin, seed, true)
}

fn run_fe_with_profile(
    fe: Frontend,
    src: &str,
    stdin: Vec<String>,
    seed: Option<u64>,
    profile: bool,
) -> (lagom_interp::Host, lagom_interp::RunOutcome, lagom_interp::Interp) {
    let mut fe = fe;
    let mut it = lagom_interp::Interp::dev(&mut fe.mir);
    it.set_profile(profile);
    it.host.stdin = stdin;
    if let Some(seed) = seed {
        it.host = lagom_interp::Host::with_seed(it.host.stdin.clone(), seed);
    }
    let outcome = it.run(&fe.mir, src);
    let host = std::mem::replace(&mut it.host, lagom_interp::Host::new(Vec::new()));
    (host, outcome, it)
}

/// One execution of the program from source: front end it, run it once on the core.
/// `Err` reports the front-end rejection for the caller to render.
pub fn run_full(
    src: &str,
    stdin: Vec<String>,
    seed: Option<u64>,
) -> Result<(lagom_interp::Host, lagom_interp::RunOutcome, lagom_interp::Interp), FrontendError>
{
    let fe = pipeline::frontend(src)?;
    Ok(run_fe(fe, src, stdin, seed))
}

/// Run the program's script body on the interpreter (the caller checked the source already; a front-end error here is a caller bug).
pub fn run_interpreted(
    src: &str,
    stdin: Vec<String>,
    seed: Option<u64>,
) -> (lagom_interp::Host, lagom_interp::RunOutcome) {
    let Ok((host, outcome, _)) = run_full(src, stdin, seed) else {
        panic!("front-end error reaching the interpreter")
    };
    (host, outcome)
}

/// The trace projection of one execution: the LOM event timeline (`--trace`'s step/value history; 26.5: what the program did, in order, with the values it bound), together with the run's output and outcome from that one execution.
/// Interpreter and native share the renderer through `lagom_mir`.
pub fn run_traced_fe(
    fe: Frontend,
    src: &str,
    stdin: Vec<String>,
    seed: Option<u64>,
) -> (
    lagom_mir::TraceReport,
    lagom_interp::Host,
    lagom_interp::RunOutcome,
) {
    let (host, outcome, it) = run_fe(fe, src, stdin, seed);
    let ring = it.ring().expect("dev interpreter carries the LOM ring");
    let ended = match &outcome {
        lagom_interp::RunOutcome::Completed => lagom_mir::TraceEnd::Completed,
        lagom_interp::RunOutcome::Failed { message, .. } => {
            lagom_mir::TraceEnd::Failed(message.clone())
        }
        lagom_interp::RunOutcome::Panicked { message, .. } => {
            lagom_mir::TraceEnd::Panicked(message.clone())
        }
    };
    (lagom_mir::trace_report(ring, &ended, src), host, outcome)
}

/// The trace timeline from source: the projection for a caller that wants just the post-mortem view (the tests, and anything without an entry/has_entry check to do first).
/// `None` when the front end rejects the source.
pub fn run_traced(src: &str, stdin: Vec<String>, seed: Option<u64>) -> Option<lagom_mir::TraceReport> {
    let fe = pipeline::frontend(src).ok()?;
    Some(run_traced_fe(fe, src, stdin, seed).0)
}

/// Whether the program needs stdin: the interpreter's host pre-reads stdin (it cannot interact mid-run), so reading it eagerly blocks on a terminal until EOF.
/// The CLI therefore asks this before running with `--trace`.
///
/// Known limitation, accepted for M0: this is a source-text heuristic.
/// The word `ask` anywhere (a comment, a string literal) counts.
/// A false positive only consumes piped or redirected input; a false negative would hang an interactive run, so the heuristic errs on the visible side.
pub fn needs_input(src: &str) -> bool {
    // The word `ask` (comments, strings, any word position), matching the documented heuristic.
    // This is not a substring test: `task` must not read stdin (14.2's `start a task` made the substring form hang every task program on the traced path).
    src.split(|c: char| !c.is_alphanumeric()).any(|w| w == "ask")
}

/// Per-function call counts from one dev run: `lagom profile`'s data (26.5's events, M2's teaching profiler).
/// A profiled run supplies its own exact counters, independent of the bounded ring's eviction; other dev runs fall back to the ring events.
/// The counts come from the run the caller just showed (pass the returned `Interp`), not from a second execution.
pub fn call_counts(
    it: &lagom_interp::Interp,
) -> Option<Vec<(String, u64)>> {
    if it.is_profiled() {
        return Some(it.function_calls().to_vec());
    }
    let ring = it.ring()?;
    let mut counts: Vec<(String, u64)> = Vec::new();
    for event in ring.events() {
        if let lagom_mir::LomEvent::FunctionEntry { function, .. } = event {
            match counts.iter_mut().find(|(n, _)| n == function) {
                Some((_, c)) => *c += 1,
                None => counts.push((function.clone(), 1)),
            }
        }
    }
    Some(counts)
}

/// Run every `test` block (S-12) on the interpreter, in declaration order.
pub fn run_tests_interpreted(src: &str, seed: Option<u64>) -> Vec<lagom_interp::TestOutcome> {
    let Ok(mut fe) = pipeline::frontend(src) else {
        panic!("front-end error reaching the interpreter")
    };
    let mut it = lagom_interp::Interp::dev(&mut fe.mir);
    if let Some(seed) = seed {
        it.host = lagom_interp::Host::with_seed(Vec::new(), seed);
    }
    it.run_tests(&fe.mir, src)
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    const DOUBLE_SRC: &str = "function double\n    takes number called n\n    returns a number\n    gives back n times 2\n\nsay double 3\nsay double 4\n";

    fn without_profile(src: &str, stdin: Vec<String>, seed: Option<u64>) -> (lagom_interp::Host, lagom_interp::RunOutcome, lagom_interp::Interp) {
        let fe = pipeline::frontend(src).expect("frontend");
        run_fe(fe, src, stdin, seed)
    }

    #[test]
    fn run_full_reports_parse_errors() {
        let err = run_full("say 'hi'\n", Vec::new(), None).err().expect("expected error");
        assert!(matches!(err, FrontendError::Diagnostics(_)), "{err:?}");
    }

    #[test]
    fn run_full_reports_checker_errors() {
        let err = run_full("say mystery\n", Vec::new(), None).err().expect("expected error");
        let FrontendError::Diagnostics(ds) = err else { panic!("expected diagnostics") };
        assert_eq!(ds[0].code, "E0344");
    }

    #[test]
    fn run_full_collects_output_and_completes() {
        let (host, outcome, _) = run_full("say 1\nsay 2\n", Vec::new(), None).expect("run");
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["1", "2"]);
    }

    #[test]
    fn run_interpreted_returns_stdout_and_outcome() {
        let (host, outcome) = run_interpreted(DOUBLE_SRC, Vec::new(), None);
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["6", "8"]);
    }

    #[test]
    fn run_interpreted_feeds_stdin_answers_to_ask() {
        let src = "make answer equal to ask \"your name?\"\nsay answer\n";
        let (host, outcome) = run_interpreted(src, vec!["bo".to_string()], None);
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["your name?", "bo"]);
    }

    #[test]
    fn run_interpreted_reports_missing_input() {
        let src = "make answer equal to ask \"your name?\"\nsay answer\n";
        let (_, outcome) = run_interpreted(src, Vec::new(), None);
        match outcome {
            lagom_interp::RunOutcome::Panicked { message, .. } => {
                assert!(message.contains("end of input"), "{message}");
            }
            other => panic!("expected a panic, got {other:?}"),
        }
    }

    #[test]
    fn run_interpreted_seed_is_deterministic_and_seed_sensitive() {
        let src = "say random from 1 to 1000000\n";
        let a = run_interpreted(src, Vec::new(), Some(42)).0.stdout;
        let b = run_interpreted(src, Vec::new(), Some(42)).0.stdout;
        let c = run_interpreted(src, Vec::new(), Some(44)).0.stdout;
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn run_fe_returns_a_dev_interp_with_a_ring() {
        let (host, outcome, it) = without_profile("say 3\n", Vec::new(), None);
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["3"]);
        assert!(it.ring().is_some(), "dev runs carry the LOM ring");
        assert!(!it.is_profiled());
        assert!(it.function_calls().is_empty(), "no profile unless asked");
    }

    #[test]
    fn run_fe_preserves_stdin_when_a_seed_is_given() {
        let src = "make answer equal to ask \"name?\"\nsay \"hi {answer}\"\n";
        let (host, outcome, _) = without_profile(src, vec!["bo".to_string()], Some(7));
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["name?", "hi bo"]);
    }

    #[test]
    fn run_fe_profiled_enables_counters_and_times() {
        let fe = pipeline::frontend(DOUBLE_SRC).expect("frontend");
        let (host, outcome, it) = run_fe_profiled(fe, DOUBLE_SRC, Vec::new(), None);
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["6", "8"], "profiling must not change output");
        assert!(it.is_profiled());
        let double_calls = it
            .function_calls()
            .iter()
            .find(|(name, _)| name == "double")
            .map(|(_, n)| *n)
            .unwrap_or(0);
        assert_eq!(double_calls, 2, "calls: {:?}", it.function_calls());
        assert!(
            it.function_times().iter().any(|t| t.function == "double" && t.runs == 2),
            "times: {:?}",
            it.function_times()
        );
    }

    #[test]
    fn run_fe_profiled_and_run_fe_produce_identical_output() {
        let fe = pipeline::frontend(DOUBLE_SRC).expect("frontend");
        let (plain_host, plain_outcome, _) = run_fe(fe, DOUBLE_SRC, Vec::new(), None);
        let fe = pipeline::frontend(DOUBLE_SRC).expect("frontend");
        let (prof_host, prof_outcome, _) = run_fe_profiled(fe, DOUBLE_SRC, Vec::new(), None);
        assert_eq!(plain_host.stdout, prof_host.stdout);
        assert_eq!(plain_outcome, prof_outcome);
    }

    #[test]
    fn call_counts_use_the_ring_for_an_ordinary_dev_run() {
        let (_, _, it) = without_profile(DOUBLE_SRC, Vec::new(), None);
        let counts = call_counts(&it).expect("dev ring");
        let get = |name: &str| counts.iter().find(|(n, _)| n == name).map(|(_, c)| *c).unwrap_or(0);
        assert_eq!(get("double"), 2, "{counts:?}");
    }

    #[test]
    fn call_counts_use_exact_counters_for_a_profiled_run() {
        let fe = pipeline::frontend(DOUBLE_SRC).expect("frontend");
        let (_, _, it) = run_fe_profiled(fe, DOUBLE_SRC, Vec::new(), None);
        let counts = call_counts(&it).expect("profiled counters");
        assert_eq!(counts, it.function_calls().to_vec());
        assert!(counts.iter().any(|(n, c)| n == "double" && *c == 2), "{counts:?}");
    }

    #[test]
    fn call_counts_are_absent_for_a_release_run() {
        let mut fe = pipeline::frontend("say 1\n").expect("frontend");
        let mut it = lagom_interp::Interp::release(&mut fe.mir);
        it.run(&fe.mir, "say 1\n");
        assert!(it.ring().is_none());
        assert!(!it.is_profiled());
        assert!(call_counts(&it).is_none());
    }

    #[test]
    fn needs_input_matches_the_word_ask_only() {
        assert!(needs_input("make name equal to ask \"who?\"\n"));
        assert!(needs_input("ask \"who?\"\n"));
        assert!(needs_input("say \"ask\"\n"), "the documented heuristic counts ask inside strings");
        assert!(needs_input("# ask a question\n"));
        assert!(needs_input("make a equal to 1 ask\n"));
        assert!(!needs_input("say \"hello\"\n"));
        assert!(!needs_input("start a task\n    say \"task\"\nwait for all tasks\n"));
        assert!(!needs_input("make masked equal to 1\n"));
        assert!(!needs_input("make basks equal to 1\n"));
        assert!(!needs_input("make Ask equal to 1\n"), "the heuristic matches lowercase ask");
    }

    #[test]
    fn run_traced_fe_completed_report_has_bindings_and_end() {
        let src = "make score equal to 5\nsay score\n";
        let fe = pipeline::frontend(src).expect("frontend");
        let (report, host, outcome) = run_traced_fe(fe, src, Vec::new(), None);
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["5"]);
        assert_eq!(report.ended, "the run completed.");
        let rendered = format!("{report}");
        assert!(rendered.contains("bound `score` = 5 (line 1)"), "{rendered}");
        assert!(rendered.trim_end().ends_with("end: the run completed."), "{rendered}");
    }

    #[test]
    fn run_traced_fe_reports_function_calls_and_returns() {
        let fe = pipeline::frontend(DOUBLE_SRC).expect("frontend");
        let (report, _, outcome) = run_traced_fe(fe, DOUBLE_SRC, Vec::new(), None);
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        let rendered = format!("{report}");
        assert!(rendered.contains("call double (`n` = 3)"), "{rendered}");
        assert!(rendered.contains("`double` returned 6"), "{rendered}");
        // Two calls, each with entry and exit steps.
        assert_eq!(rendered.matches("call double").count(), 2, "{rendered}");
        assert_eq!(rendered.matches("`double` returned").count(), 2, "{rendered}");
    }

    #[test]
    fn run_traced_fe_reports_a_panic_as_the_end() {
        let src = "make xs equal to a list of 1\nsay xs at 5\n";
        let fe = pipeline::frontend(src).expect("frontend");
        let (report, _, outcome) = run_traced_fe(fe, src, Vec::new(), None);
        assert!(matches!(outcome, lagom_interp::RunOutcome::Panicked { .. }), "{outcome:?}");
        assert!(report.ended.starts_with("a panic:"), "{}", report.ended);
        assert!(report.ended.contains("past the end"), "{}", report.ended);
        let rendered = format!("{report}");
        assert!(rendered.contains("bound `xs` = [1] (line 1)"), "{rendered}");
    }

    #[test]
    fn run_traced_fe_reports_an_unhandled_failure_as_the_end() {
        let src = "start a task\n    fail with \"boom\"\nwait for all tasks\n";
        let fe = pipeline::frontend(src).expect("frontend");
        let (report, _, outcome) = run_traced_fe(fe, src, Vec::new(), None);
        match &outcome {
            lagom_interp::RunOutcome::Failed { message, .. } => assert_eq!(message, "boom"),
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(report.ended, "an unhandled failure: boom");
        let rendered = format!("{report}");
        assert!(rendered.contains("started a task"), "{rendered}");
        assert!(rendered.contains("failure: boom"), "{rendered}");
        assert!(rendered.contains("end: an unhandled failure: boom"), "{rendered}");
    }

    #[test]
    fn run_traced_fe_feeds_stdin_and_matches_plain_output() {
        let src = "make name equal to ask \"who?\"\nsay name\n";
        let (plain_host, _, _) = without_profile(src, vec!["ada".to_string()], None);
        let fe = pipeline::frontend(src).expect("frontend");
        let (report, host, outcome) = run_traced_fe(fe, src, vec!["ada".to_string()], None);
        assert_eq!(outcome, lagom_interp::RunOutcome::Completed);
        assert_eq!(host.stdout, plain_host.stdout);
        assert_eq!(host.stdout, vec!["who?", "ada"]);
        assert!(format!("{report}").contains("bound `name` = ada"), "{report}");
    }

    #[test]
    fn run_traced_returns_none_on_front_end_error() {
        assert!(run_traced("say 'hi'\n", Vec::new(), None).is_none());
        assert!(run_traced("say mystery\n", Vec::new(), None).is_none());
    }

    #[test]
    fn run_traced_returns_a_report_for_valid_source() {
        let report = run_traced("make x equal to 1\n", Vec::new(), None).expect("trace");
        assert_eq!(report.ended, "the run completed.");
        let rendered = format!("{report}");
        assert!(rendered.contains("bound `x` = 1"), "{rendered}");
    }

    #[test]
    fn run_tests_interpreted_returns_tests_in_declaration_order() {
        let src = "test \"passes\"\n    check that 1 is equal to 1\ntest \"fails\"\n    check that 1 is equal to 2\n";
        let results = run_tests_interpreted(src, None);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].name, "passes");
        assert!(results[0].passed);
        assert!(results[0].message.is_none());
        assert!(!results[1].passed);
        let msg = results[1].message.as_deref().expect("failure message");
        assert!(msg.contains("check failed"), "{msg}");
        assert!(results[1].report.is_some(), "failed tests carry the dev report");
    }

    #[test]
    fn run_tests_interpreted_empty_program_yields_no_results() {
        assert!(run_tests_interpreted("say 1\n", None).is_empty());
    }

    #[test]
    fn run_tests_interpreted_is_deterministic_with_a_seed() {
        let src = "test \"rolls\"\n    make a equal to random from 1 to 1000000\n    make b equal to random from 1 to 1000000\n    check that a is equal to b\n";
        let a = run_tests_interpreted(src, Some(9));
        let b = run_tests_interpreted(src, Some(9));
        assert_eq!(a, b);
        assert_eq!(a.len(), 1);
    }
}
