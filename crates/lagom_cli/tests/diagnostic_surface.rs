// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Diagnostic surface checks: live errors have pages, bad programs fail at check time, and `lagom words` is accurate.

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

fn check(src: &str) -> (i32, String) {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!("lagom_surf_{}_{}.lagom", std::process::id(), n));
    fs::write(&path, src).expect("write program");
    let (code, text) = lagom(&["check", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    (code, text)
}

#[test]
fn wait_without_spawn_page_matches_the_live_diagnostic() {
    let (code, text) = check("wait for all tasks\n");
    assert_eq!(code, 1, "the program must not check:\n{text}");
    let headline = "`wait for all tasks` found no `start a task` to wait for.";
    assert!(text.contains(headline), "{text}");
    let (page_code, page) = lagom(&["explain", "E0390"]);
    assert_eq!(page_code, 0, "{page}");
    assert!(page.contains(headline), "{page}");
}

#[test]
fn comma_form_send_is_rejected_with_the_page_fix() {
    let (code, text) = check("make m equal to a channel of text\nsend \"x\", m\n");
    assert_eq!(code, 1, "comma-form send must not pass check:\n{text}");
    assert!(text.contains("missing the `to`"), "{text}");
    assert!(text.contains("send <value> to <channel>"), "{text}");
    let (_, page) = lagom(&["explain", "E0391"]);
    assert!(page.contains("send <value> to <channel>"), "{page}");
    assert!(page.contains("receive from <channel>"), "{page}");
    let (code, text) = check("make m equal to a channel of text\nsay receive(m)\n");
    assert_eq!(code, 1, "comma-form receive must not pass check:\n{text}");
    assert!(text.contains("missing the `from`"), "{text}");
}

#[test]
fn words_lists_the_task_and_channel_vocabulary() {
    let (_, text) = lagom(&["words"]);
    for phrase in [
        "start a task",
        "keep going",
        "wait for all tasks",
        "a channel of",
        "send",
        "receive",
    ] {
        assert!(text.contains(phrase), "words must list `{phrase}`:\n{text}");
    }
}

#[test]
fn explain_page_with_a_file_shows_the_codes_own_context() {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("lagom_ctx_{}_{}.lagom", std::process::id(), n));
    fs::write(&path, "make scoer equal to 3\nsay scouer\n").expect("write program");
    let (code, page) = lagom(&["explain", "E0344", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{page}");
    assert!(page.contains("E0344 — "), "the teaching page opens:\n{page}");
    assert!(
        page.contains("`E0344` in") && page.contains("1 occurrence"),
        "the context section titles the instances:\n{page}"
    );
    assert!(
        page.contains("did you mean `scoer`?"),
        "the context fix names the program's own binding (not `score`)::\n{page}"
    );
    fs::write(&path, "say \"fine\"\n").expect("rewrite program");
    let (code, page) = lagom(&["explain", "E0344", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{page}");
    assert!(
        page.contains("does not fire — the file checks out clean"),
        "no false instances on a clean file:\n{page}"
    );
    let _ = fs::remove_file(&path);
}
