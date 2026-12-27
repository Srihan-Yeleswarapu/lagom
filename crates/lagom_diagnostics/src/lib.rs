// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Diagnostic core: spans, diagnostics, error codes, student-mode rendering.
//!
//! Spec anchors: 00 §21.4 (diagnostics pipeline), §26.2 (teaching diagnostics).
//! Every stage attaches spans from the first token it consumes.
//! Spans were first-class from day one (implementation brief).

use std::fmt;

/// A byte range in a single source file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }

    /// Smallest span covering both.
    pub fn to(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    pub fn join(spans: impl IntoIterator<Item = Span>) -> Span {
        spans.into_iter().fold(Span::default(), |acc, s| acc.to(s))
    }
}

/// A diagnostic, with the five-part teaching shape available (what/where/why/fix/concept).
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    /// The "why": a plain-words explanation of the rule behind the error.
    pub explanation: Option<String>,
    /// The "fix": a concrete suggested rewrite, rendered as lagom source.
    pub fix: Option<String>,
    /// The M2 causal guarantee: why the fix solves the original problem.
    /// The renderer never prints a bare "this makes it compile".
    /// When this is absent, it falls back to the explanation, and student mode never invents a justification the checker cannot back.
    pub fix_why: Option<String>,
    /// The "concept": the `lagom explain` code the error links to.
    pub concept: Option<&'static str>,
    /// Secondary spans with labels (e.g.
    /// "created here as text").
    pub labels: Vec<(Span, String)>,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Severity::Error => write!(f, "ERROR"),
            Severity::Warning => write!(f, "WARNING"),
            Severity::Note => write!(f, "NOTE"),
        }
    }
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Diagnostic {
            code,
            severity: Severity::Error,
            message: message.into(),
            span,
            explanation: None,
            fix: None,
            fix_why: None,
            concept: None,
            labels: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub fn warning(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Diagnostic {
            severity: Severity::Warning,
            ..Diagnostic::error(code, message, span)
        }
    }

    pub fn with_explanation(mut self, why: impl Into<String>) -> Self {
        self.explanation = Some(why.into());
        self
    }

    pub fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    /// Attach the causal justification for the suggested fix.
    /// M2's rule: a suggestion ships only with the reason it solves the original problem, so the student can verify it.
    /// That also makes a fix-after-fix cycle visible before it starts.
    pub fn with_fix_why(mut self, why: impl Into<String>) -> Self {
        self.fix_why = Some(why.into());
        self
    }

    pub fn with_concept(mut self, concept: &'static str) -> Self {
        self.concept = Some(concept);
        self
    }

    pub fn with_label(mut self, span: Span, label: impl Into<String>) -> Self {
        self.labels.push((span, label.into()));
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

/// A source file being diagnosed: holds the text so the renderer can quote it.
pub struct SourceFile {
    pub name: String,
    pub text: String,
    /// Byte offset of the start of each line, for span → line/col mapping.
    line_starts: Vec<usize>,
}

impl SourceFile {
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        let text = text.into();
        let mut line_starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        SourceFile {
            name: name.into(),
            text,
            line_starts,
        }
    }

    /// 1-based line/column (column in characters, for humans).
    pub fn line_col(&self, offset: usize) -> (usize, usize) {
        let line = match self.line_starts.binary_search(&offset) {
            Ok(l) => l,
            Err(l) => l - 1,
        };
        let start = self.line_starts[line];
        // Clamp the offset to a char boundary (a span may end inside a multi-byte character) and to the text length.
        let mut end = offset.min(self.text.len());
        while end > start && !self.text.is_char_boundary(end) {
            end -= 1;
        }
        let col = self.text[start..end].chars().count() + 1;
        (line + 1, col)
    }
}

/// Render a diagnostic in student mode: the five-part teaching format (00 §26.2).
pub fn render_student(file: &SourceFile, d: &Diagnostic) -> String {
    let mut out = String::new();
    let (line, _col) = file.line_col(d.span.start);
    let _ = fmt::Write::write_fmt(
        &mut out,
        format_args!("{} on line {}\n\n{}\n\n", d.severity, line, d.message),
    );
    quote_span(&mut out, file, d.span, true);
    for (span, label) in &d.labels {
        let (l, _) = file.line_col(span.start);
        if l == line {
            continue; // primary span already shown
        }
        out.push('\n');
        out.push_str(label);
        out.push_str(":\n");
        quote_span(&mut out, file, *span, false);
    }
    if let Some(why) = &d.explanation {
        out.push('\n');
        out.push_str(why);
        out.push('\n');
    }
    if let Some(fix) = &d.fix {
        out.push_str("\nTo fix, write:\n\n    ");
        out.push_str(fix);
        out.push_str("\n");
        // The fix-why footer (M2): every suggestion carries the reason it addresses the root cause.
        // Without it, a suggestion that merely silences the error would look identical to one that repairs it.
        if let Some(why) = &d.fix_why {
            let _ = fmt::Write::write_fmt(&mut out, format_args!("\nThis fixes it because: {why}\n"));
        } else if let Some(why) = &d.explanation {
            // Fall back to the rule itself.
            // That is still a causal statement, not the empty "the compiler stops complaining".
            // Skip it when it only restates the error line above: a tautology teaches nothing, so no footer prints at all.
            let norm = |t: &str| -> String {
                t.chars()
                    .map(|c| if c.is_alphanumeric() { c } else { ' ' })
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
            };
            if norm(why) != norm(&d.message) {
                let _ =
                    fmt::Write::write_fmt(&mut out, format_args!("\nThis fixes it because: {why}\n"));
            }
        }
    }
    if let Some(concept) = &d.concept {
        let _ = fmt::Write::write_fmt(
            &mut out,
            format_args!("\nLearn more: run `lagom explain {}`\n", concept),
        );
    }
    for note in &d.notes {
        let _ = fmt::Write::write_fmt(&mut out, format_args!("\nnote: {}\n", note));
    }
    out
}

/// Quote the source line(s) for a span with a caret marker.
fn quote_span(out: &mut String, file: &SourceFile, span: Span, primary: bool) {
    let (line, col) = file.line_col(span.start);
    let (end_line, _) = file.line_col(span.end.saturating_sub(1).max(span.start));
    for l in line..=end_line.max(line) {
        let start = file.line_starts[l - 1];
        let end = file
            .line_starts
            .get(l)
            .copied()
            .unwrap_or(file.text.len());
        let text = file.text[start..end].trim_end_matches(['\n', '\r']);
        let _ = fmt::Write::write_fmt(out, format_args!("    {}\n", text));
        if primary && l == line {
            let col_chars = text
                .chars()
                .take(col - 1)
                .map(|c| if c == '\t' { '\t' } else { ' ' })
                .count();
            let width = span_len_chars(file, span, start);
            let _ = fmt::Write::write_fmt(
                out,
                format_args!("    {}{}\n", " ".repeat(col_chars), "^".repeat(width.max(1))),
            );
        }
    }
}

fn span_len_chars(file: &SourceFile, span: Span, line_start: usize) -> usize {
    let s = span.start.max(line_start);
    let e = span.end.min(file.text.len());
    // Spans can end inside a multi-byte character (a diagnostic may cover a whole line); clamp both ends to char boundaries before slicing.
    let mut end = e;
    while end > s && !file.text.is_char_boundary(end) {
        end -= 1;
    }
    let mut start = s;
    while start < end && !file.text.is_char_boundary(start) {
        start += 1;
    }
    file.text[start..end].chars().count().clamp(1, 40)
}

/// Render in expert mode: terse, code-first (00 §26.2).
pub fn render_expert(file: &SourceFile, d: &Diagnostic) -> String {
    let (line, col) = file.line_col(d.span.start);
    format!(
        "{}: {} at {}:{}:{}\n",
        d.code, d.message, file.name, line, col
    )
}

/// A diagnostic verbosity mode (00 §26.2: `student`/`normal`/`expert`).
/// Student mode is the default for new projects; the mode is per-invocation via `--student`/`--normal`/`--expert` and per-project via `Lagom.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Verbosity {
    /// The full five-part teaching format (what/where/why/fix/concept).
    #[default]
    Student,
    /// The teaching format's what/where, with no fix suggestion or concept link.
    Normal,
    /// Terse, code-first: `E0003: message at file:line:col`.
    Expert,
}

