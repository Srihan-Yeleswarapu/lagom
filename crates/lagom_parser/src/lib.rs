// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom parser (M0 subset).
//!
//! Spec anchor: 00 §7.15 (normative grammar), docs/13 §1–2 (M0 extract).
//!
//! Recursive descent over the lexer's item stream, with block structure from Indent/Dedent.
//! Error recovery: on a statement-level error the parser skips to the next Newline (region commits, 21.1) so one bad line does not hide the errors in the rest of the program.
//! There is no backtracking: the one documented backtrack point (the `takes` filler-`of`, R-14 of doc 11) needs none at M0 because the type grammar cannot fail after its head word.

use lagom_ast as ast;
use lagom_ast::{
    Arg, AttemptTail, BinOp, Block, CLibraryDecl, CallExpr, ClassDecl, ComptimeDecl, Expr, FieldDecl,
    ForeignFunction, FunctionDecl, InterfaceDecl, InterpPart, KindDecl, LambdaBody, Name, Param,
    ParamMode, Pattern, PatternLiteral, Prep, Program, Repeat, Stmt, StructureDecl, Target, TestDecl,
    TryBinding, TypeExpr, UseDecl, VariantDecl,
};
use lagom_diagnostics::{Diagnostic, Span};
use lagom_lexer::{lex, Item, Kw, Tok};

/// The AST's top-level item type.
/// The lexer's `Item` (token-level) shadows it in this module, so the AST type is used through this alias.
type AstItem = ast::Item;

/// Parse a source file into a [`Program`] plus any diagnostics.
pub fn parse(src: &str) -> (Program, Vec<Diagnostic>) {
    let lexed = lex(src);
    let mut p = Parser {
        src,
        items: lexed.items,
        sentinel: (Item::Tok(Tok::Eof), Span::default()),
        pos: 0,
        errors: lexed.errors,
        closing_dedent: false,
    };
    let program = p.program();
    (program, p.errors)
}

struct Parser<'src> {
    /// The original source, for slicing exact text into teaching diagnostics.
    src: &'src str,
    items: Vec<(Item, Span)>,
    /// Returned by `peek` at one-past-the-end (defensive Eof).
    sentinel: (Item, Span),
    pos: usize,
    errors: Vec<Diagnostic>,
    /// Set while a layout block's closing Dedent is being consumed (block lambdas: 11.1).
    /// A `gives back` body statement eats its own trailing newline, so after the Dedent there is no Newline left for the enclosing statement's `end_of_line`; it may legitimately end at the Dedent.
    closing_dedent: bool,
}

/// Sentinel for error recovery: parse functions return `Err(())` after pushing a diagnostic; statement-level callers then skip to the next Newline.
type PResult<T> = Result<T, ()>;

impl<'src> Parser<'src> {
    // Item stream helpers

    fn peek(&self) -> (&Item, Span) {
        match self.items.get(self.pos) {
            Some((item, span)) => (item, *span),
            // Defensive: bump() keeps pos <= len, so this is only the position after the final Eof; treat it as Eof via the stored sentinel.
            None => (&self.sentinel.0, self.sentinel.1),
        }
    }

    fn peek_kw(&self) -> Option<Kw> {
        match self.peek().0 {
            Item::Kw(k) => Some(*k),
            _ => None,
        }
    }

    /// The item `n` positions ahead of the cursor (0 = the current item).
    fn peek_at(&self, n: usize) -> (&Item, Span) {
        match self.items.get(self.pos + n) {
            Some((item, span)) => (item, *span),
            None => (&self.sentinel.0, self.sentinel.1),
        }
    }

    fn peek_tok(&self) -> Option<&Tok> {
        match self.peek().0 {
            Item::Tok(t) => Some(t),
            _ => None,
        }
    }

    fn bump(&mut self) -> (Item, Span) {
        let cur = self.items[self.pos.min(self.items.len() - 1)].clone();
        if self.pos < self.items.len() {
            self.pos += 1;
        }
        cur
    }

    fn eat_kw(&mut self, kw: Kw) -> Option<Span> {
        if self.peek_kw() == Some(kw) {
            Some(self.bump().1)
        } else {
            None
        }
    }

    fn eat_tok(&mut self, tok: &Tok) -> Option<Span> {
        if matches!(self.peek_tok(), Some(t) if t == tok) {
            Some(self.bump().1)
        } else {
            None
        }
    }

    fn expect_kw(&mut self, kw: Kw, what: &str) -> PResult<Span> {
        if let Some(s) = self.eat_kw(kw) {
            Ok(s)
        } else {
            let (item, span) = self.peek();
            self.errors.push(
                Diagnostic::error("E0201", format!("I expected {what} here."), span)
                    .with_explanation(format!("This position needs the word `{}`.", kw_text(kw)))
                    .with_note(format!("found: {}", item_text(item))),
            );
            Err(())
        }
    }

    fn expect_tok(&mut self, tok: Tok, what: &str) -> PResult<Span> {
        if let Some(s) = self.eat_tok(&tok) {
            Ok(s)
        } else {
            let (item, span) = self.peek();
            self.errors.push(
                Diagnostic::error("E0201", format!("I expected {what} here."), span)
                    .with_note(format!("found: {}", item_text(item))),
            );
            Err(())
        }
    }

