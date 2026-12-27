import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import { EventEmitter } from "node:events";

const require = createRequire(import.meta.url);
const Module = require("node:module");
const here = path.dirname(fileURLToPath(import.meta.url));
const extension = path.resolve(here, "..");
const repo = path.resolve(extension, "..", "..");
const realSetTimeout = globalThis.setTimeout;
const flush = () => new Promise((resolve) => realSetTimeout(resolve, 0));
const sleep = (ms) => new Promise((resolve) => realSetTimeout(resolve, ms));

function readJson(file) {
  return JSON.parse(readFileSync(path.join(extension, file), "utf8"));
}

const completions = require(path.join(extension, "completions.js"));

// ---------------------------------------------------------------------------
// Static contracts: manifest, language configuration, grammar, snippets
// ---------------------------------------------------------------------------

test("the manifest configuration and debugger defaults are complete", () => {
  const manifest = readJson("package.json");
  assert.equal(manifest.license, "Apache-2.0");
  assert.ok(manifest.engines?.vscode, "declares a VS Code engine");
  assert.ok(manifest.activationEvents.includes("onLanguage:lagom"));
  assert.ok(manifest.activationEvents.includes("onDebugResolve:lagom"));
  const properties = manifest.contributes.configuration.properties;
  assert.equal(properties["lagom.check.enabled"].type, "boolean");
  assert.equal(properties["lagom.check.enabled"].default, true);
  assert.equal(properties["lagom.check.path"].type, "string");
  assert.equal(properties["lagom.check.path"].default, "lagom");
  assert.equal(properties["lagom.check.debounce"].type, "number");
  assert.equal(properties["lagom.check.debounce"].default, 300);
  for (const prop of Object.values(properties)) {
    assert.ok(typeof prop.description === "string" && prop.description.length > 0);
  }
  const debuggerEntry = manifest.contributes.debuggers.find((entry) => entry.type === "lagom");
  assert.ok(debuggerEntry);
  assert.deepEqual(debuggerEntry.languages, ["lagom"]);
  const launch = debuggerEntry.configurationAttributes.launch;
  assert.deepEqual(launch.required, ["program"]);
  assert.equal(launch.properties.program.default, "${file}");
  assert.equal(launch.properties.stopOnEntry.default, false);
  assert.equal(launch.properties.stopOnEntry.type, "boolean");
  assert.deepEqual(debuggerEntry.initialConfigurations[0], {
    type: "lagom",
    request: "launch",
    name: "Debug Lagom program",
    program: "${file}",
    stopOnEntry: false,
  });
  assert.equal(manifest.contributes.languages[0].extensions[0], ".lagom");
  assert.equal(manifest.contributes.grammars[0].language, "lagom");
  assert.equal(manifest.contributes.snippets[0].language, "lagom");
});

test("the language configuration has comment, bracket, indent, and folding rules", () => {
  const config = JSON.parse(readFileSync(path.join(extension, "language-configuration.json"), "utf8"));
  assert.equal(config.comments.lineComment, "#");
  assert.deepEqual(config.brackets, [
    ["(", ")"],
    ["[", "]"],
    ["{", "}"],
  ]);
  const quotePair = config.autoClosingPairs.find((pair) => pair.open === '"');
  assert.deepEqual(quotePair, { open: '"', close: '"', notIn: ["string"] });
  assert.ok(config.autoClosingPairs.some((pair) => pair.open === "(" && pair.close === ")"));
  assert.ok(config.autoClosingPairs.some((pair) => pair.open === "[" && pair.close === "]"));
  const indent = new RegExp(config.indentationRules.increaseIndentPattern.pattern);
  for (const opener of [
    "function f",
    "structure s",
    "kind k",
    "class c",
    "interface i",
    "test \"t\"",
    "match x",
    "when something",
    "if x is greater than 1",
    "otherwise",
    "attempt f",
    "repeat 3 times using i",
    "repeat while x",
    "construction named",
    "if x then ",
  ]) {
    assert.equal(indent.test(opener), true, `indents after ${JSON.stringify(opener)}`);
  }
  assert.equal(indent.test("say \"hello\""), false);
  assert.equal(indent.test("make x equal to 1"), false);
  const start = new RegExp(config.folding.markers.start);
  const end = new RegExp(config.folding.markers.end);
  assert.equal(start.test("  # region notes"), true);
  assert.equal(end.test("# endregion"), true);
  assert.equal(start.test("# not a region"), false);
  assert.equal(config.folding.offSide, true);
});

test("the grammar's patterns compile, resolve, and match the language words", () => {
  const grammar = readJson("syntaxes/lagom.tmLanguage.json");
  assert.equal(grammar.scopeName, "source.lagom");
  assert.equal(grammar.name, "Lagom");
  assert.deepEqual(grammar.fileTypes, ["lagom"]);
  const includes = grammar.patterns.map((entry) => entry.include.slice(1));
  assert.deepEqual(includes, [
    "doc-comment",
    "comment",
    "string",
    "number",
    "type",
    "literal",
    "builtin",
    "keyword",
  ]);
  for (const include of includes) {
    assert.ok(grammar.repository[include], `${include} exists`);
  }
  const doc = new RegExp(grammar.repository["doc-comment"].match);
  const comment = new RegExp(grammar.repository.comment.match);
  assert.equal(doc.test("## Adds two numbers"), true);
  assert.equal(comment.test("# a note"), true);
  assert.equal(comment.test("say 1 # note"), true);
  const stringDef = grammar.repository.string;
  assert.equal(stringDef.begin, '"');
  assert.equal(stringDef.end, '"');
  assert.ok(stringDef.patterns.some((entry) => entry.include === "#escape"));
  assert.ok(stringDef.patterns.some((entry) => entry.include === "#interpolation"));
  const escape = new RegExp(grammar.repository.escape.match);
  assert.equal(escape.test("\\n"), true);
  assert.equal(escape.test("\\\""), true);
  const keyword = new RegExp(grammar.repository.keyword.match);
  assert.equal(keyword.test("is equal to"), true);
  assert.equal(keyword.test("answer"), false);
  const number = new RegExp(grammar.repository.number.match);
  assert.equal(number.test("42"), true);
  assert.equal(number.test("3.5"), true);
  const type = new RegExp(grammar.repository.type.match);
  assert.equal(type.test("a list of"), true);
  assert.equal(type.test("number"), true);
});

