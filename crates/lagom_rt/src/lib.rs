// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom runtime (M0 surface), linked into every native executable.
//!
//! Spec anchors: 21.1 (the `lagom_rt` row: "format, text/list boxing, i64 checked arithmetic traps, LOM ring shim"), 8.2 (single data language), 13.1 (errors are values; crashes abort), S-9 (one formatting place shared by `say`/interpolation/`text from`), D-10/D-30 (numeric rules, structural equality), §9 (value semantics), §26.5 (the LOM ring shim + release identity).
//!
//! # ABI contract with generated code
//!
//! Generated code never passes Rust values across the boundary.
//! Every value is two i64s, `(tag, payload)`, so every signature is plain integers and pointers on every platform (no struct-return ABI questions).
//!
//! - `tag`: the `Value::TAG_*` discriminants below.
//! - `payload`: number bits (i64), decimal bits (`f64::to_bits`), boolean 0/1, or a pointer to a heap box (`*mut Value`) for text/list/map/pair/struct. Boxes are created and owned by the runtime; the M0 bootstrap leaks them (ARC is the M1 milestone, docs/05, logged in the M0 report).
//!
//! - Producing operations: `rt_x(out: *mut i64, …) -> i64`. `out` points at a 16-byte caller stack area receiving `(tag, payload)`; the return is a status: `0` ok, `1` failed (the message is in the fail slot). Panics exit the process inside rt and never return.
//! - Void operations (say, field set, LOM probes) return nothing.
//! - User function calls (Cranelift → Cranelift) return three i64s `(tag, payload, failed)`; on `failed = 1` the message is in the fail slot. This convention never crosses into Rust.
//!
//! ## The error model (13.1)
//!
//! The fail slot is a thread-local holding the in-flight failure message.
//! A failing instruction or `fail with` stores it; the innermost attempt's landing-pad code reads (and consumes) it with `rt_take_fail`.
//! Propagation is "return `failed = 1` without touching the slot", so the message rides up the frame chain until a pad or the program boundary consumes it.
//! At most one failure is in flight at a time (execution is sequential), so the slot needs no queueing.
//!
//! ## The LOM shim (§26.5)
//!
//! Dev builds emit probe calls (`rt_lom_*`) into a bounded [`lagom_mir::EventRing`]; release builds emit none, so the ring stays empty and the unhandled-failure output is the bare failure line.
//! The release-identity invariant holds by construction.
//! The failure report uses the same renderer as the interpreter (`lagom_mir::failure_report`), fed by `rt_lom_set_source` at program start.
//!
//! Panics print `panicked on line {line}: {message}` and exit 101, exactly the interpreter's `Trap::render` format (differential parity is a test).

use lagom_mir::{failure_report, BinOp as MirBinOp, EventRing, LomEvent};
use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::io::Write as _;
use std::os::raw::c_char;
use std::rc::Rc;
use std::sync::Mutex;

// The boxed value (8.2's single data language)

pub type ListRef = Rc<Vec<Value>>;
pub type MapRef = Rc<Vec<(Value, Value)>>;
pub type StructRef = Rc<(String, Vec<Value>)>;

/// A class instance's shared, mutable field storage (10.2/9.3).
/// The inner `RefCell` is what makes copies references: deep-clone clones the `Rc`, never the cells.
pub type ObjectRef = Rc<(String, RefCell<Vec<Value>>)>;

/// The compiled finalizer ABI (10.4): the one-parameter user ABI `(out, receiver_tag, receiver_payload)` writes the `(tag, payload, failed)` return triple through `out` (always `(nothing, 0, 0)`: finalizers return nothing and cannot fail, R-20.3).
pub type DeinitFn = unsafe extern "C" fn(out: *mut i64, recv_tag: i64, recv_pay: i64);

/// Class name → compiled `deinit <class>` function, registered by generated init before `lagom_main` runs.
static DEINIT_FNS: Mutex<Vec<(String, DeinitFn)>> = Mutex::new(Vec::new());

// Every constructed object of a class that has a finalizer, awaiting the final sweep.
// The native backend's value boxes are leaked by design (the M0 bootstrap model), so an `Rc`-drop hook cannot fire there.
// Instead the runtime remembers finalizable objects at construction and runs their `before last reference disappears` bodies when the program ends, after `lagom_main` unwinds, which is where a script body's locals go out of scope.
// Classes without a finalizer never register, so release builds pay no overhead.
// The interpreter backend implements the precise per-drop semantics and is the reference (see `lagom_interp`).
thread_local! {
    static PENDING_DEINITS: RefCell<Vec<ObjectRef>> = const { RefCell::new(Vec::new()) };
}

/// The runtime value.
/// Machine types stay unboxed; the general data language is boxed (§8.2).
/// Text shares its `Rc<String>` on copy.
/// Text is immutable at M0, so sharing it gives the same result as copying.
/// Mutable containers deep-copy.
#[derive(Clone, Debug)]
pub enum Value {
    /// D-10: `number` is i64.
    Number(i64),
    /// D-10: `decimal` is f64.
    Decimal(f64),
    Text(Rc<String>),
    Boolean(bool),
    /// The option sentinel (8.5, D-34).
    Nothing,
    List(ListRef),
    Map(MapRef),
    Pair(Box<Value>, Box<Value>),
    Struct(StructRef),
    /// A class instance (10.2), an ARC'd reference (9.3): every copy shares the same `RefCell` field storage, so field writes through any alias mutate the one object; equality is identity (R-6, `Rc::ptr_eq`).
    Object(ObjectRef),
    /// A closure value (11.1): the synthetic function's interned name plus its captured values.
    /// Calling one goes through `rt_call_closure`.
    Closure(Rc<(String, Vec<Value>)>),
}

impl Value {
    pub const TAG_NUMBER: i64 = 0;
    pub const TAG_DECIMAL: i64 = 1;
    pub const TAG_TEXT: i64 = 2;
    pub const TAG_BOOLEAN: i64 = 3;
    pub const TAG_NOTHING: i64 = 4;
    pub const TAG_LIST: i64 = 5;
    pub const TAG_MAP: i64 = 6;
    pub const TAG_PAIR: i64 = 7;
    pub const TAG_STRUCT: i64 = 8;
    pub const TAG_OBJECT: i64 = 10;
    /// The fail payload of a user-call return (`failed = 1`).
    pub const TAG_FAILED: i64 = 9;

    pub fn tag(&self) -> i64 {
        match self {
            Value::Number(_) => Self::TAG_NUMBER,
            Value::Decimal(_) => Self::TAG_DECIMAL,
            Value::Text(_) => Self::TAG_TEXT,
            Value::Boolean(_) => Self::TAG_BOOLEAN,
            Value::Nothing => Self::TAG_NOTHING,
            Value::List(_) => Self::TAG_LIST,
            Value::Map(_) => Self::TAG_MAP,
            Value::Pair(..) => Self::TAG_PAIR,
            Value::Struct(_) => Self::TAG_STRUCT,
            Value::Object(_) => Self::TAG_STRUCT,
            Value::Closure(_) => Self::TAG_STRUCT,
        }
    }
}

/// Box a value: its payload is a stable heap pointer (leaked in the M0 bootstrap).
fn box_value(v: Value) -> i64 {
    Box::into_raw(Box::new(v)) as i64
}

/// # Safety
/// `pay` must be a pointer returned by [`box_value`] (a live heap box).
unsafe fn deref_value(pay: i64) -> &'static Value {
    &*(pay as *const Value)
}

/// Read a (tag, payload) pair back into a `Value`.
/// Numbers/decimals/bools ride in the payload directly.
unsafe fn unbox(tag: i64, pay: i64) -> Value {
    match tag {
        Value::TAG_NUMBER => Value::Number(pay),
        Value::TAG_DECIMAL => Value::Decimal(f64::from_bits(pay as u64)),
        Value::TAG_TEXT => deref_value(pay).clone(),
        Value::TAG_BOOLEAN => Value::Boolean(pay != 0),
        Value::TAG_NOTHING => Value::Nothing,
        Value::TAG_LIST => deref_value(pay).clone(),
        Value::TAG_MAP => deref_value(pay).clone(),
        Value::TAG_PAIR => deref_value(pay).clone(),
        Value::TAG_STRUCT => deref_value(pay).clone(),
        Value::TAG_OBJECT => deref_value(pay).clone(),
        _ => rt_panic("internal: a value with an unknown tag reached the runtime."),
    }
}

// S-9: one formatting place (shared by `say`, interpolation, `text from`)

/// G-2: decimals print shortest-roundtrip; non-finite results render in words, so a student never sees a bare `NaN` (mirrors the interpreter).
fn format_decimal(d: f64) -> String {
    if d.is_nan() {
        return "not a number".to_string();
    }
    if d.is_infinite() {
        return if d > 0.0 { "infinity" } else { "-infinity" }.to_string();
    }
    d.to_string()
}

pub fn format_value(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::Decimal(d) => format_decimal(*d),
        Value::Text(s) => s.as_ref().clone(),
        Value::Boolean(b) => (if *b { "true" } else { "false" }).to_string(),
        Value::Nothing => "nothing".to_string(),
        Value::List(items) => {
            let inner: Vec<String> = items.iter().map(format_value).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Map(entries) => {
            let inner: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", format_value(k), format_value(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Pair(a, b) => format!("({}, {})", format_value(a), format_value(b)),
        Value::Struct(s) => {
            let inner: Vec<String> = s.1.iter().map(format_value).collect();
            format!("{}({})", s.0, inner.join(", "))
        }
        // S-9's class rendering: the indefinite article marks the value as a reference object, not a struct: `a counter(5)`.
        Value::Object(o) => {
            // 14.3: a channel prints as the messages it still holds, so the student sees the queue instead of an opaque handle.
            if o.0 == "channel" {
                let inner: Vec<String> = o.1.borrow().iter().map(format_value).collect();
                return format!("a channel holding [{}]", inner.join(", "));
            }
            let inner: Vec<String> = o.1.borrow().iter().map(format_value).collect();
            format!("a {}({})", o.0, inner.join(", "))
        }
        Value::Closure(_) => "a function".to_string(),
    }
}

// Panics: crashes, not errors (13.1).
// Not catchable, distinct messages.
// The line number comes from codegen (precomputed from the source span).

/// The teaching-panic exit: the interpreter's exact `Trap::render` format.
pub fn rt_panic_at(message: &str, line: i64) -> ! {
    eprintln!("panicked on line {line}: {message}");
    // 26.5's LOM test covers any unhandled failure in a dev build.
    // A trap is one, and its report names the values that led to it.
    print_lom_report(message);
    std::process::exit(101);
}

/// Internal invariant failures have no line (the interpreter's default too).
pub fn rt_panic(message: &str) -> ! {
    eprintln!("panicked: {message}");
    std::process::exit(101);
}

// The failure slot (13.1): errors are values, delivered via the landing pad

thread_local! {
    static FAIL_SLOT: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Whether this build records LOM events (dev).
    /// Release builds leave it false: the ring stays empty and the unhandled-failure output is the bare failure line (§26.5's release identity, by construction).
    static DEV: RefCell<bool> = const { RefCell::new(false) };
}

/// Program init: select the observability mode.
/// Dev generated code calls this with 1 before anything runs; release generated code calls it with 0 and never emits probe calls (zero observability code).
#[no_mangle]
pub extern "C" fn rt_set_dev(flag: i64) {
    DEV.with(|d| *d.borrow_mut() = flag != 0);
}

/// 17.3: run a generated library-initialization body exactly once, whichever entry point reaches it first (`lagom_main` or an exported C wrapper) and from whichever thread.
/// Without this, a C host that never calls `lagom_main` would have no structure, closure, finalizer, or interface tables registered.
///
/// # Safety
/// `init` must be the address of a no-argument function that remains valid for the life of the process (generated code's `lagom_library_init`).
#[no_mangle]
pub unsafe extern "C" fn rt_init_once(init: i64) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let f: extern "C" fn() = std::mem::transmute(init);
        f();
    });
}

fn dev() -> bool {
    DEV.with(|d| *d.borrow())
}

/// Store a failure message and record the LOM failure event in dev builds.
/// Recording lives here so instruction-level failures and explicit `fail with` each produce exactly one event.
/// The backend drops the MIR `EventFail` probe; the interpreter records from the probe instead.
/// The streams are equivalent, pinned by the differential tests.
fn set_fail_message(m: String) {
    if dev() {
        let (function, stack) = failure_context();
        RING.with(|r| {
            r.borrow_mut().push(LomEvent::Failure {
                message: m.clone(),
                function,
                stack,
            })
        });
    }
    FAIL_SLOT.with(|s| *s.borrow_mut() = Some(m));
}

/// The failing frame and the active called-function stack.
/// `main` is the implicit root when no called frame is active.
fn failure_context() -> (String, Vec<String>) {
    let stack = CALL_STACK.with(|s| s.borrow().clone());
    let function = stack
        .last()
        .cloned()
        .unwrap_or_else(|| "main".to_string());
    (function, stack)
}

/// Task lifecycle events (doc 06 §10), recorded on the same dev-only ring as function/binding/failure events so both backends produce one timeline.
fn record_task(event: LomEvent) {
    if dev() {
        RING.with(|r| r.borrow_mut().push(event));
    }
}

/// `fail with`: the message operand arrives as a value.
#[no_mangle]
pub extern "C" fn rt_set_fail(msg_tag: i64, msg_pay: i64) {
    let m = format_value(&unsafe { unbox(msg_tag, msg_pay) });
    set_fail_message(m);
}

/// The attempt's landing pad: consume the stored failure.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_take_fail(out: *mut i64) -> i64 {
    let msg = FAIL_SLOT.with(|s| s.borrow_mut().take());
    match msg {
        Some(m) => {
            let v = Value::Text(Rc::new(m));
            *out = Value::TAG_TEXT;
            *out.add(1) = box_value(v);
            0
        }
        // Compiler bug: a landing pad read with no failure stored.
        None => rt_panic("internal: a failure handler ran with no failure recorded."),
    }
}

/// An index error (or other instruction failure) with no enclosing attempt: a crash with the failure's own message (13.1's honesty rule, G-19).
#[no_mangle]
pub extern "C" fn rt_panic_from_fail(line: i64) -> ! {
    let msg = FAIL_SLOT.with(|s| s.borrow_mut().take());
    let m = msg.unwrap_or_else(|| "internal: crash with no failure recorded.".to_string());
    rt_panic_at(&m, line)
}

/// The unhandled-failure exit at the program boundary (S-10: non-zero exit).
/// Dev builds print the LOM report first on stderr, the same channel the interpreter's `report_outcome` uses, so a failing program's stdout stays exactly what it printed (the differential contract compares stdout).
/// Release builds have no probes and no source blob, so the ring is empty and the output is the bare failure line: release identity by structure.
pub fn rt_unhandled_failure() -> i32 {
    let msg = FAIL_SLOT.with(|s| s.borrow_mut().take());
    let m = msg.unwrap_or_else(|| "internal: unhandled failure with no message.".to_string());
    eprintln!("the program failed: {m}");
    print_lom_report(&m);
    1
}

/// Print the dev-build LOM report (§26.5) for a failure that ended the program.
/// The interpreter prints the same report to stderr through `report_outcome`; this is the native counterpart.
/// A failure event is recorded here only when the ring does not already carry one (a boundary failure records it at `rt_set_fail`; a trap does not).
fn print_lom_report(message: &str) {
    if !dev() {
        return;
    }
    RING.with(|r| {
        let mut ring = r.borrow_mut();
        if !matches!(ring.events().last(), Some(LomEvent::Failure { .. })) {
            let (function, stack) = failure_context();
            ring.push(LomEvent::Failure {
                message: message.to_string(),
                function,
                stack,
            });
        }
        if ring.is_empty() {
            return;
        }
        let report = failure_report(&ring, "main", &borrow_source());
        eprintln!("{report}");
    });
}

// The host: say/ask via the real process

/// `say`: flush per line (a student watches output appear).
#[no_mangle]
pub extern "C" fn rt_say(tag: i64, pay: i64) {
    let s = format_value(&unsafe { unbox(tag, pay) });
    let out = std::io::stdout();
    let mut lock = out.lock();
    let _ = writeln!(lock, "{s}");
    let _ = lock.flush();
}

/// Strip one stdin line's trailing line ending (`\n`, `\r`, or `\r\n`).
fn trim_line_ending(text: &mut String) {
    while text.ends_with('\n') || text.ends_with('\r') {
        text.pop();
    }
}

/// `ask`: the prompt prints (7.1's visible question), then one stdin line.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_ask(out: *mut i64, q_tag: i64, q_pay: i64, line: i64) -> i64 {
    {
        let out_io = std::io::stdout();
        let mut lock = out_io.lock();
        let _ = write!(lock, "{}", format_value(&unbox(q_tag, q_pay)));
        let _ = lock.flush();
    }
    let mut text = String::new();
    match std::io::stdin().read_line(&mut text) {
        Ok(0) | Err(_) => rt_panic_at("`ask` reached the end of input.", line),
        Ok(_) => {}
    }
    trim_line_ending(&mut text);
    *out = Value::TAG_TEXT;
    *out.add(1) = box_value(Value::Text(Rc::new(text)));
    0
}

// Value semantics (§9): deep copy for mutable containers

/// Deep-clone a value (§9's binding copy): scalars copy, text shares its immutable `Rc<String>`, mutable containers copy recursively.
/// No two bindings ever share a mutable box, which is what makes in-place container mutation (`rt_index_set`, `rt_field_set`) value-semantic.
fn deep_clone(v: &Value) -> Value {
    match v {
        Value::Number(_) | Value::Decimal(_) | Value::Boolean(_) | Value::Nothing => v.clone(),
        Value::Text(s) => Value::Text(s.clone()),
        Value::List(items) => Value::List(Rc::new(items.iter().map(deep_clone).collect())),
        Value::Map(entries) => Value::Map(Rc::new(
            entries.iter().map(|(k, val)| (deep_clone(k), deep_clone(val))).collect(),
        )),
        Value::Pair(a, b) => Value::Pair(Box::new(deep_clone(a)), Box::new(deep_clone(b))),
        Value::Struct(s) => {
            Value::Struct(Rc::new((s.0.clone(), s.1.iter().map(deep_clone).collect())))
        }
        // An object clone is another reference to the same object (9.3): the refcount climbs, the cells never copy.
        Value::Object(o) => Value::Object(o.clone()),
        Value::Closure(c) => {
            Value::Closure(Rc::new((c.0.clone(), c.1.iter().map(deep_clone).collect())))
        }
    }
}

/// The binding-copy operation (`rt_clone`): every binding copy in generated code goes through this, so value semantics hold by construction.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_clone(out: *mut i64, tag: i64, pay: i64) -> i64 {
    let v = deep_clone(&unbox(tag, pay));
    write_out(out, &v);
    0
}

// Text constants: the only values materialized from the data section

/// A text immediate: copy the constant bytes into an owned box (payload is always a box pointer for text, never raw data-section addresses).
/// # Safety
/// `out` must point at 16 writable bytes; `ptr/len` a valid UTF-8 range.
#[no_mangle]
pub unsafe extern "C" fn rt_const_text(out: *mut i64, ptr: *const u8, len: i64) -> i64 {
    let bytes = std::slice::from_raw_parts(ptr, len as usize);
    let s = String::from_utf8_lossy(bytes).into_owned();
    *out = Value::TAG_TEXT;
    *out.add(1) = box_value(Value::Text(Rc::new(s)));
    0
}

// Arithmetic and comparison (S-1/S-3, D-10): the binop table, mirrored from the interpreter exactly (differential parity is a test)

/// 17.2: a text argument as a NUL-terminated copy for a C call.
/// The caller frees it with [`rt_cstring_free`] immediately after the call.
/// # Safety
/// `pay` must be a live text box pointer.
#[no_mangle]
pub unsafe extern "C" fn rt_cstring_from_text(pay: i64) -> i64 {
    let Value::Text(s) = deref_value(pay) else {
        rt_panic("internal: a C string argument was not text.")
    };
    match CString::new(s.as_bytes()) {
        Ok(c) => c.into_raw() as i64,
        Err(_) => rt_panic("a text value passed to C contains a NUL byte."),
    }
}

/// Free a copy made by [`rt_cstring_from_text`].
/// # Safety
/// `ptr` must be 0 or a pointer returned by `rt_cstring_from_text`.
#[no_mangle]
pub unsafe extern "C" fn rt_cstring_free(ptr: i64) {
    if ptr != 0 {
        drop(CString::from_raw(ptr as *mut c_char));
    }
}

/// 17.2: a C string result as Lagom text (copied; the C library keeps its storage).
/// A null result is a runtime failure, since there is no text to make.
/// So is a byte sequence that is not UTF-8: text is UTF-8 by definition, so replacing bad bytes silently would hand Lagom a different string than C returned.
/// # Safety
/// `out` must point at 16 writable bytes; `ptr` must be null or NUL-terminated and valid UTF-8.
#[no_mangle]
pub unsafe extern "C" fn rt_text_from_cstring(out: *mut i64, ptr: i64) -> i64 {
    if ptr == 0 {
        rt_panic("a C function returned a null string.");
    }
    let s = match CStr::from_ptr(ptr as *const c_char).to_str() {
        Ok(s) => s.to_owned(),
        Err(_) => rt_panic("a C function returned a string that is not valid UTF-8."),
    };
    *out = Value::TAG_TEXT;
    *out.add(1) = box_value(Value::Text(Rc::new(s)));
    0
}

