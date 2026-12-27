// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Integration coverage for builtins, modules (math, files, json, network),
//! conversions, aliases, and declaration/uniqueness rules in `lagom_sema`.

use lagom_diagnostics::{Diagnostic, Severity};
use lagom_parser::parse;
use lagom_sema::{check, CheckedAttemptTail, CheckedItem, CheckedProgram, CheckedStmt, CheckedStmtKind, Type};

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
            CheckedStmtKind::RepeatCount { body, .. }
            | CheckedStmtKind::RepeatWhile { body, .. }
            | CheckedStmtKind::RepeatForEach { body, .. }
            | CheckedStmtKind::Unsafe { body }
            | CheckedStmtKind::Within { body } => {
                if let Some(t) = find_make_in(body, name) {
                    return Some(t);
                }
            }
            CheckedStmtKind::Attempt { tail, .. } => {
                if let Some(tail) = tail {
                    match tail {
                        CheckedAttemptTail::Propagate => {}
                        CheckedAttemptTail::IfItFails {
                            then_block,
                            otherwise,
                        } => {
                            if let Some(t) = find_make_in(then_block, name) {
                                return Some(t);
                            }
                            if let Some(body) = otherwise {
                                if let Some(t) = find_make_in(body, name) {
                                    return Some(t);
                                }
                            }
                        }
                        CheckedAttemptTail::As {
                            block, otherwise, ..
                        } => {
                            if let Some(t) = find_make_in(block, name) {
                                return Some(t);
                            }
                            if let Some(body) = otherwise {
                                if let Some(t) = find_make_in(body, name) {
                                    return Some(t);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn attempt_make_ty(out: &CheckedProgram, name: &str) -> Type {
    for item in &out.items {
        if let CheckedItem::Stmt(s) = item {
            if let CheckedStmtKind::Attempt { tail: Some(tail), .. } = &s.kind {
                let blocks: Vec<&[CheckedStmt]> = match tail {
                    CheckedAttemptTail::Propagate => Vec::new(),
                    CheckedAttemptTail::IfItFails {
                        then_block,
                        otherwise,
                    } => {
                        let mut v = vec![then_block.as_slice()];
                        if let Some(o) = otherwise {
                            v.push(o.as_slice());
                        }
                        v
                    }
                    CheckedAttemptTail::As {
                        block, otherwise, ..
                    } => {
                        let mut v = vec![block.as_slice()];
                        if let Some(o) = otherwise {
                            v.push(o.as_slice());
                        }
                        v
                    }
                };
                for block in blocks {
                    if let Some(t) = find_make_in(block, name) {
                        return t.clone();
                    }
                }
            }
        }
    }
    panic!("no make `{name}` inside an attempt tail");
}

fn num() -> Type {
    Type::Number
}
fn dec() -> Type {
    Type::Decimal
}
fn txt() -> Type {
    Type::Text
}
fn boolean() -> Type {
    Type::Boolean
}
fn list(t: Type) -> Type {
    Type::List(Box::new(t))
}
fn map(k: Type, v: Type) -> Type {
    Type::Map(Box::new(k), Box::new(v))
}

#[test]
fn cov_combinators_types_and_errors() {
    let src = r#"function double
    takes number called n
    returns number
    gives back n times 2

make xs equal to a list of 1, 2, 3
make mapped equal to map xs using double
make raised equal to map xs using it plus 5
make filtered equal to keep xs where it is greater than 1
make total equal to combine xs with start 0 using start plus it
make sorted equal to sort xs
make parts equal to split "a,b" and ","
make joined equal to join parts
make found equal to contains "hello" and "ell"
"#;
    let out = check_ok(src);
    assert_eq!(make_ty(&out, "mapped"), list(num()));
    assert_eq!(make_ty(&out, "raised"), list(num()));
    assert_eq!(make_ty(&out, "filtered"), list(num()));
    assert_eq!(make_ty(&out, "total"), num());
    assert_eq!(make_ty(&out, "sorted"), list(num()));
    assert_eq!(make_ty(&out, "parts"), list(txt()));
    assert_eq!(make_ty(&out, "joined"), txt());
    assert_eq!(make_ty(&out, "found"), boolean());

    // Wrong lambda arity for combine (E0369).
    check_err(
        "make bad equal to combine a list of 1 with start 0 using taking x giving back x\n",
        "E0369",
    );
    // Non-function using argument (E0366).
    check_err(
        "make broken thing equal to 5\nmake out equal to map a list of 1 using broken thing\n",
        "E0366",
    );
    // Combinators need a list (E0370).
    check_err("make broken equal to map 5 using it plus 1\n", "E0370");
    check_err("make broken equal to keep 5 where it is greater than 1\n", "E0370");
    // Builtin argument type and arity errors.
    check_err("make parts equal to split 5 and \",\"\n", "E0359");
    check_err("make found equal to contains 5 and \"x\"\n", "E0359");
    check_err("make joined equal to join a list of 1\n", "E0359");
    check_err("make sorted equal to sort 5\n", "E0370");
}

#[test]
fn cov_conversions_and_text_builtins() {
    let src = r#"attempt number from "42" if it fails then
    say problem
otherwise
    make parsed equal to result
    say parsed

attempt decimal from "1.5" if it fails then
    say problem
otherwise
    make ratio equal to result
    say ratio

make shown equal to text from 12
make reprinted equal to text from true
make up equal to uppercase of "lagom"
make low equal to lowercase of "LAGOM"
make trimmed equal to trim of "  x  "
make chars equal to size of "hello"
make items equal to size of a list of 1, 2
make entries equal to size of a map from "a" to 1
"#;
    let out = check_ok(src);
    assert_eq!(attempt_make_ty(&out, "parsed"), num());
    assert_eq!(attempt_make_ty(&out, "ratio"), dec());
    assert_eq!(make_ty(&out, "shown"), txt());
    assert_eq!(make_ty(&out, "reprinted"), txt());
    assert_eq!(make_ty(&out, "up"), txt());
    assert_eq!(make_ty(&out, "low"), txt());
    assert_eq!(make_ty(&out, "trimmed"), txt());
    assert_eq!(make_ty(&out, "chars"), num());
    assert_eq!(make_ty(&out, "items"), num());
    assert_eq!(make_ty(&out, "entries"), num());

    check_err("make parsed equal to number from \"42\"\n", "E0302");
    check_err("make ratio equal to decimal from \"1.5\"\n", "E0302");
    check_err("make parsed equal to number from 5\n", "E0359");
    check_err("make ratio equal to decimal from 5\n", "E0359");
    check_err("make up equal to uppercase of 5\n", "E0359");
    check_err("make low equal to lowercase of 5\n", "E0359");
    check_err("make trimmed equal to trim of 5\n", "E0359");
    check_err("make chars equal to size of 5\n", "E0352");
    check_err("make chars equal to size of \"a\" and \"b\"\n", "E0354");
}

#[test]
fn cov_files_builtins_types_and_errors() {
    let src = r#"use files
attempt open file at "data.txt" if it fails then
    say problem
otherwise
    make contents equal to result
    say contents

attempt write file "hi" at "out.txt" if it fails then
    say problem
otherwise
    make written equal to result
    say written

attempt append file "hi" at "out.txt" if it fails then
    say problem
otherwise
    say result

attempt delete file at "out.txt" if it fails then
    say problem
otherwise
    make removed equal to result
    say removed

make p equal to "out.txt"
make here equal to file exists at p
make big equal to file size at p
"#;
    let out = check_ok(src);
    assert_eq!(attempt_make_ty(&out, "contents"), txt());
    assert_eq!(attempt_make_ty(&out, "written"), txt());
    assert_eq!(attempt_make_ty(&out, "removed"), txt());
    assert_eq!(make_ty(&out, "here"), boolean());
    assert_eq!(make_ty(&out, "big"), num());

    check_err("use files\nwrite file \"hi\" at \"out.txt\"\n", "E0302");
    check_err("use files\nsay open file at \"gone.txt\"\n", "E0302");
    check_err("use files\nattempt open file at 5 if it fails then\n    say problem\notherwise\n    say result\n", "E0359");
    check_err("use files\nattempt write file 5 at \"out.txt\" if it fails then\n    say problem\notherwise\n    say result\n", "E0359");
    check_err("use files\nmake here equal to file exists at 5\n", "E0359");
    check_err("use files\nmake big equal to file size at 5\n", "E0359");
}

#[test]
fn cov_json_builtins_types_and_errors() {
    let src = r#"use json
attempt json from "[1, 2]" if it fails then
    say problem
otherwise
    make parsed equal to result
    say size of parsed

make data equal to a map from "a" to 1
make formatted equal to json text from data
say formatted
"#;
    let out = check_ok(src);
    assert_eq!(
        attempt_make_ty(&out, "parsed"),
        map(txt(), txt()),
        "json from yields a text-to-text map"
    );
    assert_eq!(make_ty(&out, "formatted"), txt());

    check_err("use json\nmake data equal to json from \"bad\"\n", "E0302");
    check_err(
        "use json\nattempt json from 5 if it fails then\n    say problem\notherwise\n    say result\n",
        "E0359",
    );
}

#[test]
fn cov_network_builtins_types_and_errors() {
    let src = r#"attempt open listener at 8093 if it fails then
    say problem
otherwise
    make listener equal to result
    make p equal to port of listener
    attempt expect connection from listener if it fails then
        say problem
    otherwise
        make connection equal to result
        attempt take from connection if it fails then
            say problem
        otherwise
            make asked equal to result
            say asked
        attempt put "hi" at connection if it fails then
            say problem
        otherwise
            say result
        close connection
    close listener

attempt open connection at 8093 to "localhost" if it fails then
    say problem
otherwise
    make client equal to result
"#;
    let out = check_ok(src);
    assert_eq!(attempt_make_ty(&out, "listener"), num());
    assert_eq!(attempt_make_ty(&out, "connection"), num());
    assert_eq!(attempt_make_ty(&out, "asked"), txt());
    assert_eq!(attempt_make_ty(&out, "client"), num());

    check_err("open listener at 8080\n", "E0302");
    check_err(
        "attempt open listener at \"bad\" if it fails then\n    say problem\notherwise\n    say result\n",
        "E0359",
    );
    check_err(
        "attempt open connection at 1 to 2 if it fails then\n    say problem\notherwise\n    say result\n",
        "E0359",
    );
    check_err(
        "attempt expect connection from \"x\" if it fails then\n    say problem\notherwise\n    say result\n",
        "E0359",
    );
    check_err(
        "make c equal to 1\nattempt put 5 at c if it fails then\n    say problem\notherwise\n    say result\n",
        "E0359",
    );
    check_err(
        "make bad equal to \"x\"\nattempt take from bad if it fails then\n    say problem\notherwise\n    say result\n",
        "E0359",
    );
    check_err("make bad equal to \"x\"\nmake p equal to port of bad\n", "E0359");
    check_err("make bad equal to \"x\"\nclose bad\n", "E0359");
}

#[test]
fn cov_math_module_builtins() {
    let out = check_ok(
        r#"use math
make root equal to square root of 16
make floored equal to floor of 2.5
make bigger one equal to bigger of 3 and 4
make smaller one equal to smaller of 3 and 4
"#,
    );
    assert_eq!(make_ty(&out, "root"), dec());
    assert_eq!(make_ty(&out, "floored"), num());
    assert_eq!(make_ty(&out, "bigger one"), num());
    assert_eq!(make_ty(&out, "smaller one"), num());

    check_err("say square root of 16\n", "E0353");
    check_err("say bigger of 1 and 2\n", "E0353");
    check_err("say smaller of 1 and 2\n", "E0353");
    check_err("use math\nmake root equal to square root of \"x\"\n", "E0359");
    check_err("use math\nmake floored equal to floor of \"x\"\n", "E0359");
    check_err("use math\nmake bigger one equal to bigger of 1 and \"x\"\n", "E0359");
    check_err("use math\nmake bigger one equal to bigger of 1\n", "E0354");
    check_err("use math\nmake root equal to square root of 16 and 4\n", "E0354");
}

#[test]
fn cov_interpolation_and_say_ask_types() {
    let src = r#"make name equal to "bo"
make note equal to "hello {name}, you have {1 plus 2} points"
make answer equal to ask "your name? "
say "hi {name}"
"#;
    let out = check_ok(src);
    assert_eq!(make_ty(&out, "note"), txt());
    assert_eq!(make_ty(&out, "answer"), txt());

    check_err("say \"hello {nope}\"\n", "E0344");
    check_err("make answer equal to ask 5\n", "E0359");
    check_err("say \"a\" and \"b\"\n", "E0354");
}

#[test]
fn cov_alias_rules_and_errors() {
    let src = r#"a type called score is a number
a type called scores is a list of score
make s equal to 15 of type score
make xs equal to a list of 1, 2 of type scores

function doubled
    takes score called value
    returns score
    gives back value plus value

make v equal to doubled 7
"#;
    let out = check_ok(src);
    assert_eq!(make_ty(&out, "s"), num());
    assert_eq!(make_ty(&out, "xs"), list(num()));
    assert_eq!(make_ty(&out, "v"), num());

    // Aliases resolve regardless of declaration order.
    let out = check_ok("make early equal to 15 of type score\na type called score is a number\n");
    assert_eq!(make_ty(&out, "early"), num());

    // An alias of an alias resolves to the final underlying type.
    let out = check_ok(
        "a type called score is a number\na type called points is a score\nmake p equal to 5 of type points\n",
    );
    assert_eq!(make_ty(&out, "p"), num());

    // Duplicate alias name (E0371).
    check_err(
        "a type called score is a number\na type called score is a text\n",
        "E0371",
    );
    // Self-referential and cyclic aliases (E0372).
    check_err("a type called score is a score\n", "E0372");
    check_err(
        "a type called alpha is a beta\na type called beta is a alpha\n",
        "E0372",
    );
    // Alias shadowing an existing user type (E0371).
    check_err(
        "structure score\n    has value of type number\na type called score is a number\n",
        "E0371",
    );
    // Unknown alias target (E0373).
    check_err("a type called gem is a jewel\n", "E0373");
}

#[test]
fn cov_duplicate_and_prefix_declarations() {
    check_err("make x equal to 1\nmake x equal to 2\n", "E0330");
    check_err(
        "make total equal to 1\nmake total score equal to 2\n",
        "E0331",
    );
    check_err(
        "make total score equal to 1\nmake total equal to 2\n",
        "E0331",
    );
    check_err(
        "function tally\n    returns a number\n    gives back 1\n\nfunction tally\n    returns a number\n    gives back 2\n",
        "E0341",
    );
    check_err(
        "structure point\n    has x of type number\n\nstructure point\n    has y of type number\n",
        "E0341",
    );
    check_err(
        "class counter\n    has x of type number\n\nclass counter\n    has y of type number\n",
        "E0341",
    );
    // Nested scopes may shadow an outer binding.
    check_ok(
        "make score equal to 1\nif true\n    make score equal to 2\n    say score\nsay score\n",
    );
}
