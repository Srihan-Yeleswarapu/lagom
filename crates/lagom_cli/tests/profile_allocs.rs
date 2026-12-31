// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! M4 allocation profiler: `lagom profile` counts value constructions per kind and function.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn profile(src: &str) -> String {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!(
        "lagom_alloc_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write profile program");
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe)
        .arg("profile")
        .arg(&path)
        .output()
        .expect("run lagom profile");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .replace("\r\n", "\n");
    let _ = fs::remove_file(&path);
    text
}

fn alloc_block(text: &str) -> &str {
    text.split_once("allocations (")
        .map(|(_, rest)| rest)
        .unwrap_or_else(|| panic!("no allocations block in:\n{text}"))
}

#[test]
fn empty_allocation_profile_is_stated_not_hidden() {
    let text = profile("say 1\n");
    assert!(
        text.contains("allocations: none recorded"),
        "a straight-line scalar script must say it allocated nothing:\n{text}"
    );
}

#[test]
fn allocations_are_counted_by_kind() {
    let src = "\
structure point
    has x of type number
    has y of type number

class counter
    has count of type number

make xs equal to a list of 1, 2
make m equal to a map from \"a\" to 1
make p equal to a pair of 3 and 4
make pt equal to a point with x 1 and y 2
make c equal to a new counter with count 0
make inc equal to a function taking n
    gives back n plus 1
make ch equal to a channel of number
make words equal to split \"a b\" and \" \"
say xs
say words
";
    let text = profile(src);
    let block = alloc_block(&text);
    for kind in ["text", "list", "map", "pair", "structure", "object", "closure", "channel"] {
        assert!(
            block.lines().any(|line| line.trim_start().starts_with(kind)),
            "missing `{kind}` row in:\n{text}"
        );
    }
    let row_count = |kind: &str| {
        block
            .lines()
            .find(|l| l.trim_start().starts_with(kind))
            .unwrap_or_else(|| panic!("missing {kind} row:\n{text}"))
    };
    assert!(row_count("list").trim_end().ends_with('2'), "list row:\n{text}");
    assert!(
        row_count("text").trim_end().ends_with('2'),
        "split constructs two text values:\n{text}"
    );
    for (kind, count) in [("object", "1"), ("closure", "1"), ("channel", "1")] {
        let row = block
            .lines()
            .find(|l| l.trim_start().starts_with(kind))
            .unwrap_or_else(|| panic!("missing {kind} row:\n{text}"));
        assert!(row.trim_end().ends_with(count), "{kind} row: {row:?}\n{text}");
    }
    assert!(block.contains("allocations by function"), "{text}");
}

#[test]
fn allocations_are_attributed_to_the_executing_function() {
    let src = "\
function build list
    takes number called n
    returns a list of number
    make xs equal to a list of n, n
    gives back xs

function helper
    gives back build list 3

say helper
";
    let text = profile(src);
    let block = alloc_block(&text);
    let row = block
        .lines()
        .find(|l| l.contains("[build list]"))
        .unwrap_or_else(|| panic!("no build list row:\n{text}"));
    assert!(row.contains("list 1"), "row must show the list kind: {row}\n{text}");
    assert!(
        !block.lines().any(|l| l.contains("[main]")),
        "main allocated nothing in this program:\n{text}"
    );
    assert!(
        !block.lines().any(|l| l.contains("[helper]")),
        "helper allocated nothing itself:\n{text}"
    );
}

#[test]
fn allocations_in_tasks_use_the_friendly_owner_label() {
    let src = "\
start a task
    make xs equal to a list of 1
    say xs
wait for all tasks
";
    let text = profile(src);
    let block = alloc_block(&text);
    assert!(
        block.contains("a lambda in `main`") && block.contains("[%lambda mains"),
        "synthetic task row must be relabeled with its internal name kept:\n{text}"
    );
    assert!(block.contains("list 1"), "{text}");
}

#[test]
fn every_typed_value_kind_in_a_function_counts_once() {
    let src = "\
structure box
    has left of type number
    has right of type number

class node
    has value of type number

function build all
    returns number
    make b equal to a box with left 1 and right 2
    make c equal to a new node with value 3
    make xs equal to a list of 1
    make m equal to a map from \"k\" to 1
    make p equal to a pair of 1 and 2
    make ch equal to a channel of number
    make n equal to 1
    make t equal to \"a{n}b\"
    gives back size of xs
";
    let src = format!("{src}\nsay (build all)\n");
    let text = profile(&src);
    let block = alloc_block(&text);
    let row = block
        .lines()
        .find(|l| l.contains("[build all]"))
        .unwrap_or_else(|| panic!("no build all row:\n{text}"));
    for kind in [
        "text 1",
        "list 1",
        "map 1",
        "pair 1",
        "structure 1",
        "object 1",
        "channel 1",
    ] {
        assert!(row.contains(kind), "missing `{kind}` in {row}\n{text}");
    }
    let total_row = block
        .lines()
        .find(|l| l.trim_start().starts_with("text"))
        .unwrap();
    assert!(total_row.trim_end().ends_with('1'), "text total row: {total_row:?}");
}

#[test]
fn split_json_and_derived_texts_count_every_value_construction() {
    let src = "\
use json

make parts equal to split \"aa bb cc\" and \" \"
make record equal to a map from \"name\" to \"Ada\"
make encoded equal to json text from record
attempt json from encoded if it fails then
    say \"bad\"
otherwise
    say size of result
attempt json from \"[true, null]\" if it fails then
    say \"bad\"
otherwise
    say size of result
make joined equal to \"left\" plus \"-\" plus \"right\"
make word equal to \"abc\"
make letter equal to word at 0
say parts
say joined
say letter
";
    let text = profile(src);
    let block = alloc_block(&text);
    let row = |kind: &str| {
        block
            .lines()
            .find(|l| l.trim_start().starts_with(kind))
            .unwrap_or_else(|| panic!("missing {kind} row:\n{text}"))
    };
    // split: 3 texts + 1 list; record map: 1 map; `json text from`: 1 text;
    // parsed object: 2 texts (key and value) + 1 map; parsed array: 1 list;
    // concatenation: 2 texts; text indexing: 1 text.
    assert!(row("text").trim_end().ends_with("9"), "text row:\n{text}");
    assert!(row("list").trim_end().ends_with("2"), "list row:\n{text}");
    assert!(row("map").trim_end().ends_with("2"), "map row:\n{text}");
    assert!(block.contains("13 total"), "total must include every kind:\n{text}");
}
