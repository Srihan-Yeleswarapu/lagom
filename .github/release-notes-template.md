# Lagom __VERSION__

**Install with one line.** The installer picks the package for your OS and chip, verifies its checksum, unpacks it, and puts `lagom` on your PATH — no Rust, no clone, no account. Reversing it is one flag.

**macOS / Linux** — in a Terminal:

```sh
curl -fsSL https://github.com/Srihan-Yeleswarapu/lagom/releases/latest/download/install.sh | sh
```

**Windows 10/11** — in PowerShell:

```powershell
irm https://github.com/Srihan-Yeleswarapu/lagom/releases/latest/download/install.ps1 | iex
```

Then **open a new terminal** and try:

```
lagom new hello
cd hello
lagom run
```

`lagom new` writes a starter `main.lagom` that asks your name and greets you. Nothing here needs a Rust toolchain: `check`, `fmt`, `play`, `test`, and `run --trace` run on the interpreter. The first native `lagom run` / `lagom build` rebuilds the bundled runtime once from the snapshot sources shipped in the package, which needs any Rust toolchain; after that one-time rebuild, none.

Every package below is built and machine-verified by CI before this page publishes: each one is smoke-tested from a clean unpack, the installers are played end to end as a user would (download → sha256 → unpack → day one → uninstall) on each supported OS, and the ARM64 Linux package is executed under QEMU before upload.

**New in __VERSION__ (M2 + M3 — intelligence, tooling, and reach):** everything from the completed M2 milestone — classes, inheritance, interfaces, constrained generics, `does iterable` walks, real sockets and HTTP, a language server (hover, go-to-definition, rename, find-references), a VS Code extension, and differential backend testing — plus all of M3: calling C and being called from C, `lagom bind`, owning regions, `shared`/`guard`, `at compile time`, a debugger with an editor adapter, property testing, fuzzing, `lagom audit`, `lagom bench`, and a cross-compilation matrix. Details below.

---

## Packages on this page

| File | For |
|---|---|
| `install.sh` | macOS & Linux — the one-file installer (the one-liner above) |
| `install.ps1` | Windows — the one-file installer (the one-liner above) |
| `lagom-Windows.zip` | Windows 10/11 (x64; on ARM64 Windows it runs under x64 emulation) |
| `lagom-Linux.tar.gz` | Linux (x64) — static binary |
| `lagom-Linux-arm64.tar.gz` | Linux on ARM64 (Raspberry Pi 4/5, Graviton, Ampere) — static binary |
| `lagom-macOS.tar.gz` | macOS (Apple Silicon) |
| `lagom-macOS-x64.tar.gz` | macOS (Intel) |
| `sha256sums.txt` | checksums, for the manual route below |

**The one rule (manual installs only):** keep `lagom` (or `lagom.exe`) and its `lib` folder together, wherever you unpack — the binary finds its bundled runtime next to itself.

---

## Install — the long way (if you would rather read the script first)

**macOS & Linux**

1. Download `install.sh` from this page's **Assets** list below the notes.
2. Run it — either `sh install.sh`, or drag the file into the terminal after typing `sh `.
3. It prints `==> sha256 OK`, then `==> installed to ~/.lagom (lagom …)`. Reopen the terminal and run `lagom version`.

Flags on either installer: `--version vX.Y.Z` pins a release, `--dir DIR` installs somewhere else (default `~/.lagom`), `--uninstall` removes the folder and the PATH line. Piped, pass flags after `sh -s --`, e.g. `curl … | sh -s -- --uninstall`.

**Windows**

1. Download `install.ps1` from **Assets**.
2. In PowerShell, from the folder holding it: `.\install.ps1` (if Windows blocks the script, `powershell -ExecutionPolicy Bypass -File .\install.ps1`).
3. `-Version vX.Y.Z`, `-Dir C:\tools\lagom`, and `-Uninstall` work as above.

**Unpacking a package by hand** (any OS): extract it anywhere stable — e.g. `C:\Users\you\lagom` or `~/lagom` — and keep the `lagom` binary next to `lib/`. On macOS, a quarantined unsigned binary may need `xattr -cr <folder>` once.

## Uninstall

| Installed with | Uninstall with |
|---|---|
| `install.sh` (macOS/Linux) | `sh install.sh --uninstall`, or `lagom uninstall --rc --yes` |
| `install.ps1` (Windows) | `.\install.ps1 -Uninstall`, or `lagom uninstall --yes` |
| a hand-unpacked package | `lagom uninstall --yes` (add `--rc` on macOS/Linux to clean the PATH line) |
| `cargo install --path crates/lagom_cli` | `cargo uninstall lagom` |