    fn at_newline(&self) -> bool {
        matches!(self.peek().0, Item::Tok(Tok::Newline))
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek().0, Item::Tok(Tok::Eof))
    }

    fn at_dedent(&self) -> bool {
        matches!(self.peek().0, Item::Tok(Tok::Dedent))
    }

    /// Skip past the current logical line (error recovery, 21.1).
    fn skip_to_line_end(&mut self) {
        loop {
            match self.peek().0 {
                Item::Tok(Tok::Newline) => {
                    self.bump();
                    return;
                }
                Item::Tok(Tok::Eof) | Item::Tok(Tok::Dedent) => return,
                _ => {
                    self.bump();
                }
            }
        }
    }

    // Program & top level (docs/13 §1: toplevel = use | function | structure
    // | test | doccomment statement)

    fn program(&mut self) -> Program {
        let mut items = Vec::new();
        loop {
            match self.peek().0 {
                Item::Tok(Tok::Eof) => break,
                Item::Tok(Tok::Newline) | Item::Tok(Tok::Dedent) => {
                    self.bump();
                }
                Item::Kw(Kw::Function) => match self.function_decl() {
                    Ok(f) => items.push(AstItem::Function(f)),
                    Err(()) => self.skip_decl(),
                },
                // 17.3: `export function …`, the C-ABI entry point.
                Item::Kw(Kw::Export) => {
                    if let Some(item) = self.export_decl() {
                        items.push(item);
                    }
                }
                Item::Kw(Kw::Structure) => match self.structure_decl() {
                    Ok(s) => items.push(AstItem::Structure(s)),
                    Err(()) => self.skip_decl(),
                },
                Item::Kw(Kw::Class) => match self.class_decl() {
                    Ok(c) => items.push(AstItem::Class(c)),
                    Err(()) => self.skip_decl(),
                },
                Item::Kw(Kw::Interface) => match self.interface_decl() {
                    Ok(i) => items.push(AstItem::Interface(i)),
                    Err(()) => self.skip_decl(),
                },
                Item::Kw(Kw::Kind) => match self.kind_decl() {
                    Ok(k) => items.push(AstItem::Kind(k)),
                    Err(()) => self.skip_decl(),
                },
                // `a type called score is a number` (8.4): the alias statement.
                Item::Kw(Kw::A)
                    if matches!(self.items.get(self.pos + 1), Some((Item::Tok(Tok::WordRun(w)), _)) if w == &["type"]) =>
                {
                    match self.type_alias_decl() {
                        Ok(a) => items.push(AstItem::TypeAlias(a)),
                        Err(()) => self.skip_to_line_end(),
                    }
                }
                Item::Kw(Kw::Test) => match self.test_decl() {
                    Ok(t) => items.push(AstItem::Test(t)),
                    Err(()) => self.skip_decl(),
                },
                Item::Kw(Kw::Use) => match self.use_decl() {
                    Ok(u) => items.push(AstItem::Use(u)),
                    Err(()) => self.skip_to_line_end(),
                },
                // 17.2: `from the C library "name"`, the FFI block.
                Item::Kw(Kw::From) => match self.c_library_decl() {
                    Ok(c) => items.push(AstItem::CLibrary(c)),
                    Err(()) => self.skip_decl(),
                },
                // 16.2: `at compile time`, a value-level comptime region.
                Item::Kw(Kw::AtCompileTime) => match self.comptime_decl() {
                    Ok(c) => items.push(AstItem::Comptime(c)),
                    Err(()) => self.skip_decl(),
                },
                _ => match self.statement() {
                    Ok(Some(stmt)) => items.push(AstItem::Stmt(stmt)),
                    Ok(None) => {}
                    Err(()) => self.skip_to_line_end(),
                },
            }
        }
        Program { items }
    }

    /// Recovery for a failed declaration: skip balanced lines/blocks until the dedent back to top level (declarations own an indented block).
    fn skip_decl(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek().0 {
                Item::Tok(Tok::Eof) => return,
                Item::Tok(Tok::Indent) => {
                    depth += 1;
                    self.bump();
                }
                Item::Tok(Tok::Dedent) => {
                    self.bump();
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    // Types (7.10, M0 subset; docs/13 §2 `type`)

    /// `type = ["a"|"an"] ( "number" | "decimal" | "text" | "boolean" | "a list of" type
    ///      | "a map from" type "to" type | "a pair of" type "and" type | usertype )`
    fn parse_type(&mut self, expecting: &str) -> PResult<TypeExpr> {
        // optional article (`takes a list of numbers called scores`, `returns a number`, but `takes number called x` too)
        self.eat_kw(Kw::A);
        self.eat_kw(Kw::An);
        match self.peek_kw() {
            Some(Kw::Number) => {
                self.bump();
                self.parse_option_suffix(TypeExpr::Number)
            }
            Some(Kw::Decimal) => {
                self.bump();
                self.parse_option_suffix(TypeExpr::Decimal)
            }
            Some(Kw::Text) => {
                self.bump();
                self.parse_option_suffix(TypeExpr::Text)
            }
            Some(Kw::Boolean) => {
                self.bump();
                self.parse_option_suffix(TypeExpr::Boolean)
            }
            Some(Kw::CNumber) => {
                self.bump();
                self.parse_option_suffix(TypeExpr::CNumber)
            }
            Some(Kw::CDecimal) => {
                self.bump();
                self.parse_option_suffix(TypeExpr::CDecimal)
            }
            Some(Kw::CString) => {
                self.bump();
                self.parse_option_suffix(TypeExpr::CString)
            }
            Some(Kw::AListOf) => {
                self.bump();
                let elem = self.parse_type("After `a list of`, write the element type.")?;
                Ok(TypeExpr::List(Box::new(elem)))
            }
            Some(Kw::AMapFrom) => {
                self.bump();
                let k = self.parse_type("`a map from` needs a key type.")?;
                self.expect_kw(Kw::To, "the word `to` (between the map's key and value types)")?;
                let v = self.parse_type("After `to`, write the value type.")?;
                Ok(TypeExpr::Map(Box::new(k), Box::new(v)))
            }
            // 14.3: `a channel of T`, the typed FIFO channel.
            Some(Kw::AChannelOf) => {
                self.bump();
                let elem = self.parse_type("After `a channel of`, write the message type.")?;
                Ok(TypeExpr::Channel(Box::new(elem)))
            }
            Some(Kw::APairOf) => {
                self.bump();
                let a = self.parse_type("`a pair of` needs the first type.")?;
                self.expect_kw(Kw::And, "the word `and` (joining the pair's types)")?;
                let b = self.parse_type("After `and`, write the second type.")?;
                Ok(TypeExpr::Pair(Box::new(a), Box::new(b)))
            }
            _ => {
                // The type parameter (12.1/12.2): `takes anything called x` and `takes some type called x` are the frozen word spellings of one concept.
                // Both arrive as WordRuns (no reserved Kw), so recognize them before the User-name fallback; otherwise `some type called items` is eaten as a two-word name.
                let is_type_param = matches!(self.peek(), (Item::Tok(Tok::WordRun(w)), _)
                    if w == ["anything"].as_slice()
                        || w == ["some", "type"].as_slice()
                        || (w.last().map(|s| s.as_str()) == Some("that")
                            && match &w[..w.len() - 1] {
                                [s] if s == "anything" => true,
                                [s, t] if s == "some" && t == "type" => true,
                                _ => false,
                            }));
                if is_type_param {
                    // One bump: the WordRun already carries both words of `some type` (word runs break only at keywords).
                    // 12.3's constraint suffix: `that does <interface>`.
                    // `that` is no keyword either, so it rides the same run (`anything that does …`); split it back out first so the suffix parser sees a clean `that` run.
                    let trailing_that = matches!(&self.peek().0,
                        Item::Tok(Tok::WordRun(w)) if w.last().map(|s| s.as_str()) == Some("that"));
                    let run_span = self.peek().1;
                    self.bump();
                    if trailing_that {
                        self.items
                            .insert(self.pos, (Item::Tok(Tok::WordRun(vec!["that".to_string()])), run_span));
                    }
                    let iface = self.parse_constraint_suffix()?;
                    // The option tail composes with type parameters too (`returns some type?`: the option of whatever the call site's element type is).
                    return self.parse_option_suffix(TypeExpr::TypeParam { iface });
                }
                // usertype: any name word run
                match self.peek_tok() {
                    Some(Tok::WordRun(_)) => {
                        let name = self.parse_name(expecting)?;
                        let ty = TypeExpr::User(name);
                        self.parse_option_suffix(ty)
                    }
                    _ => {
                        let (item, span) = self.peek();
                        self.errors.push(
                            Diagnostic::error("E0208", format!("I expected a type here ({expecting})."), span)
                                .with_note(format!("found: {}", item_text(item))),
                        );
                        Err(())
                    }
                }
            }
        }
    }

    /// 12.3's constraint suffix on a type parameter: `that does <interface>` (optional).
    /// `that` and `does` arrive as WordRuns (`does` is a keyword only inside class headers' `does` lists; here it follows a plain word), so the suffix is matched by word shape: run "that", keyword `does`, then the interface's name run.
    fn parse_constraint_suffix(&mut self) -> PResult<Option<(String, Span)>> {
        let at = self.peek().1;
        let is_that = matches!(self.peek(), (Item::Tok(Tok::WordRun(w)), _)
            if w == ["that"].as_slice());
        if !is_that {
            return Ok(None);
        }
        self.bump();
        if !matches!(self.peek_kw(), Some(Kw::Does)) {
            let (_, span) = self.peek();
            self.errors.push(Diagnostic::error(
                "E0201",
                "I expected the word `does` here (a constraint reads `that does <interface>`).",
                span,
            ));
            return Err(());
        }
        self.bump();
        let name = self.parse_name("`that does` must be followed by the interface's name")?;
        let _ = at;
        Ok(Some((name.display(), at.to(name.span))))
    }

    /// The option-type suffixes (8.5, R-18): after a type, `?` or the word form `or nothing` spells the same optional type.
    /// Applied to atomic heads (number?, text?) and user types (shape? / a shape or nothing); the compound heads (`a list of …`) carry their own option tail inside their element type.
    fn parse_option_suffix(&mut self, ty: TypeExpr) -> PResult<TypeExpr> {
        if self.eat_tok(&Tok::QuestionMark).is_some() {
            return Ok(TypeExpr::OptionT(Box::new(ty)));
        }
        if self.peek_kw() == Some(Kw::OrNothing) {
            self.bump();
            return Ok(TypeExpr::OptionT(Box::new(ty)));
        }
        Ok(ty)
    }

    // Declarations (7.8 clauses, 7.11 structures, 5.1 tests, 7.13 use)

    /// `a type called <name> is a <type>` (8.4, M1–M2): one line, no block.
    /// The name is an ordinary name (multi-word allowed, like any name); the type is the full type grammar (aliases of aliases compose).
    fn type_alias_decl(&mut self) -> PResult<ast::TypeAliasDecl> {
        let start = self.expect_kw(Kw::A, "the word `a` (as in `a type called score is a number`)")?;
        // The `type` head word: not a keyword, so it arrived as a one-word name-run, so take it directly.
        match self.peek() {
            (Item::Tok(Tok::WordRun(w)), span) if w == &["type"] => {
                self.bump();
                let _ = span;
            }
            _ => {
                let (item, span) = self.peek();
                self.errors.push(
                    Diagnostic::error(
                        "E0201",
                        "I expected the word `type` here (as in `a type called score is a number`).",
                        span,
                    )
                    .with_note(format!("found: {}", item_text(item))),
                );
                return Err(());
            }
        }
        self.expect_kw(Kw::Called, "the word `called` (between `type` and the new type's name)")?;
        let name = self.parse_name("`called` must be followed by the new type's name")?;
        self.expect_kw(Kw::IsA, "the words `is a` (between the new type's name and its real type)")?;
        self.splice_absorbed_type_article();
        let ty = self.parse_type("After `is a`, write the type this new name stands for (like `a number`).")?;
        let span = start.to(ty_span(&ty));
        self.end_of_line("the type alias line")?;
        Ok(ast::TypeAliasDecl { name, ty, span })
    }

    /// The `is a` phrase absorbs the article of a compound type head: `is a list of number` lexes as IsA, `"list"`, `of` (likewise map/pair).
    /// Splice the two tokens back into the single `a list of` phrase token so `parse_type` sees the ordinary grammar.
    /// This is parser-local: the frozen phrase set is untouched (docs/13 §2).
    fn splice_absorbed_type_article(&mut self) {
        let merged = match self.items.get(self.pos) {
            Some((Item::Tok(Tok::WordRun(w)), _)) if w == &["list"] => Some(Kw::AListOf),
            Some((Item::Tok(Tok::WordRun(w)), _)) if w == &["map"] => Some(Kw::AMapFrom),
            Some((Item::Tok(Tok::WordRun(w)), _)) if w == &["pair"] => Some(Kw::APairOf),
            _ => None,
        };
        let Some(kw) = merged else { return };
        // The head's companion preposition must follow (`list of`, `map from`, `pair of`).
        // Anything else is not a type head.
        let companion = matches!(self.items.get(self.pos + 1).map(|(i, _)| i), Some(Item::Kw(Kw::Of | Kw::From)));
        let correct = match kw {
            Kw::AMapFrom => matches!(self.items.get(self.pos + 1).map(|(i, _)| i), Some(Item::Kw(Kw::From))),
            _ => matches!(self.items.get(self.pos + 1).map(|(i, _)| i), Some(Item::Kw(Kw::Of))),
        };
        if !companion || !correct {
            return;
        }
        let start = self.items[self.pos].1;
        let end = self.items[self.pos + 1].1;
        self.items.splice(self.pos..self.pos + 2, [(Item::Kw(kw), start.to(end))]);
    }

    /// `function name {clause} block` (7.8, M0 clauses: takes/returns/can fail).
    /// Clause order is fixed (7.8: trivially parseable, which is the point).
    fn function_decl(&mut self) -> PResult<FunctionDecl> {
        let start = self.expect_kw(Kw::Function, "the word `function`")?;
        let name = self.parse_name("`function` must be followed by a name")?;
        // 10.3: the receiver word is the construction's first parameter, so a user function may not collide with the mangled construction name.
        if name.words.len() == 2 && name.words[0] == "construction" {
            self.errors.push(Diagnostic::error(
                "E0201",
                "`construction` starts a class's named constructor — a function cannot use it as its own name.",
                name.span,
            ));
            return Err(());
        }
        // 7.8 layout: the header line ends, then the body block opens.
        // The `takes`/`returns`/`can fail` clauses live at the top of that same block, at body indent (7.8's example: clauses and statements share it).
        self.eat_newline_before_indent();
        let block_open = self.eat_tok(&Tok::Indent);
        if block_open.is_none() {
            let (_, span) = self.peek();
            self.errors.push(Diagnostic::error(
                "E0202",
                "This function needs a body indented under its header.",
                span,
            ));
            return Err(());
        }
        let mut params = Vec::new();
        let mut returns = None;
        let mut can_fail = false;
        loop {
            match self.peek_kw() {
                Some(Kw::Takes) => {
                    self.bump();
                    params.push(self.takes_clause()?);
                }
                Some(Kw::Returns) => {
                    self.bump();
                    let ty = self.parse_type("After `returns`, write a type (like `a number`).")?;
                    returns = Some(ty);
                    self.end_of_line("the `returns` clause")?;
                }
                Some(Kw::CanFail) => {
                    self.bump();
                    can_fail = true;
                    self.end_of_line("the `can fail` clause")?;
                }
                _ => break,
            }
        }
        let body = self.block_after_open(block_open.unwrap())?;
        let span = start.to(body.span);
        Ok(FunctionDecl { name, params, returns, can_fail, exported: false, body, span })
    }

    /// 17.3: `export function <name> …`: a function emitted with C ABI and a public C symbol (its words joined by underscores).
    /// Structures are not exported yet: their C layout needs the M4 alignment/packing rules (18.3), and emitting a guessed layout would be worse than refusing.
    fn export_decl(&mut self) -> Option<AstItem> {
        let start = self.expect_kw(Kw::Export, "the word `export`").ok()?;
        match self.peek_kw() {
            Some(Kw::Function) => match self.function_decl() {
                Ok(mut f) => {
                    f.exported = true;
                    f.span = start.to(f.span);
                    Some(AstItem::Function(f))
                }
                Err(()) => {
                    self.skip_decl();
                    None
                }
            },
            Some(Kw::Structure) => {
                // Leave the structure for the normal item parser; one clear diagnostic is better than cascading errors.
                let (_, span) = self.peek();
                self.errors.push(
                    Diagnostic::error(
                        "E0201",
                        "`export` marks a function in this build; exporting a structure needs the layout rules that arrive at M4.",
                        span,
                    )
                    .with_explanation(
                        "A C caller must agree with the structure's exact field offsets and alignment. Lagom's `is packed to`/`is aligned to` layout controls are M4 (18.3), so the compiler will not guess a C layout before then.",
                    )
                    .with_fix("export functions that take C number, C decimal, or C string values"),
                );
                None
            }
            _ => {
                let (item, span) = self.peek();
                self.errors.push(
                    Diagnostic::error(
                        "E0201",
                        "`export` must be followed by `function`.",
                        span,
                    )
                    .with_explanation(
                        "An exported declaration answers C callers: `export function lagom add` gives C a function symbol named `lagom_add`.",
                    )
                    .with_note(format!("found: {}", item_text(item)))
                    .with_fix("export function <name>"),
                );
                self.skip_to_line_end();
                None
            }
        }
    }

    /// The statements of an already-opened block (function bodies: clauses have been consumed at the top of the block).
    /// Consumes the closing Dedent.
    fn block_after_open(&mut self, is: Span) -> PResult<Block> {
        let mut stmts = Vec::new();
        loop {
            if self.at_dedent() || self.at_eof() {
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            match self.statement() {
                Ok(Some(s)) => stmts.push(s),
                Ok(None) => {}
                Err(()) => self.skip_to_line_end(),
            }
        }
        self.expect_tok(Tok::Dedent, "the end of this block (un-dent)")?;
        let span = is.to(self.peek().1);
        Ok(Block { stmts, span })
    }

    /// One `takes` clause (7.8): `takes number called x`, `takes a list of numbers called scores`, `takes number of correct answers` (filler `of`, name `correct answers`).
    fn takes_clause(&mut self) -> PResult<Param> {
        let start = self.peek().1;
        // 9.6: the mode word sits between the article and the type: `takes an owned buffer called input`, `takes a borrowed text …`.
        // The article is lookahead only; a plain `takes a number` still hands its article to the type parser.
        let mode = match (self.peek_kw(), self.peek_at(1).0) {
            (Some(Kw::A) | Some(Kw::An), Item::Kw(Kw::Owned)) => {
                self.bump();
                self.bump();
                ParamMode::Owned
            }
            (Some(Kw::A) | Some(Kw::An), Item::Kw(Kw::Borrowed)) => {
                self.bump();
                self.bump();
                ParamMode::Borrowed
            }
            _ => ParamMode::None,
        };
        let ty = self.parse_type("After `takes`, write a type (like `a number`).")?;
        // filler `of` (7.8): only after a complete atomic type.
        // That is exactly the bounded backtrack point of R-14, and at M0 it needs no backtrack: every compound type here consumes its own `of`/`to`/`and` first.
        self.eat_kw(Kw::Of);
        self.eat_kw(Kw::Called);
        let name = self.parse_name("`takes` needs a name for this parameter")?;
        self.end_of_line("the `takes` clause")?;
        let span = start.to(name.span);
        Ok(Param { name, ty, mode, span })
    }

    /// `at compile time` (16.2): an indented block of statements and function declarations the compiler evaluates before the program exists.
    fn comptime_decl(&mut self) -> PResult<ComptimeDecl> {
        let start = self.expect_kw(Kw::AtCompileTime, "`at compile time`")?;
        self.end_of_line("the `at compile time` header")?;
        self.eat_newline_before_indent();
        let Some(_) = self.eat_tok(&Tok::Indent) else {
            let (_, span) = self.peek();
            self.errors.push(
                Diagnostic::error(
                    "E0202",
                    "`at compile time` needs its work indented under the header.",
                    span,
                )
                .with_fix("at compile time\n    make table equal to build the table"),
            );
            return Err(());
        };
        let mut functions = Vec::new();
        let mut body = Vec::new();
        loop {
            if self.at_eof() {
                break;
            }
            if self.at_dedent() {
                self.bump();
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            if self.peek_kw() == Some(Kw::Function) {
                match self.function_decl() {
                    Ok(f) => functions.push(f),
                    Err(()) => self.skip_to_line_end(),
                }
            } else {
                match self.statement() {
                    Ok(Some(s)) => body.push(s),
                    Ok(None) => {}
                    Err(()) => self.skip_to_line_end(),
                }
            }
        }
        let end = functions.last().map(|f| f.name.span).unwrap_or(start);
        Ok(ComptimeDecl {
            functions,
            body,
            span: start.to(end),
        })
    }

    /// `from the C library "name"` (17.2): an indented block of foreign function declarations.
    /// The header is fixed English; only the library name is a value.
    fn c_library_decl(&mut self) -> PResult<CLibraryDecl> {
        let start = self.expect_kw(Kw::From, "the word `from`")?;
        let the = self.parse_name("`from` must be followed by `the C library`")?;
        if the.display() != "the" {
            self.errors.push(
                Diagnostic::error(
                    "E0201",
                    "After `from`, write `the C library`.",
                    the.span,
                )
                .with_explanation(
                    "A C declaration reads `from the C library \"name\"`, then an indented block of `function` declarations (17.2).",
                )
                .with_fix("from the C library \"libsqlite3\""),
            );
            return Err(());
        }
        self.expect_kw(Kw::CLibrary, "the words `C library`")?;
        let library = match self.peek().0 {
            Item::Tok(Tok::Text(name)) => {
                let name = name.clone();
                self.bump();
                name
            }
            _ => {
                let (_, span) = self.peek();
                self.errors.push(
                    Diagnostic::error(
                        "E0201",
                        "After `C library`, write the library's name in quotes.",
                        span,
                    )
                    .with_explanation(
                        "The quoted name is the linker's library name — `\"libsqlite3\"` for SQLite (17.2).",
                    )
                    .with_fix("from the C library \"libsqlite3\""),
                );
                return Err(());
            }
        };
        self.end_of_line("the `from the C library` header")?;
        self.eat_newline_before_indent();
        let Some(_) = self.eat_tok(&Tok::Indent) else {
            let (_, span) = self.peek();
            self.errors.push(Diagnostic::error(
                "E0202",
                "This C library needs its functions indented under the header.",
                span,
            ));
            return Err(());
        };
        let mut functions = Vec::new();
        loop {
            if self.at_eof() {
                break;
            }
            if self.at_dedent() {
                self.bump();
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            if self.peek_kw() == Some(Kw::Function) {
                match self.foreign_function() {
                    Ok(f) => functions.push(f),
                    Err(()) => self.skip_to_line_end(),
                }
            } else {
                let (_, span) = self.peek();
                self.errors.push(Diagnostic::error(
                    "E0201",
                    "A C library block holds `function` declarations.",
                    span,
                ));
                self.skip_to_line_end();
            }
        }
        let end = functions.last().map(|f| f.span).unwrap_or(start);
        Ok(CLibraryDecl {
            library,
            functions,
            span: start.to(end),
        })
    }

    /// One foreign function: `function sqlite3 libversion` + indented `takes`/`returns` clauses.
    /// No body: the symbol is C's (17.2).
    fn foreign_function(&mut self) -> PResult<ForeignFunction> {
        let start = self.expect_kw(Kw::Function, "the word `function`")?;
        // The C symbol is written as words and joined with underscores; C names may contain words that are Lagom keywords (`sqlite3 libversion number`), so read the rest of the line as words rather than through the ordinary name production.
        let name_span = self.peek().1;
        let mut words: Vec<String> = Vec::new();
        while !self.at_newline() && !self.at_eof() {
            match self.peek().0 {
                Item::Tok(Tok::WordRun(ws)) => {
                    words.extend(ws.iter().cloned());
                    self.bump();
                }
                Item::Kw(k) => {
                    words.push(kw_text(*k).to_string());
                    self.bump();
                }
                _ => break,
            }
        }
        if words.is_empty() {
            self.errors.push(Diagnostic::error(
                "E0201",
                "`function` must be followed by its C name.",
                name_span,
            ));
            return Err(());
        }
        let name = Name {
            words,
            span: name_span,
        };
        self.end_of_line("the foreign function header")?;
        self.eat_newline_before_indent();
        let Some(_) = self.eat_tok(&Tok::Indent) else {
            let (_, span) = self.peek();
            self.errors.push(
                Diagnostic::error(
                    "E0202",
                    "This C function needs its `takes`/`returns` clauses indented under the header.",
                    span,
                )
                .with_note("a C function is a signature, not a body"),
            );
            return Err(());
        };
        let mut params = Vec::new();
        let mut returns = None;
        let mut symbol = None;
        loop {
            if self.at_eof() {
                break;
            }
            if self.at_dedent() {
                self.bump();
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            match self.peek_kw() {
                Some(Kw::Takes) => {
                    self.bump();
                    params.push(self.takes_clause()?);
                }
                // `is called "sqlite3_libversion_number"`: the C symbol when the Lagom name differs from the C name.
                Some(Kw::Is) => {
                    self.bump();
                    self.expect_kw(Kw::Called, "the word `called`")?;
                    match self.peek().0 {
                        Item::Tok(Tok::Text(s)) => {
                            symbol = Some(s.clone());
                            self.bump();
                        }
                        _ => {
                            let (_, span) = self.peek();
                            self.errors.push(
                                Diagnostic::error(
                                    "E0201",
                                    "After `is called`, write the C symbol in quotes.",
                                    span,
                                )
                                .with_fix("is called \"sqlite3_libversion_number\""),
                            );
                        }
                    }
                    self.end_of_line("the `is called` clause")?;
                }
                Some(Kw::Returns) => {
                    self.bump();
                    let ty = self.parse_type("After `returns`, write a C type.")?;
                    self.end_of_line("the `returns` clause")?;
                    returns = Some(ty);
                }
                _ => {
                    let (_, span) = self.peek();
                    self.errors.push(
                        Diagnostic::error(
                            "E0201",
                            "A C function has only `takes` and `returns` clauses.",
                            span,
                        )
                        .with_note("the body lives in C, not in the declaration"),
                    );
                    self.skip_to_line_end();
                }
            }
        }
        let Some(returns) = returns else {
            self.errors.push(
                Diagnostic::error(
                    "E0201",
                    "A C function must say `returns`.",
                    name.span,
                )
                .with_explanation(
                    "C calls return values, never implicit failures (R-20.4); the declaration must name the returned C type.",
                )
                .with_fix("returns a C number"),
            );
            return Err(());
        };
        let end = params.last().map(|p| p.span).unwrap_or(name.span);
        Ok(ForeignFunction {
            name,
            symbol,
            params,
            returns,
            span: start.to(end),
        })
    }

    /// `structure name ⏎ INDENT { has <name> of type <type> ⏎ } DEDENT` (7.11).
    fn structure_decl(&mut self) -> PResult<StructureDecl> {
        let start = self.expect_kw(Kw::Structure, "the word `structure`")?;
        let name = self.parse_name("`structure` must be followed by a name")?;
        self.end_of_line("the structure header")?;
        let fields = self.fields_block()?;
        let end = fields
            .last()
            .map(|f: &FieldDecl| f.span)
            .unwrap_or(start);
        Ok(StructureDecl { name, fields, span: start.to(end) })
    }

    /// `interface name ⏎ INDENT { can <name> [body] } DEDENT` (10.6).
    /// A `can` line without a body is a requirement; with a body it is a default implementation (10.6: "default methods included via `can` bodies"), synthesized as a receiver-first function of the interface's own name; sema re-targets copies to the conforming class.
    fn interface_decl(&mut self) -> PResult<InterfaceDecl> {
        let start = self.expect_kw(Kw::Interface, "the word `interface`")?;
        let name = self.parse_name("`interface` must be followed by the interface's name")?;
        self.end_of_line("the interface header")?;
        let Some(_is) = self.eat_tok(&Tok::Indent) else {
            let (_, span) = self.peek();
            self.errors.push(Diagnostic::error(
                "E0202",
                "This interface needs its methods indented under its header.",
                span,
            ));
            return Err(());
        };
        let mut methods: Vec<(Name, Option<FunctionDecl>)> = Vec::new();
        loop {
            if self.at_dedent() || self.at_eof() {
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            match self.peek_kw() {
                Some(Kw::Can) => {
                    let mstart = self.peek().1;
                    self.bump();
                    let mut mname = self.parse_name("`can` must be followed by the method's name")?;
                    // Same `to`-tail rule as class methods (§70's `can compare to`).
                    if self.peek_kw() == Some(Kw::To) {
                        let to_span = self.bump().1;
                        mname.words.push("to".to_string());
                        mname.span = mname.span.to(to_span);
                    }
                    // 11.3's frozen method name `give next`: `next` is also the `next round` keyword, so a bare header would end the name at `give`.
                    // Like the `to` case, a trailing `next` on the header line cannot open any clause, so it joins the name.
                    // The call-site path has matched since the protocol landed.
                    if self.peek_kw() == Some(Kw::Next) {
                        let next_span = self.bump().1;
                        mname.words.push("next".to_string());
                        mname.span = mname.span.to(next_span);
                    }
                    self.end_of_line("the method header")?;
                    // The body is optional: absent = requirement, present = default (same block layout as a class method's).
                    self.eat_newline_before_indent();
                    let Some(block_open) = self.eat_tok(&Tok::Indent) else {
                        methods.push((mname, None));
                        continue;
                    };
                    let mut params = vec![Param {
                        name: Name { words: vec!["myself".to_string()], span: mname.span },
                        ty: TypeExpr::User(name.clone()),
                        mode: ParamMode::None,
                        span: mname.span,
                    }];
                    let mut returns = None;
                    let mut can_fail = false;
                    loop {
                        match self.peek_kw() {
                            Some(Kw::Takes) => {
                                self.bump();
                                params.push(self.takes_clause()?);
                            }
                            Some(Kw::Returns) => {
                                self.bump();
                                let ty =
                                    self.parse_type("After `returns`, write a type (like `a number`).")?;
                                returns = Some(ty);
                                self.end_of_line("the `returns` clause")?;
                            }
                            Some(Kw::CanFail) => {
                                self.bump();
                                can_fail = true;
                                self.end_of_line("the `can fail` clause")?;
                            }
                            _ => break,
                        }
                    }
                    let body = self.block_after_open(block_open)?;
                    let full_name = format!("method {} {}", name.display(), mname.display());
                    let fd = FunctionDecl {
                        name: Name { words: vec![full_name], span: mname.span },
                        params,
                        returns,
                        can_fail,
                        exported: false,
                        body,
                        span: mstart.to(self.peek().1),
                    };
                    methods.push((mname, Some(fd)));
                }
                _ => {
                    let (item, span) = self.peek();
                    self.errors.push(
                        Diagnostic::error("E0201", "I expected `can` here.", span)
                            .with_explanation(
                                "An interface's body is `can <name>` method lines — with a body for a default implementation.",
                            )
                            .with_note(format!("found: {}", item_text(item))),
                    );
                    return Err(());
                }
            }
        }
        self.expect_tok(Tok::Dedent, "the end of this interface's body (un-dent)")?;
        let end = methods
            .last()
            .map(|(n, f)| f.as_ref().map_or(n.span, |d| d.span))
            .unwrap_or(start);
        Ok(InterfaceDecl { name, methods, span: start.to(end) })
    }

    /// `class name ⏎ INDENT { has … | can <name> … block } DEDENT` (10.2).
    /// Methods are parsed straight into receiver-first functions (R-2: "methods are functions that take the object first"): the receiver param is named `myself` (10.2's reserved receiver word) and typed by the class's own name, so field reads on `myself` type-check like any struct's.
    fn class_decl(&mut self) -> PResult<ClassDecl> {
        let start = self.expect_kw(Kw::Class, "the word `class`")?;
        let name = self.parse_name("`class` must be followed by the class's name")?;
        // Header suffixes (10.5/10.6): `extends <class>` and `does <interface>, <interface>`, comma or `and` separated.
        let mut extends = None;
        let mut does = Vec::new();
        loop {
            match self.peek_kw() {
                Some(Kw::Extends) => {
                    self.bump();
                    let base = self.parse_name("`extends` must be followed by the base class's name")?;
                    extends = Some(base);
                }
                Some(Kw::Does) => {
                    self.bump();
                    loop {
                        let iface =
                            self.parse_name("`does` must be followed by an interface's name")?;
                        does.push(iface);
                        if self.eat_tok(&Tok::Comma).is_none() && self.eat_kw(Kw::And).is_none() {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
        self.end_of_line("the class header")?;
        let Some(_is) = self.eat_tok(&Tok::Indent) else {
            let (_, span) = self.peek();
            self.errors.push(Diagnostic::error(
                "E0202",
                "This class needs fields and methods indented under its header.",
                span,
            ));
            return Err(());
        };
        let mut fields = Vec::new();
        let mut constructions: Vec<FunctionDecl> = Vec::new();
        let mut methods: Vec<(Name, FunctionDecl)> = Vec::new();
        let mut deinit: Option<FunctionDecl> = None;
        loop {
            if self.at_dedent() || self.at_eof() {
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            match self.peek_kw() {
                Some(Kw::Has) => {
                    let fstart = self.peek().1;
                    self.bump();
                    // 14.4: `has [shared] <name> of type <T> [guarded by a lock]`.
                    // The two halves are a pair: a shared field without its guard has no protection to promise, and a guard with no shared field protects nothing.
                    // Both are refused here, where the reader can point at the field line.
                    let shared = self.eat_kw(Kw::Shared).is_some();
                    let fname = self.parse_name("`has` must be followed by the field's name")?;
                    self.expect_kw(Kw::OfType, "the words `of type`")?;
                    let ty = self.parse_type("After `of type`, write the field's type.")?;
                    let tspan = ty_span(&ty);
                    let mut guarded = false;
                    if self.eat_kw(Kw::Guarded).is_some() {
                        self.expect_kw(Kw::By, "the word `by`")?;
                        self.expect_kw(Kw::A, "the word `a`")?;
                        let lock = self.parse_name("the word `lock`")?;
                        if lock.display() != "lock" {
                            self.errors.push(
                                Diagnostic::error(
                                    "E0403",
                                    "The guard's subject is the built-in `lock`.",
                                    lock.span,
                                )
                                .with_explanation(
                                    "A `shared` field is protected by the built-in per-object lock: `guarded by a lock`. Lagom does not let a field name its own mutex type — one guard per shared object keeps the held-for-the-whole-body rule simple to state.",
                                )
                                .with_fix(format!("guarded by a lock")),
                            );
                        }
                        guarded = true;
                    }
                    self.end_of_line("the field line")?;
                    if shared && !guarded {
                        self.errors.push(
                            Diagnostic::error(
                                "E0403",
                                format!("`{}` is `shared` but does not say its guard.", fname.display()),
                                fstart.to(tspan),
                            )
                            .with_explanation(
                                "A `shared` field is touched by more than one task, so its class must say what protects it. The guard is what makes the sharing safe: entering a method acquires it, and it is held for the whole method body.",
                            )
                            .with_fix(format!(
                                "has shared {} of type {} guarded by a lock",
                                fname.display(),
                                ty.display()
                            ))
                            .with_fix_why(
                                "the guard clause names the lock that serializes every touch of the shared field",
                            ),
                        );
                    }
                    if guarded && !shared {
                        self.errors.push(
                            Diagnostic::error(
                                "E0403",
                                "`guarded by a lock` only belongs on a `shared` field.",
                                fstart.to(tspan),
                            )
                            .with_explanation(
                                "An ordinary field is owned by one object and never crosses a task boundary, so it has nothing to guard. Only a `shared` field is reached by several tasks at once.",
                            )
                            .with_fix(format!(
                                "has {} of type {}",
                                fname.display(),
                                ty.display()
                            ))
                            .with_fix_why("without `shared` there is no cross-task access for the guard to serialize"),
                        );
                    }
                    fields.push(FieldDecl { name: fname, ty, span: fstart.to(tspan), shared });
                }
                Some(Kw::Construction) => {
                    // 10.3: `construction`, a named constructor.
                    // The clause body parses exactly like a function's (takes-clauses, then the indented block); the parser synthesizes a receiver-first function (R-2) named `construction <class>` whose implicit tail is `gives back myself` (10.3: the construction hands back the new object).
                    // Sema enforces the Swift rule on the body and dispatches the call by argument names (D-14).
                    let cstart = self.peek().1;
                    self.bump();
                    self.end_of_line("the `construction` header")?;
                    self.eat_newline_before_indent();
                    let block_open = self.eat_tok(&Tok::Indent);
                    let Some(block_open) = block_open else {
                        let (_, span) = self.peek();
                        self.errors.push(Diagnostic::error(
                            "E0202",
                            "This construction clause needs a body indented under its header.",
                            span,
                        ));
                        return Err(());
                    };
                    let mut params = Vec::new();
                    params.push(Param {
                        name: Name { words: vec!["myself".to_string()], span: cstart },
                        ty: TypeExpr::User(name.clone()),
                        mode: ParamMode::None,
                        span: cstart,
                    });
                    loop {
                        match self.peek_kw() {
                            Some(Kw::Takes) => {
                                self.bump();
                                params.push(self.takes_clause()?);
                            }
                            Some(Kw::CanFail) => {
                                self.bump();
                                self.end_of_line("the `can fail` clause")?;
                            }
                            _ => break,
                        }
                    }
                    let body = self.block_after_open(block_open)?;
                    // Implicit tail: the construction hands back the new object (10.3).
                    // The span is the body's so it lowers with the body.
                    let body_stmts = body.stmts.clone();
                    constructions.push(FunctionDecl {
                        name: Name {
                            words: vec![format!("construction {}", name.display())],
                            span: cstart,
                        },
                        params,
                        returns: Some(TypeExpr::User(name.clone())),
                        can_fail: false,
                        exported: false,
                        body: Block {
                            stmts: {
                                let mut s = body_stmts;
                                s.push(Stmt::GiveBack {
                                    value: Expr::Name {
                                        name: Name {
                                            words: vec!["myself".to_string()],
                                            span: cstart,
                                        },
                                        span: cstart,
                                    },
                                    span: cstart,
                                });
                                s
                            },
                            span: body.span,
                        },
                        span: cstart.to(self.peek().1),
                    });
                }
                Some(Kw::BeforeLastReferenceDisappears) => {
                    // 10.4: the finalizer clause.
                    // The parser synthesizes a receiver-first function (R-2) named `deinit <class>`; sema enforces R-20.3 (finalizers cannot fail) and the backends hook it to the last-reference drop.
                    // There is no `takes`/`returns`/`can fail` grammar on a finalizer here: cleanup takes nothing, returns nothing, cannot fail.
                    let dstart = self.peek().1;
                    self.bump();
                    self.end_of_line("the `before last reference disappears` header")?;
                    self.eat_newline_before_indent();
                    let block_open = self.eat_tok(&Tok::Indent);
                    let Some(block_open) = block_open else {
                        let (_, span) = self.peek();
                        self.errors.push(Diagnostic::error(
                            "E0202",
                            "This finalizer needs a body indented under its header.",
                            span,
                        ));
                        return Err(());
                    };
                    let body = self.block_after_open(block_open)?;
                    let full_name = format!("deinit {}", name.display());
                    let fd = FunctionDecl {
                        name: Name { words: vec![full_name.clone()], span: dstart },
                        params: vec![Param {
                            name: Name { words: vec!["myself".to_string()], span: dstart },
                            ty: TypeExpr::User(name.clone()),
                            mode: ParamMode::None,
                            span: dstart,
                        }],
                        returns: None,
                        can_fail: false,
                        exported: false,
                        body,
                        span: dstart.to(self.peek().1),
                    };
                    if deinit.is_some() {
                        self.errors.push(Diagnostic::error(
                            "E0376",
                            format!("`{}` already has a `before last reference disappears` clause.", name.display()),
                            dstart,
                        ));
                        return Err(());
                    }
                    let _ = &full_name;
                    deinit = Some(fd);
                }
                Some(Kw::Can) => {
                    let mstart = self.peek().1;
                    self.bump();
                    let mut mname = self.parse_name("`can` must be followed by the method's name")?;
                    // §70's frozen form `can compare to`: the method name may end in the reserved word `to`.
                    // When the header line ends right after a dangling `to`, the word cannot open any clause, so it joins the name (mirrors the call-site rule in `finish_call`).
                    // §70's frozen form `can compare to`: the method name may end in the reserved word `to`.
                    // The lexer's join rule (`joins_previous`) leaves such a header un-joined, so the dangling `to` sits at end-of-line; it cannot open any clause, so it joins the name.
                    if self.peek_kw() == Some(Kw::To) {
                        let to_span = self.bump().1;
                        mname.words.push("to".to_string());
                        mname.span = mname.span.to(to_span);
                    }
                    // 11.3's frozen method name `give next`: `next` is also the `next round` keyword, so a bare header would end the name at `give`.
                    // Like the `to` case, a trailing `next` on the header line cannot open any clause, so it joins the name.
                    // The call-site path has matched since the protocol landed.
                    if self.peek_kw() == Some(Kw::Next) {
                        let next_span = self.bump().1;
                        mname.words.push("next".to_string());
                        mname.span = mname.span.to(next_span);
                    }
                    self.end_of_line("the method header")?;
                    // Method body with the function clause system (10.2: `can` methods may declare `can fail`).
                    // Same layout as 7.8.
                    self.eat_newline_before_indent();
                    let block_open = self.eat_tok(&Tok::Indent);
                    let Some(block_open) = block_open else {
                        let (_, span) = self.peek();
                        self.errors.push(Diagnostic::error(
                            "E0202",
                            "This method needs a body indented under its header.",
                            span,
                        ));
                        return Err(());
                    };
                    let mut params = Vec::new();
                    // R-2 lowering: the receiver leads the parameter list, so `myself` is in scope in the body exactly like any parameter (10.2's reserved receiver word).
                    params.push(Param {
                        name: Name { words: vec!["myself".to_string()], span: mname.span },
                        ty: TypeExpr::User(name.clone()),
                        mode: ParamMode::None,
                        span: mname.span,
                    });
                    let mut returns = None;
                    let mut can_fail = false;
                    loop {
                        match self.peek_kw() {
                            Some(Kw::Takes) => {
                                self.bump();
                                params.push(self.takes_clause()?);
                            }
                            Some(Kw::Returns) => {
                                self.bump();
                                let ty =
                                    self.parse_type("After `returns`, write a type (like `a number`).")?;
                                returns = Some(ty);
                                self.end_of_line("the `returns` clause")?;
                            }
                            Some(Kw::CanFail) => {
                                self.bump();
                                can_fail = true;
                                self.end_of_line("the `can fail` clause")?;
                            }
                            _ => break,
                        }
                    }
                    let body = self.block_after_open(block_open)?;
                    // R-2 lowering: the receiver leads the parameter list.
                    // The mangled name is unspellable as a user call head (`method` is reserved once a class exists); sema dispatches method calls on the receiver's type.
                    let full_name = format!("method {} {}", name.display(), mname.display());
                    let fd = FunctionDecl {
                        name: Name { words: vec![full_name], span: mname.span },
                        params,
                        returns,
                        can_fail,
                        exported: false,
                        body,
                        span: mstart.to(self.peek().1),
                    };
                    methods.push((mname, fd));
                }
                _ => {
                    let (item, span) = self.peek();
                    self.errors.push(
                        Diagnostic::error("E0201", "I expected `has` or `can` here.", span)
                            .with_explanation(
                                "A class's body is `has <field> of type <T>` fields and `can <name>` methods.",
                            )
                            .with_note(format!("found: {}", item_text(item))),
                    );
                    return Err(());
                }
            }
        }
        self.expect_tok(Tok::Dedent, "the end of this class's body (un-dent)")?;
        let end = methods
            .last()
            .map(|(_, f)| f.span)
            .or_else(|| fields.last().map(|f| f.span))
            .unwrap_or(start);
        Ok(ClassDecl { name, fields, constructions, methods, extends, does, deinit, span: start.to(end) })
    }

    /// The `has name of type T` field lines under a structure header (7.11).
    fn fields_block(&mut self) -> PResult<Vec<FieldDecl>> {
        let indent = self.eat_tok(&Tok::Indent);
        let Some(_is) = indent else {
            let (_, span) = self.peek();
            self.errors.push(Diagnostic::error(
                "E0202",
                "This structure needs its fields indented under the header.",
                span,
            ));
            return Err(());
        };
        let mut fields = Vec::new();
        loop {
            if self.at_dedent() || self.at_eof() {
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            let fstart = self.peek().1;
            if self.eat_kw(Kw::Has).is_none() {
                let (item, span) = self.peek();
                self.errors.push(
                    Diagnostic::error("E0201", "I expected `has` here.", span)
                        .with_explanation("Each field of a structure starts with the word `has`.")
                        .with_note(format!("found: {}", item_text(item))),
                );
                return Err(());
            }
            let fname = self.parse_name("`has` must be followed by the field's name")?;
            self.expect_kw(Kw::OfType, "the words `of type`")?;
            let ty = self.parse_type("After `of type`, write the field's type.")?;
            let tspan = ty_span(&ty);
            self.end_of_line("the field line")?;
            fields.push(FieldDecl { name: fname, ty, span: fstart.to(tspan), shared: false });
        }
        self.expect_tok(Tok::Dedent, "the end of this structure's field list (un-dent)")?;
        Ok(fields)
    }

    /// `kind name ⏎ INDENT { is a variant [with f of type T …] ⏎ } DEDENT` (7.12): the sum-type declaration.
    /// One variant per line; field lines mirror `structure`'s `of type` annotations.
    fn kind_decl(&mut self) -> PResult<KindDecl> {
        let start = self.expect_kw(Kw::Kind, "the word `kind`")?;
        let name = self.parse_name("`kind` must be followed by a name")?;
        self.end_of_line("the kind header")?;
        let Some(_is) = self.eat_tok(&Tok::Indent) else {
            let (_, span) = self.peek();
            self.errors.push(Diagnostic::error(
                "E0202",
                "This kind needs its variants indented under the header.",
                span,
            ));
            return Err(());
        };
        let mut variants = Vec::new();
        loop {
            if self.at_dedent() || self.at_eof() {
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            let vstart = self.peek().1;
            self.expect_kw(Kw::IsA, "the words `is a` (each kind variant starts with `is a`)")?;
            let vname = self.parse_name("`is a` must be followed by the variant's name")?;
            let mut fields = Vec::new();
            // `with radius of type number and height of type number`: the same with/and spelling as construction (7.12's own example).
            while self.peek_kw() == Some(Kw::With) || self.peek_kw() == Some(Kw::And) {
                self.bump();
                let fname = self.parse_name("the variant field needs a name")?;
                self.expect_kw(Kw::OfType, "the words `of type`")?;
                let ty = self.parse_type("After `of type`, write the field's type.")?;
                let tspan = ty_span(&ty);
                fields.push((fname, ty, tspan));
            }
            self.end_of_line("the variant line")?;
            let end = fields.last().map(|(_, _, s)| *s).unwrap_or(vname.span);
            variants.push(VariantDecl { name: vname, fields, span: vstart.to(end) });
        }
        self.expect_tok(Tok::Dedent, "the end of this kind's variant list (un-dent)")?;
        let end = variants.last().map(|v| v.span).unwrap_or(start);
        Ok(KindDecl { name, variants, span: start.to(end) })
    }

    /// `test "name" block` (5.1, 26.3).
    /// `try many random a from 1 to 10, b from 1 to 10` + indented body.
    fn try_many_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::Try, "the word `try`")?;
        let times = if self.eat_kw(Kw::Many).is_some() {
            100
        } else {
            match self.peek() {
                (Item::Tok(Tok::Int(n)), span) => {
                    let n = *n;
                    self.bump();
                    if n < 1 {
                        self.errors.push(
                            Diagnostic::error(
                                "E0412",
                                "A property needs at least one trial.",
                                span,
                            )
                            .with_fix("Use `try many random …` or a positive count."),
                        );
                        1
                    } else {
                        n
                    }
                }
                (_, span) => {
                    self.errors.push(
                        Diagnostic::error(
                            "E0412",
                            "`try` needs a trial count or the word `many`.",
                            span,
                        )
                        .with_fix("Write `try many random a from 1 to 10` or `try 50 random …`."),
                    );
                    return Err(());
                }
            }
        };
        self.expect_kw(Kw::Random, "the word `random` after the trial count")?;
        let mut bindings = Vec::new();
        loop {
            let name = self.parse_name("a name for the sampled value")?;
            self.expect_kw(Kw::From, "`from` with the sampled value's low bound")?;
            let from = self.expr()?;
            self.expect_kw(Kw::To, "`to` with the sampled value's high bound")?;
            let to = self.expr()?;
            bindings.push(TryBinding { name, from, to });
            if self.eat_tok(&Tok::Comma).is_none() {
                break;
            }
        }
        let body = self.block("This property needs a body indented under its header.")?;
        let span = start.to(body.span);
        Ok(Stmt::TryMany { times, bindings, body, span })
    }

    fn test_decl(&mut self) -> PResult<TestDecl> {
        let start = self.expect_kw(Kw::Test, "the word `test`")?;
        let (name, name_span) = match self.peek_tok() {
            Some(Tok::Text(s)) => {
                let s = s.clone();
                let span = self.bump().1;
                (s, span)
            }
            _ => {
                let (item, span) = self.peek();
                self.errors.push(
                    Diagnostic::error("E0201", "A test needs a name in quotes.", span)
                        .with_fix("Write the test's name as text: test \"adds numbers\"")
                        .with_note(format!("found: {}", item_text(item))),
                );
                return Err(());
            }
        };
        let body = self.block("This test needs a body indented under its header.")?;
        let span = start.to(body.span);
        Ok(TestDecl { name, name_span, body, span })
    }

    /// `use math for square root, floor` / `use drawing` (7.13).
    fn use_decl(&mut self) -> PResult<UseDecl> {
        let start = self.expect_kw(Kw::Use, "the word `use`")?;
        let module = self.parse_name("`use` must be followed by a module name")?;
        let imports = if self.eat_kw(Kw::For).is_some() {
            let mut names = vec![self.parse_name("`use … for` needs at least one name")?];
            while self.eat_tok(&Tok::Comma).is_some() {
                names.push(self.parse_name("after the comma, write the next name to import")?);
            }
            Some(names)
        } else {
            None
        };
        self.end_of_line("the `use` line")?;
        let end = self.peek().1;
        Ok(UseDecl { module, imports, span: start.to(end) })
    }

    // Blocks & statements (docs/13 §1)

    fn block(&mut self, missing_msg: &str) -> PResult<Block> {
        // The lexer emits Newline at the end of the header line, then the Indent of the body.
        // Skip the Newline first (7.0.2 layout).
        self.eat_newline_before_indent();
        let Some(is) = self.eat_tok(&Tok::Indent) else {
            let (_, span) = self.peek();
            self.errors
                .push(Diagnostic::error("E0202", missing_msg, span));
            return Err(());
        };
        let mut stmts = Vec::new();
        loop {
            if self.at_dedent() || self.at_eof() {
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            match self.statement() {
                Ok(Some(s)) => stmts.push(s),
                Ok(None) => {}
                Err(()) => self.skip_to_line_end(),
            }
        }
        // Layout (7.0.2): a block's last statement eats its own trailing newline, so after the Dedent there may be no Newline left for the enclosing statement's `end_of_line`.
        // Leave the flag set so that `end_of_line` accepts this position (11.1's block lambda: `make f equal to a function taking n …` followed by more lines).
        self.closing_dedent = true;
        self.expect_tok(Tok::Dedent, "the end of this block (un-dent)")?;
        let span = is.to(self.peek().1);
        Ok(Block { stmts, span })
    }

    /// Skip one Newline that sits between a header and its body's Indent.
    fn eat_newline_before_indent(&mut self) {
        if self.at_newline() {
            self.bump();
        }
    }

    /// Consume the Newline that ends a logical line (clauses, headers).
    fn end_of_line(&mut self, what: &str) -> PResult<()> {
        if self.at_newline() {
            self.bump();
            Ok(())
        } else if self.at_dedent() || self.at_eof() {
            Ok(())
        } else if self.closing_dedent {
            // Just closed an indented block inside an expression: the newline was the body's last statement's own.
            // The line ends here.
            self.closing_dedent = false;
            Ok(())
        } else if self.peek_tok() == Some(&Tok::Comma) {
            // 7.9: a comma is an argument separator inside a call, so a stray one at line end almost always means the head's word-run swallowed the call (`say greet who, "!"` reads as one name run).
            // Say what happened and how to say it, instead of a bare "end of line" error.
            let (_, span) = self.peek();
            self.errors.push(
                Diagnostic::error(
                    "E0203",
                    "A comma ends this call, but a comma separates arguments inside one.",
                    span,
                )
                .with_note("the call's name and its first argument read as one name — the comma arrived too late to split them")
                // The why: parens close the greedy name-run where the call should end, so the comma separates two arguments again.
                .with_fix_why("parentheses close the name-run where the call should end — after `say (greet who)` the comma separates two real arguments, instead of arriving after one name that swallowed the first")
                .with_fix("wrap the call in parentheses: say (greet who), \"!\"")
                // The why: parens close the greedy name-run where the call should end, so the comma separates two arguments again.
                .with_fix_why("parentheses close the name-run where the call should end — `say (greet who)`, `\"!\"` is then two arguments the comma can separate, instead of one name that swallowed the first"),
            );
            Err(())
        } else {
            let (item, span) = self.peek();
            self.errors.push(
                Diagnostic::error(
                    "E0203",
                    format!("I expected the end of the line here (after {what})."),
                    span,
                )
                .with_note(format!("found: {}", item_text(item))),
            );
            Err(())
        }
    }

    /// Parse one statement.
    /// Returns Ok(None) for skipped trivia.
    fn statement(&mut self) -> PResult<Option<Stmt>> {
        // Scope the just-closed-block flag to one statement: it is consumed by this statement's own `end_of_line`, never leaks to the next.
        self.closing_dedent = false;
        let (item, span) = self.peek();
        match item {
            Item::Tok(Tok::Newline) => {
                self.bump();
                Ok(None)
            }
            Item::Tok(Tok::Eof) | Item::Tok(Tok::Dedent) => Ok(None),
            // Doc comments are trivia at M0 (attached to items in a later pass).
            Item::Tok(Tok::Doc(_)) => {
                self.bump();
                Ok(None)
            }
            Item::Kw(Kw::Make) => self.make_stmt().map(Some),
            Item::Kw(Kw::Set) => self.set_stmt().map(Some),
            Item::Kw(Kw::Increase) => self.change_stmt(false).map(Some),
            Item::Kw(Kw::Decrease) => self.change_stmt(true).map(Some),
            Item::Kw(Kw::If) => self.if_stmt().map(Some),
            Item::Kw(Kw::Repeat) => self.repeat_stmt().map(Some),
            Item::Kw(Kw::Stop) => {
                self.bump();
                self.end_of_line("`stop`")?;
                Ok(Some(Stmt::Stop { span }))
            }
            Item::Kw(Kw::Next) => {
                self.bump();
                self.end_of_line("`next`")?;
                Ok(Some(Stmt::Next { span }))
            }
            Item::Kw(Kw::GiveBack) => {
                self.bump();
                let value = self.expr()?;
                self.end_of_line("`gives back`")?;
                Ok(Some(Stmt::GiveBack { value, span }))
            }
            Item::Kw(Kw::FailWith) => {
                self.bump();
                let value = self.expr()?;
                self.end_of_line("`fail with`")?;
                Ok(Some(Stmt::FailWith { value, span }))
            }
            Item::Kw(Kw::Attempt) => self.attempt_stmt().map(Some),
            Item::Kw(Kw::StartTask) => self.start_task_stmt().map(Some),
            Item::Kw(Kw::Unsafe) => self.unsafe_stmt().map(Some),
            Item::Kw(Kw::Within) => self.within_stmt().map(Some),
            Item::Kw(Kw::WaitForAllTasks) => {
                self.bump();
                self.end_of_line("`wait for all tasks`")?;
                Ok(Some(Stmt::WaitForAllTasks { span }))
            }
            Item::Kw(Kw::Match) => self.match_stmt().map(Some),
            Item::Kw(Kw::CheckThat) => {
                self.bump();
                let expr = self.expr()?;
                self.end_of_line("`check that`")?;
                let full = span.to(expr_span(&expr));
                Ok(Some(Stmt::CheckThat { expr, span: full }))
            }
            Item::Kw(Kw::Try) => self.try_many_stmt().map(Some),
            // Any expression-shaped start: a flowing call used for effect (`say …`, `ask …`, `bump c`) or a bare name (exprstmt, 7.15).
            _ => {
                let expr = self.expr()?;
                self.end_of_line("this line")?;
                let full = span.to(expr_span(&expr));
                Ok(Some(Stmt::ExprStmt { expr, span: full }))
            }
        }
    }

    /// `make [changing] name equal to expr [of type T]` (7.2 + 7.10's annotation form, docs/14 G-11).
    fn make_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::Make, "the word `make`")?;
        let mutable = self.eat_kw(Kw::Changing).is_some();
        // `make a list of 1, 2, 3`: the container phrase landed in the name slot.
        // A `make` line reads `make <name> equal to <value>`.
        if self.peek_kw() == Some(Kw::AListOf) {
            let (_, span) = self.peek();
            self.errors.push(container_phrase_error(
                "E0208",
                span,
                "I expected a name here (`make` must be followed by a name).",
                "a list of",
                "a list of 1, 2, 3",
                "stuff",
            ));
            return Err(());
        }
        let name = self.parse_name("`make` must be followed by a name")?;
        // `make list of stuff equal to …`: the phrase's first word took the name slot and its connector follows.
        // The phrase describes the value, so it belongs after `equal to`.
        if let Some((phrase, value)) = container_phrase_misplaced(&name.words, self.peek_kw()) {
            let (_, span) = self.peek();
            // The name the student was reaching for is the word run right after the connector, when they wrote one.
            let wanted = match self.peek_at(1).0 {
                Item::Tok(Tok::WordRun(words)) => words.join(" "),
                _ => "stuff".to_string(),
            };
            self.errors.push(container_phrase_error(
                "E0201",
                span,
                "I expected the words `equal to` here.",
                phrase,
                value,
                &wanted,
            ));
            return Err(());
        }
        self.expect_kw(Kw::EqualTo, "the words `equal to`")?;
        let value = self.expr()?;
        // Optional `of type` annotation (7.10).
        let annotation = if self.peek_kw() == Some(Kw::OfType) {
            self.bump();
            Some(self.parse_type("After `of type`, write the value's type.")?)
        } else {
            None
        };
        self.end_of_line("the `make` line")?;
        let span = start.to(expr_span(&value));
        Ok(Stmt::Make { mutable, name, value, annotation, span })
    }

    /// `set target to expr` (7.2/7.6).
    fn set_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::Set, "the word `set`")?;
        let target = self.parse_target()?;
        self.expect_kw(Kw::To, "the word `to`")?;
        let value = self.expr()?;
        self.end_of_line("the `set` line")?;
        let span = start.to(expr_span(&value));
        Ok(Stmt::Set { target, value, span })
    }

    /// `increase target by expr` / `decrease target by expr` (7.2).
    fn change_stmt(&mut self, decrease: bool) -> PResult<Stmt> {
        let start = if decrease {
            self.expect_kw(Kw::Decrease, "the word `decrease`")?
        } else {
            self.expect_kw(Kw::Increase, "the word `increase`")?
        };
        let target = self.parse_target()?;
        self.expect_kw(Kw::By, "the word `by`")?;
        let value = self.expr()?;
        self.end_of_line("this line")?;
        let span = start.to(expr_span(&value));
        Ok(Stmt::Change { decrease, target, value, span })
    }

    /// `target = name { prep additive }` (7.15): `things at 2`, `score of p`.
    fn parse_target(&mut self) -> PResult<Target> {
        let base = self.parse_name("`set`/`increase` need a name to change")?;
        let mut accessors = Vec::new();
        loop {
            match self.peek_kw() {
                Some(Kw::At) => {
                    self.bump();
                    let index = self.additive()?;
                    let span = expr_span(&index);
                    accessors.push(ast::Accessor::At { index, span });
                }
                Some(Kw::Of) => {
                    self.bump();
                    let field = self.parse_name("`of` must be followed by a field name")?;
                    let span = field.span;
                    accessors.push(ast::Accessor::Of { span, field });
                }
                _ => break,
            }
        }
        let span = base.span;
        Ok(Target { base, accessors, span })
    }

    /// `if expr block {otherwise if expr block} [otherwise block]` (7.4).
    fn if_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::If, "the word `if`")?;
        let mut branches = Vec::new();
        let cond = self.expr()?;
        let then_block = self.block("This `if` needs a body indented under it.")?;
        branches.push((cond, then_block));
        let mut otherwise = None;
        loop {
            match self.peek_kw() {
                Some(Kw::OtherwiseIf) => {
                    self.bump();
                    let cond = self.expr()?;
                    let block = self.block("This `otherwise if` needs a body indented under it.")?;
                    branches.push((cond, block));
                }
                Some(Kw::Otherwise) => {
                    self.bump();
                    let block = self.block("This `otherwise` needs a body indented under it.")?;
                    otherwise = Some(block);
                    break;
                }
                _ => break,
            }
        }
        let end = otherwise
            .as_ref()
            .map(|b| b.span)
            .unwrap_or_else(|| branches.last().unwrap().1.span);
        Ok(Stmt::If { branches, otherwise, span: start.to(end) })
    }

    /// All three loop forms (7.5).
    /// The frozen M0 grammar (docs/13 §1): `count = number "times"`: a literal count (G-3: variable counts use `repeat while` with a mutable counter).
    fn repeat_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::Repeat, "the word `repeat`")?;
        // The count arm must test the token stream: `10` is a Tok::Int, and peek_kw() is None for it.
        if let Some(Tok::Int(v)) = self.peek_tok().cloned() {
            let vspan = self.bump().1;
            self.expect_kw(Kw::TimesWord, "the word `times`")?;
            let binding = if self.eat_kw(Kw::Using).is_some() {
                Some(self.parse_name("`using` must be followed by the loop's name")?)
            } else {
                None
            };
            let block = self.block("This `repeat` needs a body indented under it.")?;
            let block_span = block.span;
            return Ok(Stmt::Repeat(Repeat::Count {
                times: (v, vspan),
                binding,
                body: block,
                span: start.to(block_span),
            }));
        }
        match self.peek_kw() {
            Some(Kw::While) => {
                self.bump();
                let cond = self.expr()?;
                let block = self.block("This `repeat while` needs a body indented under it.")?;
                let block_span = block.span;
                Ok(Stmt::Repeat(Repeat::While { cond, body: block, span: start.to(block_span) }))
            }
            Some(Kw::ForEach) => {
                self.bump();
                // M0 pattern = name, or the two-name index form (G-1, docs/13 §1).
                let item = self.parse_name("`for each` must be followed by a name")?;
                let index = if self.eat_tok(&Tok::Comma).is_some() {
                    Some(self.parse_name("after the comma, write the position's name")?)
                } else {
                    None
                };
                self.expect_kw(Kw::In, "the word `in`")?;
                let iter = self.expr()?;
                let block = self.block("This `repeat for each` needs a body indented under it.")?;
                let block_span = block.span;
                Ok(Stmt::Repeat(Repeat::ForEach { item, index, iter, body: block, span: start.to(block_span) }))
            }
            _ => {
                let (item, span) = self.peek();
                self.errors.push(
                    Diagnostic::error(
                        "E0204",
                        "A `repeat` loop needs one of: a number of times, `while`, or `for each`.",
                        span,
                    )
                    .with_fix(
                        "Write one of: repeat 10 times using i | repeat while <condition> | repeat for each item in <list>",
                    )
                    // The why: the three forms are the only loop shapes the language defines.
                    // The header must pick one, or the body has nothing to count, check, or walk.
                    .with_fix_why(
                        "the header must say which loop shape runs the body — how many times, until when, or over what — otherwise there is nothing to count, check, or walk",
                    )
                    .with_note(format!("found: {}", item_text(item))),
                );
                Err(())
            }
        }
    }

    /// `start a task [keep going]` (14.2): one spawn per statement.
    /// The `keep going` suffix rides the spawn's header line, before the body block (the demo's frozen surface).
    /// The body is the task's region.
    fn start_task_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::StartTask, "the words `start a task`")?;
        let keep_going = if self.peek_kw() == Some(Kw::KeepGoing) {
            self.bump();
            true
        } else {
            false
        };
        let body = self.block("After `start a task`, indent the task's body.")?;
        let span = start.to(body.span);
        Ok(Stmt::StartTask { body, keep_going, span })
    }

    /// `unsafe [because "<reason>"]` block (18.1).
    /// The justification is optional in the grammar and required by the checker (E0401).
    /// The parser only rejects a `because` with no quoted reason (E0400), which is a malformed line rather than an unaccountable region.
    fn unsafe_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::Unsafe, "the word `unsafe`")?;
        let at_line_end = |p: &Self| {
            matches!(
                p.peek().0,
                Item::Tok(Tok::Newline) | Item::Tok(Tok::Dedent) | Item::Tok(Tok::Eof)
            )
        };
        let because = if self.eat_kw(Kw::Because).is_some() {
            if at_line_end(self) {
                let (_, span) = self.peek();
                self.errors.push(
                    Diagnostic::error(
                        "E0400",
                        "`unsafe because` needs a one-line reason.",
                        span,
                    )
                    .with_explanation(
                        "The word `because` promises a reason; a bare `because` leaves the contract empty, so a reader cannot tell what the escape hatch is for.",
                    )
                    .with_fix("unsafe because calling a C function that needs a raw buffer")
                    .with_fix_why(
                        "the written reason is what turns an escape hatch into a reviewed decision.",
                    ),
                );
                return Err(());
            }
            // The documented style writes the justification as words (`unsafe because calling a C function …`, 18.1's example); a quoted reason is also accepted (7.15 spells the slot as a text literal).
            // Both store the same unquoted reason, so the checker and formatter have one representation.
            let quoted = match (self.peek().0, self.peek_at(1).0) {
                (
                    Item::Tok(Tok::Text(text)),
                    Item::Tok(Tok::Newline) | Item::Tok(Tok::Dedent) | Item::Tok(Tok::Eof),
                ) => Some(text.clone()),
                _ => None,
            };
            Some(match quoted {
                Some(text) => {
                    self.bump();
                    text
                }
                None => {
                    let start_off = self.peek().1.start;
                    let mut end_off = start_off;
                    while !at_line_end(self) {
                        end_off = self.bump().1.end;
                    }
                    self.src[start_off..end_off].trim().to_string()
                }
            })
        } else {
            None
        };
        let body = self.block("After `unsafe`, indent the region's body.")?;
        let span = start.to(body.span);
        Ok(Stmt::Unsafe { because, body, span })
    }

    /// `within owning` block (9.6).
    /// M3 ships the ownership region; arenas (9.8) are M4, so `within arena …` gets its own teaching refusal here rather than parsing as a mysterious name.
    fn within_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::Within, "the word `within`")?;
        if self.eat_kw(Kw::Owning).is_none() {
            let (_, span) = self.peek();
            self.errors.push(
                Diagnostic::error(
                    "E0407",
                    "M3 understands `within owning`; arenas arrive at M4.",
                    span,
                )
                .with_explanation(
                    "The ownership region (9.6) is the expert tier's zero-cost region: values have one owner and borrows are checked. Allocator-backed arenas (9.8) are a later layer, so this build refuses the region rather than pretending the allocations inside go to one.",
                )
                .with_fix("within owning"),
            );
            return Err(());
        }
        let body = self.block("After `within owning`, indent the region's body.")?;
        let span = start.to(body.span);
        Ok(Stmt::Within { body, span })
    }

    /// `attempt orexpr [tail]`: one production for statement and expression position (R-20.1).
    /// The propagation tail is statement-only (7.15).
    fn attempt_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::Attempt, "the word `attempt`")?;
        let inner = self.orexpr()?;
        let tail = self.attempt_tail(&inner)?;
        let inner_end = expr_span(&inner);
        match &tail {
            None => {
                self.end_of_line("the `attempt` line")?;
                Ok(Stmt::Attempt { expr: Box::new(inner), tail: None, span: start.to(inner_end) })
            }
            Some(AttemptTail::Propagate) => {
                let end = self.peek().1;
                Ok(Stmt::Attempt { expr: Box::new(inner), tail, span: start.to(end) })
            }
            Some(AttemptTail::IfItFails { then_block, otherwise }) => {
                let end = otherwise
                    .as_ref()
                    .map(|b| b.span)
                    .unwrap_or(then_block.span);
                Ok(Stmt::Attempt { expr: Box::new(inner), tail, span: start.to(end) })
            }
            Some(AttemptTail::As { block, otherwise, .. }) => {
                let end = otherwise.as_ref().map(|b| b.span).unwrap_or(block.span);
                Ok(Stmt::Attempt { expr: Box::new(inner), tail, span: start.to(end) })
            }
        }
    }

    /// The attempt tails (7.15): propagation / if-it-fails / as-binding.
    fn attempt_tail(&mut self, inner: &Expr) -> PResult<Option<AttemptTail>> {
        match self.peek_kw() {
            Some(Kw::AndPassTheProblemOn) => {
                self.bump();
                Ok(Some(AttemptTail::Propagate))
            }
            Some(Kw::IfItFails) => {
                self.bump();
                self.expect_kw(Kw::Then, "the word `then`")?;
                let then_block =
                    self.block("After `if it fails then`, indent the failure-handling body.")?;
                let otherwise = if self.eat_kw(Kw::Otherwise).is_some() {
                    Some(self.block("After `otherwise`, indent the success body.")?)
                } else {
                    None
                };
                Ok(Some(AttemptTail::IfItFails { then_block, otherwise }))
            }
            Some(Kw::As) => {
                self.bump();
                let name = self.parse_name("`as` must be followed by a name for the problem")?;
                let block =
                    self.block("After `attempt … as <name>`, indent the failure-handling body.")?;
                let otherwise = if self.eat_kw(Kw::Otherwise).is_some() {
                    Some(self.block("After `otherwise`, indent the success body.")?)
                } else {
                    None
                };
                Ok(Some(AttemptTail::As { name, block, otherwise }))
            }
            _ => {
                // Bare attempt: in statement position this is a discard of the result; sema decides whether the capability rule allows it.
                let _ = inner;
                Ok(None)
            }
        }
    }

    /// `match expr ⏎ INDENT { when pattern ⏎ block } [otherwise ⏎ block] DEDENT` (7.12/7.15).
    /// Patterns and their bodies are block-structured: each `when` line is followed by its indented block.
    fn match_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::Match, "the word `match`")?;
        let scrutinee = self.expr()?;
        self.end_of_line("the `match` header")?;
        let Some(_is) = self.eat_tok(&Tok::Indent) else {
            let (_, span) = self.peek();
            self.errors.push(Diagnostic::error(
                "E0202",
                "This `match` needs its `when` arms indented under the header.",
                span,
            ));
            return Err(());
        };
        let mut arms = Vec::new();
        let mut otherwise = None;
        loop {
            if self.at_dedent() || self.at_eof() {
                break;
            }
            if self.at_newline() {
                self.bump();
                continue;
            }
            match self.peek_kw() {
                Some(Kw::When) => {
                    self.bump();
                    let pattern = self.parse_pattern()?;
                    self.end_of_line("the `when` line")?;
                    let body = self.block("The `when` arm needs a body indented under it.")?;
                    arms.push((pattern, body));
                }
                Some(Kw::Otherwise) => {
                    self.bump();
                    otherwise = Some(self.block("The `otherwise` arm needs a body indented under it.")?);
                }
                _ => {
                    let (item, span) = self.peek();
                    self.errors.push(
                        Diagnostic::error("E0201", "Inside a `match`, each arm starts with `when`.", span)
                            .with_note(format!("found: {}", item_text(item))),
                    );
                    return Err(());
                }
            }
        }
        self.expect_tok(Tok::Dedent, "the end of this match (un-dent)")?;
        let end = otherwise
            .as_ref()
            .map(|b| b.span)
            .or_else(|| arms.last().map(|(_, b)| b.span))
            .unwrap_or(start);
        Ok(Stmt::Match { scrutinee, arms, otherwise, span: start.to(end) })
    }

    /// One `match` pattern (7.15's `pattern` production): literal | name | `a <usertype> [with <field> <pattern> and …]`
    /// | `nothing` | `something with value <pattern>` | `a pair of <pattern> and <pattern>`.
    fn parse_pattern(&mut self) -> PResult<Pattern> {
        let (item, span) = self.peek();
        match item {
            // `when nothing` (8.5).
            Item::Kw(Kw::Nothing) => {
                self.bump();
                Ok(Pattern::Literal { value: PatternLiteral::Nothing, span })
            }
            // `when something` / `when something with value <pattern>` (8.5).
            // The phrase-token `something with value` lexes as ONE item, so it is matched before the bare `something` word.
            Item::Kw(Kw::SomethingWithValue) => {
                self.bump();
                let inner = self.parse_pattern()?;
                let end = pattern_span(&inner);
                Ok(Pattern::Something { inner: Box::new(inner), span: span.to(end) })
            }
            Item::Kw(Kw::Something) => {
                self.bump();
                let name = Name { words: vec!["something".to_string()], span };
                Ok(Pattern::Name { name })
            }
            // Literals.
            Item::Tok(Tok::Int(v)) => {
                let v = *v;
                self.bump();
                Ok(Pattern::Literal { value: PatternLiteral::Int(v), span })
            }
            Item::Tok(Tok::Float(v)) => {
                let v = *v;
                self.bump();
                Ok(Pattern::Literal { value: PatternLiteral::Float(v), span })
            }
            Item::Tok(Tok::Text(s)) => {
                let s = s.clone();
                self.bump();
                Ok(Pattern::Literal { value: PatternLiteral::Text(s), span })
            }
            Item::Kw(Kw::True) => {
                self.bump();
                Ok(Pattern::Literal { value: PatternLiteral::Bool(true), span })
            }
            Item::Kw(Kw::False) => {
                self.bump();
                Ok(Pattern::Literal { value: PatternLiteral::Bool(false), span })
            }
            // `a pair of <pattern> and <pattern>`: pair destructuring.
            Item::Kw(Kw::APairOf) => {
                self.bump();
                let first = self.parse_pattern()?;
                self.expect_kw(Kw::And, "the word `and` (joining the pair's patterns)")?;
                let second = self.parse_pattern()?;
                let end = pattern_span(&second);
                Ok(Pattern::Pair { first: Box::new(first), second: Box::new(second), span: span.to(end) })
            }
            // Article: a variant destructure (`a circle with radius r`) or the article-as-name fallback (7.9's contextual articles).
            Item::Kw(Kw::A) | Item::Kw(Kw::An) => {
                if matches!(self.items.get(self.pos + 1), Some((Item::Tok(Tok::WordRun(_)), _))) {
                    self.bump();
                    let name = self.parse_name("`a` must be followed by the variant's name")?;
                    let mut fields = Vec::new();
                    while self.peek_kw() == Some(Kw::With) || self.peek_kw() == Some(Kw::And) {
                        self.bump();
                        let fname = self.parse_name("the pattern field needs a name")?;
                        // §7.12's pattern grammar: `with` takes name pairs: the field is the leading words, the binding the last word when they differ (`with radius r` = field `radius`, binding `r`).
                        // A single word means the binding is the field (`with radius`).
                        // The §7.12 examples spell it both ways.
                        let (fname, sub): (Name, Pattern) = if fname.words.len() >= 2 {
                            let last = fname.words.last().unwrap().clone();
                            let span = fname.span;
                            (
                                Name { words: fname.words[..fname.words.len() - 1].to_vec(), span },
                                Pattern::Name { name: Name { words: vec![last], span } },
                            )
                        } else {
                            let f = fname.clone();
                            (f.clone(), Pattern::Name { name: f })
                        };
                        fields.push((fname, sub));
                    }
                    let end = fields
                        .last()
                        .map(|(_, p)| pattern_span(p))
                        .unwrap_or(name.span);
                    Ok(Pattern::Variant { name, fields, span: span.to(end) })
                } else {
                    let name = self.parse_name("a pattern")?;
                    Ok(Pattern::Name { name })
                }
            }
            // A bare name: binding, variant literal, or a multi-word variant name whose fields follow (`when a rectangle with …` is handled above; `when rectangle` stays a binding-shaped variant match).
            Item::Tok(Tok::WordRun(_)) => {
                let name = self.parse_name("a pattern")?;
                Ok(Pattern::Name { name })
            }
            _ => {
                self.errors.push(
                    Diagnostic::error("E0205", "I expected a pattern here.", span)
                        .with_explanation("A `when` pattern is a value to compare (`0`, `\"quit\"`), a name to bind, `nothing`, `something with value …`, or `a <variant> with …`.")
                        .with_note(format!("found: {}", item_text(item))),
                );
                Err(())
            }
        }
    }

    // Expressions (docs/13 §2 precedence ladder)

    fn expr(&mut self) -> PResult<Expr> {
        self.orexpr()
    }

    /// `orexpr = andexpr { "or" andexpr }`
    fn orexpr(&mut self) -> PResult<Expr> {
        let mut left = self.andexpr()?;
        while self.peek_kw() == Some(Kw::Or) {
            let op_span = self.bump().1;
            let right = self.andexpr()?;
            let span = expr_span(&left).to(expr_span(&right));
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
                span: op_span.to(span),
            };
        }
        Ok(left)
    }

    /// `andexpr = notexpr { "and" notexpr }`
    fn andexpr(&mut self) -> PResult<Expr> {
        let mut left = self.notexpr()?;
        while self.peek_kw() == Some(Kw::And) {
            let op_span = self.bump().1;
            let right = self.notexpr()?;
            let span = expr_span(&left).to(expr_span(&right));
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
                span: op_span.to(span),
            };
        }
        Ok(left)
    }

    /// `notexpr = ["not"] comparison`
    fn notexpr(&mut self) -> PResult<Expr> {
        if self.peek_kw() == Some(Kw::Not) {
            let span = self.bump().1;
            let inner = self.comparison()?;
            let full = span.to(expr_span(&inner));
            Ok(Expr::Not { inner: Box::new(inner), span: full })
        } else {
            self.comparison()
        }
    }

    /// `comparison = additive [("is" cmpword | cmpword) additive]`
    fn comparison(&mut self) -> PResult<Expr> {
        let left = self.additive()?;
        self.continue_comparison(left)
    }

    /// The comparison operators that may follow an additive expression (`left` already parsed by the caller).
    /// Shared by `comparison` and by `finish_call`'s first argument.
    fn continue_comparison(&mut self, left: Expr) -> PResult<Expr> {
        let op = match self.peek_kw() {
            Some(Kw::CmpEqualTo) => Some(BinOp::Equal),
            Some(Kw::CmpNotEqualTo) => Some(BinOp::NotEqual),
            Some(Kw::CmpGreaterThan) => Some(BinOp::Greater),
            Some(Kw::CmpLessThan) => Some(BinOp::Less),
            Some(Kw::CmpAtLeast) => Some(BinOp::AtLeast),
            Some(Kw::CmpAtMost) => Some(BinOp::AtMost),
            // option comparisons (M0 basic options, 8.5/D-34)
            Some(Kw::IsNothing) => {
                self.bump();
                let span = expr_span(&left);
                return Ok(Expr::Binary {
                    op: BinOp::Equal,
                    left: Box::new(left),
                    right: Box::new(Expr::Nothing { span }),
                    span,
                });
            }
            Some(Kw::IsSomething) => {
                self.bump();
                let span = expr_span(&left);
                return Ok(Expr::Binary {
                    op: BinOp::NotEqual,
                    left: Box::new(left),
                    right: Box::new(Expr::Nothing { span }),
                    span,
                });
            }
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            let right = self.additive()?;
            let span = expr_span(&left).to(expr_span(&right));
            Ok(Expr::Binary { op, left: Box::new(left), right: Box::new(right), span })
        } else {
            Ok(left)
        }
    }

    /// `additive = multiplicative { (+|plus) mult | (-|minus) mult }`
    fn additive(&mut self) -> PResult<Expr> {
        let mut left = self.multiplicative()?;
        loop {
            let op = match (self.peek_tok(), self.peek_kw()) {
                (Some(Tok::Plus), _) => Some(BinOp::Add),
                (Some(Tok::Minus), _) => Some(BinOp::Sub),
                (None, Some(Kw::Plus)) => Some(BinOp::Add),
                (None, Some(Kw::Minus)) => Some(BinOp::Sub),
                _ => None,
            };
            match op {
                Some(op) => {
                    self.bump();
                    let right = self.multiplicative()?;
                    let span = expr_span(&left).to(expr_span(&right));
                    left = Expr::Binary {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                        span,
                    };
                }
                None => break,
            }
        }
        Ok(left)
    }

    /// `multiplicative = unary { (*|times) u | (/|divided by) u | divided evenly by u | (remainder of|modulo) u }`
    fn multiplicative(&mut self) -> PResult<Expr> {
        let mut left = self.unary()?;
        loop {
            let op = match (self.peek_tok(), self.peek_kw()) {
                (Some(Tok::Star), _) => Some(BinOp::Mul),
                (Some(Tok::Slash), _) => Some(BinOp::Div),
                // `times` doubles as the count-loop word (7.5); in expression position after an operand it is multiplication (7.3).
                (None, Some(Kw::TimesWord)) => Some(BinOp::Mul),
                (None, Some(Kw::DividedBy)) => Some(BinOp::Div),
                (None, Some(Kw::DividedEvenlyBy)) => Some(BinOp::DivEvenly),
                (None, Some(Kw::RemainderOf)) => Some(BinOp::Rem),
                (None, Some(Kw::Modulo)) => Some(BinOp::Rem),
                _ => None,
            };
            match op {
                Some(op) => {
                    self.bump();
                    let right = self.unary()?;
                    let span = expr_span(&left).to(expr_span(&right));
                    left = Expr::Binary {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                        span,
                    };
                }
                None => break,
            }
        }
        Ok(left)
    }

    /// `unary = "-" primary | primary`
    fn unary(&mut self) -> PResult<Expr> {
        if let Some(s) = self.eat_tok(&Tok::Minus) {
            let inner = self.primary()?;
            let full = s.to(expr_span(&inner));
            Ok(Expr::Neg { inner: Box::new(inner), span: full })
        } else if self.peek_kw() == Some(Kw::RemainderOf) {
            // 5.1/S-1: the leading call form `remainder of total and 2`, the word operator opening an expression, reading as a call.
            // The infix form (`total remainder of 2`) is handled in multiplicative.
            let rem_span = self.peek().1;
            self.bump();
            let left = self.unary()?;
            self.expect_kw(Kw::And, "`remainder of` needs two numbers: remainder of a and b")?;
            let right = self.unary()?;
            let full = rem_span.to(expr_span(&right));
            Ok(Expr::Binary {
                op: BinOp::Rem,
                left: Box::new(left),
                right: Box::new(right),
                span: full,
            })
        } else {
            self.primary()
        }
    }

    /// `primary = literal | name | call | ( expr ) | listlit | maplit | pairlit | attempt`
    fn primary(&mut self) -> PResult<Expr> {
        let (item, span) = self.peek();
        match item {
            Item::Tok(Tok::Int(v)) => {
                let v = *v;
                self.bump();
                Ok(Expr::Int { value: v, span })
            }
            Item::Tok(Tok::Float(v)) => {
                let v = *v;
                self.bump();
                Ok(Expr::Float { value: v, span })
            }
            Item::Tok(Tok::Text(s)) => {
                let raw = s.clone();
                self.bump();
                self.text_expr(raw, span)
            }
            Item::Kw(Kw::True) => {
                self.bump();
                Ok(Expr::Bool { value: true, span })
            }
            Item::Kw(Kw::False) => {
                self.bump();
                Ok(Expr::Bool { value: false, span })
            }
            Item::Kw(Kw::Nothing) => {
                self.bump();
                Ok(Expr::Nothing { span })
            }
            Item::Kw(Kw::AListOf) => self.list_lit(),
            Item::Kw(Kw::AMapFrom) => self.map_lit(),
            Item::Kw(Kw::APairOf) => self.pair_lit(),
            // 14.3: `a channel of T` in value position: the type phrase is the construction; the element type must still parse.
            Item::Kw(Kw::AChannelOf) => {
                let start = self.expect_kw(Kw::AChannelOf, "the words `a channel of`")?;
                let elem = self.parse_type("After `a channel of`, write the message type.")?;
                let span = start.to(ty_span(&elem));
                Ok(Expr::ChannelLit { elem: Box::new(elem), span })
            }
            // The block lambda (11.1): `a function [taking n and m …] block`.
            Item::Kw(Kw::A) | Item::Kw(Kw::An)
                if matches!(self.items.get(self.pos + 1), Some((Item::Kw(Kw::Function), _))) =>
            {
                self.block_lambda()
            }
            // The inline lambda (11.1): `taking n giving back <comparison>`, opened by `taking` in expression position.
            Item::Kw(Kw::Taking) => self.inline_lambda(),
            // The option construction (8.5/G-21): `something with value v`.
            // It is §8.5's value sentence made expression-shaped.
            // The phrase lexes as ONE token; the value binds at the additive level (R-4: `and` stays an argument separator).
            Item::Kw(Kw::SomethingWithValue) => {
                let start = self.bump().1;
                let value = self.additive()?;
                let end = expr_span(&value);
                Ok(Expr::SomeValue { value: Box::new(value), span: start.to(end) })
            }
            // `it` is a reserved word (11.1): the implicit combinator parameter, in scope only where a lambda binds it (sema checks).
            Item::Kw(Kw::It) => {
                self.bump();
                Ok(Expr::Name { name: Name { words: vec!["it".to_string()], span }, span })
            }
            Item::Kw(Kw::Attempt) => {
                self.bump();
                let inner = self.orexpr()?;
                // Expression-position attempt may not take a tail (7.15: tails appear in statement position; `as`/`if it fails` make the attempt statement-shaped).
                let full = span.to(expr_span(&inner));
                Ok(Expr::AttemptExpr { expr: Box::new(inner), span: full })
            }
            Item::Tok(Tok::LParen) => {
                self.bump();
                let inner = self.expr()?;
                let end = self.expect_tok(Tok::RParen, "a closing parenthesis")?;
                Ok(Expr::Group { inner: Box::new(inner), span: span.to(end) })
            }
            // Class construction (10.2/10.3): `a new counter with count 5`, the same reader shape as struct construction; sema checks full field initialization (the Swift rule) against the class table.
            Item::Kw(Kw::ANew) => self.new_object(),
            Item::Tok(Tok::WordRun(_)) => self.try_name_or_call(),
            // Conversion heads are type words used as call heads: `number from answer` (D-39).
            Item::Kw(Kw::Number)
            | Item::Kw(Kw::Decimal)
            | Item::Kw(Kw::Text)
            | Item::Kw(Kw::Boolean)
            | Item::Kw(Kw::Random) => self.try_call_from_head(),
            // Construction (7.11 structlit / 7.12 variantlit): `a player with name "bo" and score 0`, the same reader shape.
            // Sema resolves which table (structure or kind variant) owns the name.
            // An article followed by a name opens a construction; otherwise the article is itself a one-word name (7.9: `bigger of a and b`).
            Item::Kw(Kw::A) | Item::Kw(Kw::An) => {
                if matches!(self.items.get(self.pos + 1), Some((Item::Tok(Tok::WordRun(_)), _))) {
                    self.struct_lit()
                } else {
                    let name = self.parse_name("a value")?;
                    Ok(Expr::Name { name, span })
                }
            }
            _ => {
                self.errors.push(
                    Diagnostic::error("E0205", "I expected a value here.", span)
                        .with_note(format!("found: {}", item_text(item))),
                );
                Err(())
            }
        }
    }

    /// Build a text expression, parsing `{expr}` interpolation (7.7).
    fn text_expr(&mut self, raw: String, span: Span) -> PResult<Expr> {
        if !raw.contains('{') {
            return Ok(Expr::Text { value: raw, span });
        }
        let mut parts = Vec::new();
        let mut lit = String::new();
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '{' {
                if !lit.is_empty() {
                    parts.push(InterpPart::Lit(std::mem::take(&mut lit)));
                }
                let mut inner = String::new();
                let mut depth = 1usize;
                loop {
                    match chars.next() {
                        Some('}') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                            inner.push('}');
                        }
                        Some('{') => {
                            depth += 1;
                            inner.push('{');
                        }
                        Some(ch) => inner.push(ch),
                        None => {
                            self.errors.push(Diagnostic::error(
                                "E0206",
                                "This text has a `{` with no matching `}`.",
                                span,
                            ));
                            return Err(());
                        }
                    }
                }
                // Re-lex and parse the interpolation body as an expression.
                // The body is re-parsed as its own source fragment, so its spans start at 0.
                // Pad the fragment with the newlines that precede the string in the real file and every diagnostic inside `{…}` lands on the true line and column (M2's "exactly where" contract; multi-line strings included).
                let pad = "\n".repeat(span.start.min(self.src.len()));
                let padded = format!("{pad}{inner}");
                let (program, mut errs) = parse(&padded);
                let shift = pad.len();
                for e in &mut errs {
                    e.span.start += shift;
                    e.span.end += shift;
                    for (ls, _) in &mut e.labels {
                        ls.start += shift;
                        ls.end += shift;
                    }
                }
                self.errors.append(&mut errs);
                let expr = match program.items.into_iter().next() {
                    Some(AstItem::Stmt(Stmt::ExprStmt { expr, .. })) => expr,
                    Some(_) => {
                        self.errors.push(Diagnostic::error(
                            "E0206",
                            "Inside `{…}` in text, write an expression.",
                            span,
                        ));
                        return Err(());
                    }
                    None => {
                        self.errors.push(Diagnostic::error(
                            "E0206",
                            "This `{…}` in text is empty — write an expression inside.",
                            span,
                        ));
                        return Err(());
                    }
                };
                parts.push(InterpPart::Expr(expr));
            } else if c == '}' {
                self.errors.push(Diagnostic::error(
                    "E0206",
                    "This text has a `}` with no matching `{`.",
                    span,
                ));
                return Err(());
            } else {
                lit.push(c);
            }
        }
        if !lit.is_empty() {
            parts.push(InterpPart::Lit(lit));
        }
        Ok(Expr::Interp { parts, span })
    }

    /// `a list of expr {, expr}` (7.6).
    fn list_lit(&mut self) -> PResult<Expr> {
        let start = self.expect_kw(Kw::AListOf, "the words `a list of`")?;
        let mut elements = vec![self.expr()?];
        while self.eat_tok(&Tok::Comma).is_some() {
            elements.push(self.expr()?);
        }
        let end = expr_span(elements.last().unwrap());
        Ok(Expr::ListLit { elements, span: start.to(end) })
    }

    /// `a map from primary to primary {, primary to primary}`: keys are primaries (R-5: `home to work` is the pair, never a call).
    fn map_lit(&mut self) -> PResult<Expr> {
        let start = self.expect_kw(Kw::AMapFrom, "the words `a map from`")?;
        let mut entries = Vec::new();
        loop {
            let key = self.primary()?;
            self.expect_kw(Kw::To, "the word `to` (between a map's key and value)")?;
            let value = self.primary()?;
            entries.push((key, value));
            if self.eat_tok(&Tok::Comma).is_none() {
                break;
            }
        }
        let end = expr_span(&entries.last().unwrap().1);
        Ok(Expr::MapLit { entries, span: start.to(end) })
    }

    /// `a pair of expr and expr` (7.6).
    fn pair_lit(&mut self) -> PResult<Expr> {
        let start = self.expect_kw(Kw::APairOf, "the words `a pair of`")?;
        // Pair elements are additive-level: the joining `and` stays the pair's own separator, and boolean operands need parentheses (7.9's rule).
        let first = self.additive()?;
        self.expect_kw(Kw::And, "the word `and` (joining the pair)")?;
        let second = self.additive()?;
        let span = start.to(expr_span(&second));
        Ok(Expr::PairLit { first: Box::new(first), second: Box::new(second), span })
    }

    /// A WordRun is a name; it becomes a call if an argument follows (7.15 `flowcall = name [additive] { prep additive } { "and" additive }`).
    /// Does a flowcall argument open after a name run?
    /// `and` does not start one: the andexpr ladder owns boolean `and` at parse level, and sema's G-22 arm splits `split line and ","` into call arguments when callee resolution calls for it (the parser cannot know bound names).
    fn starts_flowcall_argument(&self) -> bool {
        self.starts_argument()
    }

    fn try_name_or_call(&mut self) -> PResult<Expr> {
        let callee = self.parse_name("a value or a call")?;
        // 14.3: `send` is reserved channel vocabulary, not a user call head.
        // A bound value must not be absorbed into the multi-word run: `send note to messages` splits into `send(note) to messages` here, while the literal forms (`send "hello" to messages`) already split naturally.
        // Parentheses remain the way to send a larger expression.
        if callee.words.len() >= 2 && callee.words[0] == "send" {
            let head = Name { words: vec![callee.words[0].clone()], span: callee.span };
            let value = Name { words: callee.words[1..].to_vec(), span: callee.span };
            let span = value.span;
            let first = Box::new(Arg {
                expr: Box::new(Expr::Name { name: value, span }),
                span,
            });
            return self.finish_call_after_first(head, Some(first));
        }
        // 7.1/S-14: `say`/`ask` are ordinary standard-module functions whose readable sentence form puts the value after the head word.
        // When a multi-word run starts with one of them and an infix operator follows (`say age plus 1`), the operator belongs to the argument itself: split the head off and let the additive ladder read the rest (say(age + 1)); `(say age) plus 1` is not a derivable reading because `say` returns nothing.
        // A comparison, though, is exactly R-4's ambiguous spelling: report it as ambiguous, do not misparse.
        if callee.words.len() >= 2
            && matches!(callee.words[0].as_str(), "say" | "ask")
            && matches!(
                self.peek_kw(),
                Some(
                    Kw::Plus
                        | Kw::Minus
                        | Kw::TimesWord
                        | Kw::DividedBy
                        | Kw::DividedEvenlyBy
                        | Kw::Modulo
                )
            )
        {
            let tail_span = callee.span;
            self.push_back_name(Name { words: callee.words[1..].to_vec(), span: tail_span });
            let head = Name { words: vec![callee.words[0].clone()], span: callee.span };
            return self.finish_call(head);
        }
        if callee.words.len() >= 2
            && matches!(callee.words[0].as_str(), "say" | "ask")
            && matches!(
                self.peek_kw(),
                Some(
                    Kw::CmpEqualTo
                        | Kw::CmpNotEqualTo
                        | Kw::CmpGreaterThan
                        | Kw::CmpLessThan
                        | Kw::CmpAtLeast
                        | Kw::CmpAtMost
                        | Kw::IsNothing
                        | Kw::IsSomething
                )
            )
        {
            let (_, cspan) = self.peek();
            self.errors.push(
                Diagnostic::error(
                    "E0210",
                    "A comparison cannot end a `say`/`ask` sentence — it is ambiguous here.",
                    cspan,
                )
                .with_note("arguments bind at the additive level (R-4), so `is equal to`, `is less than`, and their siblings would be read as a comparison on the whole call")
                .with_fix("wrap the comparison in parentheses so it names its own value: say (count is less than 3)"),
            );
            return Err(());
        }
        // no argument tokens follow → plain name
        if !self.starts_flowcall_argument() {
            // 11.3's frozen method name `give next`: a dangling `next` after a head that opens no argument is not a loop keyword in expression position (`next round` is a statement), so it joins the name, the same resolution finish_call's prep loop applies.
            // Without this join, `say give next of walk` names `give` and breaks on `next`.
            if self.peek_kw() == Some(Kw::Next) {
                let next_span = self.peek().1;
                self.bump();
                return self.finish_call(Name {
                    words: {
                        let mut w = callee.words.clone();
                        w.push("next".to_string());
                        w
                    },
                    span: callee.span.to(next_span),
                });
            }
            let span = callee.span;
            return Ok(Expr::Name { name: callee, span });
        }
        // R-3: `using`/`where` are the sentence's call suffixes.
        // A multi-word run (`map xs using f` → run `map xs`) carries them, but a single-word value followed by `using` (`combine xs with start seen using f`: the run is just `seen`) is the with-labeled argument, and the suffix belongs to the enclosing sentence call, not to `seen`.
        let peek_using = self.peek_kw() == Some(Kw::Using) || self.peek_kw() == Some(Kw::Where);
        if callee.words.len() == 1 && peek_using && !self.starts_additive() {
            let span = callee.span;
            return Ok(Expr::Name { name: callee, span });
        }
        self.finish_call(callee)
    }

    /// A type word used as a call head (`number from answer`, D-39).
    /// If no argument follows, this is not a derivable expression: the type words are not names (7.0.3).
    /// `try_call_from_head` is entered only from expression position, so an argument is required.
    fn try_call_from_head(&mut self) -> PResult<Expr> {
        let (item, span) = self.peek();
        let callee = match item {
            Item::Kw(k @ (Kw::Number | Kw::Decimal | Kw::Text | Kw::Boolean | Kw::Random)) => {
                let word = kw_text(*k);
                let kspan = span;
                Name { words: vec![word.to_string()], span: kspan }
            }
            _ => unreachable!("try_call_from_head entered on a non-type word"),
        };
        self.bump();
        if !self.starts_argument() {
            self.errors.push(
                Diagnostic::error(
                    "E0205",
                    format!("`{}` needs a value — write it as a conversion: `{} from <text>`.", callee.display(), callee.display()),
                    callee.span,
                )
                .with_fix("For example: number from answer"),
            );
            return Err(());
        }
        self.finish_call(callee)
    }

    /// The block lambda (11.1): `a function [taking n and m] ⏎ INDENT …body… DEDENT`.
    /// The parameters come from the optional `taking` clause on the header line; the body is the indented block (7.15's funclit: "the block may open with takes/returns/can clauses (11.1: `twice`)"; those typed-clause forms are an M2 signature feature; M1 infers parameters).
    fn block_lambda(&mut self) -> PResult<Expr> {
        let start = self.peek().1;
        self.eat_kw(Kw::A);
        self.eat_kw(Kw::An);
        self.expect_kw(Kw::Function, "the words `a function`")?;
        let mut params: Vec<Name> = Vec::new();
        if self.eat_kw(Kw::Taking).is_some() {
            params.push(self.parse_name("`taking` must be followed by the parameter's name")?);
            while self.eat_kw(Kw::And).is_some() {
                params.push(self.parse_name("`and` must be followed by the next parameter's name")?);
            }
        }
        let body = self.block("The `a function` lambda needs its body indented under it.")?;
        Ok(Expr::Lambda { params, body: LambdaBody::Block(body.clone()), span: start.to(body.span) })
    }

    /// The inline lambda (11.1/R-3): `taking <name> [and <name> …] giving back <comparison>`: the body is one comparison-level expression (bounded; boolean bodies use the block form).
    fn inline_lambda(&mut self) -> PResult<Expr> {
        let start = self.expect_kw(Kw::Taking, "the word `taking`")?;
        let mut params = vec![self.parse_name("`taking` must be followed by the parameter's name")?];
        while self.eat_kw(Kw::And).is_some() {
            params.push(self.parse_name("`and` must be followed by the next parameter's name")?);
        }
        self.expect_kw(Kw::GivingBack, "the words `giving back`")?;
        let body = self.comparison()?;
        let end = expr_span(&body);
        Ok(Expr::Lambda {
            params,
            body: LambdaBody::Inline(Box::new(body)),
            span: start.to(end),
        })
    }

    /// The `using` argument (7.15's `lambda` production): a bare comparison (`using double` passes the function itself; `using it plus 5` is the implicit-`it` lambda: `it` and the preceding `with`-bound names are in scope) or the inline `taking … giving back …` form.
    fn parse_lambda(&mut self) -> PResult<Expr> {
        if self.peek_kw() == Some(Kw::Taking) {
            self.inline_lambda()
        } else {
            self.comparison()
        }
    }

    /// Construction (7.11 structlit): `a player with name "bo" and score 0`; the second+ `with` spells `and` (7.11).
    /// Requires a user-type name.
    fn struct_lit(&mut self) -> PResult<Expr> {
        let start = self.peek().1;
        self.eat_kw(Kw::A);
        self.eat_kw(Kw::An);
        let name = self.parse_name("`a` must be followed by the structure's name")?;
        let fields = self.construction_fields(&name)?;
        let end = fields
            .last()
            .map(|(_, v)| expr_span(v))
            .unwrap_or(start);
        Ok(Expr::StructLit { name, fields, span: start.to(end) })
    }

    /// `a new <class> with <field> <value> [and <field> <value>]…` (10.2): the class-construction reader.
    /// Field spelling, and-conjunction, and value-head splitting match `struct_lit`'s construction reader exactly.
    /// The two differ only in the keyword that opens them (`a new` vs `a`) and the node they build.
    fn new_object(&mut self) -> PResult<Expr> {
        let start = self.bump().1;
        let name = self.parse_name("`a new` must be followed by the class's name")?;
        let fields = self.construction_fields(&name)?;
        let end = fields
            .last()
            .map(|(_, v)| expr_span(v))
            .unwrap_or(start);
        Ok(Expr::NewObject { name, fields, span: start.to(end) })
    }

    /// The `with <field> <value> [and <field> <value>]…` reader shared by struct (7.11) and class (10.2) construction.
    /// Caller has consumed the article (and `new`) and read the type's name.
    fn construction_fields(&mut self, _name: &Name) -> PResult<Vec<(Name, Expr)>> {
        let mut fields: Vec<(Name, Expr)> = Vec::new();
        while self.peek_kw() == Some(Kw::With) || self.peek_kw() == Some(Kw::And) {
            let conj = self.peek_kw();
            self.bump();
            if conj == Some(Kw::With) && fields.is_empty() {
                // first `with`
            } else if conj == Some(Kw::With) {
                self.errors.push(Diagnostic::error(
                    "E0201",
                    "Construction fields after the first spell `and`, not `with`.",
                    self.peek().1,
                ));
                return Err(());
            }
            let fname = self.parse_name("this construction field needs a name")?;
            // The field value's head word can be lexed into the field-name run (`a ok with label fields at 0`: the lexer merges `label fields` because both words are plain).
            // Names and values never contain a flowcall preposition (`of/at/from/to` is a closed reserved set, 7.15), so when the run is followed by a prep the run's last word is provably the value's head: split it off and re-parse the value from there.
            // The same holds when the run is followed by the keyword `and` (the next field's conjunction: `a good with filepath fp and folder "misc"`) or by the end of the line (`a broken with reason row`): a field value can never be empty, and a value can never start with `and` or end-of-line, so the last run word is the earliest provable value head.
            // Deterministic, no backtracking (the value still must parse from that word).
            let at_boundary = matches!(self.peek_kw(), Some(Kw::Of | Kw::At | Kw::From | Kw::To | Kw::And))
                || matches!(self.peek().0, Item::Tok(Tok::Newline | Tok::Dedent | Tok::Eof));
            let fname = if fname.words.len() > 1 && at_boundary {
                let mut words = fname.words.clone();
                let head = words.pop().unwrap();
                let head_span_end = fname.span.end;
                let word_len = head.len();
                let head_span = Span { start: head_span_end - word_len, end: head_span_end };
            // `fname` keeps the words before the value head (`label` in
                // `label fields at 0`); the head word goes back on the stream so the value parses from it.
                let rest = Name { words, span: fname.span };
                let head_name = Name { words: vec![head], span: head_span };
                self.push_back_name(head_name);
                rest
            } else {
                fname
            };
            if !self.starts_additive() {
                let (_, span) = self.peek();
                self.errors.push(Diagnostic::error(
                    "E0207",
                    format!("`{} {}` needs a value.", _name.display(), fname.display()),
                    span,
                ));
                return Err(());
            }
            let value = self.additive()?;
            // The field value's own flowcall greedily consumed any `and` continuation (`a ok with name p at 0 and score q at 1`: the inner `p at 0` call holds `and score q at 1`).
            // Inside a construction, an and-arg shaped like the next field (`and score 0`, 7.11's own exemplar) belongs to the construction, not the call: pop field-shaped leading and-args out into fields.
            // Non-field-shaped and-args (`and ","`, like `split line and ","` as a value) stay the call's arguments.
            let (value, promoted) = split_field_continuation(value);
            fields.push((fname, value));
            fields.extend(promoted);
            // After a field value, an `and` continues the construction only when it opens the next `name <additive>` field (7.11's exemplar: `a player with name "bo" and score 0`).
            // An `and` followed by an additive without a name head belongs to the field value's own flowcall continuation (`… with label fields at 0 and num 2` is label = fields(0, num(2)) when `num` names nothing bound here; wait: that reading is ambiguous, so the tie-break is positional: `and <name> <additive>` where the name is a plain single-word run followed by an additive value is the next field; anything else (`and "x"`, `and (a plus b)`) is the call's argument list.
            // This keeps the construction reading for exactly the shape the grammar's exemplar shows, and never re-binds an `and`-argument.
            if self.peek_kw() == Some(Kw::And) {
                let next_is_field = self.peek_and_then_field_name();
                if !next_is_field {
                    break;
                }
            }
        }
        Ok(fields)
    }

    /// After `and` (already peeked): does a `name <additive>` field follow?
    /// The lookahead is two tokens: a single-word run (the field name) then something additive-level.
    /// Multi-word runs after `and` in a construction are call continuations (`a ok with label p and size of q`: `size of q` continues the `label` field's value only when `size` is a bound name, which the parser cannot know; the single-word field-name shape is the grammar's own exemplar form).
    /// A known prep keyword opens the flowing-read value form (`and size of q` = the field `size` reading `q`), so preps also count as value openers.
    fn peek_and_then_field_name(&self) -> bool {
        // self.items[self.pos] is the `and` keyword's item slot? peek_kw() saw `and` AT pos; the next item is pos+1.
        let name_item = self.items.get(self.pos + 1).map(|(i, _)| i);
        let value_item = self.items.get(self.pos + 2).map(|(i, _)| i);
        let single_word_name = matches!(
            name_item,
            Some(Item::Tok(Tok::WordRun(w))) if w.len() == 1
        );
        if !single_word_name {
            return false;
        }
        match value_item {
            // Ints, floats, texts, parens open values; articles open nested constructions (`and width a number` is a value, not a field; `a list of …` also opens a value; both are additive).
            Some(Item::Tok(Tok::Int(_)))
            | Some(Item::Tok(Tok::Float(_)))
            | Some(Item::Tok(Tok::Text(_)))
            | Some(Item::Tok(Tok::LParen))
            | Some(Item::Tok(Tok::Minus)) => true,
            Some(Item::Kw(
                Kw::True | Kw::False | Kw::Nothing | Kw::AListOf | Kw::AMapFrom | Kw::APairOf,
            )) => true,
            Some(Item::Kw(Kw::Of | Kw::At | Kw::From | Kw::To)) => true,
            _ => false,
        }
    }
}

