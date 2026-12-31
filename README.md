# Lagom

> Simple syntax, not a simple language.

Lagom (Swedish for "just enough") is a general-purpose, statically typed, natively compiled programming language designed to grow with its programmer, from a 10-year-old's first

```lagom
say "Hello, world!"
```

through

```lagom
make age equal to 15

if age is greater than 13
    say "You can join!"
```

all the way to systems programming: compilers, databases, game engines, and operating-system components, all in the same language without ever leaving it.

The surface syntax is word-based and reads like structured English, but it is a small, deterministic, formally specified grammar. There is no natural-language parsing and no AI in the compiler. Every readable spelling hides punctuation but not concepts.

## Design highlights

- One language, layered exposure: `student` → `intermediate` → `advanced` → `expert` layers over a single semantics; beginners encounter less complexity, not a less capable language.
- Immutable by default: `make x equal to 15` / `make changing x equal to 0`.
- Capability-clause functions: `takes` / `returns` / `can fail` / `can wait`. One grammar covers plain, error-returning, and async functions.
- Errors are values, not exceptions: `attempt … if it fails then …`; unhandled failure is a compile error.
- Hybrid memory model: value semantics + ARC for students, opt-in ownership/borrowing for experts, `unsafe` for raw control.
- Fast compiles and fast code: Cranelift for instant debug builds, LLVM for maximum optimization, one IR for both; performance claims are earned by benchmark, never asserted.
- Compiler as teacher: three diagnostic verbosity modes; every student-mode error explains what, where, why, how to fix, and what concept to learn.

## Documentation

| Document | Contents |
|---|---|
| [Lagom for AI assistants](docs/lagom-for-ai.md) | A compact guide to send to an AI chat, so it can write and fix Lagom code without other context |
| [00: Architecture & Design Proposal](docs/00-architecture.md) | The complete proposal: vision, principles, feature matrix, full syntax draft, type system, memory, OOP, generics, errors, concurrency, async, metaprogramming, FFI, unsafe, stdlib, packages, compiler/IR/backends, tooling, education, security, self-hosting, language comparison, risks, MVP, and the decision log |
| [01: Philosophy](docs/01-philosophy.md) | Phase 1 spec (stub) |
| [02: Syntax](docs/02-syntax.md) | Phase 2 spec (stub) |
| [03: Semantics](docs/03-semantics.md) | Phase 3 spec (stub) |
| [04: Types](docs/04-types.md) | Phase 4 spec (stub) |
| [05: Memory](docs/05-memory.md) | Phase 5 spec plus the M4 R-7 borrow-escape investigation record |
| [06: Concurrency](docs/06-concurrency.md) | Phase 6 spec (stub) |
| [07: Standard library](docs/07-stdlib.md) | Phase 7 specification: implemented module surface, API rules, text/numerics, and FFI patterns |
| [08: Compiler](docs/08-compiler.md) | Phase 8 spec, M2 monomorphization decision, and M4 R-19 type-level comptime record |
| [09: Tooling](docs/09-tooling.md) | Phase 9 spec with M2–M4 implementation records (debugger, profiler, replay, playground) |
| [10: Roadmap](docs/10-roadmap.md) | Phase 10 spec: milestones M0–M6 with gates and shipped-feature ledgers |
| [11: Design review](docs/11-design-review.md) | Adversarial architecture review: 24 issue cards, stress tests, contradiction matrix, KEEP/MODIFY/INVESTIGATE/REJECT verdicts, with the approved fixes applied (grammar unified with additive-level args, method calls without dots, equality/send/locking semantics, text↔number, comptime staging, the Lagom Observability Model; decisions D-30…D-39) |
| [12: Consistency pass](docs/12-consistency-pass.md) | Post-fix re-review of the changed areas: checklist results, every applied change classified (contradiction fix / clarification / wording), zero new design decisions, architecture frozen for M0 |

## License

Lagom is open source under the [Apache License, Version 2.0](LICENSE.md).

- You may: use, copy, modify, and distribute Lagom and its tools, including in commercial products. Keep the copyright and license notices, include a copy of the license, and note any changes you made.
- Your programs are yours: `.lagom` files you write belong to you.
- The name: the license does not grant rights to the Lagom name. Factual reference with attribution is fine.

