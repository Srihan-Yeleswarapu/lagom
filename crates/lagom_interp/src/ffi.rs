// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! 17.2's C boundary, interpreted: resolve the declared library's symbol with
//! `dlopen`/`dlsym` and call it with C's scalar ABI. C calls return values
//! (R-20.4) — a missing library/symbol or an unsupported signature is a
//! Lagom failure at the call, never an implicit `can fail` capability.
//!
//! This slice covers the scalar bridge: `C number` (`long long`, i64) and
//! `C decimal` (`double`, f64), with 0–2 arguments of one kind. The pointer
//! and string types (`C pointer`, `C string`) are the next FFI slice.

use std::ffi::CString;

use lagom_mir::MirForeign;
use lagom_sema::Type;
use libc::{c_void, dlopen, dlsym, RTLD_DEFAULT, RTLD_NOW};

use crate::Value;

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

/// Call a declared C function. The sema checker has already matched the
/// signature; the remaining work is the machine bridge.
pub fn call(sig: &MirForeign, args: &[Value]) -> Result<Value, String> {
    if args.len() != sig.params.len() {
        return Err(format!(
            "`{}` takes {} value(s), but {} were passed.",
            sig.name,
            sig.params.len(),
            args.len()
        ));
    }
    let target = resolve(&sig.library, &sig.symbol)?;
    match &sig.ret {
        Type::CNumber => {
            let call = unsafe { std::mem::transmute::<*mut c_void, extern "C" fn() -> i64>(target) };
            match args {
                [] => Ok(Value::Number(call())),
                [a] => {
                    let a = number_arg(a)?;
                    let call =
                        unsafe { std::mem::transmute::<*mut c_void, extern "C" fn(i64) -> i64>(target) };
                    Ok(Value::Number(call(a)))
                }
                [a, b] => {
                    let (a, b) = (number_arg(a)?, number_arg(b)?);
                    let call = unsafe {
                        std::mem::transmute::<*mut c_void, extern "C" fn(i64, i64) -> i64>(target)
                    };
                    Ok(Value::Number(call(a, b)))
                }
                _ => Err(format!(
                    "this build supports C calls with up to two scalar arguments; `{}` has {}.",
                    sig.name,
                    args.len()
                )),
            }
        }
        Type::CDecimal => {
            let call = unsafe { std::mem::transmute::<*mut c_void, extern "C" fn() -> f64>(target) };
            match args {
                [] => Ok(Value::Decimal(call())),
                [a] => {
                    let a = decimal_arg(a)?;
                    let call =
                        unsafe { std::mem::transmute::<*mut c_void, extern "C" fn(f64) -> f64>(target) };
                    Ok(Value::Decimal(call(a)))
                }
                [a, b] => {
                    let (a, b) = (decimal_arg(a)?, decimal_arg(b)?);
                    let call = unsafe {
                        std::mem::transmute::<*mut c_void, extern "C" fn(f64, f64) -> f64>(target)
                    };
                    Ok(Value::Decimal(call(a, b)))
                }
                _ => Err(format!(
                    "this build supports C calls with up to two scalar arguments; `{}` has {}.",
                    sig.name,
                    args.len()
                )),
            }
        }
        other => Err(format!(
            "this build cannot return {} from C yet — use `C number` or `C decimal`.",
            other.display()
        )),
    }
}
