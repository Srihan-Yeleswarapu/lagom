// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom lsp`: the stdio language server (00 §26.4, doc 09 §4).
//! Full-text sync, diagnostics, hover, definition, references, and rename; LSP positions stay at the protocol edge.

use std::collections::HashMap;
use std::io::{BufRead, Write};

use lagom_diagnostics::{Diagnostic, Severity, Span};
use serde_json::{json, Value};

type Checked = lagom_sema::CheckedProgram;

pub fn cmd_lsp(_rest: &[String]) -> super::args::CliResult {
    run()
}

pub fn run() -> super::args::CliResult {
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut server = Server::new();
    loop {
        let Some(body) = read_message(&mut reader) else {
            break; // clean EOF: the editor closed the pipe
        };
        let Ok(message) = serde_json::from_str::<Value>(&body) else {
            eprintln!("lagom lsp: skipping an unparseable message");
            continue;
        };
        let id = message.get("id").cloned();
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);

        match method {
            "initialize" => respond(
                id,
                Some(json!({
                    "capabilities": {
                        "textDocumentSync": { "openClose": true, "change": 2 },
                        "hoverProvider": true,
                        "definitionProvider": true,
                    },
                    "serverInfo": { "name": "lagom" }
                })),
                None,
            ),
            "initialized" | "$/cancelRequest" | "$/setTrace" => {}
            "shutdown" => respond(id, Some(Value::Null), None),
            "exit" => break,
            "textDocument/didOpen" => {
                let doc = params.get("textDocument");
                let uri = doc.and_then(|d| d.get("uri")).and_then(Value::as_str);
                let text = doc.and_then(|d| d.get("text")).and_then(Value::as_str);
                if let (Some(uri), Some(text)) = (uri, text) {
                    server.open(uri, text);
                }
            }
            "textDocument/didChange" => {
                // apply edits in order, then reanalyze once
                let uri = params
                    .get("textDocument")
                    .and_then(|d| d.get("uri"))
                    .and_then(Value::as_str);
                let changes = params
                    .get("contentChanges")
                    .and_then(Value::as_array);
                if let (Some(uri), Some(changes)) = (uri, changes) {
                    server.apply_changes(uri, changes);
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = params
                    .get("textDocument")
                    .and_then(|d| d.get("uri"))
                    .and_then(Value::as_str)
                {
                    server.close(uri);
                }
            }
            "textDocument/hover" => {
                let result = server.with_position(&params, |server, uri, src, position| {
                    server.hover(uri, src, &position)
                });
                respond(id, Some(result.unwrap_or(Value::Null)), None);
            }
            "textDocument/definition" => {
                let result = server.with_position(&params, |server, uri, src, position| {
                    server.definition(uri, src, &position)
                });
                respond(id, Some(result.unwrap_or(Value::Null)), None);
            }
            "textDocument/rename" => {
                let result = server.with_position_and_new_name(&params, |server, uri, src, position, new_name| {
                    server.rename(uri, src, &position, &new_name)
                });
                // rename failure answers an error so the editor does not hang
                match result {
                    Some(Ok(changes)) => respond(id, Some(changes), None),
                    Some(Err(reason)) => respond(
                        id,
                        None,
                        Some(json!({
                            "code": -32602,
                            "message": reason,
                        })),
                    ),
                    None => respond(id, Some(Value::Null), None),
                }
            }
            "textDocument/references" => {
                let include = params
                    .get("context")
                    .and_then(|c| c.get("includeDeclaration"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let result = server.with_position(&params, |server, uri, src, position| {
                    server.references(uri, src, &position, include)
                });
                respond(id, Some(result.unwrap_or(Value::Null)), None);
            }
            other => {
                // answer unknown requests; drop unknown notifications
                if id.is_some() {
                    respond(
                        id,
                        None,
                        Some(json!({
                            "code": -32601,
                            "message": format!("`lagom lsp` does not implement `{other}`."),
                        })),
                    );
                }
            }
        }
    }
    Ok(())
}


struct Server {
    docs: HashMap<String, String>,
    checked: HashMap<String, Checked>,
}

impl Server {
    fn new() -> Self {
        Server {
            docs: HashMap::new(),
            checked: HashMap::new(),
        }
    }

    fn open(&mut self, uri: &str, text: &str) {
        self.docs.insert(uri.to_string(), text.to_string());
        self.refresh(uri);
    }

    /// Apply a didChange batch in order, then reanalyze once.
    fn apply_changes(&mut self, uri: &str, changes: &[Value]) {
        let mut text = self
            .docs
            .get(uri)
            .cloned()
            .unwrap_or_default();
        for change in changes {
            let new_text = change.get("text").and_then(Value::as_str).unwrap_or("");
            match read_range(change.get("range")) {
                None => text = new_text.to_string(),
                Some((start, end)) => {
                    let start = offset_at(&text, &start);
                    let end = offset_at(&text, &end);
                    let end = end.max(start);
                    let mut spliced = String::with_capacity(text.len() + new_text.len());
                    spliced.push_str(&text[..start]);
                    spliced.push_str(new_text);
                    spliced.push_str(&text[end..]);
                    text = spliced;
                }
            }
        }
        self.docs.insert(uri.to_string(), text.clone());
        self.refresh(uri);
    }

    fn refresh(&mut self, uri: &str) {
        let (checked, diags) = {
            let text = self.docs.get(uri).cloned().unwrap_or_default();
            analyze(&text)
        };
        if let Some(checked) = checked {
            self.checked.insert(uri.to_string(), checked);
        } else {
            self.checked.remove(uri);
        }
        if let Some(text) = self.docs.get(uri) {
            publish_diagnostics(uri, &diags, text);
        }
    }

    fn close(&mut self, uri: &str) {
        self.docs.remove(uri);
        self.checked.remove(uri);
        publish_diagnostics(uri, &[], "");
    }

    fn with_position<R>(
        &self,
        params: &Value,
        f: impl FnOnce(&Self, &str, &str, Position) -> R,
    ) -> Option<R> {
        let uri = params
            .get("textDocument")
            .and_then(|d| d.get("uri"))
            .and_then(Value::as_str)?;
        let src = self.docs.get(uri)?;
        let position = Position::from_json(params.get("position"))?;
        Some(f(self, uri, src, position))
    }

    /// `newName` must parse as the same kind of name run.
    fn with_position_and_new_name<R>(
        &self,
        params: &Value,
        f: impl FnOnce(&Self, &str, &str, Position, &str) -> R,
    ) -> Option<R> {
        let new_name = params.get("newName").and_then(Value::as_str)?;
        self.with_position(params, |server, uri, src, position| {
            f(server, uri, src, position, new_name)
        })
    }

    fn hover(&self, uri: &str, src: &str, position: &Position) -> Value {
        let Some(checked) = self.checked.get(uri) else {
            return Value::Null; // hover on a broken program has no types to show
        };
        let offset = offset_at(src, position);
        // narrowest typed span at the offset is the token under the cursor
        let mut best: Option<(Span, &lagom_sema::Type)> = None;
        for (span, ty) in &checked.node_types {
            if span.start <= offset && offset < span.end {
                let better = match best {
                    None => true,
                    Some((b, _)) => span.end - span.start < b.end - b.start,
                };
                if better {
                    best = Some((*span, ty));
                }
            }
        }
        match best {
            None => Value::Null,
            Some((span, ty)) => {
                let label = safe_slice(src, span.start, span.end).trim().to_string();
                json!({
                    "contents": {
                        "kind": "markdown",
                        "value": format!("`{label}` is a `{}`", ty.display()),
                    },
                    "range": range_of(src, span),
                })
            }
        }
    }

    fn definition(&self, uri: &str, src: &str, position: &Position) -> Value {
        let Some(checked) = self.checked.get(uri) else {
            return Value::Null;
        };
        let offset = offset_at(src, position);
        self.find_target(uri, src, checked, offset)
            .map(|target| location(uri, src, target.decl_span()))
            .unwrap_or(Value::Null)
    }

    /// Entity under the cursor, shared by definition, rename, and references.
    fn find_target(
        &self,
        uri: &str,
        src: &str,
        checked: &Checked,
        offset: usize,
    ) -> Option<Target> {
        let _ = uri;
        // 0. cursor on a declaration
        let decl_hits: Vec<&Span> = checked
            .resolved_uses
            .values()
            .filter(|decl| decl.start <= offset && offset < decl.end)
            .collect();
        if let Some(decl) = decl_hits.iter().min_by_key(|s| s.end - s.start) {
            return Some(Target::Use(**decl));
        }

        // 1. resolved use
        if let Some(decl) = smallest_containing(&checked.resolved_uses, offset)
            .and_then(|use_span| checked.resolved_uses.get(use_span))
        {
            return Some(Target::Use(*decl));
        }


        // 2. call: callee text names a checked function
        let callee_hit = checked
            .callee_spans
            .values()
            .filter(|s| s.start <= offset && offset < s.end)
            .min_by_key(|s| s.end - s.start)
            .copied();
        if let Some(callee_span) = callee_hit {
            let name = safe_slice(src, callee_span.start, callee_span.end);
            let wanted = name.trim();
            if let Some(decl) = decl_span_of(checked, wanted) {
                return Some(Target::Callable { decl });
            }
        }

        // 3. bare word matching a callable name (single words only)
        if let Some(word) = word_at(src, offset) {
            if let Some(decl) = decl_span_of(checked, &word) {
                return Some(Target::Callable { decl });
            }
        }
        None
    }

    fn spans_of_target(&self, src: &str, checked: &Checked, target: &Target) -> Vec<Span> {
        let decl = target.decl_span();
        let mut spans: Vec<Span> = checked
            .resolved_uses
            .iter()
            .filter(|(_, use_decl)| *use_decl == &decl)
            .map(|(use_span, _)| *use_span)
            .collect();
        // callables also add call sites whose callee text matches the callable name
        let own_name = safe_slice(src, decl.start, decl.end).trim().to_string();
        let is_callable = decl_span_of(checked, &own_name) == Some(decl);
        if is_callable {
            for callee_span in checked.callee_spans.values() {
                let text = safe_slice(src, callee_span.start, callee_span.end);
                if text.trim() == own_name {
                    spans.push(*callee_span);
                }
            }
        }
        // Span has no ordering; sort and dedup by start offset
        spans.sort_by_key(|s| s.start);
        spans.dedup_by_key(|s| s.start);
        spans
    }

    fn references(
        &self,
        uri: &str,
        src: &str,
        position: &Position,
        include_declaration: bool,
    ) -> Value {
        let Some(checked) = self.checked.get(uri) else {
            return Value::Null;
        };
        let offset = offset_at(src, position);
        let Some(target) = self.find_target(uri, src, checked, offset) else {
            return Value::Null;
        };
        let mut locations = Vec::new();
        if include_declaration {
            locations.push(location(uri, src, target.decl_span()));
        }
        for span in self.spans_of_target(src, checked, &target) {
            locations.push(location(uri, src, span));
        }
        Value::Array(locations)
    }

    fn rename(
        &self,
        uri: &str,
        src: &str,
        position: &Position,
        new_name: &str,
    ) -> Result<Value, String> {
        let Some(checked) = self.checked.get(uri) else {
            return Err("this document does not check clean, so rename would guess — fix the errors first.".to_string());
        };
        let offset = offset_at(src, position);
        let Some(target) = self.find_target(uri, src, checked, offset) else {
            return Err(
                "rename follows what the checker resolved — match pattern names have no table yet."
                    .to_string(),
            );
        };
        let normalized: Vec<&str> = new_name.split_whitespace().collect();
        if normalized.is_empty()
            || !normalized
                .iter()
                .all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            return Err(
                "names are word runs: letters, digits and single spaces only (7.0.3).".to_string(),
            );
        }
        let replacement = normalized.join(" ");
        let mut edits = vec![edit_of(uri, src, target.decl_span(), &replacement)];
        for span in self.spans_of_target(src, checked, &target) {
            edits.push(edit_of(uri, src, span, &replacement));
        }
        Ok(json!({ "changes": { uri: edits } }))
    }
}

enum Target {
    Use(Span),
    Callable { decl: Span },
}

impl Target {
    fn decl_span(&self) -> Span {
        match self {
            Target::Use(span) => *span,
            Target::Callable { decl, .. } => *decl,
        }
    }
}

fn edit_of(uri: &str, src: &str, span: Span, replacement: &str) -> Value {
    let _ = uri;
    json!({ "range": range_of(src, span), "newText": replacement })
}

fn smallest_containing<V>(map: &HashMap<Span, V>, offset: usize) -> Option<&Span> {
    map.keys()
        .filter(|s| s.start <= offset && offset < s.end)
        .min_by_key(|s| s.end - s.start)
}

fn decl_span_of(checked: &Checked, name: &str) -> Option<Span> {
    for item in &checked.items {
        match item {
            lagom_sema::CheckedItem::Function(f) => {
                if f.name == name {
                    return Some(f.name_span);
                }
            }
            lagom_sema::CheckedItem::Class {
                methods,
                constructions,
                ..
            } => {
                for (method_name, f) in methods {
                    if method_name == name || f.name == name {
                        return Some(f.name_span);
                    }
                }
                for f in constructions {
                    if f.name == name {
                        return Some(f.name_span);
                    }
                }
            }
            lagom_sema::CheckedItem::Test(f) => {
                if f.name == name {
                    return Some(f.name_span);
                }
            }
            _ => {}
        }
    }
    None
}

fn word_at(src: &str, offset: usize) -> Option<String> {
    let bytes = src.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = offset.min(src.len());
    while start > 0 && is_word(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset.min(src.len());
    while end < bytes.len() && is_word(bytes[end]) {
        end += 1;
    }
    if start == end {
        None
    } else {
        Some(src[start..end].to_string())
    }
}

/// One analysis pass: checked program (None if errors) and diagnostics to publish.
fn analyze(src: &str) -> (Option<Checked>, Vec<Diagnostic>) {
    let (program, parse_diags) = lagom_parser::parse(src);
    if !parse_diags.is_empty() {
        return (None, parse_diags);
    }
    let checked = lagom_sema::check(&program, src);
    let items = checked.diags.items.clone();
    if items.iter().any(|d| d.severity == Severity::Error) {
        // errors only; warnings during a failing check are noise
        return (
            None,
            items
                .into_iter()
                .filter(|d| d.severity == Severity::Error)
                .collect(),
        );
    }
    let warnings: Vec<Diagnostic> = items
        .into_iter()
        .filter(|d| d.severity == Severity::Warning)
        .collect();
    // verification re-runs check; cheap on small documents
    let verify_check = lagom_sema::check(&program, src);
    let mir = lagom_mir::lower(lagom_hir::lower(verify_check));
    if let Err(message) = lagom_mir::verify(&mir) {
        return (
            None,
            vec![Diagnostic {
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
            }],
        );
    }
    (Some(checked), warnings)
}

fn publish_diagnostics(uri: &str, diags: &[Diagnostic], src: &str) {
    let items: Vec<Value> = diags
        .iter()
        .map(|d| {
            let mut message = d.message.clone();
            if let Some(fix) = &d.fix {
                message.push_str(&format!("\n\nTo fix, write: {fix}"));
            }
            json!({
                "range": range_of(src, d.span),
                "severity": severity_code(d.severity),
                "code": d.code,
                "message": message,
                "source": "Lagom",
            })
        })
        .collect();
    notify(
        "textDocument/publishDiagnostics",
        json!({ "uri": uri, "diagnostics": items }),
    );
}

fn severity_code(s: Severity) -> u8 {
    match s {
        Severity::Error => 1,
        Severity::Warning => 2,
        Severity::Note => 3,
    }
}

// position conversion (UTF-16)

struct Position {
    line: usize,
    character: usize,
}

fn read_range(range: Option<&Value>) -> Option<(Position, Position)> {
    let range = range?.as_object()?;
    let start = Position::from_json(range.get("start"))?;
    let end = Position::from_json(range.get("end"))?;
    Some((start, end))
}

impl Position {
    fn from_json(p: Option<&Value>) -> Option<Position> {
        let p = p?.as_object()?;
        Some(Position {
            line: p.get("line")?.as_u64()? as usize,
            character: p.get("character")?.as_u64()? as usize,
        })
    }
}

fn offset_at(src: &str, p: &Position) -> usize {
    let mut line = 0usize;
    let mut offset = 0usize;
    for text in src.split_inclusive('\n') {
        if line == p.line {
            let mut utf16 = 0usize;
            for ch in text.chars() {
                if utf16 >= p.character {
                    break;
                }
                utf16 += ch.len_utf16();
                offset += ch.len_utf8();
            }
            return offset;
        }
        offset += text.len();
        line += 1;
    }
    offset.min(src.len())
}

fn range_of(src: &str, span: Span) -> Value {
    json!({
        "start": point_of(src, span.start),
        "end": point_of(src, span.end),
    })
}

fn point_of(src: &str, offset: usize) -> Value {
    let mut o = offset.min(src.len());
    while o > 0 && !src.is_char_boundary(o) {
        o -= 1;
    }
    let mut line = 0usize;
    let mut utf16 = 0usize;
    for (i, ch) in src.char_indices() {
        if i >= o {
            break;
        }
        if ch == '\n' {
            line += 1;
            utf16 = 0;
        } else {
            utf16 += ch.len_utf16();
        }
    }
    json!({ "line": line, "character": utf16 })
}

fn location(uri: &str, src: &str, span: Span) -> Value {
    json!({ "uri": uri, "range": range_of(src, span) })
}

fn safe_slice(src: &str, start: usize, end: usize) -> String {
    let clamp = |mut o: usize| {
        while o > 0 && !src.is_char_boundary(o) {
            o -= 1;
        }
        o
    };
    let start = clamp(start);
    let end = clamp(end).max(start);
    src[start..end].to_string()
}

// tests

#[cfg(test)]
mod analysis_tests {
    use super::*;

    #[test]
    fn analyze_produces_side_tables_for_a_clean_program() {
        let src = "make top score equal to 10\n\nif top score is greater than 5\n    say \"high\"\n";
        let (checked, diags) = analyze(src);
        let some = checked.expect("a clean program yields its side tables");
        assert!(diags.is_empty(), "clean: {diags:?}");
        assert!(
            !some.node_types.is_empty(),
            "the span-keyed type table is populated"
        );
        assert!(
            some.resolved_uses
                .values()
                .any(|decl| src[decl.start..].starts_with("top score")),
            "resolved_uses carries the run → decl edge; got {:?}",
            some.resolved_uses
        );
    }

    #[test]
    fn a_ranged_change_splices_its_span() {
        let mut server = Server::new();
        server.open(
            "file:///t.lagom",
            "make a equal to 1\nmake b equal to 2\n",
        );
        let changes = vec![
            serde_json::json!({
                "range": {"start": {"line": 1, "character": 16}, "end": {"line": 1, "character": 17}},
                "text": "20"
            }),
            serde_json::json!({
                "range": {"start": {"line": 0, "character": 16}, "end": {"line": 0, "character": 17}},
                "text": ""
            }),
        ];
        server.apply_changes("file:///t.lagom", &changes);
        let text = server.docs.get("file:///t.lagom").expect("document").as_str();
        assert_eq!(text, "make a equal to \nmake b equal to 20\n", "replace 2 with 20, delete the 1");
    }

    #[test]
    fn a_change_without_range_replaces_the_document() {
        let mut server = Server::new();
        server.open("file:///t.lagom", "say \"hi\"\n");
        server.apply_changes(
            "file:///t.lagom",
            &[serde_json::json!({ "text": "say \"bye\"\n" })],
        );
        assert_eq!(
            server.docs.get("file:///t.lagom").map(String::as_str),
            Some("say \"bye\"\n")
        );
    }

    #[test]
    fn a_change_for_an_unknown_document_starts_fresh() {
        let mut server = Server::new();
        server.apply_changes(
            "file:///never.lagom",
            &[serde_json::json!({
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                "text": "say \"x\"\n"
            })],
        );
        assert_eq!(
            server.docs.get("file:///never.lagom").map(String::as_str),
            Some("say \"x\"\n")
        );
    }

    #[test]
    fn offset_at_reads_lsp_positions() {
        let src = "ab\nmake x equal to 1\n";
        assert_eq!(offset_at(src, &Position { line: 1, character: 7 }), 10);
        assert_eq!(offset_at(src, &Position { line: 0, character: 1 }), 1);
        assert_eq!(offset_at("x", &Position { line: 5, character: 0 }), 1);
    }
}

// framing

pub(crate) fn read_message(reader: &mut impl BufRead) -> Option<String> {
    let mut length = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length:") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length?;
    let mut buf = vec![0u8; length];
    reader.read_exact(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn write_message(body: &Value) {
    let Ok(text) = serde_json::to_string(body) else {
        return;
    };
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "Content-Length: {}\r\n\r\n{}", text.len(), text);
    let _ = out.flush();
    // stdout is the LSP channel; chatter goes to stderr
}

fn respond(id: Option<Value>, result: Option<Value>, error: Option<Value>) {
    let Some(id) = id else { return };
    let mut body = json!({ "jsonrpc": "2.0", "id": id });
    if let Some(result) = result {
        body.as_object_mut()
            .unwrap()
            .insert("result".into(), result);
    }
    if let Some(error) = error {
        body.as_object_mut().unwrap().insert("error".into(), error);
    }
    write_message(&body);
}

fn notify(method: &str, params: Value) {
    let body = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    write_message(&body);
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn read_message_reads_framed_payloads() {
        let frame = b"Content-Length: 2\r\n\r\n{}";
        let mut cur = Cursor::new(frame.to_vec());
        assert_eq!(read_message(&mut cur), Some("{}".to_string()));
        let extra = b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 3\r\n\r\nabc";
        let mut cur = Cursor::new(extra.to_vec());
        assert_eq!(read_message(&mut cur), Some("abc".to_string()));
        let two = b"Content-Length: 2\r\n\r\n{}Content-Length: 5\r\n\r\n[1,2]";
        let mut cur = Cursor::new(two.to_vec());
        assert_eq!(read_message(&mut cur), Some("{}".to_string()));
        assert_eq!(read_message(&mut cur), Some("[1,2]".to_string()));
        assert_eq!(read_message(&mut cur), None);
    }

    #[test]
    fn read_message_returns_none_on_empty_truncated_or_malformed_frames() {
        let mut empty = Cursor::new(Vec::new());
        assert_eq!(read_message(&mut empty), None);
        let mut no_len = Cursor::new(b"Content-Type: x\r\n\r\n{}".to_vec());
        assert_eq!(read_message(&mut no_len), None);
        let mut bad_len = Cursor::new(b"Content-Length: abc\r\n\r\n{}".to_vec());
        assert_eq!(read_message(&mut bad_len), None);
        let mut short = Cursor::new(b"Content-Length: 10\r\n\r\n{}".to_vec());
        assert_eq!(read_message(&mut short), None);
    }

    #[test]
    fn position_from_json_validates_fields() {
        let p = Position::from_json(Some(&json!({"line": 2, "character": 3}))).unwrap();
        assert_eq!((p.line, p.character), (2, 3));
        assert!(Position::from_json(None).is_none());
        assert!(Position::from_json(Some(&json!({"line": 1}))).is_none());
        assert!(Position::from_json(Some(&json!({"character": 1}))).is_none());
        assert!(Position::from_json(Some(&json!({"line": -1, "character": 0}))).is_none());
        assert!(Position::from_json(Some(&json!("nope"))).is_none());
    }

    #[test]
    fn read_range_requires_start_and_end() {
        let range = json!({
            "start": {"line": 1, "character": 2},
            "end": {"line": 3, "character": 4}
        });
        let (s, e) = read_range(Some(&range)).unwrap();
        assert_eq!((s.line, s.character), (1, 2));
        assert_eq!((e.line, e.character), (3, 4));
        assert!(read_range(None).is_none());
        assert!(read_range(Some(&json!({"start": {"line": 1, "character": 2}}))).is_none());
        assert!(read_range(Some(&json!([]))).is_none());
    }

    #[test]
    fn offset_at_converts_utf16_positions_to_byte_offsets() {
        let src = "ab\nmake x equal to 1\n";
        assert_eq!(offset_at(src, &Position { line: 0, character: 0 }), 0);
        assert_eq!(offset_at(src, &Position { line: 0, character: 1 }), 1);
        assert_eq!(offset_at(src, &Position { line: 1, character: 0 }), 3);
        assert_eq!(offset_at(src, &Position { line: 1, character: 11 }), 14);
        assert_eq!(offset_at("x", &Position { line: 5, character: 0 }), 1);
    }

    #[test]
    fn offset_at_counts_utf16_code_units_for_astral_characters() {
        let src = "😀x\ny";
        assert_eq!(offset_at(src, &Position { line: 0, character: 0 }), 0);
        assert_eq!(offset_at(src, &Position { line: 0, character: 1 }), 4);
        assert_eq!(offset_at(src, &Position { line: 0, character: 2 }), 4);
        assert_eq!(offset_at(src, &Position { line: 0, character: 3 }), 5);
        assert_eq!(offset_at(src, &Position { line: 1, character: 0 }), 6);
        assert_eq!(offset_at(src, &Position { line: 1, character: 1 }), 7);
    }

    #[test]
    fn point_of_clamps_offsets_and_counts_utf16_columns() {
        let src = "a😀b\nc";
        assert_eq!(point_of(src, 0), json!({"line": 0, "character": 0}));
        assert_eq!(point_of(src, 1), json!({"line": 0, "character": 1}));
        // offset inside the emoji clamps to a char boundary
        assert_eq!(point_of(src, 2), json!({"line": 0, "character": 1}));
        assert_eq!(point_of(src, 5), json!({"line": 0, "character": 3}));
        assert_eq!(point_of(src, 6), json!({"line": 0, "character": 4}));
        assert_eq!(point_of(src, 7), json!({"line": 1, "character": 0}));
        assert_eq!(point_of(src, 999), json!({"line": 1, "character": 1}));
    }

    #[test]
    fn range_of_builds_lsp_start_and_end_points() {
        let src = "😀\nsay x\n";
        assert_eq!(
            range_of(src, Span::new(5, 8)),
            json!({"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3}})
        );
        assert_eq!(
            range_of(src, Span::new(0, 4)),
            json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}})
        );
    }

    #[test]
    fn safe_slice_clamps_inside_multibyte_chars_and_orders_bounds() {
        let src = "aébc";
        assert_eq!(safe_slice(src, 0, 1), "a");
        assert_eq!(safe_slice(src, 1, 3), "é");
        assert_eq!(safe_slice(src, 2, 3), "é");
        assert_eq!(safe_slice(src, 3, 2), "");
        assert_eq!(safe_slice(src, 4, 99), "c");
        assert_eq!(safe_slice(src, 99, 99), "");
        assert_eq!(safe_slice(src, 2, 2), "");
    }

    #[test]
    fn severity_code_maps_error_warning_note() {
        assert_eq!(severity_code(Severity::Error), 1);
        assert_eq!(severity_code(Severity::Warning), 2);
        assert_eq!(severity_code(Severity::Note), 3);
    }

    #[test]
    fn word_at_finds_word_under_or_next_to_the_cursor() {
        assert_eq!(word_at("make total score", 2), Some("make".into()));
        assert_eq!(word_at("make total score", 7), Some("total".into()));
        assert_eq!(word_at("make total score", 10), Some("total".into()));
        assert_eq!(word_at("make total score", 11), Some("score".into()));
        assert_eq!(word_at("  abc", 0), None);
        assert_eq!(word_at("  abc", 2), Some("abc".into()));
        assert_eq!(word_at("a+b", 1), Some("a".into()));
        assert_eq!(word_at("", 0), None);
        assert_eq!(word_at("x_1", 1), Some("x_1".into()));
        assert_eq!(word_at("abc", 99), Some("abc".into()));
    }

    #[test]
    fn smallest_containing_prefers_the_narrowest_span() {
        let mut map = HashMap::new();
        map.insert(Span::new(0, 10), "outer");
        map.insert(Span::new(2, 5), "inner");
        assert_eq!(smallest_containing(&map, 3).copied(), Some(Span::new(2, 5)));
        assert_eq!(smallest_containing(&map, 1).copied(), Some(Span::new(0, 10)));
        assert_eq!(smallest_containing(&map, 5).copied(), Some(Span::new(0, 10)));
        assert_eq!(smallest_containing(&map, 10).copied(), None);
        assert_eq!(smallest_containing(&map, 0).copied(), Some(Span::new(0, 10)));
    }

    #[test]
    fn analyze_distinguishes_parse_sema_and_clean_results() {
        let (checked, diags) = analyze("say \"ok\"\n");
        assert!(checked.is_some());
        assert!(diags.is_empty());
        let (checked, diags) = analyze("make ====\n");
        assert!(checked.is_none());
        assert!(!diags.is_empty());
        let (checked, diags) = analyze("say nobody\n");
        assert!(checked.is_none());
        assert!(diags.iter().all(|d| d.severity == Severity::Error));
    }

    const MULTIWORD_SRC: &str = "make top score equal to 10\nsay top score\n";

    #[test]
    fn server_hover_and_definition_follow_a_multiword_binding() {
        let uri = "file:///multi.lagom";
        let mut server = Server::new();
        server.open(uri, MULTIWORD_SRC);
        let use_pos = Position { line: 1, character: 6 };
        let hover = server.hover(uri, MULTIWORD_SRC, &use_pos);
        let text = hover["contents"]["value"].as_str().expect("hover text");
        assert!(text.contains("is a `number`"), "{text}");
        assert!(hover["range"]["start"]["line"].is_number(), "{hover}");
        let def = server.definition(uri, MULTIWORD_SRC, &use_pos);
        assert_eq!(def["uri"], uri);
        assert_eq!(def["range"]["start"], json!({"line": 0, "character": 5}));
        assert_eq!(def["range"]["end"], json!({"line": 0, "character": 15}));
        let decl_pos = Position { line: 0, character: 6 };
        let def_decl = server.definition(uri, MULTIWORD_SRC, &decl_pos);
        assert_eq!(def_decl["range"]["start"], json!({"line": 0, "character": 5}));
    }

    #[test]
    fn server_references_include_or_exclude_the_declaration() {
        let uri = "file:///refs.lagom";
        let mut server = Server::new();
        server.open(uri, MULTIWORD_SRC);
        let use_pos = Position { line: 1, character: 6 };
        let without = server.references(uri, MULTIWORD_SRC, &use_pos, false);
        let without = without.as_array().expect("array of locations");
        assert!(!without.is_empty());
        assert!(without.iter().all(|loc| loc["range"]["start"]["line"] == json!(1)), "{without:?}");
        let with = server.references(uri, MULTIWORD_SRC, &use_pos, true);
        let with = with.as_array().expect("array of locations");
        assert_eq!(with.len(), without.len() + 1);
        assert!(with.iter().any(|loc| loc["range"]["start"] == json!({"line": 0, "character": 5})));
    }

    #[test]
    fn server_rename_rewrites_declaration_and_uses_with_valid_names() {
        let uri = "file:///rename.lagom";
        let mut server = Server::new();
        server.open(uri, MULTIWORD_SRC);
        let use_pos = Position { line: 1, character: 6 };
        let changes = server.rename(uri, MULTIWORD_SRC, &use_pos, "total  count").expect("rename");
        let edits = changes["changes"][uri].as_array().expect("edits array");
        assert!(edits.len() >= 2, "{changes}");
        assert!(edits.iter().all(|e| e["newText"] == "total count"), "{changes}");
        assert!(edits.iter().any(|e| e["range"]["start"]["line"] == json!(0)));
        assert!(edits.iter().any(|e| e["range"]["start"]["line"] == json!(1)));
        let err = server.rename(uri, MULTIWORD_SRC, &use_pos, "bad-name").unwrap_err();
        assert!(err.contains("word runs"), "{err}");
        let err = server.rename(uri, MULTIWORD_SRC, &use_pos, "   ").unwrap_err();
        assert!(err.contains("word runs"), "{err}");
    }

    #[test]
    fn server_rename_refuses_broken_documents_and_untracked_targets() {
        let uri = "file:///broken.lagom";
        let mut server = Server::new();
        server.open(uri, "say nobody\n");
        let err = server.rename(uri, "say nobody\n", &Position { line: 0, character: 4 }, "x").unwrap_err();
        assert!(err.contains("does not check clean"), "{err}");
        let uri2 = "file:///literal.lagom";
        let mut server = Server::new();
        server.open(uri2, MULTIWORD_SRC);
        let on_number = Position { line: 0, character: 24 };
        let err = server.rename(uri2, MULTIWORD_SRC, &on_number, "x").unwrap_err();
        assert!(err.contains("match pattern names"), "{err}");
        assert!(server.definition(uri2, MULTIWORD_SRC, &on_number).is_null());
        assert!(server.references(uri2, MULTIWORD_SRC, &on_number, true).is_null());
    }

    #[test]
    fn server_close_removes_state_and_queries_return_null() {
        let uri = "file:///close.lagom";
        let mut server = Server::new();
        server.open(uri, "say 1\n");
        assert!(server.checked.contains_key(uri));
        server.close(uri);
        assert!(!server.docs.contains_key(uri));
        assert!(!server.checked.contains_key(uri));
        let pos = Position { line: 0, character: 1 };
        assert!(server.hover(uri, "say 1\n", &pos).is_null());
        assert!(server.definition(uri, "say 1\n", &pos).is_null());
        assert!(server.references(uri, "say 1\n", &pos, true).is_null());
    }

    #[test]
    fn server_apply_changes_splices_after_a_multibyte_line() {
        let uri = "file:///utf16.lagom";
        let mut server = Server::new();
        let start = "# 😀\nmake x equal to 1\n";
        server.open(uri, start);
        server.apply_changes(
            uri,
            &[json!({
                "range": {"start": {"line": 1, "character": 16}, "end": {"line": 1, "character": 17}},
                "text": "20"
            })],
        );
        assert_eq!(
            server.docs.get(uri).map(String::as_str),
            Some("# 😀\nmake x equal to 20\n")
        );
        let pos = Position { line: 1, character: 17 };
        let hover = server.hover(uri, "# 😀\nmake x equal to 20\n", &pos);
        assert!(!hover.is_null(), "edited numeric literal is typed: {hover}");
    }

    #[test]
    fn with_position_requires_uri_open_document_and_position() {
        let mut server = Server::new();
        server.open("file:///p.lagom", "say 1\n");
        let run = |params: &Value| {
            server.with_position(params, |_, _, _, _| 7)
        };
        assert_eq!(
            run(&json!({"textDocument": {"uri": "file:///p.lagom"}, "position": {"line": 0, "character": 1}})),
            Some(7)
        );
        assert_eq!(run(&json!({"position": {"line": 0, "character": 1}})), None);
        assert_eq!(
            run(&json!({"textDocument": {"uri": "file:///missing.lagom"}, "position": {"line": 0, "character": 1}})),
            None
        );
        assert_eq!(
            run(&json!({"textDocument": {"uri": "file:///p.lagom"}})),
            None
        );
        assert_eq!(
            server.with_position_and_new_name(
                &json!({"textDocument": {"uri": "file:///p.lagom"}, "position": {"line": 0, "character": 1}}),
                |_, _, _, _, new_name| new_name.to_string()
            ),
            None
        );
    }
}

