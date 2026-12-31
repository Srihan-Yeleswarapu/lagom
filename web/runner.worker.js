// Runs the Lagom compiler and interpreter off the main thread; the page stops a runaway program by terminating the worker.
// In: { id, type: "check"|"run", source, stdin?/channel }; out: { id, ok, result|error } or { id, type: "ask", prompt, transcript }.
import init, { check, run, run_interactive } from "./pkg/lagom_web.js";

const ready = init();

// channel: two Int32 control words at byte 0, answer bytes from byte 8
const CTL_STATE = 0; // 0 = waiting for the page, 1 = answered, 2 = end of input
const CTL_LENGTH = 1; // byte length of the answer
const CHANNEL_DATA_OFFSET = 8;

let currentId = 0;
let ctl = null;
let bytes = null;
const decoder = new TextDecoder();

// called by lagom_web's js_ask_line; returns a string or null at end of input
self.lagomAskLine = (prompt, transcript) => {
  Atomics.store(ctl, CTL_STATE, 0);
  self.postMessage({ id: currentId, type: "ask", prompt, transcript });
  while (Atomics.load(ctl, CTL_STATE) === 0) {
    Atomics.wait(ctl, CTL_STATE, 0);
  }
  if (Atomics.load(ctl, CTL_STATE) !== 1) return null;
  const length = Atomics.load(ctl, CTL_LENGTH);
  // TextDecoder rejects shared-memory views; slice() copies
  return decoder.decode(bytes.slice(CHANNEL_DATA_OFFSET, CHANNEL_DATA_OFFSET + length));
};

self.onmessage = async (event) => {
  const { id, type, source } = event.data;
  currentId = id;
  try {
    await ready;
    let json;
    if (type === "run" && event.data.channel) {
      ctl = new Int32Array(event.data.channel, 0, 2);
      bytes = new Uint8Array(event.data.channel);
      json = run_interactive(source);
    } else if (type === "run") {
      json = run(source, event.data.stdin ?? "");
    } else {
      json = check(source);
    }
    self.postMessage({ id, ok: true, result: JSON.parse(json) });
  } catch (error) {
    self.postMessage({ id, ok: false, error: String(error?.message ?? error) });
  }
};
