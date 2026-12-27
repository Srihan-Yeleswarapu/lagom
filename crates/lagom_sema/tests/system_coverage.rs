// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Integration coverage for tasks/channels, unsafe, FFI, exports, comptime,
//! function values, warnings, and miscellaneous diagnostics in `lagom_sema`.

use lagom_diagnostics::{Diagnostic, Severity};
use lagom_parser::parse;
use lagom_sema::{
    check, CheckedItem, CheckedProgram, CheckedStmt, CheckedStmtKind, Type,
};

fn check_program(src: &str) -> (CheckedProgram, Vec<Diagnostic>) {
    let (program, mut diags) = parse(src);
    let out = check(&program, src);
    diags.extend(out.diags.items.iter().cloned());
    (out, diags)
}

fn errors_of(diags: &[Diagnostic]) -> Vec<&Diagnostic> {
    diags.iter().filter(|d| d.severity == Severity::Error).collect()
}

fn render_diags(diags: &[&Diagnostic]) -> String {
    diags
        .iter()
        .map(|d| format!("{} {}: {}", d.severity, d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n")
}

fn check_ok(src: &str) -> CheckedProgram {
    let (out, diags) = check_program(src);
    let errs = errors_of(&diags);
    assert!(
        errs.is_empty(),
        "expected a clean check for:\n{src}\ngot:\n{}",
        render_diags(&errs)
    );
    out
}

fn check_err(src: &str, code: &str) -> Vec<Diagnostic> {
    let (_out, diags) = check_program(src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == code && d.severity == Severity::Error),
        "expected error {code} for:\n{src}\ngot:\n{}",
        render_diags(&diags.iter().collect::<Vec<_>>())
    );
    diags
}

fn check_warn(src: &str, code: &str) -> CheckedProgram {
    let (out, diags) = check_program(src);
    let errs = errors_of(&diags);
    assert!(
        errs.is_empty(),
        "expected no errors for:\n{src}\ngot:\n{}",
        render_diags(&errs)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == code && d.severity == Severity::Warning),
        "expected warning {code} for:\n{src}\ngot:\n{}",
        render_diags(&diags.iter().collect::<Vec<_>>())
    );
    out
}

fn make_ty(out: &CheckedProgram, name: &str) -> Type {
    out.items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Stmt(CheckedStmt {
                kind: CheckedStmtKind::Make { name: n, value, .. },
                ..
            }) if n == name => Some(value.ty.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no top-level make `{name}`"))
}

fn find_make_in<'a>(stmts: &'a [CheckedStmt], name: &str) -> Option<&'a Type> {
    for s in stmts {
        if let CheckedStmtKind::Make { name: n, value, .. } = &s.kind {
            if n == name {
                return Some(&value.ty);
            }
        }
        match &s.kind {
            CheckedStmtKind::If {
                branches,
                otherwise,
            } => {
                for (_, body) in branches {
                    if let Some(t) = find_make_in(body, name) {
                        return Some(t);
                    }
                }
                if let Some(body) = otherwise {
                    if let Some(t) = find_make_in(body, name) {
                        return Some(t);
                    }
                }
            }
            CheckedStmtKind::Unsafe { body } | CheckedStmtKind::Within { body } => {
                if let Some(t) = find_make_in(body, name) {
                    return Some(t);
                }
            }
            _ => {}
        }
    }
    None
}

fn num() -> Type {
    Type::Number
}
fn txt() -> Type {
    Type::Text
}
fn list(t: Type) -> Type {
    Type::List(Box::new(t))
}
fn map(k: Type, v: Type) -> Type {
    Type::Map(Box::new(k), Box::new(v))
}
fn pair(a: Type, b: Type) -> Type {
    Type::Pair(Box::new(a), Box::new(b))
}

