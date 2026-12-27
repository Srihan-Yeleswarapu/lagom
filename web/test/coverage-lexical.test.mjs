import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  BUILTIN_WORDS,
  KEYWORD_PHRASES,
  LITERAL_WORDS,
  PATTERNS,
  TYPE_PHRASES,
  alternation,
  copyState,
  startState,
  token,
} from "../src/lagom-lexical.js";

// The subset of CodeMirror's StringStream that the tokenizer uses.
class FakeStream {
  constructor(string) {
    this.string = string;
    this.pos = 0;
  }
  sol() {
    return this.pos === 0;
  }
  peek() {
    return this.string.charAt(this.pos) || undefined;
  }
  next() {
    if (this.pos < this.string.length) return this.string.charAt(this.pos++);
    return undefined;
  }
  eat(match) {
    const ch = this.peek();
    const ok = typeof match === "string" ? ch === match : ch !== undefined && match.test(ch);
    if (ok) {
      this.pos += 1;
      return ch;
    }
    return undefined;
  }
  eatSpace() {
    const start = this.pos;
    while (this.peek() !== undefined && /\s/.test(this.peek())) this.pos += 1;
    return this.pos > start;
  }
  skipToEnd() {
    this.pos = this.string.length;
  }
  match(pattern) {
    if (typeof pattern === "string") {
      if (!this.string.startsWith(pattern, this.pos)) return null;
      this.pos += pattern.length;
      return pattern;
    }
    const found = this.string.slice(this.pos).match(pattern);
    if (!found || found.index !== 0) return null;
    this.pos += found[0].length;
    return found[0];
  }
}

function tokenizeWithState(line, state = startState(), startPos = 0) {
  const stream = new FakeStream(line);
  stream.pos = startPos;
  const tokens = [];
  while (stream.pos < line.length) {
    const start = stream.pos;
    const type = token(stream, state);
    assert.ok(
      stream.pos > start,
      `tokenizer made no progress at column ${start} of ${JSON.stringify(line)}`,
    );
    tokens.push({ text: line.slice(start, stream.pos), type });
  }
  return { tokens, state };
}

function tokenize(line) {
  return tokenizeWithState(line).tokens;
}

function styled(line) {
  return tokenize(line)
    .filter((t) => t.type !== null)
    .map((t) => [t.type, t.text]);
}

test("the phrase lists contain only unique, non-empty, lowercase words", () => {
  for (const [name, list] of [
    ["TYPE_PHRASES", TYPE_PHRASES],
    ["LITERAL_WORDS", LITERAL_WORDS],
    ["BUILTIN_WORDS", BUILTIN_WORDS],
    ["KEYWORD_PHRASES", KEYWORD_PHRASES],
  ]) {
    assert.ok(Array.isArray(list) && list.length > 0, `${name} is not empty`);
    assert.equal(new Set(list).size, list.length, `${name} has a duplicate`);
    for (const phrase of list) {
      assert.equal(typeof phrase, "string", `${name} entry type`);
      assert.ok(phrase.length > 0, `${name} empty entry`);
      assert.match(phrase, /^[a-z]+(?: [a-z]+)*$/, `${name}: ${JSON.stringify(phrase)}`);
    }
  }
});

test("every keyword phrase tokenizes as exactly one keyword token", () => {
  for (const phrase of KEYWORD_PHRASES) {
    assert.deepEqual(styled(phrase), [["keyword", phrase]], phrase);
  }
});

test("every type phrase tokenizes as exactly one typeName token", () => {
  for (const phrase of TYPE_PHRASES) {
    assert.deepEqual(styled(phrase), [["typeName", phrase]], phrase);
  }
});

test("every literal word tokenizes as an atom", () => {
  for (const word of LITERAL_WORDS) {
    assert.deepEqual(styled(word), [["atom", word]], word);
  }
});

test("every builtin word tokenizes as a builtin", () => {
  for (const word of BUILTIN_WORDS) {
    assert.deepEqual(styled(word), [["builtin", word]], word);
  }
});

test("alternation sorts longest first, keeps the list intact, and escapes regex syntax", () => {
  const input = ["a", "abc", "ab"];
  assert.equal(alternation(input), "abc|ab|a");
  assert.deepEqual(input, ["a", "abc", "ab"], "the input list is not mutated");
  assert.equal(alternation(["a+b", "(x)"]), "a\\+b|\\(x\\)");
  assert.equal(alternation(["is a"]), "is[ \\t]+a");
  assert.equal(alternation(["a.b", "c*d"]), "a\\.b|c\\*d");
});

