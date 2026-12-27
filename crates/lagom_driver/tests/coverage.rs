// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Driver-level behavior coverage: public pipeline, interpreter, trace, profile, comptime, REPL,
//! and native-object metadata exercised through the same API the CLI uses.
//! Each test asserts exact results so a flipped condition in a driver or front-end stage fails it.

use lagom_driver::{
    build_library, c_header, call_counts, compile_object, compile_object_target, frontend,
    library_extension, needs_input, render_diagnostics, render_diagnostics_in, run_fe,
    run_fe_profiled, run_full, run_interpreted, run_tests_interpreted, run_traced, run_traced_fe,
    FrontendError, Session, StepOutcome, Verbosity,
};
use lagom_diagnostics::{Diagnostic, Span};
use lagom_interp::{Interp, RunOutcome};
use lagom_lir::LirExport;

fn says(src: &str) -> Vec<String> {
    let (host, outcome) = run_interpreted(src, Vec::new(), None);
    assert_eq!(outcome, RunOutcome::Completed, "program failed: {outcome:?}");
    host.stdout
}

fn unique_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "lagom_driver_cov_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

// Front end and diagnostic rendering

#[test]
fn frontend_reports_parse_and_checker_errors_with_their_codes() {
    let err = frontend("say 1 then stop now\n").err().expect("expected error");
    let FrontendError::Diagnostics(ds) = &err else { panic!("expected diagnostics, got {err:?}") };
    assert!(ds.iter().any(|d| d.code == "E0203"), "{:?}", ds.iter().map(|d| d.code).collect::<Vec<_>>());

    let err = frontend("say mystery\n").err().expect("expected error");
    let FrontendError::Diagnostics(ds) = &err else { panic!("expected diagnostics, got {err:?}") };
    assert_eq!(ds.len(), 1);
    assert_eq!(ds[0].code, "E0344");
    assert!(ds[0].span.start <= ds[0].span.end);
}

#[test]
fn frontend_stops_at_parse_errors_before_checking() {
    let err = frontend("say 'hi'\nsay mystery\n").err().expect("expected error");
    let FrontendError::Diagnostics(ds) = &err else { panic!("expected diagnostics") };
    assert!(ds.iter().all(|d| d.code.starts_with("E01") || d.code.starts_with("E02")));
    assert!(!ds.iter().any(|d| d.code == "E0344"));
}

#[test]
fn frontend_entry_and_test_counts_match_the_program_shape() {
    let script = frontend("say 1\n").expect("script");
    assert!(script.has_entry);
    assert_eq!(script.test_count, 0);

    let library = frontend("function one\n    returns a number\n    gives back 1\n").expect("library");
    assert!(!library.has_entry);
    assert_eq!(library.test_count, 0);

    let tests = frontend("test \"a\"\n    check that 1 is equal to 1\ntest \"b\"\n    check that 2 is equal to 2\nsay 3\n").expect("tests + script");
    assert!(tests.has_entry);
    assert_eq!(tests.test_count, 2);
}

#[test]
fn frontend_keeps_going_after_a_warning_only() {
    let fe = frontend("make result equal to 1\nsay result\n").expect("warning-only program");
    assert!(fe.has_entry);
}

