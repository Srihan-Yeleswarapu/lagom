// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The browser face of the Lagom compiler and teaching interpreter.
//!
//! Everything here runs in-process: `check` and `run` take Lagom source as a string and never touch the network.
//! The pipeline is the same one `lagom_driver` runs for `lagom run --trace` (parse → check → HIR → MIR → verify → interpreter, dev mode so LOM failure reports are produced).
//! The driver itself is not used because it links the native Cranelift backend, which has no meaning on `wasm32-unknown-unknown`.
//!
//! Both entry points return a JSON document as a string; `web/runner.worker.js` parses it and the `web/src` modules render it.
//!
//! There is no `compile(source) -> { bytes, diagnostics }` entry point.
//! The module produces no bytecode or Wasm.
//! It runs programs on the interpreter, because the native backend (Cranelift) cannot target `wasm32-unknown-unknown`.
//! The API only takes and returns strings, so the module needs no serialization glue, and the same functions are unit-tested natively.

use lagom_diagnostics::{Diagnostic, Severity, SourceFile, Span, Verbosity};
use lagom_mir::MirProgram;
use serde::Serialize;
use wasm_bindgen::prelude::*;

/// The file name used in diagnostics for code typed into the browser editor.
const FILE_NAME: &str = "main.lagom";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticJson {
    code: String,
    severity: &'static str,
    message: String,
    /// 1-based line and column of the span start.
    line: usize,
    column: usize,
    /// 1-based line and column of the span end (exclusive).
    end_line: usize,
    end_column: usize,
    /// The student-mode teaching rendering (what / where / why / fix).
    rendered: String,
    explanation: Option<String>,
    fix: Option<String>,
    concept: Option<String>,
    notes: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckJson {
    ok: bool,
    diagnostics: Vec<DiagnosticJson>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunJson {
    /// `completed` | `failed` | `panicked` | `compile-error`.
    status: &'static str,
    /// Every line the program printed with `say` (and `ask` prompts), in order.
    output: Vec<String>,
    /// The failure message for `failed` / `panicked`.
    message: Option<String>,
    /// The LOM failure report (dev build) for `failed` / `panicked`.
    report: Option<String>,
    /// Compile-time diagnostics (errors for `compile-error`, warnings otherwise).
    diagnostics: Vec<DiagnosticJson>,
}

fn severity_name(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Note => "note",
    }
}

fn is_error(d: &Diagnostic) -> bool {
    matches!(d.severity, Severity::Error)
}

fn to_json(file: &SourceFile, d: &Diagnostic) -> DiagnosticJson {
    let (line, column) = file.line_col(d.span.start);
    let (end_line, end_column) = file.line_col(d.span.end);
    DiagnosticJson {
        code: d.code.to_string(),
        severity: severity_name(d.severity),
        message: d.message.clone(),
        line,
        column,
        end_line,
        end_column,
        rendered: Verbosity::Student.render(file, d),
        explanation: d.explanation.clone(),
        fix: d.fix.clone(),
        concept: d.concept.map(str::to_string),
        notes: d.notes.clone(),
    }
}

/// Run the front end.
/// On success returns the MIR and the non-fatal diagnostics (warnings); on failure returns the errors.
/// Mirrors `lagom_driver::pipeline`.
fn compile(src: &str) -> Result<(MirProgram, Vec<Diagnostic>), Vec<Diagnostic>> {
    let (program, parse_diags) = lagom_parser::parse(src);
    // The parser only emits errors, so any diagnostic stops the pipeline.
    if !parse_diags.is_empty() {
        return Err(parse_diags);
    }
    let checked = lagom_sema::check(&program, src);
    let diags = checked.diags.items.clone();
    if diags.iter().any(is_error) {
        return Err(diags.into_iter().filter(is_error).collect());
    }
    let mir = lagom_mir::lower(lagom_hir::lower(checked));
    if let Err(message) = lagom_mir::verify(&mir) {
        return Err(vec![Diagnostic {
            code: "internal",
            severity: Severity::Error,
            message: format!("internal compiler error (MIR verify): {message}"),
            span: Span::default(),
            explanation: None,
            fix: None,
            fix_why: None,
            concept: None,
            labels: Vec::new(),
            notes: Vec::new(),
        }]);
    }
    Ok((mir, diags))
}

fn to_json_list(src: &str, diags: &[Diagnostic]) -> Vec<DiagnosticJson> {
    let file = SourceFile::new(FILE_NAME, src);
    diags.iter().map(|d| to_json(&file, d)).collect()
}

fn to_json_string<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("serializing plain structs cannot fail")
}

/// Type-check a program without running it.
///
/// Returns JSON: `{ ok: boolean, diagnostics: [...] }`.
/// `ok` is false when any error was found; warnings alone keep it true.
#[wasm_bindgen]
pub fn check(source: &str) -> String {
    let json = match compile(source) {
        Ok((_, warnings)) => CheckJson {
            ok: true,
            diagnostics: to_json_list(source, &warnings),
        },
        Err(errors) => CheckJson {
            ok: false,
            diagnostics: to_json_list(source, &errors),
        },
    };
    to_json_string(&json)
}

/// Compile and run a program on the Lagom interpreter.
///
/// `stdin` is the text the program's `ask` statements read, one answer per line.
/// The browser cannot block a wasm call on user input, so the answers are supplied up front; an `ask` with no answer left fails with a clear message.
///
/// Returns JSON: `{ status, output, message, report, diagnostics }`.
#[wasm_bindgen]
pub fn run(source: &str, stdin: &str) -> String {
    let lines = stdin.lines().map(str::to_string).collect();
    to_json_string(&execute(source, lines, None))
}

