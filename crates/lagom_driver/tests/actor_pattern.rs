// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The M3 actor pattern (doc 06): an actor is a task that owns its state and has a typed channel inbox, not a stdlib module.
//! `validation/actors.lagom` runs two independent actors, each with its own request/reply channels, joined by the structured-task region.
//! Both backends must produce the same two replies.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn source() -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../validation")
        .canonicalize()
        .expect("validation dir");
    std::fs::read_to_string(dir.join("actors.lagom")).expect("actors source")
}

#[test]
fn two_actors_reply_through_their_own_channels_on_both_backends() {
    let src = source();
    let (host, outcome) = lagom_driver::run_interpreted(&src, Vec::new(), Some(1));
    assert!(
        matches!(outcome, lagom_interp::RunOutcome::Completed),
        "interpreter: {outcome:?}"
    );
    assert_eq!(host.stdout, vec!["2", "3"], "interpreter: actor replies");

    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let exe: PathBuf =
        std::env::temp_dir().join(format!("lagom_actors_{}_{}{suffix}", std::process::id(), n));
    let _ = std::fs::remove_file(&exe);
    lagom_driver::build_native(&src, &exe, true, true)
        .unwrap_or_else(|e| panic!("building actors.lagom failed: {e:?}"));
    let out = Command::new(&exe)
        .output()
        .expect("run the native actor program");
    let _ = std::fs::remove_file(&exe);
    assert!(
        out.status.success(),
        "native run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout)
            .replace("\r\n", "\n")
            .trim(),
        "2\n3",
        "native: actor replies"
    );
}
