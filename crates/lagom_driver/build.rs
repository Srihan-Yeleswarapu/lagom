// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Stamps the cargo profile dir name so the driver finds the matching runtime rlib.

fn main() {
    let dir = match std::env::var("PROFILE").as_deref() {
        Ok("release") => "release",
        _ => "debug",
    };
    println!("cargo:rustc-env=LAGOM_RT_PROFILE={dir}");
}