test("completions lists are unique, lowercase, and exclude words the student layer cannot say", () => {
  for (const [name, list] of [
    ["builtins", completions.builtins],
    ["types", completions.types],
    ["keywords", completions.keywords],
  ]) {
    assert.ok(Array.isArray(list) && list.length > 0, `${name} is not empty`);
    assert.equal(new Set(list).size, list.length, `${name} has a duplicate`);
    assert.ok(list.every((word) => typeof word === "string" && word.length > 0), `${name} entries`);
    assert.ok(list.every((word) => word === word.toLowerCase()), `${name} is lowercase`);
  }
  for (const forbidden of [
    "unsafe",
    "because",
    "shared",
    "guarded",
    "within",
    "owning",
    "owned",
    "borrowed",
    "export",
  ]) {
    for (const list of [completions.builtins, completions.types, completions.keywords]) {
      assert.ok(
        !list.some((word) => word.includes(forbidden)),
        `no completion contains ${forbidden}`,
      );
    }
  }
  assert.deepEqual(completions.triggerCharacters, "abcdefghijklmnopqrstuvwxyz".split(""));
});

test("snippets have unique prefixes, valid bodies, and descriptions", () => {
  const snippets = readJson("snippets/lagom.json");
  const names = Object.keys(snippets);
  assert.ok(names.length >= 10);
  const prefixes = names.map((name) => snippets[name].prefix);
  assert.equal(new Set(prefixes).size, prefixes.length, "duplicate snippet prefix");
  for (const [name, snippet] of Object.entries(snippets)) {
    assert.match(snippet.prefix, /^[a-z][a-z0-9-]*$/, `${name}: prefix shape`);
    assert.ok(Array.isArray(snippet.body) && snippet.body.length > 0, `${name}: body`);
    assert.ok(snippet.body.every((line) => typeof line === "string"), `${name}: body lines`);
    assert.ok(snippet.body.join("\n").includes("${"), `${name}: has a placeholder`);
    assert.ok(typeof snippet.description === "string" && snippet.description.length > 0, `${name}: description`);
  }
  assert.match(snippets.make.body.join("\n"), /make \$\{1:name\} equal to/);
  assert.match(snippets["make-changing"].body.join("\n"), /make changing/);
  assert.match(snippets.function.body.join("\n"), /takes /);
  assert.match(snippets.repeat.body.join("\n"), /repeat \$\{1:count\} times using/);
  assert.match(snippets["repeat-each"].body.join("\n"), /repeat for each/);
  assert.match(snippets.attempt.body.join("\n"), /attempt .* if it fails then/);
  assert.match(snippets.class.body.join("\n"), /class \$\{1:name\}/);
  assert.match(snippets.say.body.join("\n"), /say "/);
});

// ---------------------------------------------------------------------------
// Extension host simulation
// ---------------------------------------------------------------------------

class FakeChild extends EventEmitter {
  constructor() {
    super();
    this.stdout = new EventEmitter();
    this.stdin = {
      writes: [],
      write(chunk) {
        this.writes.push(Buffer.from(chunk));
        return true;
      },
    };
    this.killed = false;
  }
  kill() {
    this.killed = true;
  }
}

function makeFakeVscode({ config = {}, textDocuments = [], workspaceFolder = null } = {}) {
  const state = {
    outputLines: [],
    outputShown: false,
    outputDisposed: false,
    outputChannelName: null,
    providers: {},
    descriptorFactory: null,
    trackerFactory: null,
    completionTriggers: null,
    diagnosticsSet: [],
    collectionName: null,
    collectionDisposed: false,
    onDidOpen: null,
    onDidChange: null,
    onDidClose: null,
    workspaceFolder,
  };
  const values = { "check.enabled": true, "check.path": "lagom", "check.debounce": 0, ...config };

  class Disposable {
    constructor(fn) {
      this.fn = fn;
      this.disposed = false;
    }
    dispose() {
      if (this.disposed) return;
      this.disposed = true;
      this.fn?.();
    }
  }
  class Range {
    constructor(sl, sc, el, ec) {
      this.start = { line: sl, character: sc };
      this.end = { line: el, character: ec };
    }
  }
  class Position {
    constructor(line, character) {
      this.line = line;
      this.character = character;
    }
  }
  class Diagnostic {
    constructor(range, message, severity) {
      this.range = range;
      this.message = message;
      this.severity = severity;
      this.code = undefined;
      this.source = undefined;
    }
  }
  class Uri {
    constructor(raw, scheme, fsPath) {
      this.raw = raw;
      this.scheme = scheme;
      this.fsPath = fsPath;
      this.path = fsPath;
    }
    toString() {
      return this.raw;
    }
    static parse(str) {
      try {
        const url = new URL(str);
        return new Uri(str, url.protocol.replace(/:$/, ""), decodeURIComponent(url.pathname));
      } catch {
        const scheme = String(str).split(":")[0] ?? "";
        return new Uri(str, scheme, String(str));
      }
    }
  }
  class Location {
    constructor(uri, range) {
      this.uri = uri;
      this.range = range;
    }
  }
  class Hover {
    constructor(contents, range) {
      this.contents = contents;
      this.range = range;
    }
  }
  class MarkdownString {
    constructor(value) {
      this.value = value;
    }
  }
  class WorkspaceEdit {
    constructor() {
      this.edits = [];
    }
    replace(uri, range, newText) {
      this.edits.push({ uri, range, newText });
    }
  }
  class CompletionItem {
    constructor(label, kind) {
      this.label = label;
      this.kind = kind;
      this.detail = undefined;
    }
  }
  class DebugAdapterExecutable {
    constructor(command, args, options) {
      this.command = command;
      this.args = args;
      this.options = options;
    }
  }

  const vscode = {
    Disposable,
    Range,
    Position,
    Diagnostic,
    Uri,
    Location,
    Hover,
    MarkdownString,
    WorkspaceEdit,
    CompletionItem,
    DebugAdapterExecutable,
    DiagnosticSeverity: { Error: 0, Warning: 1, Information: 2, Hint: 3 },
    CompletionItemKind: { Function: 1, TypeParameter: 2, Keyword: 3 },
    window: {
      createOutputChannel(name) {
        state.outputChannelName = name;
        return {
          appendLine(line) {
            state.outputLines.push(line);
          },
          show() {
            state.outputShown = true;
          },
          dispose() {
            state.outputDisposed = true;
          },
        };
      },
    },
    workspace: {
      textDocuments,
      workspaceFolders: workspaceFolder ? [{ uri: { fsPath: workspaceFolder } }] : undefined,
      getConfiguration(section) {
        return {
          get(key, defaultValue) {
            if (section === "lagom" && Object.prototype.hasOwnProperty.call(values, key)) {
              return values[key];
            }
            return defaultValue;
          },
        };
      },
      getWorkspaceFolder() {
        return workspaceFolder ? { uri: { fsPath: workspaceFolder } } : undefined;
      },
      onDidOpenTextDocument(fn) {
        state.onDidOpen = fn;
        return new Disposable();
      },
      onDidChangeTextDocument(fn) {
        state.onDidChange = fn;
        return new Disposable();
      },
      onDidCloseTextDocument(fn) {
        state.onDidClose = fn;
        return new Disposable();
      },
    },
    debug: {
      registerDebugAdapterDescriptorFactory(type, factory) {
        state.descriptorFactory = { type, factory };
        return new Disposable();
      },
      registerDebugAdapterTrackerFactory(type, factory) {
        state.trackerFactory = { type, factory };
        return new Disposable();
      },
    },
    languages: {
      registerHoverProvider(language, provider) {
        state.providers.hover = { language, provider };
        return new Disposable();
      },
      registerDefinitionProvider(language, provider) {
        state.providers.definition = { language, provider };
        return new Disposable();
      },
      registerRenameProvider(language, provider) {
        state.providers.rename = { language, provider };
        return new Disposable();
      },
      registerReferenceProvider(language, provider) {
        state.providers.references = { language, provider };
        return new Disposable();
      },
      registerCompletionItemProvider(language, provider, ...triggers) {
        state.providers.completion = { language, provider };
        state.completionTriggers = triggers;
        return new Disposable();
      },
      createDiagnosticCollection(name) {
        state.collectionName = name;
        return {
          set(uri, diagnostics) {
            state.diagnosticsSet.push({ uri, diagnostics });
          },
          dispose() {
            state.collectionDisposed = true;
          },
        };
      },
    },
  };
  return { vscode, state };
}

function makeFakeChildProcess() {
  const state = { spawnCalls: [], child: null, execCalls: [], execHandler: null };
  return {
    state,
    module: {
      spawn(command, args, options) {
        state.spawnCalls.push({ command, args, options });
        state.child = new FakeChild();
        return state.child;
      },
      execFile(command, args, options, callback) {
        state.execCalls.push({ command, args, options });
        state.execHandler?.(command, args, options, callback);
      },
    },
  };
}

function loadExtension(options = {}) {
  const fake = makeFakeVscode(options);
  const cp = makeFakeChildProcess();
  const modulePath = require.resolve(path.join(extension, "extension.js"));
  delete require.cache[modulePath];
  const originalLoad = Module._load;
  Module._load = function (request, parent, isMain) {
    if (request === "vscode") return fake.vscode;
    if (request === "child_process") return cp.module;
    return originalLoad.apply(this, arguments);
  };
  let ext;
  try {
    ext = require(modulePath);
  } finally {
    Module._load = originalLoad;
  }
  return { ext, vscode: fake.vscode, state: fake.state, cp };
}

async function withExtension(options, fn) {
  const originalSetTimeout = globalThis.setTimeout;
  globalThis.setTimeout = (callback, ms, ...args) => {
    const timer = originalSetTimeout(callback, ms, ...args);
    timer.unref?.();
    return timer;
  };
  const hadRoot = Object.prototype.hasOwnProperty.call(globalThis, "workspaceRoot");
  const previousRoot = globalThis.workspaceRoot;
  if ("workspaceRoot" in options) {
    globalThis.workspaceRoot = options.workspaceRoot;
  } else {
    globalThis.workspaceRoot = () => options.workspaceFolder ?? "/workspace-test";
  }
  const rootValue = globalThis.workspaceRoot();
  const loadOptions = {
    ...options,
    workspaceFolder: "workspaceFolder" in options ? options.workspaceFolder : rootValue,
  };
  try {
    const loaded = loadExtension(loadOptions);
    return await fn(loaded);
  } finally {
    globalThis.setTimeout = originalSetTimeout;
    if (hadRoot) globalThis.workspaceRoot = previousRoot;
    else delete globalThis.workspaceRoot;
    delete require.cache[require.resolve(path.join(extension, "extension.js"))];
  }
}

function frame(message) {
  const body = Buffer.from(JSON.stringify(message), "utf8");
  return Buffer.concat([
    Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, "utf8"),
    body,
  ]);
}