/// 17.3: an exported function's text result, handed to C as an owned NUL-terminated copy.
/// The runtime consumes the returned value box (C now owns a copy); `lagom_free_string` on the caller's side releases it.
/// # Safety
/// `pay` must be a live value-box pointer returned by an exported function.
#[no_mangle]
pub unsafe extern "C" fn rt_export_cstring(pay: i64) -> i64 {
    let value = Box::from_raw(pay as *mut Value);
    let Value::Text(s) = *value else {
        rt_panic("internal: an exported text result was not text.")
    };
    match CString::new(s.as_bytes()) {
        Ok(c) => c.into_raw() as i64,
        Err(_) => rt_panic("an exported text result contains a NUL byte."),
    }
}

/// `op` is the `MirBinOp` discriminant; `line` feeds the trap messages.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_binop(
    out: *mut i64,
    op: i64,
    l_tag: i64,
    l_pay: i64,
    r_tag: i64,
    r_pay: i64,
    line: i64,
) -> i64 {
    let Some(mop) = num_to_binop(op) else {
        rt_panic("internal: unknown binary operator.");
    };
    let l = unbox(l_tag, l_pay);
    let r = unbox(r_tag, r_pay);
    match binop(mop, l, r, line) {
        Ok(v) => {
            write_out(out, &v);
            0
        }
        Err(msg) => rt_panic_at(&msg, line),
    }
}

fn write_out(out: *mut i64, v: &Value) {
    unsafe {
        *out = v.tag();
        *out.add(1) = match v {
            Value::Number(n) => *n,
            Value::Decimal(d) => d.to_bits() as i64,
            Value::Boolean(b) => *b as i64,
            Value::Nothing => 0,
            _ => box_value(v.clone()),
        };
    }
}

/// Encode a value into the (tag, payload) calling convention: scalars ride in the payload directly, heap values are boxed (the exact inverse of `unbox`; a mismatch corrupts every closure call's arguments).
fn encode_pair(v: &Value) -> (i64, i64) {
    match v {
        Value::Number(n) => (Value::TAG_NUMBER, *n),
        Value::Decimal(d) => (Value::TAG_DECIMAL, d.to_bits() as i64),
        Value::Boolean(b) => (Value::TAG_BOOLEAN, *b as i64),
        Value::Nothing => (Value::TAG_NOTHING, 0),
        other => (other.tag(), box_value(other.clone())),
    }
}

fn num_to_binop(op: i64) -> Option<MirBinOp> {
    // The discriminant order of `lagom_mir::BinOp` (its derive order).
    const ALL: [MirBinOp; 17] = [
        MirBinOp::Add,
        MirBinOp::Sub,
        MirBinOp::Mul,
        MirBinOp::Div,
        MirBinOp::DivEvenly,
        MirBinOp::Rem,
        MirBinOp::And,
        MirBinOp::Or,
        MirBinOp::Equal,
        MirBinOp::NotEqual,
        MirBinOp::Greater,
        MirBinOp::Less,
        MirBinOp::AtLeast,
        MirBinOp::AtMost,
        MirBinOp::Contains,
        MirBinOp::Max,
        MirBinOp::Min,
    ];
    ALL.get(op as usize).copied()
}

/// The binop table (S-1/S-3, D-10): `Div` promotes; `DivEvenly` floors.
/// Integer overflow and division by zero are teaching traps (13.1).
fn binop(op: MirBinOp, l: Value, r: Value, line: i64) -> Result<Value, String> {
    use MirBinOp::*;
    let overflow = || "a number grew past its largest possible value (overflow).".to_string();
    match (op, l, r) {
        (Add, Value::Number(a), Value::Number(b)) => {
            a.checked_add(b).map(Value::Number).ok_or_else(overflow)
        }
        (Add, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a + b)),
        (Add, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 + b)),
        (Add, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a + b as f64)),
        (Add, Value::Text(a), Value::Text(b)) => Ok(Value::Text(Rc::new(a.as_ref().clone() + b.as_ref()))),
        (Sub, Value::Number(a), Value::Number(b)) => {
            a.checked_sub(b).map(Value::Number).ok_or_else(overflow)
        }
        (Sub, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a - b)),
        (Sub, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 - b)),
        (Sub, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a - b as f64)),
        (Mul, Value::Number(a), Value::Number(b)) => {
            a.checked_mul(b).map(Value::Number).ok_or_else(overflow)
        }
        (Mul, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a * b)),
        (Mul, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 * b)),
        (Mul, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a * b as f64)),
        // `divided by` always promotes (D-10).
        // Decimal division by zero follows IEEE infinity; the integer rule is the teachable trap.
        (Div, Value::Number(a), Value::Number(b)) => {
            if b == 0 {
                Err("cannot divide by zero.".to_string())
            } else {
                Ok(Value::Decimal(a as f64 / b as f64))
            }
        }
        (Div, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal(a / b)),
        (Div, Value::Number(a), Value::Decimal(b)) => Ok(Value::Decimal(a as f64 / b)),
        (Div, Value::Decimal(a), Value::Number(b)) => Ok(Value::Decimal(a / b as f64)),
        // `divided evenly by` floors; `remainder of` pairs with it.
        (DivEvenly, Value::Number(a), Value::Number(b)) => {
            if b == 0 {
                Err("cannot divide evenly by zero.".to_string())
            } else {
                Ok(Value::Number(a.div_euclid(b)))
            }
        }
        (DivEvenly, Value::Decimal(a), Value::Decimal(b)) => Ok(Value::Decimal((a / b).floor())),
        (DivEvenly, Value::Number(a), Value::Decimal(b)) => {
            Ok(Value::Decimal((a as f64 / b).floor()))
        }
        (DivEvenly, Value::Decimal(a), Value::Number(b)) => {
            Ok(Value::Decimal((a / b as f64).floor()))
        }
        (Rem, Value::Number(a), Value::Number(b)) => {
            if b == 0 {
                Err("cannot take the remainder of zero.".to_string())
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
        (op, l, r) => match compare(op, &l, &r) {
            Some(b) => Ok(Value::Boolean(b)),
            None => Err(format!(
                "these two values cannot be put in order: {} and {}.",
                format_value(&l),
                format_value(&r)
            )),
        },
    }
    .map_err(|e| {
        let _ = line;
        e
    })
}

/// Comparisons: numbers/decimals mix and promote; text and booleans compare exactly; anything else falls to structural equality for Equal/NotEqual (D-30) and refuses the ordered comparisons.
fn compare(op: MirBinOp, l: &Value, r: &Value) -> Option<bool> {
    let ord = match (l, r) {
        (Value::Number(a), Value::Number(b)) => Some(a.cmp(b)),
        (Value::Number(a), Value::Decimal(b)) => (*a as f64).partial_cmp(b),
        (Value::Decimal(a), Value::Number(b)) => a.partial_cmp(&(*b as f64)),
        (Value::Decimal(a), Value::Decimal(b)) => a.partial_cmp(b),
        (Value::Text(a), Value::Text(b)) => Some(a.as_ref().cmp(b.as_ref())),
        (Value::Boolean(a), Value::Boolean(b)) => Some(a.cmp(b)),
        _ => None,
    };
    match ord {
        Some(ord) => Some(
            match op {
                MirBinOp::Equal => ord == std::cmp::Ordering::Equal,
                MirBinOp::NotEqual => ord != std::cmp::Ordering::Equal,
                MirBinOp::Greater => ord == std::cmp::Ordering::Greater,
                MirBinOp::Less => ord == std::cmp::Ordering::Less,
                MirBinOp::AtLeast => ord != std::cmp::Ordering::Less,
                MirBinOp::AtMost => ord != std::cmp::Ordering::Greater,
                _ => return None,
            },
        ),
        None => match op {
            MirBinOp::Equal => Some(values_equal(l, r)),
            MirBinOp::NotEqual => Some(!values_equal(l, r)),
            _ => None,
        },
    }
}

/// Structural equality (D-30).
/// Must match the interpreter exactly.
pub fn values_equal(a: &Value, b: &Value) -> bool {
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
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| values_equal(x, y))
        }
        (Value::Map(xs), Value::Map(ys)) => {
            xs.len() == ys.len()
                && xs.iter().all(|(k, v)| {
                    ys.iter().any(|(k2, v2)| values_equal(k, k2) && values_equal(v, v2))
                })
        }
        (Value::Pair(a1, b1), Value::Pair(a2, b2)) => values_equal(a1, a2) && values_equal(b1, b2),
        (Value::Struct(s1), Value::Struct(s2)) => {
            s1.0 == s2.0
                && s1.1.len() == s2.1.len()
                && s1.1.iter().zip(s2.1.iter()).all(|(x, y)| values_equal(x, y))
        }
        // R-6: class equality is identity.
        // Two distinct objects with equal fields are never `equal to`.
        (Value::Object(a), Value::Object(b)) => Rc::ptr_eq(a, b),
        (Value::Closure(c1), Value::Closure(c2)) => c1.0 == c2.0,
        _ => false,
    }
}

/// `op not value` / `minus value` (numeric negation with overflow traps).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_unop(out: *mut i64, op: i64, v_tag: i64, v_pay: i64, line: i64) -> i64 {
    let v = unbox(v_tag, v_pay);
    let result = match (op, v) {
        (0, Value::Number(n)) => match n.checked_neg() {
            Some(x) => Value::Number(x),
            None => rt_panic_at("a number grew past its largest possible value (overflow).", line),
        },
        (0, Value::Decimal(d)) => Value::Decimal(-d),
        (1, Value::Boolean(b)) => Value::Boolean(!b),
        (_, v) => rt_panic_at(&format!("this operation cannot apply to {}.", format_value(&v)), line),
    };
    write_out(out, &result);
    0
}

// Conversions (D-39, S-7): `number from`/`decimal from` can fail

/// `conv`: 0 = to number, 1 = to decimal, 2 = to text.
/// Status 1 = failed (the message is in the fail slot).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_convert(out: *mut i64, conv: i64, v_tag: i64, v_pay: i64) -> i64 {
    let v = unbox(v_tag, v_pay);
    let result = match conv {
        0 => match v {
            Value::Text(s) => match s.trim().parse::<i64>() {
                Ok(n) => Value::Number(n),
                Err(_) => {
                    rt_set_fail_text(format!(
                        "\"{s}\" is not a number — a number is digits, maybe starting with a minus."
                    ));
                    return 1;
                }
            },
            other => {
                rt_set_fail_text(format!(
                    "`number from` needs text, but got {}.",
                    format_value(&other)
                ));
                return 1;
            }
        },
        1 => match v {
            Value::Text(s) => match s.trim().parse::<f64>() {
                Ok(d) if d.is_finite() => Value::Decimal(d),
                _ => {
                    rt_set_fail_text(format!("\"{s}\" is not a decimal."));
                    return 1;
                }
            },
            other => {
                rt_set_fail_text(format!(
                    "`decimal from` needs text, but got {}.",
                    format_value(&other)
                ));
                return 1;
            }
        },
        // `text from <value>`: any M0 value formats (S-9).
        _ => Value::Text(Rc::new(format_value(&v))),
    };
    write_out(out, &result);
    0
}

fn rt_set_fail_text(m: String) {
    set_fail_message(m);
}

// Structs: registration at program start + field access by name

thread_local! {
    /// (struct name, field names in declaration order), registered by the generated program init.
    static STRUCT_FIELDS: RefCell<Vec<(String, Vec<String>)>> = const { RefCell::new(Vec::new()) };
}

/// Register one structure: field names arrive as one `\n`-joined blob.
/// # Safety
/// `name_ptr/name_len` and `fields_ptr/fields_len` must be valid UTF-8.
#[no_mangle]
pub unsafe extern "C" fn rt_register_struct(
    name_ptr: *const u8,
    name_len: i64,
    fields_ptr: *const u8,
    fields_len: i64,
) {
    let name = read_str(name_ptr, name_len);
    let blob = read_str(fields_ptr, fields_len);
    let fields: Vec<String> = blob.split('\n').filter(|s| !s.is_empty()).map(String::from).collect();
    STRUCT_FIELDS.with(|t| {
        let mut t = t.borrow_mut();
        if !t.iter().any(|(n, _)| *n == name) {
            t.push((name, fields));
        }
    });
}

/// # Safety
/// Range must be valid initialized memory.
unsafe fn read_str(ptr: *const u8, len: i64) -> String {
    let bytes = std::slice::from_raw_parts(ptr, len as usize);
    String::from_utf8_lossy(bytes).into_owned()
}

fn field_index(sname: &str, field: &str, line: i64) -> usize {
    STRUCT_FIELDS.with(|t| {
        t.borrow()
            .iter()
            .find(|(n, _)| n == sname)
            .and_then(|(_, fs)| fs.iter().position(|f| f == field))
            .unwrap_or_else(|| {
                rt_panic_at(&format!("`{sname}` has no field called `{field}`."), line)
            })
    })
}

/// `name of player`: field read (the struct's own box shares its name).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_field_get(
    out: *mut i64,
    b_tag: i64,
    b_pay: i64,
    f_ptr: *const u8,
    f_len: i64,
    line: i64,
) -> i64 {
    let fname = read_str(f_ptr, f_len);
    let result = match unbox(b_tag, b_pay) {
        Value::Struct(s) => {
            let ix = field_index(&s.0, &fname, line);
            // A read hands out an owned value (deep clone, §9).
            deep_clone(&s.1[ix])
        }
        Value::Object(o) => {
            let s = o.1.borrow();
            let ix = field_index(&o.0, &fname, line);
            // A read hands out an owned value (deep clone, §9).
            deep_clone(&s[ix])
        }
        other => rt_panic_at(
            &format!("`of` reads a structure's field, but this is {}.", format_value(&other)),
            line,
        ),
    };
    write_out(out, &result);
    0
}

/// `set score of p to 50`: in-place field write.
/// Boxes are never shared (every binding copy deep-clones via `rt_clone`), so in-place writes keep value semantics (§9): the rebuilt box replaces the base local's box directly.
/// # Safety
/// `b_pay` must be a live struct box owned by exactly one slot.
#[no_mangle]
pub unsafe extern "C" fn rt_field_set(
    b_tag: i64,
    b_pay: i64,
    f_ptr: *const u8,
    f_len: i64,
    v_tag: i64,
    v_pay: i64,
    line: i64,
) {
    let fname = read_str(f_ptr, f_len);
    let base = unbox(b_tag, b_pay);
    match base {
        Value::Struct(s) => {
            let ix = field_index(&s.0, &fname, line);
            let mut fields: Vec<Value> = s.1.iter().cloned().collect();
            fields[ix] = unbox(v_tag, v_pay);
            let rebuilt = Value::Struct(Rc::new((s.0.clone(), fields)));
            match &mut *unbox_mut(b_pay) {
                slot @ Value::Struct(_) => *slot = rebuilt,
                _ => rt_panic("internal: field write on a non-struct box."),
            }
        }
        Value::Object(o) => {
            // A class reference writes through the shared object (9.3): the RefCell's cells change in place, so every alias sees the new value.
            // No rebuild happens.
            let ix = field_index(&o.0, &fname, line);
            let mut cells = o.1.borrow_mut();
            cells[ix] = unbox(v_tag, v_pay);
        }
        other => rt_panic_at(
            &format!("`of` assigns a structure's field, but this is {}.", format_value(&other)),
            line,
        ),
    }
}

// Lists, maps, pairs (S-13)

/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_list_new(out: *mut i64) -> i64 {
    write_out(out, &Value::List(Rc::new(Vec::new())));
    0
}

/// Push onto a fresh list (constructor chaining; the box is unshared).
/// # Safety
/// `l_pay` must be a live list box just created by `rt_list_new`.
#[no_mangle]
pub unsafe extern "C" fn rt_list_push(_l_tag: i64, l_pay: i64, v_tag: i64, v_pay: i64) {
    match &mut *unbox_mut(l_pay) {
        Value::List(items) => {
            if let Some(vec) = Rc::get_mut(items) {
                // Constructor chaining builds a fresh box; pushed elements deep-clone into it (§9).
                vec.push(deep_clone(&unbox(v_tag, v_pay)));
            } else {
                rt_panic("internal: `rt_list_push` on a shared list.");
            }
        }
        _ => rt_panic("internal: `rt_list_push` on a non-list."),
    }
}

/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_map_new(out: *mut i64) -> i64 {
    write_out(out, &Value::Map(Rc::new(Vec::new())));
    0
}

/// Insert into a fresh map (constructor chaining).
/// # Safety
/// `m_pay` must be a live map box just created by `rt_map_new`.
#[no_mangle]
pub unsafe extern "C" fn rt_map_push(_m_tag: i64, m_pay: i64, k_tag: i64, k_pay: i64, v_tag: i64, v_pay: i64) {
    match &mut *unbox_mut(m_pay) {
        Value::Map(entries) => {
            if let Some(vec) = Rc::get_mut(entries) {
                let k = deep_clone(&unbox(k_tag, k_pay));
                let v = deep_clone(&unbox(v_tag, v_pay));
                vec.push((k, v));
            } else {
                rt_panic("internal: `rt_map_push` on a shared map.");
            }
        }
        _ => rt_panic("internal: `rt_map_push` on a non-map."),
    }
}

/// `dest = a player with name "bo" and score 7`: struct constructor chaining: `rt_struct_new` (no fields) then one `rt_struct_push` per field.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_struct_new(out: *mut i64, n_ptr: *const u8, n_len: i64) -> i64 {
    let name = read_str(n_ptr, n_len);
    write_out(out, &Value::Struct(Rc::new((name, Vec::new()))));
    0
}

/// Push one field onto a fresh struct (constructor chaining; field order is the registration order, and the generated code emits fields in order).
/// # Safety
/// `s_pay` must be a live struct box just created by `rt_struct_new`.
#[no_mangle]
pub unsafe extern "C" fn rt_struct_push(s_pay: i64, _f_ptr: *const u8, _f_len: i64, v_tag: i64, v_pay: i64) {
    // Field names are not stored per-value: `field_index` resolves against the registration table at access time, so the push only appends the value in declaration order.
    let v = deep_clone(&unbox(v_tag, v_pay));
    match &mut *unbox_mut(s_pay) {
        Value::Struct(s) => {
            if let Some((_, fields)) = Rc::get_mut(s) {
                fields.push(v);
            } else {
                rt_panic("internal: `rt_struct_push` on a shared struct.");
            }
        }
        _ => rt_panic("internal: `rt_struct_push` on a non-struct."),
    }
}

/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_object_new(out: *mut i64, n_ptr: *const u8, n_len: i64) -> i64 {
    let name = read_str(n_ptr, n_len);
    let object: ObjectRef = Rc::new((name, RefCell::new(Vec::new())));
    // 10.4: only finalizable classes are remembered; `rt_register_deinit` runs before any user code, so this lookup is a tiny vec scan.
    let finalizable = DEINIT_FNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|(n, _)| *n == object.0);
    if finalizable {
        PENDING_DEINITS.with(|q| q.borrow_mut().push(object.clone()));
    }
    write_out(out, &Value::Object(object));
    0
}

/// Rebuild an object handle around a payload already owned elsewhere (finalizer receivers: the drain owns the payload; the receiver adds no hook, so cleanup cannot re-fire itself).

/// Push one field onto a fresh object (constructor chaining; field order is the registration order, mirroring `rt_struct_push`).
/// # Safety
/// `s_pay` must be a live object box just created by `rt_object_new`.
#[no_mangle]
pub unsafe extern "C" fn rt_object_push(s_pay: i64, _f_ptr: *const u8, _f_len: i64, v_tag: i64, v_pay: i64) {
    let v = deep_clone(&unbox(v_tag, v_pay));
    match &mut *unbox_mut(s_pay) {
        Value::Object(o) => {
            // Objects are reference values (9.3): the cells mutate in place through any alias, including the finalizer registry, which holds its own handle.
            // No exclusivity requirement here (that rule belongs to structs, whose push rebuilds the box).
            o.1.borrow_mut().push(v);
        }
        _ => rt_panic("internal: `rt_object_push` on a non-object."),
    }
}

/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_pair_new(out: *mut i64, a_tag: i64, a_pay: i64, b_tag: i64, b_pay: i64) -> i64 {
    let a = unbox(a_tag, a_pay);
    let b = unbox(b_tag, b_pay);
    write_out(out, &Value::Pair(Box::new(deep_clone(&a)), Box::new(deep_clone(&b))));
    0
}

/// Index read: lists trap on out-of-range unless a failure is wanted.
/// The status protocol covers both: status 1 means the message is in the fail slot (the attempt's pad consumes it; with no pad codegen turns it into a crash via `rt_panic_from_fail`, matching the interpreter's G-19 rule).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_index_get(
    out: *mut i64,
    b_tag: i64,
    b_pay: i64,
    i_tag: i64,
    i_pay: i64,
    line: i64,
) -> i64 {
    let b = unbox(b_tag, b_pay);
    let i = unbox(i_tag, i_pay);
    match (b, i) {
        (Value::List(items), Value::Number(n)) => match index_of(items.len(), n) {
            Ok(ix) => {
                // A read hands out an owned value (deep clone, §9).
                write_out(out, &deep_clone(&items[ix]));
                0
            }
            Err(msg) => {
                rt_set_fail_text(msg);
                let _ = line;
                1
            }
        },
        (Value::Text(s), Value::Number(n)) => {
            // §7.7: `greeting at 2` reads the Unicode code point by position (0-based, like list indexing).
            // Out-of-range is a failure like the list case.
            let chars: Vec<char> = s.chars().collect();
            match index_of(chars.len(), n) {
                Ok(ix) => {
                    write_out(out, &Value::Text(Rc::new(chars[ix].to_string())));
                    0
                }
                Err(msg) => {
                    rt_set_fail_text(msg);
                    let _ = line;
                    1
                }
            }
        }
        (Value::Map(entries), key) => {
            // A map read of a missing key gives `nothing` (S-13/D-34).
            let found = entries
                .iter()
                .find(|(k, _)| values_equal(k, &key))
                .map(|(_, v)| v.clone())
                .unwrap_or(Value::Nothing);
            write_out(out, &found);
            0
        }
        (b, i) => {
            rt_set_fail_text(format!(
                "`at` reads a list, a map, or text, but {} at {} is not one.",
                format_value(&b),
                format_value(&i)
            ));
            1
        }
    }
}