#[test]
fn render_diagnostics_modes_follow_the_verbosity_contract() {
    let src = "say 1 then stop now\n";
    // A real parse failure: the diagnostic has a span, a note, and the student header.
    let err = frontend(src).err().expect("expected error");
    let FrontendError::Diagnostics(ds) = err else { panic!("expected diagnostics") };
    assert!(ds.iter().any(|d| d.code == "E0203"), "{:?}", ds.iter().map(|d| d.code).collect::<Vec<_>>());
    let student = render_diagnostics_in("prog.lagom", src, &ds, Verbosity::Student);
    let normal = render_diagnostics_in("prog.lagom", src, &ds, Verbosity::Normal);
    let expert = render_diagnostics_in("prog.lagom", src, &ds, Verbosity::Expert);
    assert_eq!(render_diagnostics("prog.lagom", src, &ds), student);
    assert!(student.contains("ERROR on line 1"), "{student}");
    assert!(normal.contains("ERROR on line 1"), "{normal}");
    assert!(!normal.contains("To fix, write:"), "{normal}");
    assert!(!normal.contains("Learn more:"), "{normal}");
    assert!(expert.starts_with("E0203:"), "{expert}");
    assert!(expert.contains(" at prog.lagom:1:"), "{expert}");
    assert!(!expert.contains("To fix"), "{expert}");

    // A synthetic diagnostic with every teaching field: all three modes differ exactly as designed.
    let rich = Diagnostic::error("E0203", "I expected the end of the line here.", Span::new(6, 10))
        .with_explanation("One statement per line.")
        .with_fix("say 1")
        .with_fix_why("one statement is complete on one line")
        .with_concept("statements")
        .with_note("check the spelling");
    let diags = std::slice::from_ref(&rich);
    let s = render_diagnostics_in("prog.lagom", src, diags, Verbosity::Student);
    let n = render_diagnostics_in("prog.lagom", src, diags, Verbosity::Normal);
    let e = render_diagnostics_in("prog.lagom", src, diags, Verbosity::Expert);
    assert!(s.contains("To fix, write:"), "{s}");
    assert!(s.contains("This fixes it because: one statement is complete on one line"), "{s}");
    assert!(s.contains("Learn more: run `lagom explain statements`"), "{s}");
    assert!(n.contains("One statement per line."), "{n}");
    assert!(n.contains("note: check the spelling"), "{n}");
    assert!(!n.contains("To fix, write:"), "{n}");
    assert_eq!(e, "E0203: I expected the end of the line here. at prog.lagom:1:7\n\n");
}

#[test]
fn render_diagnostics_with_no_diagnostics_is_empty() {
    assert_eq!(render_diagnostics("f", "say 1\n", &[]), "");
    assert_eq!(render_diagnostics_in("f", "say 1\n", &[], Verbosity::Student), "");
}

// Core semantics through the shared front end + interpreter

#[test]
fn boolean_and_or_not_follow_their_truth_tables() {
    let src = "\
say (true and true)
say (true and false)
say (false and true)
say (false and false)
say (true or true)
say (true or false)
say (false or true)
say (false or false)
say (not true)
say (not false)
";
    assert_eq!(
        says(src),
        vec![
            "true", "false", "false", "false", "true", "true", "true", "false", "false", "true"
        ]
    );
}

#[test]
fn boolean_operators_evaluate_their_operands_in_order() {
    let src = "\
function boom
    returns a boolean
    say \"boom\"
    gives back true

say (false and boom)
say \"after and\"
say (true or boom)
say \"after or\"
say (true and boom)
say \"after and 2\"
say (false or boom)
say \"after or 2\"
";
    // The operand call runs before the operator produces its boolean result.
    assert_eq!(
        says(src),
        vec![
            "boom", "false", "after and", "boom", "true", "after or", "boom", "true",
            "after and 2", "boom", "true", "after or 2"
        ]
    );
}

