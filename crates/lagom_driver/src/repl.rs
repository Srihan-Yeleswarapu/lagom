// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The `lagom play` session engine (00 §26.4, doc 09 §18): incremental evaluation over the interpreter backend.
//! It reuses the one evaluator.
//!
//! Design points, each pinned by a test:
//! - One session, many statements. The session accumulates the accepted source so far, and every new statement is recompiled with the session's declarations (functions, structures, kinds, aliases) so later lines can call earlier functions, the way a student uses a REPL.
//! - Teaching mode: after each accepted statement, its new bindings are reported with their types (`score is a number = 5`), and a `say` statement's output is echoed. Types come from the MIR locals of the entry frame and values from the run, from one source of truth.
//! - Deterministic replay: the session carries a fixed seed, so re-running the accepted history is byte-identical (26.5's story, session-scoped).
//! - Errors never kill the session: a rejected statement renders as student diagnostics and the previous session state persists (the student edits and retries, the classic playground loop). The `#history` view records the attempt as rejected, so the session's story, attempts included, is the one the student lived.
//! - `#history` is the step/value view (doc 09 §18): every submission, what it bound (`name is a T = value`), what it printed, and a marked rejection per failed attempt, rendered by the session engine with the same strings the live echo printed (one renderer).

use crate::pipeline::{frontend, render_diagnostics_in, FrontendError};
use crate::run_full;
use lagom_diagnostics::Verbosity;
use lagom_sema::Type;

/// One statement's result.
#[derive(Debug, Clone, PartialEq)]
pub enum StepOutcome {
    /// Accepted: the teaching echo (per-binding `name is a T = value`) plus any `say` output the statement produced, in order.
    Accepted { echo: Vec<String>, output: Vec<String> },
    /// Rejected: the rendered student diagnostics.
    /// The session is unchanged.
    Rejected { rendered: String },
}

/// One entry in the session's step/value history: what was submitted and what came of it.
/// Accepted steps keep the exact teaching strings the live REPL printed (one renderer); rejected steps keep a one-line summary of the rendered diagnostics, so a mistake is recognizable without reprinting the whole page.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryStep {
    pub statement: String,
    pub outcome: HistoryOutcome,
}

/// What came of one submitted statement.
#[derive(Debug, Clone, PartialEq)]
pub enum HistoryOutcome {
    /// The teaching echo and the `say` output, verbatim from the live step.
    Accepted { echo: Vec<String>, output: Vec<String> },
    /// The first message line of the rendered diagnostics.
    Rejected { summary: String },
}

/// A `lagom play` session: the accepted source so far plus the seed.
pub struct Session {
    accepted: String,
    seed: u64,
    /// Every submit in order, accepted and rejected, for `#history`.
    history: Vec<HistoryStep>,
}

impl Session {
    /// A fresh session with an explicit seed (replay-deterministic).
    pub fn with_seed(seed: u64) -> Session {
        Session { accepted: String::new(), seed, history: Vec::new() }
    }

    /// The accepted source so far (the replayable history).
    pub fn accepted(&self) -> &str {
        &self.accepted
    }