#[test]
fn cov_tasks_and_channels() {
    let src = r#"make messages equal to a channel of text
start a task
    send "hello" to messages
wait for all tasks
make got equal to receive from messages
say got
"#;
    let out = check_ok(src);
    assert!(
        matches!(make_ty(&out, "messages"), Type::Channel(_)),
        "a channel value has the channel type, got {:?}",
        make_ty(&out, "messages")
    );
    let mut saw_task = false;
    let mut saw_wait = false;
    for item in &out.items {
        if let CheckedItem::Stmt(s) = item {
            match &s.kind {
                CheckedStmtKind::StartTask { keep_going, .. } => {
                    assert!(!keep_going);
                    saw_task = true;
                }
                CheckedStmtKind::WaitForAllTasks => saw_wait = true,
                _ => {}
            }
        }
    }
    assert!(saw_task, "the task statement is recorded");
    assert!(saw_wait, "the join statement is recorded");

    // A function parameter typed `a channel of number` gives receive its element type.
    let drain = r#"function drain
    takes a channel of number called nums
    returns number
    make got equal to receive from nums
    gives back got
"#;
    let out = check_ok(drain);
    let f = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Function(f) if f.name == "drain" => Some(f),
            _ => None,
        })
        .expect("drain function");
    assert_eq!(f.params[0].ty, Type::Channel(Box::new(num())));
    assert_eq!(find_make_in(&f.body, "got"), Some(&num()));

    // `keep going` rides on the task statement and permits a failing task body.
    let out = check_ok("start a task keep going\n    fail with \"quiet\"\nwait for all tasks\n");
    assert!(
        out.items.iter().any(|item| matches!(
            item,
            CheckedItem::Stmt(CheckedStmt {
                kind: CheckedStmtKind::StartTask { keep_going: true, .. },
                ..
            })
        )),
        "the keep-going flag is preserved"
    );
}

#[test]
fn cov_channel_errors() {
    // A join with no spawn (E0390).
    check_err("wait for all tasks\nsay \"done\"\n", "E0390");
    // `send`/`receive` without their channel prep (E0391).
    check_err(
        "make m equal to a channel of text\nsend \"x\", m\n",
        "E0391",
    );
    // Sending into a non-channel (E0393).
    check_err("make m equal to 5\nsend \"x\" to m\n", "E0393");
    // Receiving from a non-channel (E0394).
    check_err("make m equal to 5\nreceive from m\n", "E0394");
    // `send` with the wrong number of arguments (E0354).
    check_err("make m equal to a channel of text\nsend \"x\"\n", "E0354");
    // `receive` with too many arguments (E0354).
    check_err(
        "make m equal to a channel of text\nreceive from m and m\n",
        "E0354",
    );
}

#[test]
fn cov_unsafe_requires_reason() {
    let src = r#"unsafe because calling a C function that needs a raw buffer
    make secret equal to 1
    say secret
"#;
    let out = check_ok(src);
    let unsafe_stmt = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Stmt(s) if matches!(s.kind, CheckedStmtKind::Unsafe { .. }) => Some(s),
            _ => None,
        })
        .expect("unsafe statement");
    if let CheckedStmtKind::Unsafe { body } = &unsafe_stmt.kind {
        assert_eq!(body.len(), 2);
        assert_eq!(find_make_in(body, "secret"), Some(&num()));
    } else {
        unreachable!();
    }
    // A blank because string is not a reason (E0401).
    check_err("unsafe because \"   \"\n    say 1\n", "E0401");
}

#[test]
fn cov_ffi_declarations_and_unsafe_gate() {
    let valid = r#"from the C library "libc"
    function labs
        takes a C number called n
        returns a C number

make n equal to 0 - 42
unsafe because calling libc for the absolute value
    say labs n
"#;
    let out = check_ok(valid);
    assert_eq!(make_ty(&out, "n"), num());
    let foreign = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Foreign {
                library,
                functions,
            } => Some((library, functions)),
            _ => None,
        })
        .expect("foreign item");
    assert_eq!(foreign.0, "libc");
    assert_eq!(foreign.1.len(), 1);
    let f = &foreign.1[0];
    assert_eq!(f.name, "labs");
    assert_eq!(f.symbol, "labs");
    assert_eq!(f.library, "libc");
    assert_eq!(f.params, vec![Type::CNumber]);
    assert_eq!(f.ret, Type::CNumber);

    // A C symbol override is carried separately from the Lagom callable name.
    let overridden = r#"from the C library "libsqlite3"
    function sqlite version
        is called "sqlite3_libversion_number"
        returns a C number