/// Split a construction field value's trailing field-shaped and-args into (value, next_fields).
/// See `struct_lit`'s call site for the rule.
fn split_field_continuation(value: Expr) -> (Expr, Vec<(Name, Expr)>) {
    let Expr::Call(mut c) = value else { return (value, Vec::new()) };
    if c.using_arg.is_some() || c.where_expr.is_some() || !c.with_args.is_empty() {
        return (Expr::Call(c), Vec::new());
    }
    let mut promoted: Vec<(Name, Expr)> = Vec::new();
    while let Some(arg) = c.and_args.first() {
        match field_shaped(&arg.expr) {
            Some((fname, fvalue)) => {
                c.and_args.remove(0);
                promoted.push((fname, fvalue));
            }
            None => break,
        }
    }
    (Expr::Call(c), promoted)
}

/// Is this and-arg shaped like the construction's next field?
/// Two shapes (both the grammar exemplar's own: `a player with name "bo" and score 0`): `field value` (single-word callee + first positional: `num 2`) and `field valuehead rest…` (multi-word callee + prep: `score fields at 1`, the same value-head-rides-the-name-run rule as the field-name split).
fn field_shaped(e: &Expr) -> Option<(Name, Expr)> {
    let Expr::Call(c) = e else { return None };
    if c.using_arg.is_some() || c.where_expr.is_some() || !c.with_args.is_empty() || !c.and_args.is_empty() {
        return None;
    }
    if c.preps.is_empty() {
        // `field value`: one-word callee, one positional value.
        if c.callee.words.len() == 1 {
            if let Some(first) = &c.first {
                return Some((c.callee.clone(), first.expr.as_ref().clone()));
            }
        }
        return None;
    }
    // `field valuehead rest…`: the field name rides the callee run's head; the remaining words + preps are the value (a prep-continuing call).
    if c.first.is_none() && c.callee.words.len() >= 2 {
        let mut words = c.callee.words.clone();
        let fname = words.remove(0);
        let fvalue = Expr::Call(Box::new(ast::CallExpr {
            callee: Name { words, span: c.callee.span },
            first: None,
            preps: c.preps.clone(),
            and_args: Vec::new(),
            with_args: Vec::new(),
            using_arg: None,
            where_expr: None,
            span: c.span,
        }));
        return Some((Name { words: vec![fname], span: c.callee.span }, fvalue));
    }
    None
}