#[test]
fn comparisons_hold_at_every_boundary() {
    let src = "\
say (3 is greater than 2)
say (2 is greater than 2)
say (3 is less than 2)
say (2 is less than 3)
say (2 is equal to 2.0)
say (2 is not equal to 3)
say (2 is equal to 2)
say (2 is not equal to 2)
say (3 is at least 3)
say (3 is at least 4)
say (3 is at most 3)
say (4 is at most 3)
say (\"ab\" is equal to \"ab\")
say (\"ab\" is not equal to \"ac\")
";
    assert_eq!(
        says(src),
        vec![
            "true", "false", "false", "true", "true", "true", "true", "false", "true", "false",
            "true", "false", "true", "true"
        ]
    );
}

#[test]
fn arithmetic_operators_and_precedence_agree() {
    let src = "\
say 2 plus 3 times 4
say (2 plus 3) times 4
say 10 minus 3 minus 2
say 17 divided by 4
say 17 divided evenly by 4
say 17 remainder of 5
say 17 modulo 5
say (0 minus 7) plus 2
say 2 times 3 plus 4
say 1.5 plus 1
say 5 divided by 2
";
    assert_eq!(
        says(src),
        vec!["14", "20", "5", "4.25", "4", "2", "2", "-5", "10", "2.5", "2.5"]
    );
}

#[test]
fn if_else_if_else_chain_selects_exactly_one_branch() {
    let src = "\
function classify
    takes number called n
    returns text
    if n is less than 0
        gives back \"negative\"
    otherwise if n is equal to 0
        gives back \"zero\"
    otherwise if n is at most 10
        gives back \"small\"
    otherwise
        gives back \"large\"

say classify -5
say classify 0
say classify 10
say classify 11
";
    assert_eq!(says(src), vec!["negative", "zero", "small", "large"]);
}

#[test]
fn all_loop_forms_and_loop_controls_work() {
    let src = "\
repeat 5 times using i
    if i is equal to 2
        stop
    say i

make changing n equal to 3
repeat while n is greater than 0
    decrease n by 1
    if n is equal to 2
        next
    say n

make changing total equal to 0
repeat for each x, i in a list of 10, 20, 30
    if i is equal to 1
        next
    increase total by x
say total
";
    assert_eq!(says(src), vec!["0", "1", "1", "0", "40"]);
}

#[test]
fn functions_recursion_and_closure_combinators_work() {
    let src = "\
function factorial
    takes number called n
    returns a number
    if n is at most 1
        gives back 1
    gives back n times factorial (n minus 1)

say factorial 5

make xs equal to a list of 1, 2, 3
make doubled equal to map xs using it times 2
say doubled
make big equal to keep xs where it is at least 2
say big
make total equal to combine xs with start 0 using start plus it
say total
make add ten equal to taking n giving back n plus 10
make lifted equal to map xs using add ten
say lifted
";
    assert_eq!(
        says(src),
        vec!["120", "[2, 4, 6]", "[2, 3]", "6", "[11, 12, 13]"]
    );
}

#[test]
fn structures_kinds_options_and_match_work_through_the_pipeline() {
    let src = "\
structure player
    has name of type text
    has score of type number

kind shape
    is a circle with radius of type number
    is a blank

make p equal to a player with name \"bo\" and score 7
say name of p
say score of p

make s equal to a circle with radius 2
match s
    when a circle with radius r
        say r
    when blank
        say 0

make maybe equal to first of a list of \"x\"
match maybe
    when something with value v
        say v
    when nothing
        say \"none\"

make empty equal to keep a list of 0 where it is greater than 1
make none equal to first of empty
match none
    when something with value v
        say v
    when nothing
        say \"none\"
";
    assert_eq!(says(src), vec!["bo", "7", "2", "x", "none"]);
}

#[test]
fn classes_constructors_and_methods_work() {
    let src = "\
class counter
    has count of type number
    construction
        takes number called start
        set count of myself to start
    can bump
        increase count of myself by 1
        gives back count of myself

make c equal to a new counter with start 3
say bump of c
say bump of c
say count of c
";
    assert_eq!(says(src), vec!["4", "5", "5"]);
}

#[test]
fn attempts_handle_failures_and_bind_problem_or_result() {
    let src = "\
function risky business
    can fail
    fail with \"boom\"

attempt risky business if it fails then
    say problem
otherwise
    say \"no\"

function divide
    takes number called top
    takes number called bottom
    returns a decimal
    can fail
    gives back top divided by bottom

attempt divide 10 and 4 if it fails then
    say \"no\"
otherwise
    say result

attempt risky business as trouble
    say trouble
otherwise
    say \"no\"
";
    assert_eq!(says(src), vec!["boom", "2.5", "boom"]);
}

#[test]
fn text_conversions_and_collection_mutation_work() {
    let src = "\
say \"hello {1 plus 2}\"
say uppercase of \"lagom\"
say lowercase of \"LAGOM\"
say size of \"h\u{e9}llo\"
say text from 12
say \"a\" plus \"b\"
attempt number from \"42\" if it fails then
    say problem
otherwise
    say result
attempt number from \"x\" if it fails then
    say \"bad\"
otherwise
    say result
make changing xs equal to a list of 1, 2
set xs at 1 to 9
say xs
make changing ages equal to a map from \"bo\" to 30
set ages at \"bo\" to 31
say ages at \"bo\"
";
    assert_eq!(
        says(src),
        vec!["hello 3", "LAGOM", "lagom", "5", "12", "ab", "42", "bad", "[1, 9]", "31"]
    );
}

#[test]
fn evaluation_order_and_numeric_conversions_are_observable() {
    let src = "\
say 1 divided evenly by 2
say (0 minus 7) divided evenly by 2
say (0 minus 7) remainder of 2
say 1.5 remainder of 1
";
    // Floor division rounds toward negative infinity; the remainder stays non-negative.
    assert_eq!(says(src), vec!["0", "-4", "1", "0.5"]);
}

// Interpreter runner projections

#[test]
fn run_full_reports_front_end_errors_and_success() {
    assert!(matches!(
        run_full("say 'hi'\n", Vec::new(), None),
        Err(FrontendError::Diagnostics(_))
    ));
    let (host, outcome, it) = run_full("say 7\n", Vec::new(), None).expect("run");
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(host.stdout, vec!["7"]);
    assert!(it.ring().is_some());
}

#[test]
fn run_fe_stdin_and_seed_are_preserved_together() {
    let src = "make who equal to ask \"who?\"\nsay random from 1 to 1000000\nsay who\n";
    let fe = frontend(src).expect("frontend");
    let (host_a, outcome_a, _) = run_fe(fe, src, vec!["ada".to_string()], Some(5));
    let fe = frontend(src).expect("frontend");
    let (host_b, outcome_b, _) = run_fe(fe, src, vec!["ada".to_string()], Some(5));
    assert_eq!(outcome_a, RunOutcome::Completed);
    assert_eq!(outcome_b, RunOutcome::Completed);
    assert_eq!(host_a.stdout, host_b.stdout);
    assert_eq!(host_a.stdout[0], "who?");
    assert_eq!(host_a.stdout[2], "ada");
}

#[test]
fn run_tests_interpreted_returns_declaration_order_and_reports() {
    let src = "\
test \"first passes\"
    check that 1 plus 1 is equal to 2
test \"second fails\"
    check that 1 is equal to 2
";
    let results = run_tests_interpreted(src, None);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].name, "first passes");
    assert!(results[0].passed);
    assert!(results[0].message.is_none());
    assert_eq!(results[1].name, "second fails");
    assert!(!results[1].passed);
    assert!(results[1].message.as_deref().unwrap().contains("check failed"));
    assert!(results[1].report.is_some());
}

