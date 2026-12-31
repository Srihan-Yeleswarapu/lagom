// Lagom VS Code extension: a client for `lagom lsp` (diagnostics, hover, definition, references, rename, debug).
// Falls back to `lagom check --json` diagnostics when the binary or server is missing.

const vscode = require("vscode");
const child_process = require("child_process");
const path = require("path");
const completions = require("./completions");

const LEGACY_PENDING = new Map();
let LEGACY_COLLECTION = null;

let client = null;
let serverOutput = null;

function workspaceRoot() {
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? null;
}

function activate(context) {
  serverOutput = vscode.window.createOutputChannel("Lagom");
  context.subscriptions.push(
    serverOutput,
    new vscode.Disposable(() => stopClient())
  );

  tryStartClient(context);

  // debugger uses the same binary: `lagom debug --dap` over stdio
  context.subscriptions.push(
    vscode.debug.registerDebugAdapterDescriptorFactory("lagom", {
      createDebugAdapterDescriptor() {
        const binary = vscode.workspace
          .getConfiguration("lagom")
          .get("check.path", "lagom");
        return new vscode.DebugAdapterExecutable(binary, ["debug", "--dap"], {
          cwd: workspaceRoot() ?? undefined,
        });
      },
    }),
    // route the adapter's teaching events to the Lagom output channel
    vscode.debug.registerDebugAdapterTrackerFactory("lagom", {
      createDebugAdapterTracker() {
        return {
          onDidSendMessage(message) {
            if (message.type !== "event" || message.event !== "lagom/teaching") return;
            const text = message.body?.text;
            if (text) serverOutput.appendLine(`[debug] ${text}`);
          },
        };
      },
    })
  );

  context.subscriptions.push(
    vscode.languages.registerHoverProvider("lagom", {
      provideHover(document, position) {
        if (!client) return fallbackHover(document, position);
        return client
          .request("textDocument/hover", {
            textDocument: { uri: document.uri.toString() },
            position: asLspPosition(position),
          })
          .then((hover) => (hover ? toVscodeHover(hover) : null))
          .catch(() => fallbackHover(document, position));
      },
    }),
    vscode.languages.registerDefinitionProvider("lagom", {
      provideDefinition(document, position) {
        if (!client) return null;
        return client
          .request("textDocument/definition", {
            textDocument: { uri: document.uri.toString() },
            position: asLspPosition(position),
          })
          .then((def) => {
            if (!def || !def.uri) return [];
            const target = vscode.Uri.parse(def.uri);
            return [
              new vscode.Location(
                target,
                new vscode.Range(def.range.start.line, def.range.start.character, def.range.end.line, def.range.end.character)
              ),
            ];
          })
          .catch(() => null);
      },
    }),
    vscode.languages.registerRenameProvider("lagom", {
      // server validates the name (word runs only, 7.0.3) and returns the error
      provideRenameEdits(document, position, newName) {
        if (!client) throw new Error("the Lagom language server is not running.");
        return client
          .request("textDocument/rename", {
            textDocument: { uri: document.uri.toString() },
            position: asLspPosition(position),
            newName,
          })
          .then(asWorkspaceEdit)
          .catch((error) => {
            throw error;
          });
      },
    }),
    vscode.languages.registerReferenceProvider("lagom", {
      provideReferences(document, position, options) {
        if (!client) return null;
        return client
          .request("textDocument/references", {
            textDocument: { uri: document.uri.toString() },
            position: asLspPosition(position),
            context: { includeDeclaration: options.includeDeclaration },
          })
          .then((locations) => (locations ?? []).map(toVscodeLocation))
          .catch(() => null);
      },
    }),
    vscode.languages.registerCompletionItemProvider(
      "lagom",
      {
        provideCompletionItems() {
          // student layer words: built-ins, types, keyword phrases
          return [
            ...completions.builtins.map((word) => item(word, vscode.CompletionItemKind.Function)),
            ...completions.types.map((word) => item(word, vscode.CompletionItemKind.TypeParameter)),
            ...completions.keywords.map((word) => item(word, vscode.CompletionItemKind.Keyword)),
          ];
        },
      },
      ...completions.triggerCharacters
    )
  );

  function item(label, kind) {
    const completion = new vscode.CompletionItem(label, kind);
    completion.detail = "Lagom";
    return completion;
  }

  // LSP client

  function tryStartClient(context) {
    const binary = vscode.workspace
      .getConfiguration("lagom")
      .get("check.path", "lagom");
    const child = child_process.spawn(binary, ["lsp"], {
      cwd: workspaceRoot() ?? undefined,
    });
    let ready = false;
    client = {
      request(method, params) {
        return new Promise((resolve, reject) => {
          // requests wait for the initialize handshake
          if (!ready && method !== "initialize") return reject(new Error("server not ready"));
          const id = client.nextId++;
          client.pending.set(id, { resolve, reject });
          client.send({ jsonrpc: "2.0", id, method, params });
          // 10s timeout so unanswered requests do not hang
          setTimeout(() => {
            if (client.pending.has(id)) {
              client.pending.delete(id);
              reject(new Error(`timeout: ${method}`));
            }
          }, 10_000);
        });
      },
      notify(method, params) {
        client.send({ jsonrpc: "2.0", method, params });
      },
      send(message) {},
      nextId: 1,
      pending: new Map(),
      child,
    };
    client.send = (message) => {
      const body = Buffer.from(JSON.stringify(message), "utf8");
      client.child.stdin.write(
        Buffer.concat([
          Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, "utf8"),
          body,
        ])
      );
    };
    client.child.stdout.on("data", onServerData);
    client.child.on("error", onServerFailure);
    client.child.on("exit", onServerFailure);

    // initialize, then open already-open documents
    client
      .request("initialize", { capabilities: {} })
      .then(() => {
        ready = true;
        client.notify("initialized", {});
        for (const doc of vscode.workspace.textDocuments) {
          if (doc.languageId === "lagom") client.notifyDidOpen(doc);
        }
      })
      .catch(() => onServerFailure());

    const lastSent = new Map();

    client.notifyDidOpen = (doc) => {
      synchronizedDocs.set(doc.uri.toString(), doc.version);
      lastSent.set(doc.uri.toString(), doc.getText());
      client.notify("textDocument/didOpen", {
        textDocument: {
          uri: doc.uri.toString(),
          languageId: doc.languageId,
          version: doc.version,
          text: doc.getText(),
        },
      });
    };

    context.subscriptions.push(
      vscode.workspace.onDidOpenTextDocument((doc) => {
        if (doc.languageId !== "lagom") return;
        if (doc.uri.scheme !== "file") return; // untitled: the fallback owns it
        if (client) client.notifyDidOpen(doc);
        else scheduleFallbackCheck(doc);
      }),
      vscode.workspace.onDidChangeTextDocument((event) => {
        const doc = event.document;
        if (doc.languageId !== "lagom" || doc.uri.scheme !== "file") return;
        const uri = doc.uri.toString();
        if (client && synchronizedDocs.has(uri)) {
          synchronizedDocs.set(uri, doc.version);
          client.notify("textDocument/didChange", {
            textDocument: { uri, version: doc.version },
            // smallest ranged change: common prefix and suffix bound the edit
            contentChanges: [diffChange(lastSent.get(uri) ?? "", doc.getText())],
          });
          lastSent.set(uri, doc.getText());
        } else {
          scheduleFallbackCheck(doc);
        }
      }),
      vscode.workspace.onDidCloseTextDocument((doc) => {
        synchronizedDocs.delete(doc.uri.toString());
        lastSent.delete(doc.uri.toString());
        if (client) {
          client.notify("textDocument/didClose", {
            textDocument: { uri: doc.uri.toString() },
          });
        }
      })
    );

    const synchronizedDocs = new Map();

    function onServerData(chunk) {
      // header / blank line / body framing
      buffer = Buffer.concat([buffer, chunk]);
      for (;;) {
        const split = buffer.indexOf("\r\n\r\n");
        if (split < 0) break;
        const head = buffer.slice(0, split).toString("utf8");
        let length = null;
        for (const line of head.split("\r\n")) {
          if (line.toLowerCase().startsWith("content-length:")) {
            length = Number(line.split(":")[1].trim());
          }
        }
        if (length === null || buffer.length < split + 4 + length) break;
        const body = buffer
          .slice(split + 4, split + 4 + length)
          .toString("utf8");
        buffer = buffer.slice(split + 4 + length);
        let message;
        try {
          message = JSON.parse(body);
        } catch {
          continue;
        }
        if (message.method === "textDocument/publishDiagnostics") {
          publishServerDiagnostics(message.params);
        } else if (message.id !== undefined && client.pending.has(message.id)) {
          const { resolve, reject } = client.pending.get(message.id);
          client.pending.delete(message.id);
          if (message.error) {
            reject(new Error(message.error.message));
          } else {
            resolve(message.result);
          }
        }
      }
    }
    let buffer = Buffer.alloc(0);

    // smallest ranged change; LSP positions are 0-based UTF-16 code units
    function diffChange(oldText, newText) {
      if (oldText === newText) return { text: "" };
      let start = 0;
      const max = Math.min(oldText.length, newText.length);
      while (start < max && oldText[start] === newText[start]) start += 1;
      let oldEnd = oldText.length;
      let newEnd = newText.length;
      while (oldEnd > start && newEnd > start && oldText[oldEnd - 1] === newText[newEnd - 1]) {
        oldEnd -= 1;
        newEnd -= 1;
      }
      return {
        range: {
          start: docPositions(oldText, start),
          end: docPositions(oldText, oldEnd),
        },
        text: newText.slice(start, newEnd),
      };
    }

    function docPositions(text, index) {
      let line = 0;
      let character = 0;
      for (let i = 0; i < index; i += 1) {
        if (text[i] === "\n") {
          line += 1;
          character = 0;
        } else {
          character += 1;
        }
      }
      return { line, character };
    }

    function onServerFailure(error) {
      if (client === null) return;
      const stopped = client;
      client = null;
      try {
        stopped.child.kill();
      } catch {
        // already gone
      }
      serverOutput.appendLine(
        `[${new Date().toISOString()}] the language server stopped` +
          (error?.message ? `: ${error.message}` : "") +
          " — falling back to `lagom check --json` diagnostics."
      );
      // exit race: killing the child must not log twice
      return;
    }

    function publishServerDiagnostics(params) {
      if (!params || !params.uri) return;
      const collection = diagnosticsCollection();
      const diagnostics = [];
      for (const d of params.diagnostics ?? []) {
        const item = new vscode.Diagnostic(
          new vscode.Range(
            d.range.start.line,
            d.range.start.character,
            d.range.end.line,
            d.range.end.character
          ),
          d.message,
          d.severity === 2
            ? vscode.DiagnosticSeverity.Warning
            : d.severity === 3
            ? vscode.DiagnosticSeverity.Information
            : vscode.DiagnosticSeverity.Error
        );
        item.code = d.code;
        item.source = "Lagom";
        diagnostics.push(item);
      }
      collection.set(vscode.Uri.parse(params.uri), diagnostics);
    }
  }

  function stopClient() {
    if (!client) return;
    try {
      client.child.kill();
    } catch {
      // already gone
    }
    client = null;
  }

  function asLspPosition(position) {
    return { line: position.line, character: position.character };
  }

  function asWorkspaceEdit(changes) {
    if (!changes || !changes.changes) return null;
    const edit = new vscode.WorkspaceEdit();
    for (const [uri, edits] of Object.entries(changes.changes)) {
      for (const change of edits) {
        edit.replace(
          vscode.Uri.parse(uri),
          new vscode.Range(
            change.range.start.line,
            change.range.start.character,
            change.range.end.line,
            change.range.end.character
          ),
          change.newText
        );
      }
    }
    return edit;
  }

  function toVscodeLocation(location) {
    return new vscode.Location(
      vscode.Uri.parse(location.uri),
      new vscode.Range(
        location.range.start.line,
        location.range.start.character,
        location.range.end.line,
        location.range.end.character
      )
    );
  }

  function toVscodeHover(hover) {
    return new vscode.Hover(
      new vscode.MarkdownString(hover.contents.value),
      new vscode.Range(
        hover.range.start.line,
        hover.range.start.character,
        hover.range.end.line,
        hover.range.end.character
      )
    );
  }
}

