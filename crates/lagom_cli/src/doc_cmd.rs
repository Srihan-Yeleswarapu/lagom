// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom doc` renders `##` doc comments into a markdown page (00 §26.6: docs in the compiler; doc 09 §13: the rendered site with executable examples).
//!
//! Conventions, pinned by tests:
//! - A `## …` line attaches to the next declaration (`function`, `structure`, `kind`, `test`, or `a type called …`) in the source.
//! - A `## >>> <statement>` doc line starts an example; consecutive `>>>` lines are one example (a multi-statement session: later statements see earlier bindings, exactly like `lagom play`). Any other `##` line ends the example.
//! - The example runs with the whole file in scope (the Rust doctest rule).
//! - `## = <text>` lines after a `>>>` pin what the example produces: the `say` output it printed, or, when it printed nothing, the value of its last binding (D-40 in doc 09: a `make` example pins its bound value; the REPL teaching echo is the meaning of "=").
//! - `--check` runs every example through the play session engine (`lagom_driver::Session`, the one evaluator). Any wrong output, compile error, or unpinnable `=` fails the command with a named, line-numbered error, so no doc can drift from the compiler and no example can pass without running.

use std::path::Path;

use super::args::{read_source, source_path, CliError, CliResult};
use lagom_driver::{Session, StepOutcome};

/// One documented item: its name, its doc lines, the declaration's line.
struct DocItem {
    name: String,
    doc: Vec<String>,
    line: usize,
}

/// One executable example: the statements and the expected output lines.
struct Example {
    statements: Vec<String>,
    expected: Vec<String>,
    /// Source line of the example's first `>>>` (for check errors).
    line: usize,
}

/// What the checked example produced, in D-40's precedence order.
enum Produced {
    /// The `say` output, in order (wins when present).
    Output(Vec<String>),
    /// No output; the example's last binding, from the teaching echo.
    Value(String),
    /// No output and no binding.
    Nothing,
}

pub fn cmd_doc(rest: &[String]) -> CliResult {
    let path = source_path(rest)?;
    let src = read_source(&path)?;
    let items = extract(&src);
    if items.is_empty() {
        // `--check` must not pass silently when nothing was documented: examples can exist without an attached declaration.
        if super::args::has_flag(rest, "--check") {
            return check_examples(&src, &examples(&src));
        }
        println!(
            "no `##` doc comments found in {} — write one above a function:\n\n## Greets someone by name.\nfunction greet\n    takes text called who\n    gives back \"Hello!\"",
            path.display()
        );
        return Ok(());
    }
    let markdown = render(&path, &items);
    if super::args::has_flag(rest, "--check") {
        return check_examples(&src, &examples(&src));
    }
    print!("{markdown}");
    Ok(())
}

/// Scan the source: `##` lines accumulate; the next declaration line claims them.
/// A non-declaration line drops a pending doc (misplaced comment).
fn extract(src: &str) -> Vec<DocItem> {
    let mut items = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let trimmed = raw.trim();
        if let Some(doc) = trimmed.strip_prefix("##") {
            pending.push(doc.trim().to_string());
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue; // blank or plain comment: does not claim the doc
        }
        if pending.is_empty() {
            continue;
        }
        if let Some(name) = declaration_name(trimmed) {
            items.push(DocItem { name, doc: std::mem::take(&mut pending), line: i + 1 });
        }
    }
    items
}

/// The declaration's display name, when the line starts one.
fn declaration_name(line: &str) -> Option<String> {
    let mut words = line.split_whitespace();
    match words.next()? {
        "function" => Some(words.collect::<Vec<_>>().join(" ")),
        "structure" | "kind" => words.next().map(|n| n.to_string()),
        "test" => Some(line.trim_start_matches("test").trim().trim_matches('"').to_string()),
        "a" if line.starts_with("a type called") => {
            // `a type called score is a number`: the alias name.
            line.split_whitespace().nth(3).map(|n| n.to_string())
        }
        _ => None,
    }
}