/// Map iteration: the `(key, value)` pair at an insertion position.
/// Numeric `rt_index_get` cannot serve this: on a map its index is a key lookup.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_map_entry_at(
    out: *mut i64,
    m_tag: i64,
    m_pay: i64,
    i_tag: i64,
    i_pay: i64,
    _line: i64,
) -> i64 {
    let m = unbox(m_tag, m_pay);
    let i = unbox(i_tag, i_pay);
    match (m, i) {
        (Value::Map(entries), Value::Number(n)) => match index_of(entries.len(), n) {
            Ok(ix) => {
                let (k, v) = &entries[ix];
                write_out(
                    out,
                    &Value::Pair(Box::new(deep_clone(k)), Box::new(deep_clone(v))),
                );
                0
            }
            Err(msg) => {
                rt_set_fail_text(msg);
                1
            }
        },
        (m, i) => {
            rt_set_fail_text(format!(
                "map iteration needs a map and a position, but got {} at {}.",
                format_value(&m),
                format_value(&i)
            ));
            1
        }
    }
}

/// Index/entry write: in-place on the base local's box (never shared).
/// Status 1 = out-of-range list write (message in the fail slot).
/// # Safety
/// `b_pay` must be a live list/map box owned by exactly one local.
#[no_mangle]
pub unsafe extern "C" fn rt_index_set(
    _b_tag: i64,
    b_pay: i64,
    i_tag: i64,
    i_pay: i64,
    v_tag: i64,
    v_pay: i64,
    _line: i64,
) -> i64 {
    let i = unbox(i_tag, i_pay);
    let v = unbox(v_tag, v_pay);
    match &*deref_value(b_pay) {
        Value::List(items) => {
            let n = match &i {
                Value::Number(n) => *n,
                _ => {
                    rt_set_fail_text(format!(
                        "`at` assigns into a list or a map, but a list at {} is not one.",
                        format_value(&i)
                    ));
                    return 1;
                }
            };
            let ix = match index_of(items.len(), n) {
                Ok(ix) => ix,
                Err(msg) => {
                    rt_set_fail_text(msg);
                    return 1;
                }
            };
            match &mut *unbox_mut(b_pay) {
                Value::List(items) => {
                    if let Some(vec) = Rc::get_mut(items) {
                        vec[ix] = v;
                        0
                    } else {
                        rt_panic("internal: index write on a shared list.");
                    }
                }
                _ => unreachable!("matched above"),
            }
        }
        Value::Map(_entries) => {
            match &mut *unbox_mut(b_pay) {
                Value::Map(ents) => {
                    if let Some(vec) = Rc::get_mut(ents) {
                        match vec.iter_mut().find(|(k, _)| values_equal(k, &i)) {
                            Some(slot) => slot.1 = v,
                            None => vec.push((i, v)),
                        }
                        0
                    } else {
                        rt_panic("internal: index write on a shared map.");
                    }
                }
                _ => unreachable!("matched above"),
            }
        }
        other => {
            rt_set_fail_text(format!(
                "`at` assigns into a list or a map, but this is {}.",
                format_value(other)
            ));
            1
        }
    }
}

/// # Safety
/// `pay` must be a live box pointer.
unsafe fn unbox_mut(pay: i64) -> *mut Value {
    pay as *mut Value
}

fn index_of(len: usize, n: i64) -> Result<usize, String> {
    if n < 0 {
        return Err(format!("a list index cannot be negative, but this is {n}."));
    }
    let n = n as usize;
    if n >= len {
        return Err(format!("index {n} is past the end of this list ({len} items)."));
    }
    Ok(n)
}

/// The `Branch` terminator's condition check: a non-boolean condition is a crash (impossible in checked programs: the verifier's invariant).
/// Returns 1 for true, 0 for false.
/// # Safety
/// Operands must be live values.
#[no_mangle]
pub unsafe extern "C" fn rt_branch_check(c_tag: i64, c_pay: i64) -> i64 {
    match unbox(c_tag, c_pay) {
        Value::Boolean(b) => b as i64,
        other => rt_panic(&format!(
            "a condition must be true or false, but this is {}.",
            format_value(&other)
        )),
    }
}

// The remaining builtin surface

/// Interpolation: build a fresh text, then push literal/value parts.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_format_new(out: *mut i64) -> i64 {
    write_out(out, &Value::Text(Rc::new(String::new())));
    0
}

/// Push a literal chunk onto a fresh format text.
/// # Safety
/// `t_pay` fresh text box; `ptr/len` valid UTF-8.
#[no_mangle]
pub unsafe extern "C" fn rt_format_push_lit(_t_tag: i64, t_pay: i64, ptr: *const u8, len: i64) {
    let chunk = read_str(ptr, len);
    match &mut *unbox_mut(t_pay) {
        Value::Text(s) => {
            if let Some(st) = Rc::get_mut(s) {
                st.push_str(&chunk);
            } else {
                rt_panic("internal: format push on a shared text.");
            }
        }
        _ => rt_panic("internal: format push on a non-text."),
    }
}

/// Push a formatted value onto a fresh format text (S-9's one place).
/// # Safety
/// `t_pay` fresh text box.
#[no_mangle]
pub unsafe extern "C" fn rt_format_push_val(_t_tag: i64, t_pay: i64, v_tag: i64, v_pay: i64) {
    let v = unbox(v_tag, v_pay);
    let rendered = format_value(&v);
    match &mut *unbox_mut(t_pay) {
        Value::Text(s) => {
            if let Some(st) = Rc::get_mut(s) {
                st.push_str(&rendered);
            } else {
                rt_panic("internal: format push on a shared text.");
            }
        }
        _ => rt_panic("internal: format push on a non-text."),
    }
}

/// `random from lo to hi`: deterministic xorshift64* (interp parity).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_random(out: *mut i64, lo_tag: i64, lo_pay: i64, hi_tag: i64, hi_pay: i64, line: i64) -> i64 {
    let lo = unbox(lo_tag, lo_pay);
    let hi = unbox(hi_tag, hi_pay);
    match (lo, hi) {
        (Value::Number(lo), Value::Number(hi)) => {
            if hi < lo {
                rt_panic_at(&format!("`random from {lo} to {hi}` has its bounds reversed."), line);
            }
            let span_len = (hi - lo) as u64 + 1;
            let r = next_random() % span_len;
            write_out(out, &Value::Number(lo + r as i64));
            0
        }
        _ => rt_panic_at("`random from … to …` needs two numbers.", line),
    }
}

thread_local! {
    /// Seed: the clock at startup (runs vary); the driver can pin it.
    static RNG: RefCell<u64> = const { RefCell::new(0x2545_F491_4F6C_DD1D) };
}

fn next_random() -> u64 {
    RNG.with(|r| {
        let mut x = *r.borrow();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *r.borrow_mut() = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    })
}

/// Wall-clock seed at program start (runs play differently; `--seed` pins it; replay is an interpreter-side M0 capability, native parity excludes it).
pub fn init_random() {
    // Replay determinism (26.5): `LAGOM_SEED=<u64>` pins the sequence, the same contract the interpreter's `Host::with_seed` offers.
    // Unset, the seed comes from the clock, so two runs play differently.
    if let Ok(seed) = std::env::var("LAGOM_SEED") {
        if let Ok(n) = seed.parse::<u64>() {
            RNG.with(|r| *r.borrow_mut() = n | 1);
            return;
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
        .unwrap_or(0x2545_F491_4F6C_DD1D);
    RNG.with(|r| *r.borrow_mut() = nanos | 1);
}

/// `first of list`: the option-producing head query (S-13).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_first_of(out: *mut i64, l_tag: i64, l_pay: i64, line: i64) -> i64 {
    let l = unbox(l_tag, l_pay);
    match l {
        Value::List(items) => {
            // A read hands out an owned value (deep clone, §9); an empty list gives `nothing` (S-13's option shape).
            let first = items.first().map(deep_clone).unwrap_or(Value::Nothing);
            write_out(out, &first);
            0
        }
        other => rt_panic_at(
            &format!("`first of` needs a list, but this is {}.", format_value(&other)),
            line,
        ),
    }
}

/// `size of`: lists, maps, text.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_size_of(out: *mut i64, v_tag: i64, v_pay: i64, line: i64) -> i64 {
    let v = unbox(v_tag, v_pay);
    let result = match v {
        Value::List(items) => Value::Number(items.len() as i64),
        Value::Map(entries) => Value::Number(entries.len() as i64),
        Value::Text(s) => Value::Number(s.chars().count() as i64),
        other => rt_panic_at(
            &format!("`size of` needs a list, map, or text, but this is {}.", format_value(&other)),
            line,
        ),
    };
    write_out(out, &result);
    0
}

/// `join list`: concatenated S-9 renderings.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_join(out: *mut i64, l_tag: i64, l_pay: i64, line: i64) -> i64 {
    let l = unbox(l_tag, l_pay);
    match l {
        Value::List(items) => {
            let joined: String = items.iter().map(format_value).collect();
            write_out(out, &Value::Text(Rc::new(joined)));
            0
        }
        other => rt_panic_at(
            &format!("`join` needs a list of text, but this is {}.", format_value(&other)),
            line,
        ),
    }
}

/// Text operations: 0 uppercase, 1 lowercase, 2 trim.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_textop(out: *mut i64, op: i64, v_tag: i64, v_pay: i64, line: i64) -> i64 {
    let v = unbox(v_tag, v_pay);
    let result = match v {
        Value::Text(s) => Value::Text(Rc::new(match op {
            0 => s.to_uppercase(),
            1 => s.to_lowercase(),
            _ => s.trim().to_string(),
        })),
        other => rt_panic_at(
            &format!("this text operation needs text, but got {}.", format_value(&other)),
            line,
        ),
    };
    write_out(out, &result);
    0
}

/// Math operations: 0 square root, 1 floor.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_mathop(out: *mut i64, op: i64, v_tag: i64, v_pay: i64, line: i64) -> i64 {
    let v = unbox(v_tag, v_pay);
    let result = match (op, v) {
        (0, Value::Number(n)) => Value::Decimal((n as f64).sqrt()),
        (0, Value::Decimal(d)) => Value::Decimal(d.sqrt()),
        (1, Value::Decimal(d)) => Value::Number(d.floor() as i64),
        (1, Value::Number(n)) => Value::Number(n),
        (_, other) => rt_panic_at(
            &format!(
                "this math operation needs a number or decimal, but got {}.",
                format_value(&other)
            ),
            line,
        ),
    };
    write_out(out, &result);
    0
}

fn cmp_text(op: MirBinOp) -> &'static str {
    match op {
        MirBinOp::Add => "plus",
        MirBinOp::Sub => "minus",
        MirBinOp::Mul => "times",
        MirBinOp::Div => "divided by",
        MirBinOp::DivEvenly => "divided evenly by",
        MirBinOp::Rem => "remainder of",
        MirBinOp::And => "and",
        MirBinOp::Or => "or",
        MirBinOp::Equal => "is equal to",
        MirBinOp::NotEqual => "is not equal to",
        MirBinOp::Greater => "is greater than",
        MirBinOp::Less => "is less than",
        MirBinOp::AtLeast => "is at least",
        MirBinOp::AtMost => "is at most",
        MirBinOp::Contains => "contains",
        MirBinOp::Max => "bigger of",
        MirBinOp::Min => "smaller of",
    }
}

/// `check that value`: G-4.
/// A failed check renders the comparison, naming both sides, then the crash (a panic, not an error value).
/// # Safety
/// All payloads must be live values.
#[no_mangle]
pub unsafe extern "C" fn rt_check(
    v_tag: i64,
    v_pay: i64,
    l_tag: i64,
    l_pay: i64,
    r_tag: i64,
    r_pay: i64,
    cmp_op: i64,
    has_cmp: i64,
    line: i64,
) {
    let v = unbox(v_tag, v_pay);
    if matches!(v, Value::Boolean(true)) {
        return;
    }
    let detail = if has_cmp != 0 {
        let l = unbox(l_tag, l_pay);
        let r = unbox(r_tag, r_pay);
        let op = num_to_binop(cmp_op).map(cmp_text).unwrap_or("?");
        format!("check failed: {op} (left = {}, right = {})", format_value(&l), format_value(&r))
    } else {
        "check failed".to_string()
    };
    rt_panic_at(&detail, line);
}

// The LOM shim (§26.5): dev builds record into the shared ring; release builds make no calls at all, so the ring stays empty and output is bare.

thread_local! {
    static RING: RefCell<EventRing> = RefCell::new(EventRing::new(256));
    /// The program source, for line numbers in the report (set at init).
    static SOURCE: RefCell<String> = RefCell::new(String::new());
    /// Scratch accumulating the current entry event's args.
    static ENTRY_ARGS: RefCell<Vec<(String, String)>> = RefCell::new(Vec::new());
    static ENTRY_FN: RefCell<String> = RefCell::new(String::new());
    /// Active called functions, outermost first (the entry frame `main` is implicit).
    /// Failure events snapshot it for the report's call chain.
    static CALL_STACK: RefCell<Vec<String>> = RefCell::new(Vec::new());
}

fn borrow_source() -> String {
    SOURCE.with(|s| s.borrow().clone())
}

/// Program init: hand the source text to the report renderer.
/// # Safety
/// Range must be valid initialized memory.
#[no_mangle]
pub unsafe extern "C" fn rt_lom_set_source(ptr: *const u8, len: i64) {
    SOURCE.with(|s| *s.borrow_mut() = read_str(ptr, len));
}

/// Begin a function-entry event.
/// # Safety
/// Range must be valid UTF-8.
#[no_mangle]
pub unsafe extern "C" fn rt_lom_entry(f_ptr: *const u8, f_len: i64) {
    let name = read_str(f_ptr, f_len);
    ENTRY_FN.with(|s| *s.borrow_mut() = name);
    ENTRY_ARGS.with(|a| a.borrow_mut().clear());
}

/// One argument of the current entry event.
/// # Safety
/// Range must be valid UTF-8.
#[no_mangle]
pub unsafe extern "C" fn rt_lom_entry_arg(n_ptr: *const u8, n_len: i64, v_tag: i64, v_pay: i64) {
    let name = read_str(n_ptr, n_len);
    let v = unbox(v_tag, v_pay);
    ENTRY_ARGS.with(|a| a.borrow_mut().push((name, format_value(&v))));
}

/// Flush the current entry event into the ring (called after the last arg).
#[no_mangle]
pub extern "C" fn rt_lom_entry_end() {
    let args = ENTRY_ARGS.with(|a| std::mem::take(&mut *a.borrow_mut()));
    let function = ENTRY_FN.with(|s| s.borrow().clone());
    if dev() {
        CALL_STACK.with(|s| s.borrow_mut().push(function.clone()));
        RING.with(|r| {
            r.borrow_mut()
                .push(LomEvent::FunctionEntry { function, args })
        });
    }
}

/// Record a normal function exit with its returned value snapshot.
/// # Safety
/// `f_ptr` must point to `f_len` bytes of valid UTF-8; `v_pay` must be a live value box.
#[no_mangle]
pub unsafe extern "C" fn rt_lom_exit(f_ptr: *const u8, f_len: i64, v_tag: i64, v_pay: i64) {
    let function = read_str(f_ptr, f_len);
    let value = format_value(&unbox(v_tag, v_pay));
    if dev() {
        RING.with(|r| {
            r.borrow_mut()
                .push(LomEvent::FunctionExit { function, value })
        });
        CALL_STACK.with(|s| {
            s.borrow_mut().pop();
        });
    }
}

/// A function is leaving by failure, not by a normal return.
/// Pop its frame so a later failure in the caller records the caller's chain; the failure event itself was recorded before this hook, while the frame was active.
#[no_mangle]
pub extern "C" fn rt_lom_unwind() {
    if dev() {
        CALL_STACK.with(|s| {
            s.borrow_mut().pop();
        });
    }
}

/// A binding record (26.5's value provenance).
/// # Safety
/// Range must be valid UTF-8.
#[no_mangle]
pub unsafe extern "C" fn rt_lom_bind(n_ptr: *const u8, n_len: i64, v_tag: i64, v_pay: i64, site: i64) {
    let name = read_str(n_ptr, n_len);
    let v = unbox(v_tag, v_pay);
    RING.with(|r| {
        r.borrow_mut().push(LomEvent::Bind {
            name,
            value: format_value(&v),
            site: site as usize,
        })
    });
}

/// A failure about to propagate (the ring's payoff record).
#[no_mangle]
pub extern "C" fn rt_lom_fail(m_tag: i64, m_pay: i64) {
    let m = unsafe { unbox(m_tag, m_pay) };
    let (function, stack) = failure_context();
    RING.with(|r| {
        r.borrow_mut().push(LomEvent::Failure {
            message: format_value(&m),
            function,
            stack,
        })
    });
}

// M1: kinds/match, closures, combinators, files, JSON (7.12/8.5/11/19.1)

/// `match`'s scrutinee tag (7.12): the variant name of a variant value (a struct box shares its name), the text `nothing` for the option sentinel, and a panic for anything else (sema makes that unreachable).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_variant_tag(out: *mut i64, v_tag: i64, v_pay: i64, _line: i64) -> i64 {
    let v = unbox(v_tag, v_pay);
    let tag = match v {
        Value::Struct(s) => s.0.clone(),
        Value::Nothing => "nothing".to_string(),
        // D-34: options are value-or-`nothing`: any plain value is the `something` case (the value level keeps no wrapper box).
        _ => "something".to_string(),
    };
    write_out(out, &Value::Text(Rc::new(tag)));
    0
}

/// Pair destructure (7.15's pair pattern).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_pair_get(
    out: *mut i64,
    p_tag: i64,
    p_pay: i64,
    second: i64,
    line: i64,
) -> i64 {
    let v = unbox(p_tag, p_pay);
    let result = match v {
        Value::Pair(a, b) => deep_clone(if second != 0 { &b } else { &a }),
        other => rt_panic_at(
            &format!(
                "this destructure needs a pair, but this is {}.",
                format_value(&other)
            ),
            line,
        ),
    };
    write_out(out, &result);
    0
}

/// Build a closure value: `(function name bytes, captures…)`.
/// The captures arrive through the caller's out-area convention: one call with the count, then `rt_closure_push` per capture.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_closure_new(out: *mut i64, n_ptr: *const u8, n_len: i64) -> i64 {
    let name = read_str(n_ptr, n_len);
    let v = Value::Closure(Rc::new((name, Vec::new())));
    write_out(out, &v);
    0
}

/// Push one captured value onto the closure being built (the struct-new chaining convention).
#[no_mangle]
pub unsafe extern "C" fn rt_closure_push(c_pay: i64, v_tag: i64, v_pay: i64) {
    let captured = unbox(v_tag, v_pay);
    match &mut *unbox_mut(c_pay) {
        Value::Closure(c) => {
            let inner = Rc::get_mut(c).expect("a fresh closure box has one owner");
            inner.1.push(captured);
        }
        _ => rt_panic("internal: closure capture on a non-closure box."),
    }
}

/// The user-function registry the closure ABI calls through: generated code registers every synthetic `%lambda N` function's address at init.
static LAMBDA_FNS: Mutex<Vec<(String, LambdaFn)>> = Mutex::new(Vec::new());

/// The uniform closure ABI (the out-pointer ABI's closure row, docs/14): one argument, the packed args list `[formals…, captures…]` (formals first, so a zero-capture closure is positionally identical to a direct call), plus the user-call return triple `(tag, payload, failed)` through the out pointer.
pub type LambdaFn = unsafe extern "C" fn(out: *mut i64, args_tag: i64, args_pay: i64) -> i64;

/// Generated init registers one synthetic function by name.
/// # Safety
/// `name_ptr/name_len` must be valid UTF-8.
#[no_mangle]
pub unsafe extern "C" fn rt_register_lambda(
    f: LambdaFn,
    name_ptr: *const u8,
    name_len: i64,
) {
    let name = read_str(name_ptr, name_len);
    let mut t = LAMBDA_FNS.lock().unwrap_or_else(|e| e.into_inner());
    if !t.iter().any(|(n, _)| *n == name) {
        t.push((name, f));
    }
}

/// Apply a closure value (11.1): pack `[captures…, args…]` into a list and call the registered synthetic function.
/// Status 1 = failed (the message rides the fail slot, like a user call).
/// # Safety
/// `out` must point at 24 writable bytes; `f_pay` a live closure box.
#[no_mangle]
pub unsafe extern "C" fn rt_call_closure(
    out: *mut i64,
    f_tag: i64,
    f_pay: i64,
    args: *const i64,
    argc: i64,
    line: i64,
) -> i64 {
    let fv = unbox(f_tag, f_pay);
    let Value::Closure(c) = fv else {
        rt_panic_at(
            &format!(
                "`call` applies a function value, but this is {}.",
                format_value(&fv)
            ),
            line,
        );
    };
    // Formals first, captures after (uniform closure ABI).
    let mut packed: Vec<Value> = Vec::new();
    for i in 0..argc as usize {
        let t = *args.add(i * 2);
        let p = *args.add(i * 2 + 1);
        packed.push(unbox(t, p));
    }
    packed.extend(c.1.iter().map(deep_clone));
    let list = Value::List(Rc::new(packed));
    let (l_tag, l_pay) = (Value::TAG_LIST, box_value(list));
    let entry = LAMBDA_FNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(n, _)| *n == c.0)
        .map(|(_, f)| *f);
    let Some(f) = entry else {
        rt_panic_at(&format!("internal: closure function `{}` was not registered.", c.0), line);
    };
    // Call through the uniform ABI: (out, args tag, args pay).
    // The status is the `failed` slot of the out triple (docs/14's closure row).
    // The generated function writes the full triple before returning, so the register return carries nothing.
    f(out, l_tag, l_pay);
    unsafe { *out.add(2) }
}