#[test]
fn trace_reports_completion_panics_and_failures() {
    let completed = run_traced("make x equal to 1\n", Vec::new(), None).expect("trace");
    assert_eq!(completed.ended, "the run completed.");
    assert!(format!("{completed}").contains("bound `x` = 1"));

    let panicked = run_traced("make xs equal to a list of 1\nsay xs at 5\n", Vec::new(), None)
        .expect("trace");
    assert!(panicked.ended.starts_with("a panic:"), "{}", panicked.ended);
    assert!(panicked.ended.contains("past the end"), "{}", panicked.ended);

    let failed = run_traced(
        "start a task\n    fail with \"boom\"\nwait for all tasks\n",
        Vec::new(),
        None,
    )
    .expect("trace");
    assert_eq!(failed.ended, "an unhandled failure: boom");
    let rendered = format!("{failed}");
    assert!(rendered.contains("started a task"), "{rendered}");
    assert!(rendered.contains("failure: boom"), "{rendered}");

    assert!(run_traced("say 'hi'\n", Vec::new(), None).is_none());
}

#[test]
fn run_traced_fe_and_run_fe_agree_on_output_and_seed() {
    let src = "make roll equal to random from 1 to 1000000\nsay roll\n";
    let fe = frontend(src).expect("frontend");
    let (host1, outcome1, _) = run_fe(fe, src, Vec::new(), Some(21));
    let fe = frontend(src).expect("frontend");
    let (report, host2, outcome2) = run_traced_fe(fe, src, Vec::new(), Some(21));
    assert_eq!(outcome1, outcome2);
    assert_eq!(host1.stdout, host2.stdout);
    assert_eq!(report.ended, "the run completed.");
    assert!(format!("{report}").contains(&format!("bound `roll` = {}", host1.stdout[0])));
}