function parseFrames(child) {
  const buffer = Buffer.concat(child.stdin.writes);
  const messages = [];
  let at = 0;
  while (at < buffer.length) {
    const split = buffer.indexOf("\r\n\r\n", at);
    assert.ok(split >= 0, "a written message has complete headers");
    const head = buffer.slice(at, split).toString("utf8");
    const match = /content-length:\s*(\d+)/i.exec(head);
    assert.ok(match, `written headers carry Content-Length: ${head}`);
    const length = Number(match[1]);
    const body = buffer.slice(split + 4, split + 4 + length).toString("utf8");
    messages.push(JSON.parse(body));
    at = split + 4 + length;
  }
  return messages;
}

function makeDoc({
  uri = "file:///workspace/a.lagom",
  scheme = "file",
  fsPath = "/workspace/a.lagom",
  languageId = "lagom",
  version = 1,
  text = "say 1\n",
  word = null,
  validPosition = () => true,
} = {}) {
  return {
    uri: {
      raw: uri,
      scheme,
      fsPath,
      toString() {
        return this.raw;
      },
    },
    languageId,
    version,
    getText(range) {
      if (range === undefined) return text;
      if (range === null) return undefined;
      return range.text ?? text;
    },
    getWordRangeAtPosition() {
      return word ? { text: word } : null;
    },
    isValidPosition(position) {
      return validPosition(position);
    },
  };
}

async function activateReady(loaded) {
  const context = { subscriptions: [] };
  loaded.ext.activate(context);
  const child = loaded.cp.state.child;
  const initialize = parseFrames(child).find((msg) => msg.method === "initialize");
  assert.ok(initialize, "activate must send an initialize request to the language server");
  child.stdout.emit("data", frame({ jsonrpc: "2.0", id: initialize.id, result: { capabilities: {} } }));
  await flush();
  return { context, child, initialized: true };
}

async function stopServer(child) {
  child.emit("exit", { code: 1 });
  await flush();
}

function requestsOf(child, method) {
  return parseFrames(child).filter((msg) => msg.method === method);
}

function lastRequest(child, method) {
  const found = requestsOf(child, method);
  assert.ok(found.length > 0, `request ${method} was sent`);
  return found[found.length - 1];
}

function respond(child, request, result) {
  child.stdout.emit("data", frame({ jsonrpc: "2.0", id: request.id, result }));
}

function respondError(child, request, message) {
  child.stdout.emit(
    "data",
    frame({ jsonrpc: "2.0", id: request.id, error: { message } }),
  );
}