impl Verbosity {
    /// Parse a `--diagnostics` flag value.
    pub fn parse(name: &str) -> Option<Verbosity> {
        match name {
            "student" => Some(Verbosity::Student),
            "normal" => Some(Verbosity::Normal),
            "expert" => Some(Verbosity::Expert),
            _ => None,
        }
    }

    /// Render one diagnostic in this mode.
    pub fn render(self, file: &SourceFile, d: &Diagnostic) -> String {
        match self {
            Verbosity::Student => render_student(file, d),
            Verbosity::Normal => render_normal(file, d),
            Verbosity::Expert => render_expert(file, d),
        }
    }
}

/// Render in normal mode: the teaching format's what/where without the fix/concept footers. doc 09 names the mode but leaves the exact shape open (its open-questions list defers the default-mode policy to M1 with user data).
/// This is the smallest reading that fits: same teaching prose, minus the two footers (see docs/14 G-30).
pub fn render_normal(file: &SourceFile, d: &Diagnostic) -> String {
    let mut out = String::new();
    let (line, _col) = file.line_col(d.span.start);
    let _ = fmt::Write::write_fmt(
        &mut out,
        format_args!("{} on line {}\n\n{}\n\n", d.severity, line, d.message),
    );
    quote_span(&mut out, file, d.span, true);
    for (span, label) in &d.labels {
        let (l, _) = file.line_col(span.start);
        if l == line {
            continue;
        }
        out.push('\n');
        out.push_str(label);
        out.push_str(":\n");
        quote_span(&mut out, file, *span, false);
    }
    if let Some(why) = &d.explanation {
        out.push('\n');
        out.push_str(why);
        out.push('\n');
    }
    for note in &d.notes {
        let _ = fmt::Write::write_fmt(&mut out, format_args!("\nnote: {}\n", note));
    }
    out
}

