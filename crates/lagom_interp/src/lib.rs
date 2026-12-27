// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom interpreter (M0): the reference executor over MIR.
//!
//! Spec anchor: doc 08 (the interpreter is the M0 execution backend), 00 §19.1 (script model), §22.2 (the semantic core), §26.5 (the LOM ring: dev builds record events; the failure report names the failing value's origin), docs/13 S-9/G-2 (the one formatting place), G-4 (check-failure rendering), D-34 (option printing).
//!
//! Design points, each pinned by a test:
//! - Determinism (§26.5's replay story): `random` is drawn from an injected, seeded RNG; `ask` from injected stdin; output goes to an injected sink. Execution is a pure function of (program, inputs, seed).
//! - The error model is the CFG, not an exception: `Term::Fail` routes to its named pad (or leaves the function). Instruction-level failures (failing `Call`, `Convert`, index errors) route to the executing block's `pad_on_fail` (or leave the function). Unwinding is explicit and follows the precomputed edges; there is no hidden control flow (13.1).
//! - Traps are crashes, not errors (13.1): integer overflow (the i64-checked-arithmetic rule) and division by zero abort with the panic format. They are not catchable.
//! - LOM in dev mode: every `Event*` instruction records into a bounded `EventRing` (the pass's budget). On unhandled failure the runtime renders `failure_report` v1 from doc 09: "a passing dev build explains nothing extra".

use lagom_diagnostics::Span;
use lagom_sema::Type;
use lagom_mir::{
    BinOp, BlockId, Conv, EventRing, FileOp, FormatPart, Instr, LocalId, LomConfig, LomEvent,
    NetOp,
    MathOp, MirForeign, MirFunction, MirItem, MirProgram, Operand, Term, TextOp, UnOp,
    failure_report, instrument,
};

mod ffi;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;

// Values (the M0 runtime set, S-1/S-13)

#[derive(Debug, Clone)]
pub enum Value {
    Number(i64),
    Decimal(f64),
    Text(String),
    Boolean(bool),
    /// The option sentinel (8.5, D-34).
    Nothing,
    /// Lists and maps are runtime-managed values at M0 (ARC arrives with M1's reference types).
    /// M0 programs cannot observe binding-level aliasing: every mutation goes through a named place, and a place has one base binding.
    List(Vec<Value>),
    /// Insertion-ordered key/value pairs (S-9 prints in insertion order).
    Map(Vec<(Value, Value)>),
    Pair(Box<Value>, Box<Value>),
    /// A structure value, fields in declaration order.
    /// A variant value (7.12) is the same shape named by its variant.
    Struct { name: String, fields: Vec<Value> },
    /// A class instance (10.2), an ARC'd reference (9.3): every copy of the binding shares the same `RefCell` field storage, so `set`/`increase` through any alias mutate the one object, and equality is identity (R-6: two distinct objects with equal fields are never `equal to`).
    /// The second cell is the finalizer hook (10.4).
    /// When the LAST `Rc` to this storage drops, the hook queues the object for its class's `before last reference disappears` body.
    /// The VM runs that body, never the drop itself.
    /// `None` on finalizer receivers: a cleanup body must not re-arm its own hook.
    Object {
        name: String,
        fields: std::rc::Rc<std::cell::RefCell<Vec<Value>>>,
        on_drop: Option<std::rc::Rc<DropHook>>,
    },
    /// A closure value (11.1): the synthetic function's name plus the captured values.
    /// Both backends use the same shape.
    Closure { function: String, captures: Vec<Value> },
    /// A typed channel (14.3): a FIFO queue of messages.
    /// Copies of the binding share the queue (the ARC'd shape): send appends, receive dequeues, and the queue itself is the synchronization.
    Channel(std::rc::Rc<std::cell::RefCell<Vec<Value>>>),
}

/// 10.4: the finalizer hook shared by every handle to one object.
/// The hook holds a second `Rc` to the field storage (never to a `Value`, which would cycle and leak).
/// When the last object handle drops, the hook is still holding the storage alive.
/// It fires and queues `(class, storage)` for the VM: the class's `before last reference disappears` body runs at the next drain point, with the fields still readable.
/// The body itself is an ordinary receiver-first function (`deinit <class>`); R-20.3's cannot-fail rule is enforced by the checker, so the drain never handles a failure.
#[derive(Debug)]
pub struct DropHook {
    name: String,
    fields: std::rc::Rc<std::cell::RefCell<Vec<Value>>>,
    owner: u64,
}

impl Drop for DropHook {
    fn drop(&mut self) {
        PENDING_DEINIT
            .with(|q| q.borrow_mut().push((self.owner, self.name.clone(), self.fields.clone())));
    }
}