/// 12.3/10.6 vtable dispatch: interface → `(class, method callee)` rows and class → function address, both registered at program init (the checker builds the tables; codegen emits the registrations, deinit-style).
static IFACE_ROWS: Mutex<Vec<(String, String, String, String)>> =
    Mutex::new(Vec::new());
/// Callee name → (arity = number of user params, raw function address).
/// Method implementations have the uniform direct user ABI (out triple + 2×params), so the address is transmuted per stored arity at dispatch.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct IfaceFnPtr(pub *const ());
unsafe impl Send for IfaceFnPtr {}
unsafe impl Sync for IfaceFnPtr {}
static IFACE_FNS: Mutex<Vec<(String, usize, IfaceFnPtr)>> = Mutex::new(Vec::new());

/// Register one vtable row: `(iface, class, method) → implementing callee` (own method, inherited, or copied default; checker resolution).
/// # Safety
/// pointers must be valid UTF-8 of the given lengths.
#[no_mangle]
pub unsafe extern "C" fn rt_register_iface_method(
    iface_ptr: *const u8,
    iface_len: i64,
    class_ptr: *const u8,
    class_len: i64,
    method_ptr: *const u8,
    method_len: i64,
    callee_ptr: *const u8,
    callee_len: i64,
) {
    let iface = read_str(iface_ptr, iface_len);
    let class = read_str(class_ptr, class_len);
    let method = read_str(method_ptr, method_len);
    let callee = read_str(callee_ptr, callee_len);
    let mut t = IFACE_ROWS.lock().unwrap_or_else(|e| e.into_inner());
    if !t
        .iter()
        .any(|(i, c, m, _)| *i == iface && *c == class && *m == method)
    {
        t.push((iface, class, method, callee));
    }
}

/// Register the function address behind a callee name.
/// Method implementations use the same uniform user ABI as every generated function (out triple + 2×params); `arity` is the callee's user-param count so dispatch can transmute the raw address to the right shape.
/// # Safety
/// pointers must be valid UTF-8 of the given lengths; `f` must have the direct user ABI for `arity` params.
#[no_mangle]
pub unsafe extern "C" fn rt_register_iface_fn(
    f: IfaceFnPtr,
    name_ptr: *const u8,
    name_len: i64,
    arity: i64,
) {
    let name = read_str(name_ptr, name_len);
    let mut t = IFACE_FNS.lock().unwrap_or_else(|e| e.into_inner());
    if !t.iter().any(|(n, _, _)| *n == name) {
        t.push((name, arity as usize, f));
    }
}

/// Dispatch `iface <I> <m>` on a receiver object: look up the receiver's class row for the interface, then call the registered implementation, the native counterpart of the interpreter's table lookup.
/// Status is the failed slot of the out triple, exactly like `rt_call_closure`.
/// # Safety
/// `out` must point at 24 writable bytes; `args` at `2*argc` i64s; the receiver (arg 0) must be a live object box.
#[no_mangle]
pub unsafe extern "C" fn rt_call_iface(
    out: *mut i64,
    iface_ptr: *const u8,
    iface_len: i64,
    method_ptr: *const u8,
    method_len: i64,
    args: *const i64,
    argc: i64,
) -> i64 {
    let iface = read_str(iface_ptr, iface_len);
    let method = read_str(method_ptr, method_len);
    // The receiver's class name: every object value boxes an `Rc<(String, fields)>`; arg 0's payload is that box (same shape `deref_value` consumes).
    let recv = unbox(*args.add(0), *args.add(1));
    let Value::Object(object) = recv else {
        rt_panic_at(
            &format!("internal: `iface {iface} {method}` dispatched on a non-object value."),
            0,
        );
    };
    let class = object.0.clone();
    let callee = IFACE_ROWS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(i, c, m, _)| *i == iface && *c == class && *m == method)
        .map(|(_, _, _, callee)| callee.clone());
    let Some(callee) = callee else {
        rt_panic_at(
            &format!(
                "internal: `{class}` does not implement `{method}` for interface `{iface}`."
            ),
            0,
        );
    };
    let (code, arity) = IFACE_FNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(n, _, _)| *n == callee)
        .map(|(_, a, f)| (f.0, *a))
        .unwrap_or((std::ptr::null(), 0usize));
    if code.is_null() {
        rt_panic_at(&format!("internal: method function `{callee}` was not registered."), 0);
    }
    // The implementing function is a receiver-first user function with the direct call ABI: `(out, t0, p0, t1, p1, …)`.
    // Every generated function shares it; the registered address is transmuted per stored arity.
    // Extern "C" calls are arity-fixed at the call site, hence the arity arm (method arities here are receiver + at most a few extras).
    
    // The implementing function is a receiver-first user function with the direct call ABI: `(out, t0, p0, t1, p1, …)`.
    // Every generated function shares it.
    // The pointer is transmuted to the exact fixed arity, never a variadic type: a `…`-typed indirect call sets up arguments under the variadic convention and the generated (fixed-arity) frame misreads them (observed: the receiver's tag landed as 0 while its payload survived).
    // Failures ride the out triple, read after the call.
    let a = |i: i64| -> (i64, i64) {
        if i < argc {
            (*args.add((i * 2) as usize), *args.add((i * 2 + 1) as usize))
        } else {
            (0, 0)
        }
    };
    let (t0, p0) = a(0);
    let (t1, p1) = a(1);
    let (t2, p2) = a(2);
    let (t3, p3) = a(3);
    match arity {
        0 => {
            let f: unsafe extern "C" fn(*mut i64) =
                std::mem::transmute::<*const (), unsafe extern "C" fn(*mut i64)>(code);
            f(out);
        }
        1 => {
            let f: unsafe extern "C" fn(*mut i64, i64, i64) =
                std::mem::transmute::<*const (), unsafe extern "C" fn(*mut i64, i64, i64)>(code);
            f(out, t0, p0);
        }
        2 => {
            let f: unsafe extern "C" fn(*mut i64, i64, i64, i64, i64) = std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(*mut i64, i64, i64, i64, i64),
            >(code);
            f(out, t0, p0, t1, p1);
        }
        3 => {
            let f: unsafe extern "C" fn(*mut i64, i64, i64, i64, i64, i64, i64) =
                std::mem::transmute::<
                    *const (),
                    unsafe extern "C" fn(*mut i64, i64, i64, i64, i64, i64, i64),
                >(code);
            f(out, t0, p0, t1, p1, t2, p2);
        }
        4 => {
            let f: unsafe extern "C" fn(
                *mut i64,
                i64,
                i64,
                i64,
                i64,
                i64,
                i64,
                i64,
                i64,
            ) = std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(*mut i64, i64, i64, i64, i64, i64, i64, i64, i64),
            >(code);
            f(out, t0, p0, t1, p1, t2, p2, t3, p3);
        }
        _ => rt_panic_at(
            &format!(
                "internal: `iface {iface} {method}` dispatched with an arity-{arity} method; at most 4 params are supported."
            ),
            0,
        ),
    };
    // The failed flag lives in the out triple's third slot (every user function writes it there; the direct call itself returns nothing).
    unsafe { *out.add(2) }
}

// 14.2 structured tasks + 14.3 channels

/// The task region: closures queued by `start a task`, in spawn order, with their supervision mode.
/// One queue per program (the script body is the outermost region; a queued task runs at the next join).
struct Task {
    function: String,
    captures: Vec<Value>,
    keep_going: bool,
}
thread_local! {
    static TASKS: RefCell<Vec<Task>> = const { RefCell::new(Vec::new()) };
    /// The first failure of a non-`keep going` task since the last join.
    static TASK_FAILURE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// `start a task`: queue the closure value (the closure box's function name plus its captured values, the same shape `rt_call_closure` consumes).
/// # Safety
/// `f_pay` must be a live closure box.
#[no_mangle]
pub unsafe extern "C" fn rt_spawn_task(f_tag: i64, f_pay: i64, keep_going: i64) {
    let fv = unbox(f_tag, f_pay);
    let Value::Closure(c) = fv else {
        rt_panic_at(
            &format!(
                "`start a task` needs a task body, but got {}.",
                format_value(&fv)
            ),
            0,
        );
    };
    let function = c.0.clone();
    let keep_going = keep_going != 0;
    let (owner, _) = failure_context();
    record_task(LomEvent::TaskSpawn {
        function: function.clone(),
        owner,
        keep_going,
    });
    TASKS.with(|q| {
        q.borrow_mut().push(Task {
            function,
            captures: c.1.iter().map(deep_clone).collect(),
            keep_going,
        })
    });
}

/// Drain queued tasks: run each to completion in spawn order through the uniform closure ABI, then report the first failure supervision did not consume (`keep going`): 1 with the message stored, 0 when all passed.
fn drain_tasks(line: i64) -> i64 {
    let mut tasks: Vec<Task> = TASKS.with(|q| std::mem::take(&mut *q.borrow_mut()));
    let joined = tasks.len();
    for task in tasks.drain(..) {
        // The uniform closure ABI: the packed args list is the synthetic function's one parameter (formals first, so a zero-param task body's list is exactly its captures).
        let list = Value::List(Rc::new(task.captures));
        let (l_tag, l_pay) = (Value::TAG_LIST, box_value(list));
        let entry = LAMBDA_FNS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(n, _)| *n == task.function)
            .map(|(_, f)| *f);
        let Some(f) = entry else {
            rt_panic_at(
                &format!("internal: task function `{}` was not registered.", task.function),
                line,
            );
        };
        let mut slot = [0i64; 3];
        record_task(LomEvent::TaskStart {
            function: task.function.clone(),
        });
        unsafe { f(slot.as_mut_ptr(), l_tag, l_pay) };
        let failed = slot[2] != 0;
        record_task(LomEvent::TaskEnd {
            function: task.function.clone(),
            failed,
        });
        if failed {
            let msg = FAIL_SLOT.with(|s| s.borrow_mut().take());
            if let Some(m) = msg {
                if !task.keep_going {
                    TASK_FAILURE.with(|t| {
                        let mut b = t.borrow_mut();
                        if b.is_none() {
                            *b = Some(m);
                        }
                    });
                }
            }
        }
    }
    if joined > 0 {
        record_task(LomEvent::TaskJoin { count: joined });
    }
    let failure = TASK_FAILURE.with(|t| t.borrow_mut().take());
    match failure {
        Some(m) => {
            set_fail_message(m);
            1
        }
        None => 0,
    }
}

/// `wait for all tasks` / the region's implicit join.
/// Status is the failed flag (the re-raised first failure), exactly like a failing user call.
#[no_mangle]
pub extern "C" fn rt_drain_tasks(line: i64) -> i64 {
    drain_tasks(line)
}

/// `a channel of T`: build the FIFO queue value, an object-shaped box whose `RefCell<Vec<Value>>` is the queue (interior mutability so copies of the binding share one channel; the name slot carries the element type only for diagnostics).
/// TAG_OBJECT reuses the object ABI; `format_value` renders a channel by its queued messages.
#[no_mangle]
pub extern "C" fn rt_new_channel(out: *mut i64) {
    unsafe {
        *out = Value::TAG_OBJECT;
        *out.add(1) = box_value(Value::Object(Rc::new((
            String::from("channel"),
            RefCell::new(Vec::new()),
        ))));
    }
}

/// `send value to channel`: queue a deep copy (values cross the boundary, R-8's teaching form).
/// # Safety
/// `ch`/`v` must be live value boxes.
#[no_mangle]
pub unsafe extern "C" fn rt_send_channel(ch_tag: i64, ch_pay: i64, v_tag: i64, v_pay: i64, line: i64) {
    let cv = unbox(ch_tag, ch_pay);
    let Value::Object(o) = &cv else {
        rt_panic_at(
            &format!(
                "`send … to` needs a channel, but this is {}.",
                format_value(&cv)
            ),
            line,
        );
    };
    if o.0 != "channel" {
        rt_panic_at(
            &format!(
                "`send … to` needs a channel, but this is {}.",
                format_value(&cv)
            ),
            line,
        );
    }
    let v = unbox(v_tag, v_pay);
    let v = deep_clone(&v);
    o.1.borrow_mut().push(v);
}

/// `receive from channel`: dequeue the front message; an empty queue fails.
/// Native tasks only run at joins, so an empty channel at a receive with no queued work is really empty; the interpreter's join-barrier wait collapses to the same rule.
/// Status 1 = failed with the message stored.
/// # Safety
/// `out` must point at 16 writable bytes; `ch` a live channel box.
#[no_mangle]
pub unsafe extern "C" fn rt_receive_channel(
    out: *mut i64,
    ch_tag: i64,
    ch_pay: i64,
    line: i64,
) -> i64 {
    let cv = unbox(ch_tag, ch_pay);
    let Value::Object(o) = &cv else {
        rt_panic_at(
            &format!(
                "`receive from` needs a channel, but this is {}.",
                format_value(&cv)
            ),
            line,
        );
    };
    if o.0 != "channel" {
        rt_panic_at(
            &format!(
                "`receive from` needs a channel, but this is {}.",
                format_value(&cv)
            ),
            line,
        );
    }
    let mut q = o.1.borrow_mut();
    if q.is_empty() {
        set_fail_message(String::from("receive from an empty channel"));
        return 1;
    }
    let v = q.remove(0);
    drop(q);
    let (t, p) = encode_pair(&v);
    *out = t;
    *out.add(1) = p;
    0
}

/// `map`/`keep` (11.2): one loop in the runtime; `is_map` selects.
/// The predicate runs via `rt_call_closure` per element; a failing element call propagates (status 1).
/// # Safety
/// `out` must point at 24 writable bytes; `args` at `2*argc` i64s.
#[no_mangle]
pub unsafe extern "C" fn rt_map_list(
    out: *mut i64,
    l_tag: i64,
    l_pay: i64,
    f_tag: i64,
    f_pay: i64,
    is_map: i64,
    line: i64,
) -> i64 {
    let l = unbox(l_tag, l_pay);
    let f = unbox(f_tag, f_pay);
    let Value::List(items) = l else {
        rt_panic_at(&format!("`map` needs a list, but this is {}.", format_value(&l)), line);
    };
    let mut result: Vec<Value> = Vec::with_capacity(items.len());
    for item in items.iter() {
        let (it, ip) = encode_pair(item);
        let (ft, fp) = encode_pair(&f);
        let mut slot = [0i64; 3];
        let status = rt_call_closure(slot.as_mut_ptr(), ft, fp, [it, ip].as_ptr(), 1, line);
        if status != 0 {
            return status;
        }
        let v = unbox(slot[0], slot[1]);
        if is_map != 0 {
            result.push(v);
        } else if matches!(v, Value::Boolean(true)) {
            result.push(deep_clone(item));
        }
    }
    write_out(out, &Value::List(Rc::new(result)));
    0
}

/// `combine` (11.2): the fold.
/// Same failure propagation as `map`.
/// # Safety
/// `out` must point at 24 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_combine_list(
    out: *mut i64,
    l_tag: i64,
    l_pay: i64,
    s_tag: i64,
    s_pay: i64,
    f_tag: i64,
    f_pay: i64,
    line: i64,
) -> i64 {
    let l = unbox(l_tag, l_pay);
    let mut acc = unbox(s_tag, s_pay);
    let f = unbox(f_tag, f_pay);
    let Value::List(items) = l else {
        rt_panic_at(&format!("`combine` needs a list, but this is {}.", format_value(&l)), line);
    };
    for item in items.iter() {
        let (at, ap) = encode_pair(&acc);
        let (it, ip) = encode_pair(item);
        let (ft, fp) = encode_pair(&f);
        let mut slot = [0i64; 3];
        let status = rt_call_closure(slot.as_mut_ptr(), ft, fp, [at, ap, it, ip].as_ptr(), 2, line);
        if status != 0 {
            return status;
        }
        acc = unbox(slot[0], slot[1]);
    }
    write_out(out, &acc);
    0
}

/// `split text and separator` (docs/07's student text set).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_split_text(
    out: *mut i64,
    t_tag: i64,
    t_pay: i64,
    s_tag: i64,
    s_pay: i64,
    line: i64,
) -> i64 {
    let t = unbox(t_tag, t_pay);
    let s = unbox(s_tag, s_pay);
    let result = match (t, s) {
        (Value::Text(t), Value::Text(sep)) => {
            if sep.is_empty() {
                rt_panic_at("`split` needs a non-empty separator.", line);
            }
            Value::List(Rc::new(
                t.split(sep.as_ref()).map(|p| Value::Text(Rc::new(p.to_string()))).collect(),
            ))
        }
        _ => rt_panic_at("`split` needs two texts.", line),
    };
    write_out(out, &result);
    0
}

/// `sort`: the same total order as the interpreter (mixed kinds rank by tag rather than crashing: a teaching sort stays total).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_sort_list(out: *mut i64, l_tag: i64, l_pay: i64, line: i64) -> i64 {
    let l = unbox(l_tag, l_pay);
    let result = match l {
        Value::List(items) => {
            let mut sorted: Vec<Value> = items.iter().map(deep_clone).collect();
            sorted.sort_by(value_order);
            Value::List(Rc::new(sorted))
        }
        other => rt_panic_at(
            &format!("`sort` needs a list, but this is {}.", format_value(&other)),
            line,
        ),
    };
    write_out(out, &result);
    0
}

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
        (Value::Number(x), Value::Decimal(y)) => {
            (*x as f64).partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
        }
        (Value::Decimal(x), Value::Number(y)) => {
            x.partial_cmp(&(*y as f64)).unwrap_or(std::cmp::Ordering::Equal)
        }
        (Value::Decimal(x), Value::Decimal(y)) => {
            x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
        }
        (Value::Text(x), Value::Text(y)) => x.as_ref().cmp(y.as_ref()),
        (Value::Boolean(x), Value::Boolean(y)) => x.cmp(y),
        _ => rank(a).cmp(&rank(b)),
    }
}

// JSON (§19.1)
/// `json from text`: parse (can fail; the message rides the fail slot).
/// The value surface: objects→maps, arrays→lists, null→nothing.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_json_parse(out: *mut i64, t_tag: i64, t_pay: i64, line: i64) -> i64 {
    let t = unbox(t_tag, t_pay);
    let Value::Text(s) = t else {
        rt_panic_at(
            &format!("`json from` needs text, but got text expected.",),
            line,
        );
    };
    let mut pos = 0usize;
    let chars: Vec<char> = s.as_ref().chars().collect();
    match json_value(&chars, &mut pos) {
        Ok(v) => {
            json_skip_ws(&chars, &mut pos);
            if pos != chars.len() {
                rt_set_fail_text(format!(
                    "this text is not valid JSON: unexpected text after the value"
                ));
                return 1;
            }
            write_out(out, &v);
            0
        }
        Err(msg) => {
            rt_set_fail_text(format!("this text is not valid JSON: {msg}"));
            1
        }
    }
}

/// `json text from value`: format (cannot fail).
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_json_format(out: *mut i64, v_tag: i64, v_pay: i64) -> i64 {
    let v = unbox(v_tag, v_pay);
    write_out(out, &Value::Text(Rc::new(json_format_value(&v))));
    0
}