/// The diagnostic bundle for one compilation.
#[derive(Default)]
pub struct Diagnostics {
    pub items: Vec<Diagnostic>,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, d: Diagnostic) {
        self.items.push(d);
    }

    pub fn has_errors(&self) -> bool {
        self.items
            .iter()
            .any(|d| d.severity == Severity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    fn file(text: &str) -> SourceFile {
        SourceFile::new("prog.lagom", text)
    }

    #[test]
    fn span_to_builds_the_smallest_cover() {
        assert_eq!(Span::new(5, 10).to(Span::new(1, 7)), Span::new(1, 10));
        assert_eq!(Span::new(0, 2).to(Span::new(5, 9)), Span::new(0, 9));
        assert_eq!(Span::new(3, 4).to(Span::new(3, 4)), Span::new(3, 4));
        assert_eq!(Span::new(9, 20).to(Span::new(2, 3)), Span::new(2, 20));
    }

    #[test]
    fn span_join_folds_all_spans_and_handles_empty() {
        let joined = Span::join([Span::new(5, 6), Span::new(1, 2), Span::new(9, 10)]);
        assert_eq!(joined, Span::new(0, 10), "join folds from Span::default");
        assert_eq!(Span::join([Span::new(4, 8)]), Span::new(0, 8));
        assert_eq!(Span::join([Span::new(0, 2), Span::new(5, 9)]), Span::new(0, 9));
        assert_eq!(Span::join(Vec::<Span>::new()), Span::new(0, 0));
    }

    #[test]
    fn severity_display_is_exact() {
        assert_eq!(Severity::Error.to_string(), "ERROR");
        assert_eq!(Severity::Warning.to_string(), "WARNING");
        assert_eq!(Severity::Note.to_string(), "NOTE");
    }

    #[test]
    fn diagnostic_error_and_warning_defaults() {
        let e = Diagnostic::error("E0104", "broken", Span::new(1, 2));
        assert_eq!(e.code, "E0104");
        assert_eq!(e.severity, Severity::Error);
        assert_eq!(e.message, "broken");
        assert_eq!(e.span, Span::new(1, 2));
        assert!(e.explanation.is_none());
        assert!(e.fix.is_none());
        assert!(e.fix_why.is_none());
        assert!(e.concept.is_none());
        assert!(e.labels.is_empty());
        assert!(e.notes.is_empty());

        let w = Diagnostic::warning("W0001", "careful", Span::new(3, 4));
        assert_eq!(w.severity, Severity::Warning);
        assert_eq!(w.code, "W0001");
        assert_eq!(w.message, "careful");
        assert_eq!(w.span, Span::new(3, 4));
        assert!(w.explanation.is_none());
    }

    #[test]
    fn diagnostic_builders_store_every_field_in_order() {
        let d = Diagnostic::error("E0105", "msg", Span::new(0, 1))
            .with_explanation("why")
            .with_fix("fix")
            .with_fix_why("because")
            .with_concept("names")
            .with_label(Span::new(2, 3), "first")
            .with_label(Span::new(4, 5), "second")
            .with_note("n1")
            .with_note("n2");
        assert_eq!(d.explanation.as_deref(), Some("why"));
        assert_eq!(d.fix.as_deref(), Some("fix"));
        assert_eq!(d.fix_why.as_deref(), Some("because"));
        assert_eq!(d.concept, Some("names"));
        assert_eq!(d.labels, vec![(Span::new(2, 3), "first".to_string()), (Span::new(4, 5), "second".to_string())]);
        assert_eq!(d.notes, vec!["n1".to_string(), "n2".to_string()]);
    }

    #[test]
    fn line_col_handles_boundaries_empty_and_past_end() {
        let empty = file("");
        assert_eq!(empty.line_col(0), (1, 1));
        assert_eq!(empty.line_col(99), (1, 1));

        let abc = file("abc");
        assert_eq!(abc.line_col(0), (1, 1));
        assert_eq!(abc.line_col(1), (1, 2));
        assert_eq!(abc.line_col(2), (1, 3));
        assert_eq!(abc.line_col(3), (1, 4));
        assert_eq!(abc.line_col(100), (1, 4));

        let trailing = file("a\n");
        assert_eq!(trailing.line_col(0), (1, 1));
        assert_eq!(trailing.line_col(1), (1, 2));
        assert_eq!(trailing.line_col(2), (2, 1));
    }

    #[test]
    fn line_col_counts_characters_not_bytes() {
        let f = file("h\u{e9}llo\nx");
        assert_eq!(f.line_col(0), (1, 1));
        assert_eq!(f.line_col(1), (1, 2));
        assert_eq!(f.line_col(2), (1, 2), "a byte inside a character clamps to the character start");
        assert_eq!(f.line_col(3), (1, 3));
        assert_eq!(f.line_col(6), (1, 6));
        assert_eq!(f.line_col(7), (2, 1));
        assert_eq!(f.line_col(8), (2, 2));
    }

    #[test]
    fn line_col_handles_crlf_and_empty_lines() {
        let f = file("a\r\nb\n\n\nc");
        assert_eq!(f.line_col(0), (1, 1));
        assert_eq!(f.line_col(1), (1, 2));
        assert_eq!(f.line_col(2), (1, 3));
        assert_eq!(f.line_col(3), (2, 1));
        assert_eq!(f.line_col(5), (3, 1));
        assert_eq!(f.line_col(6), (4, 1));
        assert_eq!(f.line_col(7), (5, 1));
    }

    #[test]
    fn line_col_on_multibyte_only_line() {
        let f = file("\u{1f600}x");
        assert_eq!(f.line_col(0), (1, 1));
        assert_eq!(f.line_col(1), (1, 1));
        assert_eq!(f.line_col(4), (1, 2));
        assert_eq!(f.line_col(5), (1, 3));
    }

    #[test]
    fn diagnostics_collection_tracks_errors_only() {
        let mut ds = Diagnostics::new();
        assert!(!ds.has_errors());
        assert_eq!(ds.error_count(), 0);
        ds.push(Diagnostic::warning("W1", "warn", Span::new(0, 1)));
        ds.push(Diagnostic {
            severity: Severity::Note,
            ..Diagnostic::warning("N1", "note", Span::new(0, 1))
        });
        assert!(!ds.has_errors());
        assert_eq!(ds.error_count(), 0);
        ds.push(Diagnostic::error("E1", "bad", Span::new(0, 1)));
        assert!(ds.has_errors());
        assert_eq!(ds.error_count(), 1);
        ds.push(Diagnostic::error("E2", "worse", Span::new(0, 1)));
        ds.push(Diagnostic::warning("W2", "warn", Span::new(0, 1)));
        assert_eq!(ds.error_count(), 2);
        assert!(ds.has_errors());
        assert_eq!(ds.items.len(), 5);
    }

    #[test]
    fn verbosity_parse_and_default_are_exact() {
        assert_eq!(Verbosity::parse("student"), Some(Verbosity::Student));
        assert_eq!(Verbosity::parse("normal"), Some(Verbosity::Normal));
        assert_eq!(Verbosity::parse("expert"), Some(Verbosity::Expert));
        assert_eq!(Verbosity::parse("Student"), None);
        assert_eq!(Verbosity::parse("student "), None);
        assert_eq!(Verbosity::parse(""), None);
        assert_eq!(Verbosity::default(), Verbosity::Student);
        assert_ne!(Verbosity::Student, Verbosity::Normal);
        assert_ne!(Verbosity::Normal, Verbosity::Expert);
        assert_ne!(Verbosity::Student, Verbosity::Expert);
    }
}

#[cfg(test)]
mod coverage_rendering_tests {
    use super::*;

    fn file(text: &str) -> SourceFile {
        SourceFile::new("prog.lagom", text)
    }

    fn rich() -> Diagnostic {
        Diagnostic::error("E0344", "I do not know `y`.", Span::new(22, 23))
            .with_explanation("Make it first.")
            .with_fix("make y equal to 1")
            .with_fix_why("The name then exists.")
            .with_concept("names")
            .with_label(Span::new(5, 6), "made here")
            .with_note("extra note")
    }

    #[test]
    fn render_student_full_output_is_exact() {
        let out = render_student(&file("make x equal to 1\nsay y\n"), &rich());
        let expected = "ERROR on line 2\n\nI do not know `y`.\n\n    say y\n        ^\n\nmade here:\n    make x equal to 1\n\nMake it first.\n\nTo fix, write:\n\n    make y equal to 1\n\nThis fixes it because: The name then exists.\n\nLearn more: run `lagom explain names`\n\nnote: extra note\n";
        assert_eq!(out, expected);
    }

    #[test]
    fn render_student_minimal_output_is_exact() {
        let d = Diagnostic::error("E0104", "bad", Span::new(4, 5));
        let out = render_student(&file("say 1\n"), &d);
        assert_eq!(out, "ERROR on line 1\n\nbad\n\n    say 1\n        ^\n");
    }

    #[test]
    fn render_student_skips_labels_on_the_primary_line() {
        let d = Diagnostic::error("E0104", "bad", Span::new(4, 5))
            .with_label(Span::new(0, 3), "hidden label");
        let out = render_student(&file("say y\n"), &d);
        assert!(!out.contains("hidden label"), "{out}");
    }

    #[test]
    fn render_student_quotes_other_line_label_without_caret() {
        let d = Diagnostic::error("E0104", "bad", Span::new(22, 23))
            .with_label(Span::new(5, 6), "made here");
        let out = render_student(&file("make x equal to 1\nsay y\n"), &d);
        assert!(out.contains("made here:\n    make x equal to 1\n"), "{out}");
        assert_eq!(out.matches('^').count(), 1, "only the primary span gets a caret: {out}");
    }

    #[test]
    fn render_student_fix_without_explanation_prints_no_cause_footer() {
        let d = Diagnostic::error("E0104", "bad", Span::new(0, 1)).with_fix("do x");
        let out = render_student(&file("say 1\n"), &d);
        assert_eq!(
            out,
            "ERROR on line 1\n\nbad\n\n    say 1\n    ^\n\nTo fix, write:\n\n    do x\n"
        );
        assert!(!out.contains("This fixes it because"), "{out}");
    }

    #[test]
    fn render_student_fix_why_without_fix_prints_nothing() {
        let d = Diagnostic::error("E0104", "bad", Span::new(0, 1)).with_fix_why("secret reason");
        let out = render_student(&file("say 1\n"), &d);
        assert!(!out.contains("secret reason"), "{out}");
        assert!(!out.contains("This fixes it because"), "{out}");
    }

    #[test]
    fn render_student_explicit_fix_why_wins_and_prints_both_texts() {
        let d = Diagnostic::error("E0104", "bad", Span::new(0, 1))
            .with_explanation("rule text")
            .with_fix("do x")
            .with_fix_why("explicit reason");
        let out = render_student(&file("say 1\n"), &d);
        assert!(out.contains("rule text"), "{out}");
        assert!(out.contains("This fixes it because: explicit reason\n"), "{out}");
        assert_eq!(out.matches("This fixes it because").count(), 1, "{out}");
    }

    #[test]
    fn render_student_concept_link_prints_even_without_a_fix() {
        let d = Diagnostic::error("E0104", "bad", Span::new(0, 1)).with_concept("loops");
        let out = render_student(&file("say 1\n"), &d);
        assert!(out.contains("Learn more: run `lagom explain loops`\n"), "{out}");
        assert!(!out.contains("To fix, write:"), "{out}");
    }

    #[test]
    fn render_student_prints_all_notes_in_order() {
        let d = Diagnostic::error("E0104", "bad", Span::new(0, 1))
            .with_note("first note")
            .with_note("second note");
        let out = render_student(&file("say 1\n"), &d);
        let first = out.find("note: first note").expect("first");
        let second = out.find("note: second note").expect("second");
        assert!(first < second, "{out}");
        assert!(out.contains("\nnote: first note\n"), "{out}");
    }

    #[test]
    fn render_student_multiline_span_quotes_every_line_and_carets_first() {
        let d = Diagnostic::error("E0104", "spans", Span::new(0, 14));
        let out = render_student(&file("one\ntwo\nthree\n"), &d);
        assert_eq!(
            out,
            "ERROR on line 1\n\nspans\n\n    one\n    ^^^^^^^^^^^^^^\n    two\n    three\n"
        );
    }

    #[test]
    fn render_student_multiline_label_has_no_caret() {
        let d = Diagnostic::error("E0104", "bad", Span::new(8, 13))
            .with_label(Span::new(0, 8), "earlier lines");
        let out = render_student(&file("one\ntwo\nthree\n"), &d);
        assert!(out.contains("earlier lines:\n    one\n    two\n"), "{out}");
        assert_eq!(out.matches('^').count(), 5, "only the 5-char primary span: {out}");
    }

    #[test]
    fn render_student_caret_width_is_clamped_to_forty() {
        let src = format!("{}\n", "a".repeat(60));
        let d = Diagnostic::error("E0104", "long", Span::new(0, 60));
        let out = render_student(&file(&src), &d);
        let caret_line = out.lines().find(|l| l.contains('^')).expect("caret");
        assert_eq!(caret_line.matches('^').count(), 40);
    }

    #[test]
    fn render_student_tab_span_caret_uses_one_column() {
        let d = Diagnostic::error("E0104", "bad", Span::new(5, 6));
        let out = render_student(&file("\tsay x\n"), &d);
        assert!(out.contains("    \tsay x\n"), "{out:?}");
        let caret_line = out.lines().find(|l| l.contains('^')).expect("caret");
        assert_eq!(caret_line, "         ^", "the tab counts as one column in the caret line");
    }

    #[test]
    fn render_student_multibyte_caret_counts_characters() {
        let d = Diagnostic::error("E0104", "bad", Span::new(0, 5));
        let out = render_student(&file("caf\u{e9}\n"), &d);
        assert_eq!(out, "ERROR on line 1\n\nbad\n\n    caf\u{e9}\n    ^^^^\n");
    }

    #[test]
    fn render_student_span_ending_inside_a_character_does_not_panic() {
        let d = Diagnostic::error("E0104", "bad", Span::new(0, 4));
        let out = render_student(&file("caf\u{e9}\n"), &d);
        assert_eq!(out.matches('^').count(), 3, "clamped back to the char boundary: {out}");
        assert!(out.contains("caf\u{e9}"), "{out}");
    }

    #[test]
    fn render_student_span_at_eof_still_quotes_and_carets() {
        let d = Diagnostic::error("E0104", "at end", Span::new(5, 5));
        let out = render_student(&file("say 1"), &d);
        assert!(out.contains("    say 1\n"), "{out}");
        assert_eq!(out.matches('^').count(), 1, "{out}");
    }

    #[test]
    fn render_student_empty_source_renders_an_empty_quote() {
        let d = Diagnostic::error("E0104", "nothing", Span::new(0, 0));
        let out = render_student(&file(""), &d);
        assert_eq!(out, "ERROR on line 1\n\nnothing\n\n    \n    ^\n");
    }

    #[test]
    fn render_student_ignores_labels_when_no_primary_line_matches() {
        let d = Diagnostic::error("E0104", "bad", Span::new(0, 3))
            .with_label(Span::new(4, 7), "second line");
        let out = render_student(&file("one\ntwo\n"), &d);
        assert!(out.contains("second line:\n    two\n"), "{out}");
    }

    #[test]
    fn render_normal_full_output_is_exact() {
        let out = render_normal(&file("make x equal to 1\nsay y\n"), &rich());
        let expected = "ERROR on line 2\n\nI do not know `y`.\n\n    say y\n        ^\n\nmade here:\n    make x equal to 1\n\nMake it first.\n\nnote: extra note\n";
        assert_eq!(out, expected);
    }

    #[test]
    fn render_normal_drops_fix_fix_why_and_concept_but_keeps_notes() {
        let out = render_normal(&file("make x equal to 1\nsay y\n"), &rich());
        assert!(!out.contains("To fix, write:"), "{out}");
        assert!(!out.contains("This fixes it because"), "{out}");
        assert!(!out.contains("Learn more"), "{out}");
        assert!(!out.contains("make y equal to 1"), "{out}");
        assert!(out.contains("Make it first."), "{out}");
        assert!(out.contains("note: extra note"), "{out}");
    }

    #[test]
    fn render_normal_skips_same_line_labels() {
        let d = Diagnostic::error("E0104", "bad", Span::new(4, 5))
            .with_label(Span::new(0, 3), "hidden");
        let out = render_normal(&file("say y\n"), &d);
        assert!(!out.contains("hidden"), "{out}");
    }

    #[test]
    fn render_normal_without_explanation_has_no_blank_tail() {
        let d = Diagnostic::error("E0104", "bad", Span::new(4, 5));
        let out = render_normal(&file("say y\n"), &d);
        assert_eq!(out, "ERROR on line 1\n\nbad\n\n    say y\n        ^\n");
    }

    #[test]
    fn render_expert_output_is_exact() {
        let out = render_expert(&file("make x equal to 1\nsay y\n"), &rich());
        assert_eq!(out, "E0344: I do not know `y`. at prog.lagom:2:5\n");
    }

    #[test]
    fn render_expert_uses_character_columns() {
        let f = SourceFile::new("f", "caf\u{e9}\n");
        assert_eq!(
            render_expert(&f, &Diagnostic::error("E0104", "bad", Span::new(2, 3))),
            "E0104: bad at f:1:3\n"
        );
        assert_eq!(
            render_expert(&f, &Diagnostic::error("E0104", "bad", Span::new(3, 4))),
            "E0104: bad at f:1:4\n"
        );
    }

    #[test]
    fn render_expert_ignores_all_teaching_fields() {
        let out = render_expert(&file("make x equal to 1\nsay y\n"), &rich());
        assert!(!out.contains("To fix"), "{out}");
        assert!(!out.contains("Learn more"), "{out}");
        assert!(!out.contains("note:"), "{out}");
        assert!(!out.contains("made here"), "{out}");
    }

    #[test]
    fn verbosity_render_dispatches_to_each_renderer() {
        let f = file("make x equal to 1\nsay y\n");
        let d = rich();
        assert_eq!(Verbosity::Student.render(&f, &d), render_student(&f, &d));
        assert_eq!(Verbosity::Normal.render(&f, &d), render_normal(&f, &d));
        assert_eq!(Verbosity::Expert.render(&f, &d), render_expert(&f, &d));
        assert_ne!(Verbosity::Student.render(&f, &d), Verbosity::Normal.render(&f, &d));
        assert_ne!(Verbosity::Normal.render(&f, &d), Verbosity::Expert.render(&f, &d));
    }

    #[test]
    fn span_len_chars_clamps_both_ends_to_char_boundaries() {
        let f = file("a\u{e9}bc");
        assert_eq!(span_len_chars(&f, Span::new(0, 5), 0), 4);
        assert_eq!(span_len_chars(&f, Span::new(2, 4), 0), 1, "start inside a character advances to the next boundary");
        assert_eq!(span_len_chars(&f, Span::new(0, 100), 0), 4);
        assert_eq!(span_len_chars(&f, Span::new(0, 5), 3), 2);
    }

    #[test]
    fn span_len_chars_clamps_wide_spans_to_forty() {
        let src = "a".repeat(60);
        let f = file(&src);
        assert_eq!(span_len_chars(&f, Span::new(0, 60), 0), 40);
        assert_eq!(span_len_chars(&f, Span::new(0, 39), 0), 39);
        assert_eq!(span_len_chars(&f, Span::new(0, 40), 0), 40);
    }
}
