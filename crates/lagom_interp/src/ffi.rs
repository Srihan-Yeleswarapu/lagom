// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! 17.2's C boundary, interpreted: resolve the declared library's symbol with `dlopen`/`dlsym` and call it with C's ABI.
//! C calls return values (R-20.4).
//! A missing library or symbol, an unsupported signature, or an interior NUL in a text argument is a Lagom failure at the call, not an implicit `can fail` capability.
//!
//! This slice covers the scalar and string bridge: `C number` (`long long`, i64), `C decimal` (`double`, f64), and `C string` (`const char *`, a NUL-terminated copy the call may read, or a returned pointer copied into Lagom text).
//! Up to two arguments are supported; the shapes this build can marshal are listed in `call` and anything else is refused by name.
//! Raw `C pointer` values and out-parameters are the next FFI slice.

use std::ffi::{CStr, CString};

use lagom_mir::MirForeign;
use lagom_sema::Type;
use libc::{c_char, c_void};

#[cfg(unix)]
use libc::{dlopen, dlsym, RTLD_DEFAULT, RTLD_NOW};

#[cfg(windows)]
extern "system" {
    fn LoadLibraryA(name: *const c_char) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// The spellings a declared library name can take on this platform.
/// The declared name is the linker name (`libsqlite3`); `.dylib`/`.so` are the POSIX spellings, `.dll` the Windows one, so the same declaration loads the real library everywhere.
fn library_names(library: &str) -> Vec<String> {
    let mut names = vec![library.to_string()];
    if cfg!(windows) {
        names.push(format!("{library}.dll"));
        names.push(format!("lib{library}.dll"));
    } else {
        names.push(format!("{library}.dylib"));
        names.push(format!("{library}.so"));
        names.push(format!("{library}.so.0"));
        names.push(format!("lib{library}.dylib"));
        names.push(format!("lib{library}.so"));
        names.push(format!("lib{library}.so.0"));
    }
    names
}

#[cfg(unix)]
fn open_library(name: &CStr) -> *mut c_void {
    unsafe { dlopen(name.as_ptr(), RTLD_NOW) }
}

#[cfg(windows)]
fn open_library(name: &CStr) -> *mut c_void {
    unsafe { LoadLibraryA(name.as_ptr()) }
}

#[cfg(unix)]
fn symbol_in(handle: *mut c_void, sym: &CStr) -> *mut c_void {
    unsafe { dlsym(handle, sym.as_ptr()) }
}

#[cfg(windows)]
fn symbol_in(handle: *mut c_void, sym: &CStr) -> *mut c_void {
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { GetProcAddress(handle, sym.as_ptr()) }
}

/// The process's own symbol table.
/// This is the last lookup, where libc/libm live.
#[cfg(unix)]
fn symbol_in_process(sym: &CStr) -> *mut c_void {
    unsafe { dlsym(RTLD_DEFAULT, sym.as_ptr()) }
}

/// Windows has no `RTLD_DEFAULT`: the C runtime is a separate module, so a declaration `from the C library "libc"` resolves in the Universal CRT (`msvcrt.dll` on older installs) rather than the program image.
#[cfg(windows)]
fn symbol_in_process(sym: &CStr) -> *mut c_void {
    for name in ["ucrtbase.dll", "msvcrt.dll"] {
        let Ok(cname) = CString::new(name) else {
            continue;
        };
        let handle = unsafe { LoadLibraryA(cname.as_ptr()) };
        if !handle.is_null() {
            let p = unsafe { GetProcAddress(handle, sym.as_ptr()) };
            if !p.is_null() {
                return p;
            }
        }
    }
    std::ptr::null_mut()
}

use crate::Value;

/// One marshalled C argument.
/// `Str` borrows a `CString` kept alive by the caller's `keep` vector for the duration of the call.
enum Arg {
    Int(i64),
    Dec(f64),
    Str(*const c_char),
}

/// Resolve `library`'s `symbol`.
/// The declared name is the linker name (`libsqlite3`); the platform spellings and the process's own symbols are tried in that order, so libc/libm resolve through libSystem and a real shared library is loaded when it exists.
fn resolve(library: &str, symbol: &str) -> Result<*mut c_void, String> {
    let sym = CString::new(symbol).map_err(|_| "C symbol contains a NUL byte".to_string())?;
    for name in library_names(library) {
        let Ok(cname) = CString::new(name) else {
            continue;
        };
        let handle = open_library(&cname);
        if handle.is_null() {
            continue;
        }
        let p = symbol_in(handle, &sym);
        if !p.is_null() {
            return Ok(p);
        }
    }
    // libc/libm are part of the process's own symbol set (libSystem on macOS, the C runtime on Windows), so the process lookup is the final try.
    let p = symbol_in_process(&sym);
    if p.is_null() {
        Err(format!(
            "I could not find `{symbol}` in `{library}`. Check the C library's name and that it is installed."
        ))
    } else {
        Ok(p)
    }
}

fn number_arg(v: &Value) -> Result<i64, String> {
    match v {
        Value::Number(n) => Ok(*n),
        other => Err(format!(
            "this C function takes a `C number`, but the argument is {}.",
            other.format()
        )),
    }
}

fn decimal_arg(v: &Value) -> Result<f64, String> {
    match v {
        Value::Decimal(d) => Ok(*d),
        Value::Number(n) => Ok(*n as f64),
        other => Err(format!(
            "this C function takes a `C decimal`, but the argument is {}.",
            other.format()
        )),
    }
}

unsafe fn symbol_fn<F>(target: *mut c_void) -> F {
    std::mem::transmute_copy(&target)
}

fn string_result(sig: &MirForeign, p: *const c_char) -> Result<Value, String> {
    if p.is_null() {
        return Err(format!(
            "`{}` returned a null C string; this build cannot make a text value from it.",
            sig.name
        ));
    }
    Ok(Value::Text(
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned(),
    ))
}

/// Call a declared C function.
/// The sema checker has already matched the signature; the remaining work is the machine bridge.
pub fn call(sig: &MirForeign, vals: &[Value]) -> Result<Value, String> {
    if vals.len() != sig.params.len() {
        return Err(format!(
            "`{}` takes {} value(s), but {} were passed.",
            sig.name,
            sig.params.len(),
            vals.len()
        ));
    }
    let target = resolve(&sig.library, &sig.symbol)?;
    let mut keep: Vec<CString> = Vec::new();
    let mut args: Vec<Arg> = Vec::new();
    for (ty, v) in sig.params.iter().zip(vals) {
        match ty {
            Type::CNumber => args.push(Arg::Int(number_arg(v)?)),
            Type::CDecimal => args.push(Arg::Dec(decimal_arg(v)?)),
            Type::CString => match v {
                Value::Text(s) => {
                    let c = CString::new(s.as_str()).map_err(|_| {
                        format!(
                            "`{}` takes a C string, but this text contains a NUL byte.",
                            sig.name
                        )
                    })?;
                    args.push(Arg::Str(c.as_ptr()));
                    keep.push(c);
                }
                other => {
                    return Err(format!(
                        "this C function takes a `C string`, but the argument is {}.",
                        other.format()
                    ))
                }
            },
            other => {
                return Err(format!(
                    "this build cannot pass {} to C yet.",
                    other.display()
                ))
            }
        }
    }
    let int = |i: usize| -> i64 {
        match &args[i] {
            Arg::Int(n) => *n,
            _ => unreachable!("signature match guards the argument kind"),
        }
    };
    let dec = |i: usize| -> f64 {
        match &args[i] {
            Arg::Dec(d) => *d,
            _ => unreachable!("signature match guards the argument kind"),
        }
    };
    let text = |i: usize| -> *const c_char {
        match &args[i] {
            Arg::Str(s) => *s,
            _ => unreachable!("signature match guards the argument kind"),
        }
    };
    match (&sig.ret, sig.params.as_slice()) {
        (Type::CNumber, []) => {
            let f: extern "C" fn() -> i64 = unsafe { symbol_fn(target) };
            Ok(Value::Number(f()))
        }
        (Type::CNumber, [Type::CNumber]) => {
            let f: extern "C" fn(i64) -> i64 = unsafe { symbol_fn(target) };
            Ok(Value::Number(f(int(0))))
        }
        (Type::CNumber, [Type::CString]) => {
            let f: extern "C" fn(*const c_char) -> i64 = unsafe { symbol_fn(target) };
            Ok(Value::Number(f(text(0))))
        }
        (Type::CNumber, [Type::CNumber, Type::CNumber]) => {
            let f: extern "C" fn(i64, i64) -> i64 = unsafe { symbol_fn(target) };
            Ok(Value::Number(f(int(0), int(1))))
        }
        (Type::CNumber, [Type::CNumber, Type::CString]) => {
            let f: extern "C" fn(i64, *const c_char) -> i64 = unsafe { symbol_fn(target) };
            Ok(Value::Number(f(int(0), text(1))))
        }
        (Type::CNumber, [Type::CString, Type::CNumber]) => {
            let f: extern "C" fn(*const c_char, i64) -> i64 = unsafe { symbol_fn(target) };
            Ok(Value::Number(f(text(0), int(1))))
        }
        (Type::CNumber, [Type::CString, Type::CString]) => {
            let f: extern "C" fn(*const c_char, *const c_char) -> i64 =
                unsafe { symbol_fn(target) };
            Ok(Value::Number(f(text(0), text(1))))
        }
        (Type::CDecimal, []) => {
            let f: extern "C" fn() -> f64 = unsafe { symbol_fn(target) };
            Ok(Value::Decimal(f()))
        }
        (Type::CDecimal, [Type::CDecimal]) => {
            let f: extern "C" fn(f64) -> f64 = unsafe { symbol_fn(target) };
            Ok(Value::Decimal(f(dec(0))))
        }
        (Type::CDecimal, [Type::CDecimal, Type::CDecimal]) => {
            let f: extern "C" fn(f64, f64) -> f64 = unsafe { symbol_fn(target) };
            Ok(Value::Decimal(f(dec(0), dec(1))))
        }
        (Type::CString, []) => {
            let f: extern "C" fn() -> *const c_char = unsafe { symbol_fn(target) };
            string_result(sig, f())
        }
        (Type::CString, [Type::CString]) => {
            let f: extern "C" fn(*const c_char) -> *const c_char = unsafe { symbol_fn(target) };
            string_result(sig, f(text(0)))
        }
        _ => Err(format!(
            "this build supports C functions with up to two scalar or C-string arguments and a C number, C decimal, or C string result; `{}` has a different signature.",
            sig.name
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Interp, RunOutcome};
    use lagom_hir as hir;
    use lagom_parser::parse;
    use lagom_sema::check;
    use lagom_mir::MirProgram;

    fn foreign(name: &str, symbol: &str, library: &str, params: Vec<Type>, ret: Type) -> MirForeign {
        MirForeign {
            name: name.to_string(),
            symbol: symbol.to_string(),
            library: library.to_string(),
            params,
            ret,
        }
    }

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

    /// Removes a test environment variable even when a test panics.
    struct EnvGuard(&'static str);
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            std::env::remove_var(self.0);
        }
    }

    #[test]
    fn library_names_spell_the_platform_spellings_in_order() {
        let names = library_names("sqlite3");
        let expected: Vec<String> = if cfg!(windows) {
            vec![
                "sqlite3".to_string(),
                "sqlite3.dll".to_string(),
                "libsqlite3.dll".to_string(),
            ]
        } else {
            [
                "sqlite3",
                "sqlite3.dylib",
                "sqlite3.so",
                "sqlite3.so.0",
                "libsqlite3.dylib",
                "libsqlite3.so",
                "libsqlite3.so.0",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect()
        };
        assert_eq!(names, expected);
    }

    #[test]
    fn number_arg_accepts_only_numbers() {
        assert_eq!(number_arg(&Value::Number(-42)), Ok(-42));
        for bad in [
            Value::Text("nope".into()),
            Value::Decimal(1.5),
            Value::Boolean(true),
            Value::Nothing,
        ] {
            let err = number_arg(&bad).unwrap_err();
            assert!(
                err.starts_with("this C function takes a `C number`, but the argument is "),
                "{err}"
            );
            assert!(err.contains(&bad.format()), "{err}");
        }
    }

    #[test]
    fn decimal_arg_accepts_decimals_and_whole_numbers() {
        assert_eq!(decimal_arg(&Value::Decimal(1.25)), Ok(1.25));
        assert_eq!(decimal_arg(&Value::Number(3)), Ok(3.0));
        for bad in [
            Value::Text("nope".into()),
            Value::Boolean(false),
            Value::Nothing,
        ] {
            let err = decimal_arg(&bad).unwrap_err();
            assert!(
                err.starts_with("this C function takes a `C decimal`, but the argument is "),
                "{err}"
            );
            assert!(err.contains(&bad.format()), "{err}");
        }
    }

    #[test]
    fn string_result_copies_a_c_string_and_refuses_null() {
        let sig = foreign("m name", "getenv", "libc", vec![Type::CString], Type::CString);
        let text = CString::new("hello, C").unwrap();
        let copied = string_result(&sig, text.as_ptr()).unwrap();
        assert!(matches!(&copied, Value::Text(s) if s == "hello, C"), "{copied:?}");

        // Invalid UTF-8 is replaced, never rejected or left as raw bytes.
        let lossy = CString::new(vec![0xff, b'a']).unwrap();
        let copied = string_result(&sig, lossy.as_ptr()).unwrap();
        assert!(matches!(&copied, Value::Text(s) if s == "\u{fffd}a"), "{copied:?}");

        let err = string_result(&sig, std::ptr::null()).unwrap_err();
        assert_eq!(
            err,
            "`m name` returned a null C string; this build cannot make a text value from it."
        );
    }

    #[test]
    fn resolve_finds_a_libc_symbol_and_reports_a_missing_one() {
        let found = resolve("libc", "strlen").expect("strlen must resolve on every supported platform");
        assert!(!found.is_null());

        let err = resolve("lagom_missing_library_xyz", "lagom_missing_symbol_xyz").unwrap_err();
        assert_eq!(
            err,
            "I could not find `lagom_missing_symbol_xyz` in `lagom_missing_library_xyz`. Check the C library's name and that it is installed."
        );
    }

    #[test]
    fn resolve_rejects_a_nul_byte_in_the_symbol_name() {
        let err = resolve("libc", "bad\0symbol").unwrap_err();
        assert_eq!(err, "C symbol contains a NUL byte");
    }

    #[test]
    fn call_checks_the_argument_count_first() {
        let sig = foreign(
            "f",
            "lagom_missing_symbol_xyz",
            "lagom_missing_library_xyz",
            vec![Type::CNumber],
            Type::CNumber,
        );
        let err = call(&sig, &[]).unwrap_err();
        assert_eq!(err, "`f` takes 1 value(s), but 0 were passed.");
        let err = call(&sig, &[Value::Number(1), Value::Number(2)]).unwrap_err();
        assert_eq!(err, "`f` takes 1 value(s), but 2 were passed.");
    }

    #[test]
    fn call_refuses_wrong_argument_types_and_unmarshalled_text() {
        let number = foreign("c abs", "strlen", "libc", vec![Type::CNumber], Type::CNumber);
        let err = call(&number, &[Value::Text("nope".into())]).unwrap_err();
        assert_eq!(err, "this C function takes a `C number`, but the argument is nope.");

        let decimal = foreign("m floor", "strlen", "libc", vec![Type::CDecimal], Type::CDecimal);
        let err = call(&decimal, &[Value::Text("nope".into())]).unwrap_err();
        assert_eq!(err, "this C function takes a `C decimal`, but the argument is nope.");

        let text = foreign("c length", "strlen", "libc", vec![Type::CString], Type::CNumber);
        let err = call(&text, &[Value::Number(5)]).unwrap_err();
        assert_eq!(err, "this C function takes a `C string`, but the argument is 5.");
        let err = call(&text, &[Value::Text("a\0b".into())]).unwrap_err();
        assert_eq!(err, "`c length` takes a C string, but this text contains a NUL byte.");

        let unsupported = foreign("f", "strlen", "libc", vec![Type::Text], Type::CNumber);
        let err = call(&unsupported, &[Value::Text("x".into())]).unwrap_err();
        assert_eq!(err, "this build cannot pass text to C yet.");
    }

    #[test]
    fn call_refuses_a_signature_the_bridge_cannot_marshal() {
        let many = foreign(
            "many",
            "strlen",
            "libc",
            vec![Type::CNumber, Type::CNumber, Type::CNumber],
            Type::CNumber,
        );
        let err = call(&many, &[Value::Number(1), Value::Number(2), Value::Number(3)]).unwrap_err();
        assert_eq!(
            err,
            "this build supports C functions with up to two scalar or C-string arguments and a C number, C decimal, or C string result; `many` has a different signature."
        );

        let mixed = foreign("take num", "strlen", "libc", vec![Type::CNumber], Type::CDecimal);
        let err = call(&mixed, &[Value::Number(1)]).unwrap_err();
        assert!(err.contains("`take num` has a different signature"), "{err}");

        let odd_ret = foreign("odd", "strlen", "libc", vec![], Type::Text);
        let err = call(&odd_ret, &[]).unwrap_err();
        assert!(err.contains("`odd` has a different signature"), "{err}");
    }

    #[test]
    fn call_runs_number_and_string_functions_through_libc() {
        let absolute = foreign("c absolute", "llabs", "libc", vec![Type::CNumber], Type::CNumber);
        assert_eq!(call(&absolute, &[Value::Number(-7)]).unwrap().format(), "7");
        assert_eq!(call(&absolute, &[Value::Number(12)]).unwrap().format(), "12");

        let length = foreign("c length", "strlen", "libc", vec![Type::CString], Type::CNumber);
        assert_eq!(call(&length, &[Value::Text("hello".into())]).unwrap().format(), "5");
        assert_eq!(call(&length, &[Value::Text(String::new())]).unwrap().format(), "0");
        // strlen counts UTF-8 bytes, not characters.
        assert_eq!(call(&length, &[Value::Text("héllo".into())]).unwrap().format(), "6");
    }

    #[test]
    fn call_runs_decimal_functions_through_libm() {
        let floor = foreign("m floor", "floor", "libm", vec![Type::CDecimal], Type::CDecimal);
        assert_eq!(call(&floor, &[Value::Decimal(2.75)]).unwrap().format(), "2");
        assert_eq!(call(&floor, &[Value::Decimal(-2.75)]).unwrap().format(), "-3");
        // A whole-number value widens to the C decimal argument.
        assert_eq!(call(&floor, &[Value::Number(3)]).unwrap().format(), "3");

        let power = foreign(
            "m power",
            "pow",
            "libm",
            vec![Type::CDecimal, Type::CDecimal],
            Type::CDecimal,
        );
        assert_eq!(call(&power, &[Value::Decimal(2.0), Value::Decimal(3.0)]).unwrap().format(), "8");
        // pow(3, 2) is 9, so a swapped argument pair cannot pass.
        assert_eq!(call(&power, &[Value::Decimal(3.0), Value::Decimal(2.0)]).unwrap().format(), "9");
    }

    #[test]
    fn call_returns_a_c_string_from_getenv() {
        const NAME: &str = "LAGOM_FFI_TEST_GREETING";
        std::env::set_var(NAME, "hello from C");
        let _guard = EnvGuard(NAME);
        let getenv = foreign("env get", "getenv", "libc", vec![Type::CString], Type::CString);
        let value = call(&getenv, &[Value::Text(NAME.into())]).unwrap();
        assert!(matches!(&value, Value::Text(s) if s == "hello from C"), "{value:?}");

        let err = call(&getenv, &[Value::Text("LAGOM_FFI_TEST_MISSING_VAR_A9C3".into())])
            .unwrap_err();
        assert_eq!(
            err,
            "`env get` returned a null C string; this build cannot make a text value from it."
        );
    }

    #[test]
    fn the_interpreter_runs_foreign_calls_end_to_end() {
        const NAME: &str = "LAGOM_FFI_TEST_END_TO_END";
        std::env::set_var(NAME, "from the environment");
        let _guard = EnvGuard(NAME);
        let src = r#"
from the C library "libc"
    function c absolute
        is called "llabs"
        takes a C number called n
        returns a C number

    function c length
        is called "strlen"
        takes a C string called content
        returns a C number

    function env get
        is called "getenv"
        takes a C string called name
        returns a C string

from the C library "libm"
    function m floor
        is called "floor"
        takes a C decimal called x
        returns a C decimal

    function m power
        is called "pow"
        takes a C decimal called x
        takes a C decimal called y
        returns a C decimal

unsafe because calling C libraries
    say c absolute (0 minus 5)
    say c length "hello"
    say env get "LAGOM_FFI_TEST_END_TO_END"
    say m floor 2.75
    say m power 2 and 3
"#;
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        let outcome = it.run(&prog, src);
        assert_eq!(outcome, RunOutcome::Completed);
        assert_eq!(
            it.host.stdout,
            vec!["5", "5", "from the environment", "2", "8"]
        );
    }

    #[test]
    fn a_missing_c_symbol_is_a_lagom_failure_at_the_call() {
        let src = r#"
from the C library "lagom_missing_library_xyz"
    function missing
        takes a C number called n
        returns a C number

unsafe because calling a library that is not installed
    say missing 3
"#;
        let mut prog = build(src);
        let mut it = Interp::dev(&mut prog);
        let outcome = it.run(&prog, src);
        match outcome {
            RunOutcome::Failed { message, .. } => {
                assert!(
                    message.contains(
                        "I could not find `missing` in `lagom_missing_library_xyz`."
                    ),
                    "{message}"
                );
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }
}
