// Shared stand-ins for the browser page modules: DOM, browser globals, timers, workers, and content.
// Importing this file has no side effects.
import { registerHooks } from "node:module";
import { DRAFTS_KEY, PROGRESS_KEY } from "../src/progress.js";

const REAL_SET_TIMEOUT = globalThis.setTimeout;
const REAL_CLEAR_TIMEOUT = globalThis.clearTimeout;
const REAL_CREATE_OBJECT_URL = URL.createObjectURL;
const REAL_REVOKE_OBJECT_URL = URL.revokeObjectURL;

// A small DOM stand-in covering the properties and selectors the pages use.
export class FakeNode {
  constructor(tag) {
    this.tagName = String(tag).toLowerCase();
    this.children = [];
    this.parentNode = null;
    this.attrs = {};
    this.listeners = new Map();
    this.dataset = {};
    this.style = {};
    this.className = "";
    this._text = "";
    this.hidden = false;
    this.value = "";
    this.disabled = false;
    this.open = false;
    this.scrollTop = 0;
    this.scrollHeight = 0;
    this.rectTop = 0;
    this.focused = false;
    this.files = [];
  }
  append(...nodes) {
    for (const node of nodes) {
      if (node && typeof node === "object") {
        if (node.parentNode) node.parentNode.removeChild(node);
        node.parentNode = this;
      }
      this.children.push(node);
    }
  }
  get textContent() {
    const own = this._text ?? "";
    return (
      own +
      this.children
        .map((child) => (child && typeof child === "object" ? child.textContent ?? "" : String(child)))
        .join("")
    );
  }
  set textContent(value) {
    this._text = String(value);
    for (const child of this.children) {
      if (child && typeof child === "object" && child.parentNode === this) child.parentNode = null;
    }
    this.children = [];
  }
  replaceChildren(...nodes) {
    for (const child of this.children) {
      if (child && typeof child === "object" && child.parentNode === this) child.parentNode = null;
    }
    this.children = [];
    this._text = "";
    this.append(...nodes);
  }
  removeChild(node) {
    const at = this.children.indexOf(node);
    if (at >= 0) {
      this.children.splice(at, 1);
      node.parentNode = null;
    }
  }
  remove() {
    if (this.parentNode) this.parentNode.removeChild(this);
  }
  setAttribute(name, value) {
    const text = value === true ? "" : String(value);
    this.attrs[name] = text;
    if (name === "hidden" || name === "disabled" || name === "open") this[name] = text !== "false";
  }
  getAttribute(name) {
    return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null;
  }
  removeAttribute(name) {
    delete this.attrs[name];
  }
  get href() {
    return this.attrs.href ?? "";
  }
  set href(value) {
    this.attrs.href = String(value);
  }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }
  async dispatch(type, event = {}) {
    const evt = {
      target: this,
      defaultPrevented: false,
      preventDefault() {
        this.defaultPrevented = true;
      },
      ...event,
    };
    for (const fn of this.listeners.get(type) ?? []) await fn(evt);
    return evt;
  }
  click() {
    for (const fn of this.listeners.get("click") ?? []) fn({ target: this, preventDefault() {} });
    if (this.tagName === "a") this.clicked = (this.clicked ?? 0) + 1;
  }
  focus() {
    this.focused = true;
  }
  contains(node) {
    if (node === this) return true;
    return this.children.some((child) => child && child.contains?.(node));
  }
  getBoundingClientRect() {
    return { top: this.rectTop };
  }
  descendants() {
    const out = [];
    for (const child of this.children) {
      if (child instanceof FakeNode) {
        out.push(child);
        out.push(...child.descendants());
      }
    }
    return out;
  }
  matches(selector) {
    const tag = selector.match(/^([a-z][a-z0-9-]*)/);
    if (tag && this.tagName !== tag[1]) return false;
    const id = selector.match(/#([A-Za-z0-9_-]+)/);
    if (id && this.getAttribute("id") !== id[1]) return false;
    for (const m of selector.matchAll(/\.([A-Za-z0-9_-]+)/g)) {
      if (!this.className.split(/\s+/).includes(m[1])) return false;
    }
    for (const m of selector.matchAll(/\[([^=\]]+)=?"?([^"\]]*)"?\]/g)) {
      const actual = this.getAttribute(m[1]);
      if (m[2] === "" && !selector.includes(`="${""}"`)) {
        if (actual === null) return false;
      } else if (actual !== m[2]) return false;
    }
    return true;
  }
  querySelector(selector) {
    return this.descendants().find((node) => node.matches(selector)) ?? null;
  }
  querySelectorAll(selector) {
    return this.descendants().filter((node) => node.matches(selector));
  }
}