    /// Submit one statement (or declaration, or indented block).
    /// On success the text joins the session and the outcome carries the teaching echo and output; on failure the session is unchanged and the rendered diagnostics come back.
    pub fn submit(&mut self, statement: &str) -> StepOutcome {
        let mut candidate = String::with_capacity(self.accepted.len() + statement.len() + 2);
        candidate.push_str(&self.accepted);
        candidate.push_str(statement);
        if !candidate.ends_with('\n') {
            candidate.push('\n');
        }
        // The BEFORE set comes from the accepted history only.
        // The candidate already contains the new statement, so diffing against it would swallow the echo.
        let names_before = self.binding_names_hist();
        match run_full(&candidate, Vec::new(), Some(self.seed)) {
            Ok((host, outcome, interp)) => match outcome {
                lagom_interp::RunOutcome::Completed => {
                    // The teaching echo: the statement's NEW bindings (name is a T = value), in declaration order.
                    // `say` output is echoed separately, so a `make` line teaches its type and a `say` line shows its value.
                    let mut echo = Vec::new();
                    for (name, ty, printed) in interp.entry_scope() {
                        if !names_before.contains(name) {
                            echo.push(format!("{name} is a {} = {}", type_word(ty), printed));
                        }
                    }
                    let _ = host;
                    self.accepted.push_str(statement);
                    if !self.accepted.ends_with('\n') {
                        self.accepted.push('\n');
                    }
                    self.history.push(HistoryStep {
                        statement: statement.to_string(),
                        outcome: HistoryOutcome::Accepted {
                            echo: echo.clone(),
                            output: host.stdout.clone(),
                        },
                    });
                    StepOutcome::Accepted { echo, output: host.stdout }
                }
                other => {
                    let (message, report) = match other {
                        lagom_interp::RunOutcome::Failed { message, report } => (message, report),
                        lagom_interp::RunOutcome::Panicked { message, report } => (message, report),
                        lagom_interp::RunOutcome::Completed => unreachable!(),
                    };
                    let rendered = render_runtime_failure(&message, &report);
                    self.history.push(HistoryStep {
                        statement: statement.to_string(),
                        outcome: HistoryOutcome::Rejected { summary: first_line(&rendered) },
                    });
                    StepOutcome::Rejected { rendered }
                }
            },
            Err(e) => {
                let rendered = render_rejection(&candidate, &e);
                self.history.push(HistoryStep {
                    statement: statement.to_string(),
                    outcome: HistoryOutcome::Rejected { summary: first_line(&rendered) },
                });
                StepOutcome::Rejected { rendered }
            }
        }
    }

    /// The session as a step/value history (doc 09 §18): what was submitted, what it bound (`name is a T = value`, the teaching view), what it printed, and which submissions were rejected.
    /// One renderer: the accepted steps show the exact strings the live REPL echoed.
    pub fn history(&self) -> Vec<HistoryStep> {
        self.history.clone()
    }

    /// The rendered `#history` page: numbered steps over the session's life, rejected ones marked.
    /// Empty when nothing was submitted yet.
    pub fn render_history(&self) -> String {
        if self.history.is_empty() {
            return "(nothing yet)\n".to_string();
        }
        let mut out = String::new();
        for (i, step) in self.history.iter().enumerate() {
            let n = i + 1;
            match &step.outcome {
                HistoryOutcome::Accepted { echo, output } => {
                    out.push_str(&format!("{n:>3}. {}", indent_body(&step.statement, n)));
                    for l in output {
                        out.push_str(&format!("      | {l}\n"));
                    }
                    for l in echo {
                        out.push_str(&format!("      | {l}\n"));
                    }
                }
                HistoryOutcome::Rejected { summary } => {
                    out.push_str(&format!("{n:>3}. × {} — REJECTED: {summary}\n", step.statement.trim_end()));
                }
            }
        }
        out
    }

    /// Replay the accepted history from scratch with the session's seed: the output must be identical to the live run (determinism, 26.5).
    /// Returns the `say` output of the whole session, in order.
    pub fn replay(&self) -> Vec<String> {
        match run_full(&self.accepted, Vec::new(), Some(self.seed)) {
            Ok((host, lagom_interp::RunOutcome::Completed, _)) => host.stdout,
            _ => Vec::new(),
        }
    }

/// The named bindings the accepted history's entry frame declares, the BEFORE set for the echo diff.
    fn binding_names_hist(&self) -> Vec<String> {
        let fe = match frontend(&self.accepted) {
            Ok(fe) => fe,
            Err(_) => return Vec::new(),
        };
        entry_names(&fe.mir)
    }
}

/// The most informative single line of a rendered diagnostics page: the summary a history entry keeps (the full page was already shown live).
/// The `ERROR on line N` header is skipped: the message below it names the cause.
fn first_line(rendered: &str) -> String {
    let lines: Vec<&str> = rendered.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines
        .iter()
        .find(|l| !l.starts_with("ERROR on line"))
        .or(lines.first())
        .map(|l| (*l).to_string())
        .unwrap_or_else(|| "error".to_string())
}

/// A multi-line statement indented under its history number.
fn indent_body(statement: &str, n: usize) -> String {
    let pad = " ".repeat(n.to_string().len() + 4);
    let mut lines = statement.lines();
    let first = lines.next().unwrap_or("").to_string();
    let mut out = format!("{first}\n");
    for l in lines {
        out.push_str(&format!("{pad}{l}\n"));
    }
    out
}