// Compare the range's fields without depending on the fake class prototype.
function plainRange(range) {
  return {
    start: { line: range.start.line, character: range.start.character },
    end: { line: range.end.line, character: range.end.character },
  };
}

// ---------------------------------------------------------------------------
// Dynamic extension tests
// ---------------------------------------------------------------------------

test("activate wires providers, debug factories, the output channel, and spawns the server", async () => {
  await withExtension({ config: { "check.path": "/custom/lagom" } }, async ({ ext, state, cp }) => {
    const context = { subscriptions: [] };
    ext.activate(context);
    assert.equal(state.outputChannelName, "Lagom");
    assert.ok(context.subscriptions.length >= 8, "registers disposable subscriptions");
    assert.equal(state.providers.hover.language, "lagom");
    assert.equal(state.providers.definition.language, "lagom");
    assert.equal(state.providers.rename.language, "lagom");
    assert.equal(state.providers.references.language, "lagom");
    assert.equal(state.providers.completion.language, "lagom");
    assert.equal(state.descriptorFactory.type, "lagom");
    assert.equal(state.trackerFactory.type, "lagom");
    assert.equal(cp.state.spawnCalls.length, 1);
    assert.deepEqual(cp.state.spawnCalls[0], {
      command: "/custom/lagom",
      args: ["lsp"],
      options: { cwd: "/workspace-test" },
    });
    assert.equal(state.onDidOpen !== null, true);
    assert.equal(state.onDidChange !== null, true);
    assert.equal(state.onDidClose !== null, true);
  });
});

test("the spawn cwd is undefined when the workspace root is null", async () => {
  await withExtension({ workspaceRoot: () => null }, async ({ ext, cp }) => {
    ext.activate({ subscriptions: [] });
    assert.equal(cp.state.spawnCalls[0].options.cwd, undefined);
  });
});

test("initialize handshake opens only Lagom documents and announces initialized", async (t) => {
  const lagomDoc = makeDoc({ uri: "file:///w/a.lagom", fsPath: "/w/a.lagom", text: "say 1\n" });
  const otherDoc = makeDoc({
    uri: "file:///w/b.txt",
    fsPath: "/w/b.txt",
    languageId: "plaintext",
    text: "hi\n",
  });
  await withExtension({ textDocuments: [lagomDoc, otherDoc] }, async ({ ext, cp }) => {
    const { child, initialized } = await activateReady({ ext, cp });
    const messages = parseFrames(child);
    assert.equal(messages[0].method, "initialize");
    assert.deepEqual(messages[0].params, { capabilities: {} });
    assert.equal(messages[1].jsonrpc, "2.0");
    assert.equal(messages[1].method, "initialized");
    assert.deepEqual(messages[1].params, {});
    assert.equal("id" in messages[1], false);
    const opens = messages.filter((msg) => msg.method === "textDocument/didOpen");
    assert.equal(opens.length, 1);
    assert.deepEqual(opens[0].params, {
      textDocument: {
        uri: "file:///w/a.lagom",
        languageId: "lagom",
        version: 1,
        text: "say 1\n",
      },
    });
  });
});

test("server framing handles split chunks, invalid JSON, and unknown ids before resolving a request", async (t) => {
  await withExtension({}, async ({ ext, state, vscode, cp }) => {
    const context = { subscriptions: [] };
    ext.activate(context);
    const child = cp.state.child;
    const initialize = parseFrames(child).find((msg) => msg.method === "initialize");
    assert.ok(initialize, "activate must send an initialize request");

    // Deliver the initialize reply across three chunks: headers, blank line, body.
    const full = frame({ jsonrpc: "2.0", id: initialize.id, result: { capabilities: {} } });
    const headerEnd = full.indexOf("\r\n\r\n") + 4;
    const half = Math.floor((headerEnd + full.length) / 2);
    child.stdout.emit("data", full.slice(0, headerEnd - 2));
    assert.equal(parseFrames(child).length, 1, "the request was written; nothing answered yet");
    await flush();
    child.stdout.emit("data", full.slice(headerEnd - 2, half));
    child.stdout.emit("data", full.slice(half));
    await flush();
    await flush();
    assert.ok(parseFrames(child).some((msg) => msg.method === "initialized"), "chunked reply parsed");

    const doc = makeDoc({ word: "age" });
    const hoverPromise = state.providers.hover.provider.provideHover(doc, { line: 0, character: 0 });
    const request = lastRequest(child, "textDocument/hover");

    // A malformed frame and a response for another id must not settle the request.
    child.stdout.emit("data", frame("not json"));
    child.stdout.emit("data", frame({ jsonrpc: "2.0", id: 999, result: { contents: { value: "wrong" } } }));
    await flush();
    let settled = false;
    hoverPromise.then(() => {
      settled = true;
    });
    await flush();
    assert.equal(settled, false);

    const reply = frame({
      jsonrpc: "2.0",
      id: request.id,
      result: {
        contents: { value: "`age`: number" },
        range: { start: { line: 0, character: 0 }, end: { line: 0, character: 3 } },
      },
    });
    child.stdout.emit("data", reply.slice(0, 10));
    child.stdout.emit("data", reply.slice(10));
    const hover = await hoverPromise;
    assert.equal(hover.contents.value, "`age`: number");
    assert.deepEqual(plainRange(hover.range), { start: { line: 0, character: 0 }, end: { line: 0, character: 3 } });
    assert.ok(hover instanceof vscode.Hover);
  });
});