test("PATTERNS are anchored and enforce word boundaries", () => {
  assert.equal(PATTERNS.TYPE_RE.test("a list of things"), true);
  assert.equal(PATTERNS.TYPE_RE.test("x a list of"), false);
  assert.equal(PATTERNS.LITERAL_RE.test("true!"), true);
  assert.equal(PATTERNS.LITERAL_RE.test("trueish"), false);
  assert.equal(PATTERNS.BUILTIN_RE.test("say hi"), true);
  assert.equal(PATTERNS.BUILTIN_RE.test("saying"), false);
  assert.equal(PATTERNS.KEYWORD_RE.test("answer"), false);
  assert.equal(PATTERNS.KEYWORD_RE.test("or"), true);
  assert.equal(PATTERNS.NUMBER_RE.test("12"), true);
  assert.equal(PATTERNS.NUMBER_RE.test("12.5"), true);
  assert.equal(PATTERNS.NUMBER_RE.test("12x"), false);
  assert.equal(PATTERNS.NUMBER_RE.test("12."), true);
  assert.equal(PATTERNS.NUMBER_RE.test(".5"), false);
});

test("keywords only start at word boundaries, and identifiers are never split", () => {
  for (const word of ["answer", "island", "orange", "android", "setup", "today", "makings", "noted", "forEach"]) {
    assert.deepEqual(styled(word), [], `${word} must stay a plain identifier`);
  }
  assert.deepEqual(styled("(make)"), [["keyword", "make"]]);
  assert.deepEqual(styled("x make"), [["keyword", "make"]]);
  assert.deepEqual(styled("say_hi"), []);
  assert.deepEqual(styled("make_1"), []);
  assert.deepEqual(styled("foo.bar"), []);
});

test("longest keyword phrase wins at a position", () => {
  assert.deepEqual(styled("is not equal to"), [["keyword", "is not equal to"]]);
  assert.deepEqual(styled("is equal to"), [["keyword", "is equal to"]]);
  assert.deepEqual(styled("is greater than"), [["keyword", "is greater than"]]);
  assert.deepEqual(styled("is nothing"), [["keyword", "is nothing"]]);
  assert.deepEqual(styled("is something"), [["keyword", "is something"]]);
  assert.deepEqual(styled("or nothing"), [["keyword", "or nothing"]]);
  assert.deepEqual(styled("a new"), [["keyword", "a new"]]);
  assert.deepEqual(styled("can fail"), [["keyword", "can fail"]]);
  assert.deepEqual(styled("otherwise if"), [["keyword", "otherwise if"]]);
  assert.deepEqual(styled("for each"), [["keyword", "for each"]]);
  assert.deepEqual(styled("check that"), [["keyword", "check that"]]);
  assert.deepEqual(styled("divided evenly by"), [["keyword", "divided evenly by"]]);
  assert.deepEqual(styled("divided by"), [["keyword", "divided by"]]);
  assert.deepEqual(styled("gives back"), [["keyword", "gives back"]]);
  assert.deepEqual(styled("giving back"), [["keyword", "giving back"]]);
  assert.deepEqual(styled("and pass the problem on"), [["keyword", "and pass the problem on"]]);
  assert.deepEqual(styled("wait for all tasks"), [["keyword", "wait for all tasks"]]);
  assert.deepEqual(styled("start a task"), [["keyword", "start a task"]]);
  assert.deepEqual(styled("something with value"), [["keyword", "something with value"]]);
  assert.deepEqual(styled("before last reference disappears"), [["keyword", "before last reference disappears"]]);
  assert.deepEqual(styled("a list of"), [["typeName", "a list of"]]);
  assert.deepEqual(styled("a map from"), [["typeName", "a map from"]]);
  assert.deepEqual(styled("a pair of"), [["typeName", "a pair of"]]);
  assert.deepEqual(styled("a channel of"), [["typeName", "a channel of"]]);
  assert.deepEqual(styled("send to port"), [
    ["builtin", "send"],
    ["keyword", "to"],
    ["builtin", "port"],
  ]);
});