/// The entry function's named locals (no `%temp`).
fn entry_names(mir: &lagom_mir::MirProgram) -> Vec<String> {
    mir.items
        .iter()
        .filter_map(|i| match i {
            lagom_mir::MirItem::Main(f) if f.is_entry => Some(
                f.locals
                    .iter()
                    .filter(|l| !l.name.starts_with('%'))
                    .map(|l| l.name.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .next()
        .unwrap_or_default()
}

/// The student word for a type (7.10's display) with its article stripped when the echo already supplies one: `score is a number`, but `xs is a list of number`, so the echo never says `is a a list of …`.
fn type_word(t: &Type) -> String {
    let d = t.display();
    match d.strip_prefix("a ") {
        Some(rest) => rest.to_string(),
        None => d,
    }
}

fn render_rejection(candidate: &str, e: &FrontendError) -> String {
    match e {
        FrontendError::Diagnostics(diags) => {
            render_diagnostics_in("play.lagom", candidate, diags, Verbosity::Student)
        }
        FrontendError::Internal { stage, message } => format!(
            "internal compiler error in {stage}: {message}\nThis is a compiler bug, not your fault — please report it."
        ),
        FrontendError::Tool(message) => message.clone(),
    }
}

fn render_runtime_failure(message: &str, report: &Option<String>) -> String {
    let mut out = String::new();
    out.push_str(message);
    if let Some(report) = report {
        out.push_str("\n\n");
        out.push_str(report);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_accumulates_and_echoes_types() {
        let mut s = Session::with_seed(7);
        let out = s.submit("make score equal to 5");
        match out {
            StepOutcome::Accepted { echo, output } => {
                assert!(echo.iter().any(|l| l.contains("score") && l.contains("number") && l.contains("5")), "{echo:?}");
                assert!(output.is_empty());
            }
            other => panic!("expected accepted, got {other:?}"),
        }
        // The second line can use the first: the session carries state.
        let out = s.submit("make doubled equal to score plus 1");
        assert!(matches!(out, StepOutcome::Accepted { .. }), "{out:?}");
        let out = s.submit("say doubled");
        match out {
            StepOutcome::Accepted { output, .. } => assert_eq!(output, vec!["6"]),
            other => panic!("expected accepted, got {other:?}"),
        }
    }

    #[test]
    fn declarations_persist_and_later_lines_call_them() {
        let mut s = Session::with_seed(7);
        assert!(matches!(
            s.submit("\nfunction double\n    takes number called n\n    gives back n times 2"),
            StepOutcome::Accepted { .. }
        ));
        match s.submit("say double 21") {
            StepOutcome::Accepted { output, echo } => {
                assert_eq!(output, vec!["42"]);
                assert!(echo.is_empty(), "a call line binds nothing: {echo:?}");
            }
            other => panic!("expected accepted, got {other:?}"),
        }
    }

    #[test]
    fn rejection_keeps_the_session_alive() {
        let mut s = Session::with_seed(7);
        assert!(matches!(s.submit("make score equal to 5"), StepOutcome::Accepted { .. }));
        // A bad line: rejected with student diagnostics, session unchanged.
        let bad = s.submit("say scoer");
        match bad {
            StepOutcome::Rejected { rendered } => {
                // Student mode: the lesson, not the code.
                // The did-you-mean names the in-scope binding from the session.
                assert!(rendered.contains("scoer"), "{rendered}");
                assert!(rendered.contains("did you mean `score`?"), "{rendered}");
            }
            other => panic!("expected rejected, got {other:?}"),
        }
        // The next good line still sees `score`.
        // The bad line left no trace.
        match s.submit("say score") {
            StepOutcome::Accepted { output, .. } => assert_eq!(output, vec!["5"]),
            other => panic!("expected accepted, got {other:?}"),
        }
    }

    #[test]
    fn replay_is_deterministic() {
        let mut s = Session::with_seed(11);
        s.submit("make changing rolls equal to a list of nothing, nothing, nothing");
        s.submit("say rolls");
        // Replaying the accepted history from scratch gives the same output.
        assert_eq!(s.replay().len(), 1);
        let a = s.replay();
        let b = s.replay();
        assert_eq!(a, b);
    }

    #[test]
    fn runtime_failure_renders_the_lom_report() {
        let mut s = Session::with_seed(7);
        match s.submit("make xs equal to a list of 1, 2\nsay xs at 9") {
            StepOutcome::Rejected { rendered } => {
                // The runtime lesson rides along (the M2 report teaches).
                assert!(rendered.contains("at 9") || rendered.contains("index"), "{rendered}");
            }
            other => panic!("expected rejected, got {other:?}"),
        }
    }

    // #history: the step/value view (doc 09 §18)

    /// The requested acceptance case: a make, a say, and a rejected statement.
    /// History must show bindings with types, the output, and the rejection, the session as the student lived it.
    #[test]
    fn history_shows_bindings_output_and_rejections() {
        let mut s = Session::with_seed(7);
        assert!(matches!(s.submit("make score equal to 5"), StepOutcome::Accepted { .. }));
        assert!(matches!(
            s.submit("say \"{score plus 1}\""),
            StepOutcome::Accepted { .. }
        ));
        assert!(matches!(s.submit("say scoer"), StepOutcome::Rejected { .. }));
        let page = s.render_history();
        let steps = s.history();
        assert_eq!(steps.len(), 3, "{page}");
        // Step 1: the binding, with its type.
        // The teaching view, verbatim.
        assert!(page.contains("1. make score equal to 5"), "{page}");
        assert!(page.contains("| score is a number = 5"), "{page}");
        // Step 2: the output the statement produced.
        assert!(page.contains("2. say \"{score plus 1}\""), "{page}");
        assert!(page.contains("| 6"), "{page}");
        // Step 3: recognizable as rejected, with the cause named.
        assert!(page.contains("REJECTED"), "{page}");
        assert!(page.contains("I do not know what `scoer` is"), "{page}");
    }

    /// Accepted steps keep the exact strings the live echo printed, so history cannot drift from the teaching view.
    #[test]
    fn history_echo_matches_the_live_teaching_strings() {
        let mut s = Session::with_seed(7);
        let StepOutcome::Accepted { echo, output } = s.submit("make score equal to 5") else {
            panic!("expected accepted");
        };
        let HistoryOutcome::Accepted { echo: h_echo, output: h_output } =
            &s.history()[0].outcome
        else {
            panic!("expected accepted history step");
        };
        assert_eq!(&echo, h_echo);
        assert_eq!(&output, h_output);
    }

    /// An empty session's history says so rather than printing nothing.
    #[test]
    fn empty_history_says_nothing_yet() {
        let s = Session::with_seed(7);
        assert_eq!(s.render_history(), "(nothing yet)\n");
        assert!(s.history().is_empty());
    }

    /// A rejection in a session with history is reported on the line the student typed.
    /// The session's source is the whole history, so a diagnostic's line number is the session's, and a lexical error's span must point at the offending character, not at the first line.
    #[test]
    fn rejection_reports_the_line_the_student_typed() {
        let mut s = Session::with_seed(7);
        assert!(matches!(s.submit("make x equal to 1"), StepOutcome::Accepted { .. }));
        match s.submit("say 'hi'") {
            StepOutcome::Rejected { rendered } => {
                assert!(rendered.contains("ERROR on line 2"), "{rendered}");
                assert!(rendered.contains("say 'hi'"), "{rendered}");
            }
            other => panic!("expected rejected, got {other:?}"),
        }
    }

    /// A rejected statement never enters the accepted source, so replay and later statements behave exactly as before the attempt.
    #[test]
    fn rejected_attempt_leaves_accepted_source_untouched() {
        let mut s = Session::with_seed(7);
        s.submit("make score equal to 5");
        s.submit("say scoer");
        assert_eq!(s.accepted(), "make score equal to 5\n");
        assert_eq!(s.replay(), Vec::<String>::new());
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use lagom_diagnostics::{Diagnostic, Span};

    fn type_word_of(t: &Type) -> String {
        type_word(t)
    }

    // Helpers

    #[test]
    fn first_line_skips_blank_lines_and_the_error_header() {
        let rendered = "ERROR on line 2\n\nI do not know what `x` is.\n\nmore detail\n";
        assert_eq!(first_line(rendered), "I do not know what `x` is.");
        assert_eq!(first_line("\n\nERROR on line 1\nmessage here\n"), "message here");
        assert_eq!(first_line("plain text\nsecond"), "plain text");
        assert_eq!(first_line(""), "error");
        assert_eq!(first_line("   \n\t\n"), "error");
        assert_eq!(first_line("ERROR on line 1\n"), "ERROR on line 1");
    }

    #[test]
    fn indent_body_aligns_continuation_lines_by_step_number_width() {
        assert_eq!(indent_body("say 1", 1), "say 1\n");
        let multi = "function f\n    gives back 1";
        assert_eq!(indent_body(multi, 2), "function f\n         gives back 1\n");
        assert_eq!(indent_body(multi, 10), "function f\n          gives back 1\n");
        assert_eq!(indent_body("", 1), "\n");
        assert_eq!(indent_body("a\nb\n", 1), "a\n     b\n");
    }

    #[test]
    fn type_word_strips_the_article_and_handles_every_type() {
        assert_eq!(type_word_of(&Type::Number), "number");
        assert_eq!(type_word_of(&Type::Decimal), "decimal");
        assert_eq!(type_word_of(&Type::Text), "text");
        assert_eq!(type_word_of(&Type::Boolean), "boolean");
        assert_eq!(type_word_of(&Type::List(Box::new(Type::Number))), "list of number");
        assert_eq!(
            type_word_of(&Type::Map(Box::new(Type::Text), Box::new(Type::Number))),
            "map from text to number"
        );
        assert_eq!(
            type_word_of(&Type::Pair(Box::new(Type::Number), Box::new(Type::Text))),
            "pair of number and text"
        );
        assert_eq!(type_word_of(&Type::Option(Box::new(Type::Number))), "number or nothing");
        assert_eq!(type_word_of(&Type::Channel(Box::new(Type::Number))), "channel of number");
        assert_eq!(type_word_of(&Type::Struct("point".into())), "point");
        assert_eq!(type_word_of(&Type::Kind("shape".into())), "shape");
        assert_eq!(type_word_of(&Type::Anything), "anything");
        assert_eq!(type_word_of(&Type::Iface("drawable".into())), "anything that does drawable");
        assert_eq!(
            type_word_of(&Type::Function(vec![Type::Number], Box::new(Type::Number))),
            "function from number to number"
        );
        // The title never doubles the article.
        assert!(!type_word_of(&Type::List(Box::new(Type::Text))).starts_with("a "));
    }

    #[test]
    fn entry_names_skips_compiler_temporaries_and_handles_programs_without_an_entry() {
        let fe = frontend("make score equal to 5\nsay \"{score plus 1}\"\n").expect("frontend");
        let names = entry_names(&fe.mir);
        assert!(names.contains(&"score".to_string()), "{names:?}");
        assert!(names.iter().all(|n| !n.starts_with('%')), "{names:?}");
        let library = frontend("function one\n    returns a number\n    gives back 1\n").expect("library");
        assert!(entry_names(&library.mir).is_empty());
        let tests = frontend("test \"t\"\n    check that 1 is equal to 1\n").expect("tests");
        assert!(entry_names(&tests.mir).is_empty());
    }

    #[test]
    fn render_rejection_formats_all_frontend_error_kinds() {
        let d = Diagnostic::error("E0344", "I do not know what `x` is.", Span::new(4, 5));
        let diag = render_rejection("say x\n", &FrontendError::Diagnostics(vec![d]));
        assert!(diag.contains("ERROR on line 1"), "{diag}");
        assert!(diag.contains("I do not know what `x` is."), "{diag}");
        let internal = render_rejection(
            "say x\n",
            &FrontendError::Internal { stage: "MIR verify", message: "bad block".into() },
        );
        assert_eq!(
            internal,
            "internal compiler error in MIR verify: bad block\nThis is a compiler bug, not your fault — please report it."
        );
        let tool = render_rejection("say x\n", &FrontendError::Tool("no rustc".into()));
        assert_eq!(tool, "no rustc");
    }

    #[test]
    fn render_runtime_failure_appends_the_report_only_when_present() {
        assert_eq!(render_runtime_failure("boom", &None), "boom");
        assert_eq!(
            render_runtime_failure("boom", &Some("what happened".into())),
            "boom\n\nwhat happened"
        );
    }

    // Session behavior

    #[test]
    fn fresh_session_is_empty_and_replays_nothing() {
        let s = Session::with_seed(3);
        assert_eq!(s.accepted(), "");
        assert!(s.history().is_empty());
        assert!(s.replay().is_empty());
        assert_eq!(s.render_history(), "(nothing yet)\n");
    }

    #[test]
    fn submit_normalizes_trailing_newlines_in_the_accepted_source() {
        let mut s = Session::with_seed(3);
        assert!(matches!(s.submit("make x equal to 1"), StepOutcome::Accepted { .. }));
        assert_eq!(s.accepted(), "make x equal to 1\n");
        assert!(matches!(s.submit("make y equal to 2\n"), StepOutcome::Accepted { .. }));
        assert_eq!(s.accepted(), "make x equal to 1\nmake y equal to 2\n", "no doubled newlines");
    }

    #[test]
    fn echo_labels_lists_maps_text_booleans_and_decimals_with_words() {
        let mut s = Session::with_seed(3);
        let StepOutcome::Accepted { echo, .. } = s.submit("make xs equal to a list of 1, 2") else {
            panic!("expected accepted");
        };
        assert_eq!(echo, vec!["xs is a list of number = [1, 2]"]);
        let StepOutcome::Accepted { echo, .. } = s.submit("make ages equal to a map from \"bo\" to 30") else {
            panic!("expected accepted");
        };
        assert_eq!(echo, vec!["ages is a map from text to number = {bo: 30}"]);
        let StepOutcome::Accepted { echo, .. } = s.submit("make greeting equal to \"hello\"") else {
            panic!("expected accepted");
        };
        assert_eq!(echo, vec!["greeting is a text = hello"]);
        let StepOutcome::Accepted { echo, .. } = s.submit("make flag equal to true") else {
            panic!("expected accepted");
        };
        assert_eq!(echo, vec!["flag is a boolean = true"]);
        let StepOutcome::Accepted { echo, .. } = s.submit("make ratio equal to 1.5") else {
            panic!("expected accepted");
        };
        assert_eq!(echo, vec!["ratio is a decimal = 1.5"]);
        // Earlier bindings are not echoed again.
        let StepOutcome::Accepted { echo, .. } = s.submit("make total equal to (size of xs) plus (size of ages)") else {
            panic!("expected accepted");
        };
        assert_eq!(echo, vec!["total is a number = 3"]);
    }

    #[test]
    fn duplicate_binding_is_rejected_and_the_session_keeps_the_first_value() {
        let mut s = Session::with_seed(3);
        assert!(matches!(s.submit("make x equal to 1"), StepOutcome::Accepted { .. }));
        match s.submit("make x equal to 2") {
            StepOutcome::Rejected { rendered } => {
                assert!(rendered.contains("already a name `x`"), "{rendered}");
            }
            other => panic!("expected rejected, got {other:?}"),
        }
        assert_eq!(s.accepted(), "make x equal to 1\n");
        match s.submit("say x") {
            StepOutcome::Accepted { output, .. } => assert_eq!(output, vec!["1"]),
            other => panic!("expected accepted, got {other:?}"),
        }
    }

    #[test]
    fn runtime_panic_rejects_without_committing_and_the_session_recovers() {
        let mut s = Session::with_seed(3);
        assert!(matches!(s.submit("make xs equal to a list of 1"), StepOutcome::Accepted { .. }));
        match s.submit("say xs at 9") {
            StepOutcome::Rejected { rendered } => {
                assert!(rendered.contains("past the end"), "{rendered}");
                assert!(!rendered.starts_with("ERROR on line"), "runtime failures have no header: {rendered}");
            }
            other => panic!("expected rejected, got {other:?}"),
        }
        assert_eq!(s.accepted(), "make xs equal to a list of 1\n");
        assert!(s.replay().is_empty());
        let summary = match &s.history()[1].outcome {
            HistoryOutcome::Rejected { summary } => summary.clone(),
            other => panic!("expected rejected history, got {other:?}"),
        };
        assert!(summary.contains("past the end"), "{summary}");
        match s.submit("say xs at 0") {
            StepOutcome::Accepted { output, .. } => assert_eq!(output, vec!["1"]),
            other => panic!("expected accepted, got {other:?}"),
        }
    }

    #[test]
    fn ask_without_stdin_rejects_with_end_of_input() {
        let mut s = Session::with_seed(3);
        match s.submit("make name equal to ask \"who?\"") {
            StepOutcome::Rejected { rendered } => {
                let lower = rendered.to_lowercase();
                assert!(lower.contains("input"), "{rendered}");
            }
            other => panic!("expected rejected, got {other:?}"),
        }
        assert_eq!(s.accepted(), "");
        assert!(matches!(s.history()[0].outcome, HistoryOutcome::Rejected { .. }));
    }

    #[test]
    fn replay_after_random_matches_the_live_output_and_is_stable() {
        let mut s = Session::with_seed(99);
        assert!(matches!(
            s.submit("make r equal to random from 1 to 1000000"),
            StepOutcome::Accepted { .. }
        ));
        let StepOutcome::Accepted { output, .. } = s.submit("say r") else {
            panic!("expected accepted");
        };
        assert_eq!(output.len(), 1);
        assert_eq!(s.replay(), output);
        assert_eq!(s.replay(), s.replay());
    }

    #[test]
    fn functions_persist_and_can_be_called_by_later_statements() {
        let mut s = Session::with_seed(3);
        let decl = "\nfunction double\n    takes number called n\n    returns a number\n    gives back n times 2";
        match s.submit(decl) {
            StepOutcome::Accepted { echo, output } => {
                assert!(echo.is_empty(), "a declaration binds nothing in the entry: {echo:?}");
                assert!(output.is_empty());
            }
            other => panic!("expected accepted, got {other:?}"),
        }
        match s.submit("say double 21") {
            StepOutcome::Accepted { output, echo } => {
                assert_eq!(output, vec!["42"]);
                assert!(echo.is_empty());
            }
            other => panic!("expected accepted, got {other:?}"),
        }
    }

    #[test]
    fn history_page_exact_shape_for_accepts_and_rejects() {
        let mut s = Session::with_seed(3);
        assert!(matches!(s.submit("make x equal to 5"), StepOutcome::Accepted { .. }));
        assert!(matches!(s.submit("say x"), StepOutcome::Accepted { .. }));
        let page = s.render_history();
        assert_eq!(
            page,
            "  1. make x equal to 5\n      | x is a number = 5\n  2. say x\n      | 5\n"
        );
    }

    #[test]
    fn history_rejected_line_trims_statement_and_uses_the_summary() {
        let mut s = Session::with_seed(3);
        match s.submit("say scoer\n") {
            StepOutcome::Rejected { rendered } => {
                let first = first_line(&rendered);
                let page = s.render_history();
                assert_eq!(
                    page.trim_end(),
                    format!("  1. × say scoer — REJECTED: {first}").as_str()
                );
                assert!(!page.contains("ERROR on line"), "{page}");
            }
            other => panic!("expected rejected, got {other:?}"),
        }
        assert_eq!(s.history()[0].statement, "say scoer\n");
    }

    #[test]
    fn history_uses_three_column_numbers_for_double_digit_steps() {
        let mut s = Session::with_seed(3);
        for _ in 0..11 {
            assert!(matches!(s.submit("say 1"), StepOutcome::Accepted { .. }));
        }
        let page = s.render_history();
        assert!(page.starts_with("  1. say 1\n      | 1\n"), "{page}");
        assert!(page.contains("\n 10. say 1\n      | 1\n"), "{page}");
        assert!(page.contains("\n 11. say 1\n      | 1\n"), "{page}");
    }

    #[test]
    fn history_indents_multiline_statements_under_the_number() {
        let mut s = Session::with_seed(3);
        let decl = "function f\n    takes number called n\n    gives back n";
        assert!(matches!(s.submit(decl), StepOutcome::Accepted { .. }));
        let page = s.render_history();
        assert_eq!(
            page,
            "  1. function f\n         takes number called n\n         gives back n\n"
        );
    }

    #[test]
    fn binding_names_hist_tracks_named_locals_in_the_accepted_source() {
        let mut s = Session::with_seed(3);
        assert!(s.binding_names_hist().is_empty());
        assert!(matches!(s.submit("make score equal to 5"), StepOutcome::Accepted { .. }));
        let names = s.binding_names_hist();
        assert!(names.contains(&"score".to_string()), "{names:?}");
        assert!(names.iter().all(|n| !n.starts_with('%')), "{names:?}");
    }

    #[test]
    fn next_statement_can_use_a_rejected_statements_absent_binding() {
        let mut s = Session::with_seed(3);
        assert!(matches!(s.submit("make x equal to 1"), StepOutcome::Accepted { .. }));
        assert!(matches!(s.submit("make y equal to 2"), StepOutcome::Accepted { .. }));
        match s.submit("say x plus y") {
            StepOutcome::Accepted { output, echo } => {
                assert_eq!(output, vec!["3"]);
                assert!(echo.is_empty());
            }
            other => panic!("expected accepted, got {other:?}"),
        }
    }
}