#[test]
fn profiling_counts_times_and_ring_fallback_have_distinct_sources() {
    let src = "\
function double
    takes number called n
    returns a number
    gives back n times 2

say double 3
say double 4
";
    let fe = frontend(src).expect("frontend");
    let (_, _, plain) = run_fe(fe, src, Vec::new(), None);
    assert!(!plain.is_profiled());
    let ring_counts = call_counts(&plain).expect("dev ring");
    assert_eq!(
        ring_counts.iter().find(|(n, _)| n == "double").map(|(_, c)| *c),
        Some(2),
        "{ring_counts:?}"
    );

    let fe = frontend(src).expect("frontend");
    let (_, _, profiled) = run_fe_profiled(fe, src, Vec::new(), None);
    assert!(profiled.is_profiled());
    let exact = call_counts(&profiled).expect("profiled counters");
    assert_eq!(exact, profiled.function_calls().to_vec());
    assert!(exact.iter().any(|(n, c)| n == "double" && *c == 2), "{exact:?}");
    assert!(profiled
        .function_times()
        .iter()
        .any(|t| t.function == "double" && t.runs == 2));

    let mut fe = frontend(src).expect("frontend");
    let mut release = Interp::release(&mut fe.mir);
    release.run(&fe.mir, src);
    assert!(release.ring().is_none());
    assert!(call_counts(&release).is_none());
}

#[test]
fn needs_input_is_a_word_boundary_check_with_the_documented_false_positives() {
    assert!(needs_input("make name equal to ask \"who?\"\n"));
    assert!(needs_input("say \"ask\"\n"));
    assert!(needs_input("# ask me\n"));
    assert!(!needs_input("start a task\n    say \"task\"\nwait for all tasks\n"));
    assert!(!needs_input("make masked equal to 1\n"));
    assert!(!needs_input("make Ask equal to 1\n"));
}

// Comptime end to end

#[test]
fn comptime_constants_are_embedded_before_execution() {
    let src = "\
at compile time
    function triple
        takes a number called n
        returns a number
        gives back n times 3
    make limit equal to triple 14
    make table equal to a list of 1, 2, 3
    make ages equal to a map from \"bo\" to 30
    make p equal to a pair of 1 and 2

say limit
say table at 1
say ages at \"bo\"
say p
";
    assert_eq!(says(src), vec!["42", "2", "30", "(1, 2)"]);
}

#[test]
fn comptime_compile_time_failures_surface_as_diagnostics() {
    let err = frontend("at compile time\n    make x equal to 1 divided by 0\n\nsay x\n").err().expect("expected error");
    let FrontendError::Diagnostics(ds) = err else { panic!("expected diagnostics") };
    assert_eq!(ds.len(), 1);
    assert_eq!(ds[0].code, "E0410");
    assert!(ds[0].message.contains("panicked"), "{}", ds[0].message);
}

#[test]
fn comptime_mutation_loop_and_repeated_region_work() {
    let src = "\
at compile time
    make changing total equal to 0
    repeat 4 times using i
        increase total by i
    make changing bumped equal to 1
    set bumped to 5

at compile time
    make extra equal to 10

say total
say bumped
say extra
";
    assert_eq!(says(src), vec!["6", "5", "10"]);
}

// REPL session through the public API

#[test]
fn session_public_workflow_accumulates_reports_and_replays() {
    let mut s = Session::with_seed(7);
    assert_eq!(s.accepted(), "");
    let out = s.submit("make score equal to 5");
    match out {
        StepOutcome::Accepted { echo, output } => {
            assert!(echo.iter().any(|l| l.contains("score") && l.contains("number") && l.contains("5")), "{echo:?}");
            assert!(output.is_empty());
        }
        other => panic!("expected accepted, got {other:?}"),
    }
    assert_eq!(s.accepted(), "make score equal to 5\n");
    assert!(matches!(s.submit("say scoer"), StepOutcome::Rejected { .. }));
    assert_eq!(s.accepted(), "make score equal to 5\n", "rejection leaves the session alone");

    match s.submit("say score plus 1") {
        StepOutcome::Accepted { output, echo } => {
            assert_eq!(output, vec!["6"]);
            assert!(echo.is_empty());
        }
        other => panic!("expected accepted, got {other:?}"),
    }
    let history = s.render_history();
    assert!(history.contains("  1. make score equal to 5"), "{history}");
    assert!(history.contains("      | score is a number = 5"), "{history}");
    assert!(history.contains("REJECTED"), "{history}");
    assert!(history.contains("  3. say score plus 1"), "{history}");
    assert!(history.contains("      | 6"), "{history}");
    assert_eq!(s.replay(), vec!["6"]);
}