test("publishDiagnostics maps severities, ranges, codes, and ignores malformed params", async (t) => {
  await withExtension({}, async ({ ext, state, vscode, cp }) => {
    const { child, initialized } = await activateReady({ ext, cp });
    const params = {
      uri: "file:///a.lagom",
      diagnostics: [
        {
          range: { start: { line: 1, character: 2 }, end: { line: 1, character: 4 } },
          message: "error one",
          severity: 1,
          code: "E1",
        },
        {
          range: { start: { line: 2, character: 0 }, end: { line: 2, character: 3 } },
          message: "warning one",
          severity: 2,
          code: "W1",
        },
        {
          range: { start: { line: 3, character: 1 }, end: { line: 3, character: 2 } },
          message: "info one",
          severity: 3,
          code: "N1",
        },
        {
          range: { start: { line: 4, character: 0 }, end: { line: 4, character: 1 } },
          message: "unknown severity",
          severity: 7,
        },
      ],
    };
    child.stdout.emit("data", frame({ jsonrpc: "2.0", method: "textDocument/publishDiagnostics", params }));
    assert.equal(state.diagnosticsSet.length, 1);
    const entry = state.diagnosticsSet[0];
    assert.equal(entry.uri.toString(), "file:///a.lagom");
    assert.ok(entry.uri instanceof vscode.Uri);
    assert.equal(entry.diagnostics.length, 4);
    assert.deepEqual(plainRange(entry.diagnostics[0].range), {
      start: { line: 1, character: 2 },
      end: { line: 1, character: 4 },
    });
    assert.equal(entry.diagnostics[0].message, "error one");
    assert.equal(entry.diagnostics[0].severity, vscode.DiagnosticSeverity.Error);
    assert.equal(entry.diagnostics[0].code, "E1");
    assert.equal(entry.diagnostics[0].source, "Lagom");
    assert.equal(entry.diagnostics[1].severity, vscode.DiagnosticSeverity.Warning);
    assert.equal(entry.diagnostics[2].severity, vscode.DiagnosticSeverity.Information);
    assert.equal(entry.diagnostics[3].severity, vscode.DiagnosticSeverity.Error);
    assert.equal(entry.diagnostics[3].code, undefined);

    // Malformed params are ignored.
    child.stdout.emit("data", frame({ jsonrpc: "2.0", method: "textDocument/publishDiagnostics", params: null }));
    child.stdout.emit("data", frame({ jsonrpc: "2.0", method: "textDocument/publishDiagnostics", params: {} }));
    assert.equal(state.diagnosticsSet.length, 1);
    // A document with no diagnostic list publishes an empty collection.
    child.stdout.emit(
      "data",
      frame({ jsonrpc: "2.0", method: "textDocument/publishDiagnostics", params: { uri: "file:///b.lagom" } }),
    );
    assert.equal(state.diagnosticsSet.length, 2);
    assert.deepEqual(state.diagnosticsSet[1].diagnostics, []);
  });
});

test("hover uses the server result and falls back to the word preview on error or when offline", async (t) => {
  await withExtension({}, async ({ ext, state, vscode, cp }) => {
    const { child, initialized } = await activateReady({ ext, cp });
    const doc = makeDoc({ uri: "file:///w/a.lagom", word: "score" });

    const first = state.providers.hover.provider.provideHover(doc, { line: 2, character: 3 });
    const request = lastRequest(child, "textDocument/hover");
    assert.deepEqual(request.params, {
      textDocument: { uri: "file:///w/a.lagom" },
      position: { line: 2, character: 3 },
    });
    respond(child, request, {
      contents: { value: "`score`: number" },
      range: { start: { line: 2, character: 0 }, end: { line: 2, character: 5 } },
    });
    const hover = await first;
    assert.ok(hover instanceof vscode.Hover);
    assert.ok(hover.contents instanceof vscode.MarkdownString);
    assert.equal(hover.contents.value, "`score`: number");
    assert.deepEqual(plainRange(hover.range), { start: { line: 2, character: 0 }, end: { line: 2, character: 5 } });

    // Null result means no hover.
    const second = state.providers.hover.provider.provideHover(doc, { line: 0, character: 0 });
    respond(child, lastRequest(child, "textDocument/hover"), null);
    assert.equal(await second, null);

    // An error falls back to the word preview.
    const third = state.providers.hover.provider.provideHover(doc, { line: 0, character: 0 });
    respondError(child, lastRequest(child, "textDocument/hover"), "hover failed");
    const fallback = await third;
    assert.ok(fallback instanceof vscode.Hover);
    assert.equal(
      fallback.contents,
      "`score` — build the compiler for full types (`cargo install --path crates/lagom_cli`).",
    );

    // No word under the cursor means no fallback hover.
    const noWordDoc = makeDoc({ word: null });
    const fourth = state.providers.hover.provider.provideHover(noWordDoc, { line: 0, character: 0 });
    respondError(child, lastRequest(child, "textDocument/hover"), "still failing");
    assert.equal(await fourth, null);

    // After the server stops, hover answers synchronously from the fallback.
    child.emit("exit", { code: 1 });
    await flush();
    const offline = state.providers.hover.provider.provideHover(doc, { line: 0, character: 0 });
    assert.ok(offline instanceof vscode.Hover);
    assert.match(offline.contents, /^`score` — build the compiler/);
  });
});

test("definition and references convert server ranges and degrade on null or errors", async (t) => {
  await withExtension({}, async ({ ext, state, vscode, cp }) => {
    const { child, initialized } = await activateReady({ ext, cp });
    const doc = makeDoc({ uri: "file:///w/a.lagom" });
    const position = { line: 1, character: 4 };

    const defPromise = state.providers.definition.provider.provideDefinition(doc, position);
    const defRequest = lastRequest(child, "textDocument/definition");
    assert.deepEqual(defRequest.params, {
      textDocument: { uri: "file:///w/a.lagom" },
      position,
    });
    respond(child, defRequest, {
      uri: "file:///w/b.lagom",
      range: { start: { line: 3, character: 1 }, end: { line: 3, character: 7 } },
    });
    const definitions = await defPromise;
    assert.equal(definitions.length, 1);
    assert.ok(definitions[0] instanceof vscode.Location);
    assert.equal(definitions[0].uri.toString(), "file:///w/b.lagom");
    assert.deepEqual(plainRange(definitions[0].range), {
      start: { line: 3, character: 1 },
      end: { line: 3, character: 7 },
    });

    const noDef = state.providers.definition.provider.provideDefinition(doc, position);
    respond(child, lastRequest(child, "textDocument/definition"), null);
    assert.deepEqual(await noDef, []);

    const failingDef = state.providers.definition.provider.provideDefinition(doc, position);
    respondError(child, lastRequest(child, "textDocument/definition"), "def failed");
    assert.equal(await failingDef, null);

    const refPromise = state.providers.references.provider.provideReferences(doc, position, {
      includeDeclaration: true,
    });
    const refRequest = lastRequest(child, "textDocument/references");
    assert.deepEqual(refRequest.params, {
      textDocument: { uri: "file:///w/a.lagom" },
      position,
      context: { includeDeclaration: true },
    });
    respond(child, refRequest, [
      {
        uri: "file:///w/a.lagom",
        range: { start: { line: 0, character: 0 }, end: { line: 0, character: 4 } },
      },
      {
        uri: "file:///w/b.lagom",
        range: { start: { line: 5, character: 2 }, end: { line: 5, character: 6 } },
      },
    ]);
    const references = await refPromise;
    assert.equal(references.length, 2);
    assert.ok(references.every((location) => location instanceof vscode.Location));
    assert.equal(references[1].uri.toString(), "file:///w/b.lagom");
    assert.deepEqual(references[1].range.start, { line: 5, character: 2 });

    const nullRefs = state.providers.references.provider.provideReferences(doc, position, {
      includeDeclaration: false,
    });
    assert.equal(lastRequest(child, "textDocument/references").params.context.includeDeclaration, false);
    respond(child, lastRequest(child, "textDocument/references"), null);
    assert.deepEqual(await nullRefs, []);

    const badRefs = state.providers.references.provider.provideReferences(doc, position, {
      includeDeclaration: false,
    });
    respondError(child, lastRequest(child, "textDocument/references"), "refs failed");
    assert.equal(await badRefs, null);

    // Offline providers return null rather than throwing.
    child.emit("exit", { code: 1 });
    await flush();
    assert.equal(state.providers.definition.provider.provideDefinition(doc, position), null);
    assert.equal(
      state.providers.references.provider.provideReferences(doc, position, { includeDeclaration: true }),
      null,
    );
  });
});

