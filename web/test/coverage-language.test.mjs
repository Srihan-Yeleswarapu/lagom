import { test } from "node:test";
import assert from "node:assert/strict";
import { tags } from "@lezer/highlight";
import { lagomLanguage } from "../src/lagom-language.js";
import { startState, copyState, token } from "../src/lagom-lexical.js";

const spec = lagomLanguage.streamParser;

function fakeStream(string) {
  return {
    string,
    pos: 0,
    start: 0,
    sol() {
      return this.pos === 0 || this.string.charAt(this.pos - 1) === "\n";
    },
    eat(ch) {
      if (this.string.startsWith(ch, this.pos)) {
        this.pos += ch.length;
        return ch;
      }
      return null;
    },
    eatSpace() {
      const match = /^\s+/.exec(this.string.slice(this.pos));
      if (!match) return null;
      this.pos += match[0].length;
      return match[0];
    },
    match(pattern) {
      const rest = this.string.slice(this.pos);
      const match = typeof pattern === "string" ? (rest.startsWith(pattern) ? [pattern] : null) : pattern.exec(rest);
      if (!match) return null;
      this.pos += match[0].length;
      return match[0];
    },
    skipToEnd() {
      const newline = this.string.indexOf("\n", this.pos);
      this.pos = newline < 0 ? this.string.length : newline;
    },
    next() {
      return this.string.charAt(this.pos++);
    },
    peek() {
      return this.string.charAt(this.pos);
    },
  };
}

function tokenize(text) {
  const stream = fakeStream(text);
  const state = spec.startState();
  const out = [];
  let guard = 0;
  while (stream.pos < text.length && guard < 200) {
    guard += 1;
    const before = stream.pos;
    out.push(spec.token(stream, state));
    if (stream.pos === before) throw new Error(`tokenizer did not advance at ${before}`);
  }
  return out;
}

test("lagomLanguage is a StreamLanguage named lagom using the shared lexer", () => {
  assert.equal(lagomLanguage.name, "lagom");
  assert.equal(spec.name, "lagom");
  assert.equal(spec.startState, startState);
  assert.equal(spec.copyState, copyState);
  assert.equal(spec.token, token);
});

test("lagomLanguage declares # as its line-comment token", () => {
  assert.deepEqual(spec.languageData.commentTokens, { line: "#" });
});

test("lagomLanguage maps doc, interp, and builtin tokens to their highlight tags", () => {
  const extra = lagomLanguage.tokenTable.extra;
  assert.deepEqual(Object.keys(extra).sort(), ["builtin", "doc", "interp"]);
  assert.equal(extra.doc, tags.docComment);
  assert.equal(extra.interp, tags.special(tags.variableName));
  assert.equal(extra.builtin, tags.function(tags.variableName));
});

test("the tokenizer emits the custom token names that the language maps", () => {
  const tokens = tokenize('## doc\nsay "hi {name}"\n');
  assert.ok(tokens.includes("doc"), "doc comment");
  assert.ok(tokens.includes("builtin"), "builtin word say");
  assert.ok(tokens.includes("interp"), "string interpolation");
  assert.ok(tokens.includes("string"), "string text");
  const custom = Object.keys(lagomLanguage.tokenTable.extra);
  for (const name of ["doc", "interp", "builtin"]) {
    assert.ok(custom.includes(name), `${name} is mapped`);
  }
});