#[test]
fn session_rejection_of_a_bad_program_keeps_previous_bindings() {
    let mut s = Session::with_seed(11);
    assert!(matches!(s.submit("make xs equal to a list of 1, 2"), StepOutcome::Accepted { .. }));
    match s.submit("say xs at 9") {
        StepOutcome::Rejected { rendered } => {
            assert!(rendered.contains("past the end"), "{rendered}");
        }
        other => panic!("expected rejected, got {other:?}"),
    }
    // The rejected statement is not in the accepted source, and a later statement still runs.
    assert_eq!(s.accepted(), "make xs equal to a list of 1, 2\n");
    match s.submit("say xs at 1") {
        StepOutcome::Accepted { output, .. } => assert_eq!(output, vec!["2"]),
        other => panic!("expected accepted, got {other:?}"),
    }
}

#[test]
fn session_replay_with_a_seed_is_stable() {
    let mut s = Session::with_seed(1234);
    assert!(matches!(
        s.submit("make roll equal to random from 1 to 1000000"),
        StepOutcome::Accepted { .. }
    ));
    let StepOutcome::Accepted { output, .. } = s.submit("say roll") else {
        panic!("expected accepted");
    };
    assert_eq!(output.len(), 1);
    assert_eq!(s.replay(), output);
    assert_eq!(s.replay(), output);
}

// Native object emission metadata (no linking)

#[test]
fn compile_object_reports_entry_tests_exports_and_libraries() {
    let script = compile_object("say 1\n", true, true).expect("script object");
    assert!(!script.object.is_empty());
    assert!(script.has_entry);
    assert_eq!(script.test_count, 0);
    assert!(script.exports.is_empty());
    assert!(script.link_libraries.is_empty());

    let tests = compile_object(
        "test \"a\"\n    check that 1 is equal to 1\ntest \"b\"\n    check that 2 is equal to 2\n",
        true,
        true,
    )
    .expect("tests object");
    assert!(!tests.has_entry);
    assert_eq!(tests.test_count, 2);

    let src = "\
from the C library \"libsqlite3\"
    function sqlite version
        is called \"sqlite3_libversion_number\"
        returns a C number

from the C library \"libm\"
    function m floor
        is called \"floor\"
        takes a C decimal called x
        returns a C decimal

export function lagom add
    takes a C number called a
    takes a C number called b
    returns a C number
    gives back a plus b

unsafe because reading the library identity
    say sqlite version
";
    let compiled = compile_object(src, true, true).expect("ffi + export object");
    assert_eq!(compiled.link_libraries, vec!["m", "sqlite3"]);
    assert_eq!(compiled.exports.len(), 1);
    assert_eq!(compiled.exports[0].symbol, "lagom_add");
    assert_eq!(compiled.exports[0].params.len(), 2);
    assert_eq!(
        compiled.exports[0].params[0],
        lagom_lir::ExportAbi::Number
    );
}

#[test]
fn compile_object_dev_and_release_emit_different_objects() {
    let src = "\
function double
    takes number called n
    returns a number
    gives back n times 2

say double 3
";
    let dev = compile_object(src, true, true).expect("dev");
    let release = compile_object(src, false, true).expect("release");
    assert_ne!(dev.object, release.object);
    assert!(dev.has_entry && release.has_entry);
}