test("rename builds a workspace edit, returns null without changes, and reports errors", async (t) => {
  await withExtension({}, async ({ ext, state, vscode, cp }) => {
    const { child, initialized } = await activateReady({ ext, cp });
    const doc = makeDoc({ uri: "file:///w/a.lagom" });
    const position = { line: 0, character: 5 };

    const promise = state.providers.rename.provider.provideRenameEdits(doc, position, "new name");
    const request = lastRequest(child, "textDocument/rename");
    assert.deepEqual(request.params, {
      textDocument: { uri: "file:///w/a.lagom" },
      position,
      newName: "new name",
    });
    respond(child, request, {
      changes: {
        "file:///w/a.lagom": [
          {
            range: { start: { line: 0, character: 4 }, end: { line: 0, character: 8 } },
            newText: "new name",
          },
          {
            range: { start: { line: 2, character: 1 }, end: { line: 2, character: 5 } },
            newText: "new name",
          },
        ],
        "file:///w/b.lagom": [
          {
            range: { start: { line: 1, character: 0 }, end: { line: 1, character: 4 } },
            newText: "new name",
          },
        ],
      },
    });
    const edit = await promise;
    assert.ok(edit instanceof vscode.WorkspaceEdit);
    assert.equal(edit.edits.length, 3);
    assert.equal(edit.edits[0].uri.toString(), "file:///w/a.lagom");
    assert.ok(edit.edits[0].uri instanceof vscode.Uri);
    assert.deepEqual(edit.edits[0].range.start, { line: 0, character: 4 });
    assert.equal(edit.edits[0].newText, "new name");
    assert.equal(edit.edits[2].uri.toString(), "file:///w/b.lagom");

    const noChange = state.providers.rename.provider.provideRenameEdits(doc, position, "x");
    respond(child, lastRequest(child, "textDocument/rename"), { changes: null });
    assert.equal(await noChange, null);

    const empty = state.providers.rename.provider.provideRenameEdits(doc, position, "x");
    respond(child, lastRequest(child, "textDocument/rename"), {});
    assert.equal(await empty, null);

    const failed = state.providers.rename.provider.provideRenameEdits(doc, position, "x");
    respondError(child, lastRequest(child, "textDocument/rename"), "that name is reserved");
    await assert.rejects(failed, { message: "that name is reserved" });

    child.emit("exit", { code: 1 });
    await flush();
    assert.throws(
      () => state.providers.rename.provider.provideRenameEdits(doc, position, "x"),
      { message: "the Lagom language server is not running." },
    );
  });
});

test("the completion provider returns builtins, types, then keywords with labels and kinds", async () => {
  await withExtension({}, async ({ ext, state, cp }) => {
    await activateReady({ ext, cp });
    const items = state.providers.completion.provider.provideCompletionItems();
    assert.equal(items.length, completions.builtins.length + completions.types.length + completions.keywords.length);
    assert.deepEqual(
      items.map((item) => item.label),
      [...completions.builtins, ...completions.types, ...completions.keywords],
    );
    assert.ok(items.every((item) => item.detail === "Lagom"));
    const b = completions.builtins.length;
    const t = completions.types.length;
    assert.ok(items.slice(0, b).every((item) => item.kind === 1));
    assert.ok(items.slice(b, b + t).every((item) => item.kind === 2));
    assert.ok(items.slice(b + t).every((item) => item.kind === 3));
    assert.deepEqual(state.completionTriggers, completions.triggerCharacters);
  });
});

test("the debugger factories use the configured binary and forward teaching events", async () => {
  await withExtension(
    { config: { "check.path": "/debug/lagom" }, workspaceRoot: () => "/debug/ws" },
    async ({ ext, state }) => {
      ext.activate({ subscriptions: [] });
      const descriptor = state.descriptorFactory.factory.createDebugAdapterDescriptor();
      assert.ok(descriptor.command === "/debug/lagom");
      assert.deepEqual(descriptor.args, ["debug", "--dap"]);
      assert.deepEqual(descriptor.options, { cwd: "/debug/ws" });

      const tracker = state.trackerFactory.factory.createDebugAdapterTracker();
      tracker.onDidSendMessage({ type: "event", event: "lagom/teaching", body: { text: "x = 1" } });
      tracker.onDidSendMessage({ type: "event", event: "lagom/teaching", body: { text: "" } });
      tracker.onDidSendMessage({ type: "event", event: "lagom/teaching", body: {} });
      tracker.onDidSendMessage({ type: "response", event: "lagom/teaching", body: { text: "no" } });
      tracker.onDidSendMessage({ type: "event", event: "output", body: { text: "no" } });
      tracker.onDidSendMessage({});
      const teaching = state.outputLines.filter((line) => line.startsWith("[debug] "));
      assert.deepEqual(teaching, ["[debug] x = 1"]);
    },
  );
});

test("didChange sends the minimal single ranged diff for insertion, deletion, multiline insert, and no-op", async (t) => {
  const cases = [
    {
      name: "insert char",
      before: "make x equal to 1\n",
      after: "make x equal to 12\n",
      change: {
        range: { start: { line: 0, character: 17 }, end: { line: 0, character: 17 } },
        text: "2",
      },
    },
    {
      name: "delete middle",
      before: "abcdef",
      after: "abef",
      change: { range: { start: { line: 0, character: 2 }, end: { line: 0, character: 4 } }, text: "" },
    },
    {
      name: "insert line",
      before: "a\nb\n",
      after: "a\nX\nb\n",
      change: { range: { start: { line: 1, character: 0 }, end: { line: 1, character: 0 } }, text: "X\n" },
    },
    {
      name: "no change",
      before: "say 1\n",
      after: "say 1\n",
      change: { text: "" },
    },
  ];
  for (const c of cases) {
    const initial = makeDoc({ uri: "file:///w/diff.lagom", fsPath: "/w/diff.lagom", text: c.before, version: 1 });
    await withExtension({ textDocuments: [initial] }, async ({ ext, state, cp }) => {
      const { child } = await activateReady({ ext, cp });
      const next = makeDoc({ uri: "file:///w/diff.lagom", fsPath: "/w/diff.lagom", text: c.after, version: 2 });
      state.onDidChange({ document: next });
      const changes = requestsOf(child, "textDocument/didChange");
      assert.equal(changes.length, 1, c.name);
      assert.deepEqual(changes[0].params, {
        textDocument: { uri: "file:///w/diff.lagom", version: 2 },
        contentChanges: [c.change],
      });
    });
  }
});