test("a phrase that fails its lookahead falls back to a shorter keyword", () => {
  // "is equal to" does not match, but the bare keyword "is" does.
  assert.deepEqual(styled("is equal tomorrow"), [["keyword", "is"]]);
  assert.deepEqual(styled("otherwise iffy"), [["keyword", "otherwise"]]);
  assert.deepEqual(styled("check thatbox"), [["keyword", "check"]]);
  assert.deepEqual(styled("a newt"), [["keyword", "a"]]);
});

test("keywords and multi-word phrases allow spaces and tabs between words", () => {
  assert.deepEqual(styled("is\tequal\tto"), [["keyword", "is\tequal\tto"]]);
  assert.deepEqual(styled("is  equal   to"), [["keyword", "is  equal   to"]]);
  assert.deepEqual(styled("\tmake\tx"), [
    ["keyword", "make"],
  ]);
  assert.deepEqual(styled("taking\tgiving back"), [
    ["keyword", "taking"],
    ["keyword", "giving back"],
  ]);
});

test("numbers follow the lexer rule: decimals, leading zeros, and a word boundary", () => {
  assert.deepEqual(styled("42"), [["number", "42"]]);
  assert.deepEqual(styled("3.14"), [["number", "3.14"]]);
  assert.deepEqual(styled("0.5"), [["number", "0.5"]]);
  assert.deepEqual(styled("007"), [["number", "007"]]);
  assert.deepEqual(styled("12abc"), [], "digits glued to a word are an identifier");
  assert.deepEqual(styled("3.5x"), [["number", "3"]]);
  assert.deepEqual(styled("3."), [["number", "3"]]);
  assert.deepEqual(styled(".5"), [["number", "5"]]);
  assert.deepEqual(styled("x 12 y"), [["number", "12"]]);
});

test("comments: # is a comment, ## is a doc comment, and they beat each other by length", () => {
  assert.deepEqual(styled("# a note"), [["comment", "# a note"]]);
  assert.deepEqual(styled("## Adds two numbers"), [["doc", "## Adds two numbers"]]);
  assert.deepEqual(styled("### three"), [["doc", "### three"]]);
  assert.deepEqual(styled("#"), [["comment", "#"]]);
  assert.deepEqual(styled("   # indented"), [["comment", "# indented"]]);
  assert.deepEqual(styled("say 1 # note"), [
    ["builtin", "say"],
    ["number", "1"],
    ["comment", "# note"],
  ]);
  assert.deepEqual(styled("say 1 ## doc"), [
    ["builtin", "say"],
    ["number", "1"],
    ["doc", "## doc"],
  ]);
});

test("# and ## inside a string are string text, not comments", () => {
  assert.deepEqual(styled('say "# not a comment"'), [
    ["builtin", "say"],
    ["string", '"'],
    ["string", "# not a comment"],
    ["string", '"'],
  ]);
  assert.deepEqual(styled('"## also text"'), [
    ["string", '"'],
    ["string", "## also text"],
    ["string", '"'],
  ]);
});

test("strings split into text, interpolation, and quote tokens", () => {
  assert.deepEqual(styled('say "Hi {name}!"'), [
    ["builtin", "say"],
    ["string", '"'],
    ["string", "Hi "],
    ["interp", "{name}"],
    ["string", "!"],
    ["string", '"'],
  ]);
  assert.deepEqual(styled('"{a} and {b}"'), [
    ["string", '"'],
    ["interp", "{a}"],
    ["string", " and "],
    ["interp", "{b}"],
    ["string", '"'],
  ]);
  assert.deepEqual(styled('"{}"'), [
    ["string", '"'],
    ["interp", "{}"],
    ["string", '"'],
  ]);
  assert.deepEqual(styled('""'), [
    ["string", '"'],
    ["string", '"'],
  ]);
});

test("escaped quotes stay inside the string and do not end it", () => {
  assert.deepEqual(styled('say "a\\"b"'), [
    ["builtin", "say"],
    ["string", '"'],
    ["string", 'a\\"b'],
    ["string", '"'],
  ]);
  const { tokens } = tokenizeWithState('"a\\\\b"');
  assert.deepEqual(
    tokens.map((t) => [t.type, t.text]),
    [
      ["string", '"'],
      ["string", "a\\\\b"],
      ["string", '"'],
    ],
  );
});

