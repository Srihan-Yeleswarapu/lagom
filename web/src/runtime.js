// Page-wide engine and progress store.
// A new run supersedes the old one across playgrounds; automatic checks wait for idle.
import { createEngine } from "./engine.js";
import { createProgressStore } from "./progress.js";

export const engine = createEngine({
  createWorker: () =>
    new Worker(new URL("../runner.worker.js", import.meta.url), { type: "module" }),
});

export const runner = {
  check: (source) => engine.check(source),
  run: (source, { stdin = "" } = {}) => engine.run(source, { stdin }),
};

// localStorage can be blocked: fall back to memory
function browserStorage() {
  try {
    const storage = window.localStorage;
    storage.getItem("lagom.probe");
    return storage;
  } catch {
    const values = new Map();
    return {
      getItem: (key) => (values.has(key) ? values.get(key) : null),
      setItem: (key, value) => values.set(key, String(value)),
      removeItem: (key) => values.delete(key),
    };
  }
}

export const progress = createProgressStore(browserStorage());