test("didChange ignores other languages and untitled documents, and tracks didClose", async (t) => {
  const initial = makeDoc({ uri: "file:///w/track.lagom", fsPath: "/w/track.lagom", text: "say 1\n", version: 1 });
  await withExtension({ textDocuments: [initial] }, async ({ ext, state, cp }) => {
    const { child, initialized } = await activateReady({ ext, cp });
    const framesBefore = parseFrames(child).length;
    state.onDidChange({
      document: makeDoc({ uri: "file:///w/other.txt", fsPath: "/w/other.txt", languageId: "plaintext" }),
    });
    state.onDidChange({
      document: makeDoc({ uri: "untitled:Untitled-1", scheme: "untitled", fsPath: "Untitled-1", text: "x" }),
    });
    assert.equal(parseFrames(child).length, framesBefore, "ignored changes send nothing");

    state.onDidClose(initial);
    const closes = requestsOf(child, "textDocument/didClose");
    assert.equal(closes.length, 1);
    assert.deepEqual(closes[0].params, { textDocument: { uri: "file:///w/track.lagom" } });

    // After closing, a change is no longer synchronized; it schedules a fallback check instead.
    state.onDidClose(initial);
    assert.equal(requestsOf(child, "textDocument/didClose").length, 2);
  });
});

test("didOpen tracks file documents, ignores untitled ones for the server, and uses fallback when offline", async (t) => {
  await withExtension({}, async ({ ext, state, cp }) => {
    const { child, initialized } = await activateReady({ ext, cp });
    const fileDoc = makeDoc({ uri: "file:///w/open.lagom", fsPath: "/w/open.lagom", text: "say 1\n", version: 1 });
    state.onDidOpen(fileDoc);
    const opens = requestsOf(child, "textDocument/didOpen");
    assert.equal(opens.length, 1);
    assert.equal(opens[0].params.textDocument.uri, "file:///w/open.lagom");

    state.onDidOpen(makeDoc({ uri: "file:///w/plain.txt", fsPath: "/w/plain.txt", languageId: "plaintext" }));
    state.onDidOpen(makeDoc({ uri: "untitled:Untitled-2", scheme: "untitled", fsPath: "Untitled-2" }));
    assert.equal(requestsOf(child, "textDocument/didOpen").length, 1);

    child.emit("exit", { code: 1 });
    await flush();
    const offlineDoc = makeDoc({ uri: "file:///w/offline.lagom", fsPath: "/w/offline.lagom", text: "say 2\n" });
    state.onDidOpen(offlineDoc);
    await sleep(10);
    assert.equal(cp.state.execCalls.length, 1, "offline open schedules the fallback check");
    assert.deepEqual(cp.state.execCalls[0].args, ["check", "/w/offline.lagom", "--json"]);
  });
});

test("a server failure stops the client, logs once, and deactivate disposes the collection", async (t) => {
  await withExtension({}, async ({ ext, state, cp }) => {
    const { context, child, initialized } = await activateReady({ ext, cp });
    assert.equal(state.outputLines.length, 0);
    child.emit("error", new Error("spawn failed"));
    assert.equal(child.killed, true);
    assert.equal(state.outputLines.length, 1);
    assert.match(state.outputLines[0], /the language server stopped: spawn failed/);
    assert.match(state.outputLines[0], /falling back to `lagom check --json` diagnostics/);

    // The exit event after the error must not log a second time.
    child.emit("exit", { code: 1 });
    assert.equal(state.outputLines.length, 1);

    // Publishing creates the collection; deactivate disposes it exactly once.
    child.stdout.emit(
      "data",
      frame({
        jsonrpc: "2.0",
        method: "textDocument/publishDiagnostics",
        params: { uri: "file:///a.lagom", diagnostics: [] },
      }),
    );
    assert.equal(state.collectionName, "Lagom");
    assert.equal(state.collectionDisposed, false);
    ext.deactivate();
    assert.equal(state.collectionDisposed, true);
    assert.doesNotThrow(() => ext.deactivate());

    // Disposing the subscriptions stops the client and the output channel.
    for (const subscription of context.subscriptions) subscription.dispose();
    assert.equal(state.outputDisposed, true);
    assert.equal(child.killed, true);
  });
});

test("the fallback check runs the configured binary, maps diagnostics, and respects positions", async () => {
  await withExtension(
    {
      config: { "check.path": "/opt/lagom", "check.debounce": 0 },
      workspaceFolder: "/project/root",
    },
    async ({ ext, state, cp }) => {
      const { child } = await activateReady({ ext, cp });
      await stopServer(child);
      let callback = null;
      cp.state.execHandler = (command, args, options, cb) => {
        callback = cb;
      };
      const doc = makeDoc({
        uri: "file:///project/root/a.lagom",
        fsPath: "/project/root/a.lagom",
        text: "say 1\nsay 2\n",
        validPosition: (position) => position.line < 4,
      });
      state.onDidChange({ document: doc, contentChanges: [{ text: "x" }] });
      await sleep(10);
      assert.equal(cp.state.execCalls.length, 1);
      const call = cp.state.execCalls[0];
      assert.equal(call.command, "/opt/lagom");
      assert.deepEqual(call.args, ["check", "/project/root/a.lagom", "--json"]);
      assert.deepEqual(call.options, { cwd: "/project/root", maxBuffer: 10 * 1024 * 1024 });

      assert.equal(typeof callback, "function");
      callback(
        null,
        JSON.stringify({
          diagnostics: [
            {
              line: 2,
              column: 3,
              endLine: 2,
              endColumn: 5,
              message: "bad",
              severity: "warning",
              code: "E1",
              fix: "write x",
            },
            {
              line: 1,
              column: 1,
              endLine: 1,
              endColumn: 2,
              message: "a note",
              severity: "note",
              code: "E2",
            },
            {
              line: 1,
              column: 1,
              endLine: 1,
              endColumn: 2,
              message: "an error",
              severity: "error",
              code: "E3",
            },
            {
              line: 1,
              column: 1,
              endLine: 1,
              endColumn: 2,
              message: "unknown severity",
              severity: "other",
              code: "E4",
            },
            {
              line: 6,
              column: 1,
              endLine: 7,
              endColumn: 1,
              message: "past the end",
              severity: "error",
              code: "E5",
            },
            {
              line: 0,
              column: 0,
              endLine: 0,
              endColumn: 0,
              message: "zero",
              severity: "error",
              code: "E6",
            },
          ],
        }),
        "",
      );
      assert.equal(state.diagnosticsSet.length, 1);
      const entry = state.diagnosticsSet[state.diagnosticsSet.length - 1];
      assert.equal(entry.uri.toString(), "file:///project/root/a.lagom");
      const [warn, note, err, unknown, invalid, zero] = entry.diagnostics;
      assert.deepEqual(plainRange(warn.range), {
        start: { line: 1, character: 2 },
        end: { line: 1, character: 4 },
      });
      assert.equal(warn.message, "bad\n\nTo fix, write: write x");
      assert.equal(warn.severity, 1, "warning maps to DiagnosticSeverity.Warning");
      assert.equal(warn.code, "E1");
      assert.equal(warn.source, "Lagom");
      assert.equal(note.message, "a note");
      assert.equal(note.severity, 2, "note maps to Information");
      assert.equal(err.severity, 0);
      assert.equal(unknown.severity, 0);
      assert.equal(invalid.message, "past the end");
      assert.deepEqual(plainRange(invalid.range), {
        start: { line: 0, character: 0 },
        end: { line: 0, character: 1 },
      });
      assert.deepEqual(plainRange(zero.range), {
        start: { line: 0, character: 0 },
        end: { line: 0, character: 0 },
      });
      // With no workspace folder, the cwd is the file's directory.
      assert.ok(child);
    },
  );
});

