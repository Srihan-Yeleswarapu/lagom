// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Integration coverage for classes, interfaces, iterables, generics, shared
//! fields, ownership, mutability, and scoping in `lagom_sema`.

use lagom_diagnostics::{Diagnostic, Severity, Span};
use lagom_parser::parse;
use lagom_sema::{
    check, CheckedAttemptTail, CheckedFunction, CheckedItem, CheckedProgram, CheckedStmt,
    CheckedStmtKind, Type,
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
            CheckedStmtKind::Match {
                arms, otherwise, ..
            } => {
                for (_, body) in arms {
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

fn class_of<'a>(
    out: &'a CheckedProgram,
    name: &str,
) -> (
    &'a [(String, Type, Span)],
    &'a [(String, CheckedFunction)],
    &'a [CheckedFunction],
    &'a Option<CheckedFunction>,
) {
    for item in &out.items {
        if let CheckedItem::Class {
            name: n,
            fields,
            methods,
            constructions,
            deinit,
        } = item
        {
            if n == name {
                return (fields, methods, constructions, deinit);
            }
        }
    }
    panic!("no class `{name}`");
}

fn num() -> Type {
    Type::Number
}
fn txt() -> Type {
    Type::Text
}

#[test]
fn cov_class_fields_methods_and_returns() {
    let src = r#"class counter
    has count of type number
    can bump
        increase count of myself by 1
        gives back count of myself
    can peek
        returns number
        gives back count of myself

make c equal to a new counter with count 0
bump c
make peeked equal to peek of c
"#;
    let out = check_ok(src);
    assert_eq!(make_ty(&out, "c"), Type::Struct("counter".into()));
    assert_eq!(make_ty(&out, "peeked"), num());
    let (fields, methods, constructions, deinit) = class_of(&out, "counter");
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].0, "count");
    assert_eq!(fields[0].1, num());
    assert!(constructions.is_empty());
    assert!(deinit.is_none());
    let bump = methods
        .iter()
        .find(|(n, _)| n == "bump")
        .expect("bump method");
    assert_eq!(bump.1.params.len(), 1);
    assert_eq!(bump.1.params[0].name, "myself");
    assert_eq!(bump.1.params[0].ty, Type::Struct("counter".into()));
    assert_eq!(bump.1.returns, None);
    let peek = methods
        .iter()
        .find(|(n, _)| n == "peek")
        .expect("peek method");
    assert_eq!(peek.1.returns, Some(num()));
}

#[test]
fn cov_class_construction_fields_and_direct_errors() {
    let base = "class counter\n    has count of type number\n    has label of type text\n";
    check_ok(&format!(
        "{base}\nmake c equal to a new counter with count 0 and label \"a\"\n"
    ));
    check_err(
        &format!("{base}\nmake c equal to a new counter with count 0\n"),
        "E0349",
    );
    check_err(
        &format!("{base}\nmake c equal to a new counter with count 0 and labl \"a\" and label \"b\"\n"),
        "E0348",
    );
    check_err(
        &format!("{base}\nmake c equal to a new counter with count 0 and count 1 and label \"a\"\n"),
        "E0350",
    );
    check_err(
        &format!("{base}\nmake c equal to a new counter with count \"zero\" and label \"a\"\n"),
        "E0360",
    );
}

#[test]
fn cov_class_construction_clause_and_errors() {
    let valid = r#"class window
    has width of type number
    construction
        takes number called width
        set width of myself to width

make w equal to a new window with width 800
say width of w
"#;
    let out = check_ok(valid);
    assert_eq!(make_ty(&out, "w"), Type::Struct("window".into()));
    let (_, _, constructions, _) = class_of(&out, "window");
    assert_eq!(constructions.len(), 1);

    check_err(
        r#"class window
    has width of type number
    construction
        takes number called width
        set width of myself to width

make w equal to a new window with height 800
say width of w
"#,
        "E0375",
    );

    check_err(
        r#"class window
    has width of type number
    has height of type number
    construction
        takes number called width
        set width of myself to width

make w equal to a new window with width 1
"#,
        "E0349",
    );

    check_err(
        r#"class window
    has width of type number
    construction
        takes number called width
        set width of myself to width
        set width of myself to width

make w equal to a new window with width 1
"#,
        "E0350",
    );

    check_err(
        r#"class window
    has width of type number
    construction
        takes number called width
        set width of myself to width

make w equal to a new window with width "big"
"#,
        "E0360",
    );
}

