// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! End-to-end CLI contract coverage: command output, exit codes, file effects, and
//! cross-command flows that the existing per-feature suites do not pin directly.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "lagom_cli_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&path, content).expect("write file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn lagom(dir: &Path, args: &[&str]) -> (i32, String, String) {
    run_with(dir, args, None, &[])
}

fn lagom_in(dir: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    run_with(dir, args, Some(stdin), &[])
}

fn run_with(
    dir: &Path,
    args: &[&str],
    stdin: Option<&str>,
    envs: &[(&str, &str)],
) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lagom"));
    cmd.args(args)
        .current_dir(dir)
        .env_remove("LAGOM_REGISTRY")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let mut child = cmd.spawn().expect("spawn lagom");
    if let Some(input) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(input.as_bytes());
        }
    }
    let out = child.wait_with_output().expect("wait for lagom");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
    )
}

fn assert_ok(dir: &Path, args: &[&str]) -> String {
    let (code, stdout, stderr) = lagom(dir, args);
    assert_eq!(code, 0, "{args:?} failed\nstdout:\n{stdout}\nstderr:\n{stderr}");
    stdout
}

fn assert_fail(dir: &Path, args: &[&str]) -> (String, String) {
    let (code, stdout, stderr) = lagom(dir, args);
    assert_ne!(code, 0, "{args:?} unexpectedly succeeded\nstdout:\n{stdout}");
    (stdout, stderr)
}

#[test]
fn version_help_and_license_carry_the_identity_and_apache_terms() {
    let dir = TempDir::new("identity");
    let version = assert_ok(dir.path(), &["version"]);
    assert!(version.contains("lagom "), "{version}");
    assert!(version.contains(env!("CARGO_PKG_VERSION")), "{version}");
    assert!(
        version.contains("Copyright (c) 2026 Srihan Yeleswarapu"),
        "{version}"
    );
    assert!(version.contains("Apache License 2.0"), "{version}");
    assert!(version.contains("lagom license"), "{version}");

    let help = assert_ok(dir.path(), &["help"]);
    assert!(help.starts_with("usage: lagom <command>"), "{help}");
    assert!(help.contains("Apache License 2.0"), "{help}");
    for flag in ["--help", "-h"] {
        let same = assert_ok(dir.path(), &[flag]);
        assert_eq!(same, help, "{flag} must print the same help");
    }
    for flag in ["--version", "-V"] {
        let same = assert_ok(dir.path(), &[flag]);
        assert_eq!(same, version, "{flag} must print the same identity");
    }

    let license = assert_ok(dir.path(), &["license"]);
    assert!(license.contains("Apache License"), "{license}");
    assert!(license.contains("Version 2.0"), "{license}");
    assert!(
        license.contains("Copyright (c) 2026 Srihan Yeleswarapu"),
        "{license}"
    );
}

#[test]
fn words_lists_reserved_vocabulary_and_type_surface() {
    let dir = TempDir::new("words");
    let words = assert_ok(dir.path(), &["words"]);
    for phrase in [
        "make",
        "equal to",
        "can fail",
        "and pass the problem on",
        "is equal to",
        "a list of",
        "C number",
        "unsafe",
        "because",
        "wait for all tasks",
        "open listener",
    ] {
        assert!(words.contains(phrase), "missing `{phrase}`:\n{words}");
    }
    let types = assert_ok(dir.path(), &["words", "--types"]);
    assert!(types.contains("number"), "{types}");
    assert!(types.contains("a list of T"), "{types}");
    assert!(types.contains("a type called <name> is a <type>"), "{types}");
    assert!(types.contains("transparent"), "{types}");
}

