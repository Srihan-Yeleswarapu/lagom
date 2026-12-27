// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Deep coverage for the Cranelift backend contract: every language area,
//! every operator, target validation, dev/release differences, and
//! deterministic emission.

use lagom_codegen::compile;
use lagom_lir::LirProgram;

fn lower(src: &str, dev: bool) -> LirProgram {
    let (program, diags) = lagom_parser::parse(src);
    assert!(diags.is_empty(), "parse errors in source:\n{src}\n{diags:?}");
    let checked = lagom_sema::check(&program, src);
    assert!(
        !checked.diags.has_errors(),
        "check errors in source:\n{src}\n{:?}",
        checked
            .diags
            .items
            .iter()
            .map(|d| format!("{}: {}", d.code, d.message))
            .collect::<Vec<_>>()
    );
    let mir = lagom_mir::lower(lagom_hir::lower(checked));
    lagom_mir::verify(&mir).expect("MIR must verify");
    lagom_lir::set_source(src);
    lagom_lir::lower(&mir, dev)
}

fn compile_object(src: &str, dev: bool) -> Vec<u8> {
    let lir = lower(src, dev);
    compile(&lir, src, dev, true, None).expect("compile to object")
}

fn assert_compiles(src: &str) {
    let dev = compile_object(src, true);
    assert!(!dev.is_empty(), "dev object must not be empty");
    let release = compile_object(src, false);
    assert!(!release.is_empty(), "release object must not be empty");
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn boolean_truth_table_compiles_and_imports_boolean_runtime_helpers() {
    let src = r#"
make a equal to true and true
make b equal to true and false
make c equal to false and true
make d equal to false and false
make e equal to true or true
make f equal to true or false
make g equal to false or true
make h equal to false or false
make i equal to not true
make j equal to not false
if a and not h or g
    say "branch {e} {i} {j}"
say "done"
"#;
    assert_compiles(src);
    let dev = compile_object(src, true);
    assert!(contains_bytes(&dev, b"rt_binop"));
    assert!(contains_bytes(&dev, b"rt_branch_check"));
}

#[test]
fn all_arithmetic_operators_compile() {
    assert_compiles(
        r#"
make changing n equal to 10
set n to n plus 5 minus 2
set n to n times 3
set n to n divided evenly by 4
set n to n remainder of 3
increase n by 1
decrease n by 1
say n
say 7 divided by 2
say 2.5 plus 1
say 5.5 minus 0.5
say 2.5 times 2
say 7.5 divided by 2.5
say -n
"#,
    );
}

#[test]
fn all_comparison_operators_compile() {
    assert_compiles(
        r#"
say (1 is equal to 1)
say (1 is not equal to 2)
say (2 is greater than 1)
say (1 is less than 2)
say (2 is at least 2)
say (2 is at most 2)
say ("a" is equal to "a")
say (true is not equal to false)
"#,
    );
}

#[test]
fn text_and_collection_builtins_compile() {
    assert_compiles(
        r#"
make xs equal to a list of 3, 1, 2
make s equal to " Hello, World "
say uppercase of s
say lowercase of s
say trim s
make parts equal to split s and ","
say parts
make letters equal to a list of "a", "b"
say join letters
make found equal to contains s and "Hello"
say found
say size of s
say sort xs
say first of xs
say xs at 0
"#,
    );
}

#[test]
fn math_builtins_compile() {
    assert_compiles(
        r#"
use math
say square root of 16
say floor 2.9
say bigger of 3 and 7
say smaller of 3 and 7
"#,
    );
}

#[test]
fn conversions_random_and_text_formatting_compile() {
    assert_compiles(
        r#"
make n equal to text from 42
attempt number from "17" if it fails then
    say problem
otherwise
    say result
attempt decimal from "2.5" if it fails then
    say problem
otherwise
    say result
make r equal to random from 1 to 6
say "n={n} r={r} sum={2 plus 3}"
say ask "name? "
"#,
    );
}

#[test]
fn lists_maps_and_pairs_compile_through_every_operation() {
    assert_compiles(
        r#"
make changing xs equal to a list of 1, 2, 3
set xs at 1 to 20
make changing m equal to a map from "a" to 1, "b" to 2
set m at "c" to 3
say m at "a"
make p equal to a pair of 4 and "x"
repeat for each entry in m
    match entry
        when a pair of k and v
            say "{k}={v}"
say "size {size of xs}"
"#,
    );
}

#[test]
fn structures_kinds_and_exhaustive_match_compile() {
    assert_compiles(
        r#"
structure player
    has name of type text
    has score of type number

kind shape
    is a circle with radius of type number
    is a blank

function describe
    takes shape called s
    returns text
    match s
        when a circle with radius r
            gives back "circle {r}"
        when blank
            gives back "empty"

make changing p equal to a player with name "bo" and score 1
increase score of p by 4
say name of p
say describe (a circle with radius 3)
say describe (a blank)
"#,
    );
}

#[test]
fn classes_interfaces_inheritance_constructors_and_deinit_compile() {
    assert_compiles(
        r#"
interface printable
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

class loud counter extends counter does printable
    before last reference disappears
        say "bye"

function print twice
    takes anything that does printable called item
    show of item

make c equal to a new loud counter with start 3
bump c
print twice c
"#,
    );
}

#[test]
fn shared_guarded_fields_and_class_methods_compile() {
    assert_compiles(
        r#"
class tally
    has shared count of type number guarded by a lock
    can add one
        increase count of myself by 1
    can total
        returns a number
        gives back count of myself

make t equal to a new tally with count 0
add one of t
say total of t
"#,
    );
}

#[test]
fn closures_lambdas_and_combinators_compile() {
    assert_compiles(
        r#"
function double
    takes number called n
    returns a number
    gives back n times 2

make xs equal to a list of 1, 2, 3
make f equal to taking n giving back n plus 1
say f of 4
make mapped equal to map xs using double
make blocked equal to a function taking n
    gives back n times n
make squared equal to map xs using blocked
make kept equal to keep xs where it is greater than 1
make total equal to combine xs with start 0 using start plus it
say mapped
say squared
say kept
say total
"#,
    );
}

#[test]
fn failures_attempts_and_checks_compile() {
    assert_compiles(
        r#"
function half
    takes number called n
    returns a decimal
    can fail
    if n is equal to 0
        fail with "cannot halve zero"
    gives back n divided by 2

attempt half 4 if it fails then
    say problem
otherwise
    say result
attempt half 0 as oops
    say oops
otherwise
    say result

test "checks"
    check that 2 plus 2 is equal to 4
    try many random n from 1 to 5
        check that n is at least 1
"#,
    );
}

#[test]
fn tasks_channels_and_waits_compile() {
    assert_compiles(
        r#"
make jobs equal to a channel of number
make results equal to a channel of number
start a task
    make job equal to receive from jobs
    make doubled equal to job times 2
    send doubled to results
start a task keep going
    say "ignored failure"
send 21 to jobs
wait for all tasks
say receive from results
"#,
    );
}

#[test]
fn files_json_and_network_operations_compile() {
    assert_compiles(
        r#"
use files
use json
attempt write file "hello" at "notes.txt" if it fails then
    say problem
otherwise
    say result
attempt open file at "notes.txt" if it fails then
    say problem
otherwise
    say result
attempt append file "!" at "notes.txt" if it fails then
    say problem
otherwise
    say result
make e equal to file exists at "notes.txt"
attempt file size at "notes.txt" if it fails then
    say problem
otherwise
    say result
attempt delete file at "notes.txt" if it fails then
    say problem
otherwise
    say result
say e
make record equal to a map from "name" to "Ada"
say json text from record
attempt json from "[1, 2]" if it fails then
    say problem
otherwise
    say result
"#,
    );

    assert_compiles(
        r#"
attempt open listener at 8093 if it fails then
    say problem
otherwise
    make listener equal to result
    attempt expect connection from listener if it fails then
        say problem
    otherwise
        make connection equal to result
        attempt take from connection if it fails then
            say problem
        otherwise
            make asked equal to result
        attempt put "hello" at connection if it fails then
            say problem
        otherwise
            make sent equal to result
        make p equal to port of listener
        close connection
        say p
    close listener
attempt open connection at 8093 to "localhost" if it fails then
    say problem
otherwise
    make conn equal to result
    close conn
"#,
    );
}

#[test]
fn ownership_and_unsafe_regions_compile() {
    assert_compiles(
        r#"
function measure
    takes an owned text called s
    returns a number
    within owning
        gives back size of s

function peek
    takes a borrowed text called s
    returns a number
    within owning
        gives back size of s

within owning
    say measure "hello"
    say peek "world"

unsafe because exercising the transparent unsafe region
    say "done"
"#,
    );
}

#[test]
fn foreign_scalar_call_compiles_and_declares_the_c_symbol() {
    let src = r#"
from the C library "libc"
    function absolute
        is called "labs"
        takes a C number called n
        returns a C number

unsafe because calling libc for the absolute value
    say absolute 0 - 42
"#;
    assert_compiles(src);
    let object = compile_object(src, false);
    assert!(contains_bytes(&object, b"labs"), "the C symbol is imported from the object");
}

#[test]
fn exported_functions_emit_wrappers_and_library_init() {
    let src = r#"
export function twice
    takes a C number called n
    returns a C number
    gives back doubled n

function doubled
    takes a number called n
    returns a number
    gives back n times 2

say twice 21
"#;
    assert_compiles(src);
    let object = compile_object(src, false);
    assert!(contains_bytes(&object, b"lagom_c_export_0"), "export wrapper symbol present");
    assert!(contains_bytes(&object, b"lagom_library_init"), "library init symbol present");
    assert!(contains_bytes(&object, b"lagom_main"), "entry symbol present");
    assert!(contains_bytes(&object, b"rt_register_struct") || contains_bytes(&object, b"rt_init_once"));
}

#[test]
fn test_blocks_are_excluded_from_release_objects_identically() {
    let plain = compile_object(
        "function double\n    takes number called n\n    returns a number\n    gives back n times 2\n",
        false,
    );
    let tested = compile_object(
        r#"function double
    takes number called n
    returns a number
    gives back n times 2

test "doubling"
    check that double 2 is equal to 4
"#,
        false,
    );
    assert_eq!(plain, tested, "test blocks contribute nothing to the native object");
}

#[test]
fn dev_object_embeds_source_marker_and_release_object_does_not() {
    let marker = "UNIQUE_DEV_SOURCE_MARKER_7Q9";
    let src = format!("say \"hello\"\n# {marker}\n");
    let dev = compile_object(&src, true);
    let release = compile_object(&src, false);
    assert!(contains_bytes(&dev, marker.as_bytes()), "dev embeds source for failure reports");
    assert!(!contains_bytes(&release, marker.as_bytes()), "release never embeds source");
    assert_ne!(dev, release, "dev and release objects differ");
}

#[test]
fn compilation_is_deterministic_for_the_same_input() {
    let src = r#"
make xs equal to a list of 1, 2, 3
make doubled equal to map xs using taking n giving back n times 2
say doubled
if 1 is less than 2 and true
    say "yes"
"#;
    assert_eq!(compile_object(src, true), compile_object(src, true));
    assert_eq!(compile_object(src, false), compile_object(src, false));
}

#[test]
fn dev_and_release_objects_both_compile_with_and_without_pdb_flag() {
    let src = "say \"hello\"\n";
    for dev in [true, false] {
        let lir = lower(src, dev);
        let with_pdb = compile(&lir, src, dev, false, None).expect("no_pdb=false");
        let without_pdb = compile(&lir, src, dev, true, None).expect("no_pdb=true");
        assert!(!with_pdb.is_empty());
        assert!(!without_pdb.is_empty());
    }
}

#[test]
fn invalid_target_triple_is_an_error() {
    let src = "say \"x\"\n";
    let lir = lower(src, true);
    let err = compile(&lir, src, true, true, Some("not a target triple")).expect_err("bad triple");
    assert!(err.contains("is not a target triple"), "{err}");
}

#[test]
fn aarch64_windows_target_is_refused_with_reason() {
    let src = "say \"x\"\n";
    let lir = lower(src, true);
    let err = compile(&lir, src, true, true, Some("aarch64-pc-windows-msvc"))
        .expect_err("aarch64 Windows is excluded");
    assert!(err.contains("AArch64 Windows COFF"), "{err}");
    assert!(err.contains("excluded from the matrix"), "{err}");
}

#[test]
fn cross_compilation_succeeds_for_each_supported_architecture() {
    let src = "say \"cross\"\n";
    let lir = lower(src, false);
    for triple in [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
    ] {
        let object = compile(&lir, src, false, true, Some(triple))
            .unwrap_or_else(|e| panic!("compile for {triple} failed: {e}"));
        assert!(!object.is_empty(), "object for {triple} must not be empty");
    }
}

#[test]
fn library_without_main_still_emits_lagom_main() {
    let src = "function helper\n    takes number called n\n    returns a number\n    gives back n plus 1\n";
    let object = compile_object(src, false);
    assert!(contains_bytes(&object, b"lagom_main"));
    assert!(contains_bytes(&object, b"lagom_fn_helper"));
}

#[test]
fn all_three_loop_forms_and_early_exits_compile() {
    assert_compiles(
        r#"
repeat 3 times using i
    if i is equal to 1
        next
    say i

make changing n equal to 3
repeat while n is greater than 0
    decrease n by 1
    if n is equal to 0
        stop

make words equal to a list of "a", "b"
repeat for each word in words
    say word
"#,
    );
}

#[test]
fn generic_iterable_protocol_compiles_with_dispatch_table() {
    assert_compiles(
        r#"
class count down does iterable
    has left of type number
    can give next
        returns a number or nothing
        if (left of myself) is equal to 0
            gives back nothing
        set left of myself to (left of myself) - 1
        gives back (left of myself) + 1

make walk equal to a new count down with left 3
repeat for each turn in walk
    say turn
"#,
    );
}