`lagom uninstall` shows its plan first and deletes nothing until `--yes`. On Windows the running `lagom.exe` cannot delete itself, so the command removes everything else and names that one file to delete afterwards. It refuses folders holding `Cargo.toml` (a source checkout) or a cargo build cache. The installers' `--uninstall`/`-Uninstall` remove exactly what they created: the folder and the one PATH entry.

## Verify the download (optional)

```sh
sha256sum -c sha256sums.txt        # Linux
shasum -a 256 -c sha256sums.txt    # macOS
```

Every line should say **OK**. For the installers, that check is already part of the run.

---

## What works

- Output & input: `say "…"`, `ask "…"`
- Variables: `make x equal to 5`, mutable `make changing score equal to 0` + `set score to 10`
- Arithmetic, words and symbols: `6 times 7`, `20 divided by 4`, `remainder of 17 and 5`, `10 modulo 3`
- Branches: `if / otherwise if / otherwise`; loops: `repeat 10 times using i`, `repeat while …`, `repeat for each … in`, with `stop` / `next`
- Lists and maps: `a list of …`, `a map from … to …`
- Functions: `takes … called …` / `returns …` / `gives back …`
- Errors as values: `can fail`, `fail with`, `attempt … if it fails then … otherwise …`
- Structs, `test` blocks with `check that`, `use math for square root`, type aliases (`a type called score is a number`)
- Kinds and `match` with patterns; the full option/result model; closures with `map` / `keep` / `combine`; files and JSON (M1)
- Tasks & channels: `start a task` / `wait for all tasks`, `a channel of number`, `send 5 to c`, `receive from c`, `keep going`
- Classes, inheritance, interfaces (`does`), constrained generics (`takes anything that does comparable`), `does iterable` walks; real sockets and HTTP (`open listener at 8080`) (M2)
- Causal diagnostics: every fix explains *why* it works; `lagom explain <code>` has a teaching page for every error code
- **M2 tooling:** `lagom play` (the REPL), `lagom doc` with checked `>>>` examples, `lagom lsp` + the VS Code extension, `lagom profile`, and packages (`lagom add` / `remove` / `publish`, git pins, lockfiles, workspaces)
- **C FFI, both directions (M3):** `from the C library "libc"` calls out to C; `export function` + `lagom build --library` produce a `.so`/`.dylib`/`.dll` plus a generated C header; `lagom bind <header.h>` generates the declarations from a header
- **Owning regions (M3):** `takes an owned buffer`, `borrowed` parameters, `within owning` regions, moves checked, no escaping borrows
- **`shared` + `guard` (M3):** `has shared count of type number guarded by a lock`, touched only through its own methods
- **Comptime (M3):** `at compile time` — scalars, lists, maps and pairs computed during the build and embedded as constants
- **Property testing & fuzzing (M3):** `try many random n from 1 to 100` inside `test`; `lagom fuzz` for generated stdin cases
- **Debugger, audit & bench (M3):** `lagom debug` (terminal breakpoints, stepping, locals) and `lagom debug --dap` (editor adapter with per-step `what changed` summaries); `lagom audit` (advisories, git pins, unsafe dependencies); `lagom bench` (repeatable local timing)
- Commands: `lagom run | build | test | check | fmt | new | explain | words | play | doc | add | remove | publish | profile | bench | fuzz | bind | debug | audit | lsp | license | uninstall`

## Troubleshooting

| Symptom | Fix |
|---|---|
| "the Lagom runtime library could not be built" | The `lib` folder is missing or was separated from the binary — keep them together. |
| Windows marks the download suspicious | File Properties → **Unblock** → OK (normal for unsigned tools). The installer does this for you. |
| macOS "cannot verify" / "damaged" | `xattr -cr <folder>` once (Gatekeeper on an unsigned binary). |
| `lagom` not found after installing | Open a **new** terminal; PATH changes don't reach open ones. |
| `install.ps1` refuses to run | Execution policy: `powershell -ExecutionPolicy Bypass -File .\install.ps1`. |
| `Exec format error` on Linux | You unpacked a package for another chip; `install.sh` refuses that, so re-run it instead of unpacking by hand. |

Found a bug? [Open an issue](https://github.com/Srihan-Yeleswarapu/lagom/issues).
