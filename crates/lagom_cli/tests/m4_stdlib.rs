// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! M4 stdlib batteries through the real CLI: csv, environment, time, testing, and errors.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn write(src: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!(
        "lagom_m4_stdlib_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

fn run_once(args: &[&str], envs: &[(&str, &str)]) -> (i32, String) {
    let exe = env!("CARGO_BIN_EXE_lagom");
    let mut cmd = Command::new(exe);
    cmd.args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let out = cmd.output().expect("run lagom");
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

/// Run on native and interpreter with the same environment; outputs must match.
fn run_both(src: &str, envs: &[(&str, &str)]) -> String {
    let path = write(src);
    let p = path.to_str().unwrap();
    let (native_code, native) = run_once(&["run", p], envs);
    let (interp_code, interp) = run_once(&["run", "--trace", p], envs);
    let _ = fs::remove_file(&path);
    assert_eq!(native_code, 0, "native failed:\n{native}");
    assert_eq!(interp_code, 0, "interpreter failed:\n{interp}");
    let program_output = interp
        .split_once("\n---- trace ----\n")
        .map(|(before, _)| before.to_string())
        .unwrap_or_else(|| interp.clone());
    assert_eq!(native, program_output, "backends must agree");
    program_output
}

#[test]
fn csv_battery_parses_formats_fails_and_round_trips_on_both_backends() {
    let src = "\
use csv

attempt parse csv \"name,note\\r\\nAda,\\\"hello, world\\\"\\r\\n\\\"multi\\nline\\\",\\\"say \\\"\\\"hi\\\"\\\"\\\"\\r\\n\" if it fails then
    say \"bad\"
otherwise
    make rows equal to result
    say size of rows
    repeat for each row in rows
        say size of row
        repeat for each cell in row
            say \"[{cell}]\"
    say csv text from rows

attempt parse csv \"\\\"open\" if it fails then
    say problem
otherwise
    say \"unexpected\"

attempt parse csv \"a,b\\\"c\" if it fails then
    say problem
otherwise
    say \"unexpected\"

attempt parse csv \"\\\"a\\\"b,c\" if it fails then
    say problem
otherwise
    say \"unexpected\"

attempt parse csv \"\\\"one\\rone\\\"oops\" if it fails then
    say problem
otherwise
    say \"unexpected\"

attempt parse csv \"\" if it fails then
    say \"bad\"
otherwise
    say size of result
";
    let out = run_both(src, &[]);
    assert_eq!(
        out,
        "3\n\
         2\n\
         [name]\n\
         [note]\n\
         2\n\
         [Ada]\n\
         [hello, world]\n\
         2\n\
         [multi\nline]\n\
         [say \"hi\"]\n\
         name,note\n\
         Ada,\"hello, world\"\n\
         \"multi\nline\",\"say \"\"hi\"\"\"\n\
         \n\
         this text is not valid CSV: unterminated quoted field starting on line 1\n\
         this text is not valid CSV: a quote can only start a quoted field on line 1\n\
         this text is not valid CSV: unexpected text after a closing quote on line 1\n\
         this text is not valid CSV: unexpected text after a closing quote on line 2\n\
         0\n"
    );
}

#[test]
fn environment_and_time_batteries_agree_on_both_backends() {
    let src = "\
use environment
use time

make probe equal to environment variable \"LAGOM_M4_PROBE\"
match probe
    when nothing
        say \"missing\"
    when something with value found
        say \"got {found}\"

make absent equal to environment variable \"LAGOM_M4_DEFINITELY_ABSENT\"
match absent
    when nothing
        say \"missing\"
    when something with value found
        say \"got {found}\"

make vars equal to environment variables
make listed equal to vars at \"LAGOM_M4_PROBE\"
if listed is equal to \"present\"
    say \"listed present\"
otherwise
    say \"not listed\"

make changing now equal to current time
make changing m1 equal to monotonic time
make changing m2 equal to monotonic time
say (now is greater than 1700000000000)
say (m2 is at least m1)
say utc time from 0
say utc time from 1767225600000
say utc time from 1709164800000
say utc time from -1
";
    let out = run_both(src, &[("LAGOM_M4_PROBE", "present")]);
    assert_eq!(
        out,
        "got present\n\
         missing\n\
         listed present\n\
         true\n\
         true\n\
         1970-01-01T00:00:00.000Z\n\
         2026-01-01T00:00:00.000Z\n\
         2024-02-29T00:00:00.000Z\n\
         1969-12-31T23:59:59.999Z\n"
    );
}

#[test]
fn errors_and_testing_batteries_work_and_fail_clearly() {
    let errors_src = "\
use errors

say error from \"disk full\"
say annotate error \"disk full\" and \"saving notes\"

function save
    can fail
    fail with annotate error \"disk full\" and \"saving notes\"

attempt save if it fails then
    say problem
otherwise
    say \"unexpected\"
";
    let out = run_both(errors_src, &[]);
    assert_eq!(out, "disk full\nsaving notes: disk full\nsaving notes: disk full\n");

    let pass_src = "\
use testing

test \"helpers pass\"
    ensure equal 3 plus 4 and 7
    ensure different \"a\" and \"b\"
";
    let path = write(pass_src);
    let (code, text) = run_once(&["test", path.to_str().unwrap()], &[]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("1 passed, 0 failed"), "{text}");

    let fail_src = "\
use testing

test \"equal fails\"
    ensure equal 1 and 2

test \"different fails\"
    ensure different 3 and 3
";
    let path = write(fail_src);
    let (code, text) = run_once(&["test", path.to_str().unwrap()], &[]);
    let _ = fs::remove_file(&path);
    assert_ne!(code, 0, "{text}");
    assert!(text.contains("check failed: is equal to (left = 1, right = 2)"), "{text}");
    assert!(text.contains("check failed: is not equal to (left = 3, right = 3)"), "{text}");
    assert!(text.contains("0 passed, 2 failed"), "{text}");
}

#[test]
fn battery_names_require_use_and_explain_e0353() {
    let cases: &[(&str, &str)] = &[
        (
            "use csv\nattempt parse csv \"a,b\" if it fails then\n    say problem\n",
            "parse csv",
        ),
        (
            "use csv\nattempt parse csv \"a\" if it fails then\n    say problem\notherwise\n    say csv text from result\n",
            "csv text",
        ),
        (
            "use environment\nsay environment variable \"HOME\"\n",
            "environment variable",
        ),
        (
            "use environment\nsay environment variables\n",
            "environment variables",
        ),
        ("use time\nsay current time\n", "current time"),
        ("use time\nsay monotonic time\n", "monotonic time"),
        ("use time\nsay utc time from 0\n", "utc time"),
        (
            "use errors\nsay error from \"disk full\"\n",
            "error",
        ),
        (
            "use errors\nsay annotate error \"disk full\" and \"saving notes\"\n",
            "annotate error",
        ),
    ];
    for (src, name) in cases {
        let without: &str = src.split_once('\n').unwrap().1;
        let path = write(without);
        let (code, text) = run_once(&["check", "--json", path.to_str().unwrap()], &[]);
        let _ = fs::remove_file(&path);
        assert_eq!(code, 1, "`{name}` must require its module:\n{text}");
        assert!(text.contains("\"E0353\""), "expected E0353 for `{name}`:\n{text}");
    }
    let path = write("use testing\n\ntest \"needs module\"\n    ensure equal 1 and 1\n");
    let (code, text) = run_once(&["test", path.to_str().unwrap()], &[]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    let path = write("test \"needs module\"\n    ensure equal 1 and 1\n");
    let (code, text) = run_once(&["check", "--json", path.to_str().unwrap()], &[]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("\"E0353\""), "{text}");
}
