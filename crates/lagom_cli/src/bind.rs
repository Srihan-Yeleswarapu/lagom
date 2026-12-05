// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom bind` (17.2): read a C header and emit Lagom `from the C library`
//! declarations.
//!
//! Clang parses the header (`-Xclang -ast-dump=json`), so the tool sees the
//! real declarations rather than guessing from text. Only signatures the FFI
//! can represent are emitted: C numbers, C decimals (`double`), and C strings
//! (`char *`). Void returns, pointers other than `char *`, `float`, structs,
//! and arrays are skipped and counted; the emitted file is ordinary Lagom and
//! can be checked with `lagom check`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::args::{CliError, CliResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CType {
    Number,
    Decimal,
    Text,
}

impl CType {
    fn lagom(self) -> &'static str {
        match self {
            CType::Number => "a C number",
            CType::Decimal => "a C decimal",
            CType::Text => "a C string",
        }
    }
}

struct CFn {
    symbol: String,
    params: Vec<(String, CType)>,
    ret: CType,
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str()
}

fn kind(v: &Value) -> &str {
    text(v, "kind").unwrap_or("")
}

/// The absolute file of a node's source location, when clang printed one.
fn loc_file(v: &Value) -> Option<&str> {
    v.get("loc")?.get("file")?.as_str()
}

/// Strip C qualifiers and collapse whitespace.
fn normalize(ty: &str) -> String {
    let mut out = String::new();
    for word in ty.split_whitespace() {
        let word = word.trim_matches(|c| c == '(' || c == ')');
        if matches!(
            word,
            "const"
                | "volatile"
                | "restrict"
                | "__restrict"
                | "__restrict__"
                | "_Nullable"
                | "_Nonnull"
                | "__nullable"
                | "__nonnull"
        ) {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out.trim().to_string()
}

fn is_int_name(t: &str) -> bool {
    matches!(
        t,
        "int"
            | "signed"
            | "signed int"
            | "short"
            | "short int"
            | "signed short"
            | "long"
            | "long int"
            | "long long"
            | "long long int"
            | "unsigned"
            | "unsigned int"
            | "unsigned short"
            | "unsigned long"
            | "unsigned long long"
            | "size_t"
            | "ssize_t"
            | "intptr_t"
            | "uintptr_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "bool"
            | "_Bool"
            | "BOOL"
    )
}

/// A C type the FFI can carry, or why it cannot.
fn map_type(ty: &str, typedefs: &HashMap<String, String>) -> Result<CType, String> {
    let mut t = normalize(ty);
    // Follow typedef chains; a cycle or a missing name ends the walk.
    for _ in 0..16 {
        let Some(next) = typedefs.get(&t) else { break };
        let next = normalize(next);
        if next == t {
            break;
        }
        t = next;
    }
    if t.ends_with('*') {
        let stars = t.chars().rev().take_while(|c| *c == '*').count();
        let base = t.trim_end_matches('*').trim();
        if stars == 1 && base == "char" {
            return Ok(CType::Text);
        }
        return Err(format!("pointer type `{t}` has no Lagom C form"));
    }
    if t.contains('[') {
        return Err(format!("array type `{t}` has no Lagom C form"));
    }
    if t == "double" {
        return Ok(CType::Decimal);
    }
    if t == "float" {
        return Err("`float` is 32-bit; C decimal is 64-bit".to_string());
    }
    if is_int_name(&t) {
        return Ok(CType::Number);
    }
    Err(format!("type `{t}` has no Lagom C form"))
}

/// A Lagom word name derived from a C parameter name.
fn param_name(name: &str, index: usize) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        return format!("argument_{}", index + 1);
    }
    if !out.starts_with(|c: char| c.is_ascii_lowercase() || c == '_') {
        out = format!("argument_{out}");
    }
    out
}

