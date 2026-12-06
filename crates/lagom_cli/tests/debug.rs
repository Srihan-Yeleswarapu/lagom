// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom debug` (26.3): line breakpoints and instruction stepping on the
//! interpreter, driven here over piped stdin.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn debug(args: &[&str], input: &str) -> (i32, String) {
    let exe = env!("CARGO_BIN_EXE_lagom");
    let mut child = Command::new(exe)
        .arg("debug")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lagom debug");
    // A program that never stops finishes before the whole script is read,
    // and the debugger closes stdin when it exits: EPIPE here is the run
    // ending, not a broken test. The assertions are about what it printed.
    if let Err(e) = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
    {
        assert_eq!(
            e.kind(),
            std::io::ErrorKind::BrokenPipe,
            "write commands: {e}"
        );
    }
    let out = child.wait_with_output().expect("wait");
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
        "lagom_debug_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

/// A breakpoint stops before the line, and `locals` shows the values bound
/// so far; continuing runs the rest of the program.
#[test]
fn a_breakpoint_stops_and_locals_are_visible() {
    let path = write("make score equal to 7\nsay score plus 1\n");
    let (code, text) = debug(
        &[path.to_str().unwrap(), "--break", "2"],
        "locals\ncontinue\n",
    );
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("paused at line 2"), "{text}");
    assert!(text.contains("score = 7"), "{text}");
    assert!(text.trim_end().ends_with('8'), "{text}");
}

/// `quit` stops immediately: the rest of the program does not run.
#[test]
fn quit_stops_the_program() {
    let path = write("make score equal to 7\nsay score plus 1\n");
    let (code, text) = debug(&[path.to_str().unwrap(), "--break", "2"], "quit\n");
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("paused at line 2"), "{text}");
    assert!(text.contains("stopped."), "{text}");
    assert!(!text.trim_end().ends_with('8'), "{text}");
}

/// Without a breakpoint the first instruction stops, and `step` pauses again
/// before the next instruction.
#[test]
fn step_pauses_instruction_by_instruction() {
    let path = write("make score equal to 7\nsay score plus 1\n");
    let (code, text) = debug(&[path.to_str().unwrap()], "step\ncontinue\n");
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.matches("paused at line").count() >= 2, "{text}");
    assert!(text.trim_end().ends_with('8'), "{text}");
}

/// A breakpoint on a line the program never reaches does not stop.
#[test]
fn an_unreached_breakpoint_does_not_stop() {
    let path = write("say 8\n");
    let (code, text) = debug(
        &[path.to_str().unwrap(), "--break", "99"],
        "continue\n",
    );
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("paused at line"), "{text}");
    assert!(text.trim_end().ends_with('8'), "{text}");
}

/// Breakpoints work inside function frames, with that frame's locals.
#[test]
fn a_function_frame_pauses_with_its_parameters() {
    let path = write(
        "function add one\n    takes a number called n\n    returns a number\n    gives back n plus 1\n\nsay add one 41\n",
    );
    let (code, text) = debug(
        &[path.to_str().unwrap(), "--break", "4"],
        "locals\ncontinue\n",
    );
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("paused at line 4 in `add one`"), "{text}");
    assert!(text.contains("n = 41"), "{text}");
    assert!(text.trim_end().ends_with("42"), "{text}");
}

/// A breakpoint inside a task body stops in the task's synthetic frame, not
/// at the spawn in the enclosing frame; a channel send is reachable there.
#[test]
fn a_task_body_breakpoint_pauses_in_the_task_frame() {
    let path = write(concat!(
        "make messages equal to a channel of text\n",
        "start a task\n",
        "    make note equal to \"from task\"\n",
        "    send note to messages\n",
        "wait for all tasks\n",
        "say receive from messages\n",
    ));
    let (code, text) = debug(
        &[path.to_str().unwrap(), "--break", "4"],
        "locals\ncontinue\n",
    );
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        text.matches("paused at line").count(),
        1,
        "the spawn frame must not claim the task-body line:\n{text}"
    );
    assert!(
        text.contains("paused at line 4 in a task started in `main`"),
        "{text}"
    );
    assert!(text.contains("note = from task"), "{text}");
    assert!(!text.contains("%lambda"), "{text}");
    assert!(text.trim_end().ends_with("from task"), "{text}");
}

/// A task spawned inside a function names that function, not `main` and
/// not the synthetic closure.
#[test]
fn a_task_body_breakpoint_names_the_spawning_function() {
    let path = write(concat!(
        "function launch\n",
        "    start a task\n",
        "        make note equal to \"from task\"\n",
        "        say note\n",
        "    wait for all tasks\n",
        "launch\n",
    ));
    let (code, text) = debug(
        &[path.to_str().unwrap(), "--break", "4"],
        "locals\ncontinue\n",
    );
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("paused at line 4 in a task started in `launch`"),
        "{text}"
    );
    assert!(text.contains("note = from task"), "{text}");
    assert!(text.trim_end().ends_with("from task"), "{text}");
}

/// A helper called by a task body is still its own frame; the task label
/// belongs only to the synthetic body.
#[test]
fn a_helper_called_by_a_task_keeps_its_own_frame() {
    let path = write(concat!(
        "function helper\n",
        "    say \"help\"\n",
        "\n",
        "function launch\n",
        "    start a task\n",
        "        helper\n",
        "    wait for all tasks\n",
        "\n",
        "launch\n",
    ));
    let (code, text) = debug(
        &[path.to_str().unwrap(), "--break", "2"],
        "locals\ncontinue\n",
    );
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("paused at line 2 in `helper`"),
        "a task's helper must not borrow the task label: {text}"
    );
    assert!(text.trim_end().ends_with("help"), "{text}");
}

/// The teaching pane reports the values that changed between two stops:
/// the first sighting is new, the second is a change with both values.
#[test]
fn the_teaching_pane_reports_what_changed() {
    let path = write("make changing score equal to 1\nincrease score by 1\nsay score\n");
    let (code, text) = debug(
        &[path.to_str().unwrap(), "--break", "2,3"],
        "continue\ncontinue\n",
    );
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("what changed:"), "{text}");
    assert!(text.contains("new score = 1"), "{text}");
    assert!(text.contains("score: 1 -> 2"), "{text}");
    assert!(text.trim_end().ends_with('2'), "{text}");
}

/// A file with only tests has no program body to debug.
#[test]
fn a_test_only_file_is_refused() {
    let path = write("test \"one\"\n    check that 1 is equal to 1\n");
    let (code, text) = debug(&[path.to_str().unwrap()], "");
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("no program body"), "{text}");
}

/// A bad line number is a usage error, not a silent no-op.
#[test]
fn a_bad_break_line_is_refused() {
    let path = write("say 8\n");
    let (code, text) = debug(&[path.to_str().unwrap(), "--break", "zero"], "");
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("line numbers"), "{text}");
}