fn json_format_value(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::Decimal(d) => format_decimal(*d),
        Value::Text(s) => json_string_lit(s),
        Value::Boolean(b) => (if *b { "true" } else { "false" }).to_string(),
        Value::Nothing => "null".to_string(),
        Value::List(items) => {
            let inner: Vec<String> = items.iter().map(json_format_value).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Map(entries) => {
            let inner: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", json_string_lit(&format_value(k)), json_format_value(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Pair(a, b) => format!("[{}, {}]", json_format_value(a), json_format_value(b)),
        Value::Struct(s) => {
            let inner: Vec<String> = s
                .1
                .iter()
                .map(|f| format!("{}: {}", json_string_lit(&s.0), json_format_value(f)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Object(_) => "null".to_string(),
        Value::Closure(_) => "null".to_string(),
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
                return Ok(Value::Map(Rc::new(entries)));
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
                entries.push((Value::Text(Rc::new(key)), val));
                json_skip_ws(b, pos);
                match b.get(*pos) {
                    Some(',') => *pos += 1,
                    Some('}') => {
                        *pos += 1;
                        return Ok(Value::Map(Rc::new(entries)));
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
                return Ok(Value::List(Rc::new(items)));
            }
            loop {
                let v = json_value(b, pos)?;
                items.push(v);
                json_skip_ws(b, pos);
                match b.get(*pos) {
                    Some(',') => *pos += 1,
                    Some(']') => {
                        *pos += 1;
                        return Ok(Value::List(Rc::new(items)));
                    }
                    _ => return Err(format!("expected ',' or ']' at character {pos}")),
                }
            }
        }
        Some('"') => Ok(Value::Text(Rc::new(json_string(b, pos)?))),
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

// Files (§19.1): every op but `exists`/`size`-ok can fail (13.1).
/// `op`: 0 read, 1 write, 2 append, 3 delete, 4 exists, 5 size.
/// `a` is the path; `b` (write/append) the content.
/// Status 1 = failed.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_file_op(
    out: *mut i64,
    op: i64,
    a_tag: i64,
    a_pay: i64,
    b_tag: i64,
    b_pay: i64,
    _has_b: i64,
    line: i64,
) -> i64 {
    let pathv = unbox(a_tag, a_pay);
    let Value::Text(first) = pathv else {
        rt_panic_at("file operations need text paths.", line);
    };
    // `write file <content> at <path>` carries the content first (the call's first argument); every other op's first argument is the path.
    let (path, content): (Rc<String>, Option<Rc<String>>) = if op == 1 || op == 2 {
        let pv = unbox(b_tag, b_pay);
        let Value::Text(p) = pv else {
            rt_panic_at("file operations need text paths.", line);
        };
        (p, Some(first))
    } else {
        (first, None)
    };
    let full = match std::env::var("LAGOM_WORKDIR") {
        Ok(dir) => std::path::PathBuf::from(dir).join(path.as_ref()),
        Err(_) => std::path::PathBuf::from(path.as_ref()),
    };
    let fail = |m: String| {
        rt_set_fail_text(m);
    };
    match op {
        0 => match std::fs::read_to_string(&full) {
            Ok(s) => {
                write_out(out, &Value::Text(Rc::new(s)));
                0
            }
            Err(e) => {
                fail(format!("could not open \"{}\": {}.", path, e.kind()));
                1
            }
        },
        1 | 2 => {
            // The content was extracted up front (first argument); the path is the `at` argument.
            let Some(text) = content else {
                rt_panic_at("internal: a write needs content", line);
            };
            let result = if op == 1 {
                std::fs::write(&full, text.as_ref().as_bytes())
            } else {
                use std::io::Write as _;
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&full)
                    .and_then(|mut f| f.write_all(text.as_ref().as_bytes()))
            }
            .or_else(|e| {
                // A write into a not-yet-existing folder creates the folder (the files module's teaching rule; the file-organizer project's shape).
                // Identical in both backends.
                if e.kind() == std::io::ErrorKind::NotFound {
                    if let Some(parent) = std::path::Path::new(&full).parent() {
                        if std::fs::create_dir_all(parent).is_ok() {
                            return if op == 1 {
                                std::fs::write(&full, text.as_ref().as_bytes())
                            } else {
                                use std::io::Write as _;
                                std::fs::OpenOptions::new()
                                    .create(true)
                                    .append(true)
                                    .open(&full)
                                    .and_then(|mut f| f.write_all(text.as_ref().as_bytes()))
                            };
                        }
                    }
                }
                Err(e)
            });
            match result {
                Ok(()) => {
                    write_out(out, &Value::Text(text));
                    0
                }
                Err(e) => {
                    fail(format!("could not write \"{}\": {}.", path, e.kind()));
                    1
                }
            }
        }
        3 => match std::fs::remove_file(&full) {
            Ok(()) => {
                write_out(out, &Value::Boolean(true));
                0
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Deleting an absent file already did the job.
                write_out(out, &Value::Boolean(true));
                0
            }
            Err(e) => {
                fail(format!("could not delete \"{}\": {}.", path, e.kind()));
                1
            }
        },
        4 => {
            write_out(out, &Value::Boolean(full.exists()));
            0
        }
        5 => match std::fs::metadata(&full) {
            Ok(m) => {
                write_out(out, &Value::Number(m.len() as i64));
                0
            }
            Err(e) => {
                fail(format!("could not measure \"{}\": {}.", path, e.kind()));
                1
            }
        },
        _ => rt_panic_at("internal: unknown file operation.", line),
    }
}

// Network (M2: the sockets/HTTP surface).
// Handles are numbers; every op but `port`/`close` can fail (13.1).
// The failure value is the message text (S-10), so an `attempt` composes over every op exactly as it does over file ops.
// The message texts mirror the interpreter's net_op exactly (differential parity is a test).

/// The process's open endpoints: one registry per Lagom run (`lagom run` = one process = one registry; the interpreter keeps the same shape in `Interp::{net}`).
/// Vec-backed so a `static` can construct it (HashMap::new is not const on this toolchain); entries stay small (a program opens a handful of endpoints).
struct NetTable {
    next: u64,
    listeners: Vec<(u64, std::net::TcpListener, u16)>,
    conns: Vec<(u64, std::net::TcpStream)>,
}

static NET_TABLE: std::sync::Mutex<NetTable> = std::sync::Mutex::new(NetTable {
    next: 0,
    listeners: Vec::new(),
    conns: Vec::new(),
});

/// `op`: 0 listen, 1 port, 2 accept, 3 connect, 4 put, 5 take, 6 close.
/// `a` carries the port/host/text/handle; `b` the second argument where the op needs two (connect's port, put's connection handle).
/// Status 1 = failed.
/// # Safety
/// `out` must point at 16 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rt_net_op(
    out: *mut i64,
    op: i64,
    a_tag: i64,
    a_pay: i64,
    b_tag: i64,
    b_pay: i64,
    _has_b: i64,
    line: i64,
) -> i64 {
    let fail = |m: String| {
        rt_set_fail_text(m);
    };
    let mut table = NET_TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let av = unbox(a_tag, a_pay);
    match op {
        0 => {
            // `open listener at <port>`: bind.
            // The bound port rides the handle (`port of` reads it back).
            let Value::Number(port) = av else {
                rt_panic_at(
                    &format!(
                        "open listener needs a number port, but got {}.",
                        format_value(&av)
                    ),
                    line,
                );
            };
            match std::net::TcpListener::bind(("0.0.0.0", port as u16)) {
                Ok(l) => {
                    let bound = l.local_addr().map(|a| a.port()).unwrap_or(port as u16);
                    table.next += 1;
                    let h = table.next;
                    table.listeners.push((h, l, bound));
                    write_out(out, &Value::Number(h as i64));
                    0
                }
                Err(e) => {
                    fail(format!(
                        "could not listen at port {port}: {}.",
                        e.kind()
                    ));
                    1
                }
            }
        }
        1 => {
            // `port of <listener>`: the port actually bound.
            let Value::Number(h) = av else {
                rt_panic_at(
                    &format!(
                        "port of needs a listener handle, but got {}.",
                        format_value(&av)
                    ),
                    line,
                );
            };
            match table.listeners.iter().find(|e| e.0 == h as u64) {
                Some((_, _, bound)) => {
                    write_out(out, &Value::Number(*bound as i64));
                    0
                }
                None => rt_panic_at(
                    &format!("that is not an open listener: {h}."),
                    line,
                ),
            }
        }
        2 => {
            // `expect connection from <listener>`: block until a client arrives; the connection takes the next handle.
            let Value::Number(h) = av else {
                rt_panic_at(
                    &format!(
                        "expect connection needs a listener handle, but got {}.",
                        format_value(&av)
                    ),
                    line,
                );
            };
            let listener = match table.listeners.iter().find(|e| e.0 == h as u64) {
                Some((_, l, _)) => l.try_clone(),
                None => rt_panic_at(
                    &format!("that is not an open listener: {h}."),
                    line,
                ),
            };
            match listener.and_then(|l| l.accept()) {
                Ok((stream, _)) => {
                    table.next += 1;
                    let ch = table.next;
                    table.conns.push((ch, stream));
                    write_out(out, &Value::Number(ch as i64));
                    0
                }
                Err(e) => {
                    fail(format!(
                        "could not accept a connection on listener {h}: {}.",
                        e.kind()
                    ));
                    1
                }
            }
        }
        3 => {
            // `open connection at <port> to <host>`: connect out.
            // The `at` slot is the port (a `to`-first flowing call does not parse; see the sema dispatch note).
            let Value::Number(port) = av else {
                rt_panic_at(
                    &format!(
                        "open connection needs a number port, but got {}.",
                        format_value(&av)
                    ),
                    line,
                );
            };
            let bv = unbox(b_tag, b_pay);
            let Value::Text(host) = bv else {
                rt_panic_at(
                    &format!(
                        "open connection needs a text host, but got {}.",
                        format_value(&bv)
                    ),
                    line,
                );
            };
            match std::net::TcpStream::connect((host.as_str(), port as u16)) {
                Ok(s) => {
                    table.next += 1;
                    let h = table.next;
                    table.conns.push((h, s));
                    write_out(out, &Value::Number(h as i64));
                    0
                }
                Err(e) => {
                    fail(format!(
                        "could not open a connection to {host}:{port}: {}.",
                        e.kind()
                    ));
                    1
                }
            }
        }
        4 => {
            // `put <text> at <connection>`: write all the bytes; the result is the byte count.
            let Value::Text(text) = av else {
                rt_panic_at(
                    &format!("put needs text to send, but got {}.", format_value(&av)),
                    line,
                );
            };
            let bv = unbox(b_tag, b_pay);
            let Value::Number(h) = bv else {
                rt_panic_at(
                    &format!(
                        "put needs a connection handle, but got {}.",
                        format_value(&bv)
                    ),
                    line,
                );
            };
            match table.conns.iter_mut().find(|e| e.0 == h as u64) {
                Some((_, s)) => match s.write_all(text.as_ref().as_bytes()) {
                    Ok(()) => {
                        let n = text.as_ref().as_bytes().len() as i64;
                        write_out(out, &Value::Number(n));
                        0
                    }
                    Err(_) => {
                        fail("the connection closed.".to_string());
                        1
                    }
                },
                None => rt_panic_at(
                    &format!("that is not an open connection: {h}."),
                    line,
                ),
            }
        }
        5 => {
            // `take from <connection>`: one blocking read chunk (≤ 64 KiB), as text.
            // An empty read means the connection closed.
            let Value::Number(h) = av else {
                rt_panic_at(
                    &format!(
                        "take from needs a connection handle, but got {}.",
                        format_value(&av)
                    ),
                    line,
                );
            };
            match table.conns.iter_mut().find(|e| e.0 == h as u64) {
                Some((_, s)) => {
                    let mut buf = vec![0u8; 65536];
                    use std::io::Read as _;
                    match s.read(&mut buf) {
                        Ok(0) => {
                            fail("the connection closed.".to_string());
                            1
                        }
                        Ok(n) => {
                            let text = String::from_utf8_lossy(&buf[..n]).to_string();
                            write_out(out, &Value::Text(Rc::new(text)));
                            0
                        }
                        Err(_) => {
                            fail("the connection closed.".to_string());
                            1
                        }
                    }
                }
                None => rt_panic_at(
                    &format!("that is not an open connection: {h}."),
                    line,
                ),
            }
        }
        6 => {
            // `close <listener or connection>`: stop the endpoint.
            // Idempotent: closing twice (or a stale handle) does nothing.
            let Value::Number(h) = av else {
                rt_panic_at(
                    &format!(
                        "close needs a handle, but got {}.",
                        format_value(&av)
                    ),
                    line,
                );
            };
            if table
                .listeners
                .iter()
                .position(|e| e.0 == h as u64)
                .map(|ix| table.listeners.remove(ix))
                .is_none()
            {
                table
                    .conns
                    .retain(|e| e.0 != h as u64);
            }
            write_out(out, &Value::Nothing);
            0
        }
        _ => rt_panic_at("internal: unknown network operation.", line),
    }
}

// The entry shim, linked into every executable (23.5: platform linker; the driver drives `rustc`, which drives the platform linker)

// The generated program entry (crates/lagom_codegen): `() -> i64`, where the return is the failed flag (all struct-returning conventions stay Cranelift-internal).
// Not declared in test builds: the rt unit tests exercise the runtime surface itself, not a linked Lagom program.
#[cfg(not(test))]
extern "C" {
    fn lagom_main() -> i64;
}

/// The Rust `main` the driver's shim calls; runs program init then the user script.
/// Returns the process exit code (0 ok, 1 unhandled failure).
#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn __lagom_start() -> i32 {
    init_random();
    let failed = unsafe { lagom_main() };
    // 10.4: the program's final drop sweep. lagom_main's locals (every object the script body still held) drop as its frame unwinds, so the last-reference finalizers queue here and run now, whether the program completed or ended with an unhandled failure.
    // Deterministic cleanup is never skipped (10.4); R-20.3 keeps the bodies from failing.
    drain_deinits();
    if failed == 0 {
        0
    } else {
        rt_unhandled_failure()
    }
}

/// Generated init registers one class's finalizer body by address: the compiled `deinit <class>` function has the one-parameter user ABI, so a drained finalizer is a direct call with the receiver as its argument.
/// # Safety
/// `class_ptr/class_len` must be valid UTF-8.
#[no_mangle]
pub unsafe extern "C" fn rt_register_deinit(
    f: DeinitFn,
    class_ptr: *const u8,
    class_len: i64,
) {
    let class = read_str(class_ptr, class_len);
    let mut t = DEINIT_FNS.lock().unwrap_or_else(|e| e.into_inner());
    if !t.iter().any(|(n, _)| *n == class) {
        t.push((class, f));
    }
}

/// Run every finalizable object's `deinit <class>` body once, in creation order, the order a scope-held program releases its objects in.
/// A finalizer body's own constructions register during the sweep; those entries are discarded after, so a cleanup that allocates finalizable resources cannot recurse the drain (10.4's no-re-entrancy rule).
#[cfg(not(test))] // test builds have no `__lagom_start` caller (cfg above)
fn drain_deinits() {
    let batch: Vec<ObjectRef> =
        PENDING_DEINITS.with(|q| std::mem::take(&mut *q.borrow_mut()));
    for object in batch {
        let f = {
            let fns = DEINIT_FNS.lock().unwrap_or_else(|e| e.into_inner());
            fns.iter().find(|(n, _)| *n == object.0).map(|(_, f)| *f)
        };
        let Some(f) = f else { continue };
        let receiver = Value::Object(object);
        let (t, p) = (receiver.tag(), box_value(receiver));
        let mut out = [0i64; 3];
        unsafe { f(out.as_mut_ptr(), t, p) };
        // R-20.3: the body cannot fail; `out[2]` must be 0.
        // A nonzero flag here means the checker was bypassed.
        // Crash.
        if out[2] != 0 {
            rt_panic(
                "internal: a finalizer body failed, but finalizers cannot fail (R-20.3).",
            );
        }
    }
    // Constructions inside finalizer bodies land here; drop them (see doc).
    PENDING_DEINITS.with(|q| q.borrow_mut().clear());
}

#[cfg(test)]
mod rt_extra_tests_a {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn num(n: i64) -> Value {
        Value::Number(n)
    }
    fn dec(d: f64) -> Value {
        Value::Decimal(d)
    }
    fn txt(s: &str) -> Value {
        Value::Text(Rc::new(s.to_string()))
    }
    fn boolv(b: bool) -> Value {
        Value::Boolean(b)
    }
    fn list(vs: Vec<Value>) -> Value {
        Value::List(Rc::new(vs))
    }
    fn map(vs: Vec<(Value, Value)>) -> Value {
        Value::Map(Rc::new(vs))
    }
    fn out_val(out: &[i64; 3]) -> Value {
        unsafe { unbox(out[0], out[1]) }
    }

    #[test]
    fn tag_constants_are_unique_and_every_variant_has_a_tag() {
        let constants = [
            Value::TAG_NUMBER,
            Value::TAG_DECIMAL,
            Value::TAG_TEXT,
            Value::TAG_BOOLEAN,
            Value::TAG_NOTHING,
            Value::TAG_LIST,
            Value::TAG_MAP,
            Value::TAG_PAIR,
            Value::TAG_STRUCT,
            Value::TAG_FAILED,
            Value::TAG_OBJECT,
        ];
        for i in 0..constants.len() {
            for j in (i + 1)..constants.len() {
                assert_ne!(constants[i], constants[j], "tags must be distinct");
            }
        }
        assert_eq!(Value::TAG_NUMBER, 0);
        assert_eq!(Value::TAG_DECIMAL, 1);
        assert_eq!(Value::TAG_TEXT, 2);
        assert_eq!(Value::TAG_BOOLEAN, 3);
        assert_eq!(Value::TAG_NOTHING, 4);
        assert_eq!(Value::TAG_LIST, 5);
        assert_eq!(Value::TAG_MAP, 6);
        assert_eq!(Value::TAG_PAIR, 7);
        assert_eq!(Value::TAG_STRUCT, 8);
        assert_eq!(Value::TAG_FAILED, 9);
        assert_eq!(Value::TAG_OBJECT, 10);
        assert_eq!(num(1).tag(), Value::TAG_NUMBER);
        assert_eq!(dec(1.5).tag(), Value::TAG_DECIMAL);
        assert_eq!(txt("x").tag(), Value::TAG_TEXT);
        assert_eq!(boolv(true).tag(), Value::TAG_BOOLEAN);
        assert_eq!(Value::Nothing.tag(), Value::TAG_NOTHING);
        assert_eq!(list(vec![]).tag(), Value::TAG_LIST);
        assert_eq!(map(vec![]).tag(), Value::TAG_MAP);
        assert_eq!(Value::Pair(Box::new(num(1)), Box::new(num(2))).tag(), Value::TAG_PAIR);
        let s = Value::Struct(Rc::new(("p".into(), vec![])));
        assert_eq!(s.tag(), Value::TAG_STRUCT);
        // Objects and closures travel as boxed heap values and currently share the boxed-clone tag.
        let o = Value::Object(Rc::new(("b".into(), RefCell::new(vec![]))));
        assert_eq!(o.tag(), Value::TAG_STRUCT);
        let c = Value::Closure(Rc::new(("%f".into(), vec![])));
        assert_eq!(c.tag(), Value::TAG_STRUCT);
    }

    #[test]
    fn write_out_and_unbox_roundtrip_every_variant() {
        let values = vec![
            num(-42),
            dec(2.5),
            txt("hello"),
            boolv(true),
            boolv(false),
            Value::Nothing,
            list(vec![num(1), txt("a")]),
            map(vec![(txt("k"), num(1))]),
            Value::Pair(Box::new(num(3)), Box::new(txt("x"))),
            Value::Struct(Rc::new(("point".into(), vec![num(1), num(2)]))),
            Value::Object(Rc::new(("box".into(), RefCell::new(vec![num(7)])))),
            Value::Closure(Rc::new(("%f".into(), vec![num(1)]))),
        ];
        for v in values {
            let mut out = [0i64; 3];
            write_out(out.as_mut_ptr(), &v);
            assert_eq!(out[0], v.tag(), "tag for {}", format_value(&v));
            let back = out_val(&out);
            assert!(values_equal(&v, &back), "roundtrip {}", format_value(&v));
            assert_eq!(format_value(&v), format_value(&back));
        }
    }

    #[test]
    fn encode_pair_roundtrip_and_scalar_payloads() {
        let (t, p) = encode_pair(&num(42));
        assert_eq!((t, p), (Value::TAG_NUMBER, 42));
        let (t, p) = encode_pair(&dec(-1.5));
        assert_eq!(t, Value::TAG_DECIMAL);
        assert_eq!(f64::from_bits(p as u64), -1.5);
        let (t, p) = encode_pair(&boolv(true));
        assert_eq!((t, p), (Value::TAG_BOOLEAN, 1));
        let (t, p) = encode_pair(&boolv(false));
        assert_eq!((t, p), (Value::TAG_BOOLEAN, 0));
        let (t, p) = encode_pair(&Value::Nothing);
        assert_eq!((t, p), (Value::TAG_NOTHING, 0));
        let cases = vec![
            num(7),
            dec(0.25),
            txt("text"),
            boolv(true),
            Value::Nothing,
            list(vec![num(1)]),
            map(vec![(txt("a"), num(1))]),
            Value::Pair(Box::new(num(1)), Box::new(num(2))),
            Value::Struct(Rc::new(("p".into(), vec![]))),
            Value::Object(Rc::new(("o".into(), RefCell::new(vec![])))),
            Value::Closure(Rc::new(("%f".into(), vec![]))),
        ];
        for v in cases {
            let (t, p) = encode_pair(&v);
            let back = unsafe { unbox(t, p) };
            assert!(values_equal(&v, &back), "encode_pair roundtrip {}", format_value(&v));
        }
    }

    #[test]
    fn format_value_covers_every_variant() {
        assert_eq!(format_value(&num(-5)), "-5");
        assert_eq!(format_value(&dec(2.5)), "2.5");
        assert_eq!(format_value(&dec(4.0)), "4");
        assert_eq!(format_value(&dec(f64::NAN)), "not a number");
        assert_eq!(format_value(&dec(f64::INFINITY)), "infinity");
        assert_eq!(format_value(&dec(f64::NEG_INFINITY)), "-infinity");
        assert_eq!(format_value(&txt("hi")), "hi");
        assert_eq!(format_value(&boolv(true)), "true");
        assert_eq!(format_value(&boolv(false)), "false");
        assert_eq!(format_value(&Value::Nothing), "nothing");
        assert_eq!(
            format_value(&list(vec![num(1), txt("a"), boolv(true)])),
            "[1, a, true]"
        );
        assert_eq!(
            format_value(&map(vec![(txt("a"), num(1)), (txt("b"), Value::Nothing)])),
            "{a: 1, b: nothing}"
        );
        assert_eq!(
            format_value(&Value::Pair(Box::new(num(3)), Box::new(txt("x")))),
            "(3, x)"
        );
        assert_eq!(
            format_value(&Value::Struct(Rc::new(("point".into(), vec![num(1), num(2)])))),
            "point(1, 2)"
        );
        assert_eq!(
            format_value(&Value::Object(Rc::new(("counter".into(), RefCell::new(vec![num(5)]))))),
            "a counter(5)"
        );
        assert_eq!(
            format_value(&Value::Object(Rc::new((
                "channel".into(),
                RefCell::new(vec![num(1), txt("two")])
            )))),
            "a channel holding [1, two]"
        );
        assert_eq!(format_value(&Value::Closure(Rc::new(("%f".into(), vec![])))), "a function");
    }

    #[test]
    fn format_decimal_handles_specials_and_regular_values() {
        assert_eq!(format_decimal(1.5), "1.5");
        assert_eq!(format_decimal(-2.25), "-2.25");
        assert_eq!(format_decimal(0.0), "0");
        assert_eq!(format_decimal(f64::NAN), "not a number");
        assert_eq!(format_decimal(f64::INFINITY), "infinity");
        assert_eq!(format_decimal(f64::NEG_INFINITY), "-infinity");
    }

    #[test]
    fn values_equal_covers_scalars_and_cross_type_false() {
        assert!(values_equal(&num(2), &num(2)));
        assert!(!values_equal(&num(2), &num(3)));
        assert!(values_equal(&num(2), &dec(2.0)));
        assert!(values_equal(&dec(2.0), &num(2)));
        assert!(!values_equal(&num(2), &dec(2.5)));
        assert!(values_equal(&dec(2.5), &dec(2.5)));
        assert!(!values_equal(&dec(2.5), &dec(2.6)));
        assert!(values_equal(&txt("a"), &txt("a")));
        assert!(!values_equal(&txt("a"), &txt("b")));
        assert!(values_equal(&boolv(true), &boolv(true)));
        assert!(!values_equal(&boolv(true), &boolv(false)));
        assert!(values_equal(&Value::Nothing, &Value::Nothing));
        assert!(!values_equal(&Value::Nothing, &num(0)));
        assert!(!values_equal(&num(1), &txt("1")));
        assert!(!values_equal(&list(vec![]), &map(vec![])));
        assert!(!values_equal(&txt("x"), &boolv(true)));
    }

    #[test]
    fn values_equal_covers_collections_and_structs() {
        assert!(values_equal(
            &list(vec![num(1), txt("x")]),
            &list(vec![num(1), txt("x")])
        ));
        assert!(!values_equal(&list(vec![num(1)]), &list(vec![num(1), num(2)])));
        assert!(!values_equal(&list(vec![num(1)]), &list(vec![num(2)])));
        let m1 = map(vec![(txt("a"), num(1)), (txt("b"), num(2))]);
        let m2 = map(vec![(txt("b"), num(2)), (txt("a"), num(1))]);
        let m3 = map(vec![(txt("a"), num(1))]);
        let m4 = map(vec![(txt("a"), num(9)), (txt("b"), num(2))]);
        let m5 = map(vec![(txt("a"), num(1)), (txt("c"), num(2))]);
        assert!(values_equal(&m1, &m2), "map equality is order-insensitive");
        assert!(!values_equal(&m1, &m3), "different lengths");
        assert!(!values_equal(&m1, &m4), "different values");
        assert!(!values_equal(&m1, &m5), "different keys");
        let p1 = Value::Pair(Box::new(num(1)), Box::new(txt("x")));
        let p2 = Value::Pair(Box::new(num(1)), Box::new(txt("x")));
        let p3 = Value::Pair(Box::new(num(2)), Box::new(txt("x")));
        let p4 = Value::Pair(Box::new(num(1)), Box::new(txt("y")));
        assert!(values_equal(&p1, &p2));
        assert!(!values_equal(&p1, &p3));
        assert!(!values_equal(&p1, &p4));
        let s = |name: &str, fields: Vec<Value>| Value::Struct(Rc::new((name.into(), fields)));
        assert!(values_equal(&s("p", vec![num(1)]), &s("p", vec![num(1)])));
        assert!(!values_equal(&s("p", vec![num(1)]), &s("q", vec![num(1)])));
        assert!(!values_equal(&s("p", vec![num(1)]), &s("p", vec![num(2)])));
        assert!(!values_equal(&s("p", vec![num(1)]), &s("p", vec![num(1), num(2)])));
    }

    #[test]
    fn values_equal_object_identity_and_closure_name() {
        let storage = Rc::new(("b".into(), RefCell::new(vec![num(1)])));
        let other = Rc::new(("b".into(), RefCell::new(vec![num(1)])));
        let o1 = Value::Object(storage.clone());
        let o2 = Value::Object(storage.clone());
        let o3 = Value::Object(other);
        assert!(values_equal(&o1, &o2), "same identity");
        assert!(!values_equal(&o1, &o3), "distinct objects with equal fields");
        let c1 = Value::Closure(Rc::new(("%f".into(), vec![num(1)])));
        let c2 = Value::Closure(Rc::new(("%f".into(), vec![num(2)])));
        let c3 = Value::Closure(Rc::new(("%g".into(), vec![num(1)])));
        assert!(values_equal(&c1, &c2), "closure equality compares the function name");
        assert!(!values_equal(&c1, &c3));
    }

    #[test]
    fn deep_clone_copies_containers_shares_text_and_objects() {
        let t = txt("shared");
        let t_clone = deep_clone(&t);
        let (Value::Text(a), Value::Text(b)) = (&t, &t_clone) else { panic!() };
        assert!(Rc::ptr_eq(a, b), "text shares its Rc");

        let inner = Rc::new(vec![num(1)]);
        let original = Value::List(Rc::new(vec![Value::List(inner.clone()), num(2)]));
        let cloned = deep_clone(&original);
        assert!(values_equal(&original, &cloned));
        let (Value::List(orig_items), Value::List(cloned_items)) = (&original, &cloned) else { panic!() };
        assert!(!Rc::ptr_eq(orig_items, cloned_items), "list box is new");
        let (Value::List(o_inner), Value::List(c_inner)) = (&orig_items[0], &cloned_items[0]) else { panic!() };
        assert!(!Rc::ptr_eq(o_inner, c_inner), "nested list box is copied");

        let m = map(vec![(txt("k"), list(vec![num(1)]))]);
        let m2 = deep_clone(&m);
        assert!(values_equal(&m, &m2));
        let (Value::Map(a), Value::Map(b)) = (&m, &m2) else { panic!() };
        assert!(!Rc::ptr_eq(a, b), "map box is new");

        let p = Value::Pair(Box::new(list(vec![num(1)])), Box::new(num(2)));
        let p2 = deep_clone(&p);
        assert!(values_equal(&p, &p2));

        let s = Value::Struct(Rc::new(("pt".into(), vec![list(vec![num(1)])])));
        let s2 = deep_clone(&s);
        assert!(values_equal(&s, &s2));
        let (Value::Struct(a), Value::Struct(b)) = (&s, &s2) else { panic!() };
        assert!(!Rc::ptr_eq(a, b), "struct box is new");

        let obj = Rc::new(("box".into(), RefCell::new(vec![num(1)])));
        let o = Value::Object(obj.clone());
        let o2 = deep_clone(&o);
        let Value::Object(obj2) = &o2 else { panic!() };
        assert!(Rc::ptr_eq(&obj, obj2), "object handles share storage");
        assert_eq!(format_value(&o), format_value(&o2));

        let c = Value::Closure(Rc::new(("%f".into(), vec![list(vec![num(1)])])));
        let c2 = deep_clone(&c);
        assert!(values_equal(&c, &c2));
        let (Value::Closure(a), Value::Closure(b)) = (&c, &c2) else { panic!() };
        assert!(!Rc::ptr_eq(a, b));
        assert_eq!(a.0, b.0);
        assert_eq!(format_value(&c), format_value(&c2));

        // Scalars clone unchanged.
        for v in [num(1), dec(1.5), boolv(true), Value::Nothing] {
            assert!(values_equal(&v, &deep_clone(&v)));
        }
    }

    #[test]
    fn num_to_binop_maps_the_full_discriminant_order() {
        use lagom_mir::BinOp as B;
        let all = [
            B::Add,
            B::Sub,
            B::Mul,
            B::Div,
            B::DivEvenly,
            B::Rem,
            B::And,
            B::Or,
            B::Equal,
            B::NotEqual,
            B::Greater,
            B::Less,
            B::AtLeast,
            B::AtMost,
            B::Contains,
            B::Max,
            B::Min,
        ];
        for (i, expected) in all.iter().enumerate() {
            assert_eq!(num_to_binop(i as i64), Some(*expected), "index {i}");
        }
        assert_eq!(num_to_binop(-1), None);
        assert_eq!(num_to_binop(17), None);
        assert_eq!(num_to_binop(100), None);
    }
}

#[cfg(test)]
mod rt_extra_tests_b {
    use super::*;
    use lagom_mir::BinOp as B;
    use std::rc::Rc;

    fn num(n: i64) -> Value {
        Value::Number(n)
    }
    fn dec(d: f64) -> Value {
        Value::Decimal(d)
    }
    fn txt(s: &str) -> Value {
        Value::Text(Rc::new(s.to_string()))
    }
    fn boolv(b: bool) -> Value {
        Value::Boolean(b)
    }
    fn list(vs: Vec<Value>) -> Value {
        Value::List(Rc::new(vs))
    }
    fn res(op: B, l: Value, r: Value) -> Value {
        binop(op, l, r, 1).ok().expect("binop should succeed")
    }
    fn err(op: B, l: Value, r: Value) -> String {
        binop(op, l, r, 1).err().expect("binop should fail")
    }
    fn out_val(out: &[i64; 3]) -> Value {
        unsafe { unbox(out[0], out[1]) }
    }
    fn take_fail() -> String {
        let mut out = [0i64; 3];
        unsafe {
            assert_eq!(rt_take_fail(out.as_mut_ptr()), 0);
        }
        format_value(&out_val(&out))
    }

    #[test]
    fn binop_boolean_truth_tables() {
        for (l, r, and_want, or_want) in [
            (true, true, "true", "true"),
            (true, false, "false", "true"),
            (false, true, "false", "true"),
            (false, false, "false", "false"),
        ] {
            assert_eq!(format_value(&res(B::And, boolv(l), boolv(r))), and_want, "{l} and {r}");
            assert_eq!(format_value(&res(B::Or, boolv(l), boolv(r))), or_want, "{l} or {r}");
        }
        assert!(binop(B::And, num(1), boolv(true), 1).is_err());
        assert!(binop(B::Or, boolv(true), txt("x"), 1).is_err());
    }

    #[test]
    fn binop_arithmetic_number_decimal_mixes() {
        assert_eq!(format_value(&res(B::Add, num(2), num(3))), "5");
        assert_eq!(format_value(&res(B::Add, txt("a"), txt("b"))), "ab");
        assert_eq!(format_value(&res(B::Add, num(1), dec(1.5))), "2.5");
        assert_eq!(format_value(&res(B::Add, dec(1.5), num(1))), "2.5");
        assert_eq!(format_value(&res(B::Add, dec(1.5), dec(2.5))), "4");
        assert_eq!(format_value(&res(B::Sub, num(10), num(3))), "7");
        assert_eq!(format_value(&res(B::Sub, dec(2.5), num(1))), "1.5");
        assert_eq!(format_value(&res(B::Sub, num(3), dec(1.5))), "1.5");
        assert_eq!(format_value(&res(B::Sub, dec(2.5), dec(1.0))), "1.5");
        assert_eq!(format_value(&res(B::Mul, num(3), num(4))), "12");
        assert_eq!(format_value(&res(B::Mul, dec(2.5), num(2))), "5");
        assert_eq!(format_value(&res(B::Mul, num(2), dec(2.5))), "5");
        assert_eq!(format_value(&res(B::Mul, dec(2.5), dec(2.0))), "5");
        assert_eq!(format_value(&res(B::Div, num(5), num(2))), "2.5");
        assert_eq!(format_value(&res(B::Div, dec(5.0), dec(2.0))), "2.5");
        assert_eq!(format_value(&res(B::Div, num(5), dec(2.0))), "2.5");
        assert_eq!(format_value(&res(B::Div, dec(5.0), num(2))), "2.5");
        assert_eq!(format_value(&res(B::DivEvenly, num(7), num(4))), "1");
        assert_eq!(format_value(&res(B::DivEvenly, dec(7.5), num(2))), "3");
        assert_eq!(format_value(&res(B::DivEvenly, num(7), dec(2.0))), "3");
        assert_eq!(format_value(&res(B::DivEvenly, dec(7.5), dec(2.0))), "3");
        assert_eq!(format_value(&res(B::Rem, num(17), num(5))), "2");
        assert_eq!(format_value(&res(B::Rem, dec(2.5), num(2))), "0.5");
        assert_eq!(format_value(&res(B::Rem, num(5), dec(2.0))), "1");
        assert_eq!(format_value(&res(B::Rem, dec(2.5), dec(2.0))), "0.5");
        // Unsupported operand combinations produce the ordering error.
        let msg = err(B::Add, num(1), txt("x"));
        assert!(msg.contains("these two values cannot be put in order: 1 and x."), "{msg}");
        assert!(binop(B::Sub, txt("a"), txt("b"), 1).is_err());
        assert!(binop(B::Mul, boolv(true), boolv(true), 1).is_err());
    }

    #[test]
    fn binop_division_and_remainder_edges() {
        assert_eq!(err(B::Div, num(1), num(0)), "cannot divide by zero.");
        assert_eq!(err(B::DivEvenly, num(1), num(0)), "cannot divide evenly by zero.");
        assert_eq!(err(B::Rem, num(1), num(0)), "cannot take the remainder of zero.");
        // Decimal division by zero follows IEEE, not the integer trap.
        assert_eq!(format_value(&res(B::Div, dec(1.0), dec(0.0))), "infinity");
        assert_eq!(format_value(&res(B::Div, dec(-1.0), dec(0.0))), "-infinity");
        assert_eq!(format_value(&res(B::Div, dec(0.0), dec(0.0))), "not a number");
        // Euclidean division/remainder with negative operands.
        assert_eq!(format_value(&res(B::DivEvenly, num(17), num(4))), "4");
        assert_eq!(format_value(&res(B::DivEvenly, num(-17), num(4))), "-5");
        assert_eq!(format_value(&res(B::DivEvenly, num(7), num(-2))), "-3");
        assert_eq!(format_value(&res(B::Rem, num(-17), num(4))), "3");
        assert_eq!(format_value(&res(B::Rem, num(7), num(-2))), "-1");
    }

    #[test]
    fn binop_overflow_errors_for_add_sub_and_mul() {
        let overflow = "a number grew past its largest possible value (overflow).";
        assert_eq!(err(B::Add, num(i64::MAX), num(1)), overflow);
        assert_eq!(err(B::Sub, num(i64::MIN), num(1)), overflow);
        assert_eq!(err(B::Mul, num(i64::MAX), num(2)), overflow);
        assert_eq!(format_value(&res(B::Add, num(i64::MAX - 1), num(1))), i64::MAX.to_string());
        assert_eq!(format_value(&res(B::Sub, num(i64::MIN + 1), num(1))), i64::MIN.to_string());
    }

    #[test]
    fn binop_max_and_min_cover_all_number_combinations() {
        assert_eq!(format_value(&res(B::Max, num(3), num(4))), "4");
        assert_eq!(format_value(&res(B::Max, num(4), num(3))), "4");
        assert_eq!(format_value(&res(B::Max, dec(1.5), dec(2.5))), "2.5");
        assert_eq!(format_value(&res(B::Max, dec(2.5), dec(1.5))), "2.5");
        let max_mixed_1 = res(B::Max, num(3), dec(2.5));
        assert!(matches!(max_mixed_1, Value::Decimal(d) if d == 3.0));
        let max_mixed_2 = res(B::Max, num(1), dec(2.5));
        assert!(matches!(max_mixed_2, Value::Decimal(d) if d == 2.5));
        let max_mixed_3 = res(B::Max, dec(2.5), num(4));
        assert!(matches!(max_mixed_3, Value::Decimal(d) if d == 4.0));
        let max_mixed_4 = res(B::Max, dec(5.0), num(4));
        assert!(matches!(max_mixed_4, Value::Decimal(d) if d == 5.0));
        assert_eq!(format_value(&res(B::Min, num(3), num(4))), "3");
        assert_eq!(format_value(&res(B::Min, num(4), num(3))), "3");
        assert_eq!(format_value(&res(B::Min, dec(1.5), dec(2.5))), "1.5");
        assert_eq!(format_value(&res(B::Min, dec(2.5), dec(1.5))), "1.5");
        let min_mixed_1 = res(B::Min, num(2), dec(2.5));
        assert!(matches!(min_mixed_1, Value::Decimal(d) if d == 2.0));
        let min_mixed_2 = res(B::Min, num(3), dec(2.5));
        assert!(matches!(min_mixed_2, Value::Decimal(d) if d == 2.5));
        let min_mixed_3 = res(B::Min, dec(2.5), num(2));
        assert!(matches!(min_mixed_3, Value::Decimal(d) if d == 2.0));
        let min_mixed_4 = res(B::Min, dec(2.5), num(3));
        assert!(matches!(min_mixed_4, Value::Decimal(d) if d == 2.5));
        assert!(binop(B::Max, boolv(true), boolv(false), 1).is_err());
    }

    #[test]
    fn binop_comparisons_equality_fallback_and_ordering_errors() {
        assert_eq!(format_value(&res(B::Equal, num(2), num(2))), "true");
        assert_eq!(format_value(&res(B::Equal, num(2), num(3))), "false");
        assert_eq!(format_value(&res(B::NotEqual, num(2), num(3))), "true");
        assert_eq!(format_value(&res(B::NotEqual, num(2), num(2))), "false");
        assert_eq!(format_value(&res(B::Greater, num(3), num(2))), "true");
        assert_eq!(format_value(&res(B::Greater, num(2), num(2))), "false");
        assert_eq!(format_value(&res(B::Less, num(2), num(3))), "true");
        assert_eq!(format_value(&res(B::Less, num(3), num(2))), "false");
        assert_eq!(format_value(&res(B::AtLeast, num(2), num(2))), "true");
        assert_eq!(format_value(&res(B::AtLeast, num(1), num(2))), "false");
        assert_eq!(format_value(&res(B::AtMost, num(2), num(2))), "true");
        assert_eq!(format_value(&res(B::AtMost, num(3), num(2))), "false");
        assert_eq!(format_value(&res(B::Equal, num(2), dec(2.0))), "true");
        assert_eq!(format_value(&res(B::Less, num(2), dec(2.5))), "true");
        assert_eq!(format_value(&res(B::Greater, dec(2.5), num(2))), "true");
        assert_eq!(format_value(&res(B::Less, txt("a"), txt("b"))), "true");
        assert_eq!(format_value(&res(B::Greater, boolv(true), boolv(false))), "true");
        assert_eq!(format_value(&res(B::Equal, list(vec![num(1)]), list(vec![num(1)]))), "true");
        assert_eq!(format_value(&res(B::NotEqual, list(vec![num(1)]), list(vec![num(2)]))), "true");
        assert_eq!(
            format_value(&res(B::Equal, Value::Nothing, Value::Nothing)),
            "true"
        );
        assert_eq!(format_value(&res(B::NotEqual, num(1), txt("1"))), "true");
        let msg = err(B::Greater, list(vec![]), list(vec![]));
        assert!(msg.contains("these two values cannot be put in order"), "{msg}");
        assert!(binop(B::Equal, num(1), txt("1"), 1).is_ok());
    }

    #[test]
    fn compare_helper_covers_all_operators_and_types() {
        assert_eq!(compare(B::Equal, &num(2), &num(2)), Some(true));
        assert_eq!(compare(B::Equal, &num(2), &num(3)), Some(false));
        assert_eq!(compare(B::NotEqual, &num(2), &num(3)), Some(true));
        assert_eq!(compare(B::NotEqual, &num(2), &num(2)), Some(false));
        assert_eq!(compare(B::Greater, &num(3), &num(2)), Some(true));
        assert_eq!(compare(B::Greater, &num(2), &num(2)), Some(false));
        assert_eq!(compare(B::Less, &num(2), &num(3)), Some(true));
        assert_eq!(compare(B::Less, &num(3), &num(2)), Some(false));
        assert_eq!(compare(B::AtLeast, &num(2), &num(2)), Some(true));
        assert_eq!(compare(B::AtLeast, &num(1), &num(2)), Some(false));
        assert_eq!(compare(B::AtMost, &num(2), &num(2)), Some(true));
        assert_eq!(compare(B::AtMost, &num(3), &num(2)), Some(false));
        assert_eq!(compare(B::Equal, &num(2), &dec(2.0)), Some(true));
        assert_eq!(compare(B::Less, &num(2), &dec(2.5)), Some(true));
        assert_eq!(compare(B::Greater, &dec(2.5), &num(2)), Some(true));
        assert_eq!(compare(B::Equal, &dec(2.5), &dec(2.5)), Some(true));
        assert_eq!(compare(B::Less, &txt("a"), &txt("b")), Some(true));
        assert_eq!(compare(B::Greater, &boolv(true), &boolv(false)), Some(true));
        assert_eq!(compare(B::Equal, &list(vec![num(1)]), &list(vec![num(1)])), Some(true));
        assert_eq!(compare(B::NotEqual, &list(vec![num(1)]), &list(vec![num(2)])), Some(true));
        assert_eq!(compare(B::Greater, &list(vec![]), &list(vec![])), None);
        assert_eq!(compare(B::Add, &num(1), &num(2)), None);
        // NaN partial ordering returns None: ordered comparisons refuse, equality falls back to `==`.
        assert_eq!(compare(B::Greater, &dec(f64::NAN), &dec(1.0)), None);
        assert_eq!(compare(B::Less, &dec(f64::NAN), &dec(1.0)), None);
        assert_eq!(compare(B::AtLeast, &dec(f64::NAN), &dec(1.0)), None);
        assert_eq!(compare(B::Equal, &dec(f64::NAN), &dec(f64::NAN)), Some(false));
    }

    #[test]
    fn rt_binop_dispatches_every_supported_operator_index() {
        let call = |op: i64, l: &Value, r: &Value| -> Value {
            let (lt, lp) = encode_pair(l);
            let (rt_tag, rp) = encode_pair(r);
            let mut out = [0i64; 3];
            let status = unsafe { rt_binop(out.as_mut_ptr(), op, lt, lp, rt_tag, rp, 1) };
            assert_eq!(status, 0, "op index {op}");
            out_val(&out)
        };
        assert_eq!(format_value(&call(0, &num(2), &num(3))), "5");
        assert_eq!(format_value(&call(1, &num(5), &num(2))), "3");
        assert_eq!(format_value(&call(2, &num(3), &num(4))), "12");
        assert_eq!(format_value(&call(3, &num(5), &num(2))), "2.5");
        assert_eq!(format_value(&call(4, &num(7), &num(2))), "3");
        assert_eq!(format_value(&call(5, &num(7), &num(2))), "1");
        assert_eq!(format_value(&call(6, &boolv(true), &boolv(false))), "false");
        assert_eq!(format_value(&call(7, &boolv(false), &boolv(true))), "true");
        assert_eq!(format_value(&call(8, &num(2), &num(2))), "true");
        assert_eq!(format_value(&call(9, &num(2), &num(3))), "true");
        assert_eq!(format_value(&call(10, &num(3), &num(2))), "true");
        assert_eq!(format_value(&call(11, &num(2), &num(3))), "true");
        assert_eq!(format_value(&call(12, &num(2), &num(2))), "true");
        assert_eq!(format_value(&call(13, &num(3), &num(2))), "false");
        assert_eq!(format_value(&call(15, &num(3), &num(4))), "4");
        assert_eq!(format_value(&call(16, &num(3), &num(4))), "3");
    }

    #[test]
    fn rt_unop_negates_numbers_decimals_and_inverts_booleans() {
        let call = |op: i64, v: &Value| -> Value {
            let (t, p) = encode_pair(v);
            let mut out = [0i64; 3];
            let status = unsafe { rt_unop(out.as_mut_ptr(), op, t, p, 1) };
            assert_eq!(status, 0);
            out_val(&out)
        };
        assert_eq!(format_value(&call(0, &num(5))), "-5");
        assert_eq!(format_value(&call(0, &num(-7))), "7");
        assert_eq!(format_value(&call(0, &dec(2.5))), "-2.5");
        assert_eq!(format_value(&call(1, &boolv(true))), "false");
        assert_eq!(format_value(&call(1, &boolv(false))), "true");
    }

    #[test]
    fn rt_convert_success_and_failure_paths() {
        let call = |conv: i64, v: &Value| -> (i64, [i64; 3]) {
            let (t, p) = encode_pair(v);
            let mut out = [0i64; 3];
            let status = unsafe { rt_convert(out.as_mut_ptr(), conv, t, p) };
            (status, out)
        };
        let (status, out) = call(0, &txt(" 42 "));
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "42");
        let (status, out) = call(0, &txt("-7"));
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "-7");
        let (status, _) = call(0, &txt("3.5"));
        assert_eq!(status, 1);
        assert_eq!(
            take_fail(),
            "\"3.5\" is not a number — a number is digits, maybe starting with a minus."
        );
        let (status, _) = call(0, &num(1));
        assert_eq!(status, 1);
        assert_eq!(take_fail(), "`number from` needs text, but got 1.");
        let (status, out) = call(1, &txt(" 2.5 "));
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "2.5");
        let (status, out) = call(1, &txt("1e2"));
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "100");
        for bad in ["inf", "nan", "abc"] {
            let (status, _) = call(1, &txt(bad));
            assert_eq!(status, 1, "{bad}");
            assert_eq!(take_fail(), format!("\"{bad}\" is not a decimal."));
        }
        let (status, _) = call(1, &num(1));
        assert_eq!(status, 1);
        assert_eq!(take_fail(), "`decimal from` needs text, but got 1.");
        let (status, out) = call(2, &list(vec![num(1), num(2)]));
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "[1, 2]");
        let (status, out) = call(2, &num(12));
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "12");
        let (status, out) = call(2, &boolv(false));
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "false");
        let (status, out) = call(2, &Value::Nothing);
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "nothing");
    }
}

