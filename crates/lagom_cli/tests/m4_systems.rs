// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! M4 systems surface through the real CLI: raw memory, arenas, atomics, C
//! structures/layouts, text module operations, backend parity, and diagnostics.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn lagom(args: &[&str]) -> (i32, String) {
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe).args(args).output().expect("run lagom");
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .replace("\r\n", "\n"),
    )
}

fn write(src: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!(
        "lagom_m4_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

/// Run on the native backend and the interpreter; both must exit 0 with equal output.
fn run_both(src: &str) -> String {
    let path = write(src);
    let p = path.to_str().unwrap();
    let (native_code, native) = lagom(&["run", p]);
    let (interp_code, interp) = lagom(&["run", "--trace", p]);
    let _ = fs::remove_file(&path);
    assert_eq!(native_code, 0, "native failed:\n{native}");
    assert_eq!(interp_code, 0, "interpreter failed:\n{interp}");
    // `--trace` appends the LOM timeline after the program's own output.
    let program_output = interp
        .split_once("\n---- trace ----\n")
        .map(|(before, _)| before.to_string())
        .unwrap_or_else(|| interp.clone());
    assert_eq!(native, program_output, "backends must agree");
    program_output
}

/// Run a program that must trap on both backends with the same line and message.
fn trap_both(src: &str, expected: &str) {
    let path = write(src);
    let p = path.to_str().unwrap();
    let (native_code, native) = lagom(&["run", p]);
    let (interp_code, interp) = lagom(&["run", "--trace", p]);
    let _ = fs::remove_file(&path);
    assert_eq!(native_code, 101, "native must trap:\n{native}");
    assert_eq!(interp_code, 101, "interpreter must trap:\n{interp}");
    let trap_line = |text: &str| {
        text.lines()
            .find(|line| line.starts_with("panicked on line "))
            .map(str::to_string)
    };
    let native_trap =
        trap_line(&native).unwrap_or_else(|| panic!("no native trap line:\n{native}"));
    let interp_trap =
        trap_line(&interp).unwrap_or_else(|| panic!("no interpreter trap line:\n{interp}"));
    assert_eq!(native_trap, interp_trap, "backends must report the same trap");
    assert!(
        native_trap.contains(expected),
        "expected {expected:?} in: {native_trap}"
    );
    let report_body = |text: &str| {
        let at = text
            .find("— what happened —")
            .unwrap_or_else(|| panic!("no failure report body:\n{text}"));
        text[at..].trim_end().to_string()
    };
    assert_eq!(
        report_body(&native),
        report_body(&interp),
        "backends must render the same trap report"
    );
}

#[test]
fn arenas_raw_memory_and_atomics_match_both_backends() {
    let src = "\
within arena scratch
    make points equal to a list of 1, 2, 3
    say first of points
    unsafe because allocating inside an arena
        make buffer equal to allocate 4 bytes
        store 65 at buffer
        say load byte from buffer
        free all at scratch

unsafe because testing raw memory
    make buffer equal to allocate 8 bytes
    deallocate buffer
    make q equal to a raw pointer to number with size 8
    store 258 at q
    make r equal to reinterpret q as a raw pointer to byte
    say load byte from r
    deallocate q

unsafe because testing atomics
    make count equal to an atomic number
    increase atomic count by 2 with relaxed ordering
    increase atomic count by 3 with seq cst ordering
    make current equal to load count with acquire ordering
    say current
    compare and exchange count from 5 to 10 with acquire release ordering
    make after equal to load count with relaxed ordering
    say after
    make flag equal to an atomic boolean
    store true at flag with release ordering
    make on equal to load flag with acquire ordering
    say on
";
    let out = run_both(src);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.first().copied(), Some("1"), "{out}");
    assert_eq!(lines.get(1).copied(), Some("65"), "{out}");
    assert_eq!(lines.get(2).copied(), Some("2"), "{out}");
    assert_eq!(lines.get(3).copied(), Some("5"), "{out}");
    assert_eq!(lines.get(4).copied(), Some("10"), "{out}");
    assert_eq!(lines.get(5).copied(), Some("true"), "{out}");
}

#[test]
fn raw_memory_traps_match_on_both_backends() {
    let cases: &[(&str, &str)] = &[
        (
            "unsafe because testing a double free\n    make p equal to allocate 4 bytes\n    deallocate p\n    deallocate p\n",
            "`deallocate` was given a pointer that was already freed.",
        ),
        (
            "unsafe because testing a stale pointer\n    make p equal to allocate 4 bytes\n    deallocate p\n    say load byte from p\n",
            "`load byte` used a raw pointer whose allocation is no longer live (it was freed or its arena ended).",
        ),
        (
            "unsafe because testing a stale pointer\n    make p equal to a raw pointer to number with size 8\n    deallocate p\n    store 5 at p\n",
            "this store used a raw pointer whose allocation is no longer live (it was freed or its arena ended).",
        ),
        (
            "unsafe because testing an ended arena\n    make changing saved equal to a raw pointer to byte with size 4\n    within arena scratch\n        make p equal to allocate 4 bytes\n        set saved to p\n        store 7 at p\n    say load byte from saved\n",
            "whose allocation is no longer live (it was freed or its arena ended).",
        ),
        (
            "unsafe because testing out of bounds store\n    make p equal to a raw pointer to number with size 4\n    store 258 at p\n",
            "a raw store goes past the end of its allocation.",
        ),
        (
            "unsafe because testing byte range\n    make p equal to allocate 2 bytes\n    store 300 at p\n",
            "a byte store needs a value from 0 to 255, got 300.",
        ),
        (
            "unsafe because testing zero-length load\n    make p equal to allocate 0 bytes\n    say load byte from p\n",
            "`load byte` read past the end of a zero-length allocation.",
        ),
        (
            "unsafe because testing negative sizes\n    make size equal to 0 minus 1\n    make p equal to allocate size bytes\n",
            "raw allocation needs 0 or more bytes, got -1.",
        ),
        (
            "unsafe because testing oversized allocation\n    make size equal to 268435457\n    make p equal to allocate size bytes\n",
            "raw allocation of 268435457 bytes is larger than the 256 MiB limit.",
        ),
    ];
    for (src, expected) in cases {
        trap_both(src, expected);
    }
}

#[test]
fn c_structures_layouts_and_format_round_trip() {
    let src = "\
C structure packet header
    has magic of type unsigned 16 bit number
    has length of type unsigned 16 bit number

C structure vector
    has x of type a 32 bit decimal
    has y of type a 32 bit decimal
    is aligned to 16 bytes

C structure packed header
    has tag of type unsigned 8 bit number
    has count of type unsigned 32 bit number
    is packed to 1 byte

unsafe because testing C structure layout
    make h equal to a packet header with magic 1 and length 2
    say magic of h
    say size of h
    make v equal to a vector with x 1.0 and y 2.0
    say size of v
    make p equal to a packed header with tag 1 and count 2
    say size of p
";
    let out = run_both(src);
    assert_eq!(out.trim().lines().collect::<Vec<_>>(), vec!["1", "4", "16", "5"]);

    let path = write(src);
    let p = path.to_str().unwrap();
    let (fmt_code, formatted) = lagom(&["fmt", p]);
    assert_eq!(fmt_code, 0, "{formatted}");
    assert!(formatted.contains("C structure packet header"), "{formatted}");
    assert!(formatted.contains("is aligned to 16 bytes"), "{formatted}");
    assert!(formatted.contains("is packed to 1 byte"), "{formatted}");
    fs::write(&path, &formatted).expect("write formatted");
    let (fmt2_code, formatted2) = lagom(&["fmt", p]);
    let (check_code, checked) = lagom(&["check", p]);
    let _ = fs::remove_file(&path);
    assert_eq!(fmt2_code, 0, "{formatted2}");
    assert_eq!(check_code, 0, "{checked}");
    assert_eq!(formatted, formatted2, "fmt must be idempotent");
}

#[test]
fn text_module_operations_and_the_use_gate() {
    let src = "\
use text

say starts with \"hello\" and \"he\"
say ends with \"hello\" and \"lo\"
say replace \"hello\" and \"l\" and \"x\"
";
    let out = run_both(src);
    assert_eq!(out.trim().lines().collect::<Vec<_>>(), vec!["true", "true", "hexxo"]);

    let missing = write("say starts with \"hello\" and \"he\"\n");
    let (code, text) = lagom(&["check", "--json", missing.to_str().unwrap()]);
    let _ = fs::remove_file(&missing);
    assert_eq!(code, 1, "text module operations need `use text`:\n{text}");
    assert!(text.contains("E0353"), "{text}");
}

#[test]
fn m4_expert_rules_emit_explained_codes() {
    let cases: &[(&str, &str)] = &[
        (
            "unsafe because testing arena rules\n    free all at arena\n",
            "E0435",
        ),
        ("make p equal to allocate 8 bytes\n", "E0430"),
        ("make c equal to an atomic number\n", "E0431"),
        (
            "C structure tiny\n    has x of type unsigned 8 bit number\nmake t equal to a tiny with x 1\n",
            "E0432",
        ),
        (
            "C structure bad\n    has x of type number\n",
            "E0433",
        ),
        (
            "C structure tiny\n    has x of type unsigned 8 bit number\nunsafe because testing range\n    make t equal to a tiny with x 300\n",
            "E0434",
        ),
        (
            "structure plain\n    has x of type number\nexport function f\n    takes plain called p\n    returns a C number\n    gives back 1\n",
            "E0416",
        ),
    ];
    for (src, code) in cases {
        let path = write(src);
        let (rc, text) = lagom(&["check", "--json", path.to_str().unwrap()]);
        let _ = fs::remove_file(&path);
        assert_eq!(rc, 1, "program must fail check:\n{src}\n{text}");
        assert!(text.contains(&format!("\"{code}\"")), "expected {code} for:\n{src}\n{text}");
    }
    for code in ["E0430", "E0431", "E0432", "E0433", "E0434", "E0435"] {
        let (rc, page) = lagom(&["explain", code]);
        assert_eq!(rc, 0, "missing explain page for {code}:\n{page}");
        assert!(page.contains(code), "{page}");
    }
}