/// The examples in source order.
/// Consecutive `## >>>` lines are one example (D-40): the first line opens it, later ones append statements; any other `##` line ends it.
/// `## =` lines pin the current example's output.
fn examples(src: &str) -> Vec<Example> {
    let mut out: Vec<Example> = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let doc = match raw.trim().strip_prefix("##") {
            Some(d) => d.trim(),
            None => continue,
        };
        if let Some(stmt) = doc.strip_prefix(">>>") {
            match out.last_mut() {
                // A `=`-pinned example already ended: a new `>>>` opens one.
                Some(ex) if ex.expected.is_empty() => ex.statements.push(stmt.trim().to_string()),
                _ => out.push(Example {
                    statements: vec![stmt.trim().to_string()],
                    expected: Vec::new(),
                    line: i + 1,
                }),
            }
        } else if let Some(want) = doc.strip_prefix('=') {
            match out.last_mut() {
                Some(ex) => ex.expected.push(want.trim().to_string()),
                // A `=` with no example above cannot be checked at all.
                None => out.push(Example {
                    statements: Vec::new(),
                    expected: vec![want.trim().to_string()],
                    line: i + 1,
                }),
            }
        }
    }
    out
}

/// Render the markdown page.
fn render(path: &Path, items: &[DocItem]) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Documentation — {}\n\n", path.display()));
    out.push_str(&format!("{} documented items.\n\n", items.len()));
    for item in items {
        out.push_str(&format!("## `{}`\n\n", item.name));
        out.push_str(&format!("*line {}*\n\n", item.line));
        for line in &item.doc {
            // Example lines render as fenced lagom code, not prose.
            if let Some(stmt) = line.strip_prefix(">>>") {
                out.push_str("``` lagom\n");
                out.push_str(stmt.trim());
                out.push_str("\n```\n\n");
            } else if line.starts_with('=') {
                // Expected output renders as a comment on the example.
                out.push_str(&format!("<!-- says: {} -->\n\n", line[1..].trim()));
            } else {
                out.push_str(line);
                out.push('\n');
                out.push('\n');
            }
        }
    }
    out
}

/// `--check`: run every example through the play session engine with the file's declarations in scope, and compare what it produced (D-40) with the `=` pins.
/// Failures name the example's file line, so a bad example cannot pass unnoticed.
fn check_examples(src: &str, examples: &[Example]) -> CliResult {
    if examples.is_empty() {
        println!("doc check: no examples to verify.");
        return Ok(());
    }
    let mut failed = 0;
    for (i, ex) in examples.iter().enumerate() {
        match check_one(src, ex) {
            Ok(()) => println!("doc check: example {} ok (line {}).", i + 1, ex.line),
            Err(message) => {
                failed += 1;
                println!("doc check: example {} (line {}):\n{message}", i + 1, ex.line);
            }
        }
    }
    if failed > 0 {
        Err(CliError::Message(format!("doc check: {failed} example(s) failed")))
    } else {
        println!("doc check: {} example(s) ok.", examples.len());
        Ok(())
    }
}

