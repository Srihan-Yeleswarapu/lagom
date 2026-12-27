// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom check`: parse and check, then show diagnostics in human or machine form.
//!
//! The human form is the teaching rendering (00 §26.2).
//! `--json` emits the editor document, with the same field shape `crates/lagom_web::check` returns (the browser playground's contract): one JSON object on stdout in every outcome, with diagnostics spelled `code/severity/message/line/column/endLine/endColumn/rendered/explanation/fix/concept/notes` (1-based span starts).
//! The exit code carries pass/fail, not the output channel, so editor tooling never has to parse stderr to learn what is wrong.

use super::args::{read_source, render_failure, source_path, CliError, CliResult};
use lagom_driver::FrontendError;
use lagom_diagnostics::{Diagnostic, Severity, SourceFile, Verbosity};

pub fn cmd_check(rest: &[String]) -> CliResult {
    let json = rest.iter().any(|a| a == "--json");
    let rest: Vec<String> = rest.iter().filter(|a| *a != "--json").cloned().collect();
    let path = source_path(&rest)?;
    let src = read_source(&path)?;
    let file_name = path.display().to_string();

    if !json {
        return match lagom_driver::frontend(&src) {
            Ok(_) => {
                println!("{} checks out.", path.display());
                Ok(())
            }
            Err(e) => Err(render_failure(&path, &src, &e)),
        };
    }

    // JSON mode: always one document on stdout; the exit code says pass/fail.
    let (diags, ok) = match lagom_driver::frontend(&src) {
        Ok(_) => (None, true),
        Err(FrontendError::Diagnostics(list)) => (Some(list), false),
        Err(FrontendError::Internal { stage, message }) => (
            Some(vec![Diagnostic {
                code: "internal",
                severity: Severity::Error,
                message: format!("internal compiler error in {stage}: {message}"),
                span: lagom_diagnostics::Span::default(),
                explanation: None,
                fix: None,
                fix_why: None,
                concept: None,
                labels: Vec::new(),
                notes: Vec::new(),
            }]),
            false,
        ),
        Err(FrontendError::Tool(message)) => (
            Some(vec![Diagnostic {
                code: "environment",
                severity: Severity::Error,
                message,
                span: lagom_diagnostics::Span::default(),
                explanation: None,
                fix: None,
                fix_why: None,
                concept: None,
                labels: Vec::new(),
                notes: Vec::new(),
            }]),
            false,
        ),
    };

    let file = SourceFile::new(&file_name, &src);
    let items: Vec<String> = diags
        .unwrap_or_default()
        .iter()
        .map(|d| diag_json(&file, d))
        .collect();
    println!(
        r#"{{"path": {},"ok": {},"diagnostics": [{}]}}"#,
        json_string(&file_name),
        if ok { "true" } else { "false" },
        items.join(", ")
    );
    if ok {
        Ok(())
    } else {
        Err(CliError::Exit(1))
    }
}