#[wasm_bindgen]
extern "C" {
    /// Provided by the page's worker (`web/runner.worker.js`).
    /// Shows `prompt`, blocks until the user answers, and returns the answer, or `null` at end of input.
    /// `transcript` is the program output so far.
    #[wasm_bindgen(js_name = lagomAskLine)]
    fn js_ask_line(prompt: &str, transcript: &str) -> Option<String>;
}

/// Compile and run a program, pausing on each `ask` to get the answer from the page.
///
/// The browser worker blocks inside this call (`Atomics.wait`) while the user types an answer, so each `ask` pauses the program until it is answered.
/// An `ask` after the user says "no more input" fails with `end of input`.
///
/// Returns the same JSON shape as [`run`].
#[wasm_bindgen]
pub fn run_interactive(source: &str) -> String {
    let hook: lagom_interp::AskHook = Box::new(|prompt, transcript| {
        let joined = transcript.join("\n");
        js_ask_line(prompt, &joined)
    });
    to_json_string(&execute(source, Vec::new(), Some(hook)))
}

/// Shared run path.
/// `stdin` answers are used first; then `ask_hook`, if given.
fn execute(source: &str, stdin: Vec<String>, ask_hook: Option<lagom_interp::AskHook>) -> RunJson {
    match compile(source) {
        Err(errors) => RunJson {
            status: "compile-error",
            output: Vec::new(),
            message: None,
            report: None,
            diagnostics: to_json_list(source, &errors),
        },
        Ok((mut mir, warnings)) => {
            let has_entry = mir.items.iter().any(|i| {
                matches!(i, lagom_mir::MirItem::Main(f) if f.is_entry)
            });
            let diagnostics = to_json_list(source, &warnings);
            if !has_entry {
                RunJson {
                    status: "completed",
                    output: Vec::new(),
                    message: Some("This program has no top-level statements to run.".into()),
                    report: None,
                    diagnostics,
                }
            } else {
                let mut it = lagom_interp::Interp::dev(&mut mir);
                it.host.stdin = stdin;
                it.host.ask_hook = ask_hook;
                let outcome = it.run(&mir, source);
                let output = it.host.stdout.clone();
                let (status, message, report) = match outcome {
                    lagom_interp::RunOutcome::Completed => ("completed", None, None),
                    lagom_interp::RunOutcome::Failed { message, report } => {
                        ("failed", Some(message), report)
                    }
                    lagom_interp::RunOutcome::Panicked { message, report } => {
                        ("panicked", Some(message), report)
                    }
                };
                RunJson { status, output, message, report, diagnostics }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).expect("valid JSON")
    }

    #[test]
    fn runs_hello_world() {
        let v = parse(&run("say \"Hello from Lagom\"\n", ""));
        assert_eq!(v["status"], "completed");
        assert_eq!(v["output"][0], "Hello from Lagom");
    }

    #[test]
    fn feeds_ask_from_stdin_lines() {
        let src = "make name equal to ask \"Who is it? \"\nsay \"Hello, {name}\"\n";
        let v = parse(&run(src, "Ada\n"));
        assert_eq!(v["status"], "completed", "{v}");
        let last = v["output"].as_array().unwrap().last().unwrap();
        assert_eq!(last, "Hello, Ada");
    }

    #[test]
    fn ask_without_input_fails_with_message() {
        let v = parse(&run("make name equal to ask \"Who? \"\nsay name\n", ""));
        assert_eq!(v["status"], "panicked", "{v}");
        assert!(v["message"].as_str().unwrap().contains("end of input"));
    }

    #[test]
    fn reports_compile_error_with_position() {
        let src = "say \"ok\"\nsay undefined_name\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "compile-error", "{v}");
        let d = &v["diagnostics"][0];
        assert_eq!(d["severity"], "error");
        assert_eq!(d["line"], 2);
        assert!(!d["rendered"].as_str().unwrap().is_empty());
    }

    #[test]
    fn check_accepts_valid_and_rejects_invalid() {
        assert_eq!(parse(&check("say \"hi\"\n"))["ok"], true);
        let bad = parse(&check("say (\n"));
        assert_eq!(bad["ok"], false);
        assert!(!bad["diagnostics"].as_array().unwrap().is_empty());
    }

    /// A hook that answers from a queue, like the page does, and records each (prompt, transcript) pair it was asked with.
    fn scripted(answers: Vec<&'static str>, seen: std::rc::Rc<std::cell::RefCell<Vec<String>>>) -> lagom_interp::AskHook {
        let mut queue: std::collections::VecDeque<&'static str> = answers.into();
        Box::new(move |prompt, transcript| {
            seen.borrow_mut().push(format!("{prompt}|{}", transcript.len()));
            queue.pop_front().map(str::to_string)
        })
    }

    #[test]
    fn interactive_asks_drive_later_output() {
        let src = "make a equal to ask \"First? \"\nmake b equal to ask \"Second? \"\nmake total equal to a plus b\nsay \"sum is {total}\"\n";
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(src, Vec::new(), Some(scripted(vec!["2", "3"], seen.clone())))).unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        // `ask` gives text, so `plus` joins the two answers: "2" then "3".
        assert_eq!(v["output"].as_array().unwrap().last().unwrap(), "sum is 23");
        assert_eq!(seen.borrow().len(), 2);
    }

    #[test]
    fn interactive_ask_after_no_more_input_fails() {
        let src = "make a equal to ask \"First? \"\nmake b equal to ask \"Second? \"\nsay b\n";
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(src, Vec::new(), Some(scripted(vec!["only"], seen)))).unwrap();
        assert_eq!(v["status"], "panicked", "{v}");
        assert!(v["message"].as_str().unwrap().contains("end of input"));
    }

    #[test]
    fn empty_program_has_nothing_to_run() {
        let v = parse(&run("", ""));
        assert_eq!(v["status"], "completed");
        assert!(v["output"].as_array().unwrap().is_empty());
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use lagom_diagnostics::{Diagnostic, Severity, SourceFile, Span, Verbosity};
    use lagom_interp::AskHook;
    use lagom_mir::MirItem;
    use serde_json::{json, Value};
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    const DIAG_KEYS: &str = "code,column,concept,endColumn,endLine,explanation,fix,line,message,notes,rendered,severity";

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).expect("valid JSON")
    }

    fn keys(v: &Value) -> String {
        let mut ks: Vec<String> = v
            .as_object()
            .expect("JSON object")
            .keys()
            .cloned()
            .collect();
        ks.sort();
        ks.join(",")
    }

    // check(): document shape, diagnostics, spans, warnings

    #[test]
    fn check_valid_program_has_exact_json_shape() {
        let v = parse(&check("say \"hi\"\n"));
        assert_eq!(keys(&v), "diagnostics,ok");
        assert_eq!(v["ok"], true);
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn check_unknown_name_reports_all_fields() {
        let v = parse(&check("say nope\n"));
        assert_eq!(v["ok"], false);
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1);
        let d = &diags[0];
        assert_eq!(keys(d), DIAG_KEYS);
        assert_eq!(d["code"], "E0344");
        assert_eq!(d["severity"], "error");
        assert_eq!(d["message"], "I do not know what `nope` is. Make it first with `make`.");
        assert_eq!(d["line"], 1);
        assert_eq!(d["column"], 5);
        assert_eq!(d["endLine"], 1);
        assert_eq!(d["endColumn"], 9);
        assert_eq!(
            d["explanation"],
            "Names must be made with `make` (or come from `takes`, `using`, or a loop) before they are used."
        );
        assert!(d["fix"].is_null());
        assert!(d["concept"].is_null());
        assert_eq!(d["notes"], json!([]));
        let rendered = d["rendered"].as_str().unwrap();
        assert!(rendered.contains("ERROR on line 1"), "{rendered}");
        assert!(rendered.contains("say nope"), "{rendered}");
        assert!(rendered.contains("^^^^"), "{rendered}");
    }

    #[test]
    fn check_lexer_error_carries_teach_hint() {
        let v = parse(&check("say 'hi'\n"));
        assert_eq!(v["ok"], false);
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 2);
        let d = &diags[0];
        assert_eq!(keys(d), DIAG_KEYS);
        assert_eq!(d["code"], "E0104");
        assert_eq!(d["severity"], "error");
        assert_eq!(d["message"], "I do not recognize the character `'`.");
        assert_eq!(d["line"], 1);
        assert_eq!(d["column"], 5);
        assert_eq!(d["endLine"], 1);
        assert_eq!(d["endColumn"], 6);
        assert_eq!(d["explanation"], "Text in Lagom is written with double quotes.");
        assert_eq!(d["fix"], "say \"hello\"");
        assert!(d["concept"].is_null());
        assert_eq!(d["notes"], json!([]));
        let rendered = d["rendered"].as_str().unwrap();
        assert!(rendered.contains("To fix, write:"), "{rendered}");
        assert!(rendered.contains("This fixes it because:"), "{rendered}");
        let second = &diags[1];
        assert_eq!(second["message"], "I do not recognize the character `'`.");
        assert_eq!(second["column"], 8);
        assert_eq!(second["endColumn"], 9);
    }

    #[test]
    fn check_parser_error_at_end_of_line() {
        let v = parse(&check("say (\n"));
        assert_eq!(v["ok"], false);
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1);
        let d = &diags[0];
        assert_eq!(keys(d), DIAG_KEYS);
        assert_eq!(d["code"], "E0205");
        assert_eq!(d["severity"], "error");
        assert_eq!(d["message"], "I expected a value here.");
        assert_eq!(d["line"], 1);
        assert_eq!(d["column"], 6);
        assert_eq!(d["endLine"], 1);
        assert_eq!(d["endColumn"], 6);
        assert!(d["explanation"].is_null());
        assert!(d["fix"].is_null());
        assert!(d["concept"].is_null());
        assert_eq!(d["notes"], json!(["found: end of line"]));
        assert!(d["rendered"].as_str().unwrap().contains("ERROR on line 1"));
    }

    #[test]
    fn check_type_error_explanation() {
        let v = parse(&check("make x equal to 1 plus \"a\"\n"));
        assert_eq!(v["ok"], false);
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1);
        let d = &diags[0];
        assert_eq!(d["code"], "E0357");
        assert_eq!(d["severity"], "error");
        assert_eq!(d["message"], "Arithmetic needs numbers, but the right side is text.");
        assert_eq!(d["line"], 1);
        assert_eq!(d["column"], 24);
        assert_eq!(d["endLine"], 1);
        assert_eq!(d["endColumn"], 27);
        assert_eq!(d["explanation"], "`plus` works on numbers and decimals.");
        assert!(d["fix"].is_null());
        assert!(d["concept"].is_null());
        assert_eq!(d["notes"], json!([]));
    }

    #[test]
    fn check_unknown_name_suggestion_exposes_fix() {
        let v = parse(&check("make score equal to 1\nsay scoer\n"));
        assert_eq!(v["ok"], false);
        let d = &v["diagnostics"][0];
        assert_eq!(d["code"], "E0344");
        assert_eq!(d["line"], 2);
        assert_eq!(d["column"], 5);
        assert_eq!(d["endLine"], 2);
        assert_eq!(d["endColumn"], 10);
        assert_eq!(d["fix"], "did you mean `score`?");
        assert!(d["explanation"].as_str().unwrap().contains("Names must be made"));
        let rendered = d["rendered"].as_str().unwrap();
        assert!(
            rendered.contains("This fixes it because: `score` is a name this scope already has"),
            "{rendered}"
        );
        assert_eq!(keys(d), DIAG_KEYS);
    }

    #[test]
    fn check_multiple_errors_keep_order() {
        let v = parse(&check("say nope\nsay nada\n"));
        assert_eq!(v["ok"], false);
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 2);
        assert!(diags[0]["message"].as_str().unwrap().contains("`nope`"));
        assert_eq!(diags[0]["line"], 1);
        assert_eq!(diags[0]["column"], 5);
        assert_eq!(diags[0]["endColumn"], 9);
        assert!(diags[1]["message"].as_str().unwrap().contains("`nada`"));
        assert_eq!(diags[1]["line"], 2);
        assert_eq!(diags[1]["column"], 5);
        assert_eq!(diags[1]["endColumn"], 9);
    }

    #[test]
    fn check_lexer_errors_across_lines() {
        let v = parse(&check("say @\nsay $\n"));
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0]["code"], "E0104");
        assert_eq!(diags[0]["message"], "I do not recognize the character `@`.");
        assert_eq!(diags[0]["line"], 1);
        assert_eq!(diags[0]["column"], 5);
        assert_eq!(diags[0]["endColumn"], 6);
        assert_eq!(diags[1]["message"], "I do not recognize the character `$`.");
        assert_eq!(diags[1]["line"], 2);
        assert_eq!(diags[1]["column"], 5);
        assert_eq!(diags[1]["endColumn"], 6);
    }

    #[test]
    fn check_unicode_columns_are_char_based() {
        let src = "make xs equal to a list of \"caf\u{e9}\", nope\n";
        let v = parse(&check(src));
        assert_eq!(v["ok"], false);
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1);
        let d = &diags[0];
        assert_eq!(d["code"], "E0344");
        assert_eq!(d["line"], 1);
        assert_eq!(d["column"], 36);
        assert_eq!(d["endLine"], 1);
        assert_eq!(d["endColumn"], 40);
        assert!(d["rendered"].as_str().unwrap().contains("caf\u{e9}"));
    }

    #[test]
    fn check_warning_keeps_ok_true() {
        let v = parse(&check("make result equal to 5\nsay result\n"));
        assert_eq!(v["ok"], true, "{v}");
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1, "{v}");
        let d = &diags[0];
        assert_eq!(d["code"], "W0332");
        assert_eq!(d["severity"], "warning");
        assert_eq!(
            d["message"],
            "`result` is the special name that `attempt` binds \u{2014} this shadowing is allowed but can confuse readers."
        );
        assert_eq!(d["line"], 1);
        assert_eq!(d["column"], 6);
        assert_eq!(d["endLine"], 1);
        assert_eq!(d["endColumn"], 13);
        assert!(d["explanation"].is_null());
        assert!(d["fix"].is_null());
        assert!(d["concept"].is_null());
        assert_eq!(d["notes"], json!(["a different name would read more clearly"]));
        let rendered = d["rendered"].as_str().unwrap();
        assert!(rendered.contains("WARNING on line 1"), "{rendered}");
        assert!(
            rendered.contains("note: a different name would read more clearly"),
            "{rendered}"
        );
    }

    #[test]
    fn check_filters_warnings_when_error_exists() {
        let v = parse(&check("make result equal to 1\nsay nope\n"));
        assert_eq!(v["ok"], false);
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1, "warnings must be dropped when errors exist: {v}");
        assert_eq!(diags[0]["code"], "E0344");
        assert_eq!(diags[0]["severity"], "error");
    }

    #[test]
    fn check_empty_and_comment_only_sources() {
        for src in ["", "# only a comment\n"] {
            let v = parse(&check(src));
            assert_eq!(v["ok"], true, "{src:?}: {v}");
            assert_eq!(v["diagnostics"], json!([]), "{src:?}");
        }
    }

    #[test]
    fn check_does_not_execute_side_effects() {
        for src in [
            "say 1 divided by 0\n",
            "check that 1 is equal to 2\n",
            "make a equal to ask \"Q? \"\n",
        ] {
            let v = parse(&check(src));
            assert_eq!(v["ok"], true, "{src:?}: {v}");
            assert_eq!(v["diagnostics"], json!([]), "{src:?}");
        }
    }

    // run(): completed, failed, panicked, compile-error

    #[test]
    fn run_completed_program_has_exact_json_shape() {
        let v = parse(&run("say \"hello\"\n", ""));
        assert_eq!(keys(&v), "diagnostics,message,output,report,status");
        assert_eq!(v["status"], "completed");
        assert_eq!(v["output"], json!(["hello"]));
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_prints_multiple_lines_in_order() {
        let src = "make n equal to 3\nsay \"n is {n}\"\nsay n times 2\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "completed");
        assert_eq!(v["output"], json!(["n is 3", "6"]));
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_without_any_say_has_empty_output() {
        let v = parse(&run("make x equal to 1\n", ""));
        assert_eq!(v["status"], "completed");
        assert_eq!(v["output"], json!([]));
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
    }

    #[test]
    fn run_ask_prompts_interleave_with_output() {
        let src = "make a equal to ask \"A? \"\nsay \"first {a}\"\nmake b equal to ask \"B? \"\nsay \"second {b}\"\n";
        let v = parse(&run(src, "one\ntwo\n"));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(
            v["output"],
            json!(["A? ", "first one", "B? ", "second two"])
        );
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_stdin_answer_without_trailing_newline() {
        let src = "make name equal to ask \"Who? \"\nsay \"Hello, {name}\"\n";
        let v = parse(&run(src, "Ada"));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["Who? ", "Hello, Ada"]));
    }

    #[test]
    fn run_stdin_strips_crlf() {
        let src = "make name equal to ask \"Who? \"\nsay \"Hello, {name}\"\n";
        let v = parse(&run(src, "Ada\r\n"));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["Who? ", "Hello, Ada"]));
    }

    #[test]
    fn run_stdin_empty_line_is_an_answer() {
        let src = "make name equal to ask \"Who? \"\nsay \"hi{name}!\"\n";
        let v = parse(&run(src, "\n"));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["Who? ", "hi!"]));
    }

    #[test]
    fn run_extra_stdin_lines_are_ignored() {
        let src = "make name equal to ask \"Who? \"\nsay \"Hello, {name}\"\n";
        let v = parse(&run(src, "one\ntwo\n"));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["Who? ", "Hello, one"]));
        assert!(v["message"].is_null());
    }

    #[test]
    fn run_partial_stdin_panics_on_next_ask() {
        let src = "make a equal to ask \"A? \"\nmake b equal to ask \"B? \"\nsay b\n";
        let v = parse(&run(src, "one\n"));
        assert_eq!(v["status"], "panicked", "{v}");
        assert_eq!(
            v["message"],
            "panicked on line 2: `ask` reached the end of input."
        );
        assert_eq!(v["output"], json!(["A? ", "B? "]));
        assert!(v["report"].as_str().unwrap().contains("\u{2014} what happened \u{2014}"));
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_division_by_zero_panics() {
        let src = "make d equal to 0\nsay 1 divided by d\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "panicked", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(
            v["message"],
            "panicked on line 2: cannot divide by zero."
        );
        let report = v["report"].as_str().unwrap();
        assert!(report.contains("\u{2014} what happened \u{2014}"), "{report}");
        assert!(report.contains("it failed with: cannot divide by zero."), "{report}");
        assert!(report.contains("dividing by zero"), "{report}");
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_index_past_end_panics() {
        let src = "make xs equal to a list of 1, 2\nsay xs at 5\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "panicked", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(
            v["message"],
            "panicked on line 2: index 5 is past the end of this list (2 items)."
        );
        let report = v["report"].as_str().unwrap();
        assert!(report.contains("counts from 0"), "{report}");
    }

    #[test]
    fn run_negative_index_panics() {
        let src = "make xs equal to a list of 1\nmake changing i equal to 0\ndecrease i by 1\nsay xs at i\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "panicked", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(
            v["message"],
            "panicked on line 4: a list index cannot be negative, but this is -1."
        );
    }

    #[test]
    fn run_failed_check_panics() {
        let v = parse(&run("check that 1 is equal to 2\n", ""));
        assert_eq!(v["status"], "panicked", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(
            v["message"],
            "panicked on line 1: check failed: is equal to (left = 1, right = 2)"
        );
        assert!(v["report"].as_str().unwrap().contains("\u{2014} what happened \u{2014}"));
    }

    #[test]
    fn run_overflow_panics() {
        let v = parse(&run("say 9223372036854775807 plus 1\n", ""));
        assert_eq!(v["status"], "panicked", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(
            v["message"],
            "panicked on line 1: a number grew past its largest possible value (overflow)."
        );
        assert!(v["report"].as_str().unwrap().contains("64-bit"));
    }

    #[test]
    fn run_remainder_of_zero_panics() {
        let v = parse(&run("say 5 remainder of 0\n", ""));
        assert_eq!(v["status"], "panicked", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(
            v["message"],
            "panicked on line 1: cannot take the remainder of zero."
        );
        assert!(v["report"].as_str().unwrap().contains("dividing by zero"));
    }

    #[test]
    fn run_supervised_task_failure_is_failed_status() {
        let src = "start a task\n    fail with \"task boom\"\nwait for all tasks\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "failed", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(v["message"], "task boom");
        let report = v["report"].as_str().unwrap();
        assert!(report.contains("\u{2014} what happened \u{2014}"), "{report}");
        assert!(report.contains("it failed with: task boom"), "{report}");
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_keep_going_task_failure_is_consumed() {
        let src = "start a task keep going\n    fail with \"ignored\"\nwait for all tasks\nsay \"survived\"\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["survived"]));
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_attempt_if_it_fails_catches_problem() {
        let src = "attempt number from \"abc\" if it fails then\n    say problem\notherwise\n    say result\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(
            v["output"],
            json!(["\"abc\" is not a number \u{2014} a number is digits, maybe starting with a minus."])
        );
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_attempt_success_binds_result() {
        let src = "attempt number from \"42\" if it fails then\n    say problem\notherwise\n    say result\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["42"]));
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_compile_error_has_exact_shape() {
        let v = parse(&run("say nope\n", ""));
        assert_eq!(keys(&v), "diagnostics,message,output,report,status");
        assert_eq!(v["status"], "compile-error");
        assert_eq!(v["output"], json!([]));
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0]["code"], "E0344");
        assert_eq!(diags[0]["severity"], "error");
        assert_eq!(diags[0]["line"], 1);
        assert_eq!(diags[0]["column"], 5);
        assert_eq!(keys(&diags[0]), DIAG_KEYS);
    }

    #[test]
    fn run_compile_error_never_runs_earlier_statements() {
        let src = "say \"hello\"\nsay nope\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "compile-error", "{v}");
        assert_eq!(v["output"], json!([]), "nothing runs when checking fails");
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0]["line"], 2);
    }

    #[test]
    fn run_compile_error_filters_warnings() {
        let v = parse(&run("make result equal to 1\nsay nope\n", ""));
        assert_eq!(v["status"], "compile-error", "{v}");
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1, "{v}");
        assert_eq!(diags[0]["code"], "E0344");
        assert_eq!(diags[0]["severity"], "error");
    }

    #[test]
    fn run_empty_program_reports_no_entry() {
        let v = parse(&run("", ""));
        assert_eq!(v["status"], "completed");
        assert_eq!(v["output"], json!([]));
        assert_eq!(v["message"], "This program has no top-level statements to run.");
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_comment_only_reports_no_entry() {
        let v = parse(&run("# just a note\n", ""));
        assert_eq!(v["status"], "completed");
        assert_eq!(v["output"], json!([]));
        assert_eq!(v["message"], "This program has no top-level statements to run.");
        assert!(v["report"].is_null());
    }

    #[test]
    fn run_function_only_reports_no_entry() {
        let src = "function f\n    returns a number\n    gives back 1\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(v["message"], "This program has no top-level statements to run.");
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_test_only_does_not_run_tests() {
        let src = "test \"t\"\n    check that 1 is equal to 1\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(v["message"], "This program has no top-level statements to run.");
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_script_with_tests_runs_script_only() {
        let src = "function double\n    takes number called n\n    returns a number\n    gives back n times 2\n\ntest \"doubling\"\n    check that double 2 is equal to 4\n\nsay double 4\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["8"]));
        assert!(v["message"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
    }

    #[test]
    fn run_includes_warnings_in_diagnostics() {
        let src = "make result equal to 5\nsay result\n";
        let v = parse(&run(src, ""));
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["5"]));
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        let diags = v["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1, "{v}");
        assert_eq!(diags[0]["code"], "W0332");
        assert_eq!(diags[0]["severity"], "warning");
        assert_eq!(diags[0]["line"], 1);
        assert_eq!(diags[0]["column"], 6);
    }

    // execute(): interactive ask hooks and stdin precedence

    fn recording_hook(
        answers: Vec<&'static str>,
        seen: Rc<RefCell<Vec<(String, Vec<String>)>>>,
    ) -> AskHook {
        let mut queue: VecDeque<&'static str> = answers.into();
        Box::new(move |prompt: &str, transcript: &[String]| -> Option<String> {
            seen.borrow_mut().push((prompt.to_string(), transcript.to_vec()));
            queue.pop_front().map(str::to_string)
        })
    }

    #[test]
    fn interactive_hook_sees_prompts_and_prior_transcripts() {
        let src = "say \"before\"\nmake a equal to ask \"Q1? \"\nsay \"got {a}\"\nmake b equal to ask \"Q2? \"\nsay \"got {b}\"\n";
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            src,
            Vec::new(),
            Some(recording_hook(vec!["first", "second"], seen.clone())),
        ))
        .unwrap();
        assert_eq!(keys(&v), "diagnostics,message,output,report,status");
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(
            v["output"],
            json!(["before", "Q1? ", "got first", "Q2? ", "got second"])
        );
        assert!(v["message"].is_null());
        assert!(v["report"].is_null());
        assert_eq!(v["diagnostics"], json!([]));
        assert_eq!(
            *seen.borrow(),
            vec![
                ("Q1? ".to_string(), vec!["before".to_string()]),
                (
                    "Q2? ".to_string(),
                    vec!["before".to_string(), "Q1? ".to_string(), "got first".to_string()]
                ),
            ]
        );
    }

    #[test]
    fn interactive_hook_runs_only_after_stdin_is_exhausted() {
        let src = "make a equal to ask \"Q1? \"\nsay \"A: {a}\"\nmake b equal to ask \"Q2? \"\nsay \"B: {b}\"\n";
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            src,
            vec!["from stdin".to_string()],
            Some(recording_hook(vec!["from hook"], seen.clone())),
        ))
        .unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(
            v["output"],
            json!(["Q1? ", "A: from stdin", "Q2? ", "B: from hook"])
        );
        assert_eq!(
            *seen.borrow(),
            vec![(
                "Q2? ".to_string(),
                vec!["Q1? ".to_string(), "A: from stdin".to_string()]
            )]
        );
    }

    #[test]
    fn interactive_hook_returns_none_fails_at_that_ask() {
        let src = "make a equal to ask \"Q1? \"\nmake b equal to ask \"Q2? \"\nsay b\n";
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            src,
            Vec::new(),
            Some(recording_hook(vec!["only"], seen.clone())),
        ))
        .unwrap();
        assert_eq!(v["status"], "panicked", "{v}");
        assert_eq!(
            v["message"],
            "panicked on line 2: `ask` reached the end of input."
        );
        assert_eq!(v["output"], json!(["Q1? ", "Q2? "]));
        assert!(v["report"].as_str().unwrap().contains("\u{2014} what happened \u{2014}"));
        assert_eq!(v["diagnostics"], json!([]));
        assert_eq!(seen.borrow().len(), 2);
    }

    #[test]
    fn interactive_hook_accepts_empty_answer() {
        let src = "make a equal to ask \"Q? \"\nsay \"x{a}y\"\n";
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            src,
            Vec::new(),
            Some(recording_hook(vec![""], seen)),
        ))
        .unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["Q? ", "xy"]));
        assert!(v["message"].is_null());
    }

    #[test]
    fn interactive_hook_accepts_unicode_answer() {
        let src = "make a equal to ask \"Q? \"\nsay \"hi {a}\"\n";
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            src,
            Vec::new(),
            Some(recording_hook(vec!["Zo\u{eb}"], seen)),
        ))
        .unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["Q? ", "hi Zo\u{eb}"]));
    }

    #[test]
    fn interactive_hook_not_called_without_any_ask() {
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            "say \"done\"\n",
            Vec::new(),
            Some(recording_hook(vec!["unused"], seen.clone())),
        ))
        .unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["done"]));
        assert!(seen.borrow().is_empty(), "the hook must never run without an ask");
    }

    #[test]
    fn interactive_hook_not_called_on_compile_error() {
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            "say nope\n",
            Vec::new(),
            Some(recording_hook(vec!["unused"], seen.clone())),
        ))
        .unwrap();
        assert_eq!(v["status"], "compile-error", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(v["diagnostics"].as_array().unwrap().len(), 1);
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn interactive_hook_not_called_without_top_level_statements() {
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            "function f\n    returns a number\n    gives back 1\n",
            Vec::new(),
            Some(recording_hook(vec!["unused"], seen.clone())),
        ))
        .unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!([]));
        assert_eq!(v["message"], "This program has no top-level statements to run.");
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn interactive_first_ask_gets_an_empty_transcript() {
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            "make reply equal to ask \"Q? \"\nsay reply\n",
            Vec::new(),
            Some(recording_hook(vec!["x"], seen.clone())),
        ))
        .unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(v["output"], json!(["Q? ", "x"]));
        assert_eq!(seen.borrow().len(), 1);
        assert_eq!(seen.borrow()[0].0, "Q? ");
        assert!(seen.borrow()[0].1.is_empty());
    }

    #[test]
    fn interactive_multiple_asks_call_hook_once_per_ask() {
        let src = "make a equal to ask \"1? \"\nmake b equal to ask \"2? \"\nmake c equal to ask \"3? \"\nsay \"{a}-{b}-{c}\"\n";
        let seen: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let v = serde_json::to_value(execute(
            src,
            Vec::new(),
            Some(recording_hook(vec!["a", "b", "c"], seen.clone())),
        ))
        .unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        assert_eq!(
            v["output"],
            json!(["1? ", "2? ", "3? ", "a-b-c"])
        );
        let seen = seen.borrow();
        assert_eq!(seen.len(), 3);
        assert_eq!(
            seen.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            vec!["1? ", "2? ", "3? "]
        );
        assert_eq!(seen[0].1, Vec::<String>::new());
        assert_eq!(seen[1].1, vec!["1? ".to_string()]);
        assert_eq!(seen[2].1, vec!["1? ".to_string(), "2? ".to_string()]);
    }

    #[test]
    fn execute_without_hook_matches_run_with_stdin() {
        let src = "make a equal to ask \"A? \"\nsay a\n";
        let via_execute =
            serde_json::to_value(execute(src, vec!["Ada".to_string()], None)).unwrap();
        assert_eq!(via_execute, parse(&run(src, "Ada\n")));
    }

    #[test]
    fn execute_without_hook_matches_run_without_stdin() {
        let src = "say \"ok\"\n";
        let via_execute = serde_json::to_value(execute(src, Vec::new(), None)).unwrap();
        assert_eq!(via_execute, parse(&run(src, "")));
    }

    // internal JSON helpers

    #[test]
    fn severity_name_maps_each_severity() {
        assert_eq!(severity_name(Severity::Error), "error");
        assert_eq!(severity_name(Severity::Warning), "warning");
        assert_eq!(severity_name(Severity::Note), "note");
    }

    #[test]
    fn is_error_true_only_for_error_severity() {
        assert!(is_error(&Diagnostic::error("E0104", "m", Span::new(0, 1))));
        assert!(!is_error(&Diagnostic::warning("W0332", "m", Span::new(0, 1))));
        let mut note = Diagnostic::error("E0104", "m", Span::new(0, 1));
        note.severity = Severity::Note;
        assert!(!is_error(&note));
    }

    #[test]
    fn to_json_maps_every_field_and_span() {
        let src = "abc\ndef\n";
        let file = SourceFile::new(FILE_NAME, src);
        let d = Diagnostic::error("E0104", "bad", Span::new(2, 5))
            .with_explanation("why")
            .with_fix("do x")
            .with_fix_why("because")
            .with_concept("loops")
            .with_label(Span::new(6, 7), "made here")
            .with_note("first note")
            .with_note("second note");
        let j = to_json(&file, &d);
        assert_eq!(j.code, "E0104");
        assert_eq!(j.severity, "error");
        assert_eq!(j.message, "bad");
        assert_eq!((j.line, j.column, j.end_line, j.end_column), (1, 3, 2, 2));
        assert_eq!(j.explanation.as_deref(), Some("why"));
        assert_eq!(j.fix.as_deref(), Some("do x"));
        assert_eq!(j.concept.as_deref(), Some("loops"));
        assert_eq!(j.notes, vec!["first note".to_string(), "second note".to_string()]);
        assert_eq!(j.rendered, Verbosity::Student.render(&file, &d));
        assert!(j.rendered.contains("made here:"), "{}", j.rendered);
        assert!(j.rendered.contains("To fix, write:"), "{}", j.rendered);
        assert!(j.rendered.contains("This fixes it because: because"), "{}", j.rendered);
        assert!(j.rendered.contains("Learn more: run `lagom explain loops`"), "{}", j.rendered);
        assert!(j.rendered.contains("note: first note"), "{}", j.rendered);
        assert!(j.rendered.contains("note: second note"), "{}", j.rendered);
        let v = serde_json::to_value(&j).unwrap();
        assert_eq!(keys(&v), DIAG_KEYS);
        assert!(v.get("fixWhy").is_none());
        assert!(v.get("labels").is_none());
    }

    #[test]
    fn to_json_reports_warning_and_note_severities() {
        let file = SourceFile::new(FILE_NAME, "say x\n");
        let w = to_json(&file, &Diagnostic::warning("W0332", "careful", Span::new(4, 5)));
        assert_eq!(w.severity, "warning");
        assert_eq!(w.code, "W0332");
        let mut note = Diagnostic::error("E0104", "heads up", Span::new(4, 5));
        note.severity = Severity::Note;
        let n = to_json(&file, &note);
        assert_eq!(n.severity, "note");
        assert_eq!(n.code, "E0104");
    }

    #[test]
    fn to_json_handles_span_at_end_of_file() {
        let file = SourceFile::new(FILE_NAME, "abc");
        let j = to_json(&file, &Diagnostic::error("E0104", "at end", Span::new(3, 3)));
        assert_eq!((j.line, j.column, j.end_line, j.end_column), (1, 4, 1, 4));
        assert!(j.rendered.contains("abc"), "{}", j.rendered);
        assert!(j.rendered.contains('^'), "{}", j.rendered);
    }

    #[test]
    fn to_json_handles_empty_source_span() {
        let file = SourceFile::new(FILE_NAME, "");
        let j = to_json(&file, &Diagnostic::error("E0104", "empty", Span::new(0, 0)));
        assert_eq!((j.line, j.column, j.end_line, j.end_column), (1, 1, 1, 1));
        assert!(j.rendered.contains("ERROR on line 1"), "{}", j.rendered);
    }

    #[test]
    fn to_json_counts_unicode_columns() {
        let src = "caf\u{e9} nope\n";
        let start = src.find("nope").unwrap();
        let file = SourceFile::new(FILE_NAME, src);
        let j = to_json(
            &file,
            &Diagnostic::error("E0344", "unknown", Span::new(start, start + 4)),
        );
        assert_eq!((j.line, j.column, j.end_line, j.end_column), (1, 6, 1, 10));
    }

    #[test]
    fn to_json_list_keeps_order() {
        let src = "say nope\nsay nada\n";
        let d1 = Diagnostic::error("E0344", "first", Span::new(4, 8));
        let d2 = Diagnostic::error("E0344", "second", Span::new(13, 17));
        let list = to_json_list(src, &[d1, d2]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].message, "first");
        assert_eq!((list[0].line, list[0].column), (1, 5));
        assert_eq!(list[1].message, "second");
        assert_eq!((list[1].line, list[1].column), (2, 5));
        assert!(list[0].rendered.contains("ERROR on line 1"));
        assert!(list[1].rendered.contains("ERROR on line 2"));
    }

    #[test]
    fn to_json_string_escapes_and_roundtrips() {
        let value = CheckJson {
            ok: true,
            diagnostics: vec![DiagnosticJson {
                code: "E0104".to_string(),
                severity: "error",
                message: "say \"hi\"\nnext \\ caf\u{e9} \u{1}".to_string(),
                line: 2,
                column: 3,
                end_line: 4,
                end_column: 5,
                rendered: "line1\nline2".to_string(),
                explanation: Some("because \"quote\"".to_string()),
                fix: None,
                concept: Some("loops".to_string()),
                notes: vec!["n1".to_string()],
            }],
        };
        let raw = to_json_string(&value);
        assert!(!raw.contains('\n'), "JSON must escape newlines: {raw}");
        assert!(raw.contains("\\\"hi\\\""), "{raw}");
        assert!(raw.contains("\\n"), "{raw}");
        assert!(raw.contains("\\\\ caf\u{e9}"), "{raw}");
        let parsed = parse(&raw);
        assert_eq!(parsed["ok"], true);
        let d = &parsed["diagnostics"][0];
        assert_eq!(d["message"].as_str().unwrap(), value.diagnostics[0].message.as_str());
        assert_eq!(d["line"], 2);
        assert_eq!(d["column"], 3);
        assert_eq!(d["endLine"], 4);
        assert_eq!(d["endColumn"], 5);
        assert_eq!(d["rendered"], "line1\nline2");
        assert_eq!(d["explanation"], "because \"quote\"");
        assert!(d["fix"].is_null());
        assert_eq!(d["concept"], "loops");
        assert_eq!(d["notes"], json!(["n1"]));
    }

    // compile(): stage ordering, warning retention, and entry detection

    #[test]
    fn compile_returns_mir_on_clean_program() {
        let (mir, warnings) = compile("say 1\n").expect("clean program compiles");
        assert!(warnings.is_empty());
        assert!(mir
            .items
            .iter()
            .any(|i| matches!(i, MirItem::Main(f) if f.is_entry)));
    }

    #[test]
    fn compile_keeps_warnings_without_errors() {
        let (_, warnings) = compile("make result equal to 5\n").expect("warning-only program compiles");
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, "W0332");
        assert_eq!(warnings[0].severity, Severity::Warning);
    }

    #[test]
    fn compile_filters_warnings_when_errors_exist() {
        let errors = match compile("make result equal to 1\nsay nope\n") {
            Err(e) => e,
            Ok(_) => panic!("expected a type error"),
        };
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].code, "E0344");
        assert!(errors.iter().all(is_error));
    }

    #[test]
    fn compile_parse_error_short_circuits() {
        let errors = match compile("say (\n") {
            Err(e) => e,
            Ok(_) => panic!("expected a parse error"),
        };
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].code, "E0205");
    }

    #[test]
    fn compile_sema_error_short_circuits() {
        let errors = match compile("make x equal to 1 plus \"a\"\n") {
            Err(e) => e,
            Ok(_) => panic!("expected a type error"),
        };
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].code, "E0357");
        assert!(errors.iter().all(is_error));
    }

    #[test]
    fn compile_library_has_no_entry() {
        let (mir, warnings) = compile("function f\n    returns a number\n    gives back 1\n")
            .expect("library compiles");
        assert!(warnings.is_empty());
        assert!(!mir
            .items
            .iter()
            .any(|i| matches!(i, MirItem::Main(f) if f.is_entry)));
        assert!(mir
            .items
            .iter()
            .any(|i| matches!(i, MirItem::Function(f) if f.name == "f")));
    }

    #[test]
    fn compile_test_only_has_tests_and_no_entry() {
        let (mir, warnings) = compile("test \"t\"\n    check that 1 is equal to 1\n")
            .expect("test-only program compiles");
        assert!(warnings.is_empty());
        assert!(!mir
            .items
            .iter()
            .any(|i| matches!(i, MirItem::Main(f) if f.is_entry)));
        assert!(mir.items.iter().any(|i| matches!(i, MirItem::Test(_))));
    }
}
