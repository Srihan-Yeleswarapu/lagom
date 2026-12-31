// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom AST.
//! Spec: 00 §7.15, docs/13 §1-2. Every node keeps its lexer span.

use lagom_diagnostics::Span;

// program structure

#[derive(Debug)]
pub struct Program {
    pub items: Vec<Item>,
}

#[derive(Debug)]
pub enum Item {
    Function(FunctionDecl),
    Structure(StructureDecl),
    Class(ClassDecl),
    Kind(KindDecl),
    Interface(InterfaceDecl),
    TypeAlias(TypeAliasDecl),
    Test(TestDecl),
    Use(UseDecl),
    CLibrary(CLibraryDecl),
    Comptime(ComptimeDecl),
    Stmt(Stmt),
}

/// `body` runs at compile time; leftover bindings become constants.
#[derive(Debug)]
pub struct ComptimeDecl {
    pub functions: Vec<FunctionDecl>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

/// C calls return values, never implicit failures (R-20.4).
#[derive(Debug)]
pub struct CLibraryDecl {
    pub library: String,
    pub functions: Vec<ForeignFunction>,
    pub span: Span,
}

#[derive(Debug)]
pub struct ForeignFunction {
    pub name: Name,
    /// Explicit C symbol (`is called "..."`) when it differs from the name words.
    pub symbol: Option<String>,
    pub params: Vec<Param>,
    pub returns: TypeExpr,
    pub span: Span,
}

/// Resolves to its target in sema; no runtime stage sees the alias.
#[derive(Debug)]
pub struct TypeAliasDecl {
    pub name: Name,
    pub ty: TypeExpr,
    pub span: Span,
}

impl TypeAliasDecl {
    pub fn ty_span(&self) -> Span {
        match &self.ty {
            TypeExpr::User(n) => n.span,
            TypeExpr::List(t) | TypeExpr::Map(t, _) | TypeExpr::Pair(t, _) | TypeExpr::Channel(t) => match t.as_ref() {
                TypeExpr::User(n) => n.span,
                _ => self.name.span,
            },
            _ => self.name.span,
        }
    }
}

#[derive(Debug)]
pub struct KindDecl {
    pub name: Name,
    pub variants: Vec<VariantDecl>,
    pub span: Span,
}

#[derive(Debug)]
pub struct VariantDecl {
    pub name: Name,
    /// (field, type, span) in declaration order.
    pub fields: Vec<(Name, TypeExpr, Span)>,
    pub span: Span,
}

// declarations

/// Words joined by `_`, with other characters replaced by `_` (17.3).
pub fn c_symbol(name: &str) -> String {
    name.split_whitespace()
        .map(|w| {
            w.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("_")
}

/// The C typedef name generated for an exported structure (17.3).
pub fn c_export_struct_symbol(name: &str) -> String {
    format!("lagom_{}", c_symbol(name))
}

/// C and C++ keywords that cannot name a generated C identifier.
pub fn is_c_cpp_keyword(name: &str) -> bool {
    matches!(
        name,
        "alignas" | "alignof" | "asm" | "auto" | "bool" | "break" | "case" | "catch"
            | "char" | "char8_t" | "char16_t" | "char32_t" | "class" | "co_await"
            | "co_return" | "co_yield" | "concept" | "const" | "constexpr" | "consteval"
            | "constinit" | "const_cast" | "continue" | "decltype" | "default" | "delete"
            | "do" | "double" | "dynamic_cast" | "else" | "enum" | "explicit" | "export"
            | "extern" | "false" | "final" | "float" | "for" | "friend" | "goto" | "if"
            | "import" | "inline" | "int" | "long" | "module" | "mutable" | "namespace"
            | "new" | "noexcept" | "nullptr" | "operator" | "override" | "private"
            | "protected" | "public" | "register" | "reinterpret_cast" | "requires"
            | "restrict" | "return" | "short" | "signed" | "sizeof" | "static"
            | "static_assert" | "static_cast" | "struct" | "switch" | "template" | "this"
            | "thread_local" | "throw" | "true" | "try" | "typedef" | "typeid" | "typename"
            | "union" | "unsigned" | "using" | "virtual" | "void" | "volatile"
            | "wchar_t" | "while" | "_Bool" | "_Complex" | "_Imaginary"
    )
}

/// One exported structure field's C member name (17.3).
pub fn c_identifier(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for (i, c) in raw.chars().enumerate() {
        if c.is_ascii_alphanumeric() || c == '_' {
            if i == 0 && c.is_ascii_digit() {
                out.push('_');
            }
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || is_c_cpp_keyword(&out) {
        fallback.to_string()
    } else {
        out
    }
}

#[derive(Debug, Clone)]
pub struct FunctionDecl {
    pub name: Name,
    pub params: Vec<Param>,
    pub returns: Option<TypeExpr>,
    pub can_fail: bool,
    /// `export function`: C ABI and a public symbol (17.3).
    pub exported: bool,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: Name,
    pub ty: TypeExpr,
    /// 9.6: `Owned` takes the caller's value; `Borrowed` loans it.
    pub mode: ParamMode,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamMode {
    None,
    Owned,
    Borrowed,
}

/// Methods lower to receiver-first functions named `method <class> <name>`.
#[derive(Debug)]
pub struct ClassDecl {
    pub name: Name,
    pub fields: Vec<FieldDecl>,
    /// Named constructors; multiple clauses dispatch by argument names (D-14).
    pub constructions: Vec<FunctionDecl>,
    /// (plain name, synthesized receiver-first function).
    pub methods: Vec<(Name, FunctionDecl)>,
    pub extends: Option<Name>,
    pub does: Vec<Name>,
    /// Synthesized as the receiver-first `deinit <class>` function (10.4).
    pub deinit: Option<FunctionDecl>,
    pub span: Span,
}

/// A `can` line with a body is a default implementation.
#[derive(Debug)]
pub struct InterfaceDecl {
    pub name: Name,
    /// (plain name, optional default body).
    pub methods: Vec<(Name, Option<FunctionDecl>)>,
    pub span: Span,
}

#[derive(Debug)]
pub struct StructureDecl {
    pub name: Name,
    pub fields: Vec<FieldDecl>,
    pub is_c: bool,
    pub exported: bool,
    pub packed: Option<i64>,
    pub align: Option<i64>,
    pub span: Span,
}

#[derive(Debug)]
pub struct FieldDecl {
    pub name: Name,
    pub ty: TypeExpr,
    /// Shared field: only the class's own methods may touch it (14.4).
    pub shared: bool,
    pub span: Span,
}

#[derive(Debug)]
pub struct TestDecl {
    pub name: String,
    pub name_span: Span,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug)]
pub struct UseDecl {
    pub module: Name,
    pub imports: Option<Vec<Name>>,
    pub span: Span,
}

// statements

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

impl Block {
    pub fn new(stmts: Vec<Stmt>, span: Span) -> Self {
        Block { stmts, span }
    }
}

#[derive(Debug, Clone)]
pub struct TryBinding {
    pub name: Name,
    pub from: Expr,
    pub to: Expr,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Make {
        mutable: bool,
        name: Name,
        value: Expr,
        annotation: Option<TypeExpr>,
        span: Span,
    },
    Set {
        target: Target,
        value: Expr,
        span: Span,
    },
    Change {
        decrease: bool,
        target: Target,
        value: Expr,
        span: Span,
    },
    If {
        branches: Vec<(Expr, Block)>,
        otherwise: Option<Block>,
        span: Span,
    },
    Repeat(Repeat),
    Stop { span: Span },
    Next { span: Span },
    GiveBack { value: Expr, span: Span },
    FailWith { value: Expr, span: Span },
    Attempt { expr: Box<Expr>, tail: Option<AttemptTail>, span: Span },
    CheckThat { expr: Expr, span: Span },
    /// Property test: each trial samples every binding, then runs the body.
    TryMany { times: i64, bindings: Vec<TryBinding>, body: Block, span: Span },
    Match { scrutinee: Expr, arms: Vec<(Pattern, Block)>, otherwise: Option<Block>, span: Span },
    ExprStmt { expr: Expr, span: Span },
    /// One spawn; the region joins at `wait for all tasks` or function exit.
    StartTask {
        body: Block,
        /// `keep going`: this task's failure does not fail the region.
        keep_going: bool,
        span: Span,
    },
    WaitForAllTasks { span: Span },
    /// `unsafe [because "reason"]`: no runtime effect; the checker requires the reason.
    Unsafe {
        because: Option<String>,
        body: Block,
        span: Span,
    },
    AtomicUpdate {
        target: Name,
        value: Expr,
        ordering: AtomicOrdering,
        span: Span,
    },
    CompareAndExchange {
        target: Name,
        expected: Expr,
        replacement: Expr,
        ordering: AtomicOrdering,
        span: Span,
    },
    /// `arena` is `Some(name)` for `within arena <name>`, `None` for `within owning`.
    Within {
        arena: Option<Name>,
        body: Block,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Literal { value: PatternLiteral, span: Span },
    /// A binding, or a tag test (`blank`, `nothing`, `something`).
    Name { name: Name },
    Variant { name: Name, fields: Vec<(Name, Pattern)>, span: Span },
    Something { inner: Box<Pattern>, span: Span },
    Pair { first: Box<Pattern>, second: Box<Pattern>, span: Span },
    Wildcard,
}

#[derive(Debug, Clone)]
pub enum PatternLiteral {
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
    Nothing,
}

#[derive(Debug, Clone)]
pub enum Repeat {
    /// Literal count only (G-3).
    Count { times: (i64, Span), binding: Option<Name>, body: Block, span: Span },
    While { cond: Expr, body: Block, span: Span },
    /// Item and optional position index (G-1).
    ForEach {
        item: Name,
        index: Option<Name>,
        iter: Expr,
        body: Block,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub enum AttemptTail {
    Propagate,
    /// Binds `problem` and `result`.
    IfItFails { then_block: Block, otherwise: Option<Block> },
    As { name: Name, block: Block, otherwise: Option<Block> },
}

#[derive(Debug, Clone)]
pub struct Target {
    pub base: Name,
    pub accessors: Vec<Accessor>,
    pub span: Span,
}

/// `at 2` (index) or `of p` (field).
#[derive(Debug, Clone)]
pub enum Accessor {
    At { index: Expr, span: Span },
    Of { field: Name, span: Span },
}

// expressions

#[derive(Debug, Clone)]
pub enum Expr {
    Int { value: i64, span: Span },
    Float { value: f64, span: Span },
    Text { value: String, span: Span },
    Bool { value: bool, span: Span },
    Nothing { span: Span },
    Name { name: Name, span: Span },
    /// Literal text and `{expr}` pieces; desugared in HIR (7.7).
    Interp { parts: Vec<InterpPart>, span: Span },
    Group { inner: Box<Expr>, span: Span },
    Neg { inner: Box<Expr>, span: Span },
    Binary { op: BinOp, left: Box<Expr>, right: Box<Expr>, span: Span },
    Not { inner: Box<Expr>, span: Span },
    /// Boxed to break the `CallExpr`/`Arg`/`Expr` cycle.
    Call(Box<CallExpr>),
    /// `something with value v`: lowers to `v` (D-34).
    SomeValue { value: Box<Expr>, span: Span },
    ListLit { elements: Vec<Expr>, span: Span },
    MapLit { entries: Vec<(Expr, Expr)>, span: Span },
    PairLit { first: Box<Expr>, second: Box<Expr>, span: Span },
    StructLit { name: Name, fields: Vec<(Name, Expr)>, span: Span },
    /// All fields must be initialized; checked by sema (10.3).
    NewObject { name: Name, fields: Vec<(Name, Expr)>, span: Span },
    VariantLit { name: Name, fields: Vec<(Name, Expr)>, span: Span },
    AttemptExpr { expr: Box<Expr>, span: Span },
    Lambda { params: Vec<Name>, body: LambdaBody, span: Span },
    /// `a channel of T` is the construction; `elem` rides along for `fmt` (14.3).
    ChannelLit { elem: Box<TypeExpr>, span: Span },
    Allocate { elem: Box<TypeExpr>, size: Box<Expr>, span: Span },
    RawStore { value: Box<Expr>, pointer: Box<Expr>, span: Span },
    ReinterpretPointer { value: Box<Expr>, to: Box<TypeExpr>, span: Span },
    /// `an atomic number` / `an atomic boolean`, starting at 0 / false.
    AtomicNew { boolean: bool, span: Span },
    AtomicLoad { target: Box<Expr>, ordering: AtomicOrdering, span: Span },
    AtomicStore { value: Box<Expr>, target: Box<Expr>, ordering: AtomicOrdering, span: Span },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicOrdering {
    Relaxed,
    Acquire,
    Release,
    AcquireRelease,
    SeqCst,
}

#[derive(Debug, Clone)]
pub enum LambdaBody {
    Block(Block),
    Inline(Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    /// Promotes to decimal (D-7).
    Div,
    /// Floor division (D-7).
    DivEvenly,
    Rem,
    And,
    Or,
    Equal,
    NotEqual,
    Greater,
    Less,
    AtLeast,
    AtMost,
}

#[derive(Debug, Clone)]
pub enum InterpPart {
    Lit(String),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct CallExpr {
    pub callee: Name,
    pub first: Option<Box<Arg>>,
    pub preps: Vec<(Prep, Arg)>,
    pub and_args: Vec<Arg>,
    pub with_args: Vec<(Name, Arg)>,
    pub using_arg: Option<Box<Expr>>,
    /// Filter sugar; desugars in sema to a `using` lambda (R-3).
    pub where_expr: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prep {
    Of,
    At,
    From,
    To,
}

#[derive(Debug, Clone)]
pub struct Arg {
    pub expr: Box<Expr>,
    pub span: Span,
}

// names and types

/// Words stored separately for sema's greedy multi-word resolution (7.0.3).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Name {
    pub words: Vec<String>,
    pub span: Span,
}

impl Name {
    pub fn display(&self) -> String {
        self.words.join(" ")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeExpr {
    Number,
    Decimal,
    Text,
    Boolean,
    List(Box<TypeExpr>),
    Map(Box<TypeExpr>, Box<TypeExpr>),
    Channel(Box<TypeExpr>),
    Pair(Box<TypeExpr>, Box<TypeExpr>),
    Byte,
    RawPointer(Box<TypeExpr>),
    FixedNumber { signed: bool, bits: i64 },
    FixedDecimal { bits: i64 },
    User(Name),
    OptionT(Box<TypeExpr>),
    /// `anything` / `some type`, optionally `that does <interface>` (12.1-12.3).
    TypeParam {
        iface: Option<(String, Span)>,
    },
    CNumber,
    CDecimal,
    CString,
    Inferred,
}

impl TypeExpr {
    pub fn display(&self) -> String {
        match self {
            TypeExpr::Number => "number".into(),
            TypeExpr::Decimal => "decimal".into(),
            TypeExpr::Text => "text".into(),
            TypeExpr::Boolean => "boolean".into(),
            TypeExpr::List(t) => format!("a list of {}", t.display()),
            TypeExpr::Map(k, v) => format!("a map from {} to {}", k.display(), v.display()),
            TypeExpr::Channel(t) => format!("a channel of {}", t.display()),
            TypeExpr::Pair(a, b) => format!("a pair of {} and {}", a.display(), b.display()),
            TypeExpr::Byte => "byte".into(),
            TypeExpr::RawPointer(t) => format!("a raw pointer to {}", t.display()),
            TypeExpr::FixedNumber { signed, bits } => {
                format!("{} {bits} bit number", if *signed { "signed" } else { "unsigned" })
            }
            TypeExpr::FixedDecimal { bits } => format!("a {bits} bit decimal"),
            TypeExpr::User(n) => n.display(),
            TypeExpr::OptionT(t) => format!("{}?", t.display()),
            TypeExpr::TypeParam { iface: None } => "anything".into(),
            TypeExpr::TypeParam {
                iface: Some((i, _)),
            } => format!("anything that does {i}"),
            TypeExpr::CNumber => "a C number".into(),
            TypeExpr::CDecimal => "a C decimal".into(),
            TypeExpr::CString => "a C string".into(),
            TypeExpr::Inferred => "inferred".into(),
        }
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    fn name(words: &[&str], span: Span) -> Name {
        Name { words: words.iter().map(|s| s.to_string()).collect(), span }
    }

    #[test]
    fn c_symbol_keeps_identifier_characters() {
        assert_eq!(c_symbol("add"), "add");
        assert_eq!(c_symbol("lagom_add"), "lagom_add");
        assert_eq!(c_symbol("a1"), "a1");
        assert_eq!(c_symbol("x_2_y"), "x_2_y");
    }

    #[test]
    fn c_symbol_joins_words_with_one_underscore() {
        assert_eq!(c_symbol("lagom add"), "lagom_add");
        assert_eq!(c_symbol("one two three"), "one_two_three");
        assert_eq!(c_symbol("  leading   and   trailing  "), "leading_and_trailing");
    }

    #[test]
    fn c_symbol_replaces_non_identifier_characters() {
        assert_eq!(c_symbol("foo-bar"), "foo_bar");
        assert_eq!(c_symbol("a!b?c"), "a_b_c");
        assert_eq!(c_symbol("x.y"), "x_y");
        assert_eq!(c_symbol("caf\u{e9}"), "caf_");
    }

    #[test]
    fn c_symbol_handles_empty_input() {
        assert_eq!(c_symbol(""), "");
        assert_eq!(c_symbol("   \t  "), "");
    }

    #[test]
    fn name_display_joins_words_with_spaces() {
        assert_eq!(name(&["score"], Span::new(0, 1)).display(), "score");
        assert_eq!(name(&["top", "score"], Span::new(0, 1)).display(), "top score");
        assert_eq!(name(&["a", "b", "c"], Span::new(0, 1)).display(), "a b c");
        assert_eq!(name(&[], Span::new(0, 1)).display(), "");
    }

    #[test]
    fn name_hash_and_eq_treat_words_and_span_together() {
        let a = name(&["score"], Span::new(0, 5));
        let b = name(&["score"], Span::new(0, 5));
        let c = name(&["score"], Span::new(1, 6));
        let d = name(&["other"], Span::new(0, 5));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        let mut seen = HashSet::new();
        assert!(seen.insert(a.clone()));
        assert!(!seen.insert(b));
        assert!(seen.insert(c));
        let mut map = HashMap::new();
        map.insert(a, 1);
        assert_eq!(map.get(&name(&["score"], Span::new(0, 5))), Some(&1));
    }

    #[test]
    fn type_expr_displays_primitives() {
        assert_eq!(TypeExpr::Number.display(), "number");
        assert_eq!(TypeExpr::Decimal.display(), "decimal");
        assert_eq!(TypeExpr::Text.display(), "text");
        assert_eq!(TypeExpr::Boolean.display(), "boolean");
        assert_eq!(TypeExpr::Inferred.display(), "inferred");
    }

    #[test]
    fn type_expr_displays_nested_collections() {
        assert_eq!(TypeExpr::List(Box::new(TypeExpr::Number)).display(), "a list of number");
        assert_eq!(
            TypeExpr::List(Box::new(TypeExpr::List(Box::new(TypeExpr::Text)))).display(),
            "a list of a list of text"
        );
        assert_eq!(
            TypeExpr::Map(Box::new(TypeExpr::Text), Box::new(TypeExpr::Number)).display(),
            "a map from text to number"
        );
        assert_eq!(
            TypeExpr::Pair(Box::new(TypeExpr::Number), Box::new(TypeExpr::Boolean)).display(),
            "a pair of number and boolean"
        );
        assert_eq!(
            TypeExpr::Channel(Box::new(TypeExpr::Decimal)).display(),
            "a channel of decimal"
        );
    }

    #[test]
    fn type_expr_displays_options_users_and_constraints() {
        assert_eq!(TypeExpr::OptionT(Box::new(TypeExpr::Text)).display(), "text?");
        assert_eq!(
            TypeExpr::OptionT(Box::new(TypeExpr::List(Box::new(TypeExpr::Number)))).display(),
            "a list of number?"
        );
        assert_eq!(
            TypeExpr::User(name(&["shape"], Span::default())).display(),
            "shape"
        );
        assert_eq!(
            TypeExpr::User(name(&["top", "score"], Span::default())).display(),
            "top score"
        );
        assert_eq!(TypeExpr::TypeParam { iface: None }.display(), "anything");
        assert_eq!(
            TypeExpr::TypeParam { iface: Some(("drawable".to_string(), Span::default())) }
                .display(),
            "anything that does drawable"
        );
    }

    #[test]
    fn type_expr_displays_c_types() {
        assert_eq!(TypeExpr::CNumber.display(), "a C number");
        assert_eq!(TypeExpr::CDecimal.display(), "a C decimal");
        assert_eq!(TypeExpr::CString.display(), "a C string");
    }

    #[test]
    fn type_expr_equality_is_structural() {
        assert_eq!(TypeExpr::Number, TypeExpr::Number);
        assert_ne!(TypeExpr::Number, TypeExpr::Decimal);
        assert_ne!(TypeExpr::Text, TypeExpr::Boolean);
        assert_eq!(
            TypeExpr::List(Box::new(TypeExpr::Number)),
            TypeExpr::List(Box::new(TypeExpr::Number))
        );
        assert_ne!(
            TypeExpr::List(Box::new(TypeExpr::Number)),
            TypeExpr::List(Box::new(TypeExpr::Text))
        );
        assert_ne!(
            TypeExpr::Map(Box::new(TypeExpr::Text), Box::new(TypeExpr::Number)),
            TypeExpr::Map(Box::new(TypeExpr::Text), Box::new(TypeExpr::Text))
        );
        assert_ne!(
            TypeExpr::Pair(Box::new(TypeExpr::Number), Box::new(TypeExpr::Text)),
            TypeExpr::Pair(Box::new(TypeExpr::Text), Box::new(TypeExpr::Number))
        );
        assert_eq!(
            TypeExpr::OptionT(Box::new(TypeExpr::Number)),
            TypeExpr::OptionT(Box::new(TypeExpr::Number))
        );
        assert_ne!(
            TypeExpr::TypeParam { iface: None },
            TypeExpr::TypeParam { iface: Some(("x".into(), Span::default())) }
        );
    }

    fn alias(ty: TypeExpr) -> TypeAliasDecl {
        TypeAliasDecl {
            name: name(&["alias"], Span::new(0, 3)),
            ty,
            span: Span::new(0, 10),
        }
    }

    #[test]
    fn ty_span_user_target_uses_the_target_span() {
        let n = name(&["score"], Span::new(15, 20));
        assert_eq!(alias(TypeExpr::User(n)).ty_span(), Span::new(15, 20));
    }

    #[test]
    fn ty_span_collection_target_uses_inner_user_span_on_the_left() {
        let user = || name(&["score"], Span::new(15, 20));
        assert_eq!(
            alias(TypeExpr::List(Box::new(TypeExpr::User(user())))).ty_span(),
            Span::new(15, 20)
        );
        assert_eq!(
            alias(TypeExpr::Map(
                Box::new(TypeExpr::User(user())),
                Box::new(TypeExpr::Number)
            ))
            .ty_span(),
            Span::new(15, 20)
        );
        assert_eq!(
            alias(TypeExpr::Pair(
                Box::new(TypeExpr::User(user())),
                Box::new(TypeExpr::Number)
            ))
            .ty_span(),
            Span::new(15, 20)
        );
        assert_eq!(
            alias(TypeExpr::Channel(Box::new(TypeExpr::User(user())))).ty_span(),
            Span::new(15, 20)
        );
    }

    #[test]
    fn ty_span_falls_back_to_the_alias_name_for_other_shapes() {
        let fallback = Span::new(0, 3);
        let user = || name(&["score"], Span::new(15, 20));
        assert_eq!(alias(TypeExpr::Number).ty_span(), fallback);
        assert_eq!(alias(TypeExpr::Text).ty_span(), fallback);
        assert_eq!(alias(TypeExpr::List(Box::new(TypeExpr::Number))).ty_span(), fallback);
        assert_eq!(
            alias(TypeExpr::List(Box::new(TypeExpr::List(Box::new(TypeExpr::User(user()))))))
                .ty_span(),
            fallback
        );
        assert_eq!(
            alias(TypeExpr::Map(
                Box::new(TypeExpr::Number),
                Box::new(TypeExpr::User(user()))
            ))
            .ty_span(),
            fallback
        );
        assert_eq!(
            alias(TypeExpr::Pair(
                Box::new(TypeExpr::Number),
                Box::new(TypeExpr::User(user()))
            ))
            .ty_span(),
            fallback
        );
        assert_eq!(
            alias(TypeExpr::OptionT(Box::new(TypeExpr::User(user())))).ty_span(),
            fallback
        );
    }

    #[test]
    fn block_new_keeps_statements_and_span() {
        let stmts = vec![
            Stmt::Stop { span: Span::new(1, 5) },
            Stmt::Next { span: Span::new(6, 10) },
        ];
        let span = Span::new(0, 12);
        let block = Block::new(stmts, span);
        assert_eq!(block.span, span);
        assert_eq!(block.stmts.len(), 2);
        assert!(matches!(block.stmts[0], Stmt::Stop { .. }));
        assert!(matches!(block.stmts[1], Stmt::Next { .. }));
    }

    #[test]
    fn param_mode_variants_are_distinct() {
        assert_eq!(ParamMode::None, ParamMode::None);
        assert_eq!(ParamMode::Owned, ParamMode::Owned);
        assert_eq!(ParamMode::Borrowed, ParamMode::Borrowed);
        assert_ne!(ParamMode::None, ParamMode::Owned);
        assert_ne!(ParamMode::None, ParamMode::Borrowed);
        assert_ne!(ParamMode::Owned, ParamMode::Borrowed);
    }

    #[test]
    fn bin_op_and_prep_derive_value_equality() {
        assert_eq!(BinOp::Add, BinOp::Add);
        assert_ne!(BinOp::Add, BinOp::Sub);
        assert_ne!(BinOp::And, BinOp::Or);
        assert_ne!(BinOp::Div, BinOp::DivEvenly);
        assert_eq!(Prep::Of, Prep::Of);
        assert_ne!(Prep::Of, Prep::At);
        let copied = BinOp::And;
        let also = copied;
        assert_eq!(copied, also);
    }
}