/// Check one example.
/// The file is the example's scope (declarations first); the example's statements run on top via the session engine, collecting each statement's own output and bindings.
fn check_one(src: &str, ex: &Example) -> Result<(), String> {
    // A `=` with no statements above it has nothing to run.
    if ex.statements.is_empty() {
        return Err(
            "  `## =` with no `## >>>` example above it — write the example first.".to_string(),
        );
    }
    let mut session = Session::with_seed(1);
    // The file itself is submitted as the scope.
    // Compile errors here belong to the doc's source file, not the example.
    match session.submit(src) {
        StepOutcome::Accepted { .. } => {}
        StepOutcome::Rejected { rendered } => {
            return Err(format!(
                "  the file itself does not compile, so the example cannot run:\n{}",
                indent(&rendered)
            ));
        }
    }
    // Run the example, collecting what it produces: per-statement output, then bindings from the teaching echo (name is a T = value), D-40.
    let mut output: Vec<String> = Vec::new();
    let mut bindings: Vec<String> = Vec::new();
    for stmt in &ex.statements {
        match session.submit(stmt) {
            StepOutcome::Accepted { echo, output: said } => {
                output.extend(said);
                bindings.extend(echo);
            }
            StepOutcome::Rejected { rendered } => {
                return Err(format!("  the example does not compile:\n{}", indent(&rendered)));
            }
        }
    }
    let produced = match (output.as_slice(), bindings.last()) {
        ([], Some(echo)) => match echo.split(" = ").nth(1) {
            Some(value) => Produced::Value(value.to_string()),
            None => Produced::Nothing,
        },
        // A bare call prints nothing and binds nothing: its answer was discarded, so a `=` pin has nothing to attach to (D-40).
        ([], None) => Produced::Nothing,
        (said, _) => Produced::Output(said.to_vec()),
    };
    // Pins are checked when present (the Rust doctest rule); an unpinned example still had to compile and run to get here.
    match (&produced, ex.expected.as_slice()) {
        (_, []) => Ok(()),
        (Produced::Output(actual), expected) => {
            if actual == expected {
                Ok(())
            } else {
                Err(format!(
                    "  output mismatch:\n  expected: {expected:?}\n  actual:   {actual:?}"
                ))
            }
        }
        (Produced::Value(actual), [expected]) => {
            if actual == expected {
                Ok(())
            } else {
                Err(format!(
                    "  value mismatch:\n  expected: {expected:?}\n  actual:   {actual:?}"
                ))
            }
        }
        (Produced::Value(actual), expected) => Err(format!(
            "  the example produced one value ({actual:?}) but {} `=` lines pin it — one `=` per produced line.",
            expected.len()
        )),
        (Produced::Nothing, expected) => Err(format!(
            "  the example prints nothing and binds nothing, but {} `=` line(s) pin output. The example's bare call ran and discarded its answer — end the example with `say <value>`, or pin the value a `make` produces (D-40).",
            expected.len()
        )),
    }
}