unsafe because reading the SQLite library version
    make v equal to sqlite version
"#;
    let out = check_ok(overridden);
    let foreign = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Foreign { functions, .. } => functions.first(),
            _ => None,
        })
        .expect("one foreign function");
    assert_eq!(foreign.name, "sqlite version");
    assert_eq!(foreign.symbol, "sqlite3_libversion_number");
    assert_eq!(foreign.library, "libsqlite3");
    let unsafe_stmt = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Stmt(s) if matches!(s.kind, CheckedStmtKind::Unsafe { .. }) => Some(s),
            _ => None,
        })
        .expect("unsafe statement");
    if let CheckedStmtKind::Unsafe { body } = &unsafe_stmt.kind {
        assert_eq!(find_make_in(body, "v"), Some(&Type::CNumber));
    } else {
        unreachable!();
    }

    // Calling a C function outside an unsafe region is refused (E0408).
    check_err(
        r#"from the C library "libc"
    function labs
        takes a C number called n
        returns a C number

make n equal to 0 - 42
say labs n
"#,
        "E0408",
    );
    // A C declaration cannot shadow a Lagom function (E0341).
    check_err(
        r#"function labs
    takes a C number called n
    returns a C number
    gives back n

from the C library "libc"
    function labs
        takes a C number called n
        returns a C number
"#,
        "E0341",
    );
}

#[test]
fn cov_export_function_rules() {
    let out = check_ok(
        r#"export function identity
    takes a C number called n
    returns a C number
    gives back n
"#,
    );
    let f = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Function(f) if f.name == "identity" => Some(f),
            _ => None,
        })
        .expect("identity function");
    assert!(f.exported);
    assert_eq!(f.params[0].ty, Type::CNumber);
    assert_eq!(f.returns, Some(Type::CNumber));

    // An exported function cannot fail (E0415).
    check_err(
        "export function bad\n    returns a C number\n    can fail\n    gives back 0\n",
        "E0415",
    );
    // An exported function must declare its return type (E0417).
    check_err("export function bad\n    gives back 1\n", "E0417");
    // Only C bridge types may cross the boundary (E0416).
    check_err(
        "export function bad\n    takes number called n\n    returns a C number\n    gives back 0\n",
        "E0416",
    );
    check_err(
        "export function bad\n    takes a C number called n\n    returns number\n    gives back n\n",
        "E0416",
    );
    check_err(
        "export function bad\n    takes an owned C string called s\n    returns a C number\n    gives back 0\n",
        "E0416",
    );
    // Reserved generated symbols (E0418).
    check_err(
        "export function lagom main\n    returns a C number\n    gives back 0\n",
        "E0418",
    );
    check_err(
        "export function rt init once\n    returns a C number\n    gives back 0\n",
        "E0418",
    );
    // Two exported names mapping to one C symbol (E0419).
    check_err(
        r#"export function same name
    takes a C number called n
    returns a C number
    gives back n

export function same_name
    takes a C number called n
    returns a C number
    gives back n
"#,
        "E0419",
    );
    // A C keyword or reserved-leading symbol cannot be exported (E0420).
    check_err(
        "export function int\n    takes a C number called n\n    returns a C number\n    gives back n\n",
        "E0420",
    );
}

#[test]
fn cov_comptime_region_exports_and_errors() {
    let src = r#"at compile time
    function triple
        takes number called n
        returns number
        gives back n times 3

    make limit equal to triple 14
    make greeting equal to "hello"
    make ratio equal to 1.5
    make flag equal to true
    make xs equal to a list of 1, 2
    make tbl equal to a map from "a" to 1
    make pt equal to a pair of 1 and 2

say limit
"#;
    let out = check_ok(src);
    let comptime = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Comptime {
                functions,
                body,
                exports,
                ..
            } => Some((functions, body, exports)),
            _ => None,
        })
        .expect("comptime item");
    assert_eq!(comptime.0.len(), 1);
    assert_eq!(comptime.0[0].name, "triple");
    assert_eq!(comptime.1.len(), 7);
    assert_eq!(
        comptime.2,
        &vec![
            ("limit".to_string(), num()),
            ("greeting".to_string(), txt()),
            ("ratio".to_string(), Type::Decimal),
            ("flag".to_string(), Type::Boolean),
            ("xs".to_string(), list(num())),
            ("tbl".to_string(), map(txt(), num())),
            ("pt".to_string(), pair(num(), num())),
        ],
        "every embeddable binding is exported with its concrete type"
    );

    // Non-embeddable types (E0409).
    check_err(
        r#"structure point
    has x of type number

at compile time
    make p equal to a point with x 1
"#,
        "E0409",
    );
    // A binding whose type could not be inferred (E0411).
    check_err(
        r#"at compile time
    function helper
        takes number called n
        gives back n

    make limit equal to helper 1
"#,
        "E0411",
    );
}

