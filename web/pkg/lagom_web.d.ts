/* tslint:disable */
/* eslint-disable */

/**
 * Type-check a program without running it.
 *
 * Returns JSON: `{ ok: boolean, diagnostics: [...] }`. `ok` is false when any
 * error was found; warnings alone keep it true.
 */
export function check(source: string): string;

/**
 * Compile and run a program on the Lagom interpreter.
 *
 * `stdin` is the text the program's `ask` statements read, one answer per
 * line. The browser cannot block a wasm call on user input, so the answers are
 * supplied up front; an `ask` with no answer left fails with a clear message.
 *
 * Returns JSON: `{ status, output, message, report, diagnostics }`.
 */
export function run(source: string, stdin: string): string;

/**
 * Compile and run a program, pausing on each `ask` to get the answer from the
 * page.
 *
 * The browser worker blocks inside this call (`Atomics.wait`) while the user
 * types an answer, so each `ask` pauses the program until it is answered. An
 * `ask` after the user says "no more input" fails with `end of input`.
 *
 * Returns the same JSON shape as [`run`].
 */
export function run_interactive(source: string): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly check: (a: number, b: number) => [number, number];
    readonly run: (a: number, b: number, c: number, d: number) => [number, number];
    readonly run_interactive: (a: number, b: number) => [number, number];
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
