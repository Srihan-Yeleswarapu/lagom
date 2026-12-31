# Phase 7 — Standard Library

Status: living specification (M4). The architecture is set in [§19 of 00-architecture.md](00-architecture.md#19-standard-library); this document records the module surface that ships today and the rules the remaining batteries follow.

## Implemented surface (M4)

The kernel is built into the compiler and runs identically on the interpreter and the native backend. Every fallible operation declares `can fail` and is consumed with `attempt … if it fails then …` (D-12).

### `standard` (always in scope)

- Output and input: `say`, `ask`.
- Conversions (D-39): `number from text`, `decimal from text` (`can fail`), `text from number`.
- Collections: `first of`, `size of`, list indexing, map reads and writes, pairs, `map`, `keep`, `combine`, `sort`, `contains`; `random from … to …`.
- Text: `split`, `join`, `uppercase`, `lowercase`, `trim`, `contains`, `size of`.
- Files: `open file at`, `write file at`, `append file at`, `delete file at` declare `can fail`; `file exists at` and `file size at` are queries.
- JSON: `json from text` (`can fail`), `json text from`.
- Sockets: `open listener at`, `open connection at`, `expect connection from`, `put`, `take`, `port of`, `close` (reading/writing can fail; `port`/`close` do not).
- Raw memory and atomics (expert tier): `allocate`, `deallocate`, and `free all at` accept `unsafe because …`, `within owning`, or `within arena <name>`; raw `store`, `load byte`, `reinterpret`, and atomic cells/loads/stores/increments/compare-and-exchange require `unsafe because …`.
- Ownership helpers: `within owning` and `within arena <name>` regions.

### `math` — requires `use math`

`square root`, `floor`, `bigger`, `smaller`. Calling one without `use math` is refused with E0353.

### `text` — requires `use text` for the M4 additions

`starts with`, `ends with`, `replace` (M4). The earlier text primitives above remain in `standard`. Calling an M4 text operation without `use text` is refused with E0353.

Example:

```lagom
use text

say starts with "hello" and "he"
say ends with "hello" and "lo"
say replace "hello" and "l" and "x"
```

### `csv` — requires `use csv`

- `parse csv <text>` (`can fail`) parses RFC 4180-style CSV: comma-separated cells, LF/CRLF/CR record separators, quoted fields with doubled quotes, and newlines inside quotes. It answers a list of rows, each a list of text. Empty text parses to an empty list; a trailing record separator does not add an empty row. Malformed quoting (unterminated quote, a quote inside an unquoted field, or text after a closing quote) fails with a line-numbered message.
- `csv text from <rows>` formats a list of rows of text. Cells with commas, quotes, CR, or LF are quoted and their quotes are doubled. Rows end with `\n`, including the final row, so parse → format → parse round-trips (an empty row list formats to empty text).

```lagom
use csv

attempt parse csv "name,note\nAda,\"hello, world\"\n" if it fails then
    say problem
otherwise
    say csv text from result
```

### `environment` — requires `use environment`

- `environment variable <name>` answers `a text or nothing`: the variable's UTF-8 value, or `nothing` when it is absent (or not valid UTF-8). It is read-only.
- `environment variables` answers a map from text to text. Entries are sorted by name so both backends print the same snapshot. In the browser build the environment is empty and lookups answer `nothing`.

### `time` — requires `use time`

- `current time` answers the wall clock as milliseconds since 1970-01-01T00:00:00Z.
- `monotonic time` answers milliseconds from a fixed per-process origin; it never goes backwards and is meant for measuring durations.
- `utc time from <milliseconds>` formats milliseconds since the Unix epoch as ISO-8601 UTC text (`2026-01-01T00:00:00.000Z`), including dates before the epoch.

In the browser build `current time` and `monotonic time` stop with a clear panic message because Wasm has no clock; `utc time from` still formats any given number. Replay records do not freeze wall-clock time or environment variables, so programs that branch on them can diverge during replay.

```lagom
use time

make changing start equal to monotonic time
say utc time from 1767225600000
```

### `errors` — requires `use errors`

Errors are text in v0.1. `error from <text>` constructs an error message, and `annotate error <message> and <context>` adds a context prefix (`context: message`) while keeping the original message. Both answer text suitable for `fail with`.

```lagom
use errors

fail with annotate error "disk full" and "saving notes"
```

### `testing` — requires `use testing`

- `ensure equal <left> and <right>` and `ensure different <left> and <right>` compare two values of the same type and trap with the `check failed: … (left = …, right = …)` message when the expectation does not hold.
- `lagom test` runs `test` blocks and reports each failed expectation. The language-level `check that <comparison>` statement remains available without `use testing`.

```lagom
use testing

test "arithmetic"
    ensure equal 3 plus 4 and 7
    ensure different "a" and "b"
```

### Module catalog and current depth

The compiler recognizes these module names in `use` declarations without E0340: `standard`, `math`, `random`, `text`, `lists`, `maps`, `files`, `json`, `csv`, `time`, `errors`, `testing`, and `environment`.

- Fully wired in the current build: `standard`, `math`, `text`, `files`, `json`, `csv`, `time`, `errors`, `testing`, `environment`, and the list/map combinators (catalogued under `standard`/`lists`/`maps`).
- Batteries planned in 00 §19.1 that are not in this build: `network` (the socket primitives stay in `standard`), `http`, `compression`, `cryptography`, `database`, `processes`, `logs`, regular expressions, and `graphics`. D-16's exclusion list (GUI toolkits, web frameworks, ML, YAML, multiple regex engines) stays out.

## API design rules (binding)

1. Names are verbs or verb phrases in student words; there are no abbreviations and no punctuation-led APIs.
2. Every operation whose failure is possible declares `can fail`; callers handle it with `attempt`. C calls return values and wrappers construct Lagom errors with `fail with` (R-20.4).
3. Nothing unsafe is exposed above the expert tier. Allocation/deallocation and `free all at` accept `unsafe because …` or an owning/arena region; raw loads/stores, reinterpretation, and atomics require `unsafe because …`; C calls require `unsafe because …`; C structures accept `unsafe because …` or `within owning`. E0430–E0435 track the boundary.
4. Containers are plain Lagom values with copy-on-write/value semantics; allocator-aware containers and arena-parameter policy remain future work (00 §9.8, doc 05).
5. `use` gates module-specific names (E0353). Modules stay plain packages in the long run; a program that does not use a module pays nothing for it at runtime.

## Text handling

- Text is UTF-8 and immutable at every tier (M3 decision, doc 05). `size of` counts Unicode scalar values (`chars().count()` in the runtime and interpreter), and string operations keep that character-based model rather than UTF-8 byte offsets.
- M4 adds prefix/suffix tests and literal replacement. `replace` performs literal, non-overlapping left-to-right replacement of the old text; `explain E0353` documents the module `use` requirement shared by `text`, `math`, and the M4 batteries.
- The student text-processing set named in earlier planning — `split`, `join`, `trim`, `contains` — has been available since M1 and is exercised by the demo transcript suite.

## Numerics and randomness

- `math` provides `square root` (decimal result), `floor` (number result), and `bigger`/`smaller` over numbers.
- `random from 1 to 6` is the student API; `--seed` pins the sequence for replay. The expert seeded/CSPRNG variant in `cryptography` is not built yet.

## FFI wrapper pattern

`files`, `json`, and future `database`/`network` wrappers follow R-20.4: declare C functions with `from the C library`, call them inside `unsafe because …`, check return codes/values in a Lagom wrapper declared `can fail`, and construct errors with `fail with`. The C allocation ownership conventions are recorded in doc 05. Exported functions follow 17.3 and M4's exported C structures (`export structure`), with `lagom build --library` generating the header.

## Verification

- Byte-for-byte backend parity for the M4 text operations, raw memory, arenas, atomics, and C structures, plus the raw-memory trap matrix (freed and arena-ended pointers, out-of-bounds stores, byte range, zero-length loads, negative/oversized allocations): `crates/lagom_cli/tests/m4_systems.rs` (5/5).
- Byte-for-byte backend parity, failure paths, and module gates for the M4 batteries: `crates/lagom_cli/tests/m4_stdlib.rs` (4/4) covers CSV parsing/formatting/errors, environment reads and snapshot maps, wall/monotonic clocks and UTC formatting, error construction/context, and `ensure equal`/`ensure different` pass and fail cases plus E0353 gates.
- Existing stdlib suites from M0–M3 (`comptime.rs`, `workspace` tests, `database.rs`, `ffi.rs`, and the demo transcript gate) continue to cover the standard kernel.
- C ABI exported structures: `crates/lagom_cli/tests/c_library.rs` (6/6 with M4's by-value structure test).

## Decisions inherited from 00 (binding here)

- D-16 (batteries included, plain-package implementation), D-12 (`can fail` across all fallible APIs), the crypto fail-closed rule (00 §28.6), D-33/D-43 (value-level comptime only; type-level work deferred), and D-39 (text↔number conversions).
- Module names and tiers in 00 §19.1; API layering in 00 §19; no-runtime kernel verification remains an M6 item (doc 05).

## Cross-references

- [00 §19](00-architecture.md#19-standard-library) · [05-memory](05-memory.md) · [09-tooling](09-tooling.md) · [10-roadmap](10-roadmap.md)