#[test]
fn cov_attempt_name_shadowing_warns() {
    check_warn("make result equal to 1\n", "W0332");
    let out = check_warn(
        r#"function risky
    takes number called n
    returns number
    can fail
    gives back n

attempt risky 1 as problem
    make problem equal to "x"
    say problem
otherwise
    make result equal to 1
    say result
"#,
        "W0332",
    );
    assert!(
        out.diags
            .items
            .iter()
            .any(|d| d.code == "W0332" && d.severity == Severity::Warning),
        "the shadowing lint is a warning, not an error"
    );
}

#[test]
fn cov_function_values_and_lambda_types() {
    let src = r#"function double
    takes number called n
    returns number
    gives back n times 2

make mapped equal to map a list of 1, 2 using double
make inline mapped equal to map a list of 1, 2 using taking n giving back n times 2
make applied equal to double 5

make f equal to a function taking n
    gives back n times 2

make block mapped equal to map a list of 1, 2 using f
"#;
    let out = check_ok(src);
    assert_eq!(make_ty(&out, "mapped"), list(num()));
    assert_eq!(make_ty(&out, "inline mapped"), list(num()));
    assert_eq!(make_ty(&out, "applied"), num());
    assert_eq!(make_ty(&out, "block mapped"), list(num()));
    assert_eq!(out.lambda_bodies.len(), 1, "one block lambda body recorded");
}

#[test]
fn cov_misc_semantic_errors() {
    // Negating a non-number (E0345).
    check_err(
        "make label equal to \"count\"\nmake flipped equal to -label\n",
        "E0345",
    );
    // Applying a non-function value (E0351).
    check_err("make v equal to 5\nmake w equal to v 3\n", "E0351");
    // Duplicate field in a structure construction (E0350).
    check_err(
        "structure player\n    has name of type text\n\nmake p equal to a player with name \"a\" and name \"b\"\nsay p\n",
        "E0350",
    );
    // Duplicate variant in a kind (E0361).
    check_err(
        "kind shape\n    is a circle with radius of type number\n    is a circle with side of type number\n",
        "E0361",
    );
    // Duplicate finalizer clause (E0376).
    check_err(
        "class thing\n    before last reference disappears\n        say 1\n    before last reference disappears\n        say 2\nsay 1\n",
        "E0376",
    );
    // A finalizer cannot call a can-fail function unhandled (E0377).
    check_err(
        r#"use files

class holder
    has gem of type text
    before last reference disappears
        append file "log" at "log.txt"
say "go"
"#,
        "E0377",
    );
}

#[test]
fn cov_unknown_names_and_suggestions() {
    let diags = check_err("make score equal to 10\nsay scoer\n", "E0344");
    let d = diags
        .iter()
        .find(|d| d.code == "E0344")
        .expect("unknown-name diagnostic");
    let fix = d.fix.as_deref().unwrap_or_default();
    assert!(
        fix.contains("score"),
        "a one-typo name suggests the real binding: {fix:?}"
    );

    let diags = check_err(
        r#"class player
    has score of type number

make p equal to a new player with score 0
say scoer of p
"#,
        "E0343",
    );
    let d = diags
        .iter()
        .find(|d| d.code == "E0343")
        .expect("unknown-field diagnostic");
    let fix = d.fix.as_deref().unwrap_or_default();
    assert!(
        fix.contains("score"),
        "a one-typo field suggests the real field: {fix:?}"
    );

    check_err("say missing thing\n", "E0344");
}
