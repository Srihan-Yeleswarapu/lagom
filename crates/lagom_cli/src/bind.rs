// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom bind` (17.2): read a C header and emit Lagom `from the C library` declarations.
//!
//! Clang parses the header (`-Xclang -ast-dump=json`), so the tool sees the real declarations rather than guessing from text.
//! Only signatures the FFI can represent are emitted: C numbers, C decimals (`double`), and C strings (`char *`).
//! Void returns, pointers other than `char *`, `float`, structs, and arrays are skipped and counted; the emitted file is ordinary Lagom and can be checked with `lagom check`.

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

/// Walk in source order, tracking the current file the way clang prints it (only the first declaration in a file carries `loc.file`).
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
    // The return type ends at the parameter list; `const char *(…)` has no space before its `(`, so split on the first parenthesis, not on " (".
    let Some(paren) = qual.find('(') else {
        skipped.push((name.to_string(), format!("unrecognized signature `{qual}`")));
        return;
    };
    let ret_text = qual[..paren].trim();
    // The FFI has no void return: a C function that returns nothing cannot be declared (`returns` is required and names a value).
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

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_strips_qualifiers_and_collapses_whitespace() {
        assert_eq!(normalize("const char *"), "char *");
        assert_eq!(normalize("  const   long   long   int "), "long long int");
        assert_eq!(normalize("(const char *)"), "char *");
        assert_eq!(normalize("volatile unsigned int"), "unsigned int");
        assert_eq!(normalize("_Nullable int __restrict"), "int");
        assert_eq!(normalize("_"), "_");
        assert_eq!(normalize("pointer"), "pointer");
    }

    #[test]
    fn is_int_name_recognizes_all_integer_aliases() {
        for name in [
            "int", "signed", "signed int", "short", "short int", "signed short",
            "long", "long int", "long long", "long long int", "unsigned",
            "unsigned int", "unsigned short", "unsigned long", "unsigned long long",
            "size_t", "ssize_t", "intptr_t", "uintptr_t", "int8_t", "int16_t", "int32_t",
            "int64_t", "uint8_t", "uint16_t", "uint32_t", "uint64_t", "bool", "_Bool", "BOOL",
        ] {
            assert!(is_int_name(name), "{name} should be an int alias");
        }
        for name in ["double", "float", "char", "char *", "void", "long double", "size", ""] {
            assert!(!is_int_name(name), "{name:?} should not be an int alias");
        }
    }

    #[test]
    fn map_type_maps_scalars_and_refuses_unrepresentable_shapes() {
        let typedefs = HashMap::new();
        assert_eq!(map_type("int", &typedefs), Ok(CType::Number));
        assert_eq!(map_type("const long long", &typedefs), Ok(CType::Number));
        assert_eq!(map_type("size_t", &typedefs), Ok(CType::Number));
        assert_eq!(map_type("double", &typedefs), Ok(CType::Decimal));
        assert_eq!(map_type("const char *", &typedefs), Ok(CType::Text));
        assert_eq!(map_type("char*", &typedefs), Ok(CType::Text));
        assert_eq!(map_type("char * const", &typedefs), Ok(CType::Text));
        assert!(map_type("float", &typedefs).unwrap_err().contains("32-bit"));
        assert!(map_type("char **", &typedefs).unwrap_err().contains("pointer type"));
        assert!(map_type("int *", &typedefs).unwrap_err().contains("pointer type"));
        assert!(map_type("int [4]", &typedefs).unwrap_err().contains("array type"));
        assert!(map_type("struct point", &typedefs).unwrap_err().contains("no Lagom C form"));
        assert!(map_type("void", &typedefs).unwrap_err().contains("no Lagom C form"));
    }

    #[test]
    fn map_type_follows_typedef_chains_and_stops_on_cycles_or_self_names() {
        let mut typedefs = HashMap::new();
        typedefs.insert("myint".to_string(), "long long".to_string());
        typedefs.insert("alias".to_string(), "myint".to_string());
        typedefs.insert("mytext".to_string(), "const char *".to_string());
        assert_eq!(map_type("alias", &typedefs), Ok(CType::Number));
        assert_eq!(map_type("mytext", &typedefs), Ok(CType::Text));
        typedefs.insert("loop".to_string(), "loop".to_string());
        assert!(map_type("loop", &typedefs).is_err());
        typedefs.insert("ping".to_string(), "pong".to_string());
        typedefs.insert("pong".to_string(), "ping".to_string());
        assert!(map_type("ping", &typedefs).is_err());
    }

    #[test]
    fn ctype_lagom_spellings() {
        assert_eq!(CType::Number.lagom(), "a C number");
        assert_eq!(CType::Decimal.lagom(), "a C decimal");
        assert_eq!(CType::Text.lagom(), "a C string");
    }

    #[test]
    fn param_name_sanitizes_into_lowercase_words() {
        assert_eq!(param_name("count", 0), "count");
        assert_eq!(param_name("MaxSize", 0), "maxsize");
        assert_eq!(param_name("value_2", 0), "value_2");
        assert_eq!(param_name("with space", 0), "with_space");
        assert_eq!(param_name("2fast", 0), "argument_2fast");
        assert_eq!(param_name("", 0), "argument_1");
        assert_eq!(param_name("", 4), "argument_5");
        assert_eq!(param_name("-", 2), "_");
        assert_eq!(param_name("Ünicode", 0), "_nicode");
    }

    #[test]
    fn valid_symbol_requires_lowercase_identifier_shape() {
        assert!(valid_symbol("abs"));
        assert!(valid_symbol("_x1"));
        assert!(valid_symbol("sqlite3_open"));
        assert!(!valid_symbol(""));
        assert!(!valid_symbol("Abs"));
        assert!(!valid_symbol("2x"));
        assert!(!valid_symbol("a-b"));
        assert!(!valid_symbol("a b"));
    }

    #[test]
    fn text_kind_loc_file_read_json_fields_safely() {
        let node = json!({"kind": "FunctionDecl", "name": "foo", "loc": {"file": "/tmp/a.h"}});
        assert_eq!(text(&node, "name"), Some("foo"));
        assert_eq!(text(&node, "missing"), None);
        assert_eq!(kind(&node), "FunctionDecl");
        assert_eq!(loc_file(&node), Some("/tmp/a.h"));
        assert_eq!(kind(&json!({})), "");
        assert_eq!(loc_file(&json!({})), None);
    }

    #[test]
    fn collect_typedefs_walks_nested_nodes_and_prefers_desugared_type() {
        let ast = json!({
            "kind": "TranslationUnitDecl",
            "inner": [
                {"kind": "TypedefDecl", "name": "myint", "type": {"qualType": "long long"}},
                {"kind": "TypedefDecl", "name": "mytext", "type": {"qualType": "char *", "desugaredQualType": "const char *"}},
                {"kind": "NamespaceDecl", "inner": [
                    {"kind": "TypedefDecl", "name": "nested", "type": {"qualType": "int"}}
                ]}
            ]
        });
        let mut map = HashMap::new();
        collect_typedefs(&ast, &mut map);
        assert_eq!(map.get("myint").map(String::as_str), Some("long long"));
        assert_eq!(map.get("mytext").map(String::as_str), Some("const char *"));
        assert_eq!(map.get("nested").map(String::as_str), Some("int"));
    }

    #[test]
    fn bind_one_collects_supported_signatures_and_params() {
        let node = json!({
            "kind": "FunctionDecl",
            "name": "add_twice",
            "type": {"qualType": "long long (const char *, double)"},
            "inner": [
                {"kind": "ParmVarDecl", "name": "label", "type": {"qualType": "const char *"}},
                {"kind": "ParmVarDecl", "type": {"qualType": "double", "desugaredQualType": "double"}},
                {"kind": "OtherDecl"}
            ]
        });
        let typedefs = HashMap::new();
        let mut fns = Vec::new();
        let mut skipped = Vec::new();
        let mut seen = std::collections::HashSet::new();
        bind_one(&node, "add_twice", &typedefs, &mut fns, &mut skipped, &mut seen);
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(fns.len(), 1);
        assert_eq!(fns[0].symbol, "add_twice");
        assert_eq!(fns[0].ret, CType::Number);
        assert_eq!(fns[0].params, vec![("label".to_string(), CType::Text), ("argument_2".to_string(), CType::Decimal)]);
        // A repeated declaration is skipped silently.
        bind_one(&node, "add_twice", &typedefs, &mut fns, &mut skipped, &mut seen);
        assert_eq!(fns.len(), 1);
        assert!(skipped.is_empty());
    }

    #[test]
    fn bind_one_skips_void_bad_symbols_and_unmappable_signatures_with_reasons() {
        let typedefs = HashMap::new();
        let cases = [
            ("BadName", json!({"kind":"FunctionDecl", "type":{"qualType":"int (int)"}}), "name is not a Lagom word"),
            ("no_type", json!({"kind":"FunctionDecl"}), "no type information"),
            ("fp", json!({"kind":"FunctionDecl", "type":{"qualType":"int (*(int))"}}), "function-pointer"),
            ("no_paren", json!({"kind":"FunctionDecl", "type":{"qualType":"int"}}), "unrecognized signature"),
            ("void_fn", json!({"kind":"FunctionDecl", "type":{"qualType":"void (int)"}}), "void return"),
            ("float_fn", json!({"kind":"FunctionDecl", "type":{"qualType":"float (int)"}}), "32-bit"),
            ("ptr_fn", json!({"kind":"FunctionDecl", "type":{"qualType":"int * (int)"}}), "pointer type"),
            (
                "bad_param",
                json!({"kind":"FunctionDecl", "type":{"qualType":"int (float)"}, "inner":[{"kind":"ParmVarDecl", "type":{"qualType":"float"}}]}),
                "32-bit",
            ),
        ];
        for (name, node, why) in cases {
            let mut fns = Vec::new();
            let mut skipped = Vec::new();
            let mut seen = std::collections::HashSet::new();
            bind_one(&node, name, &typedefs, &mut fns, &mut skipped, &mut seen);
            assert!(fns.is_empty(), "{name} should be skipped");
            assert_eq!(skipped.len(), 1, "{name}: {skipped:?}");
            assert_eq!(skipped[0].0, name);
            assert!(skipped[0].1.contains(why), "{name}: {:?}", skipped[0].1);
        }
    }

    #[test]
    fn collect_functions_tracks_the_current_file_and_ignores_declarations_from_others() {
        let ast = json!({
            "kind": "TranslationUnitDecl",
            "inner": [
                {"kind": "FunctionDecl", "name": "other_one", "loc": {"file": "/tmp/other.h"}, "type": {"qualType": "int (int)"}},
                {"kind": "FunctionDecl", "name": "target_one", "loc": {"file": "/tmp/target.h"}, "type": {"qualType": "int (int)"}, "inner": [{"kind":"ParmVarDecl", "name":"x", "type":{"qualType":"int"}}]},
                {"kind": "FunctionDecl", "name": "target_two", "type": {"qualType": "double ()"}}
            ]
        });
        let typedefs = HashMap::new();
        let mut current = None;
        let mut fns = Vec::new();
        let mut skipped = Vec::new();
        let mut seen = std::collections::HashSet::new();
        collect_functions(&ast, "/tmp/target.h", &typedefs, &mut current, &mut fns, &mut skipped, &mut seen);
        assert_eq!(current.as_deref(), Some("/tmp/target.h"));
        let names: Vec<&str> = fns.iter().map(|f| f.symbol.as_str()).collect();
        assert_eq!(names, vec!["target_one", "target_two"]);
        assert_eq!(fns[1].params.len(), 0);
    }

    #[test]
    fn render_emits_lagom_declarations_with_library_and_header_name() {
        let fns = vec![
            CFn { symbol: "c_abs".into(), params: vec![("n".into(), CType::Number)], ret: CType::Number },
            CFn { symbol: "c_name".into(), params: vec![], ret: CType::Text },
        ];
        let out = render(Path::new("/tmp/libc.h"), "libc", &fns);
        assert!(out.starts_with("# Generated by `lagom bind` from libc.h"), "{out}");
        assert!(out.contains("from the C library \"libc\"\n"), "{out}");
        assert!(out.contains("    function c_abs\n        is called \"c_abs\"\n        takes a C number called n\n        returns a C number\n"), "{out}");
        assert!(out.contains("    function c_name\n        is called \"c_name\"\n        returns a C string\n"), "{out}");
        let out = render(Path::new("/tmp/libc.h"), "libc", &[]);
        assert!(!out.contains("function c_abs"));
    }

    #[test]
    fn cmd_bind_argument_errors_are_clean() {
        assert!(cmd_bind(&["--help".to_string()]).is_ok());
        assert!(cmd_bind(&["-h".to_string()]).is_ok());
        match cmd_bind(&["--library".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("needs a value"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_bind(&["-o".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("needs a value"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_bind(&["--unknown".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("unknown bind flag"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_bind(&["a.h".to_string(), "b.h".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("takes one header"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_bind(&["definitely_missing_header_12345.h".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("no such header"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_bind(&[]) {
            Err(CliError::Message(m)) => assert!(m.contains("needs a C header"), "{m}"),
            other => panic!("{other:?}"),
        }
    }
}