#[test]
fn bare_invocation_and_unknown_commands_fail_with_usage() {
    let dir = TempDir::new("unknown");
    let (stdout, stderr) = assert_fail(dir.path(), &[]);
    assert!(stdout.is_empty(), "usage goes to stderr: {stdout}");
    assert!(stderr.contains("usage: lagom <command>"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["frobnicate"]);
    assert!(stderr.contains("unknown command `frobnicate`"), "{stderr}");
    assert!(stderr.contains("usage: lagom"), "{stderr}");
}

#[test]
fn subcommand_help_and_unknown_flags_are_consistent() {
    let dir = TempDir::new("subhelp");
    for (cmd, needle) in [
        ("bench", "lagom bench"),
        ("fuzz", "lagom fuzz"),
        ("bind", "lagom bind"),
        ("audit", "lagom audit"),
        ("publish", "lagom publish"),
    ] {
        let help = assert_ok(dir.path(), &[cmd, "--help"]);
        assert!(help.contains(needle), "{cmd} help: {help}");
        let (_, stderr) = assert_fail(dir.path(), &[cmd, "--definitely-unknown"]);
        assert!(
            stderr.contains("unknown") && stderr.contains("--definitely-unknown"),
            "{cmd}: {stderr}"
        );
    }
}

#[test]
fn explain_prints_pages_and_explains_unknown_codes() {
    let dir = TempDir::new("explain");
    let usage = assert_ok(dir.path(), &["explain"]);
    assert!(usage.contains("usage: lagom explain <code>"), "{usage}");
    assert!(usage.contains("E0344"), "{usage}");

    let page = assert_ok(dir.path(), &["explain", "E0344"]);
    assert!(page.starts_with("E0344 — "), "{page}");
    assert!(page.contains("To fix, write:"), "{page}");
    assert!(page.contains("Concept:"), "{page}");
    let lesson = assert_ok(dir.path(), &["explain", "R001"]);
    assert!(lesson.starts_with("R001 — "), "{lesson}");

    let (_, stderr) = assert_fail(dir.path(), &["explain", "ZZZ000"]);
    assert!(stderr.contains("no write-up for `ZZZ000`"), "{stderr}");
}

#[test]
fn explain_context_pass_shows_instances_or_says_none_fire() {
    let dir = TempDir::new("explainctx");
    let failing = dir.file("bad.lagom", "say nobody\n");
    let path = failing.to_str().unwrap();
    let out = assert_ok(dir.path(), &["explain", "E0344", path]);
    assert!(out.contains("`E0344` in"), "{out}");
    assert!(out.contains("1 occurrence"), "{out}");
    assert!(out.contains("I do not know"), "{out}");

    let clean = dir.file("clean.lagom", "say \"ok\"\n");
    let out = assert_ok(dir.path(), &["explain", "E0344", clean.to_str().unwrap()]);
    assert!(out.contains("does not fire — the file checks out clean"), "{out}");

    let other = dir.file("parse.lagom", "make ==== 1\n");
    let out = assert_ok(dir.path(), &["explain", "E0344", other.to_str().unwrap()]);
    assert!(out.contains("does not fire today"), "{out}");

    let (_, stderr) = assert_fail(
        dir.path(),
        &["explain", "E0344", dir.path().join("missing.lagom").to_str().unwrap()],
    );
    assert!(stderr.contains("no file called"), "{stderr}");
}

#[test]
fn check_json_documents_full_editor_fields_for_multiple_errors() {
    let dir = TempDir::new("json");
    let bad = dir.file("bad.lagom", "say nobody\nsay missing\n");
    let (code, stdout, stderr) = lagom(dir.path(), &["check", bad.to_str().unwrap(), "--json"]);
    assert_eq!(code, 1, "compile errors exit 1; stderr: {stderr}");
    assert!(stderr.trim().is_empty(), "JSON mode keeps stderr quiet: {stderr}");
    let doc: serde_json::Value = serde_json::from_str(stdout.trim()).expect("valid JSON document");
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["path"], bad.to_str().unwrap());
    let diags = doc["diagnostics"].as_array().expect("diagnostics array");
    assert_eq!(diags.len(), 2, "both unknown names are reported: {stdout}");
    let end_columns = [11, 12];
    for (i, d) in diags.iter().enumerate() {
        let line = i + 1;
        for key in [
            "code",
            "severity",
            "message",
            "line",
            "column",
            "endLine",
            "endColumn",
            "rendered",
            "explanation",
            "fix",
            "concept",
            "notes",
        ] {
            assert!(d.get(key).is_some(), "diagnostic is missing `{key}`: {d}");
        }
        assert_eq!(d["severity"], "error");
        assert_eq!(d["line"], line);
        assert_eq!(d["column"], 5);
        assert_eq!(d["endLine"], line);
        assert_eq!(d["endColumn"], end_columns[i]);
        assert!(d["notes"].is_array(), "{d}");
        let rendered = d["rendered"].as_str().expect("rendered string");
        assert!(
            rendered.contains(&format!("ERROR on line {line}")),
            "{rendered}"
        );
    }
    assert_ne!(diags[0]["message"], diags[1]["message"]);

    let good = dir.file("good.lagom", "say \"ok\"\n");
    let (code, stdout, _) = lagom(dir.path(), &["check", good.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    let doc: serde_json::Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["diagnostics"], serde_json::json!([]));
}

#[test]
fn check_and_fmt_report_missing_files_and_syntax_errors() {
    let dir = TempDir::new("errors");
    let missing = dir.path().join("absent.lagom");
    for cmd in ["check", "fmt", "test", "run"] {
        let (_, stderr) = assert_fail(dir.path(), &[cmd, missing.to_str().unwrap()]);
        assert!(stderr.contains("no such file"), "{cmd}: {stderr}");
    }
    let bad = dir.file("bad.lagom", "make ==== 1\n");
    let (_, stderr) = assert_fail(dir.path(), &["check", bad.to_str().unwrap()]);
    assert!(stderr.contains("ERROR on line 1"), "check: {stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["fmt", bad.to_str().unwrap()]);
    assert!(stderr.contains("ERROR on line 1"), "fmt: {stderr}");
}

#[test]
fn fmt_prints_canonical_text_and_write_updates_the_file() {
    let dir = TempDir::new("fmt");
    let file = dir.file(
        "prog.lagom",
        "function twice\n  takes number called n\n  gives back n times 2\n",
    );
    let path = file.to_str().unwrap();
    let printed = assert_ok(dir.path(), &["fmt", path]);
    assert_eq!(
        printed,
        "function twice\n    takes number called n\n    gives back n * 2\n"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "function twice\n  takes number called n\n  gives back n times 2\n",
        "printing does not rewrite the file"
    );
    let out = assert_ok(dir.path(), &["fmt", path, "--write"]);
    assert!(out.contains("formatted"), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap(), printed);
    let again = assert_ok(dir.path(), &["fmt", path]);
    assert_eq!(again, printed, "formatting is idempotent");
}

#[test]
fn play_session_echoes_history_replays_and_survives_errors() {
    let dir = TempDir::new("play");
    let script = "make x equal to 5\nsay x plus 1\nsay nowhere\n#history\n#replay\n#bogus\n#exit\n";
    let (code, stdout, stderr) = lagom_in(dir.path(), &["play", "--seed", "7"], script);
    assert_eq!(code, 0, "a rejected line does not end the session\nstderr:\n{stderr}");
    assert!(stdout.contains("lagom play"), "{stdout}");
    assert!(stdout.contains("(seed 7"), "{stdout}");
    assert!(stdout.contains("x is a number = 5"), "{stdout}");
    assert!(stdout.contains("6"), "{stdout}");
    assert!(stdout.contains("make x equal to 5"), "history: {stdout}");
    assert!(stdout.contains("x is a number = 5"), "history echo: {stdout}");
    assert!(stdout.contains("-- replay of the session (seed 7) --"), "{stdout}");
    assert!(stdout.contains("unknown session command"), "{stdout}");
    assert!(stderr.contains("ERROR on line 3"), "rejected line renders: {stderr}");
    assert!(stdout.contains("REJECTED"), "history marks the rejection: {stdout}");
}

#[test]
fn play_exits_cleanly_at_eof_and_does_not_evaluate_blank_lines() {
    let dir = TempDir::new("playeof");
    let (code, stdout, stderr) = lagom_in(dir.path(), &["play", "--seed", "3"], "\n\n");
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("lagom play"), "{stdout}");
    assert!(!stdout.contains("ERROR"), "{stdout}");
}

#[test]
fn test_command_reports_pass_fail_and_no_tests_with_exit_codes() {
    let dir = TempDir::new("testcmd");
    let passing = dir.file(
        "pass.lagom",
        "test \"adds\"\n    check that 1 plus 1 is equal to 2\n",
    );
    let stdout = assert_ok(dir.path(), &["test", passing.to_str().unwrap()]);
    assert!(stdout.contains("PASS  adds"), "{stdout}");
    assert!(stdout.contains("1 passed, 0 failed"), "{stdout}");

    let failing = dir.file(
        "fail.lagom",
        "test \"wrong\"\n    check that 1 is equal to 2\n",
    );
    let (stdout, _) = assert_fail(dir.path(), &["test", failing.to_str().unwrap()]);
    assert!(stdout.contains("FAIL  wrong"), "{stdout}");
    assert!(stdout.contains("left = 1"), "{stdout}");
    assert!(stdout.contains("right = 2"), "{stdout}");
    assert!(stdout.contains("0 passed, 1 failed"), "{stdout}");

    let none = dir.file("none.lagom", "function f\n    returns number\n    gives back 1\n");
    let stdout = assert_ok(dir.path(), &["test", none.to_str().unwrap()]);
    assert!(stdout.contains("no tests found"), "{stdout}");

    let broken = dir.file("broken.lagom", "test \"bad\"\n    check that nobody is equal to 1\n");
    let (_, stderr) = assert_fail(dir.path(), &["test", broken.to_str().unwrap()]);
    assert!(stderr.contains("ERROR on line 2"), "{stderr}");
}

#[test]
fn doc_renders_markdown_and_check_examples_with_exit_codes() {
    let dir = TempDir::new("doc");
    let plain = dir.file("plain.lagom", "say 1\n");
    let out = assert_ok(dir.path(), &["doc", plain.to_str().unwrap()]);
    assert!(out.contains("no `##` doc comments found"), "{out}");

    let documented = dir.file(
        "docs.lagom",
        "## Greets one person.\n## >>> say \"hi\"\n## = hi\nfunction greet\n    takes text called name\n    gives back \"Hello, {name}!\"\n",
    );
    let out = assert_ok(dir.path(), &["doc", documented.to_str().unwrap()]);
    assert!(out.contains("# Documentation —"), "{out}");
    assert!(out.contains("1 documented items."), "{out}");
    assert!(out.contains("## `greet`"), "{out}");
    assert!(out.contains("*line 4*"), "{out}");
    assert!(out.contains("``` lagom\nsay \"hi\"\n```"), "{out}");
    assert!(out.contains("<!-- says: hi -->"), "{out}");
    let check = assert_ok(dir.path(), &["doc", documented.to_str().unwrap(), "--check"]);
    assert!(check.contains("example 1 ok (line 2)"), "{check}");
    assert!(check.contains("1 example(s) ok."), "{check}");

    let failing = dir.file(
        "docsfail.lagom",
        "## >>> say \"hi\"\n## = bye\nfunction f\n    say \"hi\"\n",
    );
    let (code, stdout, stderr) = lagom(dir.path(), &["doc", failing.to_str().unwrap(), "--check"]);
    assert_eq!(code, 1);
    assert!(stdout.contains("output mismatch"), "{stdout}");
    assert!(stderr.contains("1 example(s) failed"), "{stderr}");
}

#[test]
fn run_trace_prints_program_output_then_the_timeline() {
    let dir = TempDir::new("runtrace");
    let file = dir.file(
        "prog.lagom",
        "function twice\n    takes number called n\n    returns number\n    gives back n * 2\n\nmake x equal to twice 21\nsay x\n",
    );
    let out = assert_ok(dir.path(), &["run", file.to_str().unwrap(), "--trace"]);
    assert!(out.contains("42"), "{out}");
    assert!(out.contains("---- trace ----"), "{out}");
    assert!(out.contains("bound `x` = 42"), "{out}");
    assert!(out.contains("`twice`"), "function return events appear: {out}");

    let tests_only = dir.file(
        "tests.lagom",
        "test \"t\"\n    check that 1 is equal to 1\n",
    );
    let out = assert_ok(dir.path(), &["run", tests_only.to_str().unwrap(), "--trace"]);
    assert!(out.contains("nothing to run"), "{out}");
    assert!(out.contains("lagom test"), "{out}");

    let trap = dir.file("trap.lagom", "say 1 divided by 0\n");
    let (code, _, stderr) = lagom(dir.path(), &["run", trap.to_str().unwrap(), "--trace"]);
    assert_eq!(code, 101, "a trap exits 101; stderr: {stderr}");
    assert!(stderr.contains("divide by zero"), "{stderr}");
}

#[test]
fn run_and_build_reject_impossible_flag_combinations() {
    let dir = TempDir::new("flags");
    let file = dir.file("prog.lagom", "say 1\n");
    let path = file.to_str().unwrap();
    let (_, stderr) = assert_fail(dir.path(), &["run", "--target", "x86_64-unknown-linux-gnu"]);
    assert!(stderr.contains("cannot execute a cross-target binary"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["run", "--library"]);
    assert!(stderr.contains("C-callable shared library"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["build", path, "--emit-object", "--library"]);
    assert!(stderr.contains("choose one"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["build", path, "-o"]);
    assert!(stderr.contains("`-o` needs a path"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["build", path, "--target"]);
    assert!(stderr.contains("needs a target triple"), "{stderr}");
}

#[test]
fn new_creates_a_working_project_and_refuses_overwrites() {
    let dir = TempDir::new("new");
    let out = assert_ok(dir.path(), &["new", "hello"]);
    assert!(out.contains("created hello/main.lagom"), "{out}");
    let project = dir.path().join("hello");
    let main = project.join("main.lagom");
    assert!(main.is_file());
    let source = fs::read_to_string(&main).unwrap();
    assert!(source.contains("function greet"), "{source}");
    assert!(source.contains("ask \"Who is it? \""), "{source}");

    // The generated project checks cleanly and runs from its own directory.
    let check = assert_ok(&project, &["check"]);
    assert!(check.contains("checks out"), "{check}");
    let (code, stdout, stderr) = lagom_in(&project, &["run", "--trace"], "Ada\n");
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("Who is it? "), "{stdout}");
    assert!(stdout.contains("Hello, Ada!"), "{stdout}");

    let (_, stderr) = assert_fail(dir.path(), &["new", "hello"]);
    assert!(stderr.contains("already exists"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["new", "a/b"]);
    assert!(stderr.contains("single directory names"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["new"]);
    assert!(stderr.contains("usage: lagom new <name>"), "{stderr}");
}

#[test]
fn add_remove_path_dependency_flows_through_run_trace() {
    let root = TempDir::new("addremove");
    let lib = root.path().join("cards");
    fs::create_dir_all(&lib).unwrap();
    fs::write(
        lib.join("Lagom.toml"),
        "[package]\nname = \"cards\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        lib.join("cards.lagom"),
        "function twice\n    takes number called n\n    returns number\n    gives back n times 2\n",
    )
    .unwrap();
    let app = root.path().join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("main.lagom"), "say twice 21\n").unwrap();

    let out = assert_ok(&app, &["add", "cards", lib.to_str().unwrap()]);
    assert!(out.contains("added cards"), "{out}");
    let manifest = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    assert!(manifest.contains("[dependencies]"), "{manifest}");
    assert!(manifest.contains("cards = "), "{manifest}");

    let (code, stdout, stderr) = lagom(&app, &["run", "--trace"]);
    assert_eq!(code, 0, "merged dependency must compile\nstderr:\n{stderr}");
    assert!(stdout.contains("42"), "{stdout}");
    assert!(stdout.contains("---- trace ----"), "{stdout}");

    let out = assert_ok(&app, &["remove", "cards"]);
    assert!(out.contains("removed cards from Lagom.toml"), "{out}");
    let manifest = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    assert!(!manifest.contains("cards = "), "{manifest}");
    let (_, stderr) = assert_fail(&app, &["run", "--trace"]);
    assert!(stderr.contains("I do not know"), "{stderr}");
}

#[test]
fn add_validates_its_arguments_before_touching_manifests() {
    let dir = TempDir::new("addbad");
    let (_, stderr) = assert_fail(dir.path(), &["add"]);
    assert!(stderr.contains("usage: lagom add"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["add", "cards", "1.0.0", "extra"]);
    assert!(stderr.contains("too many arguments"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["add", "--flag", "cards"]);
    assert!(stderr.contains("takes no flags"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["add", "cards", "./missing/path"]);
    assert!(stderr.contains("no such directory"), "{stderr}");
    let file = dir.file("notadir.txt", "x");
    let (_, stderr) = assert_fail(dir.path(), &["add", "cards", file.to_str().unwrap()]);
    assert!(stderr.contains("is a file, not a package directory"), "{stderr}");
    let (_, stderr) = assert_fail(dir.path(), &["add", "bad name", "1.0.0"]);
    assert!(stderr.contains("not a valid package name"), "{stderr}");
    assert!(
        !dir.path().join("Lagom.toml").exists(),
        "a rejected add must not write a manifest"
    );
}