export function makeDocument(selectors = {}) {
  const docListeners = new Map();
  return {
    title: "",
    body: new FakeNode("body"),
    createElement: (tag) => new FakeNode(tag),
    createTextNode: (text) => {
      const node = new FakeNode("#text");
      node.textContent = String(text);
      return node;
    },
    querySelector(selector) {
      if (Object.prototype.hasOwnProperty.call(selectors, selector)) return selectors[selector];
      for (const root of Object.values(selectors)) {
        if (!root) continue;
        if (root.matches?.(selector)) return root;
        const found = root.querySelector?.(selector);
        if (found) return found;
      }
      return null;
    },
    querySelectorAll(selector) {
      const out = [];
      for (const root of Object.values(selectors)) {
        if (!root) continue;
        if (root.matches?.(selector)) out.push(root);
        out.push(...(root.querySelectorAll?.(selector) ?? []));
      }
      return out;
    },
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    dispatch(type, event = {}) {
      for (const fn of docListeners.get(type) ?? []) fn(event);
    },
  };
}

export function makePage({ sidebar = true, topicBar = true, search = false } = {}) {
  const main = new FakeNode("main");
  const selectors = { main };
  if (sidebar) selectors["#sidebar"] = new FakeNode("aside");
  if (topicBar) selectors["#topic-bar"] = new FakeNode("div");
  if (search) selectors["#site-search"] = new FakeNode("section");
  return {
    main,
    sidebar: selectors["#sidebar"] ?? null,
    topicBar: selectors["#topic-bar"] ?? null,
    searchHost: selectors["#site-search"] ?? null,
    selectors,
    doc: makeDocument(selectors),
  };
}

export class MemoryStorage {
  constructor() {
    this.map = new Map();
    this.writes = 0;
  }
  getItem(key) {
    return this.map.has(key) ? this.map.get(key) : null;
  }
  setItem(key, value) {
    this.writes += 1;
    this.map.set(key, String(value));
  }
  removeItem(key) {
    this.map.delete(key);
  }
}

export function storageWithProgress({ lessons = {}, drafts = {} } = {}, storage = new MemoryStorage()) {
  storage.setItem(PROGRESS_KEY, JSON.stringify({ lessons }));
  storage.setItem(DRAFTS_KEY, JSON.stringify(drafts));
  return storage;
}

export class FakeTimers {
  constructor() {
    this.now = 0;
    this.nextId = 1;
    this.timers = new Map();
  }
  setTimeout(fn, ms = 0, ...args) {
    const id = this.nextId++;
    this.timers.set(id, { id, at: this.now + ms, fn, args });
    return id;
  }
  clearTimeout(id) {
    this.timers.delete(id);
  }
  get pending() {
    return [...this.timers.values()];
  }
  run(ms) {
    const target = this.now + ms;
    for (;;) {
      const due = [...this.timers.values()]
        .filter((timer) => timer.at <= target)
        .sort((a, b) => a.at - b.at || a.id - b.id);
      if (due.length === 0) break;
      const timer = due[0];
      this.timers.delete(timer.id);
      this.now = timer.at;
      timer.fn(...timer.args);
    }
    this.now = target;
  }
  runAll() {
    for (;;) {
      if (this.timers.size === 0) break;
      const next = [...this.timers.values()].sort((a, b) => a.at - b.at || a.id - b.id)[0];
      this.run(Math.max(0, next.at - this.now));
    }
  }
}

export const flush = () => new Promise((resolve) => REAL_SET_TIMEOUT(resolve, 0));

export async function flushAsync(times = 4) {
  for (let i = 0; i < times; i += 1) await flush();
}