#[cfg(test)]
mod rt_extra_tests_c {
    use super::*;
    use std::rc::Rc;

    fn num(n: i64) -> Value {
        Value::Number(n)
    }
    fn txt(s: &str) -> Value {
        Value::Text(Rc::new(s.to_string()))
    }
    fn list(vs: Vec<Value>) -> Value {
        Value::List(Rc::new(vs))
    }
    fn map(vs: Vec<(Value, Value)>) -> Value {
        Value::Map(Rc::new(vs))
    }
    fn out_val(out: &[i64; 3]) -> Value {
        unsafe { unbox(out[0], out[1]) }
    }
    fn take_fail() -> String {
        let mut out = [0i64; 3];
        unsafe {
            assert_eq!(rt_take_fail(out.as_mut_ptr()), 0);
        }
        format_value(&out_val(&out))
    }
    unsafe fn register(name: &str, fields: &str) {
        rt_register_struct(
            name.as_bytes().as_ptr(),
            name.len() as i64,
            fields.as_bytes().as_ptr(),
            fields.len() as i64,
        );
    }

    #[test]
    fn rt_index_get_covers_lists_text_maps_and_failures() {
        let get = |base: &Value, index: &Value| -> (i64, [i64; 3]) {
            let (bt, bp) = encode_pair(base);
            let (it, ip) = encode_pair(index);
            let mut out = [0i64; 3];
            let status = unsafe { rt_index_get(out.as_mut_ptr(), bt, bp, it, ip, 1) };
            (status, out)
        };
        let (s, out) = get(&list(vec![num(10), num(20)]), &num(1));
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "20");
        let (s, out) = get(&txt("héllo"), &num(1));
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "é");
        let (s, out) = get(&txt("hello"), &num(0));
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "h");
        let m = map(vec![(txt("a"), num(1)), (txt("b"), num(2))]);
        let (s, out) = get(&m, &txt("b"));
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "2");
        let (s, out) = get(&m, &txt("missing"));
        assert_eq!(s, 0);
        assert_eq!(out[0], Value::TAG_NOTHING);
        assert_eq!(format_value(&out_val(&out)), "nothing");
        let (s, _) = get(&list(vec![num(1), num(2)]), &num(5));
        assert_eq!(s, 1);
        assert_eq!(take_fail(), "index 5 is past the end of this list (2 items).");
        let (s, _) = get(&txt("hello"), &num(9));
        assert_eq!(s, 1);
        assert_eq!(take_fail(), "index 9 is past the end of this list (5 items).");
        let (s, _) = get(&list(vec![num(1)]), &num(-1));
        assert_eq!(s, 1);
        assert_eq!(take_fail(), "a list index cannot be negative, but this is -1.");
        let (s, _) = get(&list(vec![num(1)]), &txt("x"));
        assert_eq!(s, 1);
        assert_eq!(
            take_fail(),
            "`at` reads a list, a map, or text, but [1] at x is not one."
        );
        let (s, _) = get(&num(1), &num(0));
        assert_eq!(s, 1);
        assert_eq!(
            take_fail(),
            "`at` reads a list, a map, or text, but 1 at 0 is not one."
        );
    }

    #[test]
    fn rt_map_entry_at_success_and_failures() {
        let m = map(vec![(txt("a"), num(1)), (txt("b"), num(2))]);
        let (mt, mp) = encode_pair(&m);
        let (it, ip) = encode_pair(&num(1));
        let mut out = [0i64; 3];
        let status = unsafe { rt_map_entry_at(out.as_mut_ptr(), mt, mp, it, ip, 1) };
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "(b, 2)");
        let (it, ip) = encode_pair(&num(5));
        let status = unsafe { rt_map_entry_at(out.as_mut_ptr(), mt, mp, it, ip, 1) };
        assert_eq!(status, 1);
        assert_eq!(take_fail(), "index 5 is past the end of this list (2 items).");
        let (bt, bp) = encode_pair(&num(9));
        let (it, ip) = encode_pair(&num(0));
        let status = unsafe { rt_map_entry_at(out.as_mut_ptr(), bt, bp, it, ip, 1) };
        assert_eq!(status, 1);
        assert_eq!(
            take_fail(),
            "map iteration needs a map and a position, but got 9 at 0."
        );
        let (mt, mp) = encode_pair(&m);
        let (it, ip) = encode_pair(&txt("x"));
        let status = unsafe { rt_map_entry_at(out.as_mut_ptr(), mt, mp, it, ip, 1) };
        assert_eq!(status, 1);
        assert_eq!(
            take_fail(),
            "map iteration needs a map and a position, but got {a: 1, b: 2} at x."
        );
    }

    #[test]
    fn rt_index_set_mutates_lists_and_maps_and_reports_failures() {
        let pay = box_value(Value::List(Rc::new(vec![num(1), num(2)])));
        let (it, ip) = encode_pair(&num(1));
        let (vt, vp) = encode_pair(&num(9));
        let status = unsafe { rt_index_set(Value::TAG_LIST, pay, it, ip, vt, vp, 1) };
        assert_eq!(status, 0);
        let after = unsafe { unbox(Value::TAG_LIST, pay) };
        assert_eq!(format_value(&after), "[1, 9]");

        let pay = box_value(Value::List(Rc::new(vec![num(1), num(2)])));
        let (it, ip) = encode_pair(&num(5));
        let (vt, vp) = encode_pair(&num(9));
        let status = unsafe { rt_index_set(Value::TAG_LIST, pay, it, ip, vt, vp, 1) };
        assert_eq!(status, 1);
        assert_eq!(take_fail(), "index 5 is past the end of this list (2 items).");

        let pay = box_value(Value::List(Rc::new(vec![num(1)])));
        let (it, ip) = encode_pair(&txt("x"));
        let (vt, vp) = encode_pair(&num(9));
        let status = unsafe { rt_index_set(Value::TAG_LIST, pay, it, ip, vt, vp, 1) };
        assert_eq!(status, 1);
        assert_eq!(
            take_fail(),
            "`at` assigns into a list or a map, but a list at x is not one."
        );

        let pay = box_value(Value::Map(Rc::new(vec![(txt("a"), num(1))])));
        let (kt, kp) = encode_pair(&txt("a"));
        let (vt, vp) = encode_pair(&num(9));
        let status = unsafe { rt_index_set(Value::TAG_MAP, pay, kt, kp, vt, vp, 1) };
        assert_eq!(status, 0);
        let after = unsafe { unbox(Value::TAG_MAP, pay) };
        assert_eq!(format_value(&after), "{a: 9}");

        let pay = box_value(Value::Map(Rc::new(vec![(txt("a"), num(1))])));
        let (kt, kp) = encode_pair(&txt("b"));
        let (vt, vp) = encode_pair(&num(2));
        let status = unsafe { rt_index_set(Value::TAG_MAP, pay, kt, kp, vt, vp, 1) };
        assert_eq!(status, 0);
        let after = unsafe { unbox(Value::TAG_MAP, pay) };
        assert_eq!(format_value(&after), "{a: 1, b: 2}");

        let pay = box_value(Value::Number(1));
        let (it, ip) = encode_pair(&num(0));
        let (vt, vp) = encode_pair(&num(2));
        let status = unsafe { rt_index_set(Value::TAG_NUMBER, pay, it, ip, vt, vp, 1) };
        assert_eq!(status, 1);
        assert_eq!(
            take_fail(),
            "`at` assigns into a list or a map, but this is 1."
        );
    }

    #[test]
    fn rt_field_get_and_set_on_structs_and_objects() {
        unsafe {
            register("pt_rt_c", "x\ny");
            register("box_rt_c", "name\ncount");
        }
        let name = "pt_rt_c";
        let mut obj = [0i64; 3];
        unsafe { rt_struct_new(obj.as_mut_ptr(), name.as_ptr(), name.len() as i64) };
        for (field, value) in [("x", 3), ("y", 4)] {
            let (vt, vp) = encode_pair(&num(value));
            unsafe {
                rt_struct_push(obj[1], field.as_ptr(), field.len() as i64, vt, vp)
            };
        }
        assert_eq!(format_value(&out_val(&obj)), "pt_rt_c(3, 4)");
        let mut out = [0i64; 3];
        let field = "x";
        unsafe {
            rt_field_get(out.as_mut_ptr(), obj[0], obj[1], field.as_ptr(), field.len() as i64, 1)
        };
        assert_eq!(format_value(&out_val(&out)), "3");
        let (vt, vp) = encode_pair(&num(9));
        unsafe {
            rt_field_set(obj[0], obj[1], field.as_ptr(), field.len() as i64, vt, vp, 1)
        };
        unsafe {
            rt_field_get(out.as_mut_ptr(), obj[0], obj[1], field.as_ptr(), field.len() as i64, 1)
        };
        assert_eq!(format_value(&out_val(&out)), "9");
        assert_eq!(format_value(&out_val(&obj)), "pt_rt_c(9, 4)");

        let class = "box_rt_c";
        let mut o = [0i64; 3];
        unsafe { rt_object_new(o.as_mut_ptr(), class.as_ptr(), class.len() as i64) };
        let (nt, np) = encode_pair(&txt("b"));
        unsafe { rt_object_push(o[1], std::ptr::null(), 0, nt, np) };
        let (ct, cp) = encode_pair(&num(5));
        unsafe { rt_object_push(o[1], std::ptr::null(), 0, ct, cp) };
        let alias = out_val(&o);
        assert_eq!(format_value(&alias), "a box_rt_c(b, 5)");
        let count_field = "count";
        let (vt, vp) = encode_pair(&num(8));
        unsafe {
            rt_field_set(
                o[0],
                o[1],
                count_field.as_ptr(),
                count_field.len() as i64,
                vt,
                vp,
                1,
            )
        };
        assert_eq!(format_value(&alias), "a box_rt_c(b, 8)", "object aliases share cells");
        unsafe {
            rt_field_get(
                out.as_mut_ptr(),
                o[0],
                o[1],
                count_field.as_ptr(),
                count_field.len() as i64,
                1,
            )
        };
        assert_eq!(format_value(&out_val(&out)), "8");
    }
}

