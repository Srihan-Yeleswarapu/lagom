// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! 17.2's C boundary, interpreted: resolve the declared library's symbol with
//! `dlopen`/`dlsym` and call it with C's ABI. C calls return values
//! (R-20.4) — a missing library/symbol, an unsupported signature, or an
//! interior NUL in a text argument is a Lagom failure at the call, never an
//! implicit `can fail` capability.
//!
//! This slice covers the scalar and string bridge: `C number` (`long long`,
//! i64), `C decimal` (`double`, f64), and `C string` (`const char *`, a
//! NUL-terminated copy the call may read, or a returned pointer copied into
//! Lagom text). Up to two arguments are supported; the shapes this build can
//! marshal are listed in `call` and anything else is refused by name. Raw
//! `C pointer` values and out-parameters are the next FFI slice.

use std::ffi::{CStr, CString};

use lagom_mir::MirForeign;
use lagom_sema::Type;
use libc::{c_char, c_void, dlopen, dlsym, RTLD_DEFAULT, RTLD_NOW};

use crate::Value;

/// One marshalled C argument. `Str` borrows a `CString` kept alive by the
/// caller's `keep` vector for the duration of the call.
enum Arg {
    Int(i64),
    Dec(f64),
    Str(*const c_char),
}

/// Resolve `library`'s `symbol`. The declared name is the linker name
/// (`libsqlite3`); the platform spellings and the process's own symbols are
/// tried in that order, so libc/libm resolve through libSystem and a real
/// shared library is loaded when it exists.
fn resolve(library: &str, symbol: &str) -> Result<*mut c_void, String> {
    let sym = CString::new(symbol).map_err(|_| "C symbol contains a NUL byte".to_string())?;
    let candidates = [
        library.to_string(),
        format!("{library}.dylib"),
        format!("{library}.so"),
        format!("{library}.so.0"),
        format!("lib{library}.dylib"),
        format!("lib{library}.so"),
        format!("lib{library}.so.0"),
    ];
    for name in candidates {
        let Ok(cname) = CString::new(name.clone()) else {
            continue;
        };
        let handle = unsafe { dlopen(cname.as_ptr(), RTLD_NOW) };
        if !handle.is_null() {
            let p = unsafe { dlsym(handle, sym.as_ptr()) };
            if !p.is_null() {
                return Ok(p);
            }
        }
    }
    // libc/libm live in the process image (libSystem on macOS), so
    // RTLD_DEFAULT is the honest final lookup.
    let p = unsafe { dlsym(RTLD_DEFAULT, sym.as_ptr()) };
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

/// Call a declared C function. The sema checker has already matched the
/// signature; the remaining work is the machine bridge.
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
