// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The M3 gate (docs/10-roadmap.md): "a concurrent web server passes
//! validation". `validation/concurrent_server.lagom` accepts two *simultaneous*
//! clients, one task per connection, and counts every completed exchange
//! through a `shared` field touched only by its class's methods (14.4).
//!
//! The server announces `listening` once the listener is bound; this harness
//! waits for that line and only then starts both clients together, so the
//! two connections really are pending at the same time. Each client must see
//! the HTTP response and the server must report the guarded tally as 2.
//!
//! What this proves is behavior under simultaneous clients, not overlapping
//! execution: v0.1 tasks run at the join, in spawn order (14.2's v0.1
//! resolution). The gate's semantics are recorded in the M3 slice report.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

static SEQ: AtomicUsize = AtomicUsize::new(0);

const PORT: u16 = 8097;

fn read_case(name: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../validation")
        .canonicalize()
        .expect("validation dir");
    std::fs::read_to_string(dir.join(format!("{name}.lagom"))).expect("validation source")
}

fn build(name: &str, src: &str) -> PathBuf {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let out = std::env::temp_dir().join(format!(
        "lagom_concurrent_{}_{}_{}{suffix}",
        name,
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_file(&out);
    lagom_driver::build_native(src, &out, true, true)
        .unwrap_or_else(|e| panic!("building `{name}` failed: {e:?}"))
}

/// Run one client to completion, bounded so a broken server cannot hang the
/// suite; returns combined stdout+stderr.
fn run_client(exe: &Path) -> String {
    let mut child = Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the client");
    let start = Instant::now();
    loop {
        match child.try_wait().expect("poll the client") {
            Some(_) => break,
            None if start.elapsed() > Duration::from_secs(10) => {
                let _ = child.kill();
                break;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let out = child.wait_with_output().expect("wait for the client");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn assert_response(text: &str) {
    assert!(
        text.contains("HTTP/1.1 200 OK"),
        "the client must see the status line: {text:?}"
    );
    assert!(
        text.contains("Content-Length: 5"),
        "the client must see the header: {text:?}"
    );
    assert!(
        text.contains("hello"),
        "the client must see the body: {text:?}"
    );
}

#[test]
fn two_simultaneous_clients_are_served_and_counted() {
    let port = PORT.to_string();
    let server_src = read_case("concurrent_server").replace("8096", &port);
    let client_src = read_case("http_client").replace("8093", &port);
    let server_exe = build("server", &server_src);
    let client_exe = build("client", &client_src);

    let mut server = Command::new(&server_exe)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the server");

    // Readiness: the server's own first line, bounded so a bind failure
    // reports itself instead of hanging the suite.
    let (tx, rx) = mpsc::channel::<String>();
    let stdout = server.stdout.take().expect("server stdout pipe");
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let first = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the server must announce that it is listening");
    assert_eq!(
        first.trim(),
        "listening",
        "the server must bind before clients start"
    );

    // Both clients start together, while the two connections are pending.
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| run_client(&client_exe));
        let b = scope.spawn(|| run_client(&client_exe));
        (a.join().expect("client 1"), b.join().expect("client 2"))
    });
    assert_response(&a);
    assert_response(&b);

    let status = server.wait().expect("wait for the server");
    let lines: Vec<String> = rx.iter().collect();
    let _ = reader.join();
    let mut err = String::new();
    if let Some(mut pipe) = server.stderr.take() {
        use std::io::Read;
        let _ = pipe.read_to_string(&mut err);
    }
    assert!(
        status.success(),
        "the server must finish cleanly; stderr: {err:?}; output: {lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.trim() == "2"),
        "the guarded tally must count both exchanges; output: {lines:?}; stderr: {err:?}"
    );
}