#[cfg(test)]
mod rt_extra_tests_d {
    use super::*;
    use std::rc::Rc;

    fn num(n: i64) -> Value {
        Value::Number(n)
    }
    fn dec(d: f64) -> Value {
        Value::Decimal(d)
    }
    fn txt(s: &str) -> Value {
        Value::Text(Rc::new(s.to_string()))
    }
    fn boolv(b: bool) -> Value {
        Value::Boolean(b)
    }
    fn list(vs: Vec<Value>) -> Value {
        Value::List(Rc::new(vs))
    }
    fn map(vs: Vec<(Value, Value)>) -> Value {
        Value::Map(Rc::new(vs))
    }
    fn out_val(out: &[i64; 3]) -> Value {
        unsafe { unbox(out[0], out[1]) }
    }
    fn take_fail() -> String {
        let mut out = [0i64; 3];
        unsafe {
            assert_eq!(rt_take_fail(out.as_mut_ptr()), 0);
        }
        format_value(&out_val(&out))
    }

    #[test]
    fn rt_list_map_pair_constructors_push_values() {
        let mut out = [0i64; 3];
        unsafe { rt_list_new(out.as_mut_ptr()) };
        let (t, p) = encode_pair(&num(1));
        unsafe { rt_list_push(out[0], out[1], t, p) };
        let (t, p) = encode_pair(&txt("a"));
        unsafe { rt_list_push(out[0], out[1], t, p) };
        assert_eq!(format_value(&out_val(&out)), "[1, a]");

        let mut m = [0i64; 3];
        unsafe { rt_map_new(m.as_mut_ptr()) };
        let (kt, kp) = encode_pair(&txt("k"));
        let (vt, vp) = encode_pair(&num(7));
        unsafe { rt_map_push(m[0], m[1], kt, kp, vt, vp) };
        assert_eq!(format_value(&out_val(&m)), "{k: 7}");

        let mut pair = [0i64; 3];
        let (at, ap) = encode_pair(&num(3));
        let (bt, bp) = encode_pair(&txt("x"));
        unsafe { rt_pair_new(pair.as_mut_ptr(), at, ap, bt, bp) };
        assert_eq!(format_value(&out_val(&pair)), "(3, x)");
    }

    #[test]
    fn rt_builtin_queries_textops_and_mathops() {
        let mut out = [0i64; 3];
        let (t, p) = encode_pair(&list(vec![num(5), num(6)]));
        unsafe { rt_first_of(out.as_mut_ptr(), t, p, 1) };
        assert_eq!(format_value(&out_val(&out)), "5");
        let (t, p) = encode_pair(&list(vec![]));
        unsafe { rt_first_of(out.as_mut_ptr(), t, p, 1) };
        assert_eq!(format_value(&out_val(&out)), "nothing");
        let (t, p) = encode_pair(&list(vec![num(1), num(2)]));
        unsafe { rt_size_of(out.as_mut_ptr(), t, p, 1) };
        assert_eq!(format_value(&out_val(&out)), "2");
        let (t, p) = encode_pair(&map(vec![(txt("a"), num(1))]));
        unsafe { rt_size_of(out.as_mut_ptr(), t, p, 1) };
        assert_eq!(format_value(&out_val(&out)), "1");
        let (t, p) = encode_pair(&txt("héllo"));
        unsafe { rt_size_of(out.as_mut_ptr(), t, p, 1) };
        assert_eq!(format_value(&out_val(&out)), "5");
        let (t, p) = encode_pair(&list(vec![txt("a"), txt("b")]));
        unsafe { rt_join(out.as_mut_ptr(), t, p, 1) };
        assert_eq!(format_value(&out_val(&out)), "ab");
        let (t, p) = encode_pair(&list(vec![num(1), num(2)]));
        unsafe { rt_join(out.as_mut_ptr(), t, p, 1) };
        assert_eq!(format_value(&out_val(&out)), "12");
        for (op, input, want) in [
            (0, "é", "É"),
            (1, "Ä", "ä"),
            (2, "  hi  ", "hi"),
        ] {
            let (t, p) = encode_pair(&txt(input));
            let mut o = [0i64; 3];
            unsafe { rt_textop(o.as_mut_ptr(), op, t, p, 1) };
            assert_eq!(format_value(&out_val(&o)), want);
        }
        for (op, input, want) in [
            (0, num(81), "9"),
            (0, dec(2.25), "1.5"),
            (1, dec(2.9), "2"),
            (1, dec(-2.1), "-3"),
            (1, num(7), "7"),
        ] {
            let (t, p) = encode_pair(&input);
            let mut o = [0i64; 3];
            unsafe { rt_mathop(o.as_mut_ptr(), op, t, p, 1) };
            assert_eq!(format_value(&out_val(&o)), want);
        }
    }

    #[test]
    fn rt_split_and_sort_lists() {
        let mut out = [0i64; 3];
        let (tt, tp) = encode_pair(&txt("a,b,c"));
        let (st, sp) = encode_pair(&txt(","));
        unsafe { rt_split_text(out.as_mut_ptr(), tt, tp, st, sp, 1) };
        assert_eq!(format_value(&out_val(&out)), "[a, b, c]");

        let original = list(vec![num(3), num(1), num(2)]);
        let (lt, lp) = encode_pair(&original);
        let status = unsafe { rt_sort_list(out.as_mut_ptr(), lt, lp, 1) };
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "[1, 2, 3]");
        assert_eq!(format_value(&original), "[3, 1, 2]", "sort returns a copy");

        let mixed = list(vec![txt("b"), num(2), boolv(true), num(1), boolv(false), txt("a")]);
        let (mt, mp) = encode_pair(&mixed);
        let status = unsafe { rt_sort_list(out.as_mut_ptr(), mt, mp, 1) };
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "[false, true, 1, 2, a, b]");
    }

    #[test]
    fn rt_format_builder_and_branch_check() {
        let mut out = [0i64; 3];
        unsafe { rt_format_new(out.as_mut_ptr()) };
        let lit = "Hello ";
        unsafe { rt_format_push_lit(out[0], out[1], lit.as_ptr(), lit.len() as i64) };
        let (vt, vp) = encode_pair(&num(42));
        unsafe { rt_format_push_val(out[0], out[1], vt, vp) };
        let lit2 = "!";
        unsafe { rt_format_push_lit(out[0], out[1], lit2.as_ptr(), lit2.len() as i64) };
        assert_eq!(format_value(&out_val(&out)), "Hello 42!");
        assert_eq!(unsafe { rt_branch_check(Value::TAG_BOOLEAN, 1) }, 1);
        assert_eq!(unsafe { rt_branch_check(Value::TAG_BOOLEAN, 0) }, 0);
    }

    #[test]
    fn rt_channels_send_receive_order_and_empty_failure() {
        let mut ch = [0i64; 3];
        rt_new_channel(ch.as_mut_ptr());
        assert_eq!(format_value(&out_val(&ch)), "a channel holding []");
        let (vt, vp) = encode_pair(&num(10));
        unsafe { rt_send_channel(ch[0], ch[1], vt, vp, 1) };
        let (vt, vp) = encode_pair(&txt("x"));
        unsafe { rt_send_channel(ch[0], ch[1], vt, vp, 1) };
        assert_eq!(format_value(&out_val(&ch)), "a channel holding [10, x]");
        let mut got = [0i64; 3];
        let status = unsafe { rt_receive_channel(got.as_mut_ptr(), ch[0], ch[1], 1) };
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&got)), "10");
        let status = unsafe { rt_receive_channel(got.as_mut_ptr(), ch[0], ch[1], 1) };
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&got)), "x");
        let status = unsafe { rt_receive_channel(got.as_mut_ptr(), ch[0], ch[1], 1) };
        assert_eq!(status, 1);
        assert_eq!(take_fail(), "receive from an empty channel");
    }

    #[test]
    fn rt_random_bounds_and_rng_determinism() {
        let draw = |lo: i64, hi: i64| -> i64 {
            let (lt, lp) = encode_pair(&num(lo));
            let (ht, hp) = encode_pair(&num(hi));
            let mut out = [0i64; 3];
            let status = unsafe { rt_random(out.as_mut_ptr(), lt, lp, ht, hp, 1) };
            assert_eq!(status, 0);
            match out_val(&out) {
                Value::Number(n) => n,
                other => panic!("expected number, got {}", format_value(&other)),
            }
        };
        assert_eq!(draw(5, 5), 5);
        assert_eq!(draw(-3, -3), -3);
        for _ in 0..50 {
            let n = draw(1, 6);
            assert!((1..=6).contains(&n), "roll {n} out of range");
        }
        RNG.with(|r| *r.borrow_mut() = 7);
        let a1 = next_random();
        let a2 = next_random();
        RNG.with(|r| *r.borrow_mut() = 7);
        assert_eq!(next_random(), a1, "same seed replays");
        assert_eq!(next_random(), a2);
        assert_ne!(a1, a2, "the sequence advances");
        RNG.with(|r| *r.borrow_mut() = 9);
        assert_ne!(next_random(), a1, "different seeds differ");
        RNG.with(|r| *r.borrow_mut() = 0x2545_F491_4F6C_DD1D);
    }
}

