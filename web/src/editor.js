// CodeMirror entry point, bundled into web/vendor/editor.bundle.js.
// Takes plain { from, to, severity, message } ranges as UTF-16 offsets from diagnostics.js.
import { Annotation, EditorState } from "@codemirror/state";
import {
  EditorView,
  keymap,
  lineNumbers,
  highlightActiveLineGutter,
  drawSelection,
} from "@codemirror/view";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { syntaxHighlighting, HighlightStyle } from "@codemirror/language";
import { lintGutter, setDiagnostics } from "@codemirror/lint";
import { tags } from "@lezer/highlight";
import { lagomLanguage } from "./lagom-language.js";

// marks page edits (setText) so onChange ignores them
const external = Annotation.define();

const highlightStyle = HighlightStyle.define([
  { tag: tags.keyword, color: "#7c2d9a", fontWeight: "600" },
  { tag: tags.typeName, color: "#0b6e6e" },
  { tag: tags.atom, color: "#9a4b00" },
  { tag: tags.number, color: "#9a4b00" },
  { tag: tags.string, color: "#2c6e1f" },
  { tag: tags.special(tags.variableName), color: "#1d4ed8", fontWeight: "600" },
  { tag: tags.function(tags.variableName), color: "#1d4ed8", fontWeight: "600" },
  { tag: tags.comment, color: "#6b7280", fontStyle: "italic" },
  { tag: tags.docComment, color: "#4b5563", fontStyle: "italic" },
]);

// options: parent, doc, editable, label, onChange, onRun (Mod-Enter).
// Tab moves focus out instead of inserting a tab.
export function createEditor({ parent, doc, editable, label, onChange, onRun }) {
  const runKeymap = keymap.of([
    {
      key: "Mod-Enter",
      preventDefault: true,
      run: () => {
        onRun?.();
        return true;
      },
    },
  ]);

  const view = new EditorView({
    parent,
    doc,
    extensions: [
      runKeymap,
      lineNumbers(),
      highlightActiveLineGutter(),
      history(),
      drawSelection(),
      keymap.of([...defaultKeymap, ...historyKeymap]),
      lintGutter(),
      lagomLanguage,
      syntaxHighlighting(highlightStyle),
      EditorState.readOnly.of(!editable),
      EditorView.editable.of(editable),
      EditorView.contentAttributes.of({ "aria-label": label }),
      EditorView.updateListener.of((update) => {
        if (!update.docChanged) return;
        if (update.transactions.some((tr) => tr.annotation(external))) return;
        onChange?.(update.state.doc.toString());
      }),
      EditorView.theme({
        "&": { height: "100%", fontSize: "14px" },
        ".cm-scroller": { fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace" },
      }),
    ],
  });

  return {
    getText: () => view.state.doc.toString(),
    // replaces the text without firing onChange
    setText(text) {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: text },
        annotations: external.of(true),
      });
    },
    setDiagnostics(ranges) {
      const length = view.state.doc.length;
      const clean = ranges.map((range) => {
        const from = Math.min(Math.max(0, range.from), length);
        const to = Math.min(Math.max(from, range.to), length);
        return { from, to, severity: range.severity, message: range.message };
      });
      view.dispatch(setDiagnostics(view.state, clean));
    },
    jumpTo(offset) {
      const at = Math.min(Math.max(0, offset), view.state.doc.length);
      view.dispatch({ selection: { anchor: at }, scrollIntoView: true });
      view.focus();
    },
    focus: () => view.focus(),
    destroy: () => view.destroy(),
  };
}