export class FakeWorker {
  static instances = [];
  static handler = null;
  constructor(url, options) {
    this.url = url;
    this.options = options;
    this.messages = [];
    this.terminated = false;
    FakeWorker.instances.push(this);
  }
  postMessage(message) {
    this.messages.push(message);
    const handler = FakeWorker.handler;
    if (handler) {
      queueMicrotask(() => {
        const reply = handler(message, this);
        if (reply) this.reply(reply);
      });
    }
  }
  terminate() {
    this.terminated = true;
  }
  reply(data) {
    this.onmessage?.({ data });
  }
}

// The worker replies used by pages whose playgrounds run or check code.
export const workerReply = {
  checkOk: (diagnostics = []) => (message) =>
    message.type === "check"
      ? { id: message.id, ok: true, result: { ok: true, diagnostics } }
      : null,
  runCompleted: (output = []) => (message) =>
    message.type === "run"
      ? { id: message.id, ok: true, result: { status: "completed", output, diagnostics: [] } }
      : null,
  both: (output = []) => (message) =>
    message.type === "check"
      ? { id: message.id, ok: true, result: { ok: true, diagnostics: [] } }
      : { id: message.id, ok: true, result: { status: "completed", output, diagnostics: [] } },
};

export function fakeMedia(wide = true) {
  return {
    matches: wide,
    listeners: [],
    addEventListener(event, fn) {
      this.listeners.push({ event, fn });
    },
    change(next) {
      this.matches = next;
      for (const listener of this.listeners) {
        if (listener.event === "change") listener.fn({ matches: next });
      }
    },
  };
}

export async function onlineUsers() {}

export function installPageGlobals({
  documentMock,
  storage = new MemoryStorage(),
  wide = true,
  fetchMock = null,
  pathname = "/",
  confirm = () => true,
  clipboard = { writeText: async () => {} },
  timers = new FakeTimers(),
  workerHandler = null,
  crossOriginIsolated = false,
  createObjectURL = () => "blob:lagom-test",
  revokeObjectURL = () => {},
} = {}) {
  const pagehide = [];
  const media = fakeMedia(wide);
  const win = {
    localStorage: storage,
    matchMedia: (query) => media,
    confirm,
    addEventListener(type, fn) {
      if (type === "pagehide") pagehide.push(fn);
    },
    dispatchPagehide() {
      for (const fn of pagehide) fn({});
    },
    pagehideCount: () => pagehide.length,
  };
  const location = {
    pathname,
    href: "",
    reloads: 0,
    reload() {
      this.reloads += 1;
    },
  };
  const navigatorMock = { clipboard };
  const define = (name, value) =>
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });

  define("Node", FakeNode);
  define("document", documentMock);
  define("window", win);
  define("location", location);
  define("navigator", navigatorMock);
  define("Worker", FakeWorker);
  if (fetchMock) define("fetch", fetchMock);
  define("crossOriginIsolated", crossOriginIsolated);
  FakeWorker.instances.length = 0;
  FakeWorker.handler = workerHandler;

  define("setTimeout", timers.setTimeout.bind(timers));
  define("clearTimeout", timers.clearTimeout.bind(timers));
  URL.createObjectURL = createObjectURL;
  URL.revokeObjectURL = revokeObjectURL;

  return {
    window: win,
    media,
    storage,
    timers,
    location,
    navigator: navigatorMock,
    restore() {
      define("setTimeout", REAL_SET_TIMEOUT);
      define("clearTimeout", REAL_CLEAR_TIMEOUT);
      URL.createObjectURL = REAL_CREATE_OBJECT_URL;
      URL.revokeObjectURL = REAL_REVOKE_OBJECT_URL;
    },
  };
}

// ---------------------------------------------------------------------------
// Content fixtures
// ---------------------------------------------------------------------------

export const tinyCourse = {
  title: "Tiny Course",
  topics: [
    { id: "basics", title: "Basics", lessons: ["basics.print", "basics.ask"] },
    { id: "next", title: "Next Steps", lessons: ["next.more"] },
  ],
};

