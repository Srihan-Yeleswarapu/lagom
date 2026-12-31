// Talks to the compiler worker; one worker, one request at a time. A new request supersedes the old one; replies match by id.
// Interactive ask uses a SharedArrayBuffer (needs cross-origin isolation); channel layout matches runner.worker.js.
import { localOutcome, toCheckOutcome, toRunOutcome } from "./outcome.js";

const CTL_STATE = 0; // 0 waiting, 1 answered, 2 end of input
const CTL_LENGTH = 1;
const DATA_OFFSET = 8;
const DATA_BYTES = 4096;

export const MAX_ANSWER_BYTES = DATA_BYTES;

export function canInteract() {
  return typeof SharedArrayBuffer !== "undefined" && globalThis.crossOriginIsolated === true;
}

// createWorker is injected so Node tests can supply a fake
export function createEngine({ createWorker }) {
  let worker = null;
  let pending = null; // { id, kind, source, resolve, onAsk, ctl, bytes, waitingAsk }
  let nextId = 1;
  const encoder = new TextEncoder();

  function ensureWorker() {
    if (worker) return worker;
    worker = createWorker();
    worker.onmessage = (event) => handleMessage(event.data);
    worker.onerror = (event) => {
      event.preventDefault?.();
      const message = event.message || "The compiler worker stopped unexpectedly.";
      finish(localOutcome("error", message), true);
    };
    return worker;
  }

  function terminateWorker() {
    if (worker) worker.terminate();
    worker = null;
  }

  function finish(outcome, terminate) {
    const current = pending;
    pending = null;
    if (terminate) terminateWorker();
    current?.resolve(outcome);
  }

  function handleMessage(data) {
    if (!pending || data.id !== pending.id) return; // stale reply
    if (data.type === "ask") {
      pending.waitingAsk = true;
      pending.onAsk?.({ prompt: data.prompt, transcript: data.transcript });
      return;
    }
    if (!data.ok) {
      finish(localOutcome("error", data.error), false);
      return;
    }
    const outcome =
      pending.kind === "check"
        ? toCheckOutcome(pending.source, data.result)
        : toRunOutcome(pending.source, data.result);
    finish(outcome, false);
  }

  function start(kind, source, options = {}) {
    if (pending) finish(localOutcome("superseded"), true);
    const id = nextId;
    nextId += 1;
    let resolveRequest;
    const resolved = new Promise((resolve) => {
      resolveRequest = resolve;
    });
    const w = ensureWorker();
    pending = {
      id,
      kind,
      source,
      resolve: resolveRequest,
      onAsk: options.onAsk,
      ctl: options.ctl,
      bytes: options.bytes,
      waitingAsk: false,
    };
    try {
      w.postMessage({ ...options.message, id, type: kind, source });
    } catch (error) {
      finish(localOutcome("error", String(error?.message ?? error)), true);
    }
    return resolved;
  }

  // wake the worker after answer bytes are written
  function release(state) {
    const { ctl } = pending;
    pending.waitingAsk = false;
    Atomics.store(ctl, CTL_STATE, state);
    Atomics.notify(ctl, CTL_STATE);
  }

  return {
    get busy() {
      return pending !== null;
    },
    get waitingForInput() {
      return pending !== null && pending.waitingAsk;
    },
    canInteract,

    check(source) {
      return start("check", source);
    },

    // interactive: onAsk({ prompt, transcript }) then wait for answer()/endInput(); otherwise stdin lines
    run(source, { interactive = false, onAsk, stdin = "" } = {}) {
      if (!interactive || !canInteract()) {
        return start("run", source, { message: { stdin } });
      }
      const channel = new SharedArrayBuffer(DATA_OFFSET + DATA_BYTES);
      return start("run", source, {
        onAsk,
        ctl: new Int32Array(channel, 0, 2),
        bytes: new Uint8Array(channel),
        message: { channel },
      });
    },

    // false when no ask is waiting or the reply is too long
    answer(text) {
      if (!pending?.waitingAsk) return false;
      const encoded = encoder.encode(text);
      if (encoded.byteLength > DATA_BYTES) return false;
      pending.bytes.set(encoded, DATA_OFFSET);
      Atomics.store(pending.ctl, CTL_LENGTH, encoded.byteLength);
      release(1);
      return true;
    },

    endInput() {
      if (!pending?.waitingAsk) return false;
      release(2);
      return true;
    },

    // terminates the worker, stopping loops and paused asks at once
    stop() {
      if (!pending) return false;
      finish(localOutcome("stopped"), true);
      return true;
    },

    destroy() {
      if (pending) finish(localOutcome("superseded"), true);
      terminateWorker();
    },
  };
}