fn indent(s: &str) -> String {
    s.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_file(tag: &str, src: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "lagom_doc_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("prog.lagom");
        std::fs::write(&p, src).unwrap();
        p
    }

    #[test]
    fn declaration_name_recognizes_each_documented_form() {
        assert_eq!(declaration_name("function greet"), Some("greet".into()));
        assert_eq!(
            declaration_name("function calculate average"),
            Some("calculate average".into())
        );
        assert_eq!(declaration_name("structure point"), Some("point".into()));
        assert_eq!(declaration_name("kind shape"), Some("shape".into()));
        assert_eq!(declaration_name("test \"adds numbers\""), Some("adds numbers".into()));
        assert_eq!(
            declaration_name("a type called score is a number"),
            Some("score".into())
        );
        for line in ["make x equal to 1", "if true", "say hi", "a other line", ""] {
            assert_eq!(declaration_name(line), None, "{line:?}");
        }
    }

    #[test]
    fn extract_attaches_doc_comments_to_the_next_declaration() {
        let src = "## Greets one person.\n## Says hello.\nfunction greet\n    say \"hi\"\n\n## A point.\nstructure point\n    has x of type number\n";
        let items = extract(src);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "greet");
        assert_eq!(items[0].doc, vec!["Greets one person.", "Says hello."]);
        assert_eq!(items[0].line, 3);
        assert_eq!(items[1].name, "point");
        assert_eq!(items[1].doc, vec!["A point."]);
        assert_eq!(items[1].line, 7);
    }

    #[test]
    fn extract_keeps_blanks_and_plain_comments_between_docs_and_declarations() {
        let src = "## real\n\n# plain comment\nfunction f\n    say 1\n";
        let items = extract(src);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "f");
        assert_eq!(items[0].doc, vec!["real"]);
        assert_eq!(items[0].line, 4);
        assert!(extract("say 1\n## trailing doc\n").is_empty());
        assert!(extract("## nothing follows\nmake x equal to 1\n").is_empty());
    }

    #[test]
    fn extract_handles_doc_text_with_empty_lines_and_markdown_marks() {
        let src = "##\n## Title with `code`.\n## - item\nfunction f\n    say 1\n";
        let items = extract(src);
        assert_eq!(items[0].doc, vec!["", "Title with `code`.", "- item"]);
    }

    #[test]
    fn examples_merge_consecutive_arrows_and_pin_with_equals() {
        let src = "## >>> make a equal to 1\n## >>> say a\n## = 1\n## >>> make b equal to 2\n## = 2\n";
        let exs = examples(src);
        assert_eq!(exs.len(), 2);
        assert_eq!(exs[0].statements, vec!["make a equal to 1", "say a"]);
        assert_eq!(exs[0].expected, vec!["1"]);
        assert_eq!(exs[0].line, 1);
        assert_eq!(exs[1].statements, vec!["make b equal to 2"]);
        assert_eq!(exs[1].expected, vec!["2"]);
        assert_eq!(exs[1].line, 4);
    }

    #[test]
    fn examples_collect_multiple_pins_and_unattached_pins() {
        let src = "## = 5\n## >>> say 6\n## = 6\n## = 7\n## not an example\n";
        let exs = examples(src);
        assert_eq!(exs.len(), 2);
        assert!(exs[0].statements.is_empty());
        assert_eq!(exs[0].expected, vec!["5"]);
        assert_eq!(exs[0].line, 1);
        assert_eq!(exs[1].statements, vec!["say 6"]);
        assert_eq!(exs[1].expected, vec!["6", "7"]);
        assert!(examples("normal line\n## prose\n").is_empty());
    }

    #[test]
    fn render_writes_markdown_with_items_examples_and_expected_comments() {
        let items = vec![DocItem {
            name: "greet".into(),
            doc: vec![
                "Greets a person.".into(),
                ">>> say 1".into(),
                "= 1".into(),
            ],
            line: 3,
        }];
        let out = render(Path::new("prog.lagom"), &items);
        assert!(out.starts_with("# Documentation — prog.lagom\n\n1 documented items.\n\n"), "{out}");
        assert!(out.contains("## `greet`\n\n*line 3*\n\n"), "{out}");
        assert!(out.contains("Greets a person.\n\n"), "{out}");
        assert!(out.contains("``` lagom\nsay 1\n```\n\n"), "{out}");
        assert!(out.contains("<!-- says: 1 -->\n\n"), "{out}");
        let empty = render(Path::new("p"), &[]);
        assert!(empty.contains("0 documented items."), "{empty}");
    }

    #[test]
    fn indent_prefixes_every_nonempty_line() {
        assert_eq!(indent("a\nb"), "    a\n    b");
        assert_eq!(indent("a\n\nb"), "    a\n    \n    b");
        assert_eq!(indent(""), "");
    }

    const DOC_SCOPE: &str = "function double\n    takes number called n\n    returns number\n    gives back n * 2\n";

    #[test]
    fn check_one_verifies_output_examples() {
        let ok = Example {
            statements: vec!["say double 4".into()],
            expected: vec!["8".into()],
            line: 1,
        };
        assert_eq!(check_one(DOC_SCOPE, &ok), Ok(()));
        let unpinned = Example { statements: vec!["say double 4".into()], expected: vec![], line: 1 };
        assert_eq!(check_one(DOC_SCOPE, &unpinned), Ok(()));
        let wrong = Example {
            statements: vec!["say double 4".into()],
            expected: vec!["9".into()],
            line: 1,
        };
        let err = check_one(DOC_SCOPE, &wrong).unwrap_err();
        assert!(err.contains("output mismatch"), "{err}");
        assert!(err.contains("expected: [\"9\"]"), "{err}");
        assert!(err.contains("actual:   [\"8\"]"), "{err}");
    }

    #[test]
    fn check_one_verifies_bound_values_when_there_is_no_output() {
        let ok = Example {
            statements: vec!["make x equal to 5".into()],
            expected: vec!["5".into()],
            line: 1,
        };
        assert_eq!(check_one(DOC_SCOPE, &ok), Ok(()));
        let wrong = Example {
            statements: vec!["make x equal to 5".into()],
            expected: vec!["6".into()],
            line: 1,
        };
        let err = check_one(DOC_SCOPE, &wrong).unwrap_err();
        assert!(err.contains("value mismatch"), "{err}");
        let too_many = Example {
            statements: vec!["make x equal to 5".into()],
            expected: vec!["5".into(), "5".into()],
            line: 1,
        };
        let err = check_one(DOC_SCOPE, &too_many).unwrap_err();
        assert!(err.contains("produced one value") && err.contains("2 `=` lines"), "{err}");
    }

    #[test]
    fn check_one_reports_unpinnable_output_and_compile_failures() {
        let quiet = Example {
            statements: vec!["check that 1 is equal to 1".into()],
            expected: vec!["1".into()],
            line: 1,
        };
        let err = check_one(DOC_SCOPE, &quiet).unwrap_err();
        assert!(err.contains("prints nothing and binds nothing"), "{err}");
        let no_statements = Example { statements: vec![], expected: vec!["1".into()], line: 2 };
        let err = check_one(DOC_SCOPE, &no_statements).unwrap_err();
        assert!(err.contains("`## =` with no `## >>>`"), "{err}");
        let broken_file = Example {
            statements: vec!["say 1".into()],
            expected: vec![],
            line: 1,
        };
        let err = check_one("say nowhere\n", &broken_file).unwrap_err();
        assert!(err.contains("the file itself does not compile"), "{err}");
        let broken_example = Example {
            statements: vec!["say nowhere".into()],
            expected: vec![],
            line: 1,
        };
        let err = check_one(DOC_SCOPE, &broken_example).unwrap_err();
        assert!(err.contains("the example does not compile"), "{err}");
    }

    #[test]
    fn check_examples_reports_ok_and_failing_examples() {
        let no_examples: Vec<Example> = vec![];
        assert!(check_examples(DOC_SCOPE, &no_examples).is_ok());
        let passing = vec![Example {
            statements: vec!["say double 2".into()],
            expected: vec!["4".into()],
            line: 3,
        }];
        assert!(check_examples(DOC_SCOPE, &passing).is_ok());
        let failing = vec![Example {
            statements: vec!["say double 2".into()],
            expected: vec!["5".into()],
            line: 3,
        }];
        match check_examples(DOC_SCOPE, &failing) {
            Err(CliError::Message(m)) => assert_eq!(m, "doc check: 1 example(s) failed"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cmd_doc_renders_without_docs_and_checks_examples() {
        let plain = temp_file("plain", "say 1\n");
        assert!(cmd_doc(&[plain.to_str().unwrap().to_string()]).is_ok());
        assert!(cmd_doc(&[plain.to_str().unwrap().to_string(), "--check".into()]).is_ok());
        let documented = temp_file(
            "docs",
            "## Adds.\n## >>> say 1\n## = 1\nfunction f\n    say 1\n",
        );
        assert!(cmd_doc(&[documented.to_str().unwrap().to_string()]).is_ok());
        assert!(cmd_doc(&[documented.to_str().unwrap().to_string(), "--check".into()]).is_ok());
        let failing = temp_file(
            "docsfail",
            "## Adds.\n## >>> say 1\n## = 2\nfunction f\n    say 1\n",
        );
        match cmd_doc(&[failing.to_str().unwrap().to_string(), "--check".into()]) {
            Err(CliError::Message(m)) => assert!(m.contains("1 example(s) failed"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(plain.parent().unwrap());
        let _ = std::fs::remove_dir_all(documented.parent().unwrap());
        let _ = std::fs::remove_dir_all(failing.parent().unwrap());
    }
}