fn valid_symbol(name: &str) -> bool {
    !name.is_empty()
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn collect_typedefs(node: &Value, out: &mut HashMap<String, String>) {
    if kind(node) == "TypedefDecl" {
        if let Some(name) = text(node, "name") {
            let ty = node
                .get("type")
                .and_then(|t| text(t, "desugaredQualType").or_else(|| text(t, "qualType")));
            if let Some(ty) = ty {
                out.insert(name.to_string(), ty.to_string());
            }
        }
    }
    if let Some(inner) = node.get("inner").and_then(|v| v.as_array()) {
        for child in inner {
            collect_typedefs(child, out);
        }
    }
}

/// Walk in source order, tracking the current file the way clang prints it
/// (only the first declaration in a file carries `loc.file`).
fn collect_functions(
    node: &Value,
    target: &str,
    typedefs: &HashMap<String, String>,
    current_file: &mut Option<String>,
    fns: &mut Vec<CFn>,
    skipped: &mut Vec<(String, String)>,
    seen: &mut std::collections::HashSet<String>,
) {
    if let Some(file) = loc_file(node) {
        *current_file = Some(file.to_string());
    }
    if kind(node) == "FunctionDecl" && current_file.as_deref() == Some(target) {
        if let Some(name) = text(node, "name") {
            bind_one(node, name, typedefs, fns, skipped, seen);
        }
    }
    if let Some(inner) = node.get("inner").and_then(|v| v.as_array()) {
        for child in inner {
            collect_functions(child, target, typedefs, current_file, fns, skipped, seen);
        }
    }
}

fn bind_one(
    node: &Value,
    name: &str,
    typedefs: &HashMap<String, String>,
    fns: &mut Vec<CFn>,
    skipped: &mut Vec<(String, String)>,
    seen: &mut std::collections::HashSet<String>,
) {
    if !seen.insert(name.to_string()) {
        return;
    }
    if !valid_symbol(name) {
        skipped.push((name.to_string(), "name is not a Lagom word".to_string()));
        return;
    }
    let Some(qual) = node.get("type").and_then(|t| text(t, "qualType")) else {
        skipped.push((name.to_string(), "no type information".to_string()));
        return;
    };
    // Function-pointer returns are not scalar C values.
    if qual.contains("(*") {
        skipped.push((name.to_string(), "function-pointer signature".to_string()));
        return;
    }
    // The return type ends at the parameter list; `const char *(…)` has no
    // space before its `(`, so split on the first parenthesis, not on " (".
    let Some(paren) = qual.find('(') else {
        skipped.push((name.to_string(), format!("unrecognized signature `{qual}`")));
        return;
    };
    let ret_text = qual[..paren].trim();
    // The FFI has no void return: a C function that returns nothing cannot be
    // declared (`returns` is required and names a value).
    if normalize(ret_text) == "void" {
        skipped.push((name.to_string(), "void return".to_string()));
        return;
    }
    let ret = match map_type(ret_text, typedefs) {
        Ok(t) => t,
        Err(why) => {
            skipped.push((name.to_string(), why));
            return;
        }
    };

    let mut params = Vec::new();
    if let Some(inner) = node.get("inner").and_then(|v| v.as_array()) {
        for (i, child) in inner.iter().enumerate() {
            if kind(child) != "ParmVarDecl" {
                continue;
            }
            let ty = child
                .get("type")
                .and_then(|t| text(t, "desugaredQualType").or_else(|| text(t, "qualType")))
                .unwrap_or("int");
            let mapped = match map_type(ty, typedefs) {
                Ok(t) => t,
                Err(why) => {
                    skipped.push((name.to_string(), why));
                    return;
                }
            };
            let pname = child
                .get("name")
                .and_then(|v| v.as_str())
                .map(|n| param_name(n, i))
                .unwrap_or_else(|| format!("argument_{}", i + 1));
            params.push((pname, mapped));
        }
    }
    fns.push(CFn { symbol: name.to_string(), params, ret });
}

fn render(header: &Path, library: &str, fns: &[CFn]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# Generated by `lagom bind` from {} — review the names, then commit it.\n",
        header.file_name().and_then(|n| n.to_str()).unwrap_or("the header")
    ));
    out.push_str(&format!("from the C library \"{library}\"\n"));
    for f in fns {
        out.push_str(&format!("    function {}\n", f.symbol));
        out.push_str(&format!("        is called \"{}\"\n", f.symbol));
        for (name, ty) in &f.params {
            out.push_str(&format!("        takes {} called {name}\n", ty.lagom()));
        }
        out.push_str(&format!("        returns {}\n", f.ret.lagom()));
    }
    out
}

fn value_arg(rest: &[String], i: &mut usize, flag: &str) -> Result<String, CliError> {
    *i += 1;
    rest.get(*i).cloned().ok_or_else(|| {
        CliError::Message(format!("`{flag}` needs a value after it (try `lagom bind --help`)."))
    })
}