export const tinyLessons = {
  "basics.print": {
    id: "basics.print",
    title: "Print",
    objective: "Say hello",
    minutes: 3,
    body: [{ type: "p", text: "Read." }],
  },
  "basics.ask": {
    id: "basics.ask",
    title: "Ask",
    objective: "Ask a question",
    minutes: 4,
    body: [{ type: "p", text: "Ask." }],
  },
  "next.more": {
    id: "next.more",
    title: "More",
    objective: "Go further",
    minutes: 5,
    body: [{ type: "p", text: "More." }],
  },
};

export const tinyReference = {
  title: "Reference Guide",
  lead: "Every word in one place.",
  sections: [
    {
      id: "words",
      title: "Words",
      intro: "The core words.",
      rows: [
        ["say", "Print text."],
        ["ask", "Read text."],
      ],
    },
    {
      id: "types",
      title: "Types",
      rows: [["number", "A whole number."]],
    },
  ],
  commands: [
    ["lagom run", "Run a program."],
    ["lagom check", "Check a program."],
  ],
};

export function makeFetch({
  course = tinyCourse,
  lessons = tinyLessons,
  reference = tinyReference,
  failCourse = false,
  failLesson = null,
  failReference = false,
} = {}) {
  const requests = [];
  const fetchMock = async (url) => {
    requests.push(url);
    if (url === "/content/course.json") {
      if (failCourse) return { ok: false, status: 500 };
      return { ok: true, status: 200, async json() { return course; } };
    }
    if (url === "/content/reference.json") {
      if (failReference) return { ok: false, status: 500 };
      return { ok: true, status: 200, async json() { return reference; } };
    }
    const match = url.match(/\/content\/lessons\/(.*)\.json$/);
    if (match) {
      const id = decodeURIComponent(match[1]);
      if (failLesson === id) return { ok: false, status: 500 };
      const lesson = lessons[id];
      if (!lesson) return { ok: false, status: 404 };
      return { ok: true, status: 200, async json() { return lesson; } };
    }
    return { ok: false, status: 404 };
  };
  return { fetchMock, requests };
}

// ---------------------------------------------------------------------------
// Module stubs
// ---------------------------------------------------------------------------

const EDITOR_STUB_URL =
  "data:text/javascript," +
  encodeURIComponent(
    "export function createEditor(options) { return globalThis.__fakeEditor.create(options); }",
  );

let pageStubsRegistered = false;

// Redirects the bundled CodeMirror editor to globalThis.__fakeEditor, so page modules run in Node.
export function registerPageStubs() {
  if (pageStubsRegistered) return;
  pageStubsRegistered = true;
  registerHooks({
    resolve(specifier, context, nextResolve) {
      if (specifier.endsWith("vendor/editor.bundle.js")) {
        return { url: EDITOR_STUB_URL, shortCircuit: true };
      }
      return nextResolve(specifier, context);
    },
  });
}

// A fake editor factory for the page tests: globalThis.__fakeEditor.create(options).
export function installFakeEditor() {
  const created = [];
  const factory = {
    created,
    messages: {},
    create(options) {
      const editor = {
        options,
        text: options.doc,
        diagnostics: [],
        jumps: [],
        focusCount: 0,
        setText(text) {
          this.text = text;
        },
        getText() {
          return this.text;
        },
        setDiagnostics(ranges) {
          this.diagnostics = ranges;
        },
        jumpTo(offset) {
          this.jumps.push(offset);
        },
        focus() {
          this.focusCount += 1;
        },
        edit(text) {
          this.text = text;
          options.onChange?.(text);
        },
        run() {
          options.onRun?.();
        },
      };
      created.push(editor);
      return editor;
    },
  };
  globalThis.__fakeEditor = factory;
  return factory;
}

