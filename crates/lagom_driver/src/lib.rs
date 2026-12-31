// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom driver: shared front end, native backend, interpreter backend.

mod comptime;
mod interp;
mod native;
mod pipeline;
mod repl;

pub use pipeline::{
    frontend, render_diagnostics, render_diagnostics_in, Frontend, FrontendError,
};
pub use lagom_diagnostics::Verbosity;
pub use interp::{
    call_counts, needs_input, run_fe, run_fe_profiled, run_full, run_interpreted,
    run_tests_interpreted, run_traced, run_traced_fe,
};
pub use native::{
    build_library, build_library_target, build_native, build_native_target, c_header,
    compile_object, compile_object_target, library_extension, link, link_target, CompiledObject,
    LibraryArtifact, NativeBuild,
};
pub use repl::{Session, StepOutcome};