#[test]
fn cov_class_inheritance_and_dispatch() {
    let dog = r#"class animal
    can speak
        say "..."

class dog extends animal
    has name of type text
    construction
        takes text called n
        set name of myself to n
    can speak
        say "Woof"
    before last reference disappears
        say "closing"

make d equal to a new dog with n "rex"
speak of d
"#;
    let out = check_ok(dog);
    assert_eq!(make_ty(&out, "d"), Type::Struct("dog".into()));
    let (fields, methods, _, deinit) = class_of(&out, "dog");
    assert!(fields.iter().any(|(n, t, _)| n == "name" && *t == txt()));
    assert!(methods.iter().any(|(n, _)| n == "speak"));
    assert!(deinit.is_some(), "the finalizer is attached to the class");
    assert_eq!(
        deinit.as_ref().unwrap().name, "deinit dog",
        "the parser names the finalizer after its class"
    );

    // A subclass with no method of its own inherits the base method.
    check_ok(
        r#"class animal
    can speak
        say "..."

class cat extends animal
    has name of type text

make c equal to a new cat with name "tom"
speak of c
"#,
    );

    // Calling a method with a non-object receiver is diagnosed.
    check_err(
        r#"class counter
    has count of type number
    can bump
        set count of myself to 1

make c equal to 5
bump c
"#,
        "E0374",
    );

    // Unknown base class.
    check_err(
        r#"class sled extends vehicle
    can slide
        say "sliding"

make s equal to a new sled
say s
"#,
        "E0380",
    );

    // Inheritance cycle.
    check_err(
        r#"class first extends second
    has x of type number

class second extends first
    has y of type number
"#,
        "E0380",
    );
}

#[test]
fn cov_interface_defaults_are_copied_and_dispatched() {
    let src = r#"interface printable
    can show
        say "default"

class badge does printable
    has id of type number

make b equal to a new badge with id 1
show of b
"#;
    let out = check_ok(src);
    let printable = out
        .iface_dispatch
        .iter()
        .find(|(name, _)| name == "printable")
        .expect("printable dispatch table");
    assert!(
        printable
            .1
            .contains(&("badge".to_string(), "method badge show".to_string())),
        "the copied default is dispatched as the class method: {:?}",
        printable.1
    );
}

#[test]
fn cov_interface_conformance_diagnostics() {
    // A missing required method (E0378).
    check_err(
        "interface printable\n    can print\n\nclass badge does printable\n    has id of type number\n",
        "E0378",
    );
    // Claiming an undeclared interface (E0379).
    check_err(
        r#"class sled does vehicle
    can slide
        say "sliding"

make s equal to a new sled
say s
"#,
        "E0379",
    );
    // Claiming the same interface twice (E0381).
    check_err(
        r#"interface printable
    can print
        say "printed"

class badge does printable and printable
    can print
        say "badge"

make b equal to a new badge
say b
"#,
        "E0381",
    );
    // Two conflicting interface defaults (E0382).
    check_err(
        r#"interface walker
    can go
        takes number called steps
        say "walking"

interface runner
    can go
        takes text called path
        say "running"

class bot does walker and runner
    has label of type text

make b equal to a new bot with label "x"
say b
"#,
        "E0382",
    );
    // The class's own method resolves the conflict.
    check_ok(
        r#"interface walker
    can go
        takes number called steps
        say "walking"

interface runner
    can go
        takes text called path
        say "running"

class bot does walker and runner
    has label of type text
    can go
        say "own"

make b equal to a new bot with label "x"
go of b
"#,
    );
    // Calling a method the interface does not promise (E0384).
    check_err(
        r#"interface printable
    can print
        say "printed"

class badge does printable
    can print
        say "badge"

function show
    takes some type that does printable called thing
    echo of thing

make b equal to a new badge
say show b
"#,
        "E0384",
    );
}