impl Parser<'_> {
    /// additive-level values (R-4), prepositional (`of/at/from/to` + value, `name of p`, `random from 1 to 6`), or the `using`/`where` call suffixes (R-3: `map scores using double`, `keep scores where …`).
    fn starts_argument(&self) -> bool {
        self.starts_additive()
            || matches!(
                self.peek_kw(),
                Some(Kw::Of | Kw::At | Kw::From | Kw::To | Kw::Using | Kw::Where | Kw::With)
            )
    }

    /// The unified call grammar (7.15, R-1): first positional arg, prepositional args, `and`-separated args, then `with`-labeled suffixes.
    fn finish_call(&mut self, callee: Name) -> PResult<Expr> {
        let first = if self.starts_additive() {
            // R-4: arguments bind at the additive level; a comparison that follows belongs to the enclosing context (7.15: `check that double 2 is equal to 4` compares the whole call; `say (count is less than 3)` parenthesizes).
            let e = self.additive()?;
            let span = expr_span(&e);
            Some(Box::new(Arg { expr: Box::new(e), span }))
        } else {
            None
        };
        self.finish_call_after_first(callee, first)
    }

    /// The prep/`and`/`with`/`using`/`where` tail, reused when the caller has already parsed the first argument (14.3's `send note to ch`).
    fn finish_call_after_first(
        &mut self,
        mut callee: Name,
        first: Option<Box<Arg>>,
    ) -> PResult<Expr> {
        let start = callee.span;
        let mut preps = Vec::new();
        loop {
            let prep = match self.peek_kw() {
                Some(Kw::Of) => Prep::Of,
                Some(Kw::At) => Prep::At,
                Some(Kw::From) => Prep::From,
                Some(Kw::To) => Prep::To,
                _ => break,
            };
            self.bump();
            // §70's frozen method-call form `compare to of v with other "y"`: the method's name absorbs the prep word (`compare to`).
            // With no first argument the prep would dangle (a call with no receiver), so the bare-prep shape cannot be a real argument position: the word joins the callee's name instead, and the NEXT prep is the argument's.
            // (`set <name> to …` never reaches `finish_call`; a first positional argument or another prep always precedes any real `to` argument.)
            if prep == Prep::To && first.is_none() && preps.is_empty() {
                let to_span = self.items[self.pos - 1].1;
                callee.words.push("to".to_string());
                callee.span = callee.span.to(to_span);
                continue;
            }
            // 11.3's frozen method name `give next`: with no argument and no prep yet open, a dangling `next` cannot start a value (`next` alone is the loop keyword, and `next round` is a statement), so it joins the head, the same resolution the `can` header took.
            // `give next of walk` thus reads as method `give next` with prep `of walk`, not as a call to `give`.
            if first.is_none() && preps.is_empty() && self.peek_kw() == Some(Kw::Next) {
                let next_span = self.peek().1;
                self.bump();
                callee.words.push("next".to_string());
                callee.span = callee.span.to(next_span);
                continue;
            }
            let e = self.additive()?;
            let span = expr_span(&e);
            preps.push((prep, Arg { expr: Box::new(e), span }));
        }
        let mut and_args = Vec::new();
        // 5.1/S-1: the word operator `remainder of` reads call-shaped: `remainder of total and 2`, so it is parsed as the call form of the arithmetic operator (7.9: word operators have an infix and a call form; this one's infix form is `a remainder of b`).
        if self.peek_kw() == Some(Kw::RemainderOf) {
            self.bump();
            let second = self.additive()?;
            let span = callee.span.to(expr_span(&second));
            return Ok(Expr::Binary {
                op: BinOp::Rem,
                left: Box::new(Expr::Name { name: callee.clone(), span: callee.span }),
                right: Box::new(second),
                span,
            });
        }
        loop {
            // 7.9: the `and` form and the comma form are interchangeable argument separators, and may be mixed (`bigger of a, b`).
            let is_and = self.peek_kw() == Some(Kw::And);
            let is_comma = self.peek_tok() == Some(&Tok::Comma);
            if !is_and && !is_comma {
                break;
            }
            self.bump();
            let e = self.additive()?;
            let span = expr_span(&e);
            and_args.push(Arg { expr: Box::new(e), span });
        }
        let mut with_args = Vec::new();
        // 7.9/7.11: a labeled-argument chain continues with `and` when the `and` opens the next `name <additive>` label, the construction exemplar's own shape (`greet with name "bo" and punctuation "!"`).
        // Any other `and` (value continuation, bare argument) was already consumed by the and-loop above or ends the call.
        loop {
            let is_with = self.peek_kw() == Some(Kw::With);
            let is_and_next_label = self.peek_kw() == Some(Kw::And)
                && !with_args.is_empty()
                && self.peek_and_then_field_name();
            if !is_with && !is_and_next_label {
                break;
            }
            self.bump();
            let label = self.parse_name("`with` must be followed by the argument's name")?;
            // The label's value-head word can be lexed INTO the label run: `with start seen using …` reads the run as one name (`start seen`).
            // A call argument can never be empty, so when the run is followed by a keyword boundary (`using`/`where`/`and`/prep or end-of-line), the run's last word is provably the value's head.
            // Split it off (the same deterministic rule the construction fields use above).
            let label = if label.words.len() > 1 {
                let after_value = matches!(
                    self.peek_kw(),
                    Some(Kw::Using | Kw::Where | Kw::And | Kw::Of | Kw::At | Kw::From | Kw::To)
                ) || self.at_newline() || self.at_dedent() || self.at_eof();
                if after_value && !self.starts_additive() {
                    let mut words = label.words.clone();
                    let head = words.pop().unwrap();
                    let head_len = head.len();
                    let head_span = Span { start: label.span.end - head_len, end: label.span.end };
                    let value_name = Name { words: vec![head], span: head_span };
                    self.push_back_name(value_name);
                    Name { words, span: Span { start: label.span.start, end: head_span.start } }
                } else {
                    label
                }
            } else {
                label
            };
            if !self.starts_additive() {
                let (_, span) = self.peek();
                self.errors.push(Diagnostic::error(
                    "E0207",
                    format!("`with {}` needs a value after the name.", label.display()),
                    span,
                ));
                return Err(());
            }
            let e = self.additive()?;
            let span = expr_span(&e);
            with_args.push((label, Arg { expr: Box::new(e), span }));
        }
        // `using <lambda>` (R-3/11.2): the function-valued argument, one per call, after every positional/prepositional/labeled argument.
        let mut using_arg = None;
        if self.peek_kw() == Some(Kw::Using) {
            self.bump();
            using_arg = Some(Box::new(self.parse_lambda()?));
        }
        // `where <orexpr>` (R-3): the filter sugar.
        // `keep scores where it is at least 80` is one desugaring rule in sema (`using taking it giving back <expr>`).
        let mut where_expr = None;
        if self.peek_kw() == Some(Kw::Where) {
            self.bump();
            where_expr = Some(Box::new(self.orexpr()?));
        }
        let end = where_expr
            .as_deref()
            .map(expr_span)
            .or_else(|| using_arg.as_deref().map(expr_span))
            .or_else(|| and_args.last().map(|a| a.span))
            .or_else(|| with_args.last().map(|(_, a)| a.span))
            .or_else(|| preps.last().map(|(_, a)| a.span))
            .or(first.as_deref().map(|a| a.span))
            .unwrap_or(start);
        self.check_ambiguous_or(&callee)?;
        Ok(Expr::Call(Box::new(CallExpr { callee, first, preps, and_args, with_args, using_arg, where_expr, span: start.to(end) })))
    }

    /// 7.9 (R-4): `bigger of a and b or c` is a compile error with a teaching diagnostic naming both readings, so the ambiguity is caught and not silently misparsed.
    fn check_ambiguous_or(&mut self, callee: &Name) -> PResult<()> {
        if self.peek_kw() != Some(Kw::Or) {
            return Ok(());
        }
        let or_pos = self.peek().1.start;
        let text = self.src;
        let head = text
            .get(callee.span.start..or_pos)
            .unwrap_or("")
            .trim_end()
            .to_string();
        let rest = text.get(or_pos..).unwrap_or("").trim_end().to_string();
        // Split the consumed call text at its last ` and ` so the two readings quote the user's own words (7.9: the diagnostic names both readings).
        let (reading1, reading2) = match head.rfind(" and ") {
            Some(pos) => {
                let lhs = head[..pos].to_string();
                let mid = head[pos + " and ".len()..].to_string();
                (
                    format!("{lhs} and ({mid} {rest})"),
                    format!("({head}) {rest}"),
                )
            }
            None => (format!("({head}) or (...)"), format!("{head} or (...)")),
        };
        let msg = format!(
            "I cannot tell which of two things you mean — did you mean `{reading1}`, or `{reading2}`? Put parentheses around the part you meant."
        );
        self.errors.push(
            Diagnostic::error("E0209", msg, self.peek().1)
                .with_explanation(
                    "Inside a call, `and` separates arguments; an `or` after the arguments is ambiguous. Boolean arguments need parentheses.",
                ),
        );
        Err(())
    }

    /// Could an additive expression start at the current item?
    fn starts_additive(&self) -> bool {
        match self.peek().0 {
            Item::Tok(Tok::Int(_) | Tok::Float(_) | Tok::Text(_) | Tok::LParen | Tok::Minus) => true,
            Item::Kw(
                Kw::True
                | Kw::False
                | Kw::Nothing
                | Kw::AListOf
                | Kw::AMapFrom
                | Kw::APairOf
                | Kw::Attempt
                | Kw::Number
                | Kw::Decimal
                | Kw::Text
                | Kw::Boolean
                | Kw::Random
                | Kw::It
                | Kw::Taking,
            ) => true,
            // The block lambda opens an argument: `twice with f a function …`.
            Item::Kw(Kw::A) | Item::Kw(Kw::An)
                if matches!(self.items.get(self.pos + 1), Some((Item::Kw(Kw::Function), _))) => true,
            Item::Tok(Tok::WordRun(_)) => true,
            _ => false,
        }
    }

    /// Re-insert a Name's words into the token stream (the construction field-value split: after carving the value's head word off a merged run, the remaining words go back so the value re-parses from them).
    /// Insertion order preserves the stream's left-to-right read.
    fn push_back_name(&mut self, name: Name) {
        let mut items: Vec<(Item, Span)> = Vec::with_capacity(name.words.len());
        for w in &name.words {
            items.push((Item::Tok(Tok::WordRun(vec![w.clone()])), name.span));
        }
        for (item, span) in items.into_iter().rev() {
            self.items.insert(self.pos, (item, span));
        }
    }

    /// Parse a Name: a WordRun (one or more words), or the standalone article `a`/`an` used as a one-word name.
    /// §7.9's own example `bigger of a and b` uses `a` as a variable, so articles are contextual: they are articles in type/construction positions and names everywhere else.
    fn parse_name(&mut self, expecting: &str) -> PResult<Name> {        match self.peek() {
            (Item::Tok(Tok::WordRun(words)), span) => {
                let words = words.clone();
                let span = span;
                self.bump();
                Ok(Name { words, span })
            }
            (Item::Kw(k @ (Kw::A | Kw::An)), span) => {
                let word = kw_text(*k).to_string();
                let span = span;
                self.bump();
                Ok(Name { words: vec![word], span })
            }
            _ => {                let (item, span) = self.peek();
                self.errors.push(
                    Diagnostic::error("E0208", format!("I expected a name here ({expecting})."), span)
                        .with_note(format!("found: {}", item_text(item))),
                );
                Err(())
            }
        }
    }
}