/// One diagnostic as the editor document's object, matching the field shape `crates/lagom_web::check` documents (camelCase, 1-based line/column, student-mode `rendered`).
fn diag_json(file: &SourceFile, d: &Diagnostic) -> String {
    let (line, column) = file.line_col(d.span.start);
    let (end_line, end_column) = file.line_col(d.span.end);
    let field = |key: &str, value: Option<&String>| match value {
        Some(v) => format!(r#""{key}": {}"#, json_string(v)),
        None => format!(r#""{key}": null"#),
    };
    let notes: Vec<String> = d.notes.iter().map(|n| json_string(n)).collect();
    // The fields join with commas by construction: one place owns the separator, so no field can be missing it.
    let fields = vec![
        format!(r#""code": {}"#, json_string(&d.code)),
        format!(r#""severity": {}"#, json_string(severity_name(d.severity))),
        format!(r#""message": {}"#, json_string(&d.message)),
        format!(r#""line": {line}"#),
        format!(r#""column": {column}"#),
        format!(r#""endLine": {end_line}"#),
        format!(r#""endColumn": {end_column}"#),
        // `concept` is `&'static str` in the diagnostic model; the JSON field shape carries it as a string either way.
        field("rendered", Some(&Verbosity::Student.render(file, d))),
        field("explanation", d.explanation.as_ref()),
        field("fix", d.fix.as_ref()),
        field("concept", d.concept.map(|c| c.to_string()).as_ref()),
        format!(r#""notes": [{}]"#, notes.join(", ")),
    ];
    format!("{{{}}}", fields.join(", "))
}

fn severity_name(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Note => "note",
    }
}

/// A JSON string literal: escape what JSON requires, pass the rest through.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use lagom_diagnostics::Span;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_program(tag: &str, src: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "lagom_check_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("prog.lagom");
        std::fs::write(&p, src).unwrap();
        p
    }

    #[test]
    fn json_string_escapes_every_json_special_character() {
        assert_eq!(json_string("plain"), "\"plain\"");
        assert_eq!(json_string("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_string("a\\b"), "\"a\\\\b\"");
        assert_eq!(json_string("a\nb"), "\"a\\nb\"");
        assert_eq!(json_string("a\rb"), "\"a\\rb\"");
        assert_eq!(json_string("a\tb"), "\"a\\tb\"");
        assert_eq!(json_string("\u{1}"), "\"\\u0001\"");
        assert_eq!(json_string("héllo 😀"), "\"héllo 😀\"");
    }

    #[test]
    fn json_string_output_parses_back_to_the_original_in_json() {
        for s in [
            "plain",
            "quote \" and slash \\",
            "line\nbreak\r\ttab",
            "control \u{1} \u{1f} end",
            "unicode é 中 😀",
            "",
        ] {
            let encoded = json_string(s);
            let decoded: String = serde_json::from_str(&encoded).expect("valid JSON string");
            assert_eq!(decoded, s);
        }
    }

    #[test]
    fn severity_name_maps_each_severity() {
        assert_eq!(severity_name(Severity::Error), "error");
        assert_eq!(severity_name(Severity::Warning), "warning");
        assert_eq!(severity_name(Severity::Note), "note");
    }

    #[test]
    fn diag_json_emits_the_full_editor_field_shape() {
        let src = "make x equal to 1\nsay y\n";
        let file = SourceFile::new("t.lagom", src);
        let y = src.rfind('y').unwrap();
        let span = Span::new(y, y + 1);
        let d = Diagnostic::error("E0344", "I do not know `y`.", span)
            .with_explanation("Names must be bound before use.")
            .with_fix("make y equal to 1")
            .with_fix_why("Binding y first gives the name a value.")
            .with_concept("E0344")
            .with_label(Span::new(0, 4), "the program starts here")
            .with_note("first note")
            .with_note("second \"note\"");
        let json_text = diag_json(&file, &d);
        let value: serde_json::Value = serde_json::from_str(&json_text).expect("valid JSON object");
        assert_eq!(value["code"], "E0344");
        assert_eq!(value["severity"], "error");
        assert_eq!(value["message"], "I do not know `y`.");
        assert_eq!(value["line"], serde_json::json!(2));
        assert_eq!(value["column"], serde_json::json!(5));
        assert_eq!(value["endLine"], serde_json::json!(2));
        assert_eq!(value["endColumn"], serde_json::json!(6));
        assert_eq!(value["explanation"], "Names must be bound before use.");
        assert_eq!(value["fix"], "make y equal to 1");
        assert_eq!(value["concept"], "E0344");
        assert_eq!(value["notes"], serde_json::json!(["first note", "second \"note\""]));
        let rendered = value["rendered"].as_str().expect("rendered string");
        assert!(rendered.contains("ERROR on line 2"), "{rendered}");
        assert!(rendered.contains("To fix, write:"), "{rendered}");
        assert!(rendered.contains("the program starts here"), "{rendered}");
        assert!(rendered.contains("second \"note\""), "{rendered}");
    }

    #[test]
    fn diag_json_emits_null_for_absent_optional_fields_and_warning_severity() {
        let file = SourceFile::new("w.lagom", "say 1\n");
        let d = Diagnostic::warning("E0344", "heads up", Span::new(0, 3));
        let value: serde_json::Value =
            serde_json::from_str(&diag_json(&file, &d)).expect("valid JSON");
        assert_eq!(value["severity"], "warning");
        assert!(value["explanation"].is_null());
        assert!(value["fix"].is_null());
        assert!(value["concept"].is_null());
        assert_eq!(value["notes"], serde_json::json!([]));
        assert_eq!(value["line"], serde_json::json!(1));
        assert_eq!(value["column"], serde_json::json!(1));
        assert_eq!(value["endColumn"], serde_json::json!(4));
    }

    #[test]
    fn cmd_check_human_ok_and_error_paths() {
        let good = temp_program("good", "say \"hi\"\n");
        assert!(cmd_check(&[good.to_str().unwrap().to_string()]).is_ok());
        let bad = temp_program("bad", "say nobody\n");
        match cmd_check(&[bad.to_str().unwrap().to_string()]) {
            Err(CliError::Compile(text)) => {
                assert!(text.contains("ERROR on line 1"), "{text}");
                assert!(text.contains("I do not know"), "{text}");
            }
            other => panic!("{other:?}"),
        }
        let missing = good.parent().unwrap().join("absent.lagom");
        match cmd_check(&[missing.to_str().unwrap().to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("no such file"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(good.parent().unwrap());
        let _ = std::fs::remove_dir_all(bad.parent().unwrap());
    }

    #[test]
    fn cmd_check_json_mode_reports_pass_and_failure_in_the_exit_code() {
        let good = temp_program("jsongood", "say \"hi\"\n");
        assert!(cmd_check(&[good.to_str().unwrap().to_string(), "--json".into()]).is_ok());
        let bad = temp_program("jsonbad", "say nobody\n");
        match cmd_check(&[bad.to_str().unwrap().to_string(), "--json".into()]) {
            Err(CliError::Exit(1)) => {}
            other => panic!("JSON failure must exit 1, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(good.parent().unwrap());
        let _ = std::fs::remove_dir_all(bad.parent().unwrap());
    }
}
