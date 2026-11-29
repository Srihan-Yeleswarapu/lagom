// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The M4 database feasibility spike: `validation/database.lagom` loads a
//! tab-separated store, applies a script, and writes the store back. The
//! test runs it through both backends and checks the persisted bytes.
//!
//! This also pins map iteration: before the `MapEntryAt` instruction,
//! `for each` over a map read the loop counter as a key and produced
//! `nothing`, so the list command crashed on its pair destructure.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp(suffix: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "lagom_database_{}_{}_{suffix}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn program() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../validation/database.lagom")
}

const SCRIPT: &str = "list\nget ana\nget zed\nset ana 99\nset cy 30\nset \"ana maria\" \"likes tea\"\nget \"ana maria\"\ndelete bo\ndelete zed\nget bo\nlist\n";

fn run(trace: bool) -> (i32, String, String) {
    run_with(SCRIPT, trace)
}

fn run_with(script: &str, trace: bool) -> (i32, String, String) {
    run_with_store("ana\t11\nbo\t12\n", script, trace)
}

fn run_with_store(store: &str, script: &str, trace: bool) -> (i32, String, String) {
    let dir = temp(if trace { "trace" } else { "native" });
    fs::write(dir.join("database_store.txt"), store).unwrap();
    fs::write(dir.join("database_script.txt"), script).unwrap();
    let exe = env!("CARGO_BIN_EXE_lagom");
    let mut cmd = Command::new(exe);
    cmd.arg("run").arg(program());
    if trace {
        cmd.arg("--trace");
    }
    let out = cmd.current_dir(&dir).output().expect("run database");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .replace("\r\n", "\n");
    let saved = fs::read_to_string(dir.join("database_store.txt")).unwrap_or_default();
    let _ = fs::remove_dir_all(&dir);
    (out.status.code().unwrap_or(-1), text, saved)
}

const OUTPUT: &str = "\
loaded 2 rows
rows:
  ana=11
  bo=12
ana=11
missing: zed
set ana
set cy
set ana maria
ana maria=likes tea
deleted bo
missing: zed
missing: bo
rows:
  ana=99
  cy=30
  ana maria=likes tea
saved
";

#[test]
fn database_native_persists_and_iterates_maps() {
    let (code, text, saved) = run(false);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text, OUTPUT);
    assert_eq!(saved, "ana\t99\ncy\t30\nana maria\tlikes tea");
}

#[test]
fn database_rolls_back_the_whole_script_on_an_unknown_command() {
    let (code, text, saved) = run_with("set temp 1\nnonsense\n", false);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("unknown command: nonsense"), "{text}");
    assert!(text.contains("rolled back"), "{text}");
    assert!(!text.contains("saved"), "{text}");
    assert_eq!(saved, "ana\t11\nbo\t12\n");
}

#[test]
fn database_counts_and_clears_rows() {
    let (code, text, saved) = run_with("count\nclear\ncount\n", false);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text, "loaded 2 rows\ncount: 2\ncleared\ncount: 0\nsaved\n");
    assert_eq!(saved, "");
}

#[test]
fn database_stores_and_reloads_an_empty_value() {
    let expected = "loaded 2 rows\nset empty\nempty=\nrows:\n  ana=11\n  bo=12\n  empty=\nsaved\n";
    let stored = "ana\t11\nbo\t12\nempty\t";
    for trace in [false, true] {
        let (code, text, saved) = run_with("set empty \"\"\nget empty\nlist\n", trace);
        assert_eq!(code, 0, "{text}");
        let visible = text.split("---- trace ----").next().unwrap().trim_end();
        assert_eq!(visible, expected.trim_end(), "trace={trace}");
        assert_eq!(saved, stored, "trace={trace}");

        let (code, text, saved) = run_with_store(&saved, "get empty\n", trace);
        assert_eq!(code, 0, "{text}");
        let visible = text.split("---- trace ----").next().unwrap().trim_end();
        assert_eq!(visible, "loaded 3 rows\nempty=\nsaved", "trace={trace}");
        assert_eq!(saved, stored, "trace={trace}");
    }
}

#[test]
fn database_rejects_an_empty_key() {
    for trace in [false, true] {
        let (code, text, saved) = run_with("set \"\" 5\n", trace);
        assert_eq!(code, 0, "{text}");
        let visible = text.split("---- trace ----").next().unwrap().trim_end();
        assert_eq!(
            visible,
            "loaded 2 rows\nempty keys are not allowed\nrolled back",
            "trace={trace}"
        );
        // A broken run never writes, so the fixture's trailing newline stays.
        assert_eq!(saved, "ana\t11\nbo\t12\n", "trace={trace}");
    }
}

