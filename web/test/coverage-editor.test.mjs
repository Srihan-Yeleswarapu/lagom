import { test } from "node:test";
import assert from "node:assert/strict";
import { registerCodeMirrorStubs } from "./pages-harness.mjs";

globalThis.__cm = { views: [] };
registerCodeMirrorStubs();
const { createEditor } = await import("../src/editor.js");

function makeEditor(options = {}) {
  globalThis.__cm.views.length = 0;
  const calls = { change: [], run: 0 };
  const editor = createEditor({
    parent: { id: "host" },
    doc: "say 1\n",
    editable: true,
    label: "Lagom code",
    onChange: (text) => calls.change.push(text),
    onRun: () => {
      calls.run += 1;
    },
    ...options,
  });
  return { editor, view: globalThis.__cm.views[0], calls };
}

function findExtension(view, predicate) {
  return view.extensions.find((ext) => ext && predicate(ext));
}

test("createEditor mounts one EditorView with the expected extensions", () => {
  const { view } = makeEditor();
  assert.equal(globalThis.__cm.views.length, 1);
  assert.equal(view.parent.id, "host");
  assert.equal(view.doc, "say 1\n");

  assert.ok(findExtension(view, (ext) => ext.lineNumbers));
  assert.ok(findExtension(view, (ext) => ext.highlightActiveLineGutter));
  assert.ok(findExtension(view, (ext) => ext.drawSelection));
  assert.ok(findExtension(view, (ext) => ext.history));
  assert.ok(findExtension(view, (ext) => ext.lintGutter));

  const keymaps = view.extensions.filter((ext) => ext.keymap).map((ext) => ext.keymap);
  assert.ok(keymaps.some((bindings) => bindings.some((b) => b.key === "Mod-a")), "default keymap");
  assert.ok(keymaps.some((bindings) => bindings.some((b) => b.key === "Mod-z")), "history keymap");
  assert.ok(keymaps.some((bindings) => bindings.some((b) => b.key === "Mod-Enter")), "run keymap");

  const language = findExtension(view, (ext) => ext.language);
  assert.equal(language.language.name, "lagom");
  const highlighted = findExtension(view, (ext) => ext.syntaxHighlighting);
  assert.ok(highlighted.syntaxHighlighting.specs.length >= 8);
});

test("Mod-Enter calls onRun and consumes the key", () => {
  const { view, calls } = makeEditor();
  const runKeymap = view.extensions.find(
    (ext) => ext.keymap && ext.keymap.some((b) => b.key === "Mod-Enter"),
  );
  const binding = runKeymap.keymap.find((b) => b.key === "Mod-Enter");
  assert.equal(binding.preventDefault, true);
  assert.equal(binding.run(), true);
  assert.equal(calls.run, 1);
});

test("Mod-Enter works when no onRun callback is given", () => {
  const { view } = makeEditor({ onRun: undefined });
  const binding = view.extensions
    .find((ext) => ext.keymap && ext.keymap.some((b) => b.key === "Mod-Enter"))
    .keymap.find((b) => b.key === "Mod-Enter");
  assert.doesNotThrow(() => binding.run());
  assert.equal(binding.run(), true);
});

test("a user edit calls onChange with the full new text", () => {
  const { view, calls } = makeEditor();
  view.simulateEdit("say 2\n");
  view.simulateEdit("say 3\n");
  assert.deepEqual(calls.change, ["say 2\n", "say 3\n"]);
});

test("a selection-only update does not call onChange", () => {
  const { view, calls } = makeEditor();
  view.simulateSelectionOnly();
  assert.deepEqual(calls.change, []);
});

test("setText replaces the text without calling onChange", () => {
  const { editor, view, calls } = makeEditor();
  editor.setText("say 99\n");
  assert.equal(editor.getText(), "say 99\n");
  assert.equal(view.doc, "say 99\n");
  assert.deepEqual(calls.change, []);
  assert.equal(view.dispatched.length, 1);
  assert.deepEqual(view.dispatched[0].changes, { from: 0, to: 6, insert: "say 99\n" });
  assert.ok(view.dispatched[0].annotations, "the change is marked external");
});

test("an edit after setText is still reported to onChange", () => {
  const { editor, view, calls } = makeEditor();
  editor.setText("say 5");
  view.simulateEdit("say 6");
  assert.deepEqual(calls.change, ["say 6"]);
});

test("editable true makes the view editable and not read-only", () => {
  const { view } = makeEditor({ editable: true });
  const readOnly = findExtension(view, (ext) => "__readOnly" in ext);
  assert.equal(readOnly.__readOnly, false);
  const editable = findExtension(view, (ext) => "editable" in ext);
  assert.equal(editable.editable, true);
});

test("editable false makes the view read-only and not editable", () => {
  const { view } = makeEditor({ editable: false });
  const readOnly = findExtension(view, (ext) => "__readOnly" in ext);
  assert.equal(readOnly.__readOnly, true);
  const editable = findExtension(view, (ext) => "editable" in ext);
  assert.equal(editable.editable, false);
});

test("the label becomes the content aria-label and the theme styles the view", () => {
  const { view } = makeEditor({ label: "Practice editor" });
  const content = findExtension(view, (ext) => ext.contentAttributes);
  assert.deepEqual(content.contentAttributes, { "aria-label": "Practice editor" });
  const theme = findExtension(view, (ext) => ext.theme);
  assert.equal(theme.theme["&"].height, "100%");
  assert.equal(theme.theme["&"].fontSize, "14px");
});

test("setDiagnostics clamps ranges to the document and keeps severity and message", () => {
  const { editor, view } = makeEditor({ doc: "abcdef" });
  editor.setDiagnostics([
    { from: -5, to: 3, severity: "error", message: "early" },
    { from: 2, to: 100, severity: "warning", message: "late" },
    { from: 4, to: 1, severity: "info", message: "reversed" },
  ]);
  const dispatch = view.dispatched.at(-1);
  assert.deepEqual(dispatch.diagnostics, [
    { from: 0, to: 3, severity: "error", message: "early" },
    { from: 2, to: 6, severity: "warning", message: "late" },
    { from: 4, to: 4, severity: "info", message: "reversed" },
  ]);
  assert.equal(view.doc, "abcdef", "diagnostics do not change the text");
});

test("setDiagnostics with an empty list dispatches an empty list", () => {
  const { editor, view } = makeEditor();
  editor.setDiagnostics([]);
  assert.deepEqual(view.dispatched.at(-1).diagnostics, []);
});

test("jumpTo clamps the caret to the document, scrolls into view, and focuses", () => {
  const { editor, view } = makeEditor({ doc: "abc" });
  editor.jumpTo(-4);
  assert.deepEqual(view.selection, { anchor: 0 });
  assert.equal(view.dispatched[0].scrollIntoView, true);
  assert.equal(view.focusCount, 1);
  assert.equal(view.focused, true);

  editor.jumpTo(99);
  assert.deepEqual(view.selection, { anchor: 3 });
  assert.equal(view.dispatched[1].scrollIntoView, true);
  assert.equal(view.focusCount, 2);

  editor.jumpTo(2);
  assert.deepEqual(view.selection, { anchor: 2 });
  assert.equal(view.focusCount, 3);
});

test("focus delegates to the view and destroy cleans the view up", () => {
  const { editor, view } = makeEditor();
  editor.focus();
  assert.equal(view.focused, true);
  assert.equal(view.focusCount, 1);
  editor.destroy();
  assert.equal(view.destroyed, true);
});