const CM_SOURCES = {
  "@codemirror/state": `
export const Annotation = {
  define() {
    const type = { id: "annotation" };
    return {
      type,
      of(value) { return { __annotationType: type, value }; },
    };
  },
};
export const EditorState = {
  readOnly: { of: (value) => ({ __readOnly: value }) },
};
`,
  "@codemirror/view": `
export const EditorView = class {
  constructor({ parent, doc, extensions }) {
    this.parent = parent;
    this.doc = doc;
    this.extensions = extensions;
    this.dispatched = [];
    this.selection = null;
    this.focused = false;
    this.destroyed = false;
    this.focusCount = 0;
    const view = this;
    this.state = {
      doc: {
        get length() { return view.doc.length; },
        toString() { return view.doc; },
      },
    };
    this.updateListeners = extensions
      .filter((ext) => ext && typeof ext === "object" && typeof ext.updateListener === "function")
      .map((ext) => ext.updateListener);
    globalThis.__cm.views.push(this);
  }
  static editable = { of: (value) => ({ editable: value }) };
  static contentAttributes = { of: (attrs) => ({ contentAttributes: attrs }) };
  static updateListener = { of: (fn) => ({ updateListener: fn }) };
  static theme(theme) { return { theme }; }
  dispatch(spec) {
    this.dispatched.push(spec);
    let docChanged = false;
    if (spec.changes) {
      const change = spec.changes;
      const from = change.from ?? 0;
      const to = change.to ?? this.doc.length;
      this.doc = this.doc.slice(0, from) + (change.insert ?? "") + this.doc.slice(to);
      docChanged = true;
    }
    if (spec.selection) this.selection = spec.selection;
    const annotations = spec.annotations;
    const tr = {
      annotation: (type) =>
        annotations && annotations.__annotationType === type.type ? annotations.value : undefined,
      get annotations() { return annotations ? [annotations] : []; },
    };
    for (const listener of this.updateListeners) {
      listener({ docChanged, state: this.state, transactions: [tr] });
    }
  }
  simulateEdit(text) {
    this.doc = text;
    for (const listener of this.updateListeners) {
      listener({
        docChanged: true,
        state: this.state,
        transactions: [{ annotation: () => undefined, annotations: [] }],
      });
    }
  }
  simulateSelectionOnly() {
    for (const listener of this.updateListeners) {
      listener({
        docChanged: false,
        state: this.state,
        transactions: [{ annotation: () => undefined, annotations: [] }],
      });
    }
  }
  focus() {
    this.focused = true;
    this.focusCount += 1;
  }
  destroy() {
    this.destroyed = true;
  }
};
export const keymap = { of: (bindings) => ({ keymap: bindings }) };
export const lineNumbers = () => ({ lineNumbers: true });
export const highlightActiveLineGutter = () => ({ highlightActiveLineGutter: true });
export const drawSelection = () => ({ drawSelection: true });
`,
  "@codemirror/commands": `
export const defaultKeymap = [{ key: "Mod-a" }];
export const history = () => ({ history: true });
export const historyKeymap = [{ key: "Mod-z" }];
`,
  "@codemirror/language": `
export const syntaxHighlighting = (style) => ({ syntaxHighlighting: style });
export const HighlightStyle = { define: (specs) => ({ specs }) };
export const StreamLanguage = { define: (spec) => ({ language: spec, spec }) };
`,
  "@codemirror/lint": `
export const lintGutter = () => ({ lintGutter: true });
export const setDiagnostics = (state, diagnostics) => ({ diagnostics });
`,
  "@lezer/highlight": `
export const tags = {
  keyword: "keyword",
  typeName: "typeName",
  atom: "atom",
  number: "number",
  string: "string",
  variableName: "variableName",
  comment: "comment",
  docComment: "docComment",
  special: (tag) => "special(" + tag + ")",
  function: (tag) => "function(" + tag + ")",
};
`,
};

let cmStubsRegistered = false;

const CM_URLS = Object.fromEntries(
  Object.entries(CM_SOURCES).map(([name, source]) => [
    name,
    "data:text/javascript," + encodeURIComponent(source),
  ]),
);

// Redirects the CodeMirror packages so editor.js can run its logic in Node.
export function registerCodeMirrorStubs() {
  if (cmStubsRegistered) return;
  cmStubsRegistered = true;
  registerHooks({
    resolve(specifier, context, nextResolve) {
      if (Object.prototype.hasOwnProperty.call(CM_URLS, specifier)) {
        return { url: CM_URLS[specifier], shortCircuit: true };
      }
      return nextResolve(specifier, context);
    },
  });
}