// Objects whose last reference dropped mid-run queue here (the `Drop` impl runs without a VM handle, so the queue is thread-local); the VM adopts the queue at its next drain point and runs each object's finalizer.
thread_local! {
    static PENDING_DEINIT:
        RefCell<Vec<(u64, String, std::rc::Rc<std::cell::RefCell<Vec<Value>>>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Interp instance ids (see `Interp::id`).
static NEXT_INTERP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The default random seed.
/// `wasm32-unknown-unknown` has no clock (`SystemTime::now` panics there), so the browser build falls back to a fixed seed.
fn clock_seed() -> u64 {
    #[cfg(target_family = "wasm")]
    {
        0x2545_F491_4F6C_DD1D
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
            .unwrap_or(0x2545_F491_4F6C_DD1D)
    }
}

impl Value {
    /// S-9 (one formatting place, shared by `say`, interpolation, and `text from`): numbers without a decimal point, decimals shortest-roundtrip (docs/13 G-2), text raw, booleans `true`/`false`, lists `[a, b, c]`, maps `{k: v}`, options value-or-`nothing` (D-34).
    pub fn format(&self) -> String {
        match self {
            Value::Number(n) => n.to_string(),
            Value::Decimal(d) => format_decimal(*d),
            Value::Text(s) => s.clone(),
            Value::Boolean(b) => (if *b { "true" } else { "false" }).to_string(),
            Value::Nothing => "nothing".to_string(),
            Value::List(items) => {
                let inner: Vec<String> = items.iter().map(Value::format).collect();
                format!("[{}]", inner.join(", "))
            }
            Value::Map(entries) => {
                let inner: Vec<String> = entries
                    .iter()
                    .map(|(k, v)| format!("{}: {}", k.format(), v.format()))
                    .collect();
                format!("{{{}}}", inner.join(", "))
            }
            Value::Pair(a, b) => format!("({}, {})", a.format(), b.format()),
            Value::Struct { name, fields } => {
                let inner: Vec<String> = fields.iter().map(Value::format).collect();
                format!("{}({})", name, inner.join(", "))
            }
            // S-9's class rendering: the indefinite article marks the value as a reference object, not a struct: `a counter(5)`.
            Value::Object { name, fields, .. } => {
                let inner: Vec<String> = fields.borrow().iter().map(Value::format).collect();
                format!("a {}({})", name, inner.join(", "))
            }
            Value::Closure { .. } => "a function".to_string(),
            // 14.3: a channel prints as the messages it still holds.
            // The student sees the queue, not an opaque handle.
            Value::Channel(q) => {
                let inner: Vec<String> = q.borrow().iter().map(Value::format).collect();
                format!("a channel holding [{}]", inner.join(", "))
            }
        }
    }
}

/// G-2: decimals print shortest-roundtrip (Rust's `{}` for f64 already is).
/// Non-finite results render in words, so a student never sees a bare `NaN`.
fn format_decimal(d: f64) -> String {
    if d.is_nan() {
        return "not a number".to_string();
    }
    if d.is_infinite() {
        return if d > 0.0 { "infinity" } else { "-infinity" }.to_string();
    }
    d.to_string()
}

// Panics: crashes, not errors (13.1).
// Not catchable; they abort the run.

/// An unrecoverable runtime failure (13.1's panic class: assertion failures, overflow traps, impossible conditions).
/// Distinct from the `fail with` error model, which is a value flowing to a pad.
#[derive(Debug, Clone, PartialEq)]
pub struct Trap {
    pub message: String,
    pub span: Span,
}

impl Trap {
    /// The teaching-panic format: what went wrong, with the line.
    fn render(&self, src: &str) -> String {
        let line = lagom_mir::line_of(src, self.span.start);
        let mut out = String::new();
        let _ = write!(out, "panicked on line {line}: {}", self.message);
        out
    }
}

/// How a function's execution ended.
enum Exit {
    /// `gives back value`.
    /// `Nothing` for fall-out of a script/test body.
    Return(Value),
    /// `fail with` / a failing instruction reached a `catch: None` boundary: the error flows to the caller's innermost pad (13.1).
    Fail(String),
    /// A panic: aborts everything (not catchable).
    Trap(Trap),
    /// `lagom debug`'s `quit`: stop the run without a failure.
    /// The debugger is the only installer of a hook, so a normal run never sees this.
    DebugStop,
}

/// The debugger's hook into the interpreter (§26 tooling, M3).
/// `wants` is consulted before every instruction (cheap, no snapshot); `pause` is called only when it answers true and receives the frame's named locals.
/// Returning false from `pause` stops the run with an ordinary completed outcome.
pub trait DebugHook {
    fn wants(&mut self, function: &str, span: Span) -> bool;
    fn pause(&mut self, function: &str, span: Span, locals: &[(String, String)]) -> bool;
    /// A pause inside a task body.
    /// The default keeps the ordinary frame behavior; frontends override it to name the spawning function.
    fn pause_task(
        &mut self,
        function: &str,
        task_owner: &str,
        span: Span,
        locals: &[(String, String)],
    ) -> bool {
        let _ = task_owner;
        self.pause(function, span, locals)
    }
}

// The host: injected IO + deterministic randomness

/// Where `say` output goes, where `ask` input comes from, and the seed for `random`.
/// All are injected, so runs are testable, deterministic, and replayable (§26.5's replay story: strict evaluation + fixed seed).
pub struct Host {
    /// Answer lines consumed one at a time by `ask`.
    pub stdin: Vec<String>,
    /// Everything `say` printed, in order.
    pub stdout: Vec<String>,
    /// A live tap for each line just printed, before the run ends (the DAP adapter turns these into `output` events while the program runs).
    /// `stdout` remains the full transcript; a run without a tap behaves exactly as before.
    pub on_output: Option<Box<dyn FnMut(&str)>>,
    /// The working directory for file operations (§19.1's `files` module).
    /// Tests point it at a temp dir; the CLI leaves it at the process cwd.
    pub workdir: std::path::PathBuf,
    /// Supplies an answer when `stdin` has run out: called with the prompt and the output so far, returns `None` for end of input.
    /// The browser playground uses this to pause on each `ask` until the user types.
    /// `None` means `ask` fails with "end of input" as soon as `stdin` is empty.
    pub ask_hook: Option<AskHook>,
    rng: u64,
}

/// See [`Host::ask_hook`].
pub type AskHook = Box<dyn FnMut(&str, &[String]) -> Option<String>>;

impl Host {
    pub fn new(stdin: Vec<String>) -> Host {
        Host { stdin, stdout: Vec::new(), on_output: None, workdir: std::env::current_dir().unwrap_or_default(), ask_hook: None, rng: 0x2545_F491_4F6C_DD1D }
    }

    /// A fixed seed, for replay-determinism tests.
    pub fn with_seed(stdin: Vec<String>, seed: u64) -> Host {
        Host { stdin, stdout: Vec::new(), on_output: None, workdir: std::env::current_dir().unwrap_or_default(), ask_hook: None, rng: seed | 1 }
    }

    /// A host pinned to a working directory (file-op tests, validation projects running in a sandbox dir).
    pub fn with_workdir(stdin: Vec<String>, dir: std::path::PathBuf) -> Host {
        Host { stdin, stdout: Vec::new(), on_output: None, workdir: dir, ask_hook: None, rng: 0x2545_F491_4F6C_DD1D }
    }



    fn next_random(&mut self) -> u64 {
        // xorshift64*: deterministic, full-period, portable.
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

// The interpreter

/// The result of running a whole program.
#[derive(Debug, Clone, PartialEq)]
pub enum RunOutcome {
    /// The script completed.
    Completed,
    /// An unhandled failure left the program: the message plus, in dev builds, the rendered LOM report (the 90/10 payoff).
    Failed { message: String, report: Option<String> },
    /// A panic (13.1): a crash, rendered with its line, plus the LOM report in dev builds (26.5: any unhandled failure explains itself).
    Panicked { message: String, report: Option<String> },
}

/// The result of one `test` block (S-12).
#[derive(Debug, Clone, PartialEq)]
pub struct TestOutcome {
    pub name: String,
    pub passed: bool,
    /// Why it failed: the failure message or the rendered panic.
    pub message: Option<String>,
    /// The LOM failure report for a failed test (dev builds, 26.5): what the program was doing and where each value came from.
    pub report: Option<String>,
}

/// The fixed budget for task-run records (26.5: observability never grows without bound).
/// The profile reports what was omitted.
pub const TASK_RUN_BUDGET: usize = 256;

/// One completed `start a task` body, for `lagom profile`'s per-task view.
/// Durations are wall-clock and include the task body's own function calls; `failed` records a task failure even when `keep going` consumed it.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRun {
    pub function: String,
    pub elapsed: std::time::Duration,
    pub failed: bool,
}

/// The fixed budget for distinct functions in the profile's inclusive-time table.
/// At most this many user functions are named; the profile reports any omitted names rather than hiding truncation.
pub const FUNCTION_TIME_BUDGET: usize = 256;

/// The fixed budget for distinct functions in the profile's call-count table.
/// Counts themselves are exact; names beyond this budget are counted as omitted calls so the profile can say its view is incomplete.
pub const FUNCTION_CALL_BUDGET: usize = 256;

/// Inclusive wall-clock time spent in one called function across a profiled run.
/// `elapsed` includes callees and excludes the entry frame (`main`), matching the call-count rows.
/// A recursive function's time is counted in every active call, so this table is not additive.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionTime {
    pub function: String,
    pub elapsed: std::time::Duration,
    pub runs: u64,
}

pub struct Interp {
    pub host: Host,
    /// The LOM ring.
    /// Present only in dev builds (release records nothing: the probes are stripped by the instrument pass).
    ring: Option<EventRing>,
    /// Whether LOM probes exist in this program (dev).
    /// This drives capture.
    dev: bool,
    /// M2 sockets: this run's open listeners and connections (handles are numbers; the `NetOp` arm looks them up here).
    /// One registry per run: a REPL re-run starts fresh, like everything else the run owns.
    net: NetRegistry,
    /// Structure field names in declaration order: `FieldGet`/`FieldSet` resolve by name against this (MIR carries field names; the declaration order lives in the program table).
    struct_fields: HashMap<String, Vec<String>>,
    /// The entry frame's final named locals (`(name, type word, printed value)` in declaration order), captured when the script body returns.
    /// This is the REPL's teaching data (26.4: inferred types shown after each line); compiler temporaries (`%…`) are excluded.
    /// Values are kept in their printed form so the snapshot never roots a class object: a rooted object's last reference would never disappear and its finalizer would never run.
    /// Empty outside a run.
    entry_scope: Vec<(String, Type, String)>,
    /// The same final bindings' actual values (26.4's REPL shows the printed form; comptime needs the value itself to embed it).
    entry_values: Vec<(String, Value)>,
    /// 10.4 finalizers: class name → the `deinit <class>` function.
    deinits: HashMap<String, String>,
    /// 17.2: foreign display name → its library/symbol/signature.
    /// Calls to these names execute through `ffi` instead of `call_user`.
    foreign: HashMap<String, MirForeign>,
    /// 12.3/10.6 body-side dispatch: interface name → (class → implementing callee).
    /// A call to `iface <I> <m>` looks up the receiver's runtime class here: the vtable for "the concrete type is not known".
    iface_dispatch: HashMap<String, HashMap<String, String>>,
    /// This instance's id: drop-hook queue entries carry the id of the run that created their object, and a drain adopts only its own.
    /// Entries from an already-discarded run (the REPL re-runs per submit) die with it instead of firing inside some later session.
    id: u64,
    /// 14.2 structured tasks: the tasks this function has spawned, in spawn order, as `(closure, keep_going)`.
    /// Per-run (a script or test body is one region at a time); the join consumes the queue.
    /// Tasks spawned by different functions of one run share the queue, and the join at the innermost region drains what that region spawned.
    tasks: Vec<(Value, bool, String)>,
    /// The spawning function and synthetic body of the task currently being run, if any.
    /// The debugger uses them to label only the task's own frame, not helpers it calls; execution ignores both.
    task_owner: Option<String>,
    task_body: Option<String>,
    /// `lagom debug`'s breakpoint/step hook; `None` for every other run.
    debug: Option<Box<dyn DebugHook>>,
    /// Completed task bodies in execution order, for `lagom profile`'s per-task view, capped at [`TASK_RUN_BUDGET`].
    /// Purely observational: recording never changes task semantics.
    task_runs: Vec<TaskRun>,
    /// Task runs omitted after the budget was exhausted.
    task_runs_dropped: usize,
    /// Whether this run records per-function wall-clock time.
    /// Off for ordinary dev/debug runs (no clock read per call); `lagom profile` turns it on before the run starts.
    profile: bool,
    /// Inclusive function time for `lagom profile`, in first-call order.
    function_times: Vec<FunctionTime>,
    /// Calls not timed because the [`FUNCTION_TIME_BUDGET`] name table was already full.
    function_times_dropped: usize,
    /// Exact called-function counts when profiling; independent of the bounded LOM ring, whose oldest events are evicted on long runs.
    function_calls: Vec<(String, u64)>,
    /// Calls not counted because the [`FUNCTION_CALL_BUDGET`] name table was already full.
    function_calls_dropped: usize,
    /// Active called functions, outermost first (the entry frame `main` is implicit).
    /// Failure events snapshot it for the report's call chain.
    call_stack: Vec<String>,
}

/// The interpreter's net registry: open listeners and connections by handle.
/// Mirrors the runtime's `NetTable` exactly (same default messages, same read chunking).
/// Differential parity is a test.
#[derive(Default)]
struct NetRegistry {
    next: u64,
    listeners: HashMap<u64, (std::net::TcpListener, u16)>,
    conns: HashMap<u64, std::net::TcpStream>,
}

impl Interp {
    /// A dev-build interpreter: instruments the program (the named pass, 26.5) and captures events into a bounded ring.
    pub fn dev(prog: &mut MirProgram) -> Interp {
        instrument(prog, LomConfig::DEV);
        Interp::from_program(prog, true)
    }

    /// A release-build interpreter: instruments (to strip, idempotently) and records nothing: release builds are silent (the release-identity invariant, §26.5).
    pub fn release(prog: &mut MirProgram) -> Interp {
        instrument(prog, LomConfig::RELEASE);
        Interp::from_program(prog, false)
    }

    fn from_program(prog: &MirProgram, dev: bool) -> Interp {
        let struct_fields = prog
            .structs
            .iter()
            .map(|s| (s.name.clone(), s.fields.iter().map(|(n, _)| n.clone()).collect()))
            .collect();
        let deinits: HashMap<String, String> = prog.deinits.iter().cloned().collect();
        let iface_dispatch: HashMap<String, HashMap<String, String>> = prog
            .iface_dispatch
            .iter()
            .map(|(i, rows)| {
                (
                    i.clone(),
                    rows.iter().cloned().collect::<HashMap<String, String>>(),
                )
            })
            .collect();
        let ring = if dev { Some(EventRing::new(256)) } else { None };
        // Default runs vary: the seed comes from the clock (two runs of the same program play differently).
        // Replay-determinism is explicit: assign a `Host::with_seed` host (26.5's fixed-seed replay).
        Interp {
            host: Host::with_seed(Vec::new(), clock_seed()),
            ring,
            dev,
            net: NetRegistry::default(),
            struct_fields,
            entry_scope: Vec::new(),
            entry_values: Vec::new(),
            deinits,
            iface_dispatch,
            foreign: prog
                .foreign
                .iter()
                .cloned()
                .map(|f| (f.name.clone(), f))
                .collect(),
            id: NEXT_INTERP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            tasks: Vec::new(),
            task_owner: None,
            task_body: None,
            debug: None,
            task_runs: Vec::new(),
            task_runs_dropped: 0,
            profile: false,
            function_times: Vec::new(),
            function_times_dropped: 0,
            function_calls: Vec::new(),
            function_calls_dropped: 0,
            call_stack: Vec::new(),
        }
    }

    pub fn host(&mut self) -> &mut Host {
        &mut self.host
    }

    pub fn ring(&self) -> Option<&EventRing> {
        self.ring.as_ref()
    }

    /// Completed task bodies in execution order (wall-clock durations).
    pub fn task_runs(&self) -> &[TaskRun] {
        &self.task_runs
    }

    /// Task runs omitted after [`TASK_RUN_BUDGET`] was reached.
    pub fn task_runs_dropped(&self) -> usize {
        self.task_runs_dropped
    }

    /// Enable per-function inclusive-time recording.
    /// Must be set before `run`; ordinary dev and debug runs leave it off.
    pub fn set_profile(&mut self, on: bool) {
        self.profile = on;
    }

    /// Whether this run has the profiler's exact counters enabled.
    pub fn is_profiled(&self) -> bool {
        self.profile
    }

    /// Exact per-function call counts in first-call order.
    /// Only populated when [`Interp::set_profile`] was enabled before the run.
    pub fn function_calls(&self) -> &[(String, u64)] {
        &self.function_calls
    }

    /// Calls not counted because [`FUNCTION_CALL_BUDGET`] names were already recorded.
    pub fn function_calls_dropped(&self) -> usize {
        self.function_calls_dropped
    }

    /// Inclusive per-function time in first-call order.
    pub fn function_times(&self) -> &[FunctionTime] {
        &self.function_times
    }

    /// Calls not timed because the [`FUNCTION_TIME_BUDGET`] name table was already full.
    pub fn function_times_dropped(&self) -> usize {
        self.function_times_dropped
    }

    /// Install the debugger hook (`lagom debug`).
    /// The hook sees every instruction before it executes; anything else runs untouched.
    pub fn set_debug(&mut self, hook: Box<dyn DebugHook>) {
        self.debug = Some(hook);
    }

    /// The entry frame's final named locals, `(name, type, printed value)`, filled by the last `run` of a program with a script body (26.4's REPL data).
    /// Printed, not live: see the field docs.
    pub fn entry_scope(&self) -> &[(String, Type, String)] {
        &self.entry_scope
    }

    /// The entry frame's final named bindings as values (used by comptime to embed what the region computed).
    pub fn entry_values(&self) -> &[(String, Value)] {
        &self.entry_values
    }

    /// Run the script body (§19.1) to completion, or to the first unhandled failure/panic.
    /// `src` turns spans into line numbers for the panic format and the failure report.
    pub fn run(&mut self, prog: &MirProgram, src: &str) -> RunOutcome {
        let functions: HashMap<&str, &MirFunction> = prog
            .items
            .iter()
            .filter_map(|i| match i {
                MirItem::Function(f) => Some((f.name.as_str(), f)),
                _ => None,
            })
            .collect();

        // Only a non-empty script lowers to a `Main` item, and it is always the entry, so "no Main" simply means nothing to run.
        let main = prog
            .items
            .iter()
            .find_map(|i| match i {
                MirItem::Main(f) if f.is_entry => Some(f),
                _ => None,
            });
        let Some(main) = main else {
            return RunOutcome::Completed;
        };
        let outcome = self.call_function(main, &[], &functions);
        // 10.4: the program's last drop sweep.
        // Whether the body completed, failed, or trapped, every object still held by the entry frame drops as it unwinds and its finalizer runs here.
        // End-of-program cleanup is deterministic and never skipped.
        self.drain_deinits(&functions);
        match outcome {
            Ok(()) | Err(Exit::Return(_)) | Err(Exit::DebugStop) => RunOutcome::Completed,
            Err(Exit::Fail(message)) => {
                let report = self.ring.as_ref().map(|r| failure_report(r, &main.name, src));
                RunOutcome::Failed { message, report }
            }
            Err(Exit::Trap(t)) => {
                self.record_panic(&t.message);
                let report = self.ring.as_ref().map(|r| failure_report(r, &main.name, src));
                RunOutcome::Panicked { message: t.render(src), report }
            }
        }
    }

    /// Run every `test` block (S-12): each test is a body executed on the interpreter; a `check that` failure or any other trap fails the test.
    /// Results come back in declaration order.
    pub fn run_tests(&mut self, prog: &MirProgram, src: &str) -> Vec<TestOutcome> {
        let functions: HashMap<&str, &MirFunction> = prog
            .items
            .iter()
            .filter_map(|i| match i {
                MirItem::Function(f) => Some((f.name.as_str(), f)),
                _ => None,
            })
            .collect();
        let tests: Vec<&MirFunction> = prog
            .items
            .iter()
            .filter_map(|i| match i {
                MirItem::Test(f) => Some(f),
                _ => None,
            })
            .collect();
        let mut out = Vec::with_capacity(tests.len());
        for t in tests {
            let outcome = self.call_function(t, &[], &functions);
            out.push(match outcome {
                Ok(()) | Err(Exit::Return(_)) | Err(Exit::DebugStop) => TestOutcome {
                    name: t.name.clone(),
                    passed: true,
                    message: None,
                    report: None,
                },
                Err(Exit::Fail(message)) => TestOutcome {
                    name: t.name.clone(),
                    passed: false,
                    message: Some(message),
                    report: self
                        .ring
                        .as_ref()
                        .map(|r| failure_report(r, &t.name, src)),
                },
                Err(Exit::Trap(trap)) => {
                    self.record_panic(&trap.message);
                    TestOutcome {
                        name: t.name.clone(),
                        passed: false,
                        message: Some(trap.render(src)),
                        report: self
                            .ring
                            .as_ref()
                            .map(|r| failure_report(r, &t.name, src)),
                    }
                }
            });
        }
        out
    }

    /// Call one function with argument values.
    /// 14.2: the region join.
    /// Run every queued task to completion, in spawn order, then report the first failure that supervision did not consume (`keep going`).
    /// Deterministic by construction: one order, both backends.
    /// `Err` carries that failure message for the caller to route to its pad (catchable by `attempt`, unhandled otherwise).
    fn drain_tasks(&mut self, functions: &HashMap<&str, &MirFunction>) -> Result<(), String> {
        let tasks = std::mem::take(&mut self.tasks);
        let joined = tasks.len();
        let mut first_failure: Option<String> = None;
        for (task, keep_going, owner) in tasks {
            let Value::Closure { function, captures } = task else {
                continue;
            };
            // The uniform closure ABI: the packed args list is the synthetic function's one parameter (formals first; a zero-param task body's list is exactly its captures, which `MakeClosure` packed in formals-then-captures order... zero formals, so captures only).
            let list = Value::List(captures);
            self.record_task(LomEvent::TaskStart {
                function: function.clone(),
            });
            // Task records are dev observability, not execution state: release runs pay no clock read, and dev runs stop at a fixed budget.
            let started = self.dev.then(std::time::Instant::now);
            let previous_owner = self.task_owner.replace(owner);
            let previous_body = self.task_body.replace(function.clone());
            let outcome = self.call_user(&function, vec![list], functions);
            self.task_body = previous_body;
            self.task_owner = previous_owner;
            let failed = matches!(
                &outcome,
                CallResult::Fail(_) | CallResult::Exit(Exit::Trap(_))
            );
            self.record_task(LomEvent::TaskEnd {
                function: function.clone(),
                failed,
            });
            if let Some(started) = started {
                if self.task_runs.len() < TASK_RUN_BUDGET {
                    self.task_runs.push(TaskRun {
                        function: function.clone(),
                        elapsed: started.elapsed(),
                        failed,
                    });
                } else {
                    self.task_runs_dropped += 1;
                }
            }
            match outcome {
                CallResult::Done | CallResult::Value(_) => {}
                CallResult::Fail(msg) => {
                    if !keep_going && first_failure.is_none() {
                        first_failure = Some(msg);
                    }
                }
                CallResult::Exit(Exit::Trap(t)) => {
                    if !keep_going && first_failure.is_none() {
                        first_failure = Some(t.message);
                    }
                }
                CallResult::Exit(e) => {
                    // A task's own uncatchable exit (a `stop` escaping its body, say) would be a checker bug; treat as a trap.
                    if let Exit::Trap(t) = e {
                        if first_failure.is_none() {
                            first_failure = Some(t.message);
                        }
                    }
                }
            }
        }
        if joined > 0 {
            self.record_task(LomEvent::TaskJoin { count: joined });
        }
        match first_failure {
            Some(msg) => Err(msg),
            None => Ok(()),
        }
    }

    /// 10.4: run the finalizer bodies of every object whose last reference dropped since the last drain, in drop order.
    /// Each body is the class's receiver-first `deinit <class>` function; its receiver is rebuilt with an inert hook (`on_drop: None`) so a cleanup body can never re-arm or re-fire itself.
    /// R-20.3 guarantees the bodies cannot fail, so nothing here needs failure routing.
    /// An internal error would be a checker bug.
    fn drain_deinits(&mut self, functions: &HashMap<&str, &MirFunction>) {
        let mut queued: Vec<(u64, String, std::rc::Rc<std::cell::RefCell<Vec<Value>>>)> =
            Vec::new();
        PENDING_DEINIT.with(|q| queued.append(&mut q.borrow_mut()));
        let mine: Vec<_> = queued
            .into_iter()
            .filter(|(owner, name, _)| *owner == self.id && self.deinits.contains_key(name))
            .map(|(_, name, storage)| (name, storage))
            .collect();
        for (class, storage) in mine {
            let Some(deinit_name) = self.deinits.get(&class).cloned() else {
                continue;
            };
            let Some(f) = functions.get(deinit_name.as_str()) else {
                continue;
            };
            let receiver = Value::Object {
                name: class.clone(),
                fields: storage.clone(),
                on_drop: None,
            };
            let result = self.call_function(f, &[receiver], functions);
            debug_assert!(
                matches!(result, Ok(()) | Err(Exit::Return(_))),
                "finalizer bodies cannot fail (R-20.3) or trap"
            );
        }
    }

    fn call_function(
        &mut self,
        f: &MirFunction,
        args: &[Value],
        functions: &HashMap<&str, &MirFunction>,
    ) -> Result<(), Exit> {
        let track_frame = !f.is_entry;
        if track_frame {
            self.call_stack.push(f.name.clone());
            if self.profile {
                self.record_call(&f.name);
            }
        }
        let started = self.profile.then(std::time::Instant::now);
        let result = self.call_function_inner(f, args, functions);
        if let Some(started) = started {
            if !f.is_entry {
                let elapsed = started.elapsed();
                if let Some(record) = self
                    .function_times
                    .iter_mut()
                    .find(|record| record.function == f.name)
                {
                    record.elapsed += elapsed;
                    record.runs += 1;
                } else if self.function_times.len() < FUNCTION_TIME_BUDGET {
                    self.function_times.push(FunctionTime {
                        function: f.name.clone(),
                        elapsed,
                        runs: 1,
                    });
                } else {
                    self.function_times_dropped += 1;
                }
            }
        }
        // A trap ends the run and its report keeps the whole active stack; every other result has left this frame, so pop it.
        if track_frame && !matches!(result, Err(Exit::Trap(_))) {
            self.call_stack.pop();
        }
        result
    }

    /// Count a called function for `lagom profile`.
    /// Keeping this beside the profiled timing (rather than deriving it from the ring) is what makes the counts exact after the bounded ring starts evicting events.
    fn record_call(&mut self, function: &str) {
        if let Some(row) = self
            .function_calls
            .iter_mut()
            .find(|(name, _)| name == function)
        {
            row.1 += 1;
        } else if self.function_calls.len() < FUNCTION_CALL_BUDGET {
            self.function_calls.push((function.to_string(), 1));
        } else {
            self.function_calls_dropped += 1;
        }
    }

    fn call_function_inner(
        &mut self,
        f: &MirFunction,
        args: &[Value],
        functions: &HashMap<&str, &MirFunction>,
    ) -> Result<(), Exit> {
        // One frame: locals indexed by LocalId.
        let mut locals: Vec<Value> = vec![Value::Nothing; f.locals.len()];
        for (i, param) in f.params.iter().enumerate() {
            locals[param.0] = args.get(i).cloned().unwrap_or(Value::Nothing);
        }
        let mut pc = BlockId(0);
        loop {
            let block = f.block(pc);
            // Instruction-level failures route to this block's pad, the precomputed CFG edge (22.2).
            // `Term::Fail` carries its own target; this one covers failing `Call`/`Convert`/index ops.
            let pad = block.pad_on_fail;
            let mut jumped: Option<(BlockId, Option<String>)> = None;
            for instr in &block.instrs {
                if let Some(hook) = &mut self.debug {
                    if hook.wants(&f.name, instr.span()) {
                        let snapshot: Vec<(String, String)> = f
                            .locals
                            .iter()
                            .enumerate()
                            .filter(|(_, l)| !l.name.starts_with('%'))
                            .map(|(i, l)| {
                                (
                                    l.name.clone(),
                                    locals.get(i).cloned().unwrap_or(Value::Nothing).format(),
                                )
                            })
                            .collect();
                        let task_owner = self
                            .task_body
                            .as_deref()
                            .filter(|body| *body == f.name)
                            .and(self.task_owner.as_deref());
                        let stopped = match task_owner {
                            Some(owner) => hook.pause_task(&f.name, owner, instr.span(), &snapshot),
                            None => hook.pause(&f.name, instr.span(), &snapshot),
                        };
                        if !stopped {
                            return Err(Exit::DebugStop);
                        }
                    }
                }
                match self.exec_instr(instr, f, &mut locals, functions, pad) {
                    Step::Continue => {}
                    Step::Jump(next, msg) => {
                        jumped = Some((next, msg));
                        break;
                    }
                    Step::Exit(e) => return Err(e),
                }
            }
            if let Some((next, msg)) = jumped {
                // A failure routed mid-block: land on the pad and write the message into the pad's local (the `problem` binding), exactly what `Term::Fail` does for explicit failures.
                if let Some(m) = msg {
                    if let Some(l) =
                        f.catch_pads.iter().find(|(b, _)| *b == next).map(|(_, l)| *l)
                    {
                        locals[l.0] = Value::Text(m);
                    }
                }
                pc = next;
                continue;
            }
            // The instructions finished.
            // Run the terminator.
            // 10.4's drain point: objects dropped mid-block (an overwritten binding, a dead temporary) get their finalizers run here, while this frame's locals are still alive, so a deinit body's own drops chain in order, and a finalizer never re-enters the very statement that dropped its object.
            self.drain_deinits(functions);
            let term = block.term.clone();
            match term {
                Term::Goto(t) => pc = t,
                Term::Branch { cond, then, otherwise } => {
                    let c = self.read(&cond, &locals);
                    match c {
                        Value::Boolean(b) => pc = if b { then } else { otherwise },
                        other => {
                            return Err(Exit::Trap(Trap {
                                message: format!(
                                    "a condition must be true or false, but this is {}.",
                                    other.format()
                                ),
                                span: Span::default(),
                            }))
                        }
                    }
                }
                Term::Break { target } => pc = target,
                Term::Continue { target } => pc = target,
                Term::Return { value } => {
                    let v = self.read(&value, &locals);
                    // The script body's final scope is the REPL's teaching data (26.4): one snapshot per run, temporaries out.
                    if f.is_entry {
                        self.entry_scope = f
                            .locals
                            .iter()
                            .enumerate()
                            .filter(|(_, l)| !l.name.starts_with('%'))
                            .map(|(i, l)| {
                                let lv = locals
                                    .get(i)
                                    .cloned()
                                    .unwrap_or(Value::Nothing)
                                    .format();
                                (l.name.clone(), l.ty.clone(), lv)
                            })
                            .collect();
                        self.entry_values = f
                            .locals
                            .iter()
                            .enumerate()
                            .filter(|(_, l)| !l.name.starts_with('%'))
                            .map(|(i, l)| {
                                (
                                    l.name.clone(),
                                    locals.get(i).cloned().unwrap_or(Value::Nothing),
                                )
                            })
                            .collect();
                    }
                    return Err(Exit::Return(v));
                }
                Term::Fail { message, catch, .. } => {
                    let m = self.read(&message, &locals);
                    let m = match m {
                        Value::Text(s) => s,
                        other => other.format(),
                    };
                    // LOM recording for explicit failures is owned by the EventFail probe the instrument pass inserted before this terminator (26.5); recording here too would double-count every fail.
                    match catch {
                        Some(pad_id) => {
                            // Land on the pad: write the caught message into the pad's local (the `problem` binding).
                            if let Some(l) =
                                f.catch_pads.iter().find(|(b, _)| *b == pad_id).map(|(_, l)| *l)
                            {
                                locals[l.0] = Value::Text(m);
                            }
                            pc = pad_id;
                        }
                        None => return Err(Exit::Fail(m)),
                    }
                }
                Term::Unreachable => {
                    // The verifier rejects this in finished programs.
                    return Err(Exit::Trap(Trap {
                        message: "internal: reached an unterminated block".to_string(),
                        span: Span::default(),
                    }));
                }
            }
        }
    }

    /// Read an operand.
    /// Locals are in range by construction (the verifier checks id density), so this cannot fail.
    fn read(&self, op: &Operand, locals: &[Value]) -> Value {
        match op {
            Operand::Int(v) => Value::Number(*v),
            Operand::Float(v) => Value::Decimal(*v),
            Operand::Text(s) => Value::Text(s.clone()),
            Operand::Bool(b) => Value::Boolean(*b),
            Operand::Nothing => Value::Nothing,
            Operand::Local(id) => locals.get(id.0).cloned().unwrap_or(Value::Nothing),
        }
    }

    fn record_fail(&mut self, message: &str) {
        let function = self
            .call_stack
            .last()
            .cloned()
            .unwrap_or_else(|| "main".to_string());
        let stack = self.call_stack.clone();
        if let Some(ring) = &mut self.ring {
            ring.push(LomEvent::Failure {
                message: message.to_string(),
                function,
                stack,
            });
        }
    }

    /// A trap records its failure exactly like the native runtime's report boundary: only when the ring does not already end with a failure.
    fn record_panic(&mut self, message: &str) {
        let function = self
            .call_stack
            .last()
            .cloned()
            .unwrap_or_else(|| "main".to_string());
        let stack = self.call_stack.clone();
        if let Some(ring) = &mut self.ring {
            if !matches!(ring.events().last(), Some(LomEvent::Failure { .. })) {
                ring.push(LomEvent::Failure {
                    message: message.to_string(),
                    function,
                    stack,
                });
            }
        }
    }

    fn record_entry(&mut self, function: &str, args: &[(String, String)]) {
        if let Some(ring) = &mut self.ring {
            ring.push(LomEvent::FunctionEntry {
                function: function.to_string(),
                args: args.to_vec(),
            });
        }
    }

    fn record_exit(&mut self, function: &str, value: &str) {
        if let Some(ring) = &mut self.ring {
            ring.push(LomEvent::FunctionExit {
                function: function.to_string(),
                value: value.to_string(),
            });
        }
    }

    fn record_bind(&mut self, name: &str, value: &str, site: usize) {
        if let Some(ring) = &mut self.ring {
            ring.push(LomEvent::Bind { name: name.to_string(), value: value.to_string(), site });
        }
    }

    /// Task lifecycle events (doc 06 §10) share the LOM ring with function and binding events; release runs have no ring and record nothing.
    fn record_task(&mut self, event: LomEvent) {
        if let Some(ring) = &mut self.ring {
            ring.push(event);
        }
    }

    // the instruction step

    #[allow(clippy::too_many_lines)]
    fn exec_instr(
        &mut self,
        instr: &Instr,
        _f: &MirFunction,
        locals: &mut Vec<Value>,
        functions: &HashMap<&str, &MirFunction>,
        pad: Option<BlockId>,
    ) -> Step {
        match instr {
            Instr::Copy { dest, value, .. } => {
                let v = self.read(value, locals);
                // Dev LOM: binding provenance is recorded by the EventBind probes the instrument pass inserted (26.5); the Copy itself stays silent, or every bind would be recorded twice.
                locals[dest.0] = v;
                Step::Continue
            }
            Instr::Unary { dest, op, operand, span } => {
                let v = self.read(operand, locals);
                locals[dest.0] = match (op, v) {
                    (UnOp::Neg, Value::Number(n)) => match n.checked_neg() {
                        Some(x) => Value::Number(x),
                        None => return Step::Exit(Exit::Trap(overflow(*span))),
                    },
                    (UnOp::Neg, Value::Decimal(d)) => Value::Decimal(-d),
                    (UnOp::Not, Value::Boolean(b)) => Value::Boolean(!b),
                    (_, v) => {
                        return Step::Exit(Exit::Trap(Trap {
                            message: format!("this operation cannot apply to {}.", v.format()),
                            span: *span,
                        }))
                    }
                };
                Step::Continue
            }
            Instr::Binary { dest, op, left, right, span } => {
                let l = self.read(left, locals);
                let r = self.read(right, locals);
                match binop(*op, l, r, *span) {
                    Ok(v) => {
                        locals[dest.0] = v;
                        Step::Continue
                    }
                    Err(e) => Step::Exit(e),
                }
            }
            Instr::Call { dest, callee, args, .. } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.read(a, locals));
                }
                // 17.2: a declared C function is a foreign call, not a lookup in this program's function table.
                if let Some(sig) = self.foreign.get(callee).cloned() {
                    return match ffi::call(&sig, &vals) {
                        Ok(v) => {
                            locals[dest.0] = v;
                            Step::Continue
                        }
                        Err(msg) => {
                            self.record_fail(&msg);
                            route_fail(msg, pad)
                        }
                    };
                }
                match self.call_user(callee, vals, functions) {
                    CallResult::Done => {
                        locals[dest.0] = Value::Nothing;
                        Step::Continue
                    }
                    CallResult::Value(v) => {
                        locals[dest.0] = v;
                        Step::Continue
                    }
                    CallResult::Fail(msg) => {
                        self.record_fail(&msg);
                        route_fail(msg, pad)
                    }
                    CallResult::Exit(e) => Step::Exit(e),
                }
            }
            Instr::Say { value, .. } => {
                let v = self.read(value, locals);
                let line = v.format();
                self.host.stdout.push(line.clone());
                if let Some(sink) = &mut self.host.on_output {
                    sink(&line);
                }
                Step::Continue
            }
            Instr::Ask { dest, question, span } => {
                let q = self.read(question, locals);
                // The prompt prints (7.1's visible question), then one answer is consumed: a preset stdin line, or else the ask hook.
                let prompt = q.format();
                let transcript_before = if self.host.stdin.is_empty() { self.host.stdout.clone() } else { Vec::new() };
                self.host.stdout.push(prompt.clone());
                if let Some(sink) = &mut self.host.on_output {
                    sink(&prompt);
                }
                let answer = match self.host.stdin.pop_front_line() {
                    Some(line) => Some(line),
                    None => match self.host.ask_hook.as_mut() {
                        Some(hook) => hook(&prompt, &transcript_before),
                        None => None,
                    },
                };
                match answer {
                    Some(line) => {
                        locals[dest.0] = Value::Text(line);
                        Step::Continue
                    }
                    None => Step::Exit(Exit::Trap(Trap {
                        message: "`ask` reached the end of input.".to_string(),
                        span: *span,
                    })),
                }
            }
            Instr::StructNew { dest, name, fields, .. } => {
                let mut vals = Vec::with_capacity(fields.len());
                for (_, op) in fields {
                    vals.push(self.read(op, locals));
                }
                locals[dest.0] = Value::Struct { name: name.clone(), fields: vals };
                Step::Continue
            }
            Instr::ObjectNew { dest, name, fields, .. } => {
                let mut vals = Vec::with_capacity(fields.len());
                for (_, op) in fields {
                    vals.push(self.read(op, locals));
                }
                // 10.4: the finalizer hook rides the object.
                // The hook keeps the storage alive; when the LAST outer handle drops, the hook's Drop queues `(class, storage)` for the VM's drain.
                let fields_rc = std::rc::Rc::new(std::cell::RefCell::new(vals));
                let hook = std::rc::Rc::new(DropHook {
                    name: name.clone(),
                    fields: fields_rc.clone(),
                    owner: self.id,
                });
                locals[dest.0] = Value::Object {
                    name: name.clone(),
                    fields: fields_rc,
                    on_drop: Some(hook),
                };
                Step::Continue
            }
            Instr::FieldGet { dest, base, field, field_span, .. } => {
                let b = self.read(base, locals);
                match b {
                    Value::Struct { fields, name } => match self.field_index(&name, field) {
                        Some(i) => {
                            locals[dest.0] = fields.into_iter().nth(i).unwrap_or(Value::Nothing);
                            Step::Continue
                        }
                        None => Step::Exit(Exit::Trap(Trap {
                            message: format!("`{name}` has no field `{field}`."),
                            span: *field_span,
                        })),
                    },
                    // A class reference reads through the shared object.
                    Value::Object { name, fields, .. } => match self.field_index(&name, field) {
                        Some(i) => {
                            locals[dest.0] = fields.borrow().get(i).cloned().unwrap_or(Value::Nothing);
                            Step::Continue
                        }
                        None => Step::Exit(Exit::Trap(Trap {
                            message: format!("`{name}` has no field `{field}`."),
                            span: *field_span,
                        })),
                    },
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`of` reads a structure's field, but this is {}.",
                            other.format()
                        ),
                        span: *field_span,
                    })),
                }
            }
            Instr::FieldSet { base, field, value, span, .. } => {
                // Structural mutation needs the base local (a value read would mutate a copy).
                // Place paths lower to base locals.
                let base_id = match base {
                    Operand::Local(id) => *id,
                    other => {
                        let v = self.read(other, locals);
                        return Step::Exit(Exit::Trap(Trap {
                            message: format!("cannot assign into {}.", v.format()),
                            span: *span,
                        }));
                    }
                };
                let v = self.read(value, locals);
                match &mut locals[base_id.0] {
                    Value::Struct { fields, name } => match self.field_index(name, field) {
                        Some(i) => {
                            fields[i] = v;
                            Step::Continue
                        }
                        None => Step::Exit(Exit::Trap(Trap {
                            message: format!("`{name}` has no field `{field}`."),
                            span: *span,
                        })),
                    },
                    // A class reference writes through the shared object: the local holds a clone of the Rc, so every alias sees the new field value (9.3's reference semantics).
                    Value::Object { name, fields, .. } => {
                        let fields = fields.clone();
                        let name = name.clone();
                        match self.field_index(&name, field) {
                            Some(i) => {
                                let mut cells = fields.borrow_mut();
                                if i < cells.len() {
                                    cells[i] = v;
                                    Step::Continue
                                } else {
                                    Step::Exit(Exit::Trap(Trap {
                                        message: format!("`{name}` has no field `{field}`."),
                                        span: *span,
                                    }))
                                }
                            }
                            None => Step::Exit(Exit::Trap(Trap {
                                message: format!("`{name}` has no field `{field}`."),
                                span: *span,
                            })),
                        }
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`of` assigns a structure's field, but this is {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::IndexGet { dest, base, index, span } => {
                let b = self.read(base, locals);
                let i = self.read(index, locals);
                match (b, i) {
                    (Value::List(items), Value::Number(n)) => match index_of(items.len(), n, *span)
                    {
                        Ok(ix) => {
                            locals[dest.0] = items[ix].clone();
                            Step::Continue
                        }
                        Err(t) => route_index_error(t, pad),
                    },
                    (Value::Text(s), Value::Number(n)) => {
                        // §7.7: `greeting at 2` selects the Unicode code point by position (0-based, like list indexing).
                        let chars: Vec<char> = s.chars().collect();
                        match index_of(chars.len(), n, *span) {
                            Ok(ix) => {
                                locals[dest.0] = Value::Text(chars[ix].to_string());
                                Step::Continue
                            }
                            Err(t) => route_index_error(t, pad),
                        }
                    }
                    (Value::Map(entries), key) => {
                        // A map read of a missing key gives `nothing` (S-13/D-34's option-shaped absence).
                        locals[dest.0] = entries
                            .iter()
                            .find(|(k, _)| values_equal(k, &key))
                            .map(|(_, v)| v.clone())
                            .unwrap_or(Value::Nothing);
                        Step::Continue
                    }
                    (b, i) => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`at` reads a list, a map, or text, but {} at {} is not one.",
                            b.format(),
                            i.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::MapEntryAt { dest, map, index, span } => {
                let m = self.read(map, locals);
                let i = self.read(index, locals);
                match (m, i) {
                    (Value::Map(entries), Value::Number(n)) => {
                        match index_of(entries.len(), n, *span) {
                            Ok(ix) => {
                                let (k, v) = &entries[ix];
                                locals[dest.0] = Value::Pair(
                                    Box::new(k.clone()),
                                    Box::new(v.clone()),
                                );
                                Step::Continue
                            }
                            Err(t) => route_index_error(t, pad),
                        }
                    }
                    (m, i) => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "map iteration needs a map and a position, but got {} at {}.",
                            m.format(),
                            i.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::IndexSet { base, index, value, span } => {
                let base_id = match base {
                    Operand::Local(id) => *id,
                    other => {
                        let v = self.read(other, locals);
                        return Step::Exit(Exit::Trap(Trap {
                            message: format!("cannot assign into {}.", v.format()),
                            span: *span,
                        }));
                    }
                };
                let i = self.read(index, locals);
                let v = self.read(value, locals);
                match (&mut locals[base_id.0], i) {
                    (Value::List(items), Value::Number(n)) => match index_of(items.len(), n, *span)
                    {
                        Ok(ix) => {
                            items[ix] = v;
                            Step::Continue
                        }
                        Err(t) => route_index_error(t, pad),
                    },
                    (Value::Map(entries), key) => {
                        match entries.iter_mut().find(|(k, _)| values_equal(k, &key)) {
                            Some(slot) => slot.1 = v,
                            None => entries.push((key, v)),
                        }
                        Step::Continue
                    }
                    (b, i) => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`at` assigns into a list or a map, but {} at {} is not one.",
                            b.format(),
                            i.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::ListNew { dest, elements, .. } => {
                let mut vals = Vec::with_capacity(elements.len());
                for e in elements {
                    vals.push(self.read(e, locals));
                }
                locals[dest.0] = Value::List(vals);
                Step::Continue
            }
            Instr::MapNew { dest, entries, .. } => {
                let mut kvs = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    let kv = self.read(k, locals);
                    let vv = self.read(v, locals);
                    kvs.push((kv, vv));
                }
                locals[dest.0] = Value::Map(kvs);
                Step::Continue
            }
            Instr::PairNew { dest, first, second, .. } => {
                let a = self.read(first, locals);
                let b = self.read(second, locals);
                locals[dest.0] = Value::Pair(Box::new(a), Box::new(b));
                Step::Continue
            }
            Instr::Format { dest, parts, .. } => {
                let mut out = String::new();
                for p in parts {
                    match p {
                        FormatPart::Lit(s) => out.push_str(s),
                        FormatPart::Value(op) => {
                            let v = self.read(op, locals);
                            let _ = write!(out, "{}", v.format());
                        }
                    }
                }
                locals[dest.0] = Value::Text(out);
                Step::Continue
            }
            Instr::Convert { dest, conv, value, .. } => {
                let v = self.read(value, locals);
                match convert(*conv, v) {
                    ConvertOutcome::Value(v) => {
                        locals[dest.0] = v;
                        Step::Continue
                    }
                    ConvertOutcome::Fail(msg) => {
                        self.record_fail(&msg);
                        route_fail(msg, pad)
                    }
                }
            }
            Instr::Random { dest, lo, hi, span } => {
                let l = self.read(lo, locals);
                let h = self.read(hi, locals);
                match (l, h) {
                    (Value::Number(lo), Value::Number(hi)) => {
                        if hi < lo {
                            Step::Exit(Exit::Trap(Trap {
                                message: format!(
                                    "`random from {lo} to {hi}` has its bounds reversed."
                                ),
                                span: *span,
                            }))
                        } else {
                            let span_len = (hi - lo) as u64 + 1;
                            let r = self.host.next_random() % span_len;
                            locals[dest.0] = Value::Number(lo + r as i64);
                            Step::Continue
                        }
                    }
                    _ => Step::Exit(Exit::Trap(Trap {
                        message: "`random from … to …` needs two numbers.".to_string(),
                        span: *span,
                    })),
                }
            }
            Instr::FirstOf { dest, list, span } => {
                let l = self.read(list, locals);
                match l {
                    Value::List(items) => {
                        locals[dest.0] = items.into_iter().next().unwrap_or(Value::Nothing);
                        Step::Continue
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!("`first of` needs a list, but this is {}.", other.format()),
                        span: *span,
                    })),
                }
            }
            Instr::SizeOf { dest, value, span } => {
                let v = self.read(value, locals);
                locals[dest.0] = match v {
                    Value::List(items) => Value::Number(items.len() as i64),
                    Value::Map(entries) => Value::Number(entries.len() as i64),
                    Value::Text(s) => Value::Number(s.chars().count() as i64),
                    other => {
                        return Step::Exit(Exit::Trap(Trap {
                            message: format!(
                                "`size of` needs a list, map, or text, but this is {}.",
                                other.format()
                            ),
                            span: *span,
                        }))
                    }
                };
                Step::Continue
            }
            Instr::Join { dest, list, span } => {
                let l = self.read(list, locals);
                match l {
                    Value::List(items) => {
                        let parts: Vec<String> = items.iter().map(Value::format).collect();
                        locals[dest.0] = Value::Text(parts.join(""));
                        Step::Continue
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`join` needs a list of text, but this is {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::TextOp { dest, op, value, span } => {
                let v = self.read(value, locals);
                match v {
                    Value::Text(s) => {
                        locals[dest.0] = Value::Text(match op {
                            TextOp::Uppercase => s.to_uppercase(),
                            TextOp::Lowercase => s.to_lowercase(),
                            TextOp::Trim => s.trim().to_string(),
                        });
                        Step::Continue
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "this text operation needs text, but got {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::MathOp { dest, op, value, span } => {
                let v = self.read(value, locals);
                locals[dest.0] = match (op, v) {
                    (MathOp::SquareRoot, Value::Number(n)) => Value::Decimal((n as f64).sqrt()),
                    (MathOp::SquareRoot, Value::Decimal(d)) => Value::Decimal(d.sqrt()),
                    (MathOp::Floor, Value::Decimal(d)) => Value::Number(d.floor() as i64),
                    (MathOp::Floor, Value::Number(n)) => Value::Number(n),
                    (_, other) => {
                        return Step::Exit(Exit::Trap(Trap {
                            message: format!(
                                "this math operation needs a number or decimal, but got {}.",
                                other.format()
                            ),
                            span: *span,
                        }))
                    }
                };
                Step::Continue
            }
            Instr::Check { value, cmp, context, span } => {
                let v = self.read(value, locals);
                if matches!(v, Value::Boolean(true)) {
                    return Step::Continue;
                }
                // G-4: render the comparison, naming both sides.
                let detail = match cmp {
                    Some((op, l, r)) => {
                        let lv = self.read(l, locals);
                        let rv = self.read(r, locals);
                        format!(
                            "check failed: {} (left = {}, right = {})",
                            cmp_text(*op),
                            lv.format(),
                            rv.format()
                        )
                    }
                    None => "check failed".to_string(),
                };
                // A property failure names the sampled inputs that broke it.
                let detail = if context.is_empty() {
                    detail
                } else {
                    let sampled: Vec<String> = context
                        .iter()
                        .map(|(name, op)| {
                            format!("{name} = {}", self.read(op, locals).format())
                        })
                        .collect();
                    format!("{detail} (counterexample: {})", sampled.join(", "))
                };
                Step::Exit(Exit::Trap(Trap { message: detail, span: *span }))
            }

            // LOM probes: record and continue (dev only; release has none, the instrument pass strips them) M1 instructions (kinds/match, options, closures, combinators, files, JSON; 7.12/8.5/11/19.1)
            Instr::VariantTag { dest, value, .. } => {
                // The scrutinee's variant name: a struct value named by the variant; the `nothing` sentinel is the option tag (8.5); any other value IS `something` (D-34's value-or-nothing).
                let v = self.read(value, locals);
                let tag = match v {
                    Value::Struct { name, .. } => name,
                    Value::Nothing => "nothing".to_string(),
                    _ => "something".to_string(),
                };
                locals[dest.0] = Value::Text(tag);
                Step::Continue
            }
            Instr::PairGet { dest, pair, second, span } => {
                let p = self.read(pair, locals);
                match p {
                    Value::Pair(a, b) => {
                        locals[dest.0] = if *second { *b } else { *a };
                        Step::Continue
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "this destructure needs a pair, but this is {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::MakeClosure { dest, function, captures, .. } => {
                let mut caps = Vec::with_capacity(captures.len());
                for c in captures {
                    caps.push(self.read(c, locals));
                }
                locals[dest.0] = Value::Closure { function: function.clone(), captures: caps };
                Step::Continue
            }
            Instr::CallClosure { dest, f, args, span } => {
                let fv = self.read(f, locals);
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.read(a, locals));
                }
                match fv {
                    Value::Closure { function, captures } => {
                        // The uniform closure ABI: formals first, captures after, packed into one args list that is the synthetic function's single parameter.
                        let mut packed = vals;
                        packed.extend(captures);
                        let list = Value::List(packed);
                        match self.call_user(&function, vec![list], functions) {
                            CallResult::Done => {
                                locals[dest.0] = Value::Nothing;
                                Step::Continue
                            }
                            CallResult::Value(v) => {
                                locals[dest.0] = v;
                                Step::Continue
                            }
                            CallResult::Fail(msg) => {
                                self.record_fail(&msg);
                                route_fail(msg, pad)
                            }
                            CallResult::Exit(e) => Step::Exit(e),
                        }
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`call` applies a function value, but this is {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            // 14.2: spawn queues the closure; the join (DrainTasks) runs it.
            Instr::SpawnTask { f, keep_going, span } => {
                let fv = self.read(f, locals);
                match fv {
                    Value::Closure { ref function, .. } => {
                        let function = function.clone();
                        let owner = self
                            .call_stack
                            .last()
                            .cloned()
                            .unwrap_or_else(|| "main".to_string());
                        self.record_task(LomEvent::TaskSpawn {
                            function,
                            owner: owner.clone(),
                            keep_going: *keep_going,
                        });
                        self.tasks.push((fv, *keep_going, owner));
                        Step::Continue
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`start a task` needs a task body, but got {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            // 14.2: the join.
            // Run every queued task to completion in spawn order, then re-raise the first failure that supervision did not consume (`keep going`).
            // Deterministic: one order, shared by both backends.
            Instr::DrainTasks { .. } => match self.drain_tasks(functions) {
                Ok(()) => Step::Continue,
                Err(msg) => {
                    self.record_fail(&msg);
                    route_fail(msg, pad)
                }
            },
            // 14.3: send queues a deep copy (values cross the boundary).
            Instr::SendChannel { value, channel, span } => {
                let v = self.read(value, locals);
                let c = self.read(channel, locals);
                match c {
                    Value::Channel(q) => {
                        q.borrow_mut().push(v);
                        Step::Continue
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`send … to` needs a channel, but this is {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            // 14.3: receive dequeues; on empty, the join barrier runs first (waiting for the region's remaining tasks).
            // If the channel is still empty, the receive fails with `receive from an empty channel`.
            Instr::ReceiveChannel { dest, channel, span } => {
                let c = self.read(channel, locals);
                match c {
                    Value::Channel(q) => {
                        if q.borrow().is_empty() {
                            // The empty-wait rule: join the region's remaining tasks, then look again.
                            match self.drain_tasks(functions) {
                                Ok(()) => {}
                                Err(msg) => {
                                    self.record_fail(&msg);
                                    return route_fail(msg, pad);
                                }
                            }
                        }
                        let next = q.borrow_mut().pop();
                        match next {
                            Some(v) => {
                                locals[dest.0] = v;
                                Step::Continue
                            }
                            None => {
                                let msg = String::from("receive from an empty channel");
                                self.record_fail(&msg);
                                route_fail(msg, pad)
                            }
                        }
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`receive from` needs a channel, but this is {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            // 14.3: the channel construction.
            Instr::NewChannel { dest, .. } => {
                locals[dest.0] = Value::Channel(Default::default());
                Step::Continue
            }
            Instr::MapList { dest, list, f, span }
            | Instr::KeepList { dest, list, f, span } => {
                let l = self.read(list, locals);
                let fv = self.read(f, locals);
                let is_map = matches!(instr, Instr::MapList { .. });
                match (l, fv) {
                    (Value::List(items), fv @ Value::Closure { .. }) => {
                        let mut out = Vec::with_capacity(items.len());
                        for item in items {
                            match self.call_closure_1(&fv, item.clone(), functions, pad) {
                                Ok(v) => {
                                    // `keep` filters on truthiness of the predicate's boolean (11.2).
                                    if is_map {
                                        out.push(v);
                                    } else if matches!(v, Value::Boolean(true)) {
                                        out.push(item);
                                    }
                                }
                                Err(e) => return Step::Exit(e),
                            }
                        }
                        locals[dest.0] = Value::List(out);
                        Step::Continue
                    }
                    (Value::List(_), other) => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`{}` needs a function value, but got {}.",
                            if is_map { "map" } else { "keep" },
                            other.format()
                        ),
                        span: *span,
                    })),
                    (other, _) => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`{}` needs a list, but this is {}.",
                            if is_map { "map" } else { "keep" },
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::CombineList { dest, list, start, f, span } => {
                let l = self.read(list, locals);
                let acc0 = self.read(start, locals);
                let fv = self.read(f, locals);
                match (l, fv) {
                    (Value::List(items), fv @ Value::Closure { .. }) => {
                        let mut acc = acc0;
                        for item in items {
                            match self.call_closure_2(&fv, acc, item, functions, pad) {
                                Ok(v) => acc = v,
                                Err(e) => return Step::Exit(e),
                            }
                        }
                        locals[dest.0] = acc;
                        Step::Continue
                    }
                    (Value::List(_), other) => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`combine` needs a function value, but got {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                    (other, _) => Step::Exit(Exit::Trap(Trap {
                        message: format!("`combine` needs a list, but this is {}.", other.format()),
                        span: *span,
                    })),
                }
            }
            Instr::SplitText { dest, text, sep, span } => {
                let t = self.read(text, locals);
                let s = self.read(sep, locals);
                match (t, s) {
                    (Value::Text(t), Value::Text(sep)) => {
                        if sep.is_empty() {
                            Step::Exit(Exit::Trap(Trap {
                                message: "`split` needs a non-empty separator.".to_string(),
                                span: *span,
                            }))
                        } else {
                            let parts = t.split(sep.as_str()).map(|p| Value::Text(p.to_string())).collect();
                            locals[dest.0] = Value::List(parts);
                            Step::Continue
                        }
                    }
                    _ => Step::Exit(Exit::Trap(Trap {
                        message: "`split` needs two texts.".to_string(),
                        span: *span,
                    })),
                }
            }
            Instr::SortList { dest, list, span } => {
                let l = self.read(list, locals);
                match l {
                    Value::List(mut items) => {
                        let sorted = items.sort_by(|a, b| value_order(a, b));
                        let _ = sorted;
                        locals[dest.0] = Value::List(items);
                        Step::Continue
                    }
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!("`sort` needs a list, but this is {}.", other.format()),
                        span: *span,
                    })),
                }
            }
            Instr::JsonParse { dest, text, span } => {
                let t = self.read(text, locals);
                match t {
                    Value::Text(s) => match json_parse(s.trim()) {
                        Ok(v) => {
                            locals[dest.0] = v;
                            Step::Continue
                        }
                        Err(msg) => {
                            let msg = format!("this text is not valid JSON: {msg}");
                            self.record_fail(&msg);
                            route_fail(msg, pad)
                        }
                    },
                    other => Step::Exit(Exit::Trap(Trap {
                        message: format!(
                            "`json from` needs text, but got {}.",
                            other.format()
                        ),
                        span: *span,
                    })),
                }
            }
            Instr::JsonFormat { dest, value, .. } => {
                let v = self.read(value, locals);
                locals[dest.0] = Value::Text(json_format(&v));
                Step::Continue
            }
            Instr::FileOp { dest, op, a, b, span } => {
                match self.file_op(*op, *dest, a, b.as_ref(), locals, *span, pad) {
                    Ok(()) => Step::Continue,
                    Err(FileOutcome::Fail(msg)) => {
                        self.record_fail(&msg);
                        route_fail(msg, pad)
                    }
                    Err(FileOutcome::Trap(t)) => Step::Exit(Exit::Trap(t)),
                }
            }
            Instr::NetOp { dest, op, a, b, span } => {
                // Same routing as the file ops: a network failure is an error value (13.1/S-10); a misuse is a trap.
                match self.net_op(*op, *dest, a, b.as_ref(), locals, *span, pad) {
                    Ok(()) => Step::Continue,
                    Err(FileOutcome::Fail(msg)) => {
                        self.record_fail(&msg);
                        route_fail(msg, pad)
                    }
                    Err(FileOutcome::Trap(t)) => Step::Exit(Exit::Trap(t)),
                }
            }

            Instr::EventFunctionEntry { function, args } => {
                if self.dev {
                    let mut rendered: Vec<(String, String)> = Vec::with_capacity(args.len());
                    for (n, op) in args {
                        let v = self.read(op, locals);
                        rendered.push((n.clone(), v.format()));
                    }
                    self.record_entry(function, &rendered);
                }
                Step::Continue
            }
            Instr::EventFunctionExit { function, value } => {
                if self.dev {
                    let v = self.read(value, locals);
                    self.record_exit(function, &v.format());
                }
                Step::Continue
            }
            Instr::EventBind { name, value, site } => {
                if self.dev {
                    let v = self.read(value, locals);
                    self.record_bind(name, &v.format(), site.start);
                }
                Step::Continue
            }
            Instr::EventFail { message } => {
                if self.dev {
                    let m = self.read(message, locals);
                    self.record_fail(&m.format());
                }
                Step::Continue
            }
        }
    }

    fn field_index(&self, struct_name: &str, field: &str) -> Option<usize> {
        self.struct_fields.get(struct_name)?.iter().position(|f| f == field)
    }

    /// Call a closure value with one argument (the combinators' element lambda).
    /// A failing closure body propagates like any call (13.1).
    fn call_closure_1(
        &mut self,
        f: &Value,
        arg: Value,
        functions: &HashMap<&str, &MirFunction>,
        pad: Option<BlockId>,
    ) -> Result<Value, Exit> {
        let Value::Closure { function, captures } = f else {
            return Err(Exit::Trap(Trap {
                message: "internal: combinator called with a non-closure".to_string(),
                span: Span::default(),
            }));
        };
        let mut packed = vec![arg];
        packed.extend(captures.clone());
        match self.call_user(function, vec![Value::List(packed)], functions) {
            CallResult::Done => Ok(Value::Nothing),
            CallResult::Value(v) => Ok(v),
            CallResult::Fail(msg) => {
                self.record_fail(&msg);
                match pad {
                    // Inside an attempt the failure composes (13.1); in a combinator loop with no pad it exits the frame.
                    Some(_) => Ok(Value::Nothing),
                    None => Err(Exit::Fail(msg)),
                }
            }
            CallResult::Exit(e) => Err(e),
        }
    }

    /// Call a closure value with two arguments (the (accumulator, element) step of `combine`; 11.2's fold shape).
    fn call_closure_2(
        &mut self,
        f: &Value,
        a: Value,
        b: Value,
        functions: &HashMap<&str, &MirFunction>,
        pad: Option<BlockId>,
    ) -> Result<Value, Exit> {
        let Value::Closure { function, captures } = f else {
            return Err(Exit::Trap(Trap {
                message: "internal: combinator called with a non-closure".to_string(),
                span: Span::default(),
            }));
        };
        let mut packed = vec![a, b];
        packed.extend(captures.clone());
        match self.call_user(function, vec![Value::List(packed)], functions) {
            CallResult::Done => Ok(Value::Nothing),
            CallResult::Value(v) => Ok(v),
            CallResult::Fail(msg) => {
                self.record_fail(&msg);
                match pad {
                    Some(_) => Ok(Value::Nothing),
                    None => Err(Exit::Fail(msg)),
                }
            }
            CallResult::Exit(e) => Err(e),
        }
    }

    /// One network operation (M2's sockets/HTTP surface).
    /// Handles are numbers; every op except `Port`/`Close` can fail (13.1), and the failure value is the message text (S-10).
    /// Message texts mirror the runtime's `rt_net_op` exactly.
    /// Differential parity is a test.
    #[allow(clippy::too_many_arguments)]
    fn net_op(
        &mut self,
        op: NetOp,
        dest: LocalId,
        a: &Operand,
        b: Option<&Operand>,
        locals: &mut Vec<Value>,
        span: Span,
        _pad: Option<BlockId>,
    ) -> Result<(), FileOutcome> {
        use std::io::{Read as _, Write};
        let a_v = self.read(a, locals);
        match op {
            NetOp::Listen => {
                // `open listener at <port>`: bind.
                // The bound port rides the registry handle (`port of` reads it back).
                let port = self.number_arg(&a_v, "open listener", "the port", span)? as u16;
                match std::net::TcpListener::bind(("0.0.0.0", port)) {
                    Ok(l) => {
                        let bound = l.local_addr().map(|a| a.port()).unwrap_or(port);
                        self.net.next += 1;
                        let h = self.net.next;
                        self.net.listeners.insert(h, (l, bound));
                        locals[dest.0] = Value::Number(h as i64);
                        Ok(())
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Err(
                        FileOutcome::Fail(
                            "network operations need the installed build; the browser cannot open sockets yet."
                                .to_string(),
                        ),
                    ),
                    Err(e) => Err(FileOutcome::Fail(format!(
                        "could not listen at port {port}: {}.",
                        e.kind()
                    ))),
                }
            }
            NetOp::Port => {
                // `port of <listener>`: the port actually bound.
                let h = self.number_arg(&a_v, "port of", "the listener", span)?;
                match self.net.listeners.get(&h) {
                    Some((_, bound)) => {
                        locals[dest.0] = Value::Number(*bound as i64);
                        Ok(())
                    }
                    None => Err(FileOutcome::Trap(Trap {
                        message: format!("that is not an open listener: {h}."),
                        span,
                    })),
                }
            }
            NetOp::Accept => {
                // `expect connection from <listener>`: block until a client arrives; the connection gets the next handle.
                let h = self.number_arg(&a_v, "expect connection from", "the listener", span)?;
                let listener = match self.net.listeners.get(&h) {
                    Some(l) => l.0.try_clone(),
                    None => {
                        return Err(FileOutcome::Trap(Trap {
                            message: format!("that is not an open listener: {h}."),
                            span,
                        }));
                    }
                };
                match listener.and_then(|l| l.accept()) {
                    Ok((stream, _)) => {
                        self.net.next += 1;
                        let ch = self.net.next;
                        self.net.conns.insert(ch, stream);
                        locals[dest.0] = Value::Number(ch as i64);
                        Ok(())
                    }
                    Err(e) => Err(FileOutcome::Fail(format!(
                        "could not accept a connection on listener {h}: {}.",
                        e.kind()
                    ))),
                }
            }
            NetOp::Connect => {
                // `open connection at <port> to <host>`: connect out.
                // The `at` slot is the port (a `to`-first flowing call does not parse; see the sema dispatch note).
                let port = self.number_arg(&a_v, "open connection", "the port", span)? as u16;
                let bv = b.map(|x| self.read(x, locals)).unwrap_or(Value::Nothing);
                let host = match &bv {
                    Value::Text(t) => t.clone(),
                    other => {
                        return Err(FileOutcome::Trap(Trap {
                            message: format!(
                                "open connection needs a text host, but got {}.",
                                other.format()
                            ),
                            span,
                        }));
                    }
                };
                match std::net::TcpStream::connect((host.as_str(), port)) {
                    Ok(s) => {
                        self.net.next += 1;
                        let h = self.net.next;
                        self.net.conns.insert(h, s);
                        locals[dest.0] = Value::Number(h as i64);
                        Ok(())
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Err(
                        FileOutcome::Fail(
                            "network operations need the installed build; the browser cannot open sockets yet."
                                .to_string(),
                        ),
                    ),
                    Err(e) => Err(FileOutcome::Fail(format!(
                        "could not open a connection to {host}:{port}: {}.",
                        e.kind()
                    ))),
                }
            }
            NetOp::Put => {
                // `put <text> at <connection>`: write all the bytes; the result is the byte count.
                let text = match &a_v {
                    Value::Text(t) => t.clone(),
                    other => {
                        return Err(FileOutcome::Trap(Trap {
                            message: format!(
                                "put needs text to send, but got {}.",
                                other.format()
                            ),
                            span,
                        }));
                    }
                };
                let bv = b.map(|x| self.read(x, locals)).unwrap_or(Value::Nothing);
                let h = self.number_arg(&bv, "put at", "the connection", span)?;
                let stream = match self.net.conns.get_mut(&h) {
                    Some(s) => s.try_clone(),
                    None => {
                        return Err(FileOutcome::Trap(Trap {
                            message: format!("that is not an open connection: {h}."),
                            span,
                        }));
                    }
                };
                match stream.and_then(|mut s| {
                    Write::write_all(&mut s, text.as_str().as_bytes()).map(|_| (s, ()))
                }) {
                    Ok(_) => {
                        let n = text.as_str().as_bytes().len() as i64;
                        locals[dest.0] = Value::Number(n);
                        Ok(())
                    }
                    Err(_) => Err(FileOutcome::Fail("the connection closed.".to_string())),
                }
            }
            NetOp::Take => {
                // `take from <connection>`: one blocking read chunk (≤ 64 KiB), as text.
                // An empty read means the connection closed.
                let h = self.number_arg(&a_v, "take from", "the connection", span)?;
                let stream = match self.net.conns.get_mut(&h) {
                    Some(s) => s.try_clone(),
                    None => {
                        return Err(FileOutcome::Trap(Trap {
                            message: format!("that is not an open connection: {h}."),
                            span,
                        }));
                    }
                };
                let mut buf = vec![0u8; 65536];
                match stream.and_then(|mut s| s.read(&mut buf).map(|n| (s, n))) {
                    Ok((_, 0)) => Err(FileOutcome::Fail("the connection closed.".to_string())),
                    Ok((_, n)) => {
                        locals[dest.0] =
                            Value::Text(String::from_utf8_lossy(&buf[..n]).to_string());
                        Ok(())
                    }
                    Err(_) => Err(FileOutcome::Fail("the connection closed.".to_string())),
                }
            }
            NetOp::Close => {
                // `close <listener or connection>`: stop the endpoint.
                // Idempotent: closing twice (or a stale handle) does nothing.
                let h = self.number_arg(&a_v, "close", "the listener or connection", span)?;
                if self.net.listeners.remove(&h).is_none() {
                    self.net.conns.remove(&h);
                }
                locals[dest.0] = Value::Nothing;
                Ok(())
            }
        }
    }

    /// A handle argument: the number the net registry keys on.
    /// A non-number is a type misuse: a trap, not an error value.
    fn number_arg(&self, v: &Value, op: &str, what: &str, span: Span) -> Result<u64, FileOutcome> {
        match v {
            Value::Number(n) if *n >= 0 => Ok(*n as u64),
            other => Err(FileOutcome::Trap(Trap {
                message: format!("{op} needs {what}, but got {}.", other.format()),
                span,
            })),
        }
    }

    /// One file operation (§19.1).
    /// Paths resolve inside `Host::workdir`; every operation except `exists` can fail (§13.1), and the failure value is the message text (S-10).
    #[allow(clippy::too_many_arguments)]
    fn file_op(
        &mut self,
        op: FileOp,
        dest: LocalId,
        a: &Operand,
        b: Option<&Operand>,
        locals: &mut Vec<Value>,
        span: Span,
        _pad: Option<BlockId>,
    ) -> Result<(), FileOutcome> {
        let path_v = self.read(a, locals);
        let Value::Text(path_s) = path_v else {
            return Err(FileOutcome::Trap(Trap {
                message: format!("file operations need text paths, but got {}.", path_v.format()),
                span,
            }));
        };
        // `write file <content> at <path>` carries the content first (the call's first argument); every other op's first argument is the path.
        // Resolve the path per-op so both spellings hit the same workdir rule.
        let write_content = if matches!(op, FileOp::Write | FileOp::Append) {
            let content_v = self.read(a, locals);
            let Value::Text(content_s) = content_v else {
                return Err(FileOutcome::Trap(Trap {
                    message: format!(
                        "file writes need text, but got {}.",
                        content_v.format()
                    ),
                    span,
                }));
            };
            let Some(bop) = b else {
                return Err(FileOutcome::Trap(Trap {
                    message: "internal: a write needs a path".to_string(),
                    span,
                }));
            };
            let path_v2 = self.read(bop, locals);
            let Value::Text(path2) = path_v2 else {
                return Err(FileOutcome::Trap(Trap {
                    message: format!(
                        "file operations need text paths, but got {}.",
                        path_v2.format()
                    ),
                    span,
                }));
            };
            Some((content_s, path2))
        } else {
            None
        };
        let full = self.host.workdir.join(match &write_content {
            Some((_, p)) => p,
            None => &path_s,
        });
        match op {
            FileOp::Exists => {
                locals[dest.0] = Value::Boolean(full.exists());
                Ok(())
            }
            FileOp::Size => match std::fs::metadata(&full) {
                Ok(m) => {
                    locals[dest.0] = Value::Number(m.len() as i64);
                    Ok(())
                }
                Err(e) => Err(FileOutcome::Fail(format!(
                    "could not measure \"{}\": {}.",
                    path_s,
                    e.kind()
                ))),
            },
            FileOp::Read => match std::fs::read_to_string(&full) {
                Ok(s) => {
                    locals[dest.0] = Value::Text(s);
                    Ok(())
                }
                Err(e) => Err(FileOutcome::Fail(format!(
                    "could not open \"{}\": {}.",
                    path_s,
                    e.kind()
                ))),
            },
            FileOp::Write | FileOp::Append => {
                // The content/path pair was extracted up front (the call's first argument is the content; `at` carries the path).
                let Some((text, path_s)) = write_content else {
                    return Err(FileOutcome::Trap(Trap {
                        message: "internal: a write needs content".to_string(),
                        span,
                    }));
                };
                let result = if op == FileOp::Write {
                    std::fs::write(&full, text.as_bytes())
                } else {
                    use std::io::Write as _;
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&full)
                        .and_then(|mut f| f.write_all(text.as_bytes()))
                }
                .or_else(|e| {
                    // A write into a not-yet-existing folder creates the folder (the files module's teaching rule; the file-organizer project's shape).
                    // Identical in both backends.
                    if e.kind() == std::io::ErrorKind::NotFound {
                        if let Some(parent) = std::path::Path::new(&full).parent() {
                            if std::fs::create_dir_all(parent).is_ok() {
                                return if op == FileOp::Write {
                                    std::fs::write(&full, text.as_bytes())
                                } else {
                                    use std::io::Write as _;
                                    std::fs::OpenOptions::new()
                                        .create(true)
                                        .append(true)
                                        .open(&full)
                                        .and_then(|mut f| f.write_all(text.as_bytes()))
                                };
                            }
                        }
                    }
                    Err(e)
                });
                match result {
                    Ok(()) => {
                        locals[dest.0] = Value::Text(text);
                        Ok(())
                    }
                    Err(e) => Err(FileOutcome::Fail(format!(
                        "could not write \"{}\": {}.",
                        path_s,
                        e.kind()
                    ))),
                }
            }
            FileOp::Delete => match std::fs::remove_file(&full) {
                Ok(()) => {
                    locals[dest.0] = Value::Boolean(true);
                    Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Deleting an absent file already did the job.
                    // Deleting is idempotent for the student.
                    locals[dest.0] = Value::Boolean(true);
                    Ok(())
                }
                Err(e) => Err(FileOutcome::Fail(format!(
                    "could not delete \"{}\": {}.",
                    path_s,
                    e.kind()
                ))),
            },
        }
    }

    /// A user call: push a frame by recursion (M0 is sequential, so 13.1's model makes direct recursion exact, and each frame's locals are fresh, which is what recursion needs).
    fn call_user(
        &mut self,
        callee: &str,
        args: Vec<Value>,
        functions: &HashMap<&str, &MirFunction>,
    ) -> CallResult {
        // 12.3/10.6 vtable dispatch: `iface <I> <m>` resolves through the receiver's runtime class (arg 0) to the implementing callee (own method, inherited, or copied default), the same resolution sema's table encodes.
        // A missing receiver or row is an internal error: the checker proved the call real before emitting it.
        let callee: &str = match callee.strip_prefix("iface ") {
            Some(rest) => {
                let (iname, m) = rest.split_once(' ').unwrap_or((rest, ""));
                let class = match args.first() {
                    Some(Value::Object { name, .. }) => name.clone(),
                    Some(v) => {
                        return CallResult::Exit(Exit::Trap(Trap {
                            message: format!(
                                "internal: `iface {iname} {m}` dispatched on a non-object value ({v:?})."
                            ),
                            span: Span::default(),
                        }));
                    }
                    None => {
                        return CallResult::Exit(Exit::Trap(Trap {
                            message: format!(
                                "internal: `iface {iname} {m}` dispatched with no receiver."
                            ),
                            span: Span::default(),
                        }));
                    }
                };
                match self
                    .iface_dispatch
                    .get(iname)
                    .and_then(|t| t.get(&class))
                {
                    Some(target) => target.as_str(),
                    None => {
                        return CallResult::Exit(Exit::Trap(Trap {
                            message: format!(
                                "internal: `{class}` does not implement `{m}` for interface `{iname}`."
                            ),
                            span: Span::default(),
                        }));
                    }
                }
            }
            None => callee,
        };
        let Some(f) = functions.get(callee) else {
            return CallResult::Exit(Exit::Trap(Trap {
                message: format!("`{callee}` is not a function this program defines."),
                span: Span::default(),
            }));
        };
        let f: &MirFunction = f;
        match self.call_function(f, &args, functions) {
            Ok(()) => CallResult::Done,
            Err(Exit::Return(v)) => {
                if matches!(v, Value::Nothing) && f.ret.is_none() {
                    CallResult::Done
                } else {
                    CallResult::Value(v)
                }
            }
            Err(Exit::Fail(m)) => CallResult::Fail(m),
            Err(Exit::Trap(t)) => CallResult::Exit(Exit::Trap(t)),
            Err(Exit::DebugStop) => CallResult::Exit(Exit::DebugStop),
        }
    }
}

enum Step {
    Continue,
    /// Jump to a block; the `Some(message)` form carries an instruction-level failure's error to the pad's local (written on landing).
    Jump(BlockId, Option<String>),
    Exit(Exit),
}

enum CallResult {
    Done,
    Value(Value),
    Fail(String),
    Exit(Exit),
}

enum ConvertOutcome {
    Value(Value),
    Fail(String),
}

/// A file operation's outcome (§19.1): ok, a failure (catchable), or a trap.
/// A misuse (wrong types) is a crash, not an error value.
enum FileOutcome {
    Fail(String),
    Trap(Trap),
}

fn route_fail(msg: String, pad: Option<BlockId>) -> Step {
    match pad {
        Some(p) => Step::Jump(p, Some(msg)),
        None => Step::Exit(Exit::Fail(msg)),
    }
}

/// An out-of-range index is a runtime error.
/// Inside an attempt it composes with the error model (it is a failure, per 13.1), and outside an attempt it is a crash.
fn route_index_error(t: Trap, pad: Option<BlockId>) -> Step {
    match pad {
        // Inside an attempt, an out-of-range index is a failure (13.1): it flows to the pad exactly like `fail with`.
        Some(p) => Step::Jump(p, Some(t.message)),
        None => Step::Exit(Exit::Trap(t)),
    }
}

fn index_of(len: usize, n: i64, span: Span) -> Result<usize, Trap> {
    if n < 0 {
        return Err(Trap {
            message: format!("a list index cannot be negative, but this is {n}."),
            span,
        });
    }
    let n = n as usize;
    if n >= len {
        return Err(Trap {
            message: format!("index {n} is past the end of this list ({len} items)."),
            span,
        });
    }
    Ok(n)
}

/// The binop table (S-1/S-3, D-10): `Div` promotes; `DivEvenly` floors (Python pair semantics); i64 arithmetic is checked (traps, 13.1).
fn binop(op: BinOp, l: Value, r: Value, span: Span) -> Result<Value, Exit> {
    use BinOp::*;
    match (op, l, r) {
        (Add, Value::Number(a), Value::Number(b)) => a
            .checked_add(b)
            .map(Value::Number)
            .ok_or_else(|| Exit::Trap(overflow(span))),
        (Add, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a + b)),
        (Add, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 + b)),
        (Add, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a + b as f64)),
        (Add, Value::Text(a), Value::Text(b)) => Ok(Value::Text(a + &b)),
        (Sub, Value::Number(a), Value::Number(b)) => a
            .checked_sub(b)
            .map(Value::Number)
            .ok_or_else(|| Exit::Trap(overflow(span))),
        (Sub, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a - b)),
        (Sub, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 - b)),
        (Sub, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a - b as f64)),
        (Mul, Value::Number(a), Value::Number(b)) => a
            .checked_mul(b)
            .map(Value::Number)
            .ok_or_else(|| Exit::Trap(overflow(span))),
        (Mul, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a * b)),
        (Mul, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 * b)),
        (Mul, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a * b as f64)),
        // `divided by` always promotes (D-10).
        // Decimal division by zero follows IEEE infinity; the integer rule is the teachable trap.
        (Div, Value::Number(a), Value::Number(b)) => {
            if b == 0 {
                Err(Exit::Trap(Trap { message: "cannot divide by zero.".to_string(), span }))
            } else {
                Ok(Value::Decimal(a as f64 / b as f64))
            }
        }
        (Div, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a / b)),
        (Div, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 / b)),
        (Div, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a / b as f64)),
        // `divided evenly by` floors (Python `//`): div_euclid floors toward negative infinity; `remainder of` pairs with rem_euclid.
        (DivEvenly, Value::Number(a), Value::Number(b)) => {
            if b == 0 {
                Err(Exit::Trap(Trap {
                    message: "cannot divide evenly by zero.".to_string(),
                    span,
                }))
            } else {
                Ok(Value::Number(a.div_euclid(b)))
            }
        }
        (DivEvenly, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal((a / b).floor())),
        (DivEvenly, Value::Number(a), Value::Decimal(b)) => {
            Ok(Value::Decimal((a as f64 / b).floor()))
        }
        (DivEvenly, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal((a / b as f64).floor())),
        (Rem, Value::Number(a), Value::Number(b)) => {
            if b == 0 {
                Err(Exit::Trap(Trap {
                    message: "cannot take the remainder of zero.".to_string(),
                    span,
                }))
            } else {
                // Python semantics: the remainder takes the divisor's sign.
                Ok(Value::Number(a.rem_euclid(b.abs()) * b.signum()))
            }
        }
        (Rem, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a % b)),
        (Rem, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 % b)),
        (Rem, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a % b as f64)),
        (And, Value::Boolean(a), Value::Boolean(b)) => Ok(Value::Boolean(a && b)),
        (Or, Value::Boolean(a), Value::Boolean(b)) => Ok(Value::Boolean(a || b)),
        // G-27: max/min of two numbers (§7.8's `bigger of a and b`).
        (Max, Value::Number(a), Value::Number(b)) => Ok(Value::Number(a.max(b))),
        (Max, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a.max(b))),
        (Max, Value::Number(a), Value::Decimal(b)) => {
            let d = a as f64;
            if d >= b { Ok(Value::Decimal(d)) } else { Ok(Value::Decimal(b)) }
        }
        (Max, Value::Decimal(a), Value::Number(b)) => {
            let d = b as f64;
            if a >= d { Ok(Value::Decimal(a)) } else { Ok(Value::Decimal(d)) }
        }
        (Min, Value::Number(a), Value::Number(b)) => Ok(Value::Number(a.min(b))),
        (Min, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a.min(b))),
        (Min, Value::Number(a), Value::Decimal(b)) => {
            let d = a as f64;
            if d <= b { Ok(Value::Decimal(d)) } else { Ok(Value::Decimal(b)) }
        }
        (Min, Value::Decimal(a), Value::Number(b)) => {
            let d = b as f64;
            if a <= d { Ok(Value::Decimal(a)) } else { Ok(Value::Decimal(d)) }
        }
        (Contains, l, r) => binop_contains(l, r, span),
        (op, l, r) => compare(op, l, r, span).map(Value::Boolean),
    }
}

fn overflow(span: Span) -> Trap {
    Trap {
        message: "a number grew past its largest possible value (overflow).".to_string(),
        span,
    }
}

// M1: text containment, ordering, JSON (docs/07's student set, §19.1)

fn binop_contains(l: Value, r: Value, span: Span) -> Result<Value, Exit> {
    match (l, r) {
        (Value::Text(h), Value::Text(n)) => Ok(Value::Boolean(h.contains(n.as_str()))),
        (l, r) => Err(Exit::Trap(Trap {
            message: format!(
                "`contains` needs two texts, but got {} and {}.",
                l.format(),
                r.format()
            ),
            span,
        })),
    }
}

/// A total order over list elements for `sort`: numbers (and decimals) numerically, text code-point order, booleans false-first.
/// Mixed kinds sort by a stable tag order rather than crashing, so a teaching sort stays total.
fn value_order(a: &Value, b: &Value) -> std::cmp::Ordering {
    fn rank(v: &Value) -> u8 {
        match v {
            Value::Boolean(_) => 0,
            Value::Number(_) | Value::Decimal(_) => 1,
            Value::Text(_) => 2,
            _ => 3,
        }
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.cmp(y),
        (Value::Number(x), Value::Decimal(y)) => (*x as f64).partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal),
        (Value::Decimal(x), Value::Number(y)) => x.partial_cmp(&(*y as f64)).unwrap_or(std::cmp::Ordering::Equal),
        (Value::Decimal(x), Value::Decimal(y)) => x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal),
        (Value::Text(x), Value::Text(y)) => x.cmp(y),
        (Value::Boolean(x), Value::Boolean(y)) => x.cmp(y),
        _ => rank(a).cmp(&rank(b)),
    }
}

/// Parse JSON text into the M1 value surface (§19.1): objects become maps (text keys), arrays lists, strings/numbers/booleans/null their Lagom values (`null` is `nothing`, 8.5's sentinel).
fn json_parse(s: &str) -> Result<Value, String> {
    let bytes: Vec<char> = s.chars().collect();
    let mut pos = 0usize;
    let v = json_value(&bytes, &mut pos)?;
    json_skip_ws(&bytes, &mut pos);
    if pos != bytes.len() {
        return Err(format!("unexpected text after the value at character {pos}"));
    }
    Ok(v)
}

fn json_skip_ws(b: &[char], pos: &mut usize) {
    while *pos < b.len() && b[*pos].is_whitespace() {
        *pos += 1;
    }
}

fn json_value(b: &[char], pos: &mut usize) -> Result<Value, String> {
    json_skip_ws(b, pos);
    match b.get(*pos) {
        Some('{') => {
            *pos += 1;
            let mut entries: Vec<(Value, Value)> = Vec::new();
            json_skip_ws(b, pos);
            if b.get(*pos) == Some(&'}') {
                *pos += 1;
                return Ok(Value::Map(entries));
            }
            loop {
                json_skip_ws(b, pos);
                let key = json_string(b, pos)?;
                json_skip_ws(b, pos);
                if b.get(*pos) != Some(&':') {
                    return Err(format!("expected ':' in the object at character {pos}"));
                }
                *pos += 1;
                let val = json_value(b, pos)?;
                entries.push((Value::Text(key), val));
                json_skip_ws(b, pos);
                match b.get(*pos) {
                    Some(',') => *pos += 1,
                    Some('}') => {
                        *pos += 1;
                        return Ok(Value::Map(entries));
                    }
                    _ => return Err(format!("expected ',' or '}}' at character {pos}")),
                }
            }
        }
        Some('[') => {
            *pos += 1;
            let mut items = Vec::new();
            json_skip_ws(b, pos);
            if b.get(*pos) == Some(&']') {
                *pos += 1;
                return Ok(Value::List(items));
            }
            loop {
                let v = json_value(b, pos)?;
                items.push(v);
                json_skip_ws(b, pos);
                match b.get(*pos) {
                    Some(',') => *pos += 1,
                    Some(']') => {
                        *pos += 1;
                        return Ok(Value::List(items));
                    }
                    _ => return Err(format!("expected ',' or ']' at character {pos}")),
                }
            }
        }
        Some('"') => Ok(Value::Text(json_string(b, pos)?)),
        Some('t') => {
            json_expect(b, pos, "true")?;
            Ok(Value::Boolean(true))
        }
        Some('f') => {
            json_expect(b, pos, "false")?;
            Ok(Value::Boolean(false))
        }
        Some('n') => {
            json_expect(b, pos, "null")?;
            Ok(Value::Nothing)
        }
        Some(c) if *c == '-' || c.is_ascii_digit() => {
            let start = *pos;
            if b.get(*pos) == Some(&'-') {
                *pos += 1;
            }
            while *pos < b.len() && (b[*pos].is_ascii_digit() || b[*pos] == '.') {
                *pos += 1;
            }
            if *pos < b.len() && (b[*pos] == 'e' || b[*pos] == 'E') {
                *pos += 1;
                if *pos < b.len() && (b[*pos] == '+' || b[*pos] == '-') {
                    *pos += 1;
                }
                while *pos < b.len() && b[*pos].is_ascii_digit() {
                    *pos += 1;
                }
            }
            let text: String = b[start..*pos].iter().collect();
            if text.contains('.') || text.contains('e') || text.contains('E') {
                text.parse::<f64>()
                    .map(Value::Decimal)
                    .map_err(|_| format!("bad number \"{text}\""))
            } else {
                text.parse::<i64>()
                    .map(Value::Number)
                    .map_err(|_| format!("bad number \"{text}\""))
            }
        }
        _ => Err(format!("unexpected character at position {pos}")),
    }
}

fn json_expect(b: &[char], pos: &mut usize, word: &str) -> Result<(), String> {
    for c in word.chars() {
        if b.get(*pos) != Some(&c) {
            return Err(format!("expected '{word}' at character {pos}"));
        }
        *pos += 1;
    }
    Ok(())
}

fn json_string(b: &[char], pos: &mut usize) -> Result<String, String> {
    if b.get(*pos) != Some(&'"') {
        return Err(format!("expected a string at character {pos}"));
    }
    *pos += 1;
    let mut out = String::new();
    while let Some(&c) = b.get(*pos) {
        *pos += 1;
        match c {
            '"' => return Ok(out),
            '\\' => match b.get(*pos) {
                Some('"') => {
                    out.push('"');
                    *pos += 1;
                }
                Some('\\') => {
                    out.push('\\');
                    *pos += 1;
                }
                Some('/') => {
                    out.push('/');
                    *pos += 1;
                }
                Some('n') => {
                    out.push('\n');
                    *pos += 1;
                }
                Some('t') => {
                    out.push('\t');
                    *pos += 1;
                }
                Some('r') => {
                    out.push('\r');
                    *pos += 1;
                }
                Some('u') => {
                    *pos += 1;
                    let hex: String = b[*pos..(*pos + 4).min(b.len())].iter().collect();
                    *pos += 4;
                    let code = u32::from_str_radix(&hex, 16)
                        .map_err(|_| format!("bad \\u escape \"{hex}\""))?;
                    out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                }
                _ => return Err(format!("bad escape at character {pos}")),
            },
            c => out.push(c),
        }
    }
    Err("the string never closed".to_string())
}

/// Format a value as JSON (§19.1): maps are objects, lists arrays, and the student scalars map directly.
/// Structs format as objects of their fields (field names are known to the program, not to this printer, so the simple positional form stays for them).
fn json_format(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::Decimal(d) => format_decimal(*d),
        Value::Text(s) => json_string_lit(s),
        Value::Boolean(b) => (if *b { "true" } else { "false" }).to_string(),
        Value::Nothing => "null".to_string(),
        Value::List(items) => {
            let inner: Vec<String> = items.iter().map(json_format).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Map(entries) => {
            let inner: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", json_string_lit(&k.format()), json_format(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Pair(a, b) => format!("[{}, {}]", json_format(a), json_format(b)),
        Value::Struct { name, fields } => {
            let inner: Vec<String> = fields
                .iter()
                .map(|f| format!("{}: {}", json_string_lit(name), json_format(f)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Object { .. } => "null".to_string(),
        Value::Closure { .. } => "null".to_string(),
        // 14.3: a channel JSON-formats as the messages still queued.
        Value::Channel(q) => {
            let inner: Vec<String> = q.borrow().iter().map(json_format).collect();
            format!("[{}]", inner.join(", "))
        }
    }
}

fn json_string_lit(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Comparisons: numbers/decimals mix and promote; text and booleans compare exactly; anything else falls to structural equality for Equal/NotEqual (D-30) and traps for the ordered comparisons.
fn compare(op: BinOp, l: Value, r: Value, span: Span) -> Result<bool, Exit> {
    let ord = match (&l, &r) {
        (Value::Number(a), Value::Number(b)) => Some(a.cmp(b)),
        (Value::Number(a), Value::Decimal(b)) => (*a as f64).partial_cmp(b),
        (Value::Decimal(a), Value::Number(b)) => a.partial_cmp(&(*b as f64)),
        (Value::Decimal(a), Value::Decimal(b)) => a.partial_cmp(b),
        (Value::Text(a), Value::Text(b)) => Some(a.cmp(b)),
        (Value::Boolean(a), Value::Boolean(b)) => Some(a.cmp(b)),
        _ => None,
    };
    match ord {
        Some(ord) => Ok(match op {
            BinOp::Equal => ord == std::cmp::Ordering::Equal,
            BinOp::NotEqual => ord != std::cmp::Ordering::Equal,
            BinOp::Greater => ord == std::cmp::Ordering::Greater,
            BinOp::Less => ord == std::cmp::Ordering::Less,
            BinOp::AtLeast => ord != std::cmp::Ordering::Less,
            BinOp::AtMost => ord != std::cmp::Ordering::Greater,
            _ => unreachable!("non-comparison ops never reach compare"),
        }),
        None => match op {
            BinOp::Equal => Ok(values_equal(&l, &r)),
            BinOp::NotEqual => Ok(!values_equal(&l, &r)),
            _ => Err(Exit::Trap(Trap {
                message: format!(
                    "these two values cannot be put in order: {} and {}.",
                    l.format(),
                    r.format()
                ),
                span,
            })),
        },
    }
}

/// Structural equality (D-30): same type, same contents; `Nothing` equals `Nothing`; numbers and decimals compare numerically.
fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::Number(x), Value::Decimal(y)) | (Value::Decimal(y), Value::Number(x)) => {
            *x as f64 == *y
        }
        (Value::Decimal(x), Value::Decimal(y)) => x == y,
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::Boolean(x), Value::Boolean(y)) => x == y,
        (Value::Nothing, Value::Nothing) => true,
        (Value::List(xs), Value::List(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| values_equal(x, y))
        }
        (Value::Map(xs), Value::Map(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .all(|(k, v)| ys.iter().any(|(k2, v2)| values_equal(k, k2) && values_equal(v, v2)))
        }
        (Value::Pair(a1, b1), Value::Pair(a2, b2)) => values_equal(a1, a2) && values_equal(b1, b2),
        (Value::Struct { name: n1, fields: f1 }, Value::Struct { name: n2, fields: f2 }) => {
            n1 == n2 && f1.len() == f2.len() && f1.iter().zip(f2).all(|(x, y)| values_equal(x, y))
        }
        // R-6: class equality is IDENTITY.
        // Two distinct objects with equal fields are never `equal to`.
        // Comparison is pointer equality of the shared field storage.
        (Value::Object { fields: a, .. }, Value::Object { fields: b, .. }) => std::rc::Rc::ptr_eq(a, b),
        (Value::Closure { function: f1, .. }, Value::Closure { function: f2, .. }) => f1 == f2,
        _ => false,
    }
}

fn cmp_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "plus",
        BinOp::Sub => "minus",
        BinOp::Mul => "times",
        BinOp::Div => "divided by",
        BinOp::DivEvenly => "divided evenly by",
        BinOp::Rem => "remainder of",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::Equal => "is equal to",
        BinOp::NotEqual => "is not equal to",
        BinOp::Greater => "is greater than",
        BinOp::Less => "is less than",
        BinOp::AtLeast => "is at least",
        BinOp::AtMost => "is at most",
        BinOp::Contains => "contains",
        BinOp::Max => "bigger of",
        BinOp::Min => "smaller of",
    }
}

/// The conversions (D-39/S-7): `number from` and `decimal from` can fail; `text from` formats with S-9's one-place rules.
fn convert(conv: Conv, v: Value) -> ConvertOutcome {
    match conv {
        Conv::ToNumber => match v {
            Value::Text(s) => match s.trim().parse::<i64>() {
                Ok(n) => ConvertOutcome::Value(Value::Number(n)),
                Err(_) => ConvertOutcome::Fail(format!(
                    "\"{s}\" is not a number — a number is digits, maybe starting with a minus."
                )),
            },
            other => {
                ConvertOutcome::Fail(format!("`number from` needs text, but got {}.", other.format()))
            }
        },
        Conv::ToDecimal => match v {
            Value::Text(s) => match s.trim().parse::<f64>() {
                Ok(d) if d.is_finite() => ConvertOutcome::Value(Value::Decimal(d)),
                _ => ConvertOutcome::Fail(format!("\"{s}\" is not a decimal.")),
            },
            other => ConvertOutcome::Fail(format!(
                "`decimal from` needs text, but got {}.",
                other.format()
            )),
        },
        Conv::ToText => ConvertOutcome::Value(Value::Text(v.format())),
    }
}

// Small helpers

trait PopFrontLine {
    fn pop_front_line(&mut self) -> Option<String>;
}

impl PopFrontLine for Vec<String> {
    fn pop_front_line(&mut self) -> Option<String> {
        if self.is_empty() {
            None
        } else {
            Some(self.remove(0))
        }
    }
}

// Tests: M0-faithful execution of the whole MIR instruction set, driven end-to-end from Lagom source through the frozen pipeline (parse → check → HIR → MIR), so every behavior is pinned exactly as a student writes it.

#[cfg(test)]
mod tests {
    use super::*;
    use lagom_hir as hir;
    use lagom_parser::parse;
    use lagom_sema::check;

    /// Source → MIR through the whole frozen pipeline.
    fn build(src: &str) -> MirProgram {
        let (ast, pdiags) = parse(src);
        assert!(pdiags.is_empty(), "parse errors in test source: {pdiags:?}");
        let checked = check(&ast, src);
        assert!(
            checked.diags.items.is_empty(),
            "sema errors in test source {src:?}: {:?}",
            checked
                .diags
                .items
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        let m = lagom_mir::lower(hir::lower(checked));
        lagom_mir::verify(&m).expect("MIR must verify");
        m
    }

    /// A dev interpreter with the given stdin preloaded, run to completion.
    fn run_dev(src: &str, stdin: &[&str]) -> (Host, RunOutcome) {
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        it.host.stdin = stdin.iter().map(|s| s.to_string()).collect();
        let outcome = it.run(&prog, src);
        (it.host, outcome)
    }

    fn expect_says(src: &str, stdin: &[&str], want: &[&str]) {
        let (host, outcome) = run_dev(src, stdin);
        assert_eq!(outcome, RunOutcome::Completed, "program failed");
        let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        assert_eq!(host.stdout, want);
    }

    // hello world, end to end

    #[test]
    fn hello_world() {
        expect_says("say \"Hello, world!\"", &[], &["Hello, world!"]);
    }

    // arithmetic, comparison, boolean operators (S-1)

    #[test]
    fn arithmetic_and_precedence() {
        expect_says("say 2 plus 3 times 4", &[], &["14"]);
        expect_says("say 10 minus 3 minus 2", &[], &["5"]);
        expect_says("say 17 divided by 4", &[], &["4.25"]);
        expect_says("say 17 divided evenly by 4", &[], &["4"]);
        expect_says("say 17 remainder of 5", &[], &["2"]);
        expect_says("say 2.5 plus 1.5", &[], &["4"]);
        expect_says("say 1.5 plus 1", &[], &["2.5"]);
    }

    #[test]
    fn division_by_zero_is_a_teaching_trap() {
        let (_, outcome) = run_dev("say 1 divided by 0", &[]);
        match outcome {
            RunOutcome::Panicked { message, .. } => {
                assert!(message.contains("divide by zero"), "{message}");
                assert!(message.contains("line 1"), "{message}");
            }
            other => panic!("expected a panic, got {other:?}"),
        }
    }

    #[test]
    fn overflow_is_a_trap_not_a_wraparound() {
        let (_, outcome) = run_dev("say 9223372036854775807 plus 1", &[]);
        assert!(matches!(outcome, RunOutcome::Panicked { .. }));
    }

    #[test]
    fn comparisons_and_booleans() {
        // R-4: call arguments bind at the additive level, so comparisons and boolean operators inside `say` need parentheses.
        expect_says("say (3 is greater than 2)", &[], &["true"]);
        expect_says("say (3 is at least 3)", &[], &["true"]);
        expect_says("say (\"ab\" is equal to \"ab\")", &[], &["true"]);
        expect_says("say (3 is less than 9)", &[], &["true"]);
        expect_says("say (true and false)", &[], &["false"]);
        expect_says("say (true or false)", &[], &["true"]);
        expect_says("say (not false)", &[], &["true"]);
        expect_says("say (2 is equal to 2.0)", &[], &["true"]);
    }

    // say/ask, text, interpolation (7.1, 7.7, S-9)

    #[test]
    fn ask_reads_preloaded_lines_in_order() {
        expect_says(
            "make answer equal to ask \"your name?\"\nsay answer",
            &["bo"],
            &["your name?", "bo"],
        );
        expect_says(
            "make x equal to ask \"a?\"\nmake y equal to ask \"b?\"\nsay y\nsay x",
            &["first", "second"],
            &["a?", "b?", "second", "first"],
        );
    }

    #[test]
    fn interpolation_formats_like_say() {
        expect_says("make n equal to 3\nsay \"n is {n}\"", &[], &["n is 3"]);
        expect_says("say \"{1 plus 2}!\"", &[], &["3!"]);
    }

    #[test]
    fn conversions_and_deterministic_text_ops() {
        expect_says(
            "attempt number from \"42\" if it fails then\n    say \"bad\"\notherwise\n    say result",
            &[],
            &["42"],
        );
        expect_says(
            "attempt number from \"x9\" if it fails then\n    say problem\notherwise\n    say \"no\"",
            &[],
            &["\"x9\" is not a number \u{2014} a number is digits, maybe starting with a minus."],
        );
        expect_says("say uppercase of \"lagom\"", &[], &["LAGOM"]);
        expect_says("say size of \"héllo\"", &[], &["5"]);
        expect_says("say text from 12", &[], &["12"]);
    }

    // bindings and mutability (7.2, 8.1)

    #[test]
    fn immutable_then_mutable_bindings() {
        expect_says(
            "make x equal to 5\nmake changing y equal to 1\nset y to 10\nincrease y by 5\ndecrease y by 2\nsay y\nsay x",
            &[],
            &["13", "5"],
        );
    }

    #[test]
    fn numeric_bindings_promote_like_expressions() {
        expect_says("make d equal to 1.5 plus 1\nsay d", &[], &["2.5"]);
        expect_says(
            "make changing total equal to 0\nincrease total by 2.5\nsay total",
            &[],
            &["2.5"],
        );
    }

    // control flow: if and all three loop forms (7.4, 7.5)

    #[test]
    fn if_else_and_else_if() {
        expect_says(
            "make n equal to 5\nif n is greater than 10\n    say \"big\"\notherwise\n    say \"small\"",
            &[],
            &["small"],
        );
        expect_says(
            "make n equal to 5\nif n is greater than 10\n    say \"big\"\notherwise if n is greater than 3\n    say \"mid\"\notherwise\n    say \"small\"",
            &[],
            &["mid"],
        );
    }

    #[test]
    fn count_loop_with_using_binding() {
        expect_says("repeat 3 times using i\n    say i", &[], &["0", "1", "2"]);
    }

    #[test]
    fn while_loop_counts_down() {
        expect_says(
            "make changing n equal to 3\nrepeat while n is greater than 0\n    say n\n    decrease n by 1",
            &[],
            &["3", "2", "1"],
        );
    }

    #[test]
    fn for_each_walks_the_list() {
        expect_says(
            "make things equal to a list of 10, 20, 30\nrepeat for each t in things\n    say t",
            &[],
            &["10", "20", "30"],
        );
    }

    #[test]
    fn stop_and_next() {
        expect_says(
            "repeat 10 times using i\n    if i is equal to 2\n        stop\n    say i",
            &[],
            &["0", "1"],
        );
        expect_says(
            "repeat 4 times using i\n    if i is equal to 1\n        next\n    say i",
            &[],
            &["0", "2", "3"],
        );
    }

    // lists, maps, pairs, structs (7.6, S-13)

    #[test]
    fn list_index_reads_and_writes() {
        expect_says(
            "make changing things equal to a list of 1, 2, 3\nsay things at 1\nset things at 1 to 99\nsay things at 1",
            &[],
            &["2", "99"],
        );
        expect_says(
            "make things equal to a list of 1, 2, 3\nsay first of things\nsay size of things",
            &[],
            &["1", "3"],
        );
    }

    #[test]
    fn index_out_of_range_is_a_failure_inside_attempt() {
        expect_says(
            "make things equal to a list of 1, 2\nattempt say things at 9 if it fails then\n    say \"caught\"\notherwise\n    say \"no\"",
            &[],
            &["caught"],
        );
    }

    #[test]
    fn map_and_pair_and_struct() {
        expect_says(
            "make ages equal to a map from \"ana\" to 11, \"bo\" to 12\nsay ages at \"bo\"",
            &[],
            &["12"],
        );
        expect_says(
            // S-13: `first of` is the list accessor at M0; a pair prints itself (S-9).
            "make pt equal to a pair of 3 and 4\nsay pt",
            &[],
            &["(3, 4)"],
        );
        expect_says(
            "structure player\n    has name of type text\n    has score of type number\n\nmake changing p equal to a player with name \"bo\" and score 7\nsay name of p\nset score of p to 50\nsay score of p",
            &[],
            &["bo", "50"],
        );
    }

    // functions: calls, recursion, returns (7.8)

    #[test]
    fn function_calls_and_recursion() {
        expect_says(
            "function square\n    takes number called n\n    gives back n times n\nsay square of 6",
            &[],
            &["36"],
        );
        expect_says(
            "function fact\n    takes number called n\n    if n is at most 1\n        gives back 1\n    gives back n times fact of n minus 1\nsay fact of 5",
            &[],
            &["120"],
        );
        expect_says(
            // R-4: call arguments bind at the additive level, so two chained calls in one `gives back` need parentheses (the frozen rule).
            "function fib\n    takes number called n\n    if n is less than 2\n        gives back n\n    gives back (fib of n minus 1) plus (fib of n minus 2)\nsay fib of 10",
            &[],
            &["55"],
        );
    }

    // the error model: can fail / attempt / fail with (13.1, S-10)

    #[test]
    fn fail_with_flows_to_the_innermost_pad() {
        expect_says(
            "function risky business\n    can fail\n    fail with \"boom\"\nfunction wrapper\n    attempt risky business if it fails then\n        say problem\n    otherwise\n        say \"no\"\nwrapper",
            &[],
            &["boom"],
        );
    }

    #[test]
    fn failure_propagates_through_callers_to_the_handler() {
        expect_says(
            "function inner step\n    can fail\n    fail with \"deep\"\nfunction middle step\n    can fail\n    attempt inner step and pass the problem on\nfunction outer step\n    attempt middle step if it fails then\n        say problem\n    otherwise\n        say \"no\"\nouter step",
            &[],
            &["deep"],
        );
    }

    #[test]
    fn as_tail_binds_the_chosen_name() {
        expect_says(
            "function risky business\n    can fail\n    fail with \"boom\"\nattempt risky business as problem\n    say problem\notherwise\n    say result",
            &[],
            &["boom"],
        );
    }

    #[test]
    fn success_branch_binds_result() {
        expect_says(
            "function divide\n    takes number called top\n    takes number called bottom\n    returns a decimal\n    can fail\n    gives back top divided by bottom\nattempt divide 10 and 4 if it fails then\n    say \"no\"\notherwise\n    say result",
            &[],
            &["2.5"],
        );
    }

    #[test]
    fn check_that_passes_and_fails() {
        expect_says("check that 2 plus 2 is equal to 4", &[], &[]);
        let (_, outcome) = run_dev("check that 1 is equal to 2", &[]);
        match outcome {
            RunOutcome::Panicked { message, .. } => {
                assert!(message.contains("check failed"), "{message}");
                assert!(message.contains("left = 1"), "{message}");
                assert!(message.contains("right = 2"), "{message}");
            }
            other => panic!("expected a teaching panic, got {other:?}"),
        }
    }

    // random (S-7): deterministic under a fixed seed

    #[test]
    fn random_is_deterministic_and_in_range() {
        let src = "make r equal to random from 1 to 6\nsay r";
        let mut prog1 = build(src);
        let mut it1 = Interp::dev(&mut prog1);
        it1.host = Host::with_seed(Vec::new(), 42);
        it1.run(&prog1, src);
        let mut prog2 = build(src);
        let mut it2 = Interp::dev(&mut prog2);
        it2.host = Host::with_seed(Vec::new(), 42);
        it2.run(&prog2, src);
        assert_eq!(it1.host.stdout, it2.host.stdout, "same seed, same roll");
        let roll: i64 = it1.host.stdout[0].parse().unwrap();
        assert!((1..=6).contains(&roll), "roll {roll} out of range");
    }

    #[test]
    fn random_seed_varies_replays() {
        let src = "make r equal to random from 1 to 1000000\nsay r";
        let mut prog1 = build(src);
        let mut it1 = Interp::dev(&mut prog1);
        it1.host = Host::with_seed(Vec::new(), 42);
        it1.run(&prog1, src);
        let mut prog2 = build(src);
        let mut it2 = Interp::dev(&mut prog2);
        it2.host = Host::with_seed(Vec::new(), 44);
        it2.run(&prog2, src);
        assert_ne!(it1.host.stdout, it2.host.stdout, "different seeds, different rolls");
    }

    // dev vs release: the observability contract (§26.5)

    #[test]
    fn release_builds_record_nothing_and_stay_silent_on_success() {
        let mut prog = build("make x equal to 5\nsay x");
        let mut it = Interp::release(&mut prog);
        it.run(&prog, "make x equal to 5\nsay x");
        assert_eq!(it.host.stdout, vec!["5"]);
        assert!(it.ring().is_none(), "release has no ring");
    }

    #[test]
    fn dev_builds_record_bindings() {
        let mut prog = build("make x equal to 5\nsay x");
        let mut it = Interp::dev(&mut prog);
        it.run(&prog, "make x equal to 5\nsay x");
        assert!(it.ring().expect("dev has a ring").len() >= 1);
    }

    #[test]
    fn passing_dev_builds_explain_nothing_extra() {
        // doc 09: the payoff is on failure; a passing run leaves the report out of the output.
        let (host, outcome) = run_dev("say \"fine\"", &[]);
        assert_eq!(outcome, RunOutcome::Completed);
        assert!(
            !host.stdout.iter().any(|l| l.contains("what happened")),
            "a passing dev run must not print a report"
        );
    }

    // the LOM acceptance test (doc 13: seed a failure, the report names the failing value's origin)

    /// Builds a program whose script body ends in an unhandled failure.
    /// It has the same MIR shape a seeded can-fail call produces at the end of the script, without needing M1 machinery to make one statically.
    /// The script's own bindings still execute, so the report has provenance.
    fn seeded_main(src: &str) -> MirProgram {
        use lagom_mir::{Block, Local, LocalId, Operand, Term};
        let mut prog = build(src);
        let main = prog
            .items
            .iter_mut()
            .find_map(|i| match i {
                MirItem::Main(f) if f.is_entry => Some(f),
                _ => None,
            })
            .expect("script body");
        // The failure machinery: a local carrying the message and a terminal block that fails with it.
        let msg = LocalId(main.locals.len());
        main.locals.push(Local {
            name: "msg".to_string(),
            ty: lagom_sema::Type::Text,
            mutable: false,
            span: Span::new(0, 0),
        });
        let fail_b = BlockId(main.blocks.len());
        main.blocks.push(Block {
            id: fail_b,
            label: "seeded failure".to_string(),
            instrs: vec![Instr::Copy {
                dest: msg,
                value: Operand::Text("secret".to_string()),
                span: Span::new(0, 0),
            }],
            term: Term::Fail {
                message: Operand::Local(msg),
                catch: None,
                span: Span::new(0, 0),
            },
            pad_on_fail: None,
        });
        // Redirect the script's natural end (the implicit `Return`) into the failure block.
        let n_blocks = main.blocks.len();
        for b in main.blocks.iter_mut().take(n_blocks - 1) {
            if matches!(b.term, Term::Return { value: Operand::Nothing }) {
                b.term = Term::Goto(fail_b);
            }
        }
        prog
    }

    #[test]
    fn lom_acceptance_report_names_the_failing_value() {
        let mut prog = seeded_main("make guess equal to 42\nsay guess");
        let mut it = Interp::dev(&mut prog);
        it.host.stdin = Vec::new();
        let outcome = it.run(&prog, "make guess equal to 42\nsay guess");
        let RunOutcome::Failed { message, report } = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert_eq!(message, "secret");
        let report = report.expect("dev builds render the report");
        assert!(report.contains("what happened"), "{report}");
        assert!(report.contains("`guess` became 42"), "{report}");
        assert!(report.contains("line 1"), "{report}");
        assert!(report.contains("it failed with: secret"), "{report}");
    }

    #[test]
    fn lom_release_build_stays_silent_even_on_failure() {
        let mut prog = seeded_main("make guess equal to 42\nsay guess");
        let mut it = Interp::release(&mut prog);
        let outcome = it.run(&prog, "make guess equal to 42\nsay guess");
        match outcome {
            RunOutcome::Failed { report, .. } => {
                assert!(report.is_none(), "release has no report");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }
}

// Additional behavior tests: every operator, branch, builtin, and error path the interpreter executes.
#[cfg(test)]
mod extra_tests {
    use super::*;
    use lagom_hir as hir;
    use lagom_parser::parse;
    use lagom_sema::check;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Source -> MIR through the whole pipeline, asserting the front end is clean.
    fn build(src: &str) -> MirProgram {
        let (ast, pdiags) = parse(src);
        assert!(pdiags.is_empty(), "parse errors in test source:\n{src}\n{pdiags:?}");
        let checked = check(&ast, src);
        assert!(
            !checked.diags.has_errors(),
            "sema errors in test source:\n{src}\n{:?}",
            checked
                .diags
                .items
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        let m = lagom_mir::lower(hir::lower(checked));
        lagom_mir::verify(&m).expect("MIR must verify");
        m
    }

    fn run_dev(src: &str, stdin: &[&str]) -> (Host, RunOutcome) {
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        it.host.stdin = stdin.iter().map(|s| s.to_string()).collect();
        let outcome = it.run(&prog, src);
        (it.host, outcome)
    }

    fn run_host(src: &str, host: Host) -> (Host, RunOutcome) {
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        it.host = host;
        let outcome = it.run(&prog, src);
        (it.host, outcome)
    }

    fn expect_says(src: &str, stdin: &[&str], want: &[&str]) {
        let (host, outcome) = run_dev(src, stdin);
        assert_eq!(outcome, RunOutcome::Completed, "program failed:\n{src}\n{outcome:?}");
        let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        assert_eq!(host.stdout, want, "output of:\n{src}");
    }

    fn expect_trap(src: &str, needle: &str) -> String {
        let (_, outcome) = run_dev(src, &[]);
        match outcome {
            RunOutcome::Panicked { message, .. } => {
                assert!(message.contains(needle), "expected trap containing {needle:?}, got: {message}");
                message
            }
            other => panic!("expected a panic for:\n{src}\ngot {other:?}"),
        }
    }

    // ----- Boolean operators and comparisons -----

    #[test]
    fn or_truth_table_produces_all_four_rows() {
        expect_says(
            "say (true or true)\nsay (true or false)\nsay (false or true)\nsay (false or false)",
            &[],
            &["true", "true", "true", "false"],
        );
    }

    #[test]
    fn and_truth_table_produces_all_four_rows() {
        expect_says(
            "say (true and true)\nsay (true and false)\nsay (false and true)\nsay (false and false)",
            &[],
            &["true", "false", "false", "false"],
        );
    }

    #[test]
    fn not_truth_table_and_operator_precedence() {
        expect_says(
            "say (not true)\nsay (not false)\nsay (not false and false)\nsay (true or false and false)\nsay (false and true or true)\nsay (true and false or false)\nsay (not true or false)",
            &[],
            &["false", "true", "false", "true", "true", "false", "false"],
        );
    }

    #[test]
    fn comparisons_on_numbers_all_six_operators_at_boundaries() {
        expect_says(
            "say (3 is equal to 3)\nsay (3 is not equal to 4)\nsay (4 is greater than 3)\nsay (3 is less than 4)\nsay (3 is at least 3)\nsay (4 is at least 3)\nsay (3 is at most 3)\nsay (2 is at most 3)\nsay (3 is greater than 3)\nsay (3 is less than 3)",
            &[],
            &["true", "true", "true", "true", "true", "true", "true", "true", "false", "false"],
        );
    }

    #[test]
    fn comparisons_on_decimals_and_mixed_numbers() {
        expect_says(
            "say (2 is equal to 2.0)\nsay (2.5 is greater than 2)\nsay (2 is less than 2.5)\nsay (2.5 is at least 2.5)\nsay (2.0 is not equal to 2)\nsay (2.5 is at most 2.5)",
            &[],
            &["true", "true", "true", "true", "false", "true"],
        );
    }

    #[test]
    fn comparisons_on_text_and_booleans() {
        expect_says(
            "say (\"ab\" is equal to \"ab\")\nsay (\"ab\" is not equal to \"ac\")\nsay (true is equal to true)\nsay (true is not equal to false)\nsay (false is equal to false)",
            &[],
            &["true", "true", "true", "true", "true"],
        );
    }

    #[test]
    fn option_checks_is_nothing_and_is_something() {
        let src = r#"
function empty option
    takes a list of text called xs
    returns text?
    gives back nothing

make empty equal to empty option (a list of "x")
make full equal to first of a list of "x"
say (empty is nothing)
say (empty is something)
say (full is nothing)
say (full is something)
say empty
say full
"#;
        expect_says(src, &[], &["true", "false", "false", "true", "nothing", "x"]);
    }

    #[test]
    fn structural_equality_lists_maps_pairs_and_structs() {
        let src = r#"
structure point
    has x of type number

make xs equal to a list of 1, 2
make ys equal to a list of 1, 2
make zs equal to a list of 1, 3
say (xs is equal to ys)
say (xs is equal to zs)
make m1 equal to a map from "a" to 1, "b" to 2
make m2 equal to a map from "b" to 2, "a" to 1
make m3 equal to a map from "a" to 1, "b" to 3
say (m1 is equal to m2)
say (m1 is equal to m3)
make p1 equal to a pair of 1 and "x"
make p2 equal to a pair of 1 and "x"
make p3 equal to a pair of 2 and "x"
say (p1 is equal to p2)
say (p1 is equal to p3)
make s1 equal to a point with x 1
make s2 equal to a point with x 1
make s3 equal to a point with x 2
say (s1 is equal to s2)
say (s1 is equal to s3)
"#;
        expect_says(
            src,
            &[],
            &["true", "false", "true", "false", "true", "false", "true", "false"],
        );
    }

    #[test]
    fn object_equality_is_identity_not_structural() {
        let src = r#"
class box
    has value of type number

make alpha equal to a new box with value 1
make beta equal to alpha
make gamma equal to a new box with value 1
say (alpha is equal to beta)
say (alpha is equal to gamma)
say (alpha is not equal to gamma)
"#;
        expect_says(src, &[], &["true", "false", "true"]);
    }

    // ----- Arithmetic, conversions, text -----

    #[test]
    fn arithmetic_precedence_associativity_and_modulo() {
        let src = r#"
make total equal to 7
make rest equal to remainder of total and 2
say 2 plus 3 times 4
say (2 plus 3) times 4
say 10 minus 3 minus 2
say 2 times 3 plus 4 times 5
say 17 modulo 5
say rest
say 17 remainder of 5
say -5 plus 2
say - (2 plus 3)
"#;
        expect_says(src, &[], &["14", "20", "5", "26", "2", "1", "2", "-3", "-5"]);
    }

    #[test]
    fn floor_division_and_remainder_with_negatives() {
        let src = r#"
make neg two equal to -2
say 17 divided evenly by 4
say -17 divided evenly by 4
say -17 remainder of 4
say 7 divided evenly by neg two
say 7 remainder of neg two
"#;
        expect_says(src, &[], &["4", "-5", "3", "-3", "-1"]);
    }

    #[test]
    fn division_by_zero_variants_trap_with_distinct_messages() {
        let m = expect_trap("say 1 divided by 0", "cannot divide by zero");
        assert!(m.starts_with("panicked on line 1:"), "{m}");
        expect_trap("say 1 divided evenly by 0", "cannot divide evenly by zero");
        expect_trap("say 1 remainder of 0", "cannot take the remainder of zero");
    }

    #[test]
    fn decimal_division_by_zero_follows_ieee() {
        expect_says(
            "say 1.0 divided by 0.0\nsay -1.0 divided by 0.0\nsay 0.0 divided by 0.0",
            &[],
            &["infinity", "-infinity", "not a number"],
        );
    }

    #[test]
    fn mixed_arithmetic_promotes_and_formats_decimals() {
        expect_says(
            "say 1 plus 1.5\nsay 1.5 plus 1\nsay 2.5 plus 1.5\nsay 2.5 times 2\nsay 5 divided by 2\nsay 5.0 divided evenly by 2\nsay 7.5 divided evenly by 2\nsay 2.5 remainder of 2",
            &[],
            &["2.5", "2.5", "4", "5", "2.5", "2", "3", "0.5"],
        );
    }

    #[test]
    fn overflow_in_add_sub_mul_and_negation_traps() {
        expect_trap("say 9223372036854775807 plus 1", "overflow");
        expect_trap("say -9223372036854775807 minus 2", "overflow");
        expect_trap("say 9223372036854775807 times 2", "overflow");
        expect_trap("say - (0 minus 9223372036854775807 minus 1)", "overflow");
    }

    #[test]
    fn unary_minus_and_not_operations() {
        expect_says(
            "say -5\nsay -2.5\nsay (not true)\nsay (not false)",
            &[],
            &["-5", "-2.5", "false", "true"],
        );
    }

    #[test]
    fn text_concatenation_interpolation_and_text_from() {
        let src = r#"
make name equal to "Ada"
say "Hello, " plus name plus "!"
say "two plus three is {2 plus 3}"
say "Hello, {name}!"
say text from 42
say text from 1.5
say text from true
say text from a list of 1, 2
say text from a pair of 1 and 2
say text from nothing
"#;
        expect_says(
            src,
            &[],
            &[
                "Hello, Ada!",
                "two plus three is 5",
                "Hello, Ada!",
                "42",
                "1.5",
                "true",
                "[1, 2]",
                "(1, 2)",
                "nothing",
            ],
        );
    }

    #[test]
    fn number_from_conversions_and_failures() {
        let src = r#"
attempt number from " 42 " if it fails then
    say problem
otherwise
    say result
attempt number from "-7" if it fails then
    say problem
otherwise
    say result
attempt number from "3.5" if it fails then
    say problem
otherwise
    say result
attempt number from "x9" if it fails then
    say problem
otherwise
    say result
"#;
        expect_says(
            src,
            &[],
            &[
                "42",
                "-7",
                "\"3.5\" is not a number — a number is digits, maybe starting with a minus.",
                "\"x9\" is not a number — a number is digits, maybe starting with a minus.",
            ],
        );
    }

    #[test]
    fn decimal_from_conversions_and_failures() {
        let src = r#"
attempt decimal from " 2.5 " if it fails then
    say problem
otherwise
    say result
attempt decimal from "1e2" if it fails then
    say problem
otherwise
    say result
attempt decimal from "nan" if it fails then
    say problem
otherwise
    say result
attempt decimal from "inf" if it fails then
    say problem
otherwise
    say result
attempt decimal from "abc" if it fails then
    say problem
otherwise
    say result
"#;
        expect_says(
            src,
            &[],
            &[
                "2.5",
                "100",
                "\"nan\" is not a decimal.",
                "\"inf\" is not a decimal.",
                "\"abc\" is not a decimal.",
            ],
        );
    }

    #[test]
    fn text_operations_uppercase_lowercase_trim_size_unicode() {
        expect_says(
            "say uppercase of \"lagom\"\nsay lowercase of \"LAGOM\"\nsay trim of \"  hi there  \"\nsay uppercase of \"\u{e9}\"\nsay lowercase of \"\u{c4}\"\nsay size of \"h\u{e9}llo\"\nsay size of \"\"",
            &[],
            &["LAGOM", "lagom", "hi there", "\u{c9}", "\u{e4}", "5", "0"],
        );
    }

    #[test]
    fn text_indexing_and_out_of_range_failures() {
        let src = r#"
make greeting equal to "hello"
say greeting at 1
say greeting at 0
make accented equal to "héllo"
say accented at 1
attempt greeting at 9 if it fails then
    say problem
otherwise
    say result
attempt greeting at -1 if it fails then
    say problem
otherwise
    say result
"#;
        expect_says(
            src,
            &[],
            &[
                "e",
                "h",
                "\u{e9}",
                "index 9 is past the end of this list (5 items).",
                "a list index cannot be negative, but this is -1.",
            ],
        );
    }

    #[test]
    fn contains_split_join_and_sort_builtins() {
        let src = r#"
make parts equal to split "a,b,c" and ","
say contains "hello" and "ell"
say contains "hello" and "xyz"
say parts
say size of parts
say join parts
make nums equal to a list of 3, 1, 2
say sort nums
say nums
make words equal to a list of "b", "a", "c"
say sort words
"#;
        expect_says(
            src,
            &[],
            &[
                "true",
                "false",
                "[a, b, c]",
                "3",
                "abc",
                "[1, 2, 3]",
                "[3, 1, 2]",
                "[a, b, c]",
            ],
        );
    }

    #[test]
    fn split_empty_separator_traps() {
        expect_trap("make parts equal to split \"ab\" and \"\"\nsay parts", "`split` needs a non-empty separator.");
    }

    #[test]
    fn split_edge_cases_and_empty_list_from_keep() {
        let src = r#"
make one equal to split "abc" and ","
say one
make empties equal to split ",a,," and ","
say size of empties
say empties
make none equal to keep a list of "x" where it is equal to "z"
say size of none
say join none
"#;
        expect_says(src, &[], &["[abc]", "4", "[, a, , ]", "0", ""]);
    }

    // ----- Lists, maps, pairs, structs, kinds -----

    #[test]
    fn list_read_write_size_and_value_semantics() {
        let src = r#"
make xs equal to a list of 10, 20, 30
say xs at 0
say xs at 2
say size of xs
make changing ys equal to xs
set ys at 1 to 99
say xs
say ys
say size of ys
"#;
        expect_says(
            src,
            &[],
            &["10", "30", "3", "[10, 20, 30]", "[10, 99, 30]", "3"],
        );
    }

    #[test]
    fn list_index_traps_outside_attempt() {
        let m = expect_trap(
            "make xs equal to a list of 1, 2\nsay xs at 5",
            "index 5 is past the end of this list (2 items).",
        );
        assert!(m.contains("line 2"), "{m}");
        expect_trap(
            "make xs equal to a list of 1\nsay xs at -1",
            "a list index cannot be negative, but this is -1.",
        );
    }

    #[test]
    fn list_first_of_option_and_match() {
        let src = r#"
make xs equal to a list of 5, 6
make head equal to first of xs
say head
say (head is nothing)
match head
    when nothing
        say "none"
    when something with value v
        say v times 10
make empty equal to keep a list of 0 where it is greater than 1
make none equal to first of empty
say none
match none
    when nothing
        say "empty"
    when something with value v
        say v
"#;
        expect_says(src, &[], &["5", "false", "50", "nothing", "empty"]);
    }

    #[test]
    fn list_map_keep_combine_and_lambdas() {
        let src = r#"
make xs equal to a list of 1, 2, 3
make doubled equal to map xs using it times 2
say doubled
make big equal to keep xs where it is at least 2
say big
make total equal to combine xs with start 0 using start plus it
say total
make add ten equal to taking n giving back n plus 10
make lifted equal to map xs using add ten
say lifted
make multiply equal to a function taking n
    gives back n times n
make squared equal to map xs using multiply
say squared
"#;
        expect_says(
            src,
            &[],
            &["[2, 4, 6]", "[2, 3]", "6", "[11, 12, 13]", "[1, 4, 9]"],
        );
    }

    #[test]
    fn lambda_captures_outer_binding() {
        let src = r#"
make xs equal to a list of 1, 2
make offset equal to 5
make shifted equal to map xs using it plus offset
say shifted
make add offset equal to a function taking n
    gives back n plus offset
make moved equal to map xs using add offset
say moved
"#;
        expect_says(src, &[], &["[6, 7]", "[6, 7]"]);
    }

    #[test]
    fn map_operations_and_iteration() {
        let src = r#"
make changing stock equal to a map from "pen" to 9, "ink" to 2
say stock at "pen"
say stock at "missing"
set stock at "ink" to 5
set stock at "book" to 3
say stock at "ink"
say stock at "book"
say size of stock
repeat for each entry in stock
    match entry
        when a pair of key and value
            say "{key} = {value}"
"#;
        expect_says(
            src,
            &[],
            &[
                "9",
                "nothing",
                "5",
                "3",
                "3",
                "pen = 9",
                "ink = 5",
                "book = 3",
            ],
        );
    }

    #[test]
    fn map_and_pair_formatting() {
        let src = r#"
make inner equal to a list of 1, 2
make right equal to a pair of true and "x"
make m equal to a map from "a" to inner, "b" to right
say m
make p equal to a pair of 3 and 4
say p
match p
    when a pair of key and value
        say key plus value
"#;
        expect_says(src, &[], &["{a: [1, 2], b: (true, x)}", "(3, 4)", "7"]);
    }

    #[test]
    fn struct_fields_update_and_value_semantics() {
        let src = r#"
structure point
    has x of type number
    has y of type number

make changing p equal to a point with x 3 and y 4
say x of p
say y of p
say p
increase x of p by 2
set y of p to 10
say p
make changing q equal to p
set x of q to 99
say x of p
say x of q
"#;
        expect_says(
            src,
            &[],
            &["3", "4", "point(3, 4)", "point(5, 10)", "5", "99"],
        );
    }

    #[test]
    fn kind_variants_and_match_binding_arms() {
        let src = r#"
kind shape
    is a circle with radius of type number
    is a blank

function describe
    takes shape called s
    returns a text
    match s
        when a circle with radius r
            gives back "circle of radius {r}"
        when blank
            gives back "empty"

make c equal to a circle with radius 3
make e equal to a blank
say describe of c
say describe of e
say c
say e
"#;
        expect_says(
            src,
            &[],
            &["circle of radius 3", "empty", "circle(3)", "blank()"],
        );
    }

    #[test]
    fn match_literal_patterns_and_otherwise() {
        let src = r#"
function label
    takes number called n
    returns a text
    match n
        when 0
            gives back "zero"
        when 1
            gives back "one"
        otherwise
            gives back "many"

function pick
    takes text called t
    returns a text
    match t
        when "a"
            gives back "first"
        when "b"
            gives back "second"
        otherwise
            gives back "other"

say label 0
say label 1
say label 5
say pick "a"
say pick "b"
say pick "z"
"#;
        expect_says(
            src,
            &[],
            &["zero", "one", "many", "first", "second", "other"],
        );
    }

    #[test]
    fn match_boolean_literal_arms() {
        let src = r#"
function flag
    takes boolean called b
    returns text
    match b
        when true
            gives back "yes"
        when false
            gives back "no"
        otherwise
            gives back "?"

say flag true
say flag false
"#;
        expect_says(src, &[], &["yes", "no"]);
    }

    // ----- Control flow -----

    #[test]
    fn if_else_if_and_condition_boundaries() {
        let src = r#"
function classify
    takes number called n
    returns text
    if n is less than 0
        gives back "negative"
    otherwise if n is equal to 0
        gives back "zero"
    otherwise if n is at most 10
        gives back "small"
    otherwise
        gives back "large"

say classify -5
say classify 0
say classify 10
say classify 11
"#;
        expect_says(src, &[], &["negative", "zero", "small", "large"]);
    }

    #[test]
    fn repeat_count_zero_and_index_values() {
        expect_says(
            "repeat 3 times using i\n    say i\nrepeat 2 times\n    say \"x\"\nrepeat 0 times\n    say \"never\"",
            &[],
            &["0", "1", "2", "x", "x"],
        );
    }

    #[test]
    fn while_loop_and_never_entered_loop() {
        let src = r#"
make changing n equal to 3
repeat while n is greater than 0
    say n
    decrease n by 1
repeat while n is greater than 5
    say "never"
say n
"#;
        expect_says(src, &[], &["3", "2", "1", "0"]);
    }

    #[test]
    fn for_each_with_and_without_index_and_nested_stop_next() {
        let src = r#"
make names equal to a list of "a", "b"
repeat for each name, position in names
    say "{position}: {name}"
repeat for each name in names
    say name
repeat 2 times using outer
    repeat 3 times using inner
        if inner is equal to 1
            next
        if inner is equal to 2
            stop
        say "{outer}-{inner}"
make changing k equal to 0
repeat while true
    increase k by 1
    if k is equal to 3
        stop
say k
"#;
        expect_says(
            src,
            &[],
            &["0: a", "1: b", "a", "b", "0-0", "1-0", "3"],
        );
    }

    #[test]
    fn for_each_empty_list_does_not_run_body() {
        let src = "make empty equal to keep a list of 0 where it is greater than 1\nrepeat for each x in empty\n    say x\nsay \"done\"";
        expect_says(src, &[], &["done"]);
    }

    // ----- Functions and failures -----

    #[test]
    fn functions_parameters_returns_and_recursion() {
        let src = r#"
function add
    takes number called left
    takes number called right
    returns a number
    gives back left plus right

function factorial
    takes number called n
    returns a number
    if n is at most 1
        gives back 1
    gives back n times factorial (n minus 1)

function announce
    takes text called who
    say "hello {who}"

say add 2 and 3
say add with left 4 and right 5
say factorial 5
announce "Ada"
"#;
        expect_says(src, &[], &["5", "9", "120", "hello Ada"]);
    }

    #[test]
    fn function_values_apply_positionally_and_with_of() {
        let src = r#"
function double
    takes number called n
    returns a number
    gives back n times 2
make f equal to double
say f 5
say f of f of 3
make inc equal to taking n giving back n plus 1
say inc 41
"#;
        expect_says(src, &[], &["10", "12", "42"]);
    }

    #[test]
    fn can_fail_attempt_forms_and_propagation() {
        let src = r#"
function parse positive
    takes text called raw
    returns number
    can fail
    attempt number from raw and pass the problem on
    if result is less than 0
        fail with "negative"
    gives back result

attempt parse positive "21" if it fails then
    say "bad {problem}"
otherwise
    say "got {result}"
attempt parse positive "-4" if it fails then
    say "bad {problem}"
otherwise
    say "got {result}"
attempt parse positive "x" as problem
    say "caught {problem}"
otherwise
    say "ok {result}"
attempt parse positive "7" as problem
    say "caught {problem}"
otherwise
    say "ok {result}"
"#;
        expect_says(
            src,
            &[],
            &[
                "got 21",
                "bad negative",
                "caught \"x\" is not a number — a number is digits, maybe starting with a minus.",
                "ok 7",
            ],
        );
    }

    #[test]
    fn unhandled_task_failure_outcome_dev_and_release() {
        let src = "start a task\n    fail with \"task boom\"\nwait for all tasks";
        let (_, dev_outcome) = run_dev(src, &[]);
        match dev_outcome {
            RunOutcome::Failed { message, report } => {
                assert_eq!(message, "task boom");
                let report = report.expect("dev report");
                assert!(report.contains("what happened"), "{report}");
                assert!(report.contains("task boom"), "{report}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        let mut prog = build(src);
        let mut it = Interp::release(&mut prog);
        match it.run(&prog, src) {
            RunOutcome::Failed { message, report } => {
                assert_eq!(message, "task boom");
                assert!(report.is_none(), "release has no report");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn division_trap_outcome_has_line_and_dev_report_but_release_is_silent() {
        let src = "say 1 divided by 0\nsay \"after\"";
        let (host, outcome) = run_dev(src, &[]);
        assert!(host.stdout.is_empty(), "second say must not run");
        match outcome {
            RunOutcome::Panicked { message, report } => {
                assert_eq!(message, "panicked on line 1: cannot divide by zero.");
                assert!(report.expect("dev report").contains("what happened"));
            }
            other => panic!("expected Panicked, got {other:?}"),
        }
        let mut prog = build(src);
        let mut it = Interp::release(&mut prog);
        match it.run(&prog, src) {
            RunOutcome::Panicked { message, report } => {
                assert!(message.contains("cannot divide by zero"));
                assert!(report.is_none());
            }
            other => panic!("expected Panicked, got {other:?}"),
        }
    }

    #[test]
    fn check_that_failure_reports_operator_and_operands() {
        let cases = [
            ("check that 1 is equal to 2", "check failed: is equal to (left = 1, right = 2)"),
            ("check that 1 is not equal to 1", "check failed: is not equal to (left = 1, right = 1)"),
            ("check that 1 is greater than 2", "check failed: is greater than (left = 1, right = 2)"),
            ("check that 2 is less than 1", "check failed: is less than (left = 2, right = 1)"),
            ("check that 1 is at least 2", "check failed: is at least (left = 1, right = 2)"),
            ("check that 2 is at most 1", "check failed: is at most (left = 2, right = 1)"),
        ];
        for (src, want) in cases {
            let (_, outcome) = run_dev(src, &[]);
            match outcome {
                RunOutcome::Panicked { message, .. } => {
                    assert!(message.contains(want), "{src}: {message}");
                }
                other => panic!("expected panic for {src}, got {other:?}"),
            }
        }
        expect_says("check that 2 plus 2 is equal to 4", &[], &[]);
    }

    // ----- IO, randomness, math, ask hooks -----

    #[test]
    fn ask_reads_stdin_then_fails_at_end_of_input() {
        expect_says(
            "make first equal to ask \"first? \"\nmake second equal to ask \"second? \"\nsay \"{first}-{second}\"",
            &["one", "two"],
            &["first? ", "second? ", "one-two"],
        );
        let (host, outcome) = run_dev("make reply equal to ask \"name? \"\nsay reply", &[]);
        assert_eq!(host.stdout, vec!["name? "]);
        match outcome {
            RunOutcome::Panicked { message, .. } => {
                assert!(message.contains("`ask` reached the end of input."), "{message}");
                assert!(message.contains("line 1"), "{message}");
            }
            other => panic!("expected Panicked, got {other:?}"),
        }
    }

    #[test]
    fn ask_hook_receives_prompt_and_prior_transcript() {
        let prompts = Rc::new(RefCell::new(Vec::<String>::new()));
        let transcripts = Rc::new(RefCell::new(Vec::<Vec<String>>::new()));
        let p = prompts.clone();
        let t = transcripts.clone();
        // The hook pops answers from the end, so stack the replies in reverse order.
        let answers = Rc::new(RefCell::new(vec!["30".to_string(), "Ada".to_string()]));
        let a = answers.clone();
        let mut host = Host::new(Vec::new());
        host.ask_hook = Some(Box::new(move |prompt, transcript| {
            p.borrow_mut().push(prompt.to_string());
            t.borrow_mut().push(transcript.to_vec());
            a.borrow_mut().pop()
        }));
        let src = "make name equal to ask \"name? \"\nsay \"hello {name}\"\nmake age equal to ask \"age? \"\nsay \"age {age}\"";
        let (host, outcome) = run_host(src, host);
        assert_eq!(outcome, RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["name? ", "hello Ada", "age? ", "age 30"]);
        assert_eq!(prompts.borrow().as_slice(), &["name? ", "age? "]);
        let tr = transcripts.borrow();
        assert!(tr[0].is_empty(), "first transcript: {:?}", tr[0]);
        assert!(tr[1].contains(&"hello Ada".to_string()), "second transcript: {:?}", tr[1]);
    }

    #[test]
    fn on_output_tap_sees_every_printed_line_live() {
        let tapped = Rc::new(RefCell::new(Vec::<String>::new()));
        let t = tapped.clone();
        let mut host = Host::new(vec!["Ada".to_string()]);
        host.on_output = Some(Box::new(move |line| t.borrow_mut().push(line.to_string())));
        let src = "say \"hi\"\nmake name equal to ask \"name? \"\nsay \"ok {name}\"";
        let (host, outcome) = run_host(src, host);
        assert_eq!(outcome, RunOutcome::Completed);
        assert_eq!(host.stdout, vec!["hi", "name? ", "ok Ada"]);
        assert_eq!(*tapped.borrow(), host.stdout);
    }

    #[test]
    fn random_bounds_inclusive_and_reversed_bounds_trap() {
        expect_says("make r equal to random from 1 to 1\nsay r", &[], &["1"]);
        let src = "repeat 30 times\n    say random from 5 to 6";
        let (host, outcome) = run_dev(src, &[]);
        assert_eq!(outcome, RunOutcome::Completed);
        assert_eq!(host.stdout.len(), 30);
        for line in &host.stdout {
            assert!(line == "5" || line == "6", "out of range roll: {line}");
        }
        let m = expect_trap("make r equal to random from 5 to 1\nsay r", "has its bounds reversed");
        assert!(m.contains("`random from 5 to 1`"), "{m}");
    }

    #[test]
    fn math_square_root_floor_and_min_max() {
        let src = r#"
use math
say square root of 81
say square root of 2.25
say floor of 2.9
say floor of -2.1
say floor of 7
say bigger of 3 and 4
say bigger of 2.5 and 4
say bigger of 2.5 and 2
say smaller of 3 and 4
say smaller of 2.5 and 2
say smaller of 2.5 and 3
"#;
        expect_says(
            src,
            &[],
            &["9", "1.5", "2", "-3", "7", "4", "4", "2.5", "3", "2", "2.5"],
        );
    }

    // ----- Classes, interfaces, inheritance, ownership -----

    #[test]
    fn class_methods_fields_and_reference_aliasing() {
        let src = r#"
class box
    has value of type number
    can bump
        increase value of myself by 1
        gives back value of myself

make alpha equal to a new box with value 1
make beta equal to alpha
say bump of alpha
say bump of beta
say value of alpha
say (alpha is equal to beta)
say alpha
"#;
        expect_says(src, &[], &["2", "3", "3", "true", "a box(3)"]);
    }

    #[test]
    fn class_construction_clause_initializes_fields() {
        let src = r#"
class counter
    has count of type number
    construction
        takes number called start
        set count of myself to start
    can bump
        increase count of myself by 1
        gives back count of myself

make c equal to a new counter with start 3
say count of c
say bump of c
say bump of c
"#;
        expect_says(src, &[], &["3", "4", "5"]);
    }

    #[test]
    fn class_inheritance_override_and_inherited_method() {
        let src = r#"
class animal
    can speak
        say "..."

class dog extends animal
    can speak
        say "Woof"

class cat extends animal
    can purr
        say "purr"

make d equal to a new dog
make c equal to a new cat
speak of d
speak of c
purr of c
"#;
        expect_says(src, &[], &["Woof", "...", "purr"]);
    }

    #[test]
    fn interface_default_and_override_methods() {
        let src = r#"
interface printable
    can show
        say "default show"

class quiet does printable
    has tag of type text

class loud does printable
    has tag of type text
    can show
        say "loud {tag of myself}"

make q equal to a new quiet with tag "x"
make l equal to a new loud with tag "y"
show of q
show of l
"#;
        expect_says(src, &[], &["default show", "loud y"]);
    }

    #[test]
    fn generic_constrained_function_dispatches_interface() {
        let src = r#"
interface printable
    can show
        say "default show"

class tag does printable
    has label of type text
    can show
        say "tag {label of myself}"

function show twice
    takes anything that does printable called item
    show of item

make t equal to a new tag with label "sale"
show twice t
"#;
        expect_says(src, &[], &["tag sale"]);
    }

    #[test]
    fn generic_list_function_returns_option() {
        let src = r#"
function first item
    takes a list of some type called items
    returns some type?
    gives back first of items

make xs equal to a list of 7, 8
say first item xs
make empty equal to keep xs where it is greater than 99
say first item empty
"#;
        expect_says(src, &[], &["7", "nothing"]);
    }

    #[test]
    fn class_deinit_runs_when_the_object_is_dropped() {
        // A function-local object drops when its frame returns; the drain runs the finalizer at the next block boundary.
        let src = r#"
class resource
    has name of type text
    before last reference disappears
        say "closing {name of myself}"

function create one
    make r equal to a new resource with name "inner"
    say "using"

function demo
    create one
    say "demo done"

demo
say "after"
"#;
        expect_says(src, &[], &["using", "demo done", "closing inner", "after"]);
    }

    #[test]
    fn shared_field_method_guarded_access() {
        let src = r#"
class tally
    has shared count of type number guarded by a lock
    can add one
        returns a number
        increase count of myself by 1
        gives back count of myself

make t equal to a new tally with count 0
say add one of t
say add one of t
"#;
        expect_says(src, &[], &["1", "2"]);
    }

    #[test]
    fn owning_and_borrowed_parameters_within_owning() {
        let src = r#"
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
    make greeting equal to "hello"
    say measure greeting
    say peek "world"
"#;
        expect_says(src, &[], &["5", "5"]);
    }

    #[test]
    fn unsafe_because_region_is_transparent_at_runtime() {
        let src = "unsafe because reading a device register\n    say \"device\"";
        expect_says(src, &[], &["device"]);
    }

    // ----- Tasks and channels -----

    #[test]
    fn tasks_join_in_spawn_order_and_implicit_end_join() {
        let src = "start a task\n    say \"first\"\nstart a task\n    say \"second\"\nwait for all tasks\nsay \"done\"";
        expect_says(src, &[], &["first", "second", "done"]);
        let implicit = "start a task\n    say \"task\"\nsay \"main\"";
        expect_says(implicit, &[], &["main", "task"]);
    }

    #[test]
    fn task_keep_going_consumes_failure_and_supervised_task_fails_join() {
        let keep = "start a task keep going\n    fail with \"ignored\"\nwait for all tasks\nsay \"survived\"";
        expect_says(keep, &[], &["survived"]);
        let supervised = "start a task\n    fail with \"boom\"\nwait for all tasks\nsay \"never\"";
        let (host, outcome) = run_dev(supervised, &[]);
        assert!(host.stdout.is_empty(), "say after failed join must not run: {:?}", host.stdout);
        match outcome {
            RunOutcome::Failed { message, .. } => assert_eq!(message, "boom"),
            other => panic!("expected Failed, got {other:?}"),
        }
        let catchable = r#"
function run tasks
    can fail
    start a task
        fail with "boom"
    wait for all tasks

attempt run tasks if it fails then
    say "caught: {problem}"
otherwise
    say "ok"
"#;
        expect_says(catchable, &[], &["caught: boom"]);
    }

    #[test]
    fn nested_task_regions_join_lexically() {
        let src = r#"
start a task
    start a task
        say "inner"
    wait for all tasks
    say "inner done"
wait for all tasks
say "outer done"
"#;
        expect_says(src, &[], &["inner", "inner done", "outer done"]);
    }

    #[test]
    fn channels_formatting_empty_receive_and_task_capture() {
        let src = r#"
make queue equal to a channel of number
send 10 to queue
say queue
say receive from queue
attempt receive from queue if it fails then
    say problem
otherwise
    say result
say queue
"#;
        expect_says(
            src,
            &[],
            &[
                "a channel holding [10]",
                "10",
                "receive from an empty channel",
                "a channel holding []",
            ],
        );
        let captured = r#"
make messages equal to a channel of text
start a task
    send "hello" to messages
wait for all tasks
say receive from messages
"#;
        expect_says(captured, &[], &["hello"]);
    }

    // ----- Files and JSON -----

    #[test]
    fn file_operations_roundtrip_and_failures_in_workdir() {
        let dir = std::env::temp_dir().join(format!(
            "lagom_interp_files_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let src = r#"
use files
attempt write file "hello" at "notes.txt" if it fails then
    say "write failed: {problem}"
otherwise
    say "write: {result}"
attempt append file " world" at "notes.txt" if it fails then
    say problem
otherwise
    say "append: {result}"
attempt open file at "notes.txt" if it fails then
    say problem
otherwise
    say "read: {result}"
make here equal to file exists at "notes.txt"
say here
make bytes equal to file size at "notes.txt"
say bytes
attempt delete file at "notes.txt" if it fails then
    say problem
otherwise
    say "deleted"
make still here equal to file exists at "notes.txt"
say still here
attempt delete file at "missing.txt" if it fails then
    say "delete failed"
otherwise
    say result
attempt open file at "missing.txt" if it fails then
    say "missing: {problem}"
otherwise
    say result
attempt file size at "missing.txt" if it fails then
    say "size: {problem}"
otherwise
    say result
attempt write file "nested" at "sub/dir/file.txt" if it fails then
    say problem
otherwise
    say "nested ok"
attempt open file at "sub/dir/file.txt" if it fails then
    say problem
otherwise
    say result
attempt delete file at "sub/dir/file.txt" if it fails then
    say problem
otherwise
    say "cleanup"
attempt delete file at "missing folder/file.txt" if it fails then
    say "unexpected"
otherwise
    say "cleanup ok"
"#;
        let (host, outcome) = run_host(src, Host::with_workdir(Vec::new(), dir.clone()));
        assert_eq!(outcome, RunOutcome::Completed, "{outcome:?}");
        let lines = &host.stdout;
        assert_eq!(
            &lines[..8],
            &[
                "write: hello",
                "append:  world",
                "read: hello world",
                "true",
                "11",
                "deleted",
                "false",
                "true",
            ],
            "file outputs: {lines:?}"
        );
        // The OS error text after the colon depends on the platform; the message frame is the contract.
        assert!(lines[8].starts_with("missing: could not open \"missing.txt\": "), "{}", lines[8]);
        assert!(lines[8].ends_with('.'), "{}", lines[8]);
        assert!(lines[9].starts_with("size: could not measure \"missing.txt\": "), "{}", lines[9]);
        assert!(lines[9].ends_with('.'), "{}", lines[9]);
        assert_eq!(
            &lines[10..],
            &["nested ok", "nested", "cleanup", "cleanup ok"],
            "file outputs: {lines:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_parse_format_and_error_messages() {
        let src = r#"
use json
make record equal to a map from "name" to "Ada"
make encoded equal to json text from record
say encoded
make numbers equal to a list of 1, 2, 3
say json text from numbers
attempt json from encoded if it fails then
    say problem
otherwise
    say result
    say size of result
    say result at "name"
attempt json from "[true, null]" if it fails then
    say problem
otherwise
    say result
make bad equal to "[bad]"
attempt json from bad if it fails then
    say problem
otherwise
    say result
attempt json from "1 2" if it fails then
    say problem
otherwise
    say result
"#;
        expect_says(
            src,
            &[],
            &[
                "{\"name\": \"Ada\"}",
                "[1, 2, 3]",
                "{name: Ada}",
                "1",
                "Ada",
                "[true, nothing]",
                "this text is not valid JSON: unexpected character at position 1",
                "this text is not valid JSON: unexpected text after the value at character 2",
            ],
        );
    }

    // ----- Test runner, entry scope, profiling, debugger, LOM -----

    #[test]
    fn run_tests_reports_pass_fail_and_trap_with_reports() {
        let src = r#"
test "addition works"
    check that 2 plus 2 is equal to 4

test "a wrong check"
    check that 1 is equal to 2

test "a trapping check"
    make xs equal to a list of 1
    check that xs at 9 is equal to 0
"#;
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        let results = it.run_tests(&prog, src);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].name, "addition works");
        assert!(results[0].passed, "first test passes");
        assert!(results[0].message.is_none());
        assert!(!results[1].passed, "second test fails");
        let msg = results[1].message.clone().expect("message");
        assert!(msg.contains("check failed: is equal to (left = 1, right = 2)"), "{msg}");
        assert!(results[1].report.as_ref().expect("dev report").contains("what happened"));
        assert!(!results[2].passed, "third test traps");
        let msg = results[2].message.clone().expect("message");
        assert!(msg.contains("past the end"), "{msg}");
        assert!(results[2].report.as_ref().expect("dev report").contains("xs"));
        // Release runs carry no LOM report, passing or failing.
        let mut release_prog = build(src);
        let mut release = Interp::release(&mut release_prog);
        let out = release.run_tests(&release_prog, src);
        assert!(out[0].passed);
        assert!(out[1].report.is_none() && out[2].report.is_none());
    }

    #[test]
    fn run_tests_property_counterexample_and_report() {
        let src = r#"
test "impossible property"
    try 5 random n from 1 to 10
        check that n is less than 1

test "commutative property"
    try 5 random n from 1 to 10, m from 1 to 10
        check that n plus m is equal to m plus n
"#;
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        let results = it.run_tests(&prog, src);
        assert_eq!(results.len(), 2);
        assert!(!results[0].passed, "always-false property must fail");
        let msg = results[0].message.clone().expect("message");
        assert!(msg.contains("counterexample: n = "), "{msg}");
        assert!(results[0].report.is_some());
        assert!(results[1].passed, "commutative property passes: {:?}", results[1].message);
    }

    #[test]
    fn entry_scope_and_entry_values_capture_final_bindings() {
        let src = "make score equal to 10\nmake name equal to \"Ada\"\nsay score";
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        assert_eq!(it.run(&prog, src), RunOutcome::Completed);
        let scope = it.entry_scope();
        assert!(
            scope.iter().any(|(n, t, v)| n == "score" && *t == Type::Number && v == "10"),
            "scope: {scope:?}"
        );
        assert!(
            scope.iter().any(|(n, t, v)| n == "name" && *t == Type::Text && v == "Ada"),
            "scope: {scope:?}"
        );
        assert!(
            scope.iter().all(|(n, _, _)| !n.starts_with('%')),
            "compiler temporaries must not be exposed: {scope:?}"
        );
        let values = it.entry_values();
        assert!(
            values.iter().any(|(n, v)| n == "score" && matches!(v, Value::Number(10))),
            "values: {values:?}"
        );
        assert!(
            values.iter().any(|(n, v)| n == "name" && matches!(v, Value::Text(s) if s == "Ada")),
            "values: {values:?}"
        );
    }

    #[test]
    fn profile_records_exact_call_counts_and_inclusive_times() {
        let src = r#"
function double
    takes number called n
    returns a number
    gives back n times 2

function apply three
    takes number called n
    returns a number
    make first equal to double n
    make second equal to double first
    make third equal to double second
    gives back third

say apply three 1
"#;
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        it.set_profile(true);
        assert!(it.is_profiled());
        assert_eq!(it.run(&prog, src), RunOutcome::Completed);
        assert_eq!(it.host.stdout, vec!["8"]);
        let calls = it.function_calls();
        assert_eq!(
            calls,
            &[("apply three".to_string(), 1), ("double".to_string(), 3)],
            "calls: {calls:?}"
        );
        let times = it.function_times();
        let double = times.iter().find(|t| t.function == "double").expect("double timed");
        assert_eq!(double.runs, 3);
        assert_eq!(it.function_calls_dropped(), 0);
        assert_eq!(it.function_times_dropped(), 0);
        // Profiling off records nothing.
        let mut off_prog = build(src);
        let mut off = Interp::dev(&mut off_prog);
        assert!(!off.is_profiled());
        off.run(&off_prog, src);
        assert!(off.function_calls().is_empty());
        assert!(off.function_times().is_empty());
    }

    #[test]
    fn debug_hook_records_locals_and_can_stop_the_run() {
        struct RecordingHook {
            seen: Rc<RefCell<Vec<(String, Span, Vec<(String, String)>)>>>,
            stop_at: Option<usize>,
        }
        impl DebugHook for RecordingHook {
            fn wants(&mut self, _function: &str, _span: Span) -> bool {
                true
            }
            fn pause(
                &mut self,
                function: &str,
                span: Span,
                locals: &[(String, String)],
            ) -> bool {
                let mut s = self.seen.borrow_mut();
                s.push((function.to_string(), span, locals.to_vec()));
                match self.stop_at {
                    Some(n) => s.len() < n,
                    None => true,
                }
            }
        }
        let src = "make score equal to 7\nsay score plus 1";
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        it.set_debug(Box::new(RecordingHook { seen: seen.clone(), stop_at: None }));
        assert_eq!(it.run(&prog, src), RunOutcome::Completed);
        assert_eq!(it.host.stdout, vec!["8"]);
        assert!(!seen.borrow().is_empty(), "the hook must see instructions");
        let saw_score = seen.borrow().iter().any(|(_, _, locals)| {
            locals.iter().any(|(n, v)| n == "score" && v == "7")
        });
        assert!(saw_score, "hook must see the score binding: {:?}", seen.borrow());
        assert!(seen.borrow().iter().all(|(f, _, _)| f == "main"), "frame name");

        // Returning false from pause stops the run without an error.
        let stopped = Rc::new(RefCell::new(Vec::new()));
        let mut prog2 = build(src);
        let mut it2 = Interp::dev(&mut prog2);
        it2.set_debug(Box::new(RecordingHook { seen: stopped.clone(), stop_at: Some(1) }));
        assert_eq!(it2.run(&prog2, src), RunOutcome::Completed);
        assert!(it2.host.stdout.is_empty(), "stopped before the say: {:?}", it2.host.stdout);
        assert_eq!(stopped.borrow().len(), 1);
    }

    #[test]
    fn dev_ring_records_task_events_and_task_runs_are_captured() {
        let src = "start a task\n    say \"one\"\nstart a task keep going\n    fail with \"ignored\"\nwait for all tasks";
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        assert_eq!(it.run(&prog, src), RunOutcome::Completed);
        assert_eq!(it.host.stdout, vec!["one"]);
        let ring = it.ring().expect("dev ring");
        let events = ring.events();
        assert!(events.iter().any(|e| matches!(e, LomEvent::TaskSpawn { .. })), "{events:?}");
        assert!(events.iter().any(|e| matches!(e, LomEvent::TaskStart { .. })), "{events:?}");
        assert!(events.iter().any(|e| matches!(e, LomEvent::TaskEnd { failed: true, .. })), "{events:?}");
        assert!(events.iter().any(|e| matches!(e, LomEvent::TaskJoin { count: 2 })), "{events:?}");
        let runs = it.task_runs();
        assert_eq!(runs.len(), 2, "runs: {runs:?}");
        assert!(!runs[0].failed, "first task succeeded");
        assert!(runs[1].failed, "second task failed even though keep going consumed it");
        assert_eq!(it.task_runs_dropped(), 0);
        // Release has no ring and records no task runs.
        let mut release_prog = build(src);
        let mut release = Interp::release(&mut release_prog);
        assert_eq!(release.run(&release_prog, src), RunOutcome::Completed);
        assert!(release.ring().is_none());
        assert!(release.task_runs().is_empty());
    }

    // ----- Direct Value/helper tests (catch branch-level mutations) -----

    #[test]
    fn value_format_covers_every_variant() {
        let text = |s: &str| Value::Text(s.to_string());
        assert_eq!(Value::Number(-5).format(), "-5");
        assert_eq!(Value::Decimal(2.5).format(), "2.5");
        assert_eq!(Value::Decimal(4.0).format(), "4");
        assert_eq!(Value::Decimal(f64::NAN).format(), "not a number");
        assert_eq!(Value::Decimal(f64::INFINITY).format(), "infinity");
        assert_eq!(Value::Decimal(f64::NEG_INFINITY).format(), "-infinity");
        assert_eq!(text("hi").format(), "hi");
        assert_eq!(Value::Boolean(true).format(), "true");
        assert_eq!(Value::Boolean(false).format(), "false");
        assert_eq!(Value::Nothing.format(), "nothing");
        assert_eq!(
            Value::List(vec![Value::Number(1), text("a"), Value::Boolean(true)]).format(),
            "[1, a, true]"
        );
        assert_eq!(
            Value::Map(vec![(text("a"), Value::Number(1)), (text("b"), Value::Nothing)]).format(),
            "{a: 1, b: nothing}"
        );
        assert_eq!(
            Value::Pair(Box::new(Value::Number(3)), Box::new(text("x"))).format(),
            "(3, x)"
        );
        assert_eq!(
            Value::Struct {
                name: "point".to_string(),
                fields: vec![Value::Number(1), Value::Number(2)]
            }
            .format(),
            "point(1, 2)"
        );
        let fields = Rc::new(RefCell::new(vec![Value::Number(5)]));
        assert_eq!(
            Value::Object { name: "counter".to_string(), fields, on_drop: None }.format(),
            "a counter(5)"
        );
        let closure = Value::Closure { function: "%lambda".to_string(), captures: vec![] };
        assert_eq!(closure.format(), "a function");
        let queue = Rc::new(RefCell::new(vec![Value::Number(1), text("two")]));
        assert_eq!(Value::Channel(queue).format(), "a channel holding [1, two]");
    }

    #[test]
    fn values_equal_helper_covers_every_branch() {
        let text = |s: &str| Value::Text(s.to_string());
        let list = |vs: Vec<Value>| Value::List(vs);
        assert!(values_equal(&Value::Number(2), &Value::Number(2)));
        assert!(!values_equal(&Value::Number(2), &Value::Number(3)));
        assert!(values_equal(&Value::Number(2), &Value::Decimal(2.0)));
        assert!(values_equal(&Value::Decimal(2.0), &Value::Number(2)));
        assert!(!values_equal(&Value::Number(2), &Value::Decimal(2.5)));
        assert!(values_equal(&Value::Decimal(2.5), &Value::Decimal(2.5)));
        assert!(!values_equal(&Value::Decimal(2.5), &Value::Decimal(2.6)));
        assert!(values_equal(&text("a"), &text("a")));
        assert!(!values_equal(&text("a"), &text("b")));
        assert!(values_equal(&Value::Boolean(true), &Value::Boolean(true)));
        assert!(!values_equal(&Value::Boolean(true), &Value::Boolean(false)));
        assert!(values_equal(&Value::Nothing, &Value::Nothing));
        assert!(!values_equal(&Value::Nothing, &Value::Number(0)));
        assert!(values_equal(&list(vec![Value::Number(1), text("x")]), &list(vec![Value::Number(1), text("x")])));
        assert!(!values_equal(&list(vec![Value::Number(1)]), &list(vec![Value::Number(1), Value::Number(2)])));
        assert!(!values_equal(&list(vec![Value::Number(1)]), &list(vec![Value::Number(2)])));
        let m1 = Value::Map(vec![(text("a"), Value::Number(1)), (text("b"), Value::Number(2))]);
        let m2 = Value::Map(vec![(text("b"), Value::Number(2)), (text("a"), Value::Number(1))]);
        let m3 = Value::Map(vec![(text("a"), Value::Number(1))]);
        let m4 = Value::Map(vec![(text("a"), Value::Number(9)), (text("b"), Value::Number(2))]);
        assert!(values_equal(&m1, &m2), "map equality is order-insensitive");
        assert!(!values_equal(&m1, &m3), "different map lengths");
        assert!(!values_equal(&m1, &m4), "different map values");
        let p1 = Value::Pair(Box::new(Value::Number(1)), Box::new(text("x")));
        let p2 = Value::Pair(Box::new(Value::Number(1)), Box::new(text("x")));
        let p3 = Value::Pair(Box::new(Value::Number(2)), Box::new(text("x")));
        assert!(values_equal(&p1, &p2));
        assert!(!values_equal(&p1, &p3));
        let s = |name: &str, fields: Vec<Value>| Value::Struct { name: name.to_string(), fields };
        assert!(values_equal(&s("p", vec![Value::Number(1)]), &s("p", vec![Value::Number(1)])));
        assert!(!values_equal(&s("p", vec![Value::Number(1)]), &s("q", vec![Value::Number(1)])));
        assert!(!values_equal(&s("p", vec![Value::Number(1)]), &s("p", vec![Value::Number(2)])));
        assert!(!values_equal(&s("p", vec![Value::Number(1)]), &s("p", vec![Value::Number(1), Value::Number(2)])));
        let storage = Rc::new(RefCell::new(vec![Value::Number(1)]));
        let other_storage = Rc::new(RefCell::new(vec![Value::Number(1)]));
        let o1 = Value::Object { name: "b".to_string(), fields: storage.clone(), on_drop: None };
        let o2 = Value::Object { name: "b".to_string(), fields: storage, on_drop: None };
        let o3 = Value::Object { name: "b".to_string(), fields: other_storage, on_drop: None };
        assert!(values_equal(&o1, &o2), "same object identity");
        assert!(!values_equal(&o1, &o3), "distinct objects with equal fields are not equal");
        let c1 = Value::Closure { function: "%f".to_string(), captures: vec![Value::Number(1)] };
        let c2 = Value::Closure { function: "%f".to_string(), captures: vec![Value::Number(2)] };
        let c3 = Value::Closure { function: "%g".to_string(), captures: vec![Value::Number(1)] };
        assert!(values_equal(&c1, &c2), "closure equality compares the function name");
        assert!(!values_equal(&c1, &c3));
        assert!(!values_equal(&Value::Number(1), &text("1")));
        assert!(!values_equal(&list(vec![]), &Value::Map(vec![])));
    }

    #[test]
    fn format_decimal_and_trap_render_helpers() {
        assert_eq!(format_decimal(1.5), "1.5");
        assert_eq!(format_decimal(-2.25), "-2.25");
        assert_eq!(format_decimal(f64::NAN), "not a number");
        assert_eq!(format_decimal(f64::INFINITY), "infinity");
        assert_eq!(format_decimal(f64::NEG_INFINITY), "-infinity");
        let src = "line one\nline two\nline three";
        let trap = Trap { message: "boom".to_string(), span: Span::new(9, 13) };
        assert_eq!(trap.render(src), "panicked on line 2: boom");
        let trap1 = Trap { message: "zero".to_string(), span: Span::new(0, 1) };
        assert_eq!(trap1.render(src), "panicked on line 1: zero");
    }

    #[test]
    fn index_of_boundaries_and_messages() {
        let span = Span::new(0, 1);
        assert_eq!(index_of(3, 0, span).unwrap(), 0);
        assert_eq!(index_of(3, 2, span).unwrap(), 2);
        let err = index_of(3, 3, span).unwrap_err();
        assert_eq!(err.message, "index 3 is past the end of this list (3 items).");
        let err = index_of(0, 0, span).unwrap_err();
        assert_eq!(err.message, "index 0 is past the end of this list (0 items).");
        let err = index_of(3, -1, span).unwrap_err();
        assert_eq!(err.message, "a list index cannot be negative, but this is -1.");
        assert_eq!(err.span, span);
    }

    #[test]
    fn convert_helper_all_branches() {
        fn value(out: ConvertOutcome) -> String {
            match out {
                ConvertOutcome::Value(v) => v.format(),
                ConvertOutcome::Fail(m) => panic!("unexpected failure: {m}"),
            }
        }
        fn fail(out: ConvertOutcome) -> String {
            match out {
                ConvertOutcome::Fail(m) => m,
                ConvertOutcome::Value(v) => panic!("unexpected value: {}", v.format()),
            }
        }
        let t = |s: &str| Value::Text(s.to_string());
        assert_eq!(value(convert(Conv::ToNumber, t(" 42 "))), "42");
        assert_eq!(value(convert(Conv::ToNumber, t("-7"))), "-7");
        assert_eq!(
            fail(convert(Conv::ToNumber, t("3.5"))),
            "\"3.5\" is not a number — a number is digits, maybe starting with a minus."
        );
        assert_eq!(fail(convert(Conv::ToNumber, Value::Number(1))), "`number from` needs text, but got 1.");
        assert_eq!(value(convert(Conv::ToDecimal, t(" 2.5 "))), "2.5");
        assert_eq!(value(convert(Conv::ToDecimal, t("1e2"))), "100");
        assert_eq!(fail(convert(Conv::ToDecimal, t("inf"))), "\"inf\" is not a decimal.");
        assert_eq!(fail(convert(Conv::ToDecimal, t("nan"))), "\"nan\" is not a decimal.");
        assert_eq!(fail(convert(Conv::ToDecimal, Value::Number(1))), "`decimal from` needs text, but got 1.");
        assert_eq!(value(convert(Conv::ToText, Value::Number(12))), "12");
        assert_eq!(value(convert(Conv::ToText, Value::Boolean(false))), "false");
        assert_eq!(value(convert(Conv::ToText, Value::Nothing)), "nothing");
        assert_eq!(value(convert(Conv::ToText, Value::List(vec![Value::Number(1)]))), "[1]");
    }

    #[test]
    fn binop_helper_truth_tables_contains_and_errors() {
        let span = Span::new(0, 1);
        let b = |x: bool| Value::Boolean(x);
        for (l, r, and_want, or_want) in [
            (true, true, "true", "true"),
            (true, false, "false", "true"),
            (false, true, "false", "true"),
            (false, false, "false", "false"),
        ] {
            let and = binop(BinOp::And, b(l), b(r), span).ok().expect("and ok").format();
            let or = binop(BinOp::Or, b(l), b(r), span).ok().expect("or ok").format();
            assert_eq!(and, and_want, "{l} and {r}");
            assert_eq!(or, or_want, "{l} or {r}");
        }
        let t = |s: &str| Value::Text(s.to_string());
        assert_eq!(binop(BinOp::Contains, t("hello"), t("ell"), span).ok().unwrap().format(), "true");
        assert_eq!(binop(BinOp::Contains, t("hello"), t("xyz"), span).ok().unwrap().format(), "false");
        let err = binop(BinOp::Contains, Value::Number(1), t("x"), span).err().expect("contains error");
        match err {
            Exit::Trap(trap) => assert!(trap.message.contains("`contains` needs two texts"), "{}", trap.message),
            _ => panic!("expected trap"),
        }
        let err = binop(BinOp::And, Value::Number(1), b(true), span).err().expect("and error");
        match err {
            Exit::Trap(trap) => assert!(trap.message.contains("cannot be put in order"), "{}", trap.message),
            _ => panic!("expected trap"),
        }
        let err = binop(BinOp::Add, Value::Number(1), t("x"), span).err().expect("add error");
        match err {
            Exit::Trap(trap) => assert!(trap.message.contains("1 and x"), "{}", trap.message),
            _ => panic!("expected trap"),
        }
        assert!(binop(BinOp::Max, Value::List(vec![]), Value::List(vec![]), span).is_err());
        assert!(binop(BinOp::Min, Value::Number(1), t("b"), span).is_err());
    }

    #[test]
    fn compare_and_cmp_text_helpers() {
        let span = Span::new(0, 1);
        let n = Value::Number;
        let d = Value::Decimal;
        assert!(compare(BinOp::Equal, n(2), n(2), span).ok().expect("compare"));
        assert!(!compare(BinOp::Equal, n(2), n(3), span).ok().expect("compare"));
        assert!(compare(BinOp::NotEqual, n(2), n(3), span).ok().expect("compare"));
        assert!(!compare(BinOp::NotEqual, n(2), n(2), span).ok().expect("compare"));
        assert!(compare(BinOp::Greater, n(3), n(2), span).ok().expect("compare"));
        assert!(!compare(BinOp::Greater, n(2), n(2), span).ok().expect("compare"));
        assert!(compare(BinOp::Less, n(2), n(3), span).ok().expect("compare"));
        assert!(!compare(BinOp::Less, n(3), n(2), span).ok().expect("compare"));
        assert!(compare(BinOp::AtLeast, n(2), n(2), span).ok().expect("compare"));
        assert!(!compare(BinOp::AtLeast, n(1), n(2), span).ok().expect("compare"));
        assert!(compare(BinOp::AtMost, n(2), n(2), span).ok().expect("compare"));
        assert!(!compare(BinOp::AtMost, n(3), n(2), span).ok().expect("compare"));
        // Mixed number/decimal compares numerically.
        assert!(compare(BinOp::Equal, n(2), d(2.0), span).ok().expect("compare"));
        assert!(compare(BinOp::Less, n(2), d(2.5), span).ok().expect("compare"));
        assert!(compare(BinOp::Greater, d(2.5), n(2), span).ok().expect("compare"));
        // Text and booleans compare in the ordered path.
        assert!(compare(BinOp::Less, Value::Text("a".into()), Value::Text("b".into()), span).ok().expect("compare"));
        assert!(compare(BinOp::Greater, Value::Boolean(true), Value::Boolean(false), span).ok().expect("compare"));
        // Structural equality falls back to values_equal for non-ordered values.
        assert!(compare(
            BinOp::Equal,
            Value::List(vec![Value::Number(1)]),
            Value::List(vec![Value::Number(1)]),
            span
        )
        .ok()
        .expect("compare"));
        assert!(compare(
            BinOp::NotEqual,
            Value::List(vec![Value::Number(1)]),
            Value::List(vec![Value::Number(2)]),
            span
        )
        .ok()
        .expect("compare"));
        // Ordered comparison of non-ordered values traps.
        let err = compare(BinOp::Greater, Value::List(vec![]), Value::List(vec![]), span).err().expect("compare error");
        match err {
            Exit::Trap(trap) => assert!(trap.message.contains("cannot be put in order"), "{}", trap.message),
            _ => panic!("expected trap"),
        }
        let names = [
            (BinOp::Add, "plus"),
            (BinOp::Sub, "minus"),
            (BinOp::Mul, "times"),
            (BinOp::Div, "divided by"),
            (BinOp::DivEvenly, "divided evenly by"),
            (BinOp::Rem, "remainder of"),
            (BinOp::And, "and"),
            (BinOp::Or, "or"),
            (BinOp::Equal, "is equal to"),
            (BinOp::NotEqual, "is not equal to"),
            (BinOp::Greater, "is greater than"),
            (BinOp::Less, "is less than"),
            (BinOp::AtLeast, "is at least"),
            (BinOp::AtMost, "is at most"),
            (BinOp::Contains, "contains"),
            (BinOp::Max, "bigger of"),
            (BinOp::Min, "smaller of"),
        ];
        for (op, want) in names {
            assert_eq!(cmp_text(op), want);
        }
    }

    #[test]
    fn value_order_and_json_helper_edge_cases() {
        use std::cmp::Ordering;
        let n = Value::Number;
        let d = Value::Decimal;
        let t = |s: &str| Value::Text(s.to_string());
        assert_eq!(value_order(&n(1), &n(2)), Ordering::Less);
        assert_eq!(value_order(&n(2), &n(1)), Ordering::Greater);
        assert_eq!(value_order(&n(2), &n(2)), Ordering::Equal);
        assert_eq!(value_order(&n(2), &d(2.5)), Ordering::Less);
        assert_eq!(value_order(&d(2.5), &n(2)), Ordering::Greater);
        assert_eq!(value_order(&d(f64::NAN), &d(1.0)), Ordering::Equal);
        assert_eq!(value_order(&t("a"), &t("b")), Ordering::Less);
        assert_eq!(value_order(&Value::Boolean(false), &Value::Boolean(true)), Ordering::Less);
        // Mixed kinds rank boolean < number/decimal < text < others.
        assert_eq!(value_order(&Value::Boolean(true), &n(0)), Ordering::Less);
        assert_eq!(value_order(&n(999), &t("a")), Ordering::Less);
        assert_eq!(value_order(&t("z"), &Value::List(vec![])), Ordering::Less);
        assert_eq!(value_order(&Value::List(vec![]), &Value::Map(vec![])), Ordering::Equal);

        assert_eq!(json_parse("null").unwrap().format(), "nothing");
        assert_eq!(json_parse("true").unwrap().format(), "true");
        assert_eq!(json_parse(" 12 ").unwrap().format(), "12");
        assert_eq!(json_parse("-2.5").unwrap().format(), "-2.5");
        assert_eq!(json_parse("1e2").unwrap().format(), "100");
        assert_eq!(json_parse("\"a\\nb\"").unwrap().format(), "a\nb");
        assert_eq!(json_parse("{}").unwrap().format(), "{}");
        assert_eq!(json_parse("[]").unwrap().format(), "[]");
        assert_eq!(json_parse(" [1, 2] ").unwrap().format(), "[1, 2]");
        assert_eq!(json_parse("{\"k\": true}").unwrap().format(), "{k: true}");
        assert!(json_parse("1 2").unwrap_err().contains("unexpected text after the value at character 2"));
        assert!(json_parse("{\"a\" 1}").unwrap_err().contains("expected ':'"));
        assert!(json_parse("[1 2]").unwrap_err().contains("expected ',' or ']'"));
        assert!(json_parse("{\"a\": 1").unwrap_err().contains("expected ',' or '}'"));
        assert!(json_parse("tru").unwrap_err().contains("expected 'true'"));
        assert!(json_parse("\"unterminated").unwrap_err().contains("the string never closed"));
        assert!(json_parse("\"\\x\"").unwrap_err().contains("bad escape"));
        assert!(json_parse("@").unwrap_err().contains("unexpected character"));
        let t = |s: &str| Value::Text(s.to_string());
        assert_eq!(json_format(&Value::Number(1)), "1");
        assert_eq!(json_format(&Value::Boolean(true)), "true");
        assert_eq!(json_format(&Value::Nothing), "null");
        assert_eq!(json_format(&t("a\"b\n")), "\"a\\\"b\\n\"");
        assert_eq!(json_format(&Value::List(vec![Value::Number(1), Value::Nothing])), "[1, null]");
        assert_eq!(
            json_format(&Value::Map(vec![(t("a"), Value::Number(1))])),
            "{\"a\": 1}"
        );
        assert_eq!(
            json_format(&Value::Pair(Box::new(Value::Number(1)), Box::new(Value::Number(2)))),
            "[1, 2]"
        );
        assert_eq!(
            json_format(&Value::Struct { name: "p".into(), fields: vec![Value::Number(1)] }),
            "{\"p\": 1}"
        );
        let fields = Rc::new(RefCell::new(vec![Value::Number(1)]));
        assert_eq!(
            json_format(&Value::Object { name: "o".into(), fields, on_drop: None }),
            "null"
        );
        assert_eq!(json_format(&Value::Closure { function: "%f".into(), captures: vec![] }), "null");
        assert_eq!(json_string_lit("plain"), "\"plain\"");
        assert_eq!(json_string_lit("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_string_lit("a\\b"), "\"a\\\\b\"");
        assert_eq!(json_string_lit("a\nb\rc\td"), "\"a\\nb\\rc\\td\"");
        assert_eq!(json_string_lit("\u{1}"), "\"\\u0001\"");
        assert_eq!(json_string_lit("\u{e9}"), "\"\u{e9}\"");
    }

    #[test]
    fn host_random_sequence_is_deterministic_per_seed() {
        let mut a = Host::with_seed(Vec::new(), 7);
        let mut b = Host::with_seed(Vec::new(), 7);
        let mut c = Host::with_seed(Vec::new(), 8);
        let a1 = a.next_random();
        let a2 = a.next_random();
        let b1 = b.next_random();
        let b2 = b.next_random();
        assert_eq!((a1, a2), (b1, b2), "same seed replays");
        assert_ne!(a1, a2, "the sequence advances");
        assert_ne!(a1, c.next_random(), "different seeds differ");
        // with_seed forces the seed odd so a zero seed cannot freeze xorshift.
        let mut zero = Host::with_seed(Vec::new(), 0);
        assert_ne!(zero.next_random(), 0);
        let mut seeded = Host::new(Vec::new());
        assert_ne!(seeded.next_random(), 0);
    }
}