#[test]
fn database_rejects_an_empty_key_on_reads_and_deletes() {
    for trace in [false, true] {
        let (code, text, saved) = run_with("get \"\"\ndelete \"\"\ncount\n", trace);
        assert_eq!(code, 0, "{text}");
        let visible = text.split("---- trace ----").next().unwrap().trim_end();
        assert_eq!(
            visible,
            "loaded 2 rows\nempty keys are not allowed\nempty keys are not allowed\ncount: 2\nsaved",
            "trace={trace}"
        );
        assert_eq!(saved, "ana\t11\nbo\t12", "trace={trace}");
    }
}

#[test]
fn database_accepts_crlf_inputs() {
    let expected = "loaded 2 rows\nana=11\nset note\nrows:\n  ana=11\n  bo=12\n  note=5\nsaved\n";
    for trace in [false, true] {
        let (code, text, saved) = run_with_store(
            "ana\t11\r\nbo\t12\r\n",
            "get ana\r\nset note 5\r\nlist\r\n",
            trace,
        );
        assert_eq!(code, 0, "{text}");
        let visible = text.split("---- trace ----").next().unwrap().trim_end();
        assert_eq!(visible, expected.trim_end(), "trace={trace}");
        assert_eq!(saved, "ana\t11\nbo\t12\nnote\t5", "trace={trace}");
    }
}

#[test]
fn database_rejects_an_unterminated_quote() {
    for trace in [false, true] {
        let (code, text, saved) = run_with("set note \"unterminated\n", trace);
        assert_eq!(code, 0, "{text}");
        let visible = text.split("---- trace ----").next().unwrap().trim_end();
        assert_eq!(
            visible,
            "loaded 2 rows\nunterminated quote\nrolled back",
            "trace={trace}"
        );
        assert_eq!(saved, "ana\t11\nbo\t12\n", "trace={trace}");
    }
}

#[test]
fn database_accepts_escaped_quotes_in_values() {
    for trace in [false, true] {
        let (code, text, saved) = run_with("set quote \"say \\\"hi\\\"\"\n", trace);
        assert_eq!(code, 0, "{text}");
        let visible = text.split("---- trace ----").next().unwrap().trim_end();
        assert_eq!(visible, "loaded 2 rows\nset quote\nsaved", "trace={trace}");
        assert_eq!(
            saved,
            "ana\t11\nbo\t12\nquote\tsay \"hi\"",
            "trace={trace}"
        );
    }
}

#[test]
fn database_round_trips_tabs_and_newlines() {
    let script = "set note \"line1\\nline2\"\nset \"tab\\tkey\" 5\nget note\nget \"tab\\tkey\"\n";
    let (code, text, saved) = run_with(script, false);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("note=line1\nline2"), "{text}");
    assert!(text.contains("tab\tkey=5"), "{text}");
    assert_eq!(
        saved,
        "ana\t11\nbo\t12\nnote\tline1\\nline2\ntab\\tkey\t5"
    );
}

#[test]
fn database_transactions_roll_back_and_commit() {
    let check = |script: &str, expected: &str, expected_saved: &str| {
        for trace in [false, true] {
            let (code, text, saved) = run_with(script, trace);
            assert_eq!(code, 0, "{text}");
            let visible = text.split("---- trace ----").next().unwrap().trim_end();
            assert_eq!(visible, expected.trim_end(), "trace={trace}");
            assert_eq!(saved, expected_saved, "trace={trace}");
        }
    };

    check(
        "begin\nset temp 1\nrollback\ncount\n",
        "loaded 2 rows\nbegan\nset temp\nrolled back\ncount: 2\nsaved\n",
        "ana\t11\nbo\t12",
    );
    check(
        "begin\nset temp 1\ncommit\ncount\n",
        "loaded 2 rows\nbegan\nset temp\ncommitted\ncount: 3\nsaved\n",
        "ana\t11\nbo\t12\ntemp\t1",
    );
    check(
        "begin\nset temp 1\n",
        "loaded 2 rows\nbegan\nset temp\nunclosed transaction rolled back\nsaved\n",
        "ana\t11\nbo\t12",
    );
}

#[test]
fn database_interpreter_matches_native() {
    let (code, text, saved) = run(true);
    assert_eq!(code, 0, "{text}");
    // `--trace` appends the LOM timeline after the program's own output.
    let visible = text.split("---- trace ----").next().unwrap().trim_end();
    assert_eq!(visible, OUTPUT.trim_end());
    assert_eq!(saved, "ana\t99\ncy\t30\nana maria\tlikes tea");
}