#[test]
fn compile_object_rejects_bad_sources_and_targets() {
    let err = compile_object("say 'hi'\n", true, true).err().expect("expected error");
    assert!(matches!(err, FrontendError::Diagnostics(_)));
    let err = compile_object("say mystery\n", true, true).err().expect("expected error");
    assert!(matches!(err, FrontendError::Diagnostics(_)));

    let err = compile_object_target("say 1\n", true, true, Some("not a triple"))
        .err()
        .expect("malformed target");
    let FrontendError::Internal { stage, message } = err else { panic!("expected Internal") };
    assert_eq!(stage, "codegen");
    assert!(message.contains("not a target triple"), "{message}");

    let err = compile_object_target("say 1\n", true, true, Some("aarch64-pc-windows-msvc"))
        .err()
        .expect("aarch64 windows");
    let FrontendError::Internal { message, .. } = err else { panic!("expected Internal") };
    assert!(message.contains("AArch64 Windows"), "{message}");

    for triple in [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
    ] {
        let obj = compile_object_target("say 1\n", true, true, Some(triple))
            .unwrap_or_else(|e| panic!("{triple}: {e:?}"));
        assert!(!obj.object.is_empty(), "{triple}");
    }
}

#[test]
fn c_header_and_library_extension_match_the_exported_contract() {
    let compiled = compile_object(
        "\
export function lagom add
    takes a C number called a
    takes a C number called b
    returns a C number
    gives back a plus b

export function lagom shout
    takes a C string called name
    returns a C string
    gives back uppercase name

export function lagom answer
    returns a C number
    gives back 42
",
        true,
        true,
    )
    .expect("exports object");
    let header = c_header("lagom demo", &compiled.exports);
    assert!(header.contains("#ifndef LAGOM_LAGOM_DEMO_H\n#define LAGOM_LAGOM_DEMO_H\n"), "{header}");
    assert!(header.contains("int64_t lagom_add(int64_t p0, int64_t p1);\n"), "{header}");
    assert!(header.contains("char *lagom_shout(const char *p0);\n"), "{header}");
    assert!(header.contains("int64_t lagom_answer(void);\n"), "{header}");
    assert!(header.contains("void lagom_free_string(char *s);\n"), "{header}");
    assert!(header.ends_with("#endif /* LAGOM_LAGOM_DEMO_H */\n"), "{header}");

    // The header can also be built from hand-made exports without compiling.
    let one = c_header(
        "unit",
        &[LirExport {
            function: "f".into(),
            symbol: "unit_f".into(),
            params: vec![lagom_lir::ExportAbi::Decimal],
            ret: lagom_lir::ExportAbi::Decimal,
        }],
    );
    assert!(one.contains("double unit_f(double p0);"), "{one}");
    assert_eq!(one.matches("lagom_free_string").count(), 1, "{one}");

    assert_eq!(library_extension(Some("x86_64-pc-windows-msvc")), "dll");
    assert_eq!(library_extension(Some("aarch64-apple-darwin")), "dylib");
    assert_eq!(library_extension(Some("x86_64-unknown-linux-gnu")), "so");
}

#[test]
fn build_library_refuses_to_package_when_there_are_no_exports() {
    let dir = unique_dir("lib_no_exports");
    let out = dir.join("libempty.so");
    let err = build_library("say \"hi\"\n", &out, true, true).err().expect("expected error");
    let FrontendError::Tool(message) = err else { panic!("expected Tool error, got {err:?}") };
    assert!(message.contains("no `export function`"), "{message}");
    assert!(!out.exists());
    assert!(!out.with_extension("h").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn build_library_surfaces_compile_errors_before_linking() {
    let dir = unique_dir("lib_bad_src");
    let out = dir.join("libbad.so");
    let err = build_library("say 'hi'\n", &out, true, true).err().expect("expected error");
    assert!(matches!(err, FrontendError::Diagnostics(_)), "{err:?}");
    assert!(!out.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unhandled_runtime_failure_carries_a_dev_report_on_run_full() {
    let src = "\
make bottom equal to 0
make xs equal to a list of 1
say xs at 5
";
    let (_, outcome, interp) = run_full(src, Vec::new(), None).expect("front end + run");
    let RunOutcome::Panicked { message, report } = outcome else {
        panic!("expected a panic, got {outcome:?}")
    };
    assert!(message.contains("line 3"), "{message}");
    let report = report.expect("dev report");
    assert!(report.contains("what happened"), "{report}");
    assert!(report.contains("`bottom` became 0 (line 1)"), "{report}");
    assert!(interp.ring().is_some());
}