#[cfg(test)]
mod rt_extra_tests_e {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn num(n: i64) -> Value {
        Value::Number(n)
    }
    fn dec(d: f64) -> Value {
        Value::Decimal(d)
    }
    fn txt(s: &str) -> Value {
        Value::Text(Rc::new(s.to_string()))
    }
    fn boolv(b: bool) -> Value {
        Value::Boolean(b)
    }
    fn list(vs: Vec<Value>) -> Value {
        Value::List(Rc::new(vs))
    }
    fn map(vs: Vec<(Value, Value)>) -> Value {
        Value::Map(Rc::new(vs))
    }
    fn out_val(out: &[i64; 3]) -> Value {
        unsafe { unbox(out[0], out[1]) }
    }
    fn take_fail() -> String {
        let mut out = [0i64; 3];
        unsafe {
            assert_eq!(rt_take_fail(out.as_mut_ptr()), 0);
        }
        format_value(&out_val(&out))
    }
    fn parse_json(text: &str) -> Result<Value, String> {
        let chars: Vec<char> = text.chars().collect();
        let mut pos = 0usize;
        json_value(&chars, &mut pos)
    }

    #[test]
    fn rt_json_format_value_and_string_literal() {
        assert_eq!(json_format_value(&num(-3)), "-3");
        assert_eq!(json_format_value(&dec(2.5)), "2.5");
        assert_eq!(json_format_value(&boolv(true)), "true");
        assert_eq!(json_format_value(&boolv(false)), "false");
        assert_eq!(json_format_value(&Value::Nothing), "null");
        assert_eq!(json_format_value(&txt("a\"b\n")), "\"a\\\"b\\n\"");
        assert_eq!(
            json_format_value(&list(vec![num(1), Value::Nothing])),
            "[1, null]"
        );
        assert_eq!(
            json_format_value(&map(vec![(txt("a"), num(1)), (txt("b"), boolv(true))])),
            "{\"a\": 1, \"b\": true}"
        );
        assert_eq!(
            json_format_value(&Value::Pair(Box::new(num(1)), Box::new(num(2)))),
            "[1, 2]"
        );
        assert_eq!(
            json_format_value(&Value::Struct(Rc::new(("p".into(), vec![num(1), num(2)])))),
            "{\"p\": 1, \"p\": 2}"
        );
        let o = Value::Object(Rc::new(("o".into(), RefCell::new(vec![num(1)]))));
        assert_eq!(json_format_value(&o), "null");
        let c = Value::Closure(Rc::new(("%f".into(), vec![])));
        assert_eq!(json_format_value(&c), "null");
        assert_eq!(json_string_lit(""), "\"\"");
        assert_eq!(json_string_lit("plain"), "\"plain\"");
        assert_eq!(json_string_lit("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_string_lit("a\\b"), "\"a\\\\b\"");
        assert_eq!(json_string_lit("a\nb\rc\td"), "\"a\\nb\\rc\\td\"");
        assert_eq!(json_string_lit("\u{1}"), "\"\\u0001\"");
        assert_eq!(json_string_lit("é"), "\"é\"");
        // rt_json_format wraps the formatted value as text.
        let (vt, vp) = encode_pair(&map(vec![(txt("k"), num(7))]));
        let mut out = [0i64; 3];
        unsafe { rt_json_format(out.as_mut_ptr(), vt, vp) };
        assert_eq!(format_value(&out_val(&out)), "{\"k\": 7}");
    }

    #[test]
    fn json_value_parser_accepts_every_json_form() {
        assert_eq!(format_value(&parse_json("null").unwrap()), "nothing");
        assert_eq!(format_value(&parse_json("true").unwrap()), "true");
        assert_eq!(format_value(&parse_json("false").unwrap()), "false");
        assert_eq!(format_value(&parse_json(" 12 ").unwrap()), "12");
        assert_eq!(format_value(&parse_json("-12").unwrap()), "-12");
        assert_eq!(format_value(&parse_json("3.5").unwrap()), "3.5");
        assert_eq!(format_value(&parse_json("1e2").unwrap()), "100");
        assert_eq!(format_value(&parse_json("1E-2").unwrap()), "0.01");
        assert_eq!(format_value(&parse_json("\"a\\nb\"").unwrap()), "a\nb");
        assert_eq!(
            format_value(&parse_json("\"\\\"\\\\\\/\\t\\r\\u0041\"").unwrap()),
            "\"\\/\t\rA"
        );
        assert_eq!(format_value(&parse_json("{}").unwrap()), "{}");
        assert_eq!(format_value(&parse_json("[]").unwrap()), "[]");
        assert_eq!(format_value(&parse_json("[1, 2, true]").unwrap()), "[1, 2, true]");
        assert_eq!(
            format_value(&parse_json(" { \"a\" : [1, {\"b\": null}] } ").unwrap()),
            "{a: [1, {b: nothing}]}"
        );
        assert_eq!(
            format_value(&parse_json("\"\\u00e9\"").unwrap()),
            "é",
            "unicode escape"
        );
        let chars: Vec<char> = "  x".chars().collect();
        let mut pos = 0usize;
        json_skip_ws(&chars, &mut pos);
        assert_eq!(pos, 2);
        let chars: Vec<char> = "true".chars().collect();
        let mut pos = 0usize;
        assert!(json_expect(&chars, &mut pos, "true").is_ok());
        assert_eq!(pos, 4);
        let chars: Vec<char> = "trve".chars().collect();
        let mut pos = 0usize;
        assert_eq!(
            json_expect(&chars, &mut pos, "true").unwrap_err(),
            "expected 'true' at character 2"
        );
        let chars: Vec<char> = "\"hi\"".chars().collect();
        let mut pos = 0usize;
        assert_eq!(json_string(&chars, &mut pos).unwrap(), "hi");
        assert_eq!(pos, 4);
    }

    #[test]
    fn json_value_parser_reports_errors() {
        let err = |text: &str| parse_json(text).err().expect("expected a JSON error");
        assert!(err("{\"a\" 1}").contains("expected ':' in the object at character"));
        assert!(err("{\"a\": 1 2}").contains("expected ',' or '}' at character"));
        assert!(err("[1 2]").contains("expected ',' or ']' at character"));
        assert!(err("{\"a\": }").contains("unexpected character at position"));
        assert!(err("{").contains("expected a string at character"));
        assert_eq!(err("\"unterminated"), "the string never closed");
        assert_eq!(err("\"\\x\""), "bad escape at character 2");
        assert!(err("\"\\uZZZZ\"").contains("bad \\u escape \"ZZZZ\""));
        assert_eq!(err("@"), "unexpected character at position 0");
        assert_eq!(err("-"), "bad number \"-\"");
        assert_eq!(err("1e"), "bad number \"1e\"");
        let chars: Vec<char> = "x".chars().collect();
        let mut pos = 0usize;
        assert_eq!(json_string(&chars, &mut pos).unwrap_err(), "expected a string at character 0");
    }

    #[test]
    fn rt_json_parse_and_format_calls() {
        let (tt, tp) = encode_pair(&txt("[1, true, null]"));
        let mut out = [0i64; 3];
        let status = unsafe { rt_json_parse(out.as_mut_ptr(), tt, tp, 1) };
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "[1, true, nothing]");

        let (tt, tp) = encode_pair(&txt("{\"a\": 1}"));
        let status = unsafe { rt_json_parse(out.as_mut_ptr(), tt, tp, 1) };
        assert_eq!(status, 0);
        assert_eq!(format_value(&out_val(&out)), "{a: 1}");

        let (tt, tp) = encode_pair(&txt("[bad]"));
        let status = unsafe { rt_json_parse(out.as_mut_ptr(), tt, tp, 1) };
        assert_eq!(status, 1);
        assert_eq!(
            take_fail(),
            "this text is not valid JSON: unexpected character at position 1"
        );

        let (tt, tp) = encode_pair(&txt("1 2"));
        let status = unsafe { rt_json_parse(out.as_mut_ptr(), tt, tp, 1) };
        assert_eq!(status, 1);
        assert_eq!(
            take_fail(),
            "this text is not valid JSON: unexpected text after the value"
        );
    }
}

#[cfg(test)]
mod rt_extra_tests_f {
    use super::*;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn num(n: i64) -> Value {
        Value::Number(n)
    }
    fn txt(s: &str) -> Value {
        Value::Text(Rc::new(s.to_string()))
    }
    fn list(vs: Vec<Value>) -> Value {
        Value::List(Rc::new(vs))
    }
    fn out_val(out: &[i64; 3]) -> Value {
        unsafe { unbox(out[0], out[1]) }
    }
    fn take_fail() -> String {
        let mut out = [0i64; 3];
        unsafe {
            assert_eq!(rt_take_fail(out.as_mut_ptr()), 0);
        }
        format_value(&out_val(&out))
    }

    #[test]
    fn rt_file_op_writes_appends_reads_sizes_and_deletes() {
        let dir = std::env::temp_dir().join(format!(
            "lagom_rt_files_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("notes.txt");
        let path_s = path.to_string_lossy().into_owned();
        let call = |op: i64, a: &Value, b: Option<&Value>| -> (i64, [i64; 3]) {
            let (at, ap) = encode_pair(a);
            let (bt, bp) = match b {
                Some(v) => encode_pair(v),
                None => (0, 0),
            };
            let mut out = [0i64; 3];
            let status = unsafe {
                rt_file_op(out.as_mut_ptr(), op, at, ap, bt, bp, b.is_some() as i64, 1)
            };
            (status, out)
        };
        let (s, out) = call(1, &txt("hello"), Some(&txt(&path_s)));
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "hello");
        let (s, out) = call(2, &txt(" world"), Some(&txt(&path_s)));
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), " world");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello world");
        let (s, out) = call(0, &txt(&path_s), None);
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "hello world");
        let (s, out) = call(4, &txt(&path_s), None);
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "true");
        let (s, out) = call(5, &txt(&path_s), None);
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "11");
        let nested = dir.join("sub").join("dir").join("file.txt");
        let nested_s = nested.to_string_lossy().into_owned();
        let (s, out) = call(1, &txt("nested"), Some(&txt(&nested_s)));
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "nested");
        let (s, out) = call(0, &txt(&nested_s), None);
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "nested");
        let (s, out) = call(3, &txt(&path_s), None);
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "true");
        let (s, out) = call(4, &txt(&path_s), None);
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "false");
        let (s, out) = call(3, &txt(&path_s), None);
        assert_eq!(s, 0);
        assert_eq!(format_value(&out_val(&out)), "true", "delete is idempotent");
        let (s, _) = call(0, &txt(&path_s), None);
        assert_eq!(s, 1);
        let msg = take_fail();
        assert!(msg.starts_with(&format!("could not open \"{path_s}\": ")), "{msg}");
        assert!(msg.ends_with('.'), "{msg}");
        let (s, _) = call(5, &txt(&path_s), None);
        assert_eq!(s, 1);
        let msg = take_fail();
        assert!(msg.starts_with(&format!("could not measure \"{path_s}\": ")), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rt_variant_tag_classifies_structs_nothing_and_plain_values() {
        let tag_of = |v: &Value| -> String {
            let (t, p) = encode_pair(v);
            let mut out = [0i64; 3];
            let status = unsafe { rt_variant_tag(out.as_mut_ptr(), t, p, 1) };
            assert_eq!(status, 0);
            format_value(&out_val(&out))
        };
        assert_eq!(tag_of(&Value::Struct(Rc::new(("circle".into(), vec![])))), "circle");
        assert_eq!(tag_of(&Value::Nothing), "nothing");
        assert_eq!(tag_of(&num(5)), "something");
        assert_eq!(tag_of(&txt("x")), "something");
        assert_eq!(tag_of(&list(vec![])), "something");
    }

    #[test]
    fn rt_cstring_and_const_text_roundtrips() {
        let text = "héllo";
        let bytes = text.as_bytes();
        let mut out = [0i64; 3];
        unsafe { rt_const_text(out.as_mut_ptr(), bytes.as_ptr(), bytes.len() as i64) };
        assert_eq!(format_value(&out_val(&out)), "héllo");

        let pay = box_value(Value::Text(Rc::new("abc".into())));
        let ptr = unsafe { rt_cstring_from_text(pay) };
        let c = unsafe { std::ffi::CStr::from_ptr(ptr as *const std::os::raw::c_char) };
        assert_eq!(c.to_str().unwrap(), "abc");
        let mut out2 = [0i64; 3];
        unsafe { rt_text_from_cstring(out2.as_mut_ptr(), ptr) };
        assert_eq!(format_value(&out_val(&out2)), "abc");
        unsafe { rt_cstring_free(ptr) };
        unsafe { rt_cstring_free(0) };

        let pay = box_value(Value::Text(Rc::new("out".into())));
        let ptr = unsafe { rt_export_cstring(pay) };
        let c = unsafe { std::ffi::CStr::from_ptr(ptr as *const std::os::raw::c_char) };
        assert_eq!(c.to_str().unwrap(), "out");
        unsafe { rt_cstring_free(ptr) };
    }

    #[test]
    fn failure_slot_roundtrip_and_dev_ring_recording() {
        FAIL_SLOT.with(|s| *s.borrow_mut() = None);
        RING.with(|r| *r.borrow_mut() = EventRing::new(256));
        DEV.with(|d| *d.borrow_mut() = false);
        let (t, p) = encode_pair(&txt("boom"));
        rt_set_fail(t, p);
        assert_eq!(take_fail(), "boom");
        assert!(RING.with(|r| r.borrow().is_empty()), "release records nothing");
        let (t, p) = encode_pair(&num(42));
        rt_set_fail(t, p);
        assert_eq!(take_fail(), "42", "non-text failures format through S-9");

        rt_set_dev(1);
        let (t, p) = encode_pair(&txt("dev boom"));
        rt_set_fail(t, p);
        let events = RING.with(|r| r.borrow().events().to_vec());
        assert_eq!(events.len(), 1, "{events:?}");
        match &events[0] {
            LomEvent::Failure { message, function, stack } => {
                assert_eq!(message, "dev boom");
                assert_eq!(function, "main");
                assert!(stack.is_empty());
            }
            other => panic!("expected a failure event, got {other:?}"),
        }
        assert_eq!(take_fail(), "dev boom", "the failure message still rides the slot");

        CALL_STACK.with(|s| {
            let mut s = s.borrow_mut();
            s.clear();
            s.push("outer".to_string());
            s.push("inner".to_string());
        });
        let (function, stack) = failure_context();
        assert_eq!(function, "inner");
        assert_eq!(stack, vec!["outer".to_string(), "inner".to_string()]);

        CALL_STACK.with(|s| s.borrow_mut().clear());
        rt_set_dev(0);
        RING.with(|r| *r.borrow_mut() = EventRing::new(256));
    }

    #[test]
    fn lom_events_record_into_ring_and_track_the_call_stack() {
        DEV.with(|d| *d.borrow_mut() = true);
        RING.with(|r| *r.borrow_mut() = EventRing::new(256));
        SOURCE.with(|s| s.borrow_mut().clear());
        ENTRY_ARGS.with(|a| a.borrow_mut().clear());
        ENTRY_FN.with(|s| s.borrow_mut().clear());
        CALL_STACK.with(|s| s.borrow_mut().clear());

        let src = "say 1\n";
        unsafe { rt_lom_set_source(src.as_ptr(), src.len() as i64) };
        assert_eq!(borrow_source(), src);
        let f = "double";
        unsafe { rt_lom_entry(f.as_ptr(), f.len() as i64) };
        let arg = "n";
        let (vt, vp) = encode_pair(&num(3));
        unsafe { rt_lom_entry_arg(arg.as_ptr(), arg.len() as i64, vt, vp) };
        rt_lom_entry_end();
        assert_eq!(CALL_STACK.with(|s| s.borrow().clone()), vec!["double".to_string()]);
        let events = RING.with(|r| r.borrow().events().to_vec());
        assert_eq!(events.len(), 1);
        match &events[0] {
            LomEvent::FunctionEntry { function, args } => {
                assert_eq!(function, "double");
                assert_eq!(args, &vec![("n".to_string(), "3".to_string())]);
            }
            other => panic!("expected entry event, got {other:?}"),
        }

        let bind = "x";
        let (vt, vp) = encode_pair(&num(5));
        unsafe { rt_lom_bind(bind.as_ptr(), bind.len() as i64, vt, vp, 42) };
        let events = RING.with(|r| r.borrow().events().to_vec());
        match events.last().unwrap() {
            LomEvent::Bind { name, value, site } => {
                assert_eq!(name, "x");
                assert_eq!(value, "5");
                assert_eq!(*site, 42);
            }
            other => panic!("expected bind event, got {other:?}"),
        }

        let (mt, mp) = encode_pair(&txt("boom"));
        rt_lom_fail(mt, mp);
        let events = RING.with(|r| r.borrow().events().to_vec());
        match events.last().unwrap() {
            LomEvent::Failure { message, function, stack } => {
                assert_eq!(message, "boom");
                assert_eq!(function, "double");
                assert_eq!(stack, &vec!["double".to_string()]);
            }
            other => panic!("expected failure event, got {other:?}"),
        }

        let (vt, vp) = encode_pair(&num(6));
        unsafe { rt_lom_exit(f.as_ptr(), f.len() as i64, vt, vp) };
        assert!(CALL_STACK.with(|s| s.borrow().is_empty()), "exit pops the frame");
        let events = RING.with(|r| r.borrow().events().to_vec());
        match events.last().unwrap() {
            LomEvent::FunctionExit { function, value } => {
                assert_eq!(function, "double");
                assert_eq!(value, "6");
            }
            other => panic!("expected exit event, got {other:?}"),
        }

        CALL_STACK.with(|s| {
            let mut s = s.borrow_mut();
            s.push("a".to_string());
            s.push("b".to_string());
        });
        rt_lom_unwind();
        assert_eq!(CALL_STACK.with(|s| s.borrow().clone()), vec!["a".to_string()]);

        // With dev off, entry probes record nothing and leave the stack untouched.
        let count = RING.with(|r| r.borrow().len());
        DEV.with(|d| *d.borrow_mut() = false);
        unsafe { rt_lom_entry(f.as_ptr(), f.len() as i64) };
        rt_lom_entry_end();
        assert_eq!(RING.with(|r| r.borrow().len()), count);
        assert_eq!(CALL_STACK.with(|s| s.borrow().clone()), vec!["a".to_string()]);

        CALL_STACK.with(|s| s.borrow_mut().clear());
        SOURCE.with(|s| s.borrow_mut().clear());
        ENTRY_ARGS.with(|a| a.borrow_mut().clear());
        ENTRY_FN.with(|s| s.borrow_mut().clear());
        RING.with(|r| *r.borrow_mut() = EventRing::new(256));
    }

    #[test]
    fn rt_register_struct_keeps_first_fields_and_field_index_finds_positions() {
        let reg = |name: &str, fields: &str| unsafe {
            rt_register_struct(
                name.as_ptr(),
                name.len() as i64,
                fields.as_ptr(),
                fields.len() as i64,
            )
        };
        reg("dup_rt_f", "a\nb");
        reg("dup_rt_f", "c\nd");
        reg("empty_rt_f", "");
        let fields = STRUCT_FIELDS.with(|t| {
            t.borrow()
                .iter()
                .find(|(n, _)| n == "dup_rt_f")
                .map(|(_, f)| f.clone())
                .expect("registered")
        });
        assert_eq!(fields, vec!["a".to_string(), "b".to_string()]);
        let count = STRUCT_FIELDS.with(|t| t.borrow().iter().filter(|(n, _)| n == "dup_rt_f").count());
        assert_eq!(count, 1, "duplicate registration is ignored");
        let empty = STRUCT_FIELDS.with(|t| {
            t.borrow()
                .iter()
                .find(|(n, _)| n == "empty_rt_f")
                .map(|(_, f)| f.clone())
                .expect("registered")
        });
        assert!(empty.is_empty());
        assert_eq!(field_index("dup_rt_f", "a", 1), 0);
        assert_eq!(field_index("dup_rt_f", "b", 1), 1);
    }

    static INIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn init_target() {
        INIT_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn rt_init_once_runs_the_initializer_only_once() {
        let f = init_target as *const () as usize as i64;
        unsafe { rt_init_once(f) };
        unsafe { rt_init_once(f) };
        assert_eq!(INIT_CALLS.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod rt_line_trim_tests {
    use super::trim_line_ending;

    fn trimmed(input: &str) -> String {
        let mut s = input.to_string();
        trim_line_ending(&mut s);
        s
    }

    #[test]
    fn strips_lf_crlf_and_standalone_cr() {
        assert_eq!(trimmed("hello\n"), "hello");
        assert_eq!(trimmed("hello\r\n"), "hello");
        assert_eq!(trimmed("hello\r"), "hello");
    }

    #[test]
    fn leaves_lines_without_a_line_ending_alone() {
        assert_eq!(trimmed("hello"), "hello");
        assert_eq!(trimmed(""), "");
        assert_eq!(trimmed("a\nb"), "a\nb");
    }

    #[test]
    fn strips_multiple_trailing_line_endings() {
        assert_eq!(trimmed("hello\n\n"), "hello");
        assert_eq!(trimmed("hello\r\n\r\n"), "hello");
        assert_eq!(trimmed("\n"), "");
        assert_eq!(trimmed("\r\n"), "");
    }
}
