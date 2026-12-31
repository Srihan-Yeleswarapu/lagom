// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Stamp build profile and provenance (LAGOM_BUILD_COMMIT) into the CLI version line (26.1).
//! Local builds keep the default "built from a local checkout".

fn main() {
    let display = match std::env::var("PROFILE").as_deref() {
        Ok("release") => "release",
        _ => "dev",
    };
    println!("cargo:rustc-env=LAGOM_BUILD_PROFILE={display}");

    let commit = std::env::var("LAGOM_BUILD_COMMIT").unwrap_or_default();
    println!("cargo:rustc-env=LAGOM_BUILD_COMMIT={commit}");
}