test("a backslash at the end of a string segment is consumed, and the string stays open", () => {
  const { tokens, state } = tokenizeWithState('"abc\\');
  assert.deepEqual(
    tokens.map((t) => [t.type, t.text]),
    [
      ["string", '"'],
      ["string", "abc"],
      ["string", "\\"],
    ],
  );
  assert.equal(tokens.map((t) => t.text).join(""), '"abc\\');
  assert.equal(state.inString, true);
});

test("an unterminated string keeps inString set and the next line resets at sol", () => {
  const first = tokenizeWithState('say "hello');
  assert.equal(first.state.inString, true);
  assert.deepEqual(
    first.tokens.filter((t) => t.type !== null).map((t) => [t.type, t.text]),
    [
      ["builtin", "say"],
      ["string", '"'],
      ["string", "hello"],
    ],
  );
  const second = tokenizeWithState("still words", first.state);
  assert.equal(first.state.inString, false, "sol() resets the open-string state on the next line");
  assert.equal(second.tokens.map((t) => t.text).join(""), "still words");
  assert.ok(second.tokens.every((t) => t.type === null), JSON.stringify(second.tokens));
});

test("inString state mid-line tokenizes text, interpolations, and the closing quote", () => {
  const state = { inString: true };
  const first = tokenizeWithState('xHi{a}"', state, 1);
  assert.equal(state.inString, false);
  assert.deepEqual(
    first.tokens.map((t) => [t.type, t.text]),
    [
      ["string", "Hi"],
      ["interp", "{a}"],
      ["string", '"'],
    ],
  );
});

test("a newline inside a string is handled by the line-based tokenizer", () => {
  assert.deepEqual(styled('"a\\nb"'), [
    ["string", '"'],
    ["string", "a\\nb"],
    ["string", '"'],
  ]);
});

test("startState and copyState create independent state objects", () => {
  const a = startState();
  assert.deepEqual(a, { inString: false });
  const b = startState();
  assert.notEqual(a, b);
  const open = copyState({ inString: true });
  assert.deepEqual(open, { inString: true });
  const closed = copyState({ inString: false });
  assert.deepEqual(closed, { inString: false });
  open.inString = false;
  assert.equal(copyState({ inString: true }).inString, true);
});

test("punctuation and unknown characters are consumed one at a time and never highlighted", () => {
  const line = "@$%^&*()[]{}<>,.;:!?=+-/\\|~`'";
  const tokens = tokenize(line);
  assert.equal(tokens.map((t) => t.text).join(""), line);
  assert.ok(tokens.every((t) => t.type === null), JSON.stringify(tokens));
});

test("every line of every lesson's starter, solution, example, and code block is covered", () => {
  const lessonDir = join(dirname(fileURLToPath(import.meta.url)), "..", "content", "lessons");
  let linesChecked = 0;
  for (const file of readdirSync(lessonDir).filter((name) => name.endsWith(".json"))) {
    const lesson = JSON.parse(readFileSync(join(lessonDir, file), "utf8"));
    for (const block of lesson.body) {
      const sources = [];
      if (block.type === "example") sources.push(block.code);
      if (block.type === "exercise") sources.push(block.starter, block.solution);
      if (block.type === "code") sources.push(block.code);
      for (const code of sources) {
        for (const line of code.split("\n")) {
          linesChecked += 1;
          const joined = tokenize(line)
            .map((t) => t.text)
            .join("");
          assert.equal(joined, line, `${file}: tokens do not cover ${JSON.stringify(line)}`);
        }
      }
    }
  }
  assert.ok(linesChecked > 200, `expected a large lesson corpus, checked ${linesChecked} lines`);
});

test("lagom-language.js exposes the lexical tokenizer under the Lagom language name", async () => {
  const { lagomLanguage } = await import("../src/lagom-language.js");
  assert.equal(lagomLanguage.name, "lagom");
  assert.equal(lagomLanguage.streamParser.name, "lagom");
  assert.equal(lagomLanguage.streamParser.languageData.commentTokens.line, "#");
  assert.deepEqual(lagomLanguage.streamParser.startState(), startState());
  assert.equal(typeof lagomLanguage.streamParser.token, "function");
  assert.equal(typeof lagomLanguage.streamParser.copyState, "function");
  assert.ok(lagomLanguage.tokenTable, "highlight token table exists");
});