#[test]
fn cov_constrained_generics_satisfy_and_violate() {
    let src = r#"interface scored
    can score
        returns number

class player does scored
    has points of type number
    can score
        returns number
        gives back points

function total
    takes anything that does scored called thing
    returns number
    gives back score of thing

make p equal to a new player with points 10
make t equal to total p
"#;
    let out = check_ok(src);
    assert_eq!(make_ty(&out, "p"), Type::Struct("player".into()));
    assert_eq!(make_ty(&out, "t"), num());
    let scored = out
        .iface_dispatch
        .iter()
        .find(|(name, _)| name == "scored")
        .expect("scored dispatch table");
    assert!(
        scored
            .1
            .contains(&("player".to_string(), "method player score".to_string())),
        "{:?}",
        scored.1
    );

    // A class that does not claim the interface is refused (E0383).
    check_err(
        r#"interface scored
    can score
        returns number

class player
    has points of type number
    can score
        returns number
        gives back points

function total
    takes anything that does scored called thing
    returns number
    gives back score of thing

make p equal to a new player with points 10
say total p
"#,
        "E0383",
    );
    // A list element violating the constraint is refused (E0383).
    check_err(
        r#"interface comparable
    can compare to
        takes anything called other
        gives back true

function biggest item
    takes a list of some type that does comparable called items
    returns some type
    gives back first of items

make words equal to a list of "b", "a"
say biggest item words
"#,
        "E0383",
    );
    // Numbers satisfy the built-in comparable constraint.
    check_ok(
        r#"interface comparable
    can compare to
        takes anything called other
        gives back true

function biggest item
    takes a list of some type that does comparable called items
    returns some type
    gives back first of items

make numbers equal to a list of 2, 1
make top item equal to biggest item numbers
"#,
    );
}

const ITERATOR_CLASS: &str = r#"class count down does iterable
    has left of type number
    can give next
        returns a number or nothing
        if (left of myself) is equal to 0
            gives back nothing
        set left of myself to (left of myself) - 1
        gives back (left of myself) + 1
"#;

#[test]
fn cov_iterable_protocol_accepts_and_dispatches() {
    let src = format!(
        "{ITERATOR_CLASS}\nmake walk equal to a new count down with left 3\nrepeat for each turn in walk\n    say turn\n"
    );
    let out = check_ok(&src);
    assert_eq!(make_ty(&out, "walk"), Type::Struct("count down".into()));
    let iterable = out
        .iface_dispatch
        .iter()
        .find(|(name, _)| name == "iterable")
        .expect("iterable dispatch table");
    assert!(
        iterable.1.contains(&(
            "count down".to_string(),
            "method count down give next".to_string()
        )),
        "{:?}",
        iterable.1
    );
    let repeat = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Stmt(CheckedStmt {
                kind: CheckedStmtKind::RepeatForEach { poll_elem, .. },
                ..
            }) => Some(poll_elem.clone()),
            _ => None,
        })
        .expect("for-each statement");
    assert_eq!(repeat, Some(num()), "the poll element type is the option's inner type");
}

#[test]
fn cov_iterable_protocol_diagnostics() {
    // Index form is refused on an iterable (E0398).
    check_err(
        &format!(
            "{ITERATOR_CLASS}\nmake walk equal to a new count down with left 3\nrepeat for each turn, position in walk\n    say turn\n"
        ),
        "E0398",
    );
    // Missing give next satisfies neither interface nor protocol (E0378).
    check_err(
        "class box does iterable\n    has n of type number\n",
        "E0378",
    );
    // A can-fail give next is polled outside attempt (E0396).
    check_err(
        r#"class box does iterable
    has n of type number
    can give next
        returns number or nothing
        can fail
        gives back nothing
"#,
        "E0396",
    );
    // A give next that does not return an option cannot end the walk (E0397).
    check_err(
        r#"class box does iterable
    has n of type number
    can give next
        returns number
        gives back 1
"#,
        "E0397",
    );
    // Redeclaring the built-in interface is refused (E0395).
    check_err(
        "interface iterable\n    can give next\n",
        "E0395",
    );
}

#[test]
fn cov_shared_fields_guard_rule() {
    let valid = r#"class tally
    has shared count of type number guarded by a lock
    can add one
        returns number
        increase count of myself by 1
        gives back count of myself

make t equal to a new tally with count 0
make n equal to add one of t
"#;
    let out = check_ok(valid);
    assert_eq!(make_ty(&out, "n"), num());

    // Reading a shared field outside its class methods (E0402).
    check_err(
        r#"class tally
    has shared count of type number guarded by a lock
    can add one
        increase count of myself by 1

make t equal to a new tally with count 0
say count of t
"#,
        "E0402",
    );
    // Writing a shared field outside its class methods (E0402).
    check_err(
        r#"class tally
    has shared count of type number guarded by a lock
    can add one
        increase count of myself by 1

make t equal to a new tally with count 0
set count of t to 3
"#,
        "E0402",
    );
    // Missing or misspelled guard clause (parser E0403).
    check_err("class t\n    has shared count of type number\n", "E0403");
    check_err(
        "class t\n    has shared count of type number guarded by a mutex\n",
        "E0403",
    );
    check_err(
        "class t\n    has count of type number guarded by a lock\n",
        "E0403",
    );
    // A subclass method may touch an inherited shared field.
    check_ok(
        r#"class base tally
    has shared count of type number guarded by a lock
    can bump
        increase count of myself by 1

class child tally extends base tally
    can bump twice
        increase count of myself by 2

make c equal to a new child tally with count 0
bump twice of c
"#,
    );
}