pub fn cmd_bind(rest: &[String]) -> CliResult {
    let mut header: Option<PathBuf> = None;
    let mut library: Option<String> = None;
    let mut output: Option<PathBuf> = None;
    let mut allow: Option<String> = None;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--library" => library = Some(value_arg(rest, &mut i, "--library")?),
            "--allow" => allow = Some(value_arg(rest, &mut i, "--allow")?),
            "-o" | "--output" => output = Some(PathBuf::from(value_arg(rest, &mut i, "-o")?)),
            "--help" | "-h" => {
                println!(
                    "lagom bind <header.h> [--library NAME] [--allow PREFIX] [-o FILE]\n\n\
                     Parse a C header with clang and print Lagom `from the C library`\n\
                     declarations for signatures the FFI can carry (C number, C decimal,\n\
                     C string). Void returns, other pointers, float, arrays, and structs\n\
                     are skipped and reported.\n\n\
                     --library NAME   linker name (default: the header's stem)\n\
                     --allow PREFIX   only emit C symbols starting with PREFIX\n\
                     -o FILE          write to FILE instead of stdout"
                );
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(CliError::Message(format!(
                    "unknown bind flag `{other}` (try `lagom bind --help`)."
                )));
            }
            other => {
                if header.is_some() {
                    return Err(CliError::Message(format!(
                        "`lagom bind` takes one header, but got `{other}` too."
                    )));
                }
                header = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }

    let header = header.ok_or_else(|| {
        CliError::Message("`lagom bind` needs a C header (try `lagom bind --help`).".to_string())
    })?;
    if !header.exists() {
        return Err(CliError::Message(format!(
            "no such header: {}",
            header.display()
        )));
    }
    let header_abs = std::fs::canonicalize(&header)
        .map_err(|e| CliError::Tool(format!("locating {}: {e}", header.display())))?;
    let library = library.unwrap_or_else(|| {
        header
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("c")
            .to_string()
    });

    let clang = std::env::var("LAGOM_CLANG").unwrap_or_else(|_| "clang".to_string());
    let out = Command::new(&clang)
        .args(["-Xclang", "-ast-dump=json", "-fsyntax-only"])
        .arg(&header_abs)
        .output()
        .map_err(|e| {
            CliError::Tool(format!(
                "`lagom bind` needs clang (`{clang}`) to parse C headers, but starting it failed: {e}"
            ))
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(CliError::Message(format!(
            "clang could not parse {}:\n{}",
            header.display(),
            stderr.trim()
        )));
    }
    let ast: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| CliError::Tool(format!("reading clang's AST: {e}")))?;

    let mut typedefs = HashMap::new();
    collect_typedefs(&ast, &mut typedefs);
    let target = header_abs.to_string_lossy().into_owned();
    let mut fns = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current_file = None;
    collect_functions(
        &ast,
        &target,
        &typedefs,
        &mut current_file,
        &mut fns,
        &mut skipped,
        &mut seen,
    );
    if let Some(prefix) = &allow {
        fns.retain(|f| f.symbol.starts_with(prefix));
        skipped.retain(|(name, _)| name.starts_with(prefix));
    }

    if fns.is_empty() {
        return Err(CliError::Message(format!(
            "no C functions in {} have signatures this FFI can carry (C number, C decimal, C string).\n\
             Skipped {} function(s).\n\
             Declare the ones you need by hand — see `lagom explain` and validation/ffi_sqlite.lagom.",
            header.display(),
            skipped.len()
        )));
    }

    let rendered = render(&header, &library, &fns);
    match output {
        Some(path) => {
            std::fs::write(&path, &rendered)
                .map_err(|e| CliError::Message(format!("writing {}: {e}", path.display())))?;
            println!(
                "wrote {} declaration{} to {}",
                fns.len(),
                if fns.len() == 1 { "" } else { "s" },
                path.display()
            );
        }
        None => print!("{rendered}"),
    }

    if !skipped.is_empty() {
        eprintln!(
            "skipped {} function{} with no Lagom C form:",
            skipped.len(),
            if skipped.len() == 1 { "" } else { "s" }
        );
        for (name, why) in skipped.iter().take(12) {
            eprintln!("  {name}: {why}");
        }
        if skipped.len() > 12 {
            eprintln!("  … and {} more", skipped.len() - 12);
        }
    }
    Ok(())
}