// Helpers

/// The container phrase a student wrote in the name slot of a `make` line.
///
/// `make list of stuff equal to …` reads as English ("make a list of stuff") but Lagom's line shape is `make <name> equal to <value>`: the phrase `a list of` describes a value, so it belongs after `equal to`.
/// The name slot holds the phrase's first word and the phrase's connector follows.
///
/// Returns the phrase and the value it should have introduced.
fn container_phrase_misplaced(
    name: &[String],
    next: Option<Kw>,
) -> Option<(&'static str, &'static str)> {
    let word = name.first()?.as_str();
    match (word, next) {
        ("list", Some(Kw::Of)) => Some(("a list of", "a list of 1, 2, 3")),
        ("pair", Some(Kw::Of)) => Some(("a pair of", "a pair of 1 and 2")),
        ("map", Some(Kw::From)) => Some(("a map from", "a map from \"ana\" to 12")),
        _ => None,
    }
}

/// The teaching diagnostic for a container phrase written where a name belongs.
/// It names the phrase, says where the phrase belongs, and hands back the whole line in its Lagom shape (the fix is rendered as source).
fn container_phrase_error(
    code: &'static str,
    span: Span,
    message: &str,
    phrase: &str,
    value: &str,
    wanted_name: &str,
) -> Diagnostic {
    Diagnostic::error(code, message, span)
        .with_explanation("A `make` line reads `make <name> equal to <value>` — the name comes first.")
        .with_note(format!(
            "the phrase `{phrase}` describes a value, not a name — it belongs after `equal to`"
        ))
        .with_fix(format!("make {wanted_name} equal to {value}"))
        .with_fix_why(format!(
            "the phrase `{phrase}` introduces the value, so with it after `equal to` the line reads `make <name> equal to <value>`"
        ))
}

fn ty_span(t: &TypeExpr) -> Span {
    match t {
        TypeExpr::User(n) => n.span,
        // Compound types' inner spans are Box'd; the type starts at the inner head word in practice, but we only need an end anchor here.
        TypeExpr::List(t) | TypeExpr::Map(t, _) | TypeExpr::Pair(t, _) | TypeExpr::Channel(t) => {
            ty_span_b(t)
        }
        _ => Span::default(),
    }
}

fn ty_span_b(t: &TypeExpr) -> Span {
    ty_span(t)
}

fn expr_span(e: &Expr) -> Span {
    match e {
        Expr::NewObject { span, .. }
        | Expr::Int { span, .. }
        | Expr::Float { span, .. }
        | Expr::Text { span, .. }
        | Expr::Bool { span, .. }
        | Expr::Nothing { span }
        | Expr::Name { span, .. }
        | Expr::Interp { span, .. }
        | Expr::Group { span, .. }
        | Expr::Neg { span, .. }
        | Expr::Binary { span, .. }
        | Expr::Not { span, .. }
        | Expr::ListLit { span, .. }
        | Expr::MapLit { span, .. }
        | Expr::PairLit { span, .. }
        | Expr::ChannelLit { span, .. }
        | Expr::StructLit { span, .. }
        | Expr::VariantLit { span, .. }
        | Expr::SomeValue { span, .. }
        | Expr::Lambda { span, .. }
        | Expr::AttemptExpr { span, .. } => *span,
        Expr::Call(c) => c.span,
    }
}

fn pattern_span(p: &Pattern) -> Span {
    match p {
        Pattern::Literal { span, .. }
        | Pattern::Variant { span, .. }
        | Pattern::Something { span, .. }
        | Pattern::Pair { span, .. } => *span,
        Pattern::Name { name } => name.span,
        Pattern::Wildcard => Span::default(),
    }
}

fn kw_text(kw: Kw) -> &'static str {
    use Kw::*;
    match kw {
        Extends => "extends",
        Interface => "interface",
        Does => "does",
        Make => "make",
        Changing => "changing",
        EqualTo => "equal to",
        Set => "set",
        To => "to",
        Increase => "increase",
        Decrease => "decrease",
        By => "by",
        If => "if",
        OtherwiseIf => "otherwise if",
        Otherwise => "otherwise",
        Repeat => "repeat",
        TimesWord => "times",
        Using => "using",
        While => "while",
        Try => "try",
        Many => "many",
        ForEach => "for each",
        In => "in",
        Stop => "stop",
        Next => "next",
        Function => "function",
        Export => "export",
        Takes => "takes",
        Called => "called",
        Returns => "returns",
        GiveBack => "gives back",
        FailWith => "fail with",
        CanFail => "can fail",
        Attempt => "attempt",
        AndPassTheProblemOn => "and pass the problem on",
        IfItFails => "if it fails",
        Then => "then",
        As => "as",
        Test => "test",
        CheckThat => "check that",
        Use => "use",
        For => "for",
        Structure => "structure",
        Class => "class",
        Can => "can",
        Construction => "construction",
        BeforeLastReferenceDisappears => "before last reference disappears",
        ANew => "a new",
        Has => "has",
        OfType => "of type",
        WaitForAllTasks => "wait for all tasks",
        StartTask => "start a task",
        KeepGoing => "keep going",
        Unsafe => "unsafe",
        Because => "because",
        Shared => "shared",
        Guarded => "guarded",
        Within => "within",
        Owning => "owning",
        Owned => "owned",
        Borrowed => "borrowed",
        CNumber => "C number",
        CDecimal => "C decimal",
        CString => "C string",
        AtCompileTime => "at compile time",
        CLibrary => "C library",
        AChannelOf => "a channel of",
        Kind => "kind",
        Match => "match",
        When => "when",
        Taking => "taking",
        GivingBack => "giving back",
        Where => "where",
        It => "it",
        Something => "something",
        SomethingWithValue => "something with value",
        IsA => "is a",
        OrNothing => "or nothing",
        And => "and",
        Or => "or",
        Not => "not",
        Is => "is",
        CmpEqualTo => "is equal to",
        CmpNotEqualTo => "is not equal to",
        CmpGreaterThan => "is greater than",
        CmpLessThan => "is less than",
        CmpAtLeast => "is at least",
        CmpAtMost => "is at most",
        Plus => "plus",
        Minus => "minus",
        DividedBy => "divided by",
        DividedEvenlyBy => "divided evenly by",
        RemainderOf => "remainder of",
        Modulo => "modulo",
        True => "true",
        False => "false",
        Nothing => "nothing",
        AListOf => "a list of",
        AMapFrom => "a map from",
        APairOf => "a pair of",
        Number => "number",
        Decimal => "decimal",
        Text => "text",
        Boolean => "boolean",
        Random => "random",
        IsNothing => "is nothing",
        IsSomething => "is something",
        Of => "of",
        At => "at",
        From => "from",
        With => "with",
        A => "a",
        An => "an",
    }
}

fn item_text(item: &Item) -> String {
    match item {
        Item::Tok(Tok::Newline) => "end of line".into(),
        Item::Tok(Tok::Eof) => "end of file".into(),
        Item::Tok(Tok::Indent) => "an indented block".into(),
        Item::Tok(Tok::Dedent) => "the end of a block".into(),
        Item::Tok(Tok::Int(v)) => format!("the number {v}"),
        Item::Tok(Tok::Float(v)) => format!("the decimal {v}"),
        Item::Tok(Tok::Text(s)) => format!("the text \"{s}\""),
        Item::Tok(Tok::Doc(d)) => format!("the doc comment `{d}`"),
        Item::Tok(Tok::WordRun(w)) => format!("the name \"{}\"", w.join(" ")),
        Item::Tok(t) => format!("the symbol {t:?}"),
        Item::Kw(k) => format!("the word `{}`", kw_text(*k)),
    }
}

// Tests.
// Derived from the frozen §7.15 grammar via docs/13, using the same

#[cfg(test)]
mod tests {
    use super::*;
    use lagom_diagnostics::SourceFile;

    fn parse_ok(src: &str) -> Program {
        let (p, errs) = parse(src);
        assert!(
            errs.is_empty(),
            "expected no diagnostics for:\n{src}\ngot: {:?}",
            errs.iter().map(|e| render_student_for_test(src, e)).collect::<Vec<_>>()
        );
        p
    }

    fn parse_err(src: &str, code: &str) -> Vec<Diagnostic> {
        let (_, errs) = parse(src);
        assert!(
            errs.iter().any(|e| e.code == code),
            "expected diagnostic {code} for:\n{src}\ngot: {:?}",
            errs.iter().map(|e| render_student_for_test(src, e)).collect::<Vec<_>>()
        );
        errs
    }

    /// Render with a dummy source file so failures print like user output.
    fn render_student_for_test(src: &str, d: &Diagnostic) -> String {
        let f = SourceFile::new("test.lagom", src);
        lagom_diagnostics::render_student(&f, d)
    }

    fn first_stmt(p: &Program) -> &Stmt {
        match p.items.first().expect("expected at least one item") {
            AstItem::Stmt(s) => s,
            other => panic!("expected a statement, got {other:?}"),
        }
    }

    fn single_expr(p: &Program) -> &Expr {
        match first_stmt(p) {
            Stmt::ExprStmt { expr, .. } => expr,
            other => panic!("expected an expression statement, got {other:?}"),
        }
    }

    // make / set / increase / decrease (7.2)