function deactivate() {
  if (LEGACY_COLLECTION) {
    LEGACY_COLLECTION.dispose();
    LEGACY_COLLECTION = null;
  }
}


function diagnosticsCollection() {
  if (!LEGACY_COLLECTION) {
    LEGACY_COLLECTION = vscode.languages.createDiagnosticCollection("Lagom");
  }
  return LEGACY_COLLECTION;
}

function fallbackHover(document, position) {
  const preview = document.getText(document.getWordRangeAtPosition(position));
  return preview
    ? new vscode.Hover(`\`${preview}\` — build the compiler for full types (\`cargo install --path crates/lagom_cli\`).`)
    : null;
}

function scheduleFallbackCheck(document) {
  const delay = vscode.workspace
    .getConfiguration("lagom")
    .get("check.debounce", 300);
  clearPending(document);
  LEGACY_PENDING.set(
    document.uri.toString(),
    setTimeout(() => {
      LEGACY_PENDING.delete(document.uri.toString());
      legacyCheck(document);
    }, delay)
  );
}

function clearPending(document) {
  const old = LEGACY_PENDING.get(document.uri.toString());
  if (old) clearTimeout(old);
  LEGACY_PENDING.delete(document.uri.toString());
}

function legacyCheck(document) {
  if (
    document.languageId !== "lagom" ||
    document.uri.scheme !== "file" ||
    !vscode.workspace.getConfiguration("lagom").get("check.enabled", true)
  ) {
    return;
  }
  const binary = vscode.workspace
    .getConfiguration("lagom")
    .get("check.path", "lagom");
  const cwd =
    vscode.workspace.getWorkspaceFolder(document.uri)?.uri.fsPath ??
    path.dirname(document.uri.fsPath);
  child_process.execFile(
    binary,
    ["check", document.uri.fsPath, "--json"],
    { cwd, maxBuffer: 10 * 1024 * 1024 },
    (error, stdout, stderr) => {
      if (error && error.code === "ENOENT") {
        serverOutput?.appendLine(
          `[${new Date().toISOString()}] the \`lagom\` binary was not found at "${binary}". ` +
            "Install the compiler, or set `lagom.check.path` to its full path."
        );
        serverOutput?.show(true);
        return;
      }
      let report;
      try {
        report = JSON.parse(stdout);
      } catch (parseError) {
        serverOutput?.appendLine(
          `[${new Date().toISOString()}] could not parse \`lagom check --json\` output: ${parseError}` +
            (stderr ? `\n${stderr}` : "")
        );
        return;
      }
      publishLegacy(document, report);
    }
  );
}

function publishLegacy(document, report) {
  const diagnostics = [];
  for (const d of report.diagnostics) {
    const range = document.isValidPosition(
      new vscode.Position(Math.max(0, d.endLine - 1), Math.max(0, d.endColumn - 1))
    )
      ? new vscode.Range(
          Math.max(0, d.line - 1),
          Math.max(0, d.column - 1),
          Math.max(0, d.endLine - 1),
          Math.max(0, d.endColumn - 1)
        )
      : // empty document or past-the-end span: anchor at the top
        new vscode.Range(0, 0, 0, 1);
    const item = new vscode.Diagnostic(
      range,
      d.fix ? `${d.message}\n\nTo fix, write: ${d.fix}` : d.message,
      d.severity === "warning"
        ? vscode.DiagnosticSeverity.Warning
        : d.severity === "note"
        ? vscode.DiagnosticSeverity.Information
        : vscode.DiagnosticSeverity.Error
    );
    item.code = d.code;
    item.source = "Lagom";
    diagnostics.push(item);
  }
  diagnosticsCollection().set(document.uri, diagnostics);
}

module.exports = { activate, deactivate };