test("the fallback check skips when disabled and uses the file's directory without a workspace", async () => {
  await withExtension(
    { config: { "check.enabled": false, "check.debounce": 0 } },
    async ({ ext, state, cp }) => {
      const { child } = await activateReady({ ext, cp });
      await stopServer(child);
      state.onDidChange({
        document: makeDoc({ uri: "file:///tmp/a.lagom", fsPath: "/tmp/a.lagom" }),
      });
      await sleep(10);
      assert.equal(cp.state.execCalls.length, 0, "disabled checking does not spawn lagom check");
    },
  );
  await withExtension(
    { config: { "check.debounce": 0 }, workspaceFolder: null },
    async ({ ext, state, cp }) => {
      const { child } = await activateReady({ ext, cp });
      await stopServer(child);
      state.onDidChange({
        document: makeDoc({ uri: "file:///tmp/dir/a.lagom", fsPath: "/tmp/dir/a.lagom" }),
      });
      await sleep(10);
      assert.equal(cp.state.execCalls.length, 1);
      assert.equal(cp.state.execCalls[0].options.cwd, "/tmp/dir");
    },
  );
});

test("the fallback check logs ENOENT, JSON parse errors with stderr, and still publishes on other errors", async () => {
  await withExtension(
    { config: { "check.path": "/missing/lagom", "check.debounce": 0 } },
    async ({ ext, state, cp }) => {
      const { child } = await activateReady({ ext, cp });
      await stopServer(child);
      const doc = makeDoc({ uri: "file:///tmp/a.lagom", fsPath: "/tmp/a.lagom" });
      const trigger = () => state.onDidChange({ document: doc });

      // ENOENT: logs the missing binary and shows the output channel.
      cp.state.execHandler = (command, args, options, callback) => {
        callback({ code: "ENOENT" }, "", "");
      };
      trigger();
      await sleep(10);
      assert.equal(state.diagnosticsSet.length, 0);
      assert.equal(state.outputShown, true);
      assert.ok(
        state.outputLines.some((line) => line.includes('the `lagom` binary was not found at "/missing/lagom"')),
        JSON.stringify(state.outputLines),
      );

      // Invalid JSON: logs the parse error and stderr, publishes nothing.
      const before = state.diagnosticsSet.length;
      cp.state.execHandler = (command, args, options, callback) => {
        callback(null, "{not json", "stderr detail");
      };
      trigger();
      await sleep(10);
      assert.equal(state.diagnosticsSet.length, before);
      assert.ok(
        state.outputLines.some(
          (line) => line.includes("could not parse `lagom check --json` output") && line.includes("stderr detail"),
        ),
        JSON.stringify(state.outputLines),
      );

      // Invalid JSON without stderr omits the trailing stderr section.
      cp.state.execHandler = (command, args, options, callback) => {
        callback(null, "still bad", "");
      };
      trigger();
      await sleep(10);
      const parseLine = state.outputLines.filter((line) => line.includes("could not parse"));
      assert.equal(parseLine.length, 2);
      assert.ok(!parseLine[parseLine.length - 1].includes("stderr detail"));

      // A non-ENOENT process error with JSON on stdout still publishes.
      cp.state.execHandler = (command, args, options, callback) => {
        callback(
          { code: "EACCES" },
          JSON.stringify({
            diagnostics: [
              {
                line: 1,
                column: 1,
                endLine: 1,
                endColumn: 2,
                message: "still shown",
                severity: "error",
                code: "E9",
              },
            ],
          }),
          "",
        );
      };
      trigger();
      await sleep(10);
      assert.equal(state.diagnosticsSet.length, before + 1);
      const published = state.diagnosticsSet[state.diagnosticsSet.length - 1];
      assert.equal(published.diagnostics.length, 1);
      assert.equal(published.diagnostics[0].message, "still shown");
    },
  );
});

test("rapid fallback changes coalesce into one check and untitled documents are ignored", async () => {
  await withExtension(
    { config: { "check.debounce": 15 } },
    async ({ ext, state, cp }) => {
      const { child } = await activateReady({ ext, cp });
      await stopServer(child);
      const doc = makeDoc({ uri: "file:///tmp/rapid.lagom", fsPath: "/tmp/rapid.lagom", version: 1 });
      state.onDidChange({ document: doc });
      state.onDidChange({ document: { ...doc, version: 2 } });
      state.onDidChange({ document: { ...doc, version: 3 } });
      await sleep(5);
      assert.equal(cp.state.execCalls.length, 0, "not yet: the debounce is still pending");
      await sleep(40);
      assert.equal(cp.state.execCalls.length, 1, "the latest change wins");

      // An untitled document schedules nothing because the legacy check only runs on files.
      state.onDidChange({
        document: makeDoc({ uri: "untitled:Untitled-3", scheme: "untitled", fsPath: "Untitled-3" }),
      });
      await sleep(40);
      assert.equal(cp.state.execCalls.length, 1);
    },
  );
});