Copyright © 2026 Srihan Yeleswarapu.

Docs 01–04 and 06 are phase stubs by design: they scope what each specification must contain, bind the decisions already made in 00, and record open questions with decision dates. Docs 05 and 07–10 hold their phase scope plus the implementation records and decisions that have landed so far.

## Installing

One line. The installer picks the package for your OS and chip, verifies its checksum, unpacks it to `~/.lagom`, and puts `lagom` on your PATH. No Rust, no clone, no account.

macOS / Linux, in a Terminal:

```sh
curl -fsSL https://github.com/Srihan-Yeleswarapu/lagom/releases/latest/download/install.sh | sh
```

Windows 10/11, in PowerShell:

```powershell
irm https://github.com/Srihan-Yeleswarapu/lagom/releases/latest/download/install.ps1 | iex
```

Then open a new terminal and try:

```
lagom new hello
cd hello
lagom run
```

Flags on either installer: `--version vX.Y.Z` (`-Version` on Windows) pins a release, `--dir`/`-Dir` picks another folder, and `--uninstall`/`-Uninstall` removes it again. On macOS/Linux, you can also download `install.sh` from the [latest release](https://github.com/Srihan-Yeleswarapu/lagom/releases/latest)'s Assets and run `sh install.sh` if you would rather read it first.

| File | For |
|---|---|
| `lagom-Windows.zip` | Windows 10/11 (x64; ARM64 Windows runs it under x64 emulation) |
| `lagom-Linux.tar.gz` | Linux (x64), static binary |
| `lagom-Linux-arm64.tar.gz` | Linux on ARM64 (Raspberry Pi 4/5, Graviton, Ampere), static binary |
| `lagom-macOS.tar.gz` | macOS (Apple Silicon) |
| `lagom-macOS-x64.tar.gz` | macOS (Intel) |

Unpacking a package by hand works too: keep `lagom` next to its `lib` folder, anywhere you like. The release page spells out the manual steps (and the uninstall) for each OS.

Requirements: none for `check`, `fmt`, `play`, `test`, and `run --trace`: the interpreter needs no toolchain. The first native `lagom run`/`lagom build` rebuilds the bundled runtime once from the snapshot sources shipped in the package, which needs any Rust toolchain; after that one-time rebuild, none.

### From source (any OS)

```
cargo install --path crates/lagom_cli
```

This builds the compiler from this checkout and puts `lagom` on your PATH (removal: `cargo uninstall lagom`).

### After installing — day one

```
lagom new hello
cd hello
lagom run
```

`lagom new` writes a starter `main.lagom` that asks your name and greets you. From there:

| Command | What it does |
|---|---|
| `lagom run` | compile and run `main.lagom` (or `lagom run file.lagom`) |
| `lagom run --release` | optimized build |
| `lagom run --trace` | run on the teaching interpreter: live probes, a failure report naming the active call chain when things go wrong, and a step/value timeline of the run |
| `lagom build [file] [-o out]` | compile to a native executable; `--target <triple>` links for that target when its Rust std is installed, `--emit-object` writes the object alone, and `--library` writes a C-callable shared library plus a generated header (`export function` entry points) |
| `lagom test [file]` | run this file's `test` blocks |
| `lagom check [file]` | parse and check; show diagnostics |
| `lagom fmt [file] [--write]` | canonically format (print, or rewrite with `--write`) |
| `lagom explain <code>` | the teaching write-up for an error code |
| `lagom license` | print the license text (Apache-2.0) |
| `lagom words` | the reserved words |
| `lagom play` | the REPL: evaluate line by line; teaching mode shows each new binding with its type |
| `lagom doc [file]` | render `##` doc comments to markdown; `--check` verifies `>>>` examples |
| `lagom add <name> <path>` | vendor a package into `packages/` and record it in `Lagom.toml` |
| `lagom uninstall [--rc] [--yes]` | remove an installed copy of the compiler: plan first, delete with `--yes`; `--rc` also cleans the PATH line from shell rc files |
| `lagom profile [file]` | run with frequency-ranked call counts and slowest-first inclusive time, per-task wall-clock durations, value allocation counts by kind/function, and the compile-time breakdown |
| `lagom replay <record>` | re-run a recorded LOM trace on the interpreter and report the first divergence |
| `lagom bench [file]` | repeat a program (warmup + samples) and report median/min/max/mean/sd; native release by default, `--interpreter` for evaluator timing, `--compile` for compiler timing |
| `lagom fuzz [file]` | generate stdin cases and report the first that fails or hangs (deterministic seed, one-case replay) |
| `lagom bind <header.h>` | generate Lagom `from the C library` declarations from a C header (needs clang) |
| `lagom debug [file]` | run with line breakpoints, instruction stepping, `locals`, and `print` |
| `lagom audit [--advisories FILE]` | check advisories, git pins, and undeclared unsafe dependencies |

Everything works from any directory on a single `.lagom` file; no project manifest is needed. In a folder with a `Lagom.toml`, `run`/`build`/`test` also compile every vendored package in `packages/`, and `lagom add`/`remove` manage them.

## Uninstalling

| Installed how | Uninstall with |
|---|---|
| `install.sh` (macOS/Linux) | `sh install.sh --uninstall`, or `lagom uninstall --rc --yes` |
| `install.ps1` (Windows) | `.\install.ps1 -Uninstall`, or `lagom uninstall --yes` |
| a hand-unpacked package (any OS) | `lagom uninstall --yes` (add `--rc` on macOS/Linux to clean the PATH line); on Windows the running exe cannot delete itself, so the command removes everything else and names that one file to delete afterwards |
| `cargo install --path crates/lagom_cli` | `cargo uninstall lagom` |

Both uninstall paths are safe: they refuse folders holding `Cargo.toml` (source checkouts) and cargo build caches, and they touch nothing outside the install folder and the shell rc files. Open a new terminal afterwards.

## Browser playground

A static, client-side tutorial runs Lagom in the browser: a Web Worker loads the compiler as WebAssembly, so no code leaves the page. It runs the interpreter (not the native Cranelift backend), so programs behave as they do under `lagom run`.

Pages: `/` is the course outline, `/lesson/<id>` is a lesson (e.g. `/lesson/basics.ask`) with its examples and exercises, and `/practice` is a standalone playground. Lesson content is static JSON under `web/content/`; each lesson is one file named after its id. Progress and saved code live in this browser's `localStorage` and can be exported and imported from the outline. Clearing browser data loses them.

Prerequisites, one time:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.129   # must match crates/lagom_web/Cargo.toml
```

Build and serve:

```sh
scripts/build-web.sh                 # writes web/pkg/lagom_web.js + lagom_web_bg.wasm
node scripts/smoke-web.mjs           # optional: runs real programs through the wasm build
python3 scripts/serve-web.py 8765
```

Then open http://localhost:8765. Use `scripts/serve-web.py`, not `python3 -m http.server`: interactive `ask` needs `SharedArrayBuffer`, which needs the cross-origin isolation headers (`COOP`/`COEP`) that the script sends. The script also serves `.wasm` as `application/wasm`.

When a program reaches `ask`, it pauses and the page shows the prompt. Type an answer and press Send, or press No more input to end input (the `ask` then fails with "end of input"). Stop terminates the worker, so a runaway or paused program can be cancelled; the page then starts a fresh worker.

API. `crates/lagom_web` exports two functions, both returning JSON strings:

- `check(source)` → `{ ok, diagnostics }`. Each diagnostic has `code`, `severity`, `message`, `line`, `column`, `endLine`, `endColumn`, `rendered` (the teaching text with the source line and caret), `explanation`, `fix`, `concept`, and `notes`.
- `run(source, stdin)` → `{ status, output, message, report, diagnostics }`, where `status` is `completed`, `failed`, `panicked`, or `compile-error`. Answers come from a fixed `stdin` string, one line per `ask`. Used by the smoke test and non-interactive callers.
- `run_interactive(source)` → the same JSON. Each `ask` calls the page-provided `lagomAskLine(prompt, transcript)`, which blocks the worker until the user answers, so the program can depend on earlier answers.

This is not `compile(source) → { bytes, diagnostics }`. The module emits no bytecode or Wasm, because the native Cranelift backend can't target `wasm32-unknown-unknown`, so the browser runs the interpreter.

Ask model: pause and resume. The worker blocks on `Atomics.wait` inside `ask`. The page writes the answer into a `SharedArrayBuffer` and calls `Atomics.notify`. The interpreter is recursive, so this blocking approach avoids rewriting it as a resumable state machine. An `ask` with no answer left fails with "end of input".

Files: `crates/lagom_web` (the wasm-bindgen API), `web/src/` (the tutorial, playground, editor and progress modules), `web/content/` (course and lesson data), `web/runner.worker.js`, `web/vendor/editor.bundle.js` (CodeMirror, built with `npm run build:editor`), `scripts/build-web.sh`. Web tests: `npm run test:web`.

## Status

M4: systems depth (current). Everything from M3, plus:

- Raw memory, arenas, and atomics (9.8/18.3): `allocate`, `deallocate`, `store`, `load byte`, `reinterpret`, typed raw pointers, `within arena <name>` regions with `free all at <name>`, and atomic number/boolean cells with ordering clauses. Raw allocation, deallocation, and `free all at` accept `unsafe because …` or an owning/arena region; raw `store`/`load byte`/`reinterpret` and atomic operations require `unsafe because …`; C structures accept `unsafe because …` or `within owning`. Mismatches produce explained diagnostics E0430–E0435, and traps (stale pointers, out-of-bounds, bad sizes) behave the same on both backends.
- C structures, fixed-size types, and layout controls (17.3/18.3): `C structure` declarations with fixed-width integers, 32/64-bit decimals, `is packed to N byte(s)` and `is aligned to N bytes`; sema computes byte offsets/alignment, checks static literal ranges (E0432–E0434), and folds `size of` to the layout size. `export structure` crosses the C ABI by value: `lagom build --library` generates matching struct typedefs/prototypes in the header and marshals fields through the Rust shim (pinned by a real `cc` harness in `c_library.rs`, now 6/6, including packed/aligned layouts and C/C++ header compilation). Exported structures reject `unsigned 64 bit number` fields (E0416) and C-name collisions (E0418/E0419).
- Stdlib batteries (M4): `use text` brings `starts with`, `ends with`, and `replace`; `use csv` brings `parse csv` and `csv text from`; `use environment` brings `environment variable` and `environment variables`; `use time` brings `current time`, `monotonic time`, and `utc time from`; `use errors` brings `error from` and `annotate error`; `use testing` brings `ensure equal` and `ensure different`. Calling a module name without its `use` fails with E0353. All five batteries match on both backends and are pinned by `tests/m4_stdlib.rs` (4/4). The full surface and limits are in [doc 07](docs/07-stdlib.md).
- Tooling: `lagom profile` reports value allocations by kind and executing function (interpreter-only, 256-name budget with dropped count); `lagom run --trace --record <file>` saves a self-contained LOM JSON record and `lagom replay <file>` re-runs it with recorded stdin/seed, exiting 0 on a match and 1 on the first divergence. Records cover calls, binds, exits, failures, and task lifecycle; `tests/replay.rs` (8/8) and `tests/profile_allocs.rs` (6/6) pin both.
- Architecture and cross-compilation: RISC-V (`riscv64gc-unknown-linux-gnu` objects) is enabled in Cranelift, with a `riscv64gc-unknown-linux-musl` cross-build/run job under QEMU in `.github/workflows/release.yml`. The M4 investigations for R-7 borrow escape and R-19 type-level comptime are recorded (deferred, not adopted) in docs 05 and 08.
- The classroom pilot gate is still open: it needs real teachers and a classroom, neither available on this machine, so M4 is not complete until that pilot runs ([roadmap](docs/10-roadmap.md)).

M3: reach. Everything from M2, plus:

- C FFI, both directions (17.3): `from the C library "libc"` declares and calls a C function, validated against real libsqlite3 ([validation/ffi_sqlite.lagom](validation/ffi_sqlite.lagom)), while `export function` plus `lagom build --library` write a shared library (`.so`/`.dylib`/`.dll`) and a generated header that C and C++ can include, with `lagom_free_string` for returned strings ([validation/c_library.lagom](validation/c_library.lagom)). A real C harness links and calls the built library, including an exported function that calls back into libc. Limits: C bridge types (`C number`, `C decimal`, `C string`) plus M4's `export structure`; no C callbacks, no panic barrier, not thread-safe.
- `lagom bind <header.h>`: generates the `from the C library` declarations from a C header, so binding a library starts from its own declarations (needs clang). The output is a reviewed starting point, not a binding generator with layout guarantees.
- Owning regions (9.6): `takes an owned buffer`, `borrowed` parameters, and `within owning` regions. A move is checked, borrows never outlive their region, and the R-7 rule (borrow-returning APIs are inexpressible) is enforced rather than warned about. No NLL; the M4 R-7 investigation keeps the continuation ladder and does not adopt an escape-analysis checker (docs/05-memory.md).
- `shared` fields + `guard` (14.4): a field declared `has shared count of type number guarded by a lock` is reachable only through its own methods, where the guard is held for the whole method body. The M3 gate's server ([validation/concurrent_server.lagom](validation/concurrent_server.lagom)) accepts two simultaneous clients and tallies them through one. Structured tasks remain non-preemptive, so this proves the shared-state semantics, not parallel request handling.
- `at compile time` (D-33): a region is evaluated while the program is being built; scalars, lists, maps, and pairs are embedded as constants and the runtime only reads them ([validation/comptime.lagom](validation/comptime.lagom)). Values only; the M4 R-19 investigation keeps type-level comptime and reflection deferred (docs/08-compiler.md, D-43).
- Property testing and fuzzing: `try many random n from 1 to 100` inside `test`, with the counterexample named when a trial fails ([validation/property.lagom](validation/property.lagom)); `lagom fuzz` feeds generated stdin cases (deterministic seed, one-case replay) and reports the first that fails or hangs. Black-box sampling, not coverage-guided.
- `lagom audit` and `unsafe because`: audit checks a local advisory feed, git pins, and undeclared `unsafe` in dependency packs (the same check `lagom add` warns with); a bare `unsafe` block is refused (E0400/E0401), so every one carries the reason it exists.
- Cross-compilation matrix: `lagom build --target` emits and links for x86_64/aarch64 Linux ELF, x86_64/aarch64 macOS Mach-O, and x86_64 Windows COFF; aarch64 Windows is refused with the reason. Cross-built aarch64 and x86_64 musl executables were built and run at the M3 gate, and releases ship a native ARM64 Linux package whose binary is executed under QEMU in CI before upload.
- LOM provenance in native dev builds: a natively built dev binary carries the same failure report and step timeline as the interpreter, including function exits, task lifecycle events, and grouped failure propagation; release builds stay silent.
- Workspaces and a local registry: a root `[workspace] members` manifest shares one `Lagom.lock` and one `.lagom/`; `lagom publish` writes content-addressed packs and `lagom add <name> <version>` verifies the hash before pinning it in the lock. The hosted index, authentication, 2FA, and signed publishes remain operational work before any public registry launch. The local transport is what ships.

M2 (the baseline): intelligence and tooling. Everything from M1, plus:

- Type aliases (8.4): `a type called score is a number`. Transparent names, order-free, with cycle detection; listed with `lagom words --types`.
- Causal diagnostics: every fix comes with why it solves the problem (`This fixes it because …`), provenance labels quote where a bad value was made, and ambiguous intent says so instead of guessing. Intentionally-broken programs are regression-tested to reject misleading fixes.
- `lagom play`: the REPL: incremental evaluation on the interpreter, teaching mode showing each new binding with its type; `#replay` re-runs the accepted history deterministically.
- `lagom doc`: `##` doc comments become markdown pages; `## >>>` examples are real statements checked against `## =` expected output with `--check`.
- `lagom add`/`remove`: a package workflow, with a real package published end-to-end at M2 (10-roadmap M2 gate): dependencies are recorded in `Lagom.toml` and vendored into every build, so `lagom run`/`build`/`test` are single-binary and build offline.
    - Path source: `lagom add economics ../../economics` vendors that directory's `.lagom` files in place.
    - Git source (real publishing, real reproducibility): `lagom add cards git+https://github.com/owner/repo`, or the `owner/repo` shorthand, clones into `.lagom/cards/`, records the manifest entry, and pins the resolved commit hash in `Lagom.lock` (`cards = "git+…@<sha>"`). A build without the vendored copy refetches it and checks out the pinned hash when HEAD has moved on, so a fresh checkout reproduces the build byte-for-byte; re-adding is the upgrade story. `remove` also drops the vendored clone.
    - Registry version (M3 tooling fetches): `lagom add mathutils 0.1.0` is recorded now, and a build reports a missing pack instead of silently skipping it. `.lagom/` is machine-local (like `target/`) and must not be committed.
- `lagom profile`: exact per-function call counts from a profiled run (independent of LOM ring eviction), per-function inclusive wall-clock time from that run, per-task wall-clock durations from the interpreter's task drain, plus the compile-time breakdown. Call rows are frequency-ranked and time rows are slowest-first; both top-15 views report omitted rows. The inclusive table is not a sampling profiler and its rows are not additive across recursion.
- `lagom bench`: repeat a program with warmup and samples, then report median/min/max/mean/sample-sd. The default times whole native release process runs (startup included); `--interpreter` times the evaluator in-process; `--compile` times repeated source-through-codegen compiles (link/run excluded). Output is discarded, `ask` programs are refused in run modes, and `--seed` pins `random`. These are local measurements, not cross-language performance claims (D-8).
- `lagom debug` (M3): the teaching debugger on the interpreter: terminal line breakpoints, instruction stepping, frame locals, and breakpoint add/delete, plus `lagom debug --dap`, a stdio Debug Adapter Protocol server (breakpoints, stepping, one-frame Locals stack/scopes/variables, `evaluate`, streamed program output, terminate/disconnect) over the same evaluator. Every stop also carries the teaching pane's `what changed` summary (new bindings and changed values) in the terminal and as the adapter's `lagom/teaching` event, which the extension writes to the Lagom output channel. The adapter is tested end-to-end over real stdio, and the VS Code extension registers it as the `lagom` debugger (launch configuration defaults to the current file); native DWARF/multi-frame debugging is the post-M3 upgrade.
- Richer trace/replay: `lagom run --trace` now prints the step/value timeline of the run, including function returns with their values and task spawn/start/end/join events; repeated failure-propagation events are grouped with their count; seeded runs replay to byte-identical timelines.
- The abstraction core (M2): classes (`class` with `has` fields, `can` methods, and a constructor form), single inheritance (`extends`), interfaces (`does`, with copied defaults), constrained generics (`takes anything that does scored called thing`, where the call-site proves the constraint, 12.3), structured tasks and channels (`start a task` / `wait for all tasks` / `send x to c` / `receive from c` / `can wait`), and 11.3's iteration protocol: a class that `does iterable` and declares `can give next` returning `a <T> or nothing` is walked by `repeat for each x in obj`, the same `repeat for each` the student already writes for lists, now polling through the backend-shared 12.3 vtable. Demo: [validation/iterator.lagom](validation/iterator.lagom).
- Differential backend testing is live (the M2 gate item, 10-roadmap): `crates/lagom_driver/tests/differential.rs` runs every validation project (the four M0 programs, both M1 projects, the D-35 numeric suite, and the M2 `does iterable` walk; nine programs total) through the interpreter and the native backend in both dev and release modes, with the same scripted stdin, the same seed (`LAGOM_SEED`/`Host::with_seed`), and per-program sandboxed directories, and asserts the same ordered output and the same exit code on all three (newlines are normalized, because prompt placement is a projection detail pinned per-feature elsewhere). A backend that observes different semantics cannot pass the suite.
- Networking (M2): real sockets and HTTP over the same word surface: `open listener at 8080`, `open connection at 8080 to "localhost"`, `expect connection from my listener`, `send "GET / HTTP/1.1\n\n" over c`, `take text from c`, `close c`, `port of l`, with failure handling through the existing `attempt … if it fails then` shape, so a refused connection is reported instead of crashing. The cross-backend suite gains `net_validation.rs`: an HTTP server and client program that talk to each other as real processes/runs in all four backend pairings (native↔native, native↔interpreted, interpreted↔native, interpreted↔interpreted), with server-side readiness races absorbed by a bounded client retry in the harness, never by the programs. Demo: [validation/http_server.lagom](validation/http_server.lagom) + [validation/http_client.lagom](validation/http_client.lagom).
- Editor support (M2): a VS Code extension ships under [`editors/vscode/`](editors/vscode/), driven by the language server: `lagom lsp` is a stdio JSON-RPC server publishing the teaching diagnostics as Problems, answering hover with the inferred type of the name under the cursor (sema's span-keyed side table) and go-to-definition, the 7.0.3 headline case: a multi-word name run jumps to the `make` that bound it (`resolved_uses`), with a call→callee fallback. The extension layers on: a TextMate grammar whose phrase sets are test-pinned byte-equal to the web tokenizer's lists (extended with M2's net built-ins), the beginner snippets, layer-aware completions (the student surface only, nothing the student layer can't say), and a dependency-free JSON-RPC client that degrades to `lagom check --json` diagnostics if the server cannot start. Rename and find-references complete the 7.0.3 story: rename rewrites the callee words of a split run without touching the argument that shares it, refuses punctuation with the rule quoted, covers `set`/`increase`/`decrease` targets (the mutability path records the same edge), and jumps from declaration clicks. Sync is incremental end-to-end: the server advertises `change: 2` and applies ranged edits in batch order (one reanalysis per batch), the client sends the minimal prefix/suffix splice for each keystroke burst, and a one-range fix is test-proven to clear the published errors. Server contract end-to-end-tested over real stdio ([`crates/lagom_cli/tests/lsp_server.rs`](crates/lagom_cli/tests/lsp_server.rs)); session spot-check via `python3 scripts/lsp-smoke.py`. The debugger's doc-09 open question is closed in M3: the terminal debugger and `lagom debug --dap` share one evaluator and one `DebugHook`, so their breakpoint and stepping semantics cannot drift (implementation record in [doc 09](docs/09-tooling.md#m3-debugger-implementation-record-2026-11)). The native Wasm story is decided as D-41 in [00-architecture](docs/00-architecture.md)'s decision log: the browser surface is the interpreter shipped to wasm32 (as it has always been; see the API note above), a wasm-emitting backend is the M5+ INVESTIGATE item.
- Monomorphization decision made with a benchmark (M2 gate item, doc 08 §"The M2 decision"): generics compile to one shared body over tagged values, and the M2-datum benchmark ([`scripts/measure_monomorph.py`](scripts/measure_monomorph.py)) shows the erased shared body costs nothing the M2 surface can express: a generic identity loop runs at 24.5 ns/call vs 24.4 hand-specialized, and compile time/binary size stay flat and identical as instantiations grow (N = 16/64/240). Hand-specialization (per-instantiation cloning) is scheduled to wait for a surface that can do operator work inside generic bodies and a measured hot-loop regression above 2% (the D-35 threshold). Also recorded there is an environment finding: natively linking objects with ≥ 254 top-level functions crashes Apple's ld on the dev machine (object sizes/symbols stay linear; investigated separately).

M1 remains the baseline: kinds and `match` with patterns, the full option/result model, closures with `map`/`keep`/`combine`, files, and JSON, all verified to behave identically on the interpreter and the native Cranelift backend.

M0 details: Rust bootstrap; lexer → parser → sema → HIR → MIR → LIR → Cranelift, scoped in [00 §33](docs/00-architecture.md#33-mvp-proposal) and [doc 10](docs/10-roadmap.md).

## Reference notes

External status claims in the docs (Carbon pre-0.1, Mojo 1.0 open-sourced August 2026, Zig pre-1.0, Jai closed beta) were checked against project pages and coverage in September 2026; the Cranelift-vs-LLVM comparison cited in [00 §21.2](docs/00-architecture.md#212-backend-pairing-approved-decision) comes from the Bytecode Alliance's Wasmtime measurements and is used as context only. Lagom's own numbers must come from Lagom's own benchmarks (decision D-8).