#[test]
fn cov_ownership_modes_moves_and_borrows() {
    let measure = r#"function measure
    takes an owned text called s
    returns a number
    within owning
        gives back size of s
"#;
    check_ok(&format!(
        "{measure}\nwithin owning\n    make greeting equal to \"hello\"\n    make n equal to measure greeting\n    say n\n"
    ));
    // The moved value cannot be used again (E0404).
    check_err(
        &format!(
            "{measure}\nwithin owning\n    make greeting equal to \"hello\"\n    make n equal to measure greeting\n    say greeting\n"
        ),
        "E0404",
    );
    // Calling an owning-tier function outside the region is refused (E0406).
    check_err(
        &format!(
            "{measure}\nmake greeting equal to \"hello\"\nmake n equal to measure greeting\n"
        ),
        "E0406",
    );
    // A borrowed parameter cannot be returned (E0405).
    check_err(
        "function steal\n    takes a borrowed text called s\n    returns text\n    gives back s\n",
        "E0405",
    );
    // A borrowed value may be read inside the call and the owning region.
    let borrowed = r#"function gauge
    takes a borrowed text called s
    returns number
    within owning
        gives back size of s

within owning
    make greeting equal to "hello"
    make n equal to gauge greeting
    say n
"#;
    let out = check_ok(borrowed);
    let gauge = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Function(f) if f.name == "gauge" => Some(f),
            _ => None,
        })
        .expect("gauge function");
    assert_eq!(gauge.returns, Some(num()));
    assert_eq!(gauge.params.len(), 1);
    assert_eq!(gauge.params[0].ty, txt());
}

#[test]
fn cov_mutability_and_change_rules() {
    check_ok(
        "make changing score equal to 10\nset score to 5\nincrease score by 2\ndecrease score by 1\n",
    );
    check_ok(
        "make changing d equal to 1.5\nincrease d by 2\nmake total equal to d plus 1\n",
    );
    // Mutation of immutable bindings.
    check_err("make score equal to 10\nset score to 5\n", "E0339");
    check_err("make score equal to 10\nincrease score by 1\n", "E0339");
    check_err("make score equal to 10\ndecrease score by 1\n", "E0339");
    // Increase/decrease require numbers on both sides.
    check_err(
        "make changing label equal to \"count\"\nincrease label by 1\n",
        "E0334",
    );
    check_err(
        "make changing count equal to 1\nincrease count by \"two\"\n",
        "E0334",
    );
    // set checks the new value against the target type.
    check_err(
        "make changing count equal to 1\nset count to \"two\"\n",
        "E0360",
    );
    // Object fields are mutable through an immutable binding, but the binding cannot be repointed.
    check_ok(
        r#"class counter
    has count of type number

make c equal to a new counter with count 0
set count of c to 5
increase count of c by 2
"#,
    );
    check_err(
        r#"class counter
    has count of type number

make c equal to a new counter with count 0
set c to a new counter with count 1
"#,
        "E0339",
    );
    // Loop variables are immutable.
    check_err(
        "make boxes equal to a list of 1\nrepeat for each box in boxes\n    increase box by 1\n",
        "E0339",
    );
}

#[test]
fn cov_nested_scopes_and_visibility() {
    // Inner declarations do not escape their block.
    check_err(
        "if true\n    make inner equal to 1\n    say inner\nsay inner\n",
        "E0344",
    );
    check_err(
        "repeat 2 times using i\n    say i\nsay i\n",
        "E0344",
    );
    check_err(
        "function f\n    takes number called x\n    returns number\n    gives back x\nsay x\n",
        "E0344",
    );
    check_err(
        "unsafe because making a local\n    make secret equal to 1\nsay secret\n",
        "E0344",
    );
    // Shadowing in a nested scope is allowed.
    check_ok(
        "make x equal to 1\nif true\n    make x equal to 2\n    say x\nsay x\n",
    );
    // A declared local keeps its type for the block's rest.
    let out = check_ok(
        "function total\n    takes number called n\n    returns number\n    if n is greater than 0\n        make doubled equal to n times 2\n        gives back doubled\n    gives back 0\n",
    );
    let f = out
        .items
        .iter()
        .find_map(|item| match item {
            CheckedItem::Function(f) if f.name == "total" => Some(f),
            _ => None,
        })
        .expect("total function");
    assert_eq!(find_make_in(&f.body, "doubled"), Some(&num()));
}
