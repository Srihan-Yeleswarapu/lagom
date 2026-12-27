// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The shared front end (doc 08's stage discipline): source → parse → check → HIR → MIR → (verify).
//! One module owns the pipeline, so the stages are composed exactly once.
//! Every backend (native, interpreter, tests) consumes the same output, so diagnostics and semantics cannot drift.

use lagom_diagnostics::{Diagnostic, SourceFile, Verbosity};
use lagom_mir::MirProgram;

/// Everything the back ends consume, produced by the shared front end.
pub struct Frontend {
    pub mir: MirProgram,
    /// Whether the program has a script body (top-level statements): the thing `lagom run` executes.
    /// `false` for test-only or library files.
    pub has_entry: bool,
    /// How many `test` blocks the program declares (0 when none).
    pub test_count: usize,
}

/// A compilation that stopped before code could run.
#[derive(Debug)]
pub enum FrontendError {
    /// Source-level errors (parse or check), rendered for the user.
    Diagnostics(Vec<Diagnostic>),
    /// An internal invariant failure (verifier, lowering).
    /// Never the user's fault; reported with the stage named.
    Internal { stage: &'static str, message: String },
    /// A toolchain/environment failure (missing runtime rlib, rustc, unwritable output).
    /// This is the user's setup, not a compiler bug.
    Tool(String),
}

/// Parse and check a program; stops at the first failing stage so the user sees the errors of one stage at a time (doc 08's stage discipline).
pub fn frontend(src: &str) -> Result<Frontend, FrontendError> {
    let (program, parse_diags) = lagom_parser::parse(src);
    // The parser only emits errors, so any diagnostic blocks the pipeline.
    if !parse_diags.is_empty() {
        return Err(FrontendError::Diagnostics(parse_diags));
    }
    let checked = lagom_sema::check(&program, src);
    let diags = &checked.diags.items;
    if diags.iter().any(|d| is_error(d)) {
        // Keep only errors and the notes attached to them: warnings during a failing compile are noise.
        let errors: Vec<Diagnostic> = diags.iter().filter(|d| is_error(d)).cloned().collect();
        return Err(FrontendError::Diagnostics(errors));
    }
    let hir = lagom_hir::lower(checked);
    let mut mir = lagom_mir::lower(hir);
    if let Err(message) = lagom_mir::verify(&mir) {
        return Err(FrontendError::Internal { stage: "MIR verify", message });
    }
    // 16.2: compile-time regions run here, before any backend sees the program; their exported constants are embedded into the entry.
    crate::comptime::evaluate(&mut mir, src)?;
    let has_entry = mir
        .items
        .iter()
        .any(|i| matches!(i, lagom_mir::MirItem::Main(f) if f.is_entry));
    let test_count = mir
        .items
        .iter()
        .filter(|i| matches!(i, lagom_mir::MirItem::Test(_)))
        .count();
    Ok(Frontend { mir, has_entry, test_count })
}

fn is_error(d: &Diagnostic) -> bool {
    matches!(d.severity, lagom_diagnostics::Severity::Error)
}

/// Render diagnostics the way the student CLI shows them (00 §26.2).
pub fn render_diagnostics(file_name: &str, src: &str, diags: &[Diagnostic]) -> String {
    render_diagnostics_in(file_name, src, diags, Verbosity::Student)
}

/// Render diagnostics in a chosen verbosity mode (00 §26.2, docs/14 G-23).
pub fn render_diagnostics_in(
    file_name: &str,
    src: &str,
    diags: &[Diagnostic],
    mode: Verbosity,
) -> String {
    let file = SourceFile::new(file_name, src);
    let mut out = String::new();
    for d in diags {
        out.push_str(&mode.render(&file, d));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use lagom_diagnostics::{Diagnostic, Severity, Span};

    fn codes(e: &FrontendError) -> Vec<&'static str> {
        match e {
            FrontendError::Diagnostics(ds) => ds.iter().map(|d| d.code).collect(),
            other => panic!("expected diagnostics, got {other:?}"),
        }
    }

    fn rich() -> Diagnostic {
        Diagnostic::error("E0344", "I do not know `mystery`.", Span::new(4, 11))
            .with_explanation("A name must be bound before it is used.")
            .with_fix("make mystery equal to 1")
            .with_fix_why("this binds the name first")
            .with_concept("names")
            .with_note("check the spelling")
    }

    #[test]
    fn frontend_marks_script_programs_as_having_an_entry() {
        let fe = frontend("say \"hi\"").expect("clean source");
        assert!(fe.has_entry);
        assert_eq!(fe.test_count, 0);
    }

    #[test]
    fn frontend_library_without_statements_has_no_entry() {
        let fe = frontend("function one\n    returns a number\n    gives back 1\n").expect("library");
        assert!(!fe.has_entry);
        assert_eq!(fe.test_count, 0);
    }

    #[test]
    fn frontend_test_only_program_has_no_entry_and_counts_tests() {
        let src = "test \"one\"\n    check that 1 is equal to 1\ntest \"two\"\n    check that 2 is equal to 2\n";
        let fe = frontend(src).expect("tests");
        assert!(!fe.has_entry);
        assert_eq!(fe.test_count, 2);
    }

    #[test]
    fn frontend_counts_tests_and_entry_together() {
        let src = "say 1\ntest \"one\"\n    check that 1 is equal to 1\n";
        let fe = frontend(src).expect("both");
        assert!(fe.has_entry);
        assert_eq!(fe.test_count, 1);
    }

    #[test]
    fn frontend_counts_more_tests_and_no_statements() {
        let src = "test \"a\"\n    check that 1 is equal to 1\ntest \"b\"\n    check that 2 is equal to 2\ntest \"c\"\n    check that 3 is equal to 3\n";
        let fe = frontend(src).expect("three tests");
        assert!(!fe.has_entry);
        assert_eq!(fe.test_count, 3);
    }

    #[test]
    fn frontend_parse_error_stops_before_the_checker() {
        // A lexical failure on line 1 and an unknown name on line 2: only the parse stage reports.
        let err = frontend("say 'hi'\nsay mystery\n").err().expect("expected error");
        let codes = codes(&err);
        assert!(
            codes.iter().all(|c| c.starts_with("E01") || c.starts_with("E02")),
            "parse-stage codes only: {codes:?}"
        );
        assert!(!codes.contains(&"E0344"), "checker must not run after a parse failure: {codes:?}");
    }

    #[test]
    fn frontend_reports_checker_error_for_unknown_name() {
        let err = frontend("say mystery\n").err().expect("expected error");
        assert_eq!(codes(&err), vec!["E0344"]);
    }

    #[test]
    fn frontend_parse_error_keeps_a_sane_span() {
        let src = "say 1 then stop now\n";
        let err = frontend(src).err().expect("expected error");
        let FrontendError::Diagnostics(ds) = err else { panic!("expected diagnostics") };
        assert!(!ds.is_empty());
        for d in &ds {
            assert!(d.span.start <= d.span.end, "span order: {d:?}");
            assert!(d.span.start <= src.len(), "span in bounds: {d:?}");
            assert!(d.severity == Severity::Error);
        }
    }

    #[test]
    fn frontend_accepts_a_program_with_only_a_shadowing_warning() {
        // W0332 is a warning: shadowing the attempt-bound name is allowed, so the pipeline proceeds.
        let src = "make result equal to 1\nsay result\n";
        let fe = frontend(src).expect("warnings are not errors");
        assert!(fe.has_entry);
    }

    #[test]
    fn frontend_evaluates_comptime_regions_before_returning() {
        let src = "at compile time\n    make limit equal to 3 times 14\n\nsay limit\n";
        let fe = frontend(src).expect("comptime program");
        let main = fe
            .mir
            .items
            .iter()
            .find_map(|i| match i {
                lagom_mir::MirItem::Main(f) if f.is_entry => Some(f),
                _ => None,
            })
            .expect("script entry");
        let has_immediate = main
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .any(|ins| {
                matches!(ins, lagom_mir::Instr::Copy { value: lagom_mir::Operand::Int(42), .. })
            });
        assert!(has_immediate, "the comptime constant must be embedded as an immediate");
    }

    #[test]
    fn frontend_turns_a_comptime_panic_into_a_coded_diagnostic() {
        let src = "at compile time\n    make x equal to 1 divided by 0\n\nsay x\n";
        let err = frontend(src).err().expect("expected error");
        let FrontendError::Diagnostics(ds) = &err else { panic!("expected diagnostics, got {err:?}") };
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].code, "E0410");
        assert!(ds[0].message.contains("panicked"), "{}", ds[0].message);
        assert!(ds[0].explanation.is_some());
        assert_eq!(ds[0].severity, Severity::Error);
    }

    #[test]
    fn frontend_turns_a_comptime_failure_into_a_coded_diagnostic() {
        let src = "at compile time\n    start a task\n        fail with \"boom\"\n    wait for all tasks\n\nsay \"never\"\n";
        let err = frontend(src).err().expect("expected error");
        let FrontendError::Diagnostics(ds) = &err else { panic!("expected diagnostics, got {err:?}") };
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].code, "E0410");
        assert!(ds[0].message.contains("failed: boom"), "{}", ds[0].message);
        assert!(ds[0].explanation.is_some());
    }

    #[test]
    fn is_error_counts_only_error_severity() {
        let error = Diagnostic::error("E0201", "bad", Span::new(0, 1));
        let warning = Diagnostic::warning("W0332", "warn", Span::new(0, 1));
        let note = Diagnostic { severity: Severity::Note, ..error.clone() };
        assert!(is_error(&error));
        assert!(!is_error(&warning));
        assert!(!is_error(&note));
    }

    #[test]
    fn render_diagnostics_of_nothing_is_empty() {
        assert_eq!(render_diagnostics("f.lagom", "say 1\n", &[]), "");
        assert_eq!(render_diagnostics_in("f.lagom", "say 1\n", &[], Verbosity::Expert), "");
    }

    #[test]
    fn render_diagnostics_student_format_matches_the_direct_renderer() {
        let src = "say mystery\n";
        let d = rich();
        let file = SourceFile::new("prog.lagom", src);
        let expected = format!("{}\n", lagom_diagnostics::render_student(&file, &d));
        let rendered = render_diagnostics("prog.lagom", src, std::slice::from_ref(&d));
        assert_eq!(rendered, expected);
        assert!(rendered.contains("ERROR on line 1"), "{rendered}");
        assert!(rendered.contains("To fix, write:"), "{rendered}");
        assert!(rendered.contains("This fixes it because: this binds the name first"), "{rendered}");
        assert!(rendered.contains("Learn more: run `lagom explain names`"), "{rendered}");
        assert!(rendered.contains("note: check the spelling"), "{rendered}");
    }

    #[test]
    fn render_diagnostics_modes_differ_as_designed() {
        let src = "say mystery\n";
        let d = rich();
        let diags = std::slice::from_ref(&d);
        let student = render_diagnostics_in("prog.lagom", src, diags, Verbosity::Student);
        let normal = render_diagnostics_in("prog.lagom", src, diags, Verbosity::Normal);
        let expert = render_diagnostics_in("prog.lagom", src, diags, Verbosity::Expert);
        assert!(student.contains("To fix, write:") && student.contains("Learn more:"), "{student}");
        assert!(!normal.contains("To fix, write:") && !normal.contains("Learn more:"), "{normal}");
        assert!(normal.contains("A name must be bound before it is used."), "{normal}");
        assert!(normal.contains("note: check the spelling"), "{normal}");
        assert_eq!(expert, "E0344: I do not know `mystery`. at prog.lagom:1:5\n\n");
        assert!(!expert.contains("A name must be bound"), "{expert}");
    }

    #[test]
    fn render_diagnostics_joins_multiple_with_one_newline_each() {
        let src = "say mystery\n";
        let a = Diagnostic::error("E0344", "first", Span::new(0, 3));
        let b = Diagnostic::warning("W0332", "second", Span::new(4, 11));
        let out = render_diagnostics_in("prog.lagom", src, &[a, b], Verbosity::Expert);
        assert_eq!(out, "E0344: first at prog.lagom:1:1\n\nW0332: second at prog.lagom:1:5\n\n");
    }

    #[test]
    fn render_diagnostics_uses_one_based_lines_and_character_columns() {
        let src = "make x equal to 1\nsay \"caf\u{e9}\" and mystery\n";
        let start = src.find("mystery").unwrap();
        let d = Diagnostic::error("E0344", "unknown", Span::new(start, start + 7));
        let expert = render_diagnostics_in("f.lagom", src, std::slice::from_ref(&d), Verbosity::Expert);
        // `say "café" and ` is 15 characters (é counts as one) so `mystery` starts at column 16.
        assert_eq!(expert, "E0344: unknown at f.lagom:2:16\n\n");
    }
}
