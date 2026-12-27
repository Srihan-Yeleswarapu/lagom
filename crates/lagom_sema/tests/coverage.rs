// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Behavioral integration coverage for `lagom_sema` through its public surface.
//! These tests pin type inference, checked shapes, side tables, and diagnostic codes.

use lagom_diagnostics::{Diagnostic, Severity, Span};
use lagom_parser::parse;
use lagom_sema::{
    check, CheckedAttemptTail, CheckedFunction, CheckedItem, CheckedProgram, CheckedStmt,
    CheckedStmtKind, Type, TypedAccessor, TypedExpr,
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

fn make_expr<'a>(out: &'a CheckedProgram, name: &str) -> &'a TypedExpr {
    out.items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Stmt(CheckedStmt {
                kind: CheckedStmtKind::Make { name: n, value, .. },
                ..
            }) if n == name => Some(value),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no top-level make `{name}`"))
}

fn make_ty(out: &CheckedProgram, name: &str) -> Type {
    make_expr(out, name).ty.clone()
}

fn func<'a>(out: &'a CheckedProgram, name: &str) -> &'a CheckedFunction {
    out.items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Function(f) if f.name == name => Some(f),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no function `{name}`"))
}

fn find_make_in<'a>(stmts: &'a [CheckedStmt], name: &str) -> Option<&'a TypedExpr> {
    for s in stmts {
        if let CheckedStmtKind::Make { name: n, value, .. } = &s.kind {
            if n == name {
                return Some(value);
            }
        }
        match &s.kind {
            CheckedStmtKind::If {
                branches,
                otherwise,
            } => {
                for (_, body) in branches {
                    if let Some(v) = find_make_in(body, name) {
                        return Some(v);
                    }
                }
                if let Some(body) = otherwise {
                    if let Some(v) = find_make_in(body, name) {
                        return Some(v);
                    }
                }
            }
            CheckedStmtKind::RepeatCount { body, .. }
            | CheckedStmtKind::RepeatWhile { body, .. }
            | CheckedStmtKind::RepeatForEach { body, .. }
            | CheckedStmtKind::Unsafe { body }
            | CheckedStmtKind::Within { body } => {
                if let Some(v) = find_make_in(body, name) {
                    return Some(v);
                }
            }
            CheckedStmtKind::Match {
                arms, otherwise, ..
            } => {
                for (_, body) in arms {
                    if let Some(v) = find_make_in(body, name) {
                        return Some(v);
                    }
                }
                if let Some(body) = otherwise {
                    if let Some(v) = find_make_in(body, name) {
                        return Some(v);
                    }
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
                            if let Some(v) = find_make_in(then_block, name) {
                                return Some(v);
                            }
                            if let Some(body) = otherwise {
                                if let Some(v) = find_make_in(body, name) {
                                    return Some(v);
                                }
                            }
                        }
                        CheckedAttemptTail::As {
                            block, otherwise, ..
                        } => {
                            if let Some(v) = find_make_in(block, name) {
                                return Some(v);
                            }
                            if let Some(body) = otherwise {
                                if let Some(v) = find_make_in(body, name) {
                                    return Some(v);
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

fn body_make_ty(out: &CheckedProgram, fn_name: &str, var: &str) -> Type {
    let f = func(out, fn_name);
    find_make_in(&f.body, var)
        .unwrap_or_else(|| panic!("no make `{var}` in function `{fn_name}`"))
        .ty
        .clone()
}

fn span_nth(src: &str, needle: &str, nth: usize) -> Span {
    let mut from = 0;
    for i in 0..=nth {
        let rel = src[from..]
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} occurrence {i} not found in {src:?}"));
        let start = from + rel;
        if i == nth {
            return Span::new(start, start + needle.len());
        }
        from = start + needle.len();
    }
    unreachable!()
}

fn span_of(src: &str, needle: &str) -> Span {
    span_nth(src, needle, 0)
}

fn text_at<'a>(src: &'a str, span: Span) -> &'a str {
    &src[span.start..span.end]
}

fn resolved_entries(out: &CheckedProgram, src: &str, needle: &str) -> Vec<(Span, Span)> {
    let mut v: Vec<(Span, Span)> = out
        .resolved_uses
        .iter()
        .filter(|(k, _)| text_at(src, **k).trim() == needle)
        .map(|(k, value)| (*k, *value))
        .collect();
    v.sort_by_key(|(k, _)| k.start);
    v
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
fn bool_ty() -> Type {
    Type::Boolean
}
fn list(t: Type) -> Type {
    Type::List(Box::new(t))
}
fn opt(t: Type) -> Type {
    Type::Option(Box::new(t))
}
fn mapping(k: Type, v: Type) -> Type {
    Type::Map(Box::new(k), Box::new(v))
}
fn pair(a: Type, b: Type) -> Type {
    Type::Pair(Box::new(a), Box::new(b))
}

// ---------------------------------------------------------------------------
// Type rendering and literals
// ---------------------------------------------------------------------------

#[test]
fn cov_type_display_covers_every_variant() {
    assert_eq!(num().display(), "number");
    assert_eq!(dec().display(), "decimal");
    assert_eq!(txt().display(), "text");
    assert_eq!(bool_ty().display(), "boolean");
    assert_eq!(list(txt()).display(), "a list of text");
    assert_eq!(Type::Channel(Box::new(num())).display(), "a channel of number");
    assert_eq!(mapping(txt(), num()).display(), "a map from text to number");
    assert_eq!(pair(num(), txt()).display(), "a pair of number and text");
    assert_eq!(opt(num()).display(), "a number or nothing");
    assert_eq!(Type::Struct("player".into()).display(), "player");
    assert_eq!(Type::Kind("shape".into()).display(), "shape");
    assert_eq!(
        Type::Function(vec![num(), txt()], Box::new(bool_ty())).display(),
        "a function from number and text to boolean"
    );
    assert_eq!(Type::Function(vec![], Box::new(num())).display(), "a function from  to number");
    assert_eq!(Type::Failure.display(), "a failure value");
    assert_eq!(Type::NumericLit.display(), "number");
    assert_eq!(Type::NothingLit.display(), "nothing");
    assert_eq!(Type::Anything.display(), "anything");
    assert_eq!(Type::CNumber.display(), "C number");
    assert_eq!(Type::CDecimal.display(), "C decimal");
    assert_eq!(Type::CString.display(), "C string");
    assert_eq!(Type::Iface("scored".into()).display(), "anything that does scored");
    assert_eq!(
        Type::Error.display(),
        "an unknown type (because of an earlier error)"
    );
}

#[test]
fn cov_literal_types_and_defaults() {
    let out = check_ok(
        r#"make n equal to 5
make d equal to 2.5
make s equal to "hi"
make b equal to true
make xs equal to a list of 1, 2, 3
make tbl equal to a map from "a" to 1, "b" to 2
make p equal to a pair of 1 and "x"
make v equal to something with value 5
"#,
    );
    assert_eq!(make_ty(&out, "n"), num());
    assert_eq!(make_ty(&out, "d"), dec());
    assert_eq!(make_ty(&out, "s"), txt());
    assert_eq!(make_ty(&out, "b"), bool_ty());
    assert_eq!(make_ty(&out, "xs"), list(num()));
    assert_eq!(make_ty(&out, "tbl"), mapping(txt(), num()));
    assert_eq!(make_ty(&out, "p"), pair(num(), txt()));
    assert_eq!(make_ty(&out, "v"), opt(num()));
}

#[test]
fn cov_arithmetic_promotion_matrix() {
    let cases = [
        ("1 plus 2", num()),
        ("1 plus 2.5", dec()),
        ("2.5 plus 1", dec()),
        ("1.5 plus 2.5", dec()),
        ("5 minus 2", num()),
        ("5 minus 2.5", dec()),
        ("2.5 minus 5", dec()),
        ("5 times 2", num()),
        ("5 times 2.5", dec()),
        ("2.5 times 5", dec()),
        ("5.0 times 2.0", dec()),
        ("5 divided evenly by 2", num()),
        ("7 remainder of 2", num()),
        ("7.5 remainder of 2", dec()),
        ("7.5 divided evenly by 2", dec()),
    ];
    for (expr, want) in cases {
        let src = format!("make result equal to {expr}\n");
        let out = check_ok(&src);
        assert_eq!(make_ty(&out, "result"), want, "type of `{expr}`");
    }
}

#[test]
fn cov_division_always_produces_decimal() {
    for expr in ["5 divided by 2", "5.0 divided by 2", "5 divided by 2.0", "5.0 divided by 2.0"] {
        let src = format!("make result equal to {expr}\n");
        let out = check_ok(&src);
        assert_eq!(make_ty(&out, "result"), dec(), "type of `{expr}`");
    }
}

#[test]
fn cov_unary_operator_types() {
    let out = check_ok(
        r#"make n equal to 5
make d equal to 2.5
make p equal to 0 - n
make q equal to 0 - d
make r equal to -n
make s equal to -1.5
make t equal to not true
make u equal to not (n is equal to 5)
"#,
    );
    assert_eq!(make_ty(&out, "p"), num());
    assert_eq!(make_ty(&out, "q"), dec());
    assert_eq!(make_ty(&out, "r"), num());
    assert_eq!(make_ty(&out, "s"), dec());
    assert_eq!(make_ty(&out, "t"), bool_ty());
    assert_eq!(make_ty(&out, "u"), bool_ty());
}

#[test]
fn cov_comparison_operators_return_boolean() {
    let cases = [
        "3 is equal to 3",
        "3 is not equal to 4",
        "4 is greater than 3",
        "3 is less than 4",
        "3 is at least 3",
        "3 is at most 3",
        "2 is equal to 2.0",
        "2 is less than 2.5",
        "\"a\" is equal to \"a\"",
        "\"a\" is not equal to \"b\"",
        "true is equal to false",
    ];
    for expr in cases {
        let src = format!("make result equal to ({expr})\n");
        let out = check_ok(&src);
        assert_eq!(make_ty(&out, "result"), bool_ty(), "type of `{expr}`");
    }
}

#[test]
fn cov_structural_equality_is_boolean() {
    let out = check_ok(
        r#"make a equal to a list of 1, 2
make b equal to a list of 1, 2
make c equal to a map from "x" to 1
make d equal to a map from "x" to 1
make p1 equal to a pair of 1 and "a"
make p2 equal to a pair of 1 and "a"
make list eq equal to (a is equal to b)
make map eq equal to (c is equal to d)
make pair eq equal to (p1 is equal to p2)
"#,
    );
    assert_eq!(make_ty(&out, "list eq"), bool_ty());
    assert_eq!(make_ty(&out, "map eq"), bool_ty());
    assert_eq!(make_ty(&out, "pair eq"), bool_ty());
}

#[test]
fn cov_boolean_operators_return_boolean_and_require_boolean_operands() {
    let out = check_ok(
        r#"make a equal to (true and false)
make b equal to (true or false)
make c equal to ((1 is less than 2) and (3 is at least 3))
make d equal to ((1 is less than 2) or (3 is greater than 4))
make e equal to (not false or true)
"#,
    );
    for name in ["a", "b", "c", "d", "e"] {
        assert_eq!(make_ty(&out, name), bool_ty(), "{name}");
    }
    check_err("make b equal to (1 and true)\n", "E0358");
    check_err("make b equal to (false and 1)\n", "E0358");
    check_err("make b equal to (1 or false)\n", "E0358");
    check_err("make b equal to (false or \"x\")\n", "E0358");
    check_err("make b equal to not 5\n", "E0358");
}

#[test]
fn cov_annotation_binds_numeric_literals() {
    let out = check_ok(
        r#"make d equal to 0 of type decimal
make e equal to 1 of type decimal
make n equal to 42 of type number
"#,
    );
    assert_eq!(make_ty(&out, "d"), dec());
    assert_eq!(make_ty(&out, "e"), dec());
    assert_eq!(make_ty(&out, "n"), num());
}

#[test]
fn cov_annotation_mismatch_is_reported() {
    check_err("make n equal to 1.5 of type number\n", "E0360");
    check_err("make n equal to \"hi\" of type number\n", "E0360");
    check_err("make s equal to 1 of type text\n", "E0360");
    check_err("make b equal to 1 of type boolean\n", "E0360");
}

#[test]
fn cov_list_elements_unify_numeric_literals() {
    let out = check_ok(
        r#"make decimals equal to a list of 1.5, 0
make numbers equal to a list of 0, 1
make texts equal to a list of "a", "b"
"#,
    );
    assert_eq!(make_ty(&out, "decimals"), list(dec()));
    assert_eq!(make_ty(&out, "numbers"), list(num()));
    assert_eq!(make_ty(&out, "texts"), list(txt()));
}

#[test]
fn cov_list_element_mismatch_and_nested_lists() {
    check_err("make things equal to a list of 1, \"a\"\n", "E0346");
    let out = check_ok(
        "make first row equal to a list of 1\nmake second row equal to a list of 2\nmake rows equal to a list of first row, second row\n",
    );
    assert_eq!(make_ty(&out, "rows"), list(list(num())));
}

#[test]
fn cov_index_reads_type_from_collection() {
    let out = check_ok(
        r#"make xs equal to a list of 1, 2
make first item equal to xs at 0
make tbl equal to a map from "a" to 1
make v equal to tbl at "a"
make greeting equal to "hi"
make letter equal to greeting at 0
"#,
    );
    assert_eq!(make_ty(&out, "first item"), num());
    assert_eq!(make_ty(&out, "v"), num());
    // Text indexing yields a text code point.
    assert_eq!(make_ty(&out, "letter"), txt());
}

#[test]
fn cov_index_errors_and_bad_targets() {
    check_err(
        "make xs equal to a list of 1, 2\nmake v equal to xs at \"zero\"\n",
        "E0342",
    );
    check_err(
        "make tbl equal to a map from \"a\" to 1\nmake v equal to tbl at 0\n",
        "E0342",
    );
    check_err("make n equal to 5\nmake v equal to n at 0\n", "E0342");
}

#[test]
fn cov_field_reads_and_writes_types() {
    let out = check_ok(
        r#"structure point
    has x of type number
    has label of type text

make changing p equal to a point with x 3 and label "a"
make cx equal to x of p
make cl equal to label of p
set x of p to 9
"#,
    );
    assert_eq!(make_ty(&out, "cx"), num());
    assert_eq!(make_ty(&out, "cl"), txt());
    // The write's target type is the field's declared type, and the accessor is recorded.
    let set_stmt = out
        .items
        .iter()
        .find_map(|i| match i {
            CheckedItem::Stmt(CheckedStmt {
                kind: CheckedStmtKind::Set { target, value },
                ..
            }) => Some((target, value)),
            _ => None,
        })
        .expect("a set statement");
    assert_eq!(set_stmt.0.ty, num());
    assert_eq!(set_stmt.1.ty, num());
    assert!(matches!(set_stmt.0.accessors[0], TypedAccessor::Of { .. }));
}

#[test]
fn cov_field_read_and_write_errors() {
    check_err(
        "structure player\n    has name of type text\n\nmake p equal to a player with name \"bo\"\nsay nick of p\n",
        "E0343",
    );
    check_err(
        "structure player\n    has score of type number\n\nmake p equal to a player with score 0\nset score of p to \"high\"\n",
        "E0360",
    );
    check_err("make n equal to 5\nsay x of n\n", "E0343");
}

#[test]
fn cov_option_values_and_operators() {
    let out = check_ok(
        r#"make xs equal to a list of "a"
make maybe equal to first of xs
make present equal to something with value 5
make absent equal to nothing
make empty flag equal to (maybe is nothing)
make some flag equal to (maybe is something)
"#,
    );
    assert_eq!(make_ty(&out, "maybe"), opt(txt()));
    assert_eq!(make_ty(&out, "present"), opt(num()));
    assert_eq!(make_ty(&out, "absent"), Type::NothingLit);
    assert_eq!(make_ty(&out, "empty flag"), bool_ty());
    assert_eq!(make_ty(&out, "some flag"), bool_ty());
}

#[test]
fn cov_option_errors() {
    check_err("make v equal to first of 5\n", "E0352");
    check_err("make v equal to nothing plus 1\n", "E0357");
    check_err("make n equal to 5\nmake b equal to (n is nothing)\n", "E0355");
    check_err(
        "make maybe equal to first of a list of 1\nmake bad equal to (maybe plus 1)\n",
        "E0357",
    );
}

#[test]
fn cov_text_concatenation_and_mixing_errors() {
    let out = check_ok("make joined equal to \"Hello, \" plus \"world\"\n");
    assert_eq!(make_ty(&out, "joined"), txt());
    check_err("make bad equal to \"age: \" plus 5\n", "E0357");
    check_err("make bad equal to 5 plus \"age\"\n", "E0357");
    check_err("make bad equal to \"a\" minus \"b\"\n", "E0357");
    check_err("make bad equal to true times 2\n", "E0357");
}

#[test]
fn cov_ordering_requires_numbers() {
    check_err("make b equal to (true is greater than false)\n", "E0356");
    check_err("make b equal to (\"a\" is at least \"b\")\n", "E0356");
    check_err("make b equal to (\"a\" is less than 1)\n", "E0356");
    let out = check_ok("make b equal to (1 is at most 2.5)\n");
    assert_eq!(make_ty(&out, "b"), bool_ty());
}

#[test]
fn cov_equality_type_mismatch() {
    check_err("make b equal to (\"a\" is equal to 1)\n", "E0355");
    check_err("make b equal to (true is not equal to 1)\n", "E0355");
    check_err(
        "make xs equal to a list of 1\nmake b equal to (xs is equal to \"x\")\n",
        "E0355",
    );
}

// ---------------------------------------------------------------------------
// Side tables
// ---------------------------------------------------------------------------

#[test]
fn cov_node_types_records_binary_and_children() {
    let src = "make total equal to 1 plus 2 times 3\n";
    let out = check_ok(src);
    assert_eq!(
        out.node_types.get(&span_of(src, "1 plus 2 times 3")),
        Some(&num())
    );
    assert_eq!(out.node_types.get(&span_of(src, "2 times 3")), Some(&num()));
    assert_eq!(out.node_types.get(&span_of(src, "1")), Some(&num()));
    let src = "make label equal to \"a\" plus \"b\"\n";
    let out = check_ok(src);
    assert_eq!(
        out.node_types.get(&span_of(src, "\"a\" plus \"b\"")),
        Some(&txt())
    );
}

#[test]
fn cov_node_types_records_comparisons_and_groups() {
    let src = "make flag equal to (2 is less than 3)\n";
    let out = check_ok(src);
    assert_eq!(
        out.node_types.get(&span_of(src, "2 is less than 3")),
        Some(&bool_ty()),
        "the binary comparison is Boolean"
    );
    assert_eq!(out.node_types.get(&span_of(src, "2")), Some(&num()));
}

#[test]
fn cov_resolved_uses_maps_use_to_declaration() {
    let src = "make top score equal to 10\nsay top score\n";
    let out = check_ok(src);
    let entries = resolved_entries(&out, src, "top score");
    assert_eq!(entries.len(), 1, "one use of the binding: {entries:?}");
    let (use_span, decl_span) = entries[0];
    assert_eq!(use_span.start, src.rfind("top score").unwrap());
    assert_eq!(decl_span.start, src.find("top score").unwrap());
    assert_eq!(text_at(src, decl_span).trim(), "top score");
}

#[test]
fn cov_resolved_uses_covers_parameters_and_loop_variables() {
    let src = r#"function twice
    takes number called amount
    returns number
    gives back amount plus amount

make boxes equal to a list of 1, 2
repeat for each cell in boxes
    say cell
"#;
    let out = check_ok(src);
    let entries = resolved_entries(&out, src, "amount");
    assert_eq!(entries.len(), 2, "both parameter uses resolve: {entries:?}");
    for (key, value) in &entries {
        assert!(
            text_at(src, *value).trim_start().starts_with("function twice"),
            "a parameter use resolves to the function declaration span, got {:?}",
            text_at(src, *value)
        );
        assert!(key.start > value.start);
    }
    assert_eq!(entries[0].0.start, span_nth(src, "amount", 1).start);
    assert_eq!(entries[1].0.start, span_nth(src, "amount", 2).start);
    let loop_entries = resolved_entries(&out, src, "cell");
    assert_eq!(loop_entries.len(), 1);
    assert_eq!(loop_entries[0].0.start, src.rfind("cell").unwrap());
    assert_eq!(loop_entries[0].1.start, src.find("cell").unwrap());
}

#[test]
fn cov_resolved_uses_covers_mutation_targets() {
    let src = "make changing total equal to 0\nincrease total by 2\nset total to 10\n";
    let out = check_ok(src);
    let entries = resolved_entries(&out, src, "total");
    assert_eq!(entries.len(), 2, "increase and set both resolve: {entries:?}");
    let decl_start = src.find("total").unwrap();
    assert_eq!(entries[0].0.start, span_nth(src, "total", 1).start);
    assert_eq!(entries[1].0.start, span_nth(src, "total", 2).start);
    for (_, value) in &entries {
        assert_eq!(value.start, decl_start);
        assert_eq!(text_at(src, *value).trim(), "total");
    }
}

#[test]
fn cov_resolved_uses_covers_function_values() {
    let src = r#"function double
    takes number called n
    returns number
    gives back n times 2
make f equal to double
"#;
    let out = check_ok(src);
    let entries = resolved_entries(&out, src, "double");
    assert_eq!(entries.len(), 1, "the function value use resolves: {entries:?}");
    assert_eq!(entries[0].0.start, src.rfind("double").unwrap());
    assert_eq!(entries[0].1.start, src.find("double").unwrap());
    assert_eq!(text_at(src, entries[0].1).trim(), "double");
}

#[test]
fn cov_callee_spans_map_calls_to_callee_words() {
    let src = r#"function add
    takes number called a
    takes number called b
    returns number
    gives back a plus b

say "hello"
make total equal to add 2 and 3
"#;
    let out = check_ok(src);
    let add_callee = out
        .callee_spans
        .iter()
        .find(|(_, callee)| text_at(src, **callee) == "add")
        .unwrap_or_else(|| panic!("no callee span for `add`: {:?}", out.callee_spans));
    assert!(text_at(src, *add_callee.0).starts_with("add"));
    let say_callee = out
        .callee_spans
        .iter()
        .find(|(_, callee)| text_at(src, **callee) == "say")
        .expect("no callee span for `say`");
    assert!(text_at(src, *say_callee.0).starts_with("say"));
}

#[test]
fn cov_read_spans_marks_reads_and_not_writes() {
    let read_src = r#"structure point
    has x of type number

make p equal to a point with x 3
make v equal to x of p
make xs equal to a list of 1, 2
make w equal to xs at 0
"#;
    let out = check_ok(read_src);
    assert!(
        out.read_spans
            .iter()
            .any(|s| text_at(read_src, *s).starts_with("x of p")),
        "field read must be marked: {:?}",
        out.read_spans
            .iter()
            .map(|s| text_at(read_src, *s))
            .collect::<Vec<_>>()
    );
    assert!(
        out.read_spans
            .iter()
            .any(|s| text_at(read_src, *s).starts_with("xs at 0")),
        "index read must be marked"
    );
    let write_src = r#"structure point
    has x of type number

make changing p equal to a point with x 3
set x of p to 9
"#;
    let out = check_ok(write_src);
    assert!(
        !out.read_spans
            .iter()
            .any(|s| text_at(write_src, *s).starts_with("x of p")),
        "a field write is not a read"
    );
}

#[test]
fn cov_lambda_bodies_side_table_holds_block_body() {
    let src = "make twice equal to a function taking n\n    gives back n times 2\n";
    let out = check_ok(src);
    assert_eq!(out.lambda_bodies.len(), 1, "one block lambda body");
    let (span, body) = out.lambda_bodies.iter().next().unwrap();
    assert!(
        text_at(src, *span).contains("function taking n"),
        "lambda body keyed by the lambda span, got {:?}",
        text_at(src, *span)
    );
    assert_eq!(body.len(), 1);
    assert!(matches!(body[0].kind, CheckedStmtKind::GiveBack { .. }));
}

#[test]
fn cov_iface_dispatch_tables_are_sorted_and_name_callees() {
    let src = r#"interface printable
    can show

class counter does printable
    has count of type number
    construction
        takes number called start
        set count of myself to start
    can bump
        increase count of myself by 1
    can show
        say "count {count of myself}"

make c equal to a new counter with start 3
bump c
show of c
"#;
    let out = check_ok(src);
    let printable = out
        .iface_dispatch
        .iter()
        .find(|(name, _)| name == "printable")
        .expect("printable table");
    assert_eq!(
        printable.1,
        vec![("counter".to_string(), "method counter show".to_string())]
    );
    assert!(
        out.iface_dispatch.iter().any(|(name, _)| name == "iterable"),
        "the seeded iterable table is present"
    );
}

// ---------------------------------------------------------------------------
// Control flow and functions
// ---------------------------------------------------------------------------

#[test]
fn cov_function_signature_and_call_type() {
    let src = r#"function mix
    takes number called a
    takes decimal called b
    returns decimal
    gives back a plus b

make result equal to mix 1 and 2.5
"#;
    let out = check_ok(src);
    let f = func(&out, "mix");
    assert_eq!(f.name, "mix");
    assert_eq!(f.params.len(), 2);
    assert_eq!(f.params[0].name, "a");
    assert_eq!(f.params[0].ty, num());
    assert_eq!(f.params[1].name, "b");
    assert_eq!(f.params[1].ty, dec());
    assert_eq!(f.returns, Some(dec()));
    assert!(!f.can_fail);
    assert!(!f.exported);
    assert_eq!(make_ty(&out, "result"), dec());
}

#[test]
fn cov_function_arity_and_argument_types() {
    let base = r#"function add
    takes number called a
    takes number called b
    returns number
    gives back a plus b
"#;
    check_ok(&format!("{base}\nmake r equal to add 1 and 2\n"));
    check_err(&format!("{base}\nmake r equal to add 1\n"), "E0354");
    check_err(&format!("{base}\nmake r equal to add 1 and 2 and 3\n"), "E0354");
    check_err(&format!("{base}\nmake r equal to add 1 and \"x\"\n"), "E0360");
}

#[test]
fn cov_returns_contract_and_return_type_mismatch() {
    check_err(
        "function bad\n    returns number\n    gives back \"hi\"\n",
        "E0360",
    );
    check_err(
        "function bad\n    returns number\n    gives back 1.5\n",
        "E0360",
    );
    check_err(
        "function bad\n    returns number\n    say \"no return\"\n",
        "E0333",
    );
    let out = check_ok(
        "function ok\n    returns boolean\n    gives back (1 is less than 2)\n\nmake r equal to ok\n",
    );
    assert_eq!(func(&out, "ok").returns, Some(bool_ty()));
}

#[test]
fn cov_gives_back_outside_function_is_error() {
    check_err("gives back 5\n", "E0336");
}

#[test]
fn cov_can_fail_and_attempt_handling() {
    let divide = r#"function divide
    takes number called top
    takes number called bottom
    returns decimal
    can fail
    if bottom is equal to 0
        fail with "cannot divide by zero"
    gives back top divided by bottom
"#;
    check_err(
        &format!("{divide}\nsay divide 10 and 0\n"),
        "E0302",
    );
    check_ok(&format!(
        "{divide}\nattempt divide 10 and 0 if it fails then\n    say problem\notherwise\n    say result\n"
    ));
    check_ok(&format!(
        "{divide}\nfunction wrapper\n    returns decimal\n    can fail\n    make value equal to attempt divide 10 and 2\n    gives back value\n"
    ));
    // `fail with` requires `can fail`.
    check_err("function f\n    fail with \"no\"\n", "E0337");
    // Non-text failure message is rejected.
    check_err(
        "function f\n    can fail\n    fail with 5\n",
        "E0359",
    );
    // Propagation requires the enclosing function to be `can fail`.
    check_err(
        &format!("{divide}\nfunction inner\n    attempt divide 1 and 2 and pass the problem on\n"),
        "E0332",
    );
}

#[test]
fn cov_attempt_tails_and_bindings_are_typed() {
    let src = r#"function risky
    returns number
    can fail
    fail with "boom"

attempt risky if it fails then
    make message equal to uppercase of problem
    say message
otherwise
    make value equal to result
    say value
"#;
    let out = check_ok(src);
    // Walk the checked attempt tail directly.
    let mut saw_message = false;
    let mut saw_value = false;
    for item in &out.items {
        if let CheckedItem::Stmt(s) = item {
            if let CheckedStmtKind::Attempt { tail: Some(tail), .. } = &s.kind {
                match tail {
                    CheckedAttemptTail::IfItFails {
                        then_block,
                        otherwise,
                    } => {
                        let msg = find_make_in(then_block, "message").expect("message make");
                        assert_eq!(msg.ty, txt(), "`problem` is text");
                        let val = find_make_in(otherwise.as_ref().expect("otherwise"), "value")
                            .expect("value make");
                        assert_eq!(val.ty, num(), "`result` is the success type");
                        saw_message = true;
                        saw_value = true;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(saw_message && saw_value, "attempt tail was checked");
    // `as` binds the failure under the chosen name.
    let out = check_ok(
        r#"function risky
    returns number
    can fail
    fail with "boom"

attempt risky as trouble
    make shown equal to uppercase of trouble
    say shown
"#,
    );
    for item in &out.items {
        if let CheckedItem::Stmt(s) = item {
            if let CheckedStmtKind::Attempt { tail: Some(tail), .. } = &s.kind {
                if let CheckedAttemptTail::As { name, block, .. } = tail {
                    assert_eq!(name, "trouble");
                    let shown = find_make_in(block, "shown").expect("shown make");
                    assert_eq!(shown.ty, txt());
                }
            }
        }
    }
}

#[test]
fn cov_check_that_rules() {
    check_ok("test \"math\"\n    check that 2 plus 2 is equal to 4\n");
    check_err("test \"bad\"\n    check that 5\n", "E0358");
    check_err("test \"bad\"\n    check that \"text\"\n", "E0358");
}

#[test]
fn cov_if_conditions_and_branches_are_checked() {
    let src = r#"make n equal to 5
if n is greater than 10
    say "big"
otherwise if n is greater than 3
    say "mid"
otherwise
    say "small"
"#;
    let out = check_ok(src);
    let if_stmt = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Stmt(s) if matches!(s.kind, CheckedStmtKind::If { .. }) => Some(s),
            _ => None,
        })
        .expect("if statement");
    match &if_stmt.kind {
        CheckedStmtKind::If {
            branches,
            otherwise,
        } => {
            assert_eq!(branches.len(), 2);
            assert_eq!(branches[0].0.ty, bool_ty());
            assert_eq!(branches[1].0.ty, bool_ty());
            assert!(otherwise.is_some());
        }
        _ => unreachable!(),
    }
    check_err("if 1\n    say \"no\"\n", "E0358");
    check_err("if \"yes\"\n    say \"no\"\n", "E0358");
    check_err(
        "make n equal to 1\nif true\n    say \"a\"\notherwise if n\n    say \"b\"\n",
        "E0358",
    );
}

#[test]
fn cov_loops_conditions_and_forms() {
    let src = r#"repeat 3 times using i
    say i

make changing n equal to 3
repeat while n is greater than 0
    decrease n by 1

make boxes equal to a list of 1, 2
repeat for each value, position in boxes
    make following equal to position plus 1
    say value
    if value is equal to 1
        next
    if value is equal to 2
        stop
"#;
    let out = check_ok(src);
    let repeats: Vec<&CheckedStmt> = out
        .items
        .iter()
        .filter_map(|item| match item {
            CheckedItem::Stmt(s) if matches!(s.kind, CheckedStmtKind::RepeatCount { .. } | CheckedStmtKind::RepeatWhile { .. } | CheckedStmtKind::RepeatForEach { .. }) => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(repeats.len(), 3);
    match &repeats[0].kind {
        CheckedStmtKind::RepeatCount { times, binding, .. } => {
            assert_eq!(*times, 3);
            assert_eq!(binding.as_deref(), Some("i"));
        }
        _ => unreachable!(),
    }
    check_err("repeat while 5\n    say \"x\"\n", "E0358");
    check_err("repeat while \"x\"\n    say \"x\"\n", "E0358");
}

#[test]
fn cov_for_each_types_and_errors() {
    // The loop variable is the element type, and the index is a number.
    check_ok(
        r#"make labels equal to a list of "a", "b"
repeat for each label, position in labels
    make upper equal to uppercase of label
    make following equal to position plus 1
    say upper
    say position
"#,
    );
    check_err("repeat for each item in 5\n    say item\n", "E0338");
    check_err("repeat for each item in \"text\"\n    say item\n", "E0338");
    // Map iteration yields pairs.
    check_ok(
        r#"make tbl equal to a map from "a" to 1
repeat for each entry in tbl
    say entry
"#,
    );
}

#[test]
fn cov_stop_and_next_only_inside_loops() {
    check_err("stop\n", "E0335");
    check_err("next\n", "E0335");
    check_ok("repeat 2 times\n    stop\n");
    check_ok("repeat 2 times\n    next\n");
    check_ok(
        "repeat 2 times\n    if true\n        stop\n    otherwise\n        next\n",
    );
    // A function body resets the loop depth.
    check_err(
        "repeat 2 times\n    say 1\n\nfunction f\n    stop\n",
        "E0335",
    );
}

#[test]
fn cov_try_many_property_rules() {
    let src = r#"test "addition commutes"
    try many random n from 1 to 10, m from 2 to 5
        check that n plus m is equal to m plus n
"#;
    let out = check_ok(src);
    let test_fn = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Test(t) => Some(t),
            _ => None,
        })
        .expect("test item");
    assert_eq!(test_fn.name, "addition commutes");
    let props: Vec<&CheckedStmt> = test_fn
        .body
        .iter()
        .filter(|s| matches!(s.kind, CheckedStmtKind::TryMany { .. }))
        .collect();
    assert_eq!(props.len(), 1);
    match &props[0].kind {
        CheckedStmtKind::TryMany { times, bindings, body } => {
            assert_eq!(*times, 100, "default trial count when omitted");
            assert_eq!(bindings.len(), 2);
            assert_eq!(bindings[0].0, "n");
            assert_eq!(bindings[0].2.ty, num());
            assert_eq!(bindings[0].3.ty, num());
            assert_eq!(body.len(), 1);
        }
        _ => unreachable!(),
    }
    // A property outside a test is refused.
    check_err(
        "try many random n from 1 to 10\n    check that n is at least 1\n",
        "E0414",
    );
    // Bounds must be numbers.
    check_err(
        "test \"bad\"\n    try many random n from \"a\" to 10\n        check that n is at least 1\n",
        "E0413",
    );
    check_err(
        "test \"bad\"\n    try many random n from 1 to \"b\"\n        check that n is at least 1\n",
        "E0413",
    );
}

// ---------------------------------------------------------------------------
// Kinds, match, options, structures, classes
// ---------------------------------------------------------------------------

#[test]
fn cov_kind_construction_and_exhaustive_match() {
    let src = r#"kind shape
    is a circle with radius of type number
    is a rectangle with width of type number and height of type number
    is a blank

function area
    takes shape called s
    returns number
    match s
        when a circle with radius r
            make doubled equal to r times 2
            gives back doubled
        when a rectangle with width w and height h
            gives back w times h
        when blank
            gives back 0

make c equal to a circle with radius 2
make r equal to a rectangle with width 3 and height 4
make b equal to a blank
make total equal to area c
"#;
    let out = check_ok(src);
    assert_eq!(make_ty(&out, "c"), Type::Kind("shape".into()));
    assert_eq!(make_ty(&out, "r"), Type::Kind("shape".into()));
    assert_eq!(make_ty(&out, "b"), Type::Kind("shape".into()));
    assert_eq!(make_ty(&out, "total"), num());
    assert_eq!(body_make_ty(&out, "area", "doubled"), num());

    let kind = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Kind(k) => Some(k),
            _ => None,
        })
        .expect("kind item");
    assert_eq!(kind.name, "shape");
    assert_eq!(kind.variants.len(), 3);
    assert_eq!(kind.variants[0].0, "circle");
    assert_eq!(kind.variants[0].1.len(), 1);
    assert_eq!(kind.variants[2].0, "blank");
    assert!(kind.variants[2].1.is_empty());
}

#[test]
fn cov_match_exhaustiveness_and_missing_case_name() {
    let missing = r#"kind shape
    is a circle with radius of type number
    is a blank

function describe
    takes shape called s
    match s
        when a circle with radius r
            say r
"#;
    let diags = check_err(missing, "E0360");
    let run = diags
        .iter()
        .find(|d| d.code == "E0360")
        .expect("exhaustiveness diag");
    assert!(
        run.message.contains("blank"),
        "the missing variant is named: {}",
        run.message
    );
    // Option matches must cover both halves.
    check_err(
        "make m equal to first of a list of \"x\"\nmatch m\n    when nothing\n        say \"empty\"\n",
        "E0360",
    );
    // An `otherwise` closes a literal match.
    check_ok(
        "match \"go\"\n    when \"stop\"\n        say \"halted\"\n    otherwise\n        say \"rolling\"\n",
    );
}

#[test]
fn cov_match_pattern_diagnostics() {
    // Literal type mismatch (E0362).
    check_err(
        "match 5\n    when \"five\"\n        say \"five\"\n    otherwise\n        say \"other\"\n",
        "E0362",
    );
    // Fieldless variant pattern against a variant with fields (E0363).
    check_err(
        "kind shape\n    is a circle with radius of type number\nmake s equal to a circle with radius 1\nmatch s\n    when circle\n        say \"round\"\n",
        "E0363",
    );
    // Unknown pattern field (E0364).
    check_err(
        "kind shape\n    is a circle with radius of type number\nmake s equal to a circle with radius 1\nmatch s\n    when a circle with diameter d\n        say d\n",
        "E0364",
    );
    // Unknown variant (E0367).
    check_err(
        "kind shape\n    is a circle with radius of type number\nmake s equal to a circle with radius 1\nmatch s\n    when a triangle with side t\n        say t\n",
        "E0367",
    );
    // Missing variant field in construction (E0368).
    check_err(
        "kind shape\n    is a circle with radius of type number\nmake s equal to a circle\n",
        "E0368",
    );
    // `something with value` against a non-option (E0365).
    check_err(
        "match 5\n    when something with value v\n        say v\n    otherwise\n        say \"other\"\n",
        "E0365",
    );
}

#[test]
fn cov_match_option_pattern_body_typing() {
    let src = r#"make m equal to first of a list of "x"
match m
    when nothing
        say "none"
    when something with value v
        make shout equal to uppercase of v
        say shout
"#;
    let out = check_ok(src);
    let stmt = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Stmt(s) if matches!(s.kind, CheckedStmtKind::Match { .. }) => Some(s),
            _ => None,
        })
        .expect("match statement");
    if let CheckedStmtKind::Match { arms, otherwise, .. } = &stmt.kind {
        assert!(otherwise.is_none());
        assert_eq!(arms.len(), 2);
        let shout = find_make_in(&arms[1].1, "shout").expect("shout make in option arm");
        assert_eq!(shout.ty, txt(), "`v` is the option's inner text type");
    } else {
        unreachable!();
    }
}

#[test]
fn cov_match_pair_pattern_binds_both_types() {
    let src = r#"make p equal to a pair of "a" and 7
match p
    when a pair of label and count
        make upper equal to uppercase of label
        make total equal to count plus 1
        say upper
        say total
"#;
    let out = check_ok(src);
    let stmt = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Stmt(s) if matches!(s.kind, CheckedStmtKind::Match { .. }) => Some(s),
            _ => None,
        })
        .expect("match statement");
    if let CheckedStmtKind::Match { arms, .. } = &stmt.kind {
        assert_eq!(
            find_make_in(&arms[0].1, "upper").unwrap().ty,
            txt(),
            "first pair half is text"
        );
        assert_eq!(
            find_make_in(&arms[0].1, "total").unwrap().ty,
            num(),
            "second pair half is number"
        );
    } else {
        unreachable!();
    }
}

#[test]
fn cov_struct_construction_and_errors() {
    let structure = r#"structure player
    has name of type text
    has score of type number
"#;
    check_ok(&format!(
        "{structure}\nmake p equal to a player with name \"bo\" and score 0\nmake s equal to score of p\n"
    ));
    check_err(
        &format!("{structure}\nmake p equal to a player with name \"bo\"\n"),
        "E0349",
    );
    check_err(
        &format!("{structure}\nmake p equal to a player with nick \"bo\"\n"),
        "E0348",
    );
    check_err(
        &format!("{structure}\nmake p equal to a player with name 1 and score 0\n"),
        "E0360",
    );
    check_err(
        &format!("{structure}\nmake p equal to a player with name \"bo\" and score \"high\"\n"),
        "E0360",
    );
    check_err("make p equal to an unknown with x 1\n", "E0347");
}