    #[test]
    fn make_immutable_and_mutable() {
        let p = parse_ok("make score equal to 10\nmake changing total equal to 0");
        assert_eq!(p.items.len(), 2);
        match first_stmt(&p) {
            Stmt::Make { mutable, name, value, .. } => {
                assert!(!mutable);
                assert_eq!(name.display(), "score");
                assert!(matches!(value, Expr::Int { value: 10, .. }));
            }
            other => panic!("{other:?}"),
        }
        match p.items.last().unwrap() {
            AstItem::Stmt(Stmt::Make { mutable, name, .. }) => {
                assert!(*mutable);
                assert_eq!(name.display(), "total");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn set_with_index_and_field_targets() {
        let p = parse_ok("set things at 2 to \"x\"\nset score of p to 5");
        assert_eq!(p.items.len(), 2);
        match first_stmt(&p) {
            Stmt::Set { target, .. } => {
                assert_eq!(target.base.display(), "things");
                assert!(matches!(target.accessors[0], ast::Accessor::At { .. }));
            }
            other => panic!("{other:?}"),
        }
        match p.items.last().unwrap() {
            AstItem::Stmt(Stmt::Set { target, .. }) => {
                assert_eq!(target.base.display(), "score");
                assert!(matches!(target.accessors[0], ast::Accessor::Of { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn increase_and_decrease_valid() {
        let p = parse_ok("increase score by 1\ndecrease lives by 2");
        match p.items.last().unwrap() {
            AstItem::Stmt(Stmt::Change { decrease: true, target, .. }) => {
                assert_eq!(target.base.display(), "lives");
            }
            other => panic!("{other:?}"),
        }
        let _ = first_stmt(&p);
    }

    // M1: kinds, match, patterns, option types, lambdas (7.12, 11.1, 8.5)

    #[test]
    fn kind_decl_with_variants() {
        let p = parse_ok(
            "kind shape\n    is a blank\n    is a circle with radius of type number\n",
        );
        match &p.items[0] {
            AstItem::Kind(k) => {
                assert_eq!(k.name.display(), "shape");
                assert_eq!(k.variants.len(), 2);
                assert_eq!(k.variants[0].name.display(), "blank");
                assert!(k.variants[0].fields.is_empty());
                assert_eq!(k.variants[1].name.display(), "circle");
                assert_eq!(k.variants[1].fields.len(), 1);
                assert_eq!(k.variants[1].fields[0].0.display(), "radius");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn match_with_when_arms() {
        let p = parse_ok(
            "match s\n    when blank\n        say \"empty\"\n    when something with value n\n        say n\n",
        );
        match first_stmt(&p) {
            Stmt::Match { scrutinee, arms, .. } => {
                assert!(matches!(scrutinee, Expr::Name { .. }));
                assert_eq!(arms.len(), 2);
                assert!(matches!(arms[0].0, Pattern::Name { .. }));
                assert!(matches!(arms[1].0, Pattern::Something { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn match_with_literals_and_otherwise() {
        let p = parse_ok(
            "match x\n    when 0\n        say \"zero\"\n    when \"quit\"\n        say \"bye\"\n    otherwise\n        say \"other\"\n",
        );
        match first_stmt(&p) {
            Stmt::Match { arms, otherwise, .. } => {
                assert_eq!(arms.len(), 2);
                assert!(matches!(&arms[0].0, Pattern::Literal { value: PatternLiteral::Int(0), .. }));
                assert!(matches!(&arms[1].0, Pattern::Literal { value: PatternLiteral::Text(_), .. }));
                assert!(otherwise.is_some());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn match_with_variant_and_pair_patterns() {
        let p = parse_ok(
            "match s\n    when a circle with radius r\n        say r\n    when a pair of a and b\n        say first of pt\n",
        );
        match first_stmt(&p) {
            Stmt::Match { arms, .. } => {
                assert!(matches!(&arms[0].0, Pattern::Variant { name, fields, .. }
                    if name.display() == "circle" && fields.len() == 1));
                assert!(matches!(&arms[1].0, Pattern::Pair { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn option_type_spellings_parse() {
        // Compact: `T?`.
        // Word: `a T or nothing`.
        // One type, two spellings (R-18).
        let p = parse_ok("function maybe\n    returns text?\n    gives back nothing");
        match &p.items[0] {
            AstItem::Function(f) => match &f.returns {
                Some(TypeExpr::OptionT(inner)) => assert!(matches!(**inner, TypeExpr::Text)),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        let p = parse_ok("function maybe\n    returns a text or nothing\n    gives back nothing");
        match &p.items[0] {
            AstItem::Function(f) => {
                assert!(matches!(f.returns, Some(TypeExpr::OptionT(_))));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn variant_construction_parses_like_structlit() {
        // The reader shape is uniform (7.11/7.12): `a <name> with …`.
        // The parser cannot know whether `circle` is a structure or a kind variant; sema reclassifies against the kind table.
        let p = parse_ok("make s equal to a circle with radius 5");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::StructLit { name, fields, .. }, .. } => {
                assert_eq!(name.display(), "circle");
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].0.display(), "radius");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn inline_lambda_and_it() {
        // The word run `map things` stays whole at the parser level; multi-word resolution is sema's job (7.0.3).
        // The `using` suffix must land on the call either way.
        let p = parse_ok("make raised equal to map things using taking n giving back n times 2");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Call(c), .. } => {
                let lam = c.using_arg.as_ref().expect("using argument");
                assert!(matches!(lam.as_ref(), Expr::Lambda { .. }));
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("make raised equal to map things using it plus 5");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Call(c), .. } => {
                let lam = c.using_arg.as_ref().expect("using argument");
                match lam.as_ref() {
                    Expr::Binary { left, .. } => {
                        assert!(matches!(left.as_ref(), Expr::Name { name, .. } if name.display() == "it"));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn where_suffix_parses_full_expression() {
        // `where` takes an orexpr (R-3): comparisons without parens.
        // The callee word run stays whole (sema splits it).
        let p = parse_ok("make passing equal to keep scores where it is at least 80");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Call(c), .. } => {
                assert!(c.where_expr.is_some());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn block_lambda_parses() {
        let p = parse_ok(
            "make twice equal to a function taking f\n    gives back f of f of 3\n",
        );
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Lambda { params, body, .. }, .. } => {
                assert_eq!(params.len(), 1);
                assert_eq!(params[0].display(), "f");
                match body {
                    LambdaBody::Block(block) => assert_eq!(block.stmts.len(), 1),
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    // say / ask (7.7, 7.9 call forms)

    #[test]
    fn say_plain_and_interpolated() {
        parse_ok("say \"Hello, world!\"");
        parse_ok("say \"Hello, {name}! You have {count} points.\"");
    }

    #[test]
    fn ask_positional_call() {
        let p = parse_ok("make answer equal to ask \"What is your name?\"");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Call(c), .. } => {
                assert_eq!(c.callee.display(), "ask");
                assert!(c.first.is_some());
                assert!(c.and_args.is_empty());
                assert!(c.preps.is_empty());
            }
            other => panic!("{other:?}"),
        }
    }

    // the R-4 rule: and is an argument separator; ambiguous or is an error

    #[test]
    fn divide_two_args() {
        let p = parse_ok("attempt divide 10 and 0");
        match first_stmt(&p) {
            Stmt::Attempt { expr, .. } => match expr.as_ref() {
                Expr::Call(c) => {
                    assert_eq!(c.callee.display(), "divide");
                    assert!(c.first.is_some());
                    assert_eq!(c.and_args.len(), 1);
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn send_to_accepts_a_bound_name_value() {
        let p = parse_ok("send note to messages");
        match single_expr(&p) {
            Expr::Call(c) => {
                assert_eq!(c.callee.display(), "send");
                let first = c.first.as_deref().expect("the bound value is the first argument");
                match first.expr.as_ref() {
                    Expr::Name { name, .. } => assert_eq!(name.display(), "note"),
                    other => panic!("{other:?}"),
                }
                assert_eq!(c.preps.len(), 1);
                assert_eq!(c.preps[0].0, Prep::To);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn send_to_and_download_to_prepositional() {
        let p = parse_ok("send \"hello\" to messages");
        match single_expr(&p) {
            Expr::Call(c) => {
                assert_eq!(c.callee.display(), "send");
                assert_eq!(c.preps.len(), 1);
                assert_eq!(c.preps[0].0, Prep::To);
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("download \"a\" to \"a.file\"");
        match single_expr(&p) {
            Expr::Call(c) => assert_eq!(c.preps[0].0, Prep::To),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn bigger_of_a_and_b() {
        let p = parse_ok("make larger equal to bigger of a and b");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Call(c), .. } => {
                assert_eq!(c.callee.display(), "bigger");
                assert_eq!(c.preps.len(), 1);
                assert_eq!(c.preps[0].0, Prep::Of);
                assert_eq!(c.and_args.len(), 1);
            }
            other => panic!("{other:?}"),
        }
    }

    /// 7.9: `bigger of a and b or c` is a parse error with a teaching diagnostic.
    /// The ambiguity is caught; it is never silently misparsed.
    #[test]
    fn and_ambiguity_is_error_with_teaching_diagnostic() {
        let errs = parse_err("make x equal to bigger of a and b or c", "E0209");
        let d = errs.iter().find(|e| e.code == "E0209").unwrap();
        // The diagnostic must name both readings (7.9).
        assert!(
            d.message.contains("bigger of a and") && d.message.contains("b or c"),
            "diagnostic must name both readings, got: {}",
            d.message
        );
    }

    // remainder of (5.1/S-1): infix and call forms

    /// The leading call form from the spec's own example: `remainder of total and 2` parses as the Rem operator over its two operands.
    #[test]
    fn remainder_of_leading_call_form() {
        let p = parse_ok("make rest equal to remainder of total and 2");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Binary { op: BinOp::Rem, left, right, .. }, .. } => {
                assert!(matches!(left.as_ref(), Expr::Name { .. }));
                assert!(matches!(right.as_ref(), Expr::Int { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    /// The infix form keeps working: `7 remainder of 2`.
    #[test]
    fn remainder_of_infix_form() {
        let p = parse_ok("make r equal to 7 remainder of 2");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Binary { op: BinOp::Rem, .. }, .. } => {}
            other => panic!("{other:?}"),
        }
    }

    /// A call taking `remainder of` as a later argument keeps the operator reading: `text from remainder of a and b` is text(rem(a, b)); the `from` prepositional slot carries the operator expression.
    #[test]
    fn remainder_of_inside_call_argument() {
        let p = parse_ok("make s equal to text from remainder of a and b");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Call(c), .. } => {
                assert_eq!(c.callee.display(), "text");
                assert_eq!(c.preps.len(), 1, "the `from` prep carries the argument");
                assert!(matches!(
                    c.preps[0].1.expr.as_ref(),
                    Expr::Binary { op: BinOp::Rem, .. }
                ));
            }
            other => panic!("{other:?}"),
        }
    }

    /// 7.9: a stray comma at line end (the word-run swallowed the call) is a teaching diagnostic naming the fix, not a bare end-of-line error.
    #[test]
    fn stray_comma_after_word_run_is_teaching_diagnostic() {
        let errs = parse_err("say greet who, \"!\"", "E0203");
        let d = errs.iter().find(|e| e.code == "E0203").unwrap();
        assert!(
            d.message.contains("comma") && d.fix.as_deref().unwrap_or("").contains("("),
            "diagnostic must explain the swallowed call, got: {:?} / fix: {:?}",
            d.message,
            d.fix
        );
    }

    /// `make list of stuff equal to …`: the container phrase landed in the name slot.
    /// The diagnostic names the phrase and hands the line back in its Lagom shape instead of a bare "expected `equal to`".
    #[test]
    fn container_phrase_in_the_name_slot_teaches_the_make_line_shape() {
        let errs = parse_err("make list of stuff equal to a list of 1, 2, 3\n", "E0201");
        let d = errs.iter().find(|e| e.code == "E0201").unwrap();
        let fix = d.fix.as_deref().unwrap_or_default();
        assert!(
            fix.contains("make stuff equal to a list of 1, 2, 3"),
            "the fix must show the line in its Lagom shape, got: {fix}"
        );
        let notes = d.notes.join(" | ");
        assert!(notes.contains("a list of"), "the note must name the phrase: {notes}");
        // The causal footer says why the rewrite solves it (M2's rule).
        let fix_why = d.fix_why.as_deref().unwrap_or_default();
        assert!(fix_why.contains("a list of"), "{fix_why}");
    }

    /// The whole phrase in the name slot (`make a list of 1, 2, 3`) is the same mistake, reported as the missing name it really is.
    #[test]
    fn container_phrase_as_the_whole_name_is_a_name_error() {
        let errs = parse_err("make a list of 1, 2, 3\n", "E0208");
        let d = errs.iter().find(|e| e.code == "E0208").unwrap();
        let fix = d.fix.as_deref().unwrap_or_default();
        assert!(
            fix.contains("make stuff equal to a list of 1, 2, 3"),
            "the fix must show the line in its Lagom shape, got: {fix}"
        );
    }

    /// A name that merely starts with a container word is not a phrase: `make list of` aside, `make list equal to 5` is an ordinary binding and must keep working.
    #[test]
    fn container_word_as_a_plain_name_still_binds() {
        let p = parse_ok("make list equal to 5\n");
        match first_stmt(&p) {
            Stmt::Make { name, .. } => assert_eq!(name.words, vec!["list".to_string()]),
            other => panic!("{other:?}"),
        }
    }

    /// Boolean arguments need parentheses: `say flag and other` parses as the boolean `and` (the call consumed only `flag`); inside a call, a bare `or` after `and`-args is the E0209 spelling.
    #[test]
    fn boolean_and_in_call_greedy_at_parser_level() {
        // `say ready and other` lexes as WordRun("say ready"), Kw(And), WordRun("other"): at parse level the andexpr ladder sees one binary `and` between two names; splitting `say ready` into callee+arg is sema's 7.0.3 greedy job (the frozen division of labor).
        let (p, errs) = parse("say ready and other");
        assert!(errs.is_empty());
        match single_expr(&p) {
            Expr::Binary { op: BinOp::And, .. } => {}
            other => panic!("{other:?}"),
        }
    }

    // comparison words (7.3)

    #[test]
    fn comparisons_all_forms() {
        for src in [
            "make a equal to x is equal to y",
            "make b equal to x is not equal to y",
            "make c equal to x is greater than y",
            "make d equal to x is less than y",
            "make e equal to x is at least y",
            "make f equal to x is at most y",
        ] {
            let p = parse_ok(src);
            assert!(matches!(first_stmt(&p), Stmt::Make { .. }), "{src}");
        }
    }

    #[test]
    fn option_comparisons() {
        parse_ok("make found equal to first of scores is nothing");
        parse_ok("make got equal to top score is something");
    }

    // arithmetic ladder incl. word operators (7.3)

    #[test]
    fn arithmetic_word_and_symbol_forms() {
        parse_ok("make t equal to total divided evenly by size of scores");
        parse_ok("make r equal to 10 modulo 3");
        parse_ok("make m equal to 2 times 3 plus 4");
        parse_ok("make n equal to 2 * 3 + 4");
        parse_ok("make d equal to a divided by b");
        let p = parse_ok("make neg equal to -5 plus 1");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Binary { op: BinOp::Add, .. }, .. } => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parens_override_precedence() {
        let p = parse_ok("make x equal to (2 plus 3) times 4");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Binary { op: BinOp::Mul, left, .. }, .. } => {
                assert!(matches!(left.as_ref(), Expr::Group { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    // collections (7.6)

    #[test]
    fn list_literal() {
        let p = parse_ok("make things equal to a list of 1, 2, 3");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::ListLit { elements, .. }, .. } => {
                assert_eq!(elements.len(), 3);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn map_literal_keys_are_primaries() {
        let p = parse_ok("make ages equal to a map from \"ana\" to 11, \"bo\" to 12");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::MapLit { entries, .. }, .. } => {
                assert_eq!(entries.len(), 2);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pair_literal() {
        let p = parse_ok("make pt equal to a pair of 3 and 4");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::PairLit { .. }, .. } => {}
            other => panic!("{other:?}"),
        }
    }

    // control flow: if (7.4)

    #[test]
    fn if_otherwise_if_otherwise() {
        let src = "\
if score is at least 90
    say \"A\"
otherwise if score is at least 80
    say \"B\"
otherwise
    say \"Keep trying\"
";
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::If { branches, otherwise, .. } => {
                assert_eq!(branches.len(), 2);
                assert!(otherwise.is_some());
            }
            other => panic!("{other:?}"),
        }
    }

    // all three loop forms (7.5)

    #[test]
    fn repeat_count_times_using() {
        let src = "repeat 10 times using i\n    say i\n";
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::Repeat(Repeat::Count { times: (10, _), binding: Some(b), .. }) => {
                assert_eq!(b.display(), "i");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn repeat_while() {
        let src = "repeat while lives is greater than 0\n    increase lives by -1\n";
        parse_ok(src);
    }

    #[test]
    fn repeat_for_each_and_index_form() {
        let src = "repeat for each score in scores\n    say score\n";
        parse_ok(src);
        let src = "repeat for each word, position in words\n    say position\n";
        parse_ok(src);
    }

    #[test]
    fn stop_and_next() {
        let src = "repeat 10 times\n    if i is equal to 3\n        next\n    if i is greater than 8\n        stop\n";
        parse_ok(src);
        // and `times` still multiplies in expression position (7.3)
        parse_ok("make area equal to width times height");
    }

    // functions (7.8)

    #[test]
    fn function_takes_returns_body() {
        let src = "\
function calculate average
    takes a list of numbers called scores
    returns a number
    make total equal to 0
    repeat for each score in scores
        increase total by score
    gives back total divided evenly by size of scores
";
        let p = parse_ok(src);
        match p.items.first().unwrap() {
            AstItem::Function(f) => {
                assert_eq!(f.name.display(), "calculate average");
                assert_eq!(f.params.len(), 1);
                assert_eq!(f.params[0].name.display(), "scores");
                assert!(matches!(f.params[0].ty, TypeExpr::List(_)));
                assert!(f.returns.is_some());
                assert!(!f.can_fail);
            }
            other => panic!("{other:?}"),
        }
    }

    /// 7.8: the beginner's signature: `takes number of correct answers` (type word, filler `of`, name `correct answers`).
    #[test]
    fn takes_filler_of_form() {
        let src = "\
function calculate score
    takes number of correct answers
    takes number of total questions
    returns a number
    gives back correct answers divided by total questions
";
        let p = parse_ok(src);
        match p.items.first().unwrap() {
            AstItem::Function(f) => {
                assert_eq!(f.params[0].name.display(), "correct answers");
                assert!(matches!(f.params[0].ty, TypeExpr::Number));
                assert_eq!(f.params[1].name.display(), "total questions");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn function_can_fail_and_greet() {
        let src = "\
function greet
    takes text called name
    say \"Hello, {name}!\"
";
        let p = parse_ok(src);
        match p.items.first().unwrap() {
            AstItem::Function(f) => {
                assert_eq!(f.name.display(), "greet");
                assert_eq!(f.params[0].name.display(), "name");
                assert!(matches!(f.params[0].ty, TypeExpr::Text));
            }
            other => panic!("{other:?}"),
        }
        let src = "\
function load config
    can fail
    gives back nothing
";
        let _ = parse_ok(src);
        let src3 = "function risky\n    can fail\n    say \"x\"\n";
        let p = parse_ok(src3);
        match p.items.first().unwrap() {
            AstItem::Function(f) => assert!(f.can_fail),
            other => panic!("{other:?}"),
        }
    }

    // structs (7.11)

    #[test]
    fn structure_and_construction() {
        let src = "\
structure player
    has name of type text
    has score of type number

make p equal to a player with name \"bo\" and score 0
say name of p
increase score of p by 10
";
        let p = parse_ok(src);
        match p.items.first().unwrap() {
            AstItem::Structure(s) => {
                assert_eq!(s.name.display(), "player");
                assert_eq!(s.fields.len(), 2);
                assert_eq!(s.fields[0].name.display(), "name");
                assert!(matches!(s.fields[0].ty, TypeExpr::Text));
                assert!(matches!(s.fields[1].ty, TypeExpr::Number));
            }
            other => panic!("{other:?}"),
        }
    }

    // modules (7.13)

    #[test]
    fn use_decl_forms() {
        let p = parse_ok("use math for square root, floor");
        match p.items.first().unwrap() {
            AstItem::Use(u) => {
                assert_eq!(u.module.display(), "math");
                assert_eq!(u.imports.as_ref().unwrap().len(), 2);
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("use drawing");
        match p.items.first().unwrap() {
            AstItem::Use(u) => assert!(u.imports.is_none()),
            other => panic!("{other:?}"),
        }
    }

    // attempt & tails (13.1, R-20.1)

    #[test]
    fn attempt_if_it_fails_otherwise() {
        // 13.1's exact form: the tail is on the same line as the attempt.
        let src = "\
attempt divide 10 and 0 if it fails then
    say problem
otherwise
    say result
";
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::Attempt { tail: Some(AttemptTail::IfItFails { then_block, otherwise }), .. } => {
                assert_eq!(then_block.stmts.len(), 1);
                assert!(otherwise.is_some());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn attempt_as_binding() {
        // 13.1's `as` form, on one line: `attempt load config as problem`.
        let src = "\
attempt load config as problem
    say \"failed: {problem}\"
";
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::Attempt { tail: Some(AttemptTail::As { name, .. }), .. } => {
                assert_eq!(name.display(), "problem");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn attempt_propagate_phrase_token() {
        let p = parse_ok("attempt divide 10 and 0 and pass the problem on");
        match first_stmt(&p) {
            Stmt::Attempt { tail: Some(AttemptTail::Propagate), .. } => {}
            other => panic!("{other:?}"),
        }
    }

    /// Expression-position attempt has no tail (7.15): `(attempt divide 10 and 0) plus 1` must parse, with the attempt as the left operand.
    #[test]
    fn attempt_as_expression_no_tail() {
        let p = parse_ok("make x equal to (attempt divide 10 and 0) plus 1");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Binary { op: BinOp::Add, left, .. }, .. } => {
                assert!(matches!(left.as_ref(), Expr::Group { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    // tests & check that (5.1)

    #[test]
    fn test_block_with_check_that() {
        let src = "\
test \"adds numbers\"
    make sum equal to 2 plus 2
    check that sum is equal to 4
";
        let p = parse_ok(src);
        match p.items.first().unwrap() {
            AstItem::Test(t) => {
                assert_eq!(t.name, "adds numbers");
                assert_eq!(t.body.stmts.len(), 2);
                assert!(matches!(t.body.stmts[1], Stmt::CheckThat { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    // docs comments & text features (7.7)

    #[test]
    fn doc_comment_attaches_as_item() {
        // Doc comments are skipped as trivia at M0 (attachment is a later pass).
        let (p, errs) = parse("## Greets one person by name.\nfunction greet\n    takes text called name\n    say \"hi\"\n");
        assert!(errs.is_empty());
        assert_eq!(p.items.len(), 1); // the function (the doc line is trivia)
        let _ = &p;
    }

    #[test]
    fn multiline_string_in_make() {
        // G-5: an open string literal continues on the next line regardless of indentation (lexer rule); the parser just sees the joined text.
        let src = "make poem equal to \"line one\nline two\"\nsay poem\n";
        parse_ok(src);
    }

    // conversion calls (D-39, docs/13 S-7)

    #[test]
    fn number_from_text_call() {
        let src = "make guess equal to number from answer";
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Call(c), .. } => {
                assert_eq!(c.callee.display(), "number");
                assert_eq!(c.preps.len(), 1);
                assert_eq!(c.preps[0].0, Prep::From);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn random_from_to_call() {
        let p = parse_ok("make roll equal to random from 1 to 6");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Call(c), .. } => {
                assert_eq!(c.callee.display(), "random");
                assert_eq!(c.preps.len(), 2);
                assert_eq!(c.preps[0].0, Prep::From);
                assert_eq!(c.preps[1].0, Prep::To);
            }
            other => panic!("{other:?}"),
        }
    }

    // error recovery & diagnostics for every major production

    #[test]
    fn missing_equal_to_in_make_is_diagnostic_not_panic() {
        let errs = parse_err("make score 10", "E0201");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn set_needs_a_name() {
        let _ = parse_err("set to 5", "E0208");
    }

    #[test]
    fn if_without_body_is_diagnostic() {
        let errs = parse_err("if x is greater than 3\nsay \"a\"", "E0202");
        assert!(!errs.is_empty());
    }

    #[test]
    fn bad_repeat_form_is_teaching_diagnostic() {
        let errs = parse_err("repeat sometimes\n    say 1", "E0204");
        assert!(errs[0].fix.is_some() || errs[0].message.contains("repeat"));
    }

    #[test]
    fn unterminated_interp_is_diagnostic() {
        let _ = parse_err("say \"oops {name\"", "E0206");
    }

    #[test]
    fn structure_without_indent_is_diagnostic() {
        let errs = parse_err("structure player\nsay 1", "E0202");
        assert!(!errs.is_empty());
    }

    #[test]
    fn field_without_has_is_diagnostic() {
        let src = "structure player\n    name of type text\n";
        let _ = parse_err(src, "E0201");
    }

    #[test]
    fn takes_needs_a_type() {
        // `takes called x` has no type; smallest derivable shape gets a diagnostic, not a panic.
        // (E0208: the type position needs a name if a usertype was meant.)
        let src = "function f\n    takes called x\n    say 1\n";
        let _ = parse_err(src, "E0208");
    }

    #[test]
    fn function_without_body_is_diagnostic() {
        let errs = parse_err("function greet\ntakes text called name\nsay 1", "E0202");
        assert!(!errs.is_empty());
    }

    #[test]
    fn test_needs_quoted_name() {
        let _ = parse_err("test adds\n    check that 1 is equal to 1", "E0201");
    }

    #[test]
    fn recovery_keeps_parsing_following_items() {
        // One bad line must not hide the good statement after it.
        let (p, errs) = parse("make bad ==== 3\nmake good equal to 5\n");
        assert!(!errs.is_empty());
        assert!(
            p.items.iter().any(|i| matches!(i, AstItem::Stmt(Stmt::Make { name, .. }) if name.display() == "good")),
            "the good statement after the bad one must still parse"
        );
    }

    #[test]
    fn spans_are_nonzero_and_cover_the_make_line() {
        let src = "make score equal to 10\n";
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::Make { span, value, .. } => {
                let f = SourceFile::new("t", src);
                let (l1, _) = f.line_col(span.start);
                let (l2, _) = f.line_col(span.end.min(src.len() - 1));
                assert_eq!((l1, l2), (1, 1), "span must stay on the make line");
                assert!(matches!(value, Expr::Int { .. }));
            }
            other => panic!("{other:?}"),
        }
    }
}

// Additional mutation-sensitive parser coverage.
// Every test asserts exact AST shapes, spans, or diagnostic codes so a small
// logic change in the parser (a flipped comparison, branch, or operator) fails.

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use lagom_diagnostics::SourceFile;

    fn parse_ok(src: &str) -> Program {
        let (p, errs) = parse(src);
        assert!(
            errs.is_empty(),
            "expected no diagnostics for:\n{src}\ngot: {:?}",
            errs.iter().map(|e| e.code).collect::<Vec<_>>()
        );
        p
    }

    fn parse_err(src: &str, code: &str) -> Vec<Diagnostic> {
        let (_, errs) = parse(src);
        assert!(
            errs.iter().any(|e| e.code == code),
            "expected {code} for:\n{src}\ngot: {:?}",
            errs.iter().map(|e| e.code).collect::<Vec<_>>()
        );
        errs
    }

    fn stmt_items(p: &Program) -> Vec<&Stmt> {
        p.items
            .iter()
            .filter_map(|i| match i {
                AstItem::Stmt(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    fn first_stmt(p: &Program) -> &Stmt {
        match p.items.first().expect("expected at least one item") {
            AstItem::Stmt(s) => s,
            other => panic!("expected a statement, got {other:?}"),
        }
    }

    fn first_function(p: &Program) -> &FunctionDecl {
        p.items
            .iter()
            .find_map(|i| match i {
                AstItem::Function(f) => Some(f),
                _ => None,
            })
            .expect("expected a function")
    }

    fn first_class(p: &Program) -> &ClassDecl {
        p.items
            .iter()
            .find_map(|i| match i {
                AstItem::Class(c) => Some(c),
                _ => None,
            })
            .expect("expected a class")
    }

    fn value_expr(inner: &str) -> Expr {
        let src = format!("make x equal to {inner}\n");
        let p = parse_ok(&src);
        match first_stmt(&p) {
            Stmt::Make { value, .. } => value.clone(),
            other => panic!("expected make, got {other:?}"),
        }
    }

    fn binary(e: &Expr) -> (BinOp, &Expr, &Expr) {
        match e {
            Expr::Binary { op, left, right, .. } => (*op, left, right),
            other => panic!("expected a binary expression, got {other:?}"),
        }
    }

    fn int_of(e: &Expr) -> i64 {
        match e {
            Expr::Int { value, .. } => *value,
            other => panic!("expected an int, got {other:?}"),
        }
    }

    fn name_of(e: &Expr) -> String {
        match e {
            Expr::Name { name, .. } => name.display(),
            other => panic!("expected a name, got {other:?}"),
        }
    }

    fn call_of(e: &Expr) -> &CallExpr {
        match e {
            Expr::Call(c) => c,
            other => panic!("expected a call, got {other:?}"),
        }
    }

    // Declarations and types

    #[test]
    fn cover_empty_and_comment_only_programs() {
        for src in ["", "   \n\n", "# just a comment\n", "## doc only\n", "\n# one\n\n# two\n"] {
            let (p, errs) = parse(src);
            assert!(errs.is_empty(), "{src:?}: {errs:?}");
            assert!(p.items.is_empty(), "{src:?}: {:?}", p.items);
        }
    }

    #[test]
    fn cover_type_alias_all_forms() {
        let src = "\
a type called score is a number
a type called maybe score is a score or nothing
a type called scores is a list of score
a type called lookup is a map from text to score
a type called entry is a pair of text and score
";
        let p = parse_ok(src);
        assert_eq!(p.items.len(), 5, "one item per alias");
        let aliases: Vec<&ast::TypeAliasDecl> = p
            .items
            .iter()
            .map(|i| match i {
                AstItem::TypeAlias(a) => a,
                other => panic!("expected alias, got {other:?}"),
            })
            .collect();
        assert_eq!(aliases[0].name.display(), "score");
        assert_eq!(aliases[0].ty, TypeExpr::Number);
        assert_eq!(aliases[1].name.display(), "maybe score");
        assert!(
            matches!(&aliases[1].ty, TypeExpr::OptionT(inner) if matches!(inner.as_ref(), TypeExpr::User(n) if n.display() == "score")),
            "{:?}", aliases[1].ty
        );
        assert!(matches!(&aliases[2].ty, TypeExpr::List(inner) if matches!(inner.as_ref(), TypeExpr::User(n) if n.display() == "score")));
        assert!(matches!(&aliases[3].ty, TypeExpr::Map(k, v) if matches!(k.as_ref(), TypeExpr::Text) && matches!(v.as_ref(), TypeExpr::User(n) if n.display() == "score")));
        assert!(matches!(&aliases[4].ty, TypeExpr::Pair(a, b) if matches!(a.as_ref(), TypeExpr::Text) && matches!(b.as_ref(), TypeExpr::User(n) if n.display() == "score")));
    }

    #[test]
    fn cover_type_alias_error_paths() {
        parse_err("a type called score is a\n", "E0208");
        parse_err("a type is a number\n", "E0201");
        parse_err("a type called score number\n", "E0201");
        parse_err("a type\n", "E0201");
    }

    #[test]
    fn cover_type_params_and_constraints() {
        let src = "\
function generic
    takes anything called any
    takes some type called some
    takes anything that does iterable called items
    returns some type?
    gives back items
";
        let p = parse_ok(src);
        let f = first_function(&p);
        assert_eq!(f.params.len(), 3);
        assert!(matches!(f.params[0].ty, TypeExpr::TypeParam { iface: None }));
        assert!(matches!(f.params[1].ty, TypeExpr::TypeParam { iface: None }));
        assert!(
            matches!(&f.params[2].ty, TypeExpr::TypeParam { iface: Some((i, _)) } if i == "iterable"),
            "{:?}", f.params[2].ty
        );
        assert!(matches!(&f.returns, Some(TypeExpr::OptionT(inner)) if matches!(inner.as_ref(), TypeExpr::TypeParam { iface: None })));
        assert_eq!(f.params[2].name.display(), "items");
        parse_err("function bad\n    takes anything that is called x\n    say 1\n", "E0201");
    }

    #[test]
    fn cover_option_type_suffixes() {
        let src = "\
function options
    takes text? called a
    takes a text or nothing called b
    takes shape? called c
    takes some type? called d
    takes anything? called e
    returns text?
    gives back a
";
        let p = parse_ok(src);
        let f = first_function(&p);
        assert_eq!(f.params.len(), 5);
        assert!(matches!(f.params[0].ty, TypeExpr::OptionT(ref i) if matches!(i.as_ref(), TypeExpr::Text)));
        assert!(matches!(f.params[1].ty, TypeExpr::OptionT(ref i) if matches!(i.as_ref(), TypeExpr::Text)));
        assert!(matches!(&f.params[2].ty, TypeExpr::OptionT(i) if matches!(i.as_ref(), TypeExpr::User(n) if n.display() == "shape")));
        assert!(matches!(f.params[3].ty, TypeExpr::OptionT(ref i) if matches!(i.as_ref(), TypeExpr::TypeParam { iface: None })));
        assert!(matches!(f.params[4].ty, TypeExpr::OptionT(ref i) if matches!(i.as_ref(), TypeExpr::TypeParam { iface: None })));
        assert!(matches!(f.returns, Some(TypeExpr::OptionT(ref i)) if matches!(i.as_ref(), TypeExpr::Text)));
    }

    #[test]
    fn cover_function_params_returns_capabilities_and_modes() {
        let src = "\
function transfer
    takes an owned buffer called input
    takes a borrowed text called label
    takes a list of number called xs
    takes a map from text to number called ages
    takes a pair of number and text called row
    takes a channel of text called ch
    takes C number called n
    takes a C decimal called d
    takes a C string called s
    returns a boolean
    can fail
    gives back true
";
        let p = parse_ok(src);
        let f = first_function(&p);
        assert_eq!(f.name.display(), "transfer");
        assert_eq!(f.params.len(), 9);
        assert_eq!(f.params[0].mode, ParamMode::Owned);
        assert_eq!(f.params[1].mode, ParamMode::Borrowed);
        for i in 2..9 {
            assert_eq!(f.params[i].mode, ParamMode::None, "param {i}");
        }
        assert!(matches!(f.params[0].ty, TypeExpr::User(_)));
        assert!(matches!(f.params[1].ty, TypeExpr::Text));
        assert!(matches!(f.params[2].ty, TypeExpr::List(_)));
        assert!(matches!(f.params[3].ty, TypeExpr::Map(_, _)));
        assert!(matches!(f.params[4].ty, TypeExpr::Pair(_, _)));
        assert!(matches!(f.params[5].ty, TypeExpr::Channel(_)));
        assert!(matches!(f.params[6].ty, TypeExpr::CNumber));
        assert!(matches!(f.params[7].ty, TypeExpr::CDecimal));
        assert!(matches!(f.params[8].ty, TypeExpr::CString));
        assert!(matches!(f.returns, Some(TypeExpr::Boolean)));
        assert!(f.can_fail);
        assert!(!f.exported);
        assert_eq!(f.body.stmts.len(), 1);
        assert!(matches!(&f.body.stmts[0], Stmt::GiveBack { value, .. } if matches!(value, Expr::Bool { value: true, .. })));
    }

    #[test]
    fn cover_export_function_marked() {
        let src = "\
export function lagom add
    takes C number called a
    takes C number called b
    returns C number
    gives back a plus b
";
        let p = parse_ok(src);
        let f = first_function(&p);
        assert!(f.exported);
        assert_eq!(f.name.display(), "lagom add");
        assert_eq!(f.params.len(), 2);
        assert!(f.params.iter().all(|p| matches!(p.ty, TypeExpr::CNumber)));
        assert!(matches!(f.returns, Some(TypeExpr::CNumber)));
        assert_eq!(f.span.start, src.find("export").unwrap());
    }

    #[test]
    fn cover_export_refusals() {
        let p = parse_err("export structure point\n    has x of type number\n", "E0201");
        let _ = p;
        let errs = parse_err("export make x equal to 1\n", "E0201");
        assert!(errs[0].message.contains("export"), "{}", errs[0].message);
        let q = parse("export structure point\n    has x of type number\n").0;
        assert!(
            q.items.iter().any(|i| matches!(i, AstItem::Structure(s) if s.name.display() == "point")),
            "the structure still parses after the refusal"
        );
    }

    #[test]
    fn cover_structure_fields_and_errors() {
        let src = "\
structure record
    has name of type text
    has score of type number
    has tags of type a list of text
    has lookup of type a map from text to number
    has pair of type a pair of number and text
";
        let p = parse_ok(src);
        let s = p
            .items
            .iter()
            .find_map(|i| match i {
                AstItem::Structure(s) => Some(s),
                _ => None,
            })
            .expect("structure");
        assert_eq!(s.name.display(), "record");
        assert_eq!(s.fields.len(), 5);
        let names: Vec<String> = s.fields.iter().map(|f| f.name.display()).collect();
        assert_eq!(names, vec!["name", "score", "tags", "lookup", "pair"]);
        assert!(matches!(s.fields[0].ty, TypeExpr::Text));
        assert!(matches!(s.fields[1].ty, TypeExpr::Number));
        assert!(matches!(s.fields[2].ty, TypeExpr::List(_)));
        assert!(matches!(s.fields[3].ty, TypeExpr::Map(_, _)));
        assert!(matches!(s.fields[4].ty, TypeExpr::Pair(_, _)));
        assert!(s.fields.iter().all(|f| !f.shared));
        parse_err("structure p\n    has name\n", "E0201");
        parse_err("structure\n", "E0208");
        parse_err("structure p\nsay 1\n", "E0202");
        let (q, errs) = parse("structure broken\n    oops\nmake good equal to 1\n");
        assert!(errs.iter().any(|e| e.code == "E0201"), "{errs:?}");
        assert!(
            q.items.iter().any(|i| matches!(i, AstItem::Stmt(Stmt::Make { name, .. }) if name.display() == "good")),
            "recovery parses the item after a broken structure"
        );
    }

    #[test]
    fn cover_class_full_surface() {
        let src = r#"
class base
    has identifier of type number

class counter extends base does printable and serializable
    has count of type number
    has shared total of type number guarded by a lock
    can bump
        increase count of myself by 1
    can compare to
        takes number called other
        returns a boolean
        gives back (count of myself) is equal to other
    can give next
        returns a number or nothing
        gives back nothing
    construction
        takes number called start
        set count of myself to start
    before last reference disappears
        say "gone"
"#;
        let p = parse_ok(src);
        assert_eq!(p.items.len(), 2);
        let base = match &p.items[0] {
            AstItem::Class(c) => c,
            other => panic!("{other:?}"),
        };
        assert_eq!(base.name.display(), "base");
        assert_eq!(base.fields.len(), 1);
        let c = match &p.items[1] {
            AstItem::Class(c) => c,
            other => panic!("{other:?}"),
        };
        assert_eq!(c.name.display(), "counter");
        assert_eq!(c.extends.as_ref().map(|n| n.display()).as_deref(), Some("base"));
        assert_eq!(c.does.iter().map(|n| n.display()).collect::<Vec<_>>(), vec!["printable", "serializable"]);
        assert_eq!(c.fields.len(), 2);
        assert_eq!(c.fields[0].name.display(), "count");
        assert!(!c.fields[0].shared);
        assert_eq!(c.fields[1].name.display(), "total");
        assert!(c.fields[1].shared);
        assert!(matches!(c.fields[1].ty, TypeExpr::Number));
        assert_eq!(c.methods.len(), 3);
        assert_eq!(c.methods[0].0.display(), "bump");
        assert_eq!(c.methods[0].1.name.display(), "method counter bump");
        assert_eq!(c.methods[0].1.params.len(), 1);
        assert_eq!(c.methods[0].1.params[0].name.display(), "myself");
        assert!(matches!(&c.methods[0].1.params[0].ty, TypeExpr::User(n) if n.display() == "counter"));
        assert_eq!(c.methods[1].0.display(), "compare to");
        assert_eq!(c.methods[1].1.name.display(), "method counter compare to");
        assert_eq!(c.methods[1].1.params.len(), 2);
        assert_eq!(c.methods[1].1.params[1].name.display(), "other");
        assert!(matches!(c.methods[1].1.returns, Some(TypeExpr::Boolean)));
        assert_eq!(c.methods[2].0.display(), "give next");
        assert!(matches!(&c.methods[2].1.returns, Some(TypeExpr::OptionT(inner)) if matches!(inner.as_ref(), TypeExpr::Number)));
        assert_eq!(c.constructions.len(), 1);
        let ctor = &c.constructions[0];
        assert_eq!(ctor.name.display(), "construction counter");
        assert_eq!(ctor.params.len(), 2);
        assert_eq!(ctor.params[0].name.display(), "myself");
        assert_eq!(ctor.params[1].name.display(), "start");
        assert!(!ctor.can_fail);
        assert!(matches!(&ctor.returns, Some(TypeExpr::User(n)) if n.display() == "counter"));
        assert_eq!(ctor.body.stmts.len(), 2, "field set plus implicit return");
        assert!(matches!(&ctor.body.stmts[0], Stmt::Set { .. }));
        match &ctor.body.stmts[1] {
            Stmt::GiveBack { value, .. } => assert_eq!(name_of(value), "myself"),
            other => panic!("{other:?}"),
        }
        let deinit = c.deinit.as_ref().expect("finalizer");
        assert_eq!(deinit.name.display(), "deinit counter");
        assert_eq!(deinit.params.len(), 1);
        assert_eq!(deinit.params[0].name.display(), "myself");
        assert!(deinit.returns.is_none());
        assert_eq!(deinit.body.stmts.len(), 1);
    }

    #[test]
    fn cover_class_header_does_list_and_comma() {
        let p = parse_ok("class multi does first, second, third\n    has x of type number\n");
        let c = first_class(&p);
        assert!(c.extends.is_none());
        assert_eq!(c.does.iter().map(|n| n.display()).collect::<Vec<_>>(), vec!["first", "second", "third"]);
    }

    #[test]
    fn cover_class_shared_field_guard_errors() {
        parse_err("class t\n    has shared count of type number\n", "E0403");
        parse_err("class t\n    has count of type number guarded by a lock\n", "E0403");
        parse_err("class t\n    has shared count of type number guarded by a mutex\n", "E0403");
        let p = parse_ok("class t\n    has shared count of type number guarded by a lock\n    can add\n        increase count of myself by 1\n");
        let c = first_class(&p);
        assert!(c.fields[0].shared);
        assert_eq!(c.methods.len(), 1);
    }

    #[test]
    fn cover_class_duplicate_deinit_is_error() {
        parse_err(
            "class thing\n    before last reference disappears\n        say 1\n    before last reference disappears\n        say 2\nsay 1\n",
            "E0376",
        );
    }

    #[test]
    fn cover_class_body_errors() {
        parse_err("class c\n    say 1\n", "E0201");
        parse_err("class c\n", "E0202");
        parse_err("class c\n    can\n        say 1\n", "E0208");
        parse_err("class c\n    construction\n", "E0202");
        parse_err("class c\n    before last reference disappears\n", "E0202");
    }

    #[test]
    fn cover_interface_requirements_and_defaults() {
        let src = r#"
interface drawable
    can draw
    can label
        returns text
        gives back "x"
    can compare to
"#;
        let p = parse_ok(src);
        let i = p
            .items
            .iter()
            .find_map(|item| match item {
                AstItem::Interface(i) => Some(i),
                _ => None,
            })
            .expect("interface");
        assert_eq!(i.name.display(), "drawable");
        assert_eq!(i.methods.len(), 3);
        assert_eq!(i.methods[0].0.display(), "draw");
        assert!(i.methods[0].1.is_none());
        assert_eq!(i.methods[1].0.display(), "label");
        let default = i.methods[1].1.as_ref().expect("default implementation");
        assert_eq!(default.name.display(), "method drawable label");
        assert_eq!(default.params.len(), 1);
        assert_eq!(default.params[0].name.display(), "myself");
        assert!(matches!(&default.params[0].ty, TypeExpr::User(n) if n.display() == "drawable"));
        assert!(matches!(default.returns, Some(TypeExpr::Text)));
        assert_eq!(default.body.stmts.len(), 1);
        assert!(!default.can_fail);
        assert_eq!(i.methods[2].0.display(), "compare to");
        assert!(i.methods[2].1.is_none());
    }

    #[test]
    fn cover_interface_errors() {
        parse_err("interface drawable\nsay 1\n", "E0202");
        parse_err("interface i\n    has x of type number\n", "E0201");
        parse_err("interface i\n    can\n", "E0208");
        parse_err("interface i\n", "E0202");
    }

    #[test]
    fn cover_kind_variants_and_errors() {
        let src = "\
kind shape
    is a blank
    is a circle with radius of type number and color of type text
    is a labelled shape with label of type text
";
        let p = parse_ok(src);
        let k = p
            .items
            .iter()
            .find_map(|i| match i {
                AstItem::Kind(k) => Some(k),
                _ => None,
            })
            .expect("kind");
        assert_eq!(k.name.display(), "shape");
        assert_eq!(k.variants.len(), 3);
        assert_eq!(k.variants[0].name.display(), "blank");
        assert!(k.variants[0].fields.is_empty());
        assert_eq!(k.variants[1].name.display(), "circle");
        assert_eq!(k.variants[1].fields.len(), 2);
        assert_eq!(k.variants[1].fields[0].0.display(), "radius");
        assert!(matches!(k.variants[1].fields[0].1, TypeExpr::Number));
        assert_eq!(k.variants[1].fields[1].0.display(), "color");
        assert!(matches!(k.variants[1].fields[1].1, TypeExpr::Text));
        assert_eq!(k.variants[2].name.display(), "labelled shape");
        assert_eq!(k.variants[2].fields.len(), 1);
        parse_err("kind shape\nsay 1\n", "E0202");
        parse_err("kind shape\n    say 1\n", "E0201");
        parse_err("kind shape\n    is a circle with radius\n", "E0201");
    }

    #[test]
    fn cover_test_decl_body_and_errors() {
        let src = r#"
test "arithmetic"
    make total equal to 2 plus 2
    check that total is equal to 4
"#;
        let p = parse_ok(src);
        let t = p
            .items
            .iter()
            .find_map(|i| match i {
                AstItem::Test(t) => Some(t),
                _ => None,
            })
            .expect("test");
        assert_eq!(t.name, "arithmetic");
        assert_eq!(t.body.stmts.len(), 2);
        assert!(matches!(t.body.stmts[0], Stmt::Make { .. }));
        assert!(matches!(t.body.stmts[1], Stmt::CheckThat { .. }));
        parse_err("test \"x\"\n", "E0202");
    }

    #[test]
    fn cover_use_decl_imports_and_errors() {
        let p = parse_ok("use math for square root, floor, pi\n");
        match &p.items[0] {
            AstItem::Use(u) => {
                assert_eq!(u.module.display(), "math");
                let names: Vec<String> = u.imports.as_ref().unwrap().iter().map(|n| n.display()).collect();
                assert_eq!(names, vec!["square root", "floor", "pi"]);
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("use files\n");
        match &p.items[0] {
            AstItem::Use(u) => {
                assert_eq!(u.module.display(), "files");
                assert!(u.imports.is_none());
            }
            other => panic!("{other:?}"),
        }
        parse_err("use\n", "E0208");
        parse_err("use math for\n", "E0208");
        parse_err("use math for floor,\n", "E0208");
    }

    #[test]
    fn cover_c_library_decl_functions() {
        let src = r#"
from the C library "libsqlite3"
    function sqlite version
        is called "sqlite3_libversion_number"
        returns a C number

    function sqlite complete
        is called "sqlite3_complete"
        takes a C string called statement
        returns a C number
"#;
        let p = parse_ok(src);
        let c = p
            .items
            .iter()
            .find_map(|i| match i {
                AstItem::CLibrary(c) => Some(c),
                _ => None,
            })
            .expect("C library");
        assert_eq!(c.library, "libsqlite3");
        assert_eq!(c.functions.len(), 2);
        let f0 = &c.functions[0];
        assert_eq!(f0.name.display(), "sqlite version");
        assert_eq!(f0.symbol.as_deref(), Some("sqlite3_libversion_number"));
        assert!(f0.params.is_empty());
        assert!(matches!(f0.returns, TypeExpr::CNumber));
        let f1 = &c.functions[1];
        assert_eq!(f1.name.display(), "sqlite complete");
        assert_eq!(f1.symbol.as_deref(), Some("sqlite3_complete"));
        assert_eq!(f1.params.len(), 1);
        assert_eq!(f1.params[0].name.display(), "statement");
        assert!(matches!(f1.params[0].ty, TypeExpr::CString));
        assert!(matches!(f1.returns, TypeExpr::CNumber));
    }

    #[test]
    fn cover_c_library_error_paths() {
        parse_err("from library \"libc\"\n    function x\n        returns a C number\n", "E0201");
        parse_err("from the C library libc\n", "E0201");
        parse_err("from the C library\n", "E0201");
        parse_err("from the C library \"libc\"\nfunction x\n    returns a C number\n", "E0202");
        parse_err("from the C library \"libc\"\n    function puts\n        takes a C string called s\n", "E0201");
        parse_err("from the C library \"libc\"\n    function 5\n        returns a C number\n", "E0201");
        parse_err(
            "from the C library \"libc\"\n    function puts\n        say 1\n        returns a C number\n",
            "E0201",
        );
    }

    #[test]
    fn cover_comptime_decl() {
        let src = r#"

at compile time
    function triple
        takes a number called n
        returns a number
        gives back n * 3

    make limit equal to triple 14
    make table equal to a list of 1, 2, 3
"#;
        let p = parse_ok(src);
        let c = p
            .items
            .iter()
            .find_map(|i| match i {
                AstItem::Comptime(c) => Some(c),
                _ => None,
            })
            .expect("comptime region");
        assert_eq!(c.functions.len(), 1);
        assert_eq!(c.functions[0].name.display(), "triple");
        assert_eq!(c.body.len(), 2);
        assert!(matches!(c.body[0], Stmt::Make { .. }));
        assert!(matches!(c.body[1], Stmt::Make { .. }));
        parse_err("at compile time\nsay 1\n", "E0202");
    }

    #[test]
    fn cover_start_task_and_wait_for_all() {
        let src = r#"
start a task
    say "one"
start a task keep going
    say "two"
wait for all tasks
"#;
        let p = parse_ok(src);
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 3);
        match stmts[0] {
            Stmt::StartTask { body, keep_going, .. } => {
                assert!(!keep_going);
                assert_eq!(body.stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        match stmts[1] {
            Stmt::StartTask { body, keep_going, .. } => {
                assert!(keep_going);
                assert_eq!(body.stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(stmts[2], Stmt::WaitForAllTasks { .. }));
    }

    #[test]
    fn cover_unsafe_reason_forms() {
        let p = parse_ok("unsafe because \"need raw access\"\n    say \"x\"\n");
        match first_stmt(&p) {
            Stmt::Unsafe { because, body, .. } => {
                assert_eq!(because.as_deref(), Some("need raw access"));
                assert_eq!(body.stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("unsafe because raw memory access\n    say \"x\"\n");
        match first_stmt(&p) {
            Stmt::Unsafe { because, .. } => assert_eq!(because.as_deref(), Some("raw memory access")),
            other => panic!("{other:?}"),
        }
        let p = parse_ok("unsafe\n    say \"x\"\n");
        match first_stmt(&p) {
            Stmt::Unsafe { because, .. } => assert!(because.is_none()),
            other => panic!("{other:?}"),
        }
        parse_err("unsafe because\n    say \"x\"\n", "E0400");
    }

    #[test]
    fn cover_within_owning_and_arena_refusal() {
        let p = parse_ok("within owning\n    say \"x\"\n");
        match first_stmt(&p) {
            Stmt::Within { body, .. } => assert_eq!(body.stmts.len(), 1),
            other => panic!("{other:?}"),
        }
        parse_err("within arena\n    say \"x\"\n", "E0407");
        parse_err("within\n    say \"x\"\n", "E0407");
    }

    #[test]
    fn cover_make_annotation_variants() {
        let p = parse_ok("make x equal to 10 of type number\n");
        match first_stmt(&p) {
            Stmt::Make { mutable, name, annotation, .. } => {
                assert!(!mutable);
                assert_eq!(name.display(), "x");
                assert!(matches!(annotation, Some(TypeExpr::Number)));
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("make changing xs equal to a list of 1 of type a list of number\n");
        match first_stmt(&p) {
            Stmt::Make { mutable, name, value, annotation, .. } => {
                assert!(mutable);
                assert_eq!(name.display(), "xs");
                assert!(matches!(value, Expr::ListLit { .. }));
                assert!(matches!(&annotation, Some(TypeExpr::List(inner)) if matches!(inner.as_ref(), TypeExpr::Number)));
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("make flag equal to true of type boolean\n");
        match first_stmt(&p) {
            Stmt::Make { annotation, .. } => assert!(matches!(annotation, Some(TypeExpr::Boolean))),
            other => panic!("{other:?}"),
        }
        let p = parse_ok("make plain equal to 1\n");
        match first_stmt(&p) {
            Stmt::Make { annotation, .. } => assert!(annotation.is_none()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_set_and_change_targets() {
        let src = r#"
set things at 2 to "x"
set score of p to 5
set grid at 0 at 1 to 9
set board at 0 of cell to 3
increase score of p by 10
decrease lives by 2
increase things at i by 1
"#;
        let p = parse_ok(src);
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 7);
        match stmts[0] {
            Stmt::Set { target, value, .. } => {
                assert_eq!(target.base.display(), "things");
                assert_eq!(target.accessors.len(), 1);
                assert!(matches!(&target.accessors[0], ast::Accessor::At { index, .. } if int_of(index) == 2));
                assert!(matches!(value, Expr::Text { value, .. } if value == "x"));
            }
            other => panic!("{other:?}"),
        }
        match stmts[1] {
            Stmt::Set { target, .. } => {
                assert_eq!(target.base.display(), "score");
                assert!(matches!(&target.accessors[0], ast::Accessor::Of { field, .. } if field.display() == "p"));
            }
            other => panic!("{other:?}"),
        }
        match stmts[2] {
            Stmt::Set { target, .. } => {
                assert_eq!(target.accessors.len(), 2);
                assert!(matches!(&target.accessors[0], ast::Accessor::At { .. }));
                assert!(matches!(&target.accessors[1], ast::Accessor::At { .. }));
            }
            other => panic!("{other:?}"),
        }
        match stmts[3] {
            Stmt::Set { target, .. } => {
                assert_eq!(target.accessors.len(), 2);
                assert!(matches!(&target.accessors[0], ast::Accessor::At { .. }));
                assert!(matches!(&target.accessors[1], ast::Accessor::Of { field, .. } if field.display() == "cell"));
            }
            other => panic!("{other:?}"),
        }
        match stmts[4] {
            Stmt::Change { decrease, target, value, .. } => {
                assert!(!decrease);
                assert_eq!(target.base.display(), "score");
                assert!(matches!(&target.accessors[0], ast::Accessor::Of { field, .. } if field.display() == "p"));
                assert_eq!(int_of(value), 10);
            }
            other => panic!("{other:?}"),
        }
        match stmts[5] {
            Stmt::Change { decrease, target, value, .. } => {
                assert!(decrease);
                assert_eq!(target.base.display(), "lives");
                assert!(target.accessors.is_empty());
                assert_eq!(int_of(value), 2);
            }
            other => panic!("{other:?}"),
        }
        match stmts[6] {
            Stmt::Change { decrease, target, value, .. } => {
                assert!(!decrease);
                assert!(matches!(&target.accessors[0], ast::Accessor::At { index, .. } if name_of(index) == "i"));
                assert_eq!(int_of(value), 1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_if_chains() {
        let src = r#"
make n equal to 5
if n is greater than 10
    say "big"
otherwise if n is greater than 3
    say "mid"
otherwise
    say "small"
"#;
        let p = parse_ok(src);
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 2);
        match stmts[1] {
            Stmt::If { branches, otherwise, .. } => {
                assert_eq!(branches.len(), 2);
                let (op0, l0, r0) = binary(&branches[0].0);
                assert_eq!(op0, BinOp::Greater);
                assert_eq!(name_of(l0), "n");
                assert_eq!(int_of(r0), 10);
                let (op1, l1, r1) = binary(&branches[1].0);
                assert_eq!(op1, BinOp::Greater);
                assert_eq!(name_of(l1), "n");
                assert_eq!(int_of(r1), 3);
                assert_eq!(branches[0].1.stmts.len(), 1);
                assert_eq!(branches[1].1.stmts.len(), 1);
                let else_block = otherwise.as_ref().expect("otherwise");
                assert_eq!(else_block.stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("if true\n    say \"a\"\notherwise if false\n    say \"b\"\n");
        match first_stmt(&p) {
            Stmt::If { branches, otherwise, .. } => {
                assert_eq!(branches.len(), 2);
                assert!(otherwise.is_none());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_repeat_all_forms() {
        let src = r#"
repeat 3 times using i
    say i
repeat 4 times
    say "x"
repeat while n is greater than 0
    decrease n by 1
repeat for each item in items
    say item
repeat for each word, position in words
    say position
"#;
        let p = parse_ok(src);
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 5);
        match stmts[0] {
            Stmt::Repeat(Repeat::Count { times: (n, _), binding, body, .. }) => {
                assert_eq!(*n, 3);
                assert_eq!(binding.as_ref().map(|b| b.display()).as_deref(), Some("i"));
                assert_eq!(body.stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        match stmts[1] {
            Stmt::Repeat(Repeat::Count { times: (n, _), binding, .. }) => {
                assert_eq!(*n, 4);
                assert!(binding.is_none());
            }
            other => panic!("{other:?}"),
        }
        match stmts[2] {
            Stmt::Repeat(Repeat::While { cond, body, .. }) => {
                let (op, l, r) = binary(cond);
                assert_eq!(op, BinOp::Greater);
                assert_eq!(name_of(l), "n");
                assert_eq!(int_of(r), 0);
                assert_eq!(body.stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        match stmts[3] {
            Stmt::Repeat(Repeat::ForEach { item, index, iter, body, .. }) => {
                assert_eq!(item.display(), "item");
                assert!(index.is_none());
                assert_eq!(name_of(iter), "items");
                assert_eq!(body.stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        match stmts[4] {
            Stmt::Repeat(Repeat::ForEach { item, index, iter, .. }) => {
                assert_eq!(item.display(), "word");
                assert_eq!(index.as_ref().map(|i| i.display()).as_deref(), Some("position"));
                assert_eq!(name_of(iter), "words");
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("repeat 0 times\n    say \"x\"\n");
        match first_stmt(&p) {
            Stmt::Repeat(Repeat::Count { times: (n, _), .. }) => assert_eq!(*n, 0),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_stop_next_giveback_failwith() {
        let src = r#"
stop
next
gives back 1
fail with "bad"
"#;
        let p = parse_ok(src);
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 4);
        assert!(matches!(stmts[0], Stmt::Stop { .. }));
        assert!(matches!(stmts[1], Stmt::Next { .. }));
        match stmts[2] {
            Stmt::GiveBack { value, .. } => assert_eq!(int_of(value), 1),
            other => panic!("{other:?}"),
        }
        match stmts[3] {
            Stmt::FailWith { value, .. } => {
                assert!(matches!(value, Expr::Text { value, .. } if value == "bad"))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_expression_statements_and_bare_names() {
        let p = parse_ok("say \"hi\"\n");
        match first_stmt(&p) {
            Stmt::ExprStmt { expr, .. } => {
                let c = call_of(expr);
                assert_eq!(c.callee.display(), "say");
                assert!(matches!(c.first.as_ref().unwrap().expr.as_ref(), Expr::Text { value, .. } if value == "hi"));
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("score\n");
        match first_stmt(&p) {
            Stmt::ExprStmt { expr, .. } => assert_eq!(name_of(expr), "score"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_attempt_statement_tails() {
        let src = r#"
attempt divide 10 and 0
attempt divide 10 and 0 and pass the problem on
attempt divide 10 and 0 if it fails then
    say problem
attempt divide 10 and 0 if it fails then
    say problem
otherwise
    say result
attempt divide 10 and 0 as trouble
    say trouble
attempt divide 10 and 0 as trouble
    say trouble
otherwise
    say result
"#;
        let p = parse_ok(src);
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 6);
        match stmts[0] {
            Stmt::Attempt { expr, tail, .. } => {
                assert!(tail.is_none());
                let c = call_of(expr);
                assert_eq!(c.callee.display(), "divide");
                assert_eq!(int_of(c.first.as_ref().unwrap().expr.as_ref()), 10);
                assert_eq!(c.and_args.len(), 1);
                assert_eq!(int_of(c.and_args[0].expr.as_ref()), 0);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(&stmts[1], Stmt::Attempt { tail: Some(AttemptTail::Propagate), .. }));
        match stmts[2] {
            Stmt::Attempt { tail: Some(AttemptTail::IfItFails { then_block, otherwise }), .. } => {
                assert_eq!(then_block.stmts.len(), 1);
                assert!(otherwise.is_none());
            }
            other => panic!("{other:?}"),
        }
        match stmts[3] {
            Stmt::Attempt { tail: Some(AttemptTail::IfItFails { then_block, otherwise }), .. } => {
                assert_eq!(then_block.stmts.len(), 1);
                assert_eq!(otherwise.as_ref().expect("otherwise").stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        match stmts[4] {
            Stmt::Attempt { tail: Some(AttemptTail::As { name, block, otherwise }), .. } => {
                assert_eq!(name.display(), "trouble");
                assert_eq!(block.stmts.len(), 1);
                assert!(otherwise.is_none());
            }
            other => panic!("{other:?}"),
        }
        match stmts[5] {
            Stmt::Attempt { tail: Some(AttemptTail::As { name, block, otherwise }), .. } => {
                assert_eq!(name.display(), "trouble");
                assert_eq!(block.stmts.len(), 1);
                assert_eq!(otherwise.as_ref().expect("otherwise").stmts.len(), 1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_attempt_expression() {
        let e = value_expr("attempt number from \"42\"");
        match &e {
            Expr::AttemptExpr { expr, .. } => {
                let c = call_of(expr);
                assert_eq!(c.callee.display(), "number");
                assert_eq!(c.preps.len(), 1);
                assert_eq!(c.preps[0].0, Prep::From);
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("(attempt number from \"42\") plus 1");
        let (op, left, right) = binary(&e);
        assert_eq!(op, BinOp::Add);
        assert!(matches!(left, Expr::Group { inner, .. } if matches!(inner.as_ref(), Expr::AttemptExpr { .. })));
        assert_eq!(int_of(right), 1);
    }

    #[test]
    fn cover_check_that_expression_and_span() {
        let src = "check that 2 plus 2 is equal to 4\n";
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::CheckThat { expr, span } => {
                assert_eq!(&src[span.start..span.end], "check that 2 plus 2 is equal to 4");
                let (op, left, right) = binary(expr);
                assert_eq!(op, BinOp::Equal);
                let (aop, al, ar) = binary(left);
                assert_eq!(aop, BinOp::Add);
                assert_eq!(int_of(al), 2);
                assert_eq!(int_of(ar), 2);
                assert_eq!(int_of(right), 4);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_try_many_random_forms() {
        let src = r#"
try many random a from 1 to 10, b from 1 to 20
    check that a is at most 10
try 50 random x from 1 to 5
    say x
"#;
        let p = parse_ok(src);
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 2);
        match stmts[0] {
            Stmt::TryMany { times, bindings, body, .. } => {
                assert_eq!(*times, 100);
                assert_eq!(bindings.len(), 2);
                assert_eq!(bindings[0].name.display(), "a");
                assert_eq!(int_of(&bindings[0].from), 1);
                assert_eq!(int_of(&bindings[0].to), 10);
                assert_eq!(bindings[1].name.display(), "b");
                assert_eq!(int_of(&bindings[1].from), 1);
                assert_eq!(int_of(&bindings[1].to), 20);
                assert_eq!(body.stmts.len(), 1);
                match &body.stmts[0] {
                    Stmt::CheckThat { expr, .. } => {
                        let (op, l, r) = binary(expr);
                        assert_eq!(op, BinOp::AtMost);
                        assert_eq!(name_of(l), "a");
                        assert_eq!(int_of(r), 10);
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        match stmts[1] {
            Stmt::TryMany { times, bindings, .. } => {
                assert_eq!(*times, 50);
                assert_eq!(bindings.len(), 1);
                assert_eq!(bindings[0].name.display(), "x");
                assert_eq!(int_of(&bindings[0].to), 5);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_try_many_error_paths() {
        let errs = parse_err("try sometimes\n", "E0412");
        assert!(errs.iter().any(|e| e.code == "E0412"));
        parse_err("try 10 x from 1 to 5\n    say x\n", "E0201");
        let src = "try 0 random x from 1 to 5\n    say x\n";
        let (p, errs) = parse(src);
        assert!(errs.iter().any(|e| e.code == "E0412"), "{errs:?}");
        match first_stmt(&p) {
            Stmt::TryMany { times, .. } => assert_eq!(*times, 1),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_match_all_pattern_forms() {
        let src = r#"
match value
    when 0
        say "zero"
    when 2.5
        say "two and a half"
    when "go"
        say "go"
    when true
        say "yes"
    when false
        say "no"
    when nothing
        say "none"
    when something with value item
        say item
    when something
        say "other something"
    when blank
        say "blank"
    when a circle with radius r and colour c
        say r
    when a pair of left and right
        say left
    otherwise
        say "other"
"#;
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::Match { scrutinee, arms, otherwise, .. } => {
                assert_eq!(name_of(scrutinee), "value");
                assert_eq!(arms.len(), 11);
                assert!(otherwise.is_some());
                assert!(matches!(&arms[0].0, Pattern::Literal { value: PatternLiteral::Int(0), .. }));
                match &arms[1].0 {
                    Pattern::Literal { value: PatternLiteral::Float(v), .. } => assert_eq!(*v, 2.5),
                    other => panic!("{other:?}"),
                }
                assert!(matches!(&arms[2].0, Pattern::Literal { value: PatternLiteral::Text(s), .. } if s == "go"));
                assert!(matches!(&arms[3].0, Pattern::Literal { value: PatternLiteral::Bool(true), .. }));
                assert!(matches!(&arms[4].0, Pattern::Literal { value: PatternLiteral::Bool(false), .. }));
                assert!(matches!(&arms[5].0, Pattern::Literal { value: PatternLiteral::Nothing, .. }));
                match &arms[6].0 {
                    Pattern::Something { inner, .. } => assert!(matches!(inner.as_ref(), Pattern::Name { name } if name.display() == "item")),
                    other => panic!("{other:?}"),
                }
                assert!(matches!(&arms[7].0, Pattern::Name { name } if name.display() == "something"));
                assert!(matches!(&arms[8].0, Pattern::Name { name } if name.display() == "blank"));
                match &arms[9].0 {
                    Pattern::Variant { name, fields, .. } => {
                        assert_eq!(name.display(), "circle");
                        assert_eq!(fields.len(), 2);
                        assert_eq!(fields[0].0.display(), "radius");
                        assert!(matches!(&fields[0].1, Pattern::Name { name } if name.display() == "r"));
                        assert_eq!(fields[1].0.display(), "colour");
                        assert!(matches!(&fields[1].1, Pattern::Name { name } if name.display() == "c"));
                    }
                    other => panic!("{other:?}"),
                }
                match &arms[10].0 {
                    Pattern::Pair { first, second, .. } => {
                        assert!(matches!(first.as_ref(), Pattern::Name { name } if name.display() == "left"));
                        assert!(matches!(second.as_ref(), Pattern::Name { name } if name.display() == "right"));
                    }
                    other => panic!("{other:?}"),
                }
                assert!(arms.iter().all(|(_, b)| b.stmts.len() == 1));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_match_otherwise_only_and_scrutinee_call() {
        let src = r#"
match first of xs
    otherwise
        say "none"
"#;
        let p = parse_ok(src);
        match first_stmt(&p) {
            Stmt::Match { scrutinee, arms, otherwise, .. } => {
                assert!(arms.is_empty());
                let else_block = otherwise.as_ref().expect("otherwise");
                assert_eq!(else_block.stmts.len(), 1);
                let c = call_of(scrutinee);
                assert_eq!(c.callee.display(), "first");
                assert_eq!(c.preps.len(), 1);
                assert_eq!(c.preps[0].0, Prep::Of);
                assert_eq!(name_of(c.preps[0].1.expr.as_ref()), "xs");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_match_error_paths() {
        parse_err("match x\n", "E0202");
        parse_err("match x\nsay 1\n", "E0202");
        parse_err("match x\n    say 1\n", "E0201");
        parse_err("match x\n    when\n", "E0205");
        parse_err("match x\n    otherwise\n", "E0202");
        parse_err("match x\n    when 1\n        say \"a\"\n    oops\n", "E0201");
    }

    // Expressions: precedence, operators, and literals

    #[test]
    fn cover_or_and_precedence() {
        let e = value_expr("a or b and c");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Or);
        assert_eq!(name_of(l), "a");
        let (rop, rl, rr) = binary(r);
        assert_eq!(rop, BinOp::And);
        assert_eq!(name_of(rl), "b");
        assert_eq!(name_of(rr), "c");

        let e = value_expr("a and b or c");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Or);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::And);
        assert_eq!(name_of(ll), "a");
        assert_eq!(name_of(lr), "b");
        assert_eq!(name_of(r), "c");

        let e = value_expr("a and b and c");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::And);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::And);
        assert_eq!(name_of(ll), "a");
        assert_eq!(name_of(lr), "b");
        assert_eq!(name_of(r), "c");

        let e = value_expr("a or b or c");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Or);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::Or);
        assert_eq!(name_of(ll), "a");
        assert_eq!(name_of(lr), "b");
        assert_eq!(name_of(r), "c");
    }

    #[test]
    fn cover_not_binds_comparisons_and_booleans() {
        let e = value_expr("not a and b");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::And);
        assert!(matches!(l, Expr::Not { inner, .. } if name_of(inner) == "a"));
        assert_eq!(name_of(r), "b");

        let e = value_expr("not (a or b)");
        match &e {
            Expr::Not { inner, .. } => {
                assert!(matches!(inner.as_ref(), Expr::Group { inner, .. } if matches!(binary(inner).0, BinOp::Or)));
            }
            other => panic!("{other:?}"),
        }

        let e = value_expr("not a is equal to b");
        match &e {
            Expr::Not { inner, .. } => {
                let (op, l, r) = binary(inner);
                assert_eq!(op, BinOp::Equal);
                assert_eq!(name_of(l), "a");
                assert_eq!(name_of(r), "b");
            }
            other => panic!("{other:?}"),
        }

        let e = value_expr("not a is nothing");
        match &e {
            Expr::Not { inner, .. } => {
                let (op, _, r) = binary(inner);
                assert_eq!(op, BinOp::Equal);
                assert!(matches!(r, Expr::Nothing { .. }));
            }
            other => panic!("{other:?}"),
        }

        let e = value_expr("not a is something");
        match &e {
            Expr::Not { inner, .. } => {
                let (op, _, r) = binary(inner);
                assert_eq!(op, BinOp::NotEqual);
                assert!(matches!(r, Expr::Nothing { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_comparison_operators_exact() {
        for (src, want) in [
            ("a is equal to b", BinOp::Equal),
            ("a is not equal to b", BinOp::NotEqual),
            ("a is greater than b", BinOp::Greater),
            ("a is less than b", BinOp::Less),
            ("a is at least b", BinOp::AtLeast),
            ("a is at most b", BinOp::AtMost),
        ] {
            let e = value_expr(src);
            let (op, l, r) = binary(&e);
            assert_eq!(op, want, "{src}");
            assert_eq!(name_of(l), "a", "{src}");
            assert_eq!(name_of(r), "b", "{src}");
        }
        let e = value_expr("a is nothing");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Equal);
        assert_eq!(name_of(l), "a");
        assert!(matches!(r, Expr::Nothing { .. }));
        let e = value_expr("a is something");
        let (op, _, r) = binary(&e);
        assert_eq!(op, BinOp::NotEqual);
        assert!(matches!(r, Expr::Nothing { .. }));
        parse_err("a is equal to b is equal to c\n", "E0203");
    }

    #[test]
    fn cover_additive_and_multiplicative_operators() {
        for (src, want) in [
            ("a plus b", BinOp::Add),
            ("a + b", BinOp::Add),
            ("a minus b", BinOp::Sub),
            ("a - b", BinOp::Sub),
            ("a times b", BinOp::Mul),
            ("a * b", BinOp::Mul),
            ("a divided by b", BinOp::Div),
            ("a / b", BinOp::Div),
            ("a divided evenly by b", BinOp::DivEvenly),
            ("a remainder of b", BinOp::Rem),
            ("a modulo b", BinOp::Rem),
        ] {
            let e = value_expr(src);
            let (op, l, r) = binary(&e);
            assert_eq!(op, want, "{src}");
            assert_eq!(name_of(l), "a", "{src}");
            assert_eq!(name_of(r), "b", "{src}");
        }
    }

    #[test]
    fn cover_arithmetic_precedence_and_associativity() {
        let e = value_expr("1 plus 2 times 3");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Add);
        assert_eq!(int_of(l), 1);
        let (rop, rl, rr) = binary(r);
        assert_eq!(rop, BinOp::Mul);
        assert_eq!((int_of(rl), int_of(rr)), (2, 3));

        let e = value_expr("1 times 2 plus 3");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Add);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::Mul);
        assert_eq!((int_of(ll), int_of(lr)), (1, 2));
        assert_eq!(int_of(r), 3);

        let e = value_expr("10 minus 2 times 3");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Sub);
        assert_eq!(int_of(l), 10);
        let (rop, rl, rr) = binary(r);
        assert_eq!(rop, BinOp::Mul);
        assert_eq!((int_of(rl), int_of(rr)), (2, 3));

        let e = value_expr("2 minus 3 minus 4");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Sub);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::Sub);
        assert_eq!((int_of(ll), int_of(lr), int_of(r)), (2, 3, 4));

        let e = value_expr("8 divided by 4 divided by 2");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Div);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::Div);
        assert_eq!((int_of(ll), int_of(lr), int_of(r)), (8, 4, 2));

        let e = value_expr("2 times 3 times 4");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Mul);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::Mul);
        assert_eq!((int_of(ll), int_of(lr), int_of(r)), (2, 3, 4));

        let e = value_expr("10 minus 2 plus 3");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Add);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::Sub);
        assert_eq!((int_of(ll), int_of(lr), int_of(r)), (10, 2, 3));

        let e = value_expr("12 divided evenly by 5 plus 1");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Add);
        let (lop, ll, lr) = binary(l);
        assert_eq!(lop, BinOp::DivEvenly);
        assert_eq!((int_of(ll), int_of(lr), int_of(r)), (12, 5, 1));
    }

    #[test]
    fn cover_unary_minus_and_grouping() {
        let e = value_expr("-5 plus 1");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Add);
        assert!(matches!(l, Expr::Neg { inner, .. } if int_of(inner) == 5));
        assert_eq!(int_of(r), 1);

        let e = value_expr("-(2 plus 3)");
        match &e {
            Expr::Neg { inner, .. } => match inner.as_ref() {
                Expr::Group { inner, .. } => {
                    let (op, l, r) = binary(inner);
                    assert_eq!(op, BinOp::Add);
                    assert_eq!((int_of(l), int_of(r)), (2, 3));
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }

        let e = value_expr("(2 plus 3) times 4");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Mul);
        assert!(matches!(l, Expr::Group { .. }));
        assert_eq!(int_of(r), 4);

        let e = value_expr("-a times -b");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Mul);
        assert!(matches!(l, Expr::Neg { inner, .. } if name_of(inner) == "a"));
        assert!(matches!(r, Expr::Neg { inner, .. } if name_of(inner) == "b"));

        let e = value_expr("((true or false) and false)");
        match &e {
            Expr::Group { inner, .. } => {
                let (op, l, r) = binary(inner);
                assert_eq!(op, BinOp::And);
                assert!(matches!(l, Expr::Group { inner, .. } if matches!(binary(inner).0, BinOp::Or)));
                assert!(matches!(r, Expr::Bool { value: false, .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_remainder_leading_form() {
        let e = value_expr("remainder of 7 and 3");
        let (op, l, r) = binary(&e);
        assert_eq!(op, BinOp::Rem);
        assert_eq!(int_of(l), 7);
        assert_eq!(int_of(r), 3);
        parse_err("make x equal to remainder of 7\n", "E0201");
    }

    #[test]
    fn cover_literal_values() {
        let e = value_expr("42");
        assert!(matches!(e, Expr::Int { value: 42, .. }));
        let e = value_expr("2.5");
        assert!(matches!(e, Expr::Float { value, .. } if value == 2.5));
        let e = value_expr("\"hi\"");
        assert!(matches!(e, Expr::Text { value, .. } if value == "hi"));
        let e = value_expr("true");
        assert!(matches!(e, Expr::Bool { value: true, .. }));
        let e = value_expr("false");
        assert!(matches!(e, Expr::Bool { value: false, .. }));
        let e = value_expr("nothing");
        assert!(matches!(e, Expr::Nothing { .. }));
        let e = value_expr("-7");
        assert!(matches!(e, Expr::Neg { inner, .. } if int_of(&inner) == 7));
    }

    #[test]
    fn cover_interpolation_parts() {
        let p = parse_ok("say \"a{x}b{y}c\"\n");
        match first_stmt(&p) {
            Stmt::ExprStmt { expr, .. } => {
                let c = call_of(expr);
                let arg = c.first.as_ref().expect("say argument").expr.as_ref();
                match arg {
                    Expr::Interp { parts, .. } => {
                        assert_eq!(parts.len(), 5);
                        assert!(matches!(&parts[0], InterpPart::Lit(s) if s == "a"));
                        assert!(matches!(&parts[1], InterpPart::Expr(e) if name_of(e) == "x"));
                        assert!(matches!(&parts[2], InterpPart::Lit(s) if s == "b"));
                        assert!(matches!(&parts[3], InterpPart::Expr(e) if name_of(e) == "y"));
                        assert!(matches!(&parts[4], InterpPart::Lit(s) if s == "c"));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("say \"{x}\"\n");
        match first_stmt(&p) {
            Stmt::ExprStmt { expr, .. } => {
                let c = call_of(expr);
                match c.first.as_ref().unwrap().expr.as_ref() {
                    Expr::Interp { parts, .. } => {
                        assert_eq!(parts.len(), 1);
                        assert!(matches!(&parts[0], InterpPart::Expr(e) if name_of(e) == "x"));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("say \"hello\"\n");
        match first_stmt(&p) {
            Stmt::ExprStmt { expr, .. } => {
                let c = call_of(expr);
                assert!(matches!(c.first.as_ref().unwrap().expr.as_ref(), Expr::Text { value, .. } if value == "hello"));
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("say \"sum {1 plus 2}\"\n");
        match first_stmt(&p) {
            Stmt::ExprStmt { expr, .. } => {
                let c = call_of(expr);
                match c.first.as_ref().unwrap().expr.as_ref() {
                    Expr::Interp { parts, .. } => {
                        assert_eq!(parts.len(), 2);
                        assert!(matches!(&parts[0], InterpPart::Lit(s) if s == "sum "));
                        match &parts[1] {
                            InterpPart::Expr(e) => {
                                let (op, l, r) = binary(e);
                                assert_eq!(op, BinOp::Add);
                                assert_eq!((int_of(l), int_of(r)), (1, 2));
                            }
                            other => panic!("{other:?}"),
                        }
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("say \"call {first of xs}\"\n");
        match first_stmt(&p) {
            Stmt::ExprStmt { expr, .. } => {
                let c = call_of(expr);
                match c.first.as_ref().unwrap().expr.as_ref() {
                    Expr::Interp { parts, .. } => {
                        assert_eq!(parts.len(), 2);
                        assert!(matches!(&parts[1], InterpPart::Expr(e) if call_of(e).callee.display() == "first"));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_interpolation_errors() {
        parse_err("say \"{x}}\"\n", "E0206");
        parse_err("say \"empty {}\"\n", "E0206");
        parse_err("say \"{make x equal to 1}\"\n", "E0206");
        parse_err("say \"{oops\"\n", "E0206");
    }

    #[test]
    fn cover_list_literal_forms() {
        let e = value_expr("a list of 1");
        match &e {
            Expr::ListLit { elements, .. } => {
                assert_eq!(elements.len(), 1);
                assert_eq!(int_of(&elements[0]), 1);
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("a list of 1, 2, 3");
        match &e {
            Expr::ListLit { elements, .. } => {
                assert_eq!(elements.len(), 3);
                assert_eq!(elements.iter().map(int_of).collect::<Vec<_>>(), vec![1, 2, 3]);
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("a list of \"a\", \"b\"");
        match &e {
            Expr::ListLit { elements, .. } => {
                assert_eq!(elements.len(), 2);
                assert!(matches!(&elements[0], Expr::Text { value, .. } if value == "a"));
                assert!(matches!(&elements[1], Expr::Text { value, .. } if value == "b"));
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("a list of 1 plus 2, 3");
        match &e {
            Expr::ListLit { elements, .. } => {
                assert_eq!(elements.len(), 2);
                let (op, l, r) = binary(&elements[0]);
                assert_eq!(op, BinOp::Add);
                assert_eq!((int_of(l), int_of(r)), (1, 2));
                assert_eq!(int_of(&elements[1]), 3);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_map_literal_entries() {
        let e = value_expr("a map from \"a\" to 1, \"b\" to 2, \"c\" to 3");
        match &e {
            Expr::MapLit { entries, .. } => {
                assert_eq!(entries.len(), 3);
                assert!(matches!(&entries[0].0, Expr::Text { value, .. } if value == "a"));
                assert_eq!(int_of(&entries[0].1), 1);
                assert!(matches!(&entries[1].0, Expr::Text { value, .. } if value == "b"));
                assert_eq!(int_of(&entries[1].1), 2);
                assert!(matches!(&entries[2].0, Expr::Text { value, .. } if value == "c"));
                assert_eq!(int_of(&entries[2].1), 3);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_pair_literal_additive_operands() {
        let e = value_expr("a pair of 1 plus 2 and 3 times 4");
        match &e {
            Expr::PairLit { first, second, .. } => {
                let (op, l, r) = binary(first);
                assert_eq!(op, BinOp::Add);
                assert_eq!((int_of(l), int_of(r)), (1, 2));
                let (op, l, r) = binary(second);
                assert_eq!(op, BinOp::Mul);
                assert_eq!((int_of(l), int_of(r)), (3, 4));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_channel_literal_expr() {
        let e = value_expr("a channel of number");
        match &e {
            Expr::ChannelLit { elem, .. } => assert!(matches!(elem.as_ref(), TypeExpr::Number)),
            other => panic!("{other:?}"),
        }
        let e = value_expr("a channel of a list of text");
        match &e {
            Expr::ChannelLit { elem, .. } => {
                assert!(matches!(elem.as_ref(), TypeExpr::List(inner) if matches!(inner.as_ref(), TypeExpr::Text)))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_something_with_value() {
        let e = value_expr("something with value 5");
        match &e {
            Expr::SomeValue { value, .. } => assert_eq!(int_of(value), 5),
            other => panic!("{other:?}"),
        }
        let e = value_expr("something with value a plus 1");
        match &e {
            Expr::SomeValue { value, .. } => {
                let (op, l, r) = binary(value);
                assert_eq!(op, BinOp::Add);
                assert_eq!(name_of(l), "a");
                assert_eq!(int_of(r), 1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_struct_literal_fields() {
        let e = value_expr("a point");
        match &e {
            Expr::StructLit { name, fields, .. } => {
                assert_eq!(name.display(), "point");
                assert!(fields.is_empty());
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("a player with name \"bo\" and score 0");
        match &e {
            Expr::StructLit { name, fields, .. } => {
                assert_eq!(name.display(), "player");
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].0.display(), "name");
                assert!(matches!(&fields[0].1, Expr::Text { value, .. } if value == "bo"));
                assert_eq!(fields[1].0.display(), "score");
                assert_eq!(int_of(&fields[1].1), 0);
            }
            other => panic!("{other:?}"),
        }
        // The field name run absorbed the value's head word; the parser splits it back off.
        let e = value_expr("a result with label fields at 0");
        match &e {
            Expr::StructLit { fields, .. } => {
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].0.display(), "label");
                let c = call_of(&fields[0].1);
                assert_eq!(c.callee.display(), "fields");
                assert_eq!(c.preps.len(), 1);
                assert_eq!(c.preps[0].0, Prep::At);
                assert_eq!(int_of(c.preps[0].1.expr.as_ref()), 0);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_struct_literal_errors() {
        parse_err("make x equal to a point with x 1 with y 2\n", "E0201");
        parse_err("make x equal to a point with x\n", "E0207");
    }

    #[test]
    fn cover_new_object_literal() {
        let e = value_expr("a new counter with count 5 and label \"hi\"");
        match &e {
            Expr::NewObject { name, fields, .. } => {
                assert_eq!(name.display(), "counter");
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].0.display(), "count");
                assert_eq!(int_of(&fields[0].1), 5);
                assert_eq!(fields[1].0.display(), "label");
                assert!(matches!(&fields[1].1, Expr::Text { value, .. } if value == "hi"));
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("a new counter");
        match &e {
            Expr::NewObject { name, fields, .. } => {
                assert_eq!(name.display(), "counter");
                assert!(fields.is_empty());
            }
            other => panic!("{other:?}"),
        }
        parse_err("make x equal to a new\n", "E0208");
    }

    #[test]
    fn cover_lambda_block_forms() {
        let p = parse_ok("make f equal to a function taking n\n    gives back n\n");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Lambda { params, body, .. }, .. } => {
                assert_eq!(params.iter().map(|p| p.display()).collect::<Vec<_>>(), vec!["n"]);
                match body {
                    LambdaBody::Block(b) => {
                        assert_eq!(b.stmts.len(), 1);
                        assert!(matches!(&b.stmts[0], Stmt::GiveBack { value, .. } if name_of(value) == "n"));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        let p = parse_ok("make f equal to a function taking n and m\n    gives back n plus m\n");
        match first_stmt(&p) {
            Stmt::Make { value: Expr::Lambda { params, body, .. }, .. } => {
                assert_eq!(params.iter().map(|p| p.display()).collect::<Vec<_>>(), vec!["n", "m"]);
                match body {
                    LambdaBody::Block(b) => {
                        assert_eq!(b.stmts.len(), 1);
                        match &b.stmts[0] {
                            Stmt::GiveBack { value, .. } => {
                                let (op, l, r) = binary(value);
                                assert_eq!(op, BinOp::Add);
                                assert_eq!((name_of(l), name_of(r)), ("n".into(), "m".into()));
                            }
                            other => panic!("{other:?}"),
                        }
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_lambda_inline_and_using_forms() {
        let e = value_expr("taking n giving back n times 2");
        match &e {
            Expr::Lambda { params, body, .. } => {
                assert_eq!(params.iter().map(|p| p.display()).collect::<Vec<_>>(), vec!["n"]);
                match body {
                    LambdaBody::Inline(b) => {
                        let (op, l, r) = binary(b);
                        assert_eq!(op, BinOp::Mul);
                        assert_eq!(name_of(l), "n");
                        assert_eq!(int_of(r), 2);
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("taking n and m giving back n plus m");
        match &e {
            Expr::Lambda { params, body, .. } => {
                assert_eq!(params.iter().map(|p| p.display()).collect::<Vec<_>>(), vec!["n", "m"]);
                match body {
                    LambdaBody::Inline(b) => assert_eq!(binary(b).0, BinOp::Add),
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("map xs using taking n giving back n times 2");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "map xs");
        assert!(c.first.is_none());
        match c.using_arg.as_deref().expect("using argument") {
            Expr::Lambda { params, body, .. } => {
                assert_eq!(params.len(), 1);
                assert!(matches!(body, LambdaBody::Inline(b) if binary(b).0 == BinOp::Mul));
            }
            other => panic!("{other:?}"),
        }
        let e = value_expr("map xs using double");
        let c = call_of(&e);
        match c.using_arg.as_deref().expect("using argument") {
            Expr::Name { name, .. } => assert_eq!(name.display(), "double"),
            other => panic!("{other:?}"),
        }
        let e = value_expr("map xs using it plus 5");
        let c = call_of(&e);
        match c.using_arg.as_deref().expect("using argument") {
            Expr::Binary { op, left, right, .. } => {
                assert_eq!(*op, BinOp::Add);
                assert_eq!(name_of(left), "it");
                assert_eq!(int_of(right), 5);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_where_filter_expression() {
        let e = value_expr("keep scores where it is at least 80 and it is at most 100");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "keep scores");
        assert!(c.using_arg.is_none());
        let where_expr = c.where_expr.as_deref().expect("where expression");
        let (op, l, r) = binary(where_expr);
        assert_eq!(op, BinOp::And);
        let (op, l1, r1) = binary(l);
        assert_eq!(op, BinOp::AtLeast);
        assert_eq!(name_of(l1), "it");
        assert_eq!(int_of(r1), 80);
        let (op, l2, r2) = binary(r);
        assert_eq!(op, BinOp::AtMost);
        assert_eq!(name_of(l2), "it");
        assert_eq!(int_of(r2), 100);
    }

    #[test]
    fn cover_lambda_errors_and_closing_dedent() {
        parse_err("make f equal to taking n giving back\n", "E0205");
        parse_err("make f equal to a function taking n\nsay 1\n", "E0202");
        // A block lambda followed by another top-level statement: the closing dedent
        // ends the make line, and the next statement still parses.
        let p = parse_ok("make f equal to a function taking n\n    gives back n\nsay f\n");
        assert_eq!(p.items.len(), 2, "items: {:?}", p.items.len());
        assert!(matches!(p.items[0], AstItem::Stmt(Stmt::Make { .. })));
        assert!(matches!(p.items[1], AstItem::Stmt(Stmt::ExprStmt { .. })));
    }

    // Calls, conversions, and sentence forms

    #[test]
    fn cover_call_first_preps_and_args() {
        let e = value_expr("slice \"abc\" from 1 to 3");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "slice");
        assert!(matches!(c.first.as_ref().unwrap().expr.as_ref(), Expr::Text { value, .. } if value == "abc"));
        assert_eq!(c.preps.len(), 2);
        assert_eq!(c.preps[0].0, Prep::From);
        assert_eq!(int_of(c.preps[0].1.expr.as_ref()), 1);
        assert_eq!(c.preps[1].0, Prep::To);
        assert_eq!(int_of(c.preps[1].1.expr.as_ref()), 3);
        assert!(c.and_args.is_empty());

        let e = value_expr("slice xs from 1 to 3");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "slice xs");
        assert!(c.first.is_none());
        assert_eq!(c.preps.len(), 2);
        assert_eq!(c.preps[0].0, Prep::From);
        assert_eq!(c.preps[1].0, Prep::To);

        let e = value_expr("bigger of 1 and 2 and 3");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "bigger");
        assert!(c.first.is_none());
        assert_eq!(c.preps.len(), 1);
        assert_eq!(c.preps[0].0, Prep::Of);
        assert_eq!(int_of(c.preps[0].1.expr.as_ref()), 1);
        assert_eq!(c.and_args.len(), 2);
        assert_eq!(int_of(c.and_args[0].expr.as_ref()), 2);
        assert_eq!(int_of(c.and_args[1].expr.as_ref()), 3);

        let e = value_expr("bigger of 1, 2, 3");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "bigger");
        assert_eq!(c.preps.len(), 1);
        assert_eq!(c.and_args.len(), 2);
        assert_eq!(int_of(c.and_args[0].expr.as_ref()), 2);
        assert_eq!(int_of(c.and_args[1].expr.as_ref()), 3);

        let e = value_expr("remember \"note\" at 0");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "remember");
        assert!(matches!(c.first.as_ref().unwrap().expr.as_ref(), Expr::Text { value, .. } if value == "note"));
        assert_eq!(c.preps.len(), 1);
        assert_eq!(c.preps[0].0, Prep::At);
        assert_eq!(int_of(c.preps[0].1.expr.as_ref()), 0);
    }

    #[test]
    fn cover_call_with_labeled_args() {
        let e = value_expr("greet with name \"bo\" and punctuation \"!\"");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "greet");
        assert!(c.first.is_none());
        assert!(c.preps.is_empty());
        assert_eq!(c.with_args.len(), 2);
        assert_eq!(c.with_args[0].0.display(), "name");
        assert!(matches!(c.with_args[0].1.expr.as_ref(), Expr::Text { value, .. } if value == "bo"));
        assert_eq!(c.with_args[1].0.display(), "punctuation");
        assert!(matches!(c.with_args[1].1.expr.as_ref(), Expr::Text { value, .. } if value == "!"));

        let e = value_expr("combine xs with start 0 using start plus it");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "combine xs");
        assert_eq!(c.with_args.len(), 1);
        assert_eq!(c.with_args[0].0.display(), "start");
        assert_eq!(int_of(c.with_args[0].1.expr.as_ref()), 0);
        match c.using_arg.as_deref().expect("using argument") {
            Expr::Binary { op, left, right, .. } => {
                assert_eq!(*op, BinOp::Add);
                assert_eq!(name_of(left), "start");
                assert_eq!(name_of(right), "it");
            }
            other => panic!("{other:?}"),
        }

        // The innermost call consumes its own `with` suffix: `value with other "y"` is the prep argument.
        let e = value_expr("compare to of value with other \"y\"");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "compare to");
        assert_eq!(c.preps.len(), 1);
        assert_eq!(c.preps[0].0, Prep::Of);
        let inner = call_of(c.preps[0].1.expr.as_ref());
        assert_eq!(inner.callee.display(), "value");
        assert!(inner.first.is_none());
        assert_eq!(inner.with_args.len(), 1);
        assert_eq!(inner.with_args[0].0.display(), "other");
        assert!(matches!(inner.with_args[0].1.expr.as_ref(), Expr::Text { value, .. } if value == "y"));
        assert!(c.with_args.is_empty());
        // With a positional-literal argument, the labeled suffix belongs to the outer call.
        let e = value_expr("greet \"hi\" with name \"bo\" and punctuation \"!\"");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "greet");
        assert!(matches!(c.first.as_ref().unwrap().expr.as_ref(), Expr::Text { value, .. } if value == "hi"));
        assert_eq!(c.with_args.len(), 2);
        assert_eq!(c.with_args[0].0.display(), "name");
        assert_eq!(c.with_args[1].0.display(), "punctuation");
    }

    #[test]
    fn cover_say_sentence_splits() {
        for (src, want, operand) in [
            ("say age plus 1", BinOp::Add, 1),
            ("say age minus 1", BinOp::Sub, 1),
            ("say age times 2", BinOp::Mul, 2),
            ("say age divided by 2", BinOp::Div, 2),
            ("say age divided evenly by 2", BinOp::DivEvenly, 2),
            ("say age modulo 2", BinOp::Rem, 2),
        ] {
            let e = value_expr(src);
            let c = call_of(&e);
            assert_eq!(c.callee.display(), "say", "{src}");
            let (op, l, r) = binary(c.first.as_ref().unwrap().expr.as_ref());
            assert_eq!(op, want, "{src}");
            assert_eq!(name_of(l), "age", "{src}");
            assert_eq!(int_of(r), operand, "{src}");
        }
        let e = value_expr("say 1 plus 2");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "say");
        let (op, l, r) = binary(c.first.as_ref().unwrap().expr.as_ref());
        assert_eq!(op, BinOp::Add);
        assert_eq!((int_of(l), int_of(r)), (1, 2));
    }

    #[test]
    fn cover_say_comparison_ambiguity_errors() {
        let errs = parse_err("say count is less than 3\n", "E0210");
        assert!(errs.iter().any(|e| e.code == "E0210" && e.fix.is_some()));
        parse_err("say count is equal to 3\n", "E0210");
        parse_err("ask name is nothing\n", "E0210");
        parse_err("say found is something\n", "E0210");
        parse_err("make x equal to bigger of 1 and 2 or 3\n", "E0209");
    }

    #[test]
    fn cover_conversion_call_heads() {
        for (src, head) in [
            ("number from answer", "number"),
            ("decimal from answer", "decimal"),
            ("text from value", "text"),
            ("boolean from value", "boolean"),
        ] {
            let e = value_expr(src);
            let c = call_of(&e);
            assert_eq!(c.callee.display(), head, "{src}");
            assert_eq!(c.preps.len(), 1, "{src}");
            assert_eq!(c.preps[0].0, Prep::From, "{src}");
        }
        let e = value_expr("random from 1 to 6");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "random");
        assert_eq!(c.preps.len(), 2);
        assert_eq!(c.preps[0].0, Prep::From);
        assert_eq!(c.preps[1].0, Prep::To);
        assert_eq!((int_of(c.preps[0].1.expr.as_ref()), int_of(c.preps[1].1.expr.as_ref())), (1, 6));
        parse_err("make x equal to number\n", "E0205");
    }

    #[test]
    fn cover_channel_send_receive_and_give_next() {
        let e = value_expr("send \"hi\" to messages");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "send");
        assert!(matches!(c.first.as_ref().unwrap().expr.as_ref(), Expr::Text { value, .. } if value == "hi"));
        assert_eq!(c.preps.len(), 1);
        assert_eq!(c.preps[0].0, Prep::To);
        assert_eq!(name_of(c.preps[0].1.expr.as_ref()), "messages");

        let e = value_expr("receive from messages");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "receive");
        assert!(c.first.is_none());
        assert_eq!(c.preps.len(), 1);
        assert_eq!(c.preps[0].0, Prep::From);
        assert_eq!(name_of(c.preps[0].1.expr.as_ref()), "messages");

        let e = value_expr("give next of walk");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "give next");
        assert!(c.first.is_none());
        assert_eq!(c.preps.len(), 1);
        assert_eq!(c.preps[0].0, Prep::Of);
        assert_eq!(name_of(c.preps[0].1.expr.as_ref()), "walk");
    }

    #[test]
    fn cover_greedy_name_run_in_call() {
        let e = value_expr("move file from a to b");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "move file");
        assert!(c.first.is_none());
        assert_eq!(c.preps.len(), 2);
        assert_eq!(c.preps[0].0, Prep::From);
        assert_eq!(name_of(c.preps[0].1.expr.as_ref()), "a");
        assert_eq!(c.preps[1].0, Prep::To);
        assert_eq!(name_of(c.preps[1].1.expr.as_ref()), "b");
    }

    #[test]
    fn cover_call_missing_with_value() {
        parse_err("greet with name\n", "E0207");
    }

    #[test]
    fn cover_boolean_parenthesized_arguments() {
        let e = value_expr("bigger of (a and b) and c");
        let c = call_of(&e);
        assert_eq!(c.callee.display(), "bigger");
        assert_eq!(c.preps.len(), 1);
        match c.preps[0].1.expr.as_ref() {
            Expr::Group { inner, .. } => {
                let (op, l, r) = binary(inner);
                assert_eq!(op, BinOp::And);
                assert_eq!(name_of(l), "a");
                assert_eq!(name_of(r), "b");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(c.and_args.len(), 1);
        assert_eq!(name_of(c.and_args[0].expr.as_ref()), "c");
    }

    #[test]
    fn cover_bare_word_run_names() {
        let e = value_expr("top score");
        assert_eq!(name_of(&e), "top score");
        let p = parse_ok("make top score equal to 10\n");
        match first_stmt(&p) {
            Stmt::Make { name, .. } => assert_eq!(name.display(), "top score"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_doc_comments_between_statements() {
        let p = parse_ok("make x equal to 1\n## a doc line\nmake y equal to 2\n");
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 2);
        assert!(matches!(stmts[0], Stmt::Make { .. }));
        assert!(matches!(stmts[1], Stmt::Make { .. }));
    }

    // More error paths, spans, and whole-program structure

    #[test]
    fn cover_primary_and_operator_errors() {
        for (src, code) in [
            ("make x equal to )\n", "E0205"),
            ("to 5\n", "E0205"),
            ("make x equal to\n", "E0205"),
            ("make x equal to (1 plus 2\n", "E0201"),
            ("make x equal to ()\n", "E0205"),
            ("make x equal to 1)\n", "E0203"),
            ("make x equal to remainder of 7\n", "E0201"),
            ("make x equal to - \n", "E0205"),
        ] {
            parse_err(src, code);
        }
    }

    #[test]
    fn cover_statement_error_codes() {
        let cases = [
            ("set x 5\n", "E0201"),
            ("increase x 5\n", "E0201"),
            ("stop 5\n", "E0203"),
            ("next 5\n", "E0203"),
            ("gives back\n", "E0205"),
            ("fail with\n", "E0205"),
            ("make 5 equal to 1\n", "E0208"),
            ("make x equal to 1 2\n", "E0203"),
            ("if true\nsay 1\n", "E0202"),
            ("if true\n    say 1\notherwise if false\n", "E0202"),
            ("repeat 3 times\nsay 1\n", "E0202"),
            ("repeat nonsense\n", "E0204"),
            ("attempt\n", "E0205"),
            ("check that\n", "E0205"),
            ("match x\n", "E0202"),
            ("start a task\nsay 1\n", "E0202"),
            ("within owning\nsay 1\n", "E0202"),
            ("unsafe\nsay 1\n", "E0202"),
        ];
        for (src, code) in cases {
            parse_err(src, code);
        }
    }

    #[test]
    fn cover_statement_spans_cover_source_slices() {
        let src = "make x equal to 1\nset x to 2\nincrease x by 3\nstop\nnext\n";
        let p = parse_ok(src);
        let stmts = stmt_items(&p);
        assert_eq!(stmts.len(), 5);
        let spans: Vec<Span> = stmts
            .iter()
            .map(|s| match s {
                Stmt::Make { span, .. }
                | Stmt::Set { span, .. }
                | Stmt::Change { span, .. }
                | Stmt::Stop { span }
                | Stmt::Next { span } => *span,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(&src[spans[0].start..spans[0].end], "make x equal to 1");
        assert_eq!(&src[spans[1].start..spans[1].end], "set x to 2");
        assert_eq!(&src[spans[2].start..spans[2].end], "increase x by 3");
        assert_eq!(&src[spans[3].start..spans[3].end], "stop");
        assert_eq!(&src[spans[4].start..spans[4].end], "next");
    }

    #[test]
    fn cover_multiline_if_span() {
        let src = "if true\n    say \"a\"\notherwise\n    say \"b\"\n";
        let p = parse_ok(src);
        let f = SourceFile::new("t", src);
        match first_stmt(&p) {
            Stmt::If { span, .. } => {
                assert_eq!(f.line_col(span.start).0, 1);
                assert_eq!(f.line_col(span.end.saturating_sub(1)).0, 4);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_nested_blocks_structure() {
        let src = r#"
function countdown
    takes number called n
    returns a number
    make changing i equal to n
    repeat while i is greater than 0
        if i is equal to 1
            stop
        decrease i by 1
    gives back i
"#;
        let p = parse_ok(src);
        let f = first_function(&p);
        assert_eq!(f.body.stmts.len(), 3);
        assert!(matches!(f.body.stmts[0], Stmt::Make { mutable: true, .. }));
        match &f.body.stmts[1] {
            Stmt::Repeat(Repeat::While { body, .. }) => {
                assert_eq!(body.stmts.len(), 2);
                match &body.stmts[0] {
                    Stmt::If { branches, .. } => {
                        assert_eq!(branches.len(), 1);
                        assert_eq!(branches[0].1.stmts.len(), 1);
                        assert!(matches!(branches[0].1.stmts[0], Stmt::Stop { .. }));
                    }
                    other => panic!("{other:?}"),
                }
                assert!(matches!(&body.stmts[1], Stmt::Change { decrease: true, .. }));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(&f.body.stmts[2], Stmt::GiveBack { .. }));
    }

    #[test]
    fn cover_recovery_after_two_bad_statements() {
        let (p, errs) = parse("make bad ==== 3\nmake bad2 ==== 4\nmake good equal to 5\n");
        assert!(!errs.is_empty(), "bad lines yield errors");
        let names: Vec<String> = stmt_items(&p)
            .iter()
            .filter_map(|s| match s {
                Stmt::Make { name, .. } => Some(name.display()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["good"]);
    }

    #[test]
    fn cover_mixed_program_item_order() {
        let src = r#"
use math for square root

a type called score is a number

structure point
    has x of type number

kind shape
    is a blank

interface printable
    can show

class counter
    has count of type number

function double
    takes a number called n
    returns a number
    gives back n times 2

test "doubling"
    check that double 2 is equal to 4

make result equal to double 3
say result
"#;
        let p = parse_ok(src);
        assert_eq!(p.items.len(), 10, "items: {:?}", p.items.len());
        assert!(matches!(p.items[0], AstItem::Use(_)));
        assert!(matches!(p.items[1], AstItem::TypeAlias(_)));
        assert!(matches!(p.items[2], AstItem::Structure(_)));
        assert!(matches!(p.items[3], AstItem::Kind(_)));
        assert!(matches!(p.items[4], AstItem::Interface(_)));
        assert!(matches!(p.items[5], AstItem::Class(_)));
        assert!(matches!(p.items[6], AstItem::Function(_)));
        assert!(matches!(p.items[7], AstItem::Test(_)));
        assert!(matches!(p.items[8], AstItem::Stmt(Stmt::Make { .. })));
        assert!(matches!(p.items[9], AstItem::Stmt(Stmt::ExprStmt { .. })));
    }
}
