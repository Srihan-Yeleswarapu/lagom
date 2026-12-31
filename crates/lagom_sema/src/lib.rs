// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom semantic analyzer: name resolution, type checking, diagnostics.
//! Spec: 00 §7.0.3, §7.9, §8, §13.1; docs/13 §3.

use std::collections::{HashMap, HashSet};

use lagom_ast as ast;
use lagom_ast::{Accessor, BinOp, CallExpr, Expr, Name, Prep, Program, Repeat, Stmt, TypeExpr};
use lagom_diagnostics::{Diagnostic, Diagnostics, Span};

// iterable protocol (11.3)

const ITERABLE_IFACE: &str = "iterable";

/// Requirement: returns the next value as an option; nothing ends the walk.
const ITERABLE_METHOD: &str = "give next";

// public surface

pub struct CheckedProgram {
    pub items: Vec<CheckedItem>,
    pub diags: Diagnostics,
    /// Per-node types keyed by span; HIR reads this for desugared nodes.
    pub node_types: HashMap<Span, Type>,
    /// Call span -> callee span (26.5).
    pub callee_spans: HashMap<Span, Span>,
    /// Call spans for flowing reads; HIR turns these into field/index nodes.
    pub read_spans: HashSet<Span>,
    /// Checked block-lambda bodies keyed by lambda span (11.1).
    pub lambda_bodies: HashMap<Span, Vec<CheckedStmt>>,
    /// Interface dispatch: interface name -> [(class, method callee)] in class order (12.3).
    pub iface_dispatch: Vec<(String, Vec<(String, String)>)>,
    /// Use span -> declaration span for goto-def (7.0.3).
    pub resolved_uses: HashMap<Span, Span>,
}

#[derive(Debug)]
pub enum CheckedItem {
    Use {
        module: String,
        span: Span,
    },
    Function(CheckedFunction),
    Structure(CheckedStructure),
    // class: fields plus receiver-first methods (10.2)
    Class {
        name: String,
        fields: Vec<(String, Type, Span)>,
        methods: Vec<(String, CheckedFunction)>,
        constructions: Vec<CheckedFunction>,
        // deinit <class> when the class has a finalizer (10.4)
        deinit: Option<CheckedFunction>,
    },
    // C library block: signatures plus library and symbol mapping (17.2)
    Foreign {
        library: String,
        functions: Vec<CheckedForeign>,
    },
    // at compile time: functions run at build time; exports become constants (16.2)
    Comptime {
        functions: Vec<CheckedFunction>,
        body: Vec<CheckedStmt>,
        exports: Vec<(String, Type)>,
        span: Span,
    },
    // kind variant table (7.12)
    Kind(CheckedKind),
    Test(CheckedFunction),
    Stmt(CheckedStmt),
}

/// Re-targeted name and/or re-typed receiver for a borrowed function (10.6).
pub struct FnOverride {
    pub name: Option<String>,
    pub recv_ty: Option<Type>,
}

#[derive(Debug)]
pub struct CheckedFunction {
    pub name: String,
    pub name_span: Span,
    pub params: Vec<CheckedParam>,
    pub returns: Option<Type>,
    pub can_fail: bool,
    /// `export function`: C ABI, signature restricted to bridge types (17.3).
    pub exported: bool,
    pub body: Vec<CheckedStmt>,
    pub span: Span,
}

#[derive(Debug)]
pub struct CheckedParam {
    pub name: String,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct CheckedForeign {
    pub name: String,
    pub symbol: String,
    pub library: String,
    pub params: Vec<Type>,
    pub ret: Type,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CFieldKind {
    Unsigned(u32),
    Signed(u32),
    Decimal(u32),
}

#[derive(Debug, Clone)]
pub struct CFieldLayout {
    pub name: String,
    pub offset: i64,
    pub size: i64,
    pub kind: CFieldKind,
}

/// Byte layout of a `C structure`: size, alignment, field offsets (17.3).
#[derive(Debug, Clone)]
pub struct CLayout {
    pub size: i64,
    pub align: i64,
    pub packed: Option<i64>,
    pub fields: Vec<CFieldLayout>,
}

#[derive(Debug, Clone)]
pub struct CheckedStructure {
    pub name: String,
    /// Fields in declaration order: (name, type, decl span).
    pub fields: Vec<(String, Type, Span)>,
    /// `shared` field names (14.4); empty for structures.
    pub shared: Vec<String>,
    /// Present only for `C structure` and `export structure` declarations (17.3).
    pub c_layout: Option<CLayout>,
    /// 17.3/M4: `export structure` — this layout may cross the C ABI boundary.
    pub exported: bool,
}

#[derive(Debug, Clone)]
pub struct CheckedKind {
    pub name: String,
    /// Variants in declaration order: (name, fields, span).
    pub variants: Vec<(String, Vec<(String, Type, Span)>, Span)>,
}

#[derive(Debug, Clone)]
pub struct CheckedStmt {
    pub kind: CheckedStmtKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum CheckedStmtKind {
    Make {
        mutable: bool,
        name: String,
        value: TypedExpr,
    },
    Set {
        target: TypedTarget,
        value: TypedExpr,
    },
    Change {
        decrease: bool,
        target: TypedTarget,
        value: TypedExpr,
    },
    If {
        branches: Vec<(TypedExpr, Vec<CheckedStmt>)>,
        otherwise: Option<Vec<CheckedStmt>>,
    },
    RepeatCount {
        times: i64,
        binding: Option<String>,
        body: Vec<CheckedStmt>,
    },
    RepeatWhile {
        cond: TypedExpr,
        body: Vec<CheckedStmt>,
    },
    RepeatForEach {
        item: String,
        index: Option<String>,
        iter: TypedExpr,
        // element type for class-iterable polls (11.3)
        poll_elem: Option<Type>,
        body: Vec<CheckedStmt>,
    },
    Stop,
    Next,
    GiveBack {
        value: TypedExpr,
    },
    FailWith {
        value: TypedExpr,
    },
    Attempt {
        inner: TypedExpr,
        tail: Option<CheckedAttemptTail>,
    },
    CheckThat {
        expr: TypedExpr,
    },
    // try many random (property testing)
    TryMany {
        times: i64,
        bindings: Vec<(String, Span, TypedExpr, TypedExpr)>,
        body: Vec<CheckedStmt>,
    },
    Match {
        scrutinee: TypedExpr,
        arms: Vec<(CheckedPattern, Vec<CheckedStmt>)>,
        otherwise: Option<Vec<CheckedStmt>>,
    },
    ExprStmt {
        expr: TypedExpr,
    },
    // start a task: body checked as a zero-param block-lambda (14.2)
    StartTask {
        // synthetic closure span; statements live under the body span in lambda_bodies
        lambda_span: Span,
        keep_going: bool,
    },
    WaitForAllTasks,
    Unsafe {
        body: Vec<CheckedStmt>,
    },
    /// `within owning` or `within arena <name>` (9.6/9.8); arena names the region for `free all at`.
    Within {
        arena: Option<String>,
        body: Vec<CheckedStmt>,
    },
}

#[derive(Debug, Clone)]
pub enum CheckedPattern {
    Literal {
        value: ast::PatternLiteral,
        span: Span,
    },
    Variant {
        kind: String,
        variant: String,
        fields: Vec<(String, CheckedPattern)>,
    },
    Something {
        inner: Box<CheckedPattern>,
        span: Span,
    },
    Pair {
        first: Box<CheckedPattern>,
        second: Box<CheckedPattern>,
        span: Span,
    },
    Binding {
        name: String,
        span: Span,
    },
    Wildcard,
}

#[derive(Debug, Clone)]
pub enum CheckedAttemptTail {
    Propagate,
    IfItFails {
        then_block: Vec<CheckedStmt>,
        otherwise: Option<Vec<CheckedStmt>>,
    },
    As {
        name: String,
        name_span: Span,
        block: Vec<CheckedStmt>,
        otherwise: Option<Vec<CheckedStmt>>,
    },
}

#[derive(Debug, Clone)]
pub struct TypedTarget {
    pub base: String,
    pub accessors: Vec<TypedAccessor>,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypedAccessor {
    At { index: TypedExpr },
    Of { field: String },
}

/// An expression with its checked type.
#[derive(Debug, Clone)]
pub struct TypedExpr {
    pub expr: Expr,
    pub ty: Type,
}

impl TypedExpr {
    pub fn span(&self) -> Span {
        expr_span(&self.expr)
    }
}

// types

#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Number,
    Decimal,
    Text,
    Boolean,
    List(Box<Type>),
    Channel(Box<Type>),
    Map(Box<Type>, Box<Type>),
    Pair(Box<Type>, Box<Type>),
    Option(Box<Type>),
    Struct(String),
    Kind(String),
    Function(Vec<Type>, Box<Type>),
    /// Failure value (always text at student level, S-10).
    Failure,
    /// Numeric literal before unification (R-15); defaults to number.
    NumericLit,
    /// Bare `nothing` (8.5); comparable only against options.
    NothingLit,
    /// Top type: any value assigns in; per-call-site unification (12.1).
    Anything,
    /// C `long long` (17.2); distinct from number so safe code cannot mix them.
    CNumber,
    CDecimal,
    /// C `const char *` (17.2): readable during the call.
    CString,
    Byte,
    RawPointer(Box<Type>),
    AtomicNumber,
    AtomicBoolean,
    /// Value satisfying an interface (12.3); dispatch goes through the 10.6 vtable.
    Iface(String),
    /// Unknown after an error.
    Error,
}

impl Type {
    pub fn display(&self) -> String {
        match self {
            Type::Number => "number".into(),
            Type::Decimal => "decimal".into(),
            Type::Text => "text".into(),
            Type::Boolean => "boolean".into(),
            Type::List(t) => format!("a list of {}", t.display()),
            Type::Channel(t) => format!("a channel of {}", t.display()),
            Type::Map(k, v) => format!("a map from {} to {}", k.display(), v.display()),
            Type::Pair(a, b) => format!("a pair of {} and {}", a.display(), b.display()),
            Type::Option(t) => format!("a {} or nothing", t.display()),
            Type::Struct(n) => n.clone(),
            Type::Kind(n) => n.clone(),
            Type::Function(params, ret) => {
                let ps: Vec<String> = params.iter().map(|p| p.display()).collect();
                format!("a function from {} to {}", ps.join(" and "), ret.display())
            }
            Type::Failure => "a failure value".into(),
            Type::NumericLit => "number".into(),
            Type::NothingLit => "nothing".into(),
            Type::Anything => "anything".into(),
            Type::CNumber => "C number".into(),
            Type::CDecimal => "C decimal".into(),
            Type::CString => "C string".into(),
            Type::Byte => "byte".into(),
            Type::RawPointer(t) => format!("a raw pointer to {}", t.display()),
            Type::AtomicNumber => "an atomic number".into(),
            Type::AtomicBoolean => "an atomic boolean".into(),
            Type::Iface(i) => format!("anything that does {i}"),
            Type::Error => "an unknown type (because of an earlier error)".into(),
        }
    }

    fn is_numeric(&self) -> bool {
        // 17.2: a C scalar compares as the type it carries.
        matches!(
            self,
            Type::Number | Type::Decimal | Type::NumericLit | Type::CNumber | Type::CDecimal
        )
    }
}

impl From<&TypeExpr> for Type {
    fn from(t: &TypeExpr) -> Self {
        match t {
            TypeExpr::Number => Type::Number,
            TypeExpr::Decimal => Type::Decimal,
            TypeExpr::Text => Type::Text,
            TypeExpr::Boolean => Type::Boolean,
            TypeExpr::CNumber => Type::CNumber,
            TypeExpr::CDecimal => Type::CDecimal,
            TypeExpr::CString => Type::CString,
            TypeExpr::List(e) => Type::List(Box::new(e.as_ref().into())),
            TypeExpr::Channel(e) => Type::Channel(Box::new(e.as_ref().into())),
            TypeExpr::Map(k, v) => {
                Type::Map(Box::new(k.as_ref().into()), Box::new(v.as_ref().into()))
            }
            TypeExpr::Pair(a, b) => {
                Type::Pair(Box::new(a.as_ref().into()), Box::new(b.as_ref().into()))
            }
            TypeExpr::Byte => Type::Byte,
            TypeExpr::RawPointer(t) => Type::RawPointer(Box::new(t.as_ref().into())),
            // fixed-width C field types run as plain number/decimal
            TypeExpr::FixedNumber { .. } => Type::Number,
            TypeExpr::FixedDecimal { .. } => Type::Decimal,
            TypeExpr::User(n) => {
                let name = n.display();
                if false {
                    Type::Struct(name)
                } else {
                    // a user name may be a structure or kind; user_type decides
                    Type::Struct(name)
                }
            }
            TypeExpr::OptionT(t) => Type::Option(Box::new(t.as_ref().into())),
            // constrained parameter (12.3): static type stays the type parameter
            TypeExpr::TypeParam {
                iface: Some((iname, _)),
            } => Type::Iface(iname.clone()),
            TypeExpr::TypeParam { iface: None } => Type::Anything,
            TypeExpr::Inferred => Type::Error,
        }
    }
}

// checker state

#[derive(Clone)]
struct Callable {
    params: Vec<Type>,
    ret: Type,
    can_fail: bool,
    origin: Origin,
}

#[derive(Clone, Copy, PartialEq)]
enum Origin {
    User,
    Standard,
    Math,
}

#[derive(Clone)]
struct Binding {
    ty: Type,
    mutable: bool,
    span: Span,
    /// Set when an `owned` call moved the binding (9.6).
    moved: bool,
}

struct Scope {
    bindings: HashMap<String, Binding>,
    order: Vec<String>,
}

/// Body kind for `gives back` rules.
#[derive(Clone, Copy, PartialEq)]
enum Body {
    Function,
    Test,
    Top,
}

pub struct Checker<'a> {
    src: &'a str,
    functions: HashMap<String, Callable>,
    structs: HashMap<String, CheckedStructure>,
    /// Class field tables (10.2); class values use `Type::Struct(name)` too.
    classes: HashMap<String, CheckedStructure>,
    /// Resolved type aliases (8.4).
    aliases: HashMap<String, Type>,
    // raw alias target spans, drained by resolve_alias_table
    pending_alias_spans: HashMap<String, Span>,
    /// Kind variant tables (7.12).
    kinds: HashMap<String, CheckedKind>,
    used_modules: Vec<String>,
    scopes: Vec<Scope>,
    current_returns: Option<Type>,
    // current function declared can fail (13.1)
    current_can_fail: bool,
    // inside a `start a task` body: failures need no outer can fail (14.2)
    in_task_body: bool,
    // construction clauses: (class, function name, param names) (10.3)
    ctor_clauses: Vec<(String, String, Vec<String>)>,
    // per clause: how many times each field is set (10.3)
    ctor_sets: Vec<(String, String, usize)>,
    // enclosing attempt handler depth (E0302)
    attempt_depth: usize,
    // inside a finalizer body; can-fail sites are E0377 (10.4)
    in_deinit: bool,
    // guard against re-dispatching synthesized `a new C` receivers
    construction_depth: usize,
    /// Class whose method is being checked; bare fields read its fields (10.2).
    current_method_class: Option<String>,
    // enclosing `within owning` region depth (9.6)
    in_owning: usize,
    // callable name -> parameter transfer modes (9.6)
    param_modes: HashMap<String, Vec<ast::ParamMode>>,
    // foreign name -> (library, C symbol) (17.2)
    foreign_sites: HashMap<String, (String, String)>,
    // enclosing `unsafe` region depth (18.1)
    in_unsafe: usize,
    // enclosing arena names, innermost last (9.8)
    arena_stack: Vec<String>,
    // method being checked: `myself` calls skip it (calling up, 10.5)
    current_checked_name: Option<String>,
    // interface name -> requirement names (10.6)
    interfaces: HashMap<String, Vec<String>>,
    // interface default-bodied methods plus declaration spans (10.6)
    interface_defaults: HashMap<String, Vec<ast::FunctionDecl>>,
    // class -> (base class, base name span) (10.5)
    class_base: HashMap<String, (String, Span)>,
    // class -> `does` claims with spans (10.6)
    class_ifaces: HashMap<String, Vec<(String, Span)>>,
    loop_depth: usize,
    // names narrowed to the inner type by an `is nothing` branch (8.5)
    narrowed: Vec<(String, Type)>,
    current_body: Body,
    node_types: HashMap<Span, Type>,
    callee_spans: HashMap<Span, Span>,
    read_spans: HashSet<Span>,
    resolved_uses: HashMap<Span, Span>,
    // callable display name -> declaration span (goto-def, rename)
    function_spans: HashMap<String, Span>,
    // C symbol -> declaring function (17.3)
    exported_symbols: HashMap<String, Span>,
    // generated C typedef -> declaring exported structure (17.3)
    exported_struct_types: HashMap<String, Span>,
    lambda_bodies: HashMap<Span, Vec<CheckedStmt>>,
    // whether a task spawned before the current join; join without spawn is E0390 (14.2)
    saw_spawn_in_body: bool,
    // function name for E0390
    current_fn_display: String,
    pub diags: Diagnostics,
}


pub fn check(program: &Program, src: &str) -> CheckedProgram {
    let mut cx = Checker {
        src,
        functions: HashMap::new(),
        structs: HashMap::new(),
        classes: HashMap::new(),
        aliases: HashMap::new(),
        pending_alias_spans: HashMap::new(),
        kinds: HashMap::new(),
        used_modules: Vec::new(),
        scopes: vec![Scope {
            bindings: HashMap::new(),
            order: Vec::new(),
        }],
        narrowed: Vec::new(),
        current_returns: None,
        current_can_fail: false,
        in_task_body: false,
        ctor_clauses: Vec::new(),
        ctor_sets: Vec::new(),
        attempt_depth: 0,
        in_deinit: false,
        current_method_class: None,
        in_owning: 0,
        param_modes: HashMap::new(),
        foreign_sites: HashMap::new(),
        in_unsafe: 0,
        arena_stack: Vec::new(),
        current_checked_name: None,
        construction_depth: 0,
        interfaces: HashMap::new(),
        interface_defaults: HashMap::new(),
        class_base: HashMap::new(),
        class_ifaces: HashMap::new(),
        loop_depth: 0,
        current_body: Body::Top,
        saw_spawn_in_body: false,
        current_fn_display: String::new(),
        node_types: HashMap::new(),
        callee_spans: HashMap::new(),
        read_spans: HashSet::new(),
        lambda_bodies: HashMap::new(),
        resolved_uses: HashMap::new(),
        function_spans: HashMap::new(),
        exported_symbols: HashMap::new(),
        exported_struct_types: HashMap::new(),
        diags: Diagnostics::new(),
    };
    cx.install_builtins();
    cx.current_body = Body::Top;
    cx.check_program(program)
}

impl<'a> Checker<'a> {
    // standard builtins and math table (S-7, G-9); polymorphic names dispatch in check_call
    fn install_builtins(&mut self) {
        let add = |name: &str, cx: &mut Self| {
            cx.functions.insert(
                name.to_string(),
                Callable {
                    params: vec![],
                    ret: Type::Error,
                    can_fail: false,
                    origin: Origin::Standard,
                },
            );
        };
        for name in [
            "say",
            "ask",
            "number",
            "decimal",
            "text",
            "random",
            "first",
            "size",
            "join",
            "uppercase",
            "lowercase",
            "trim",
        ] {
            add(name, self);
        }
        for name in ["square root", "floor", "bigger", "smaller"] {
            self.functions.insert(
                name.to_string(),
                Callable {
                    params: vec![],
                    ret: Type::Error,
                    can_fail: false,
                    origin: Origin::Math,
                },
            );
        }
        // M1 stdlib: files, json, combinators, tasks; arity is for resolution only
        for name in ["send", "receive"] {
            add(name, self);
        }
        self.functions.insert(
            "send".to_string(),
            Callable {
                params: vec![Type::Error, Type::Error],
                ret: Type::Error,
                can_fail: false,
                origin: Origin::Standard,
            },
        );
        for name in ["map", "keep", "combine", "split", "contains", "sort"] {
            add(name, self);
        }
        // M4 stdlib: the `text` module's extra text operations (`use text`).
        for name in ["starts with", "ends with"] {
            self.functions.insert(
                name.to_string(),
                Callable {
                    params: vec![Type::Text, Type::Text],
                    ret: Type::Boolean,
                    can_fail: false,
                    origin: Origin::Standard,
                },
            );
        }
        self.functions.insert(
            "replace".to_string(),
            Callable {
                params: vec![Type::Text, Type::Text, Type::Text],
                ret: Type::Text,
                can_fail: false,
                origin: Origin::Standard,
            },
        );
        // raw memory and arena builtins (18.3/9.8)
        for (name, nparams) in [("allocate", 1usize), ("deallocate", 1usize), ("load byte", 1usize), ("free all", 1usize)] {
            self.functions.insert(
                name.to_string(),
                Callable {
                    params: vec![Type::Error; nparams],
                    ret: Type::Error,
                    can_fail: false,
                    origin: Origin::Standard,
                },
            );
        }
        // two-argument builtins need real arity for callee splitting
        for name in ["split", "contains", "combine", "bigger", "smaller"] {
            self.functions.insert(
                name.to_string(),
                Callable {
                    params: vec![Type::Error, Type::Error],
                    ret: Type::Error,
                    can_fail: false,
                    origin: Origin::Standard,
                },
            );
        }
        self.functions.insert(
            "open file".to_string(),
            Callable {
                params: vec![Type::Text],
                ret: Type::Error,
                can_fail: true,
                origin: Origin::Standard,
            },
        );
        for (name, nparams) in [
            ("write file", 2usize),
            ("append file", 2usize),
            ("delete file", 1usize),
            ("file size", 1usize),
        ] {
            self.functions.insert(
                name.to_string(),
                Callable {
                    params: vec![Type::Error; nparams],
                    ret: Type::Error,
                    can_fail: true,
                    origin: Origin::Standard,
                },
            );
        }
        // network ops; can-fail set matches the dispatch below
        for (name, nparams, fails) in [
            ("open listener", 1usize, true),
            ("open connection", 2usize, true),
            ("expect connection", 1usize, true),
            ("put", 2usize, true),
            ("take", 1usize, true),
            ("port", 1usize, false),
            ("close", 1usize, false),
        ] {
            self.functions.insert(
                name.to_string(),
                Callable {
                    params: vec![Type::Error; nparams],
                    ret: Type::Error,
                    can_fail: fails,
                    origin: Origin::Standard,
                },
            );
        }
        self.functions.insert(
            "file exists".to_string(),
            Callable {
                params: vec![],
                ret: Type::Error,
                can_fail: false,
                origin: Origin::Standard,
            },
        );
        self.functions.insert(
            "json".to_string(),
            Callable {
                params: vec![],
                ret: Type::Error,
                can_fail: true,
                origin: Origin::Standard,
            },
        );
        self.functions.insert(
            "json text".to_string(),
            Callable {
                params: vec![],
                ret: Type::Error,
                can_fail: false,
                origin: Origin::Standard,
            },
        );
        self.functions.insert(
            "call".to_string(),
            Callable {
                params: vec![],
                ret: Type::Error,
                can_fail: false,
                origin: Origin::Standard,
            },
        );
        // M4 stdlib batteries: csv, environment, time, testing, errors.
        for (name, params, can_fail) in [
            ("parse csv", vec![Type::Text], true),
            ("csv text", vec![Type::List(Box::new(Type::List(Box::new(Type::Text))))], false),
            ("environment variable", vec![Type::Text], false),
            ("environment variables", vec![], false),
            ("current time", vec![], false),
            ("monotonic time", vec![], false),
            ("utc time", vec![Type::Number], false),
            ("ensure equal", vec![Type::Error, Type::Error], false),
            ("ensure different", vec![Type::Error, Type::Error], false),
            ("error", vec![Type::Text], false),
            ("annotate error", vec![Type::Text, Type::Text], false),
        ] {
            self.functions.insert(
                name.to_string(),
                Callable {
                    params,
                    ret: Type::Error,
                    can_fail,
                    origin: Origin::Standard,
                },
            );
        }
        // number/decimal from text can fail (D-39)
        self.functions.get_mut("number").unwrap().can_fail = true;
        self.functions.get_mut("decimal").unwrap().can_fail = true;
    }

    fn is_used(&self, module: &str) -> bool {
        self.used_modules.iter().any(|m| m == module)
    }

    /// E0353: a module battery's names are visible only after `use <module>`.
    fn require_module_used(&mut self, callee: &str, module: &str, span: Span) {
        if !self.is_used(module) {
            self.diags.push(
                Diagnostic::error(
                    "E0353",
                    format!("`{callee}` is in the `{module}` module — write `use {module}` at the top of the file."),
                    span,
                )
                .with_fix(format!("use {module}"))
                .with_fix_why("the name belongs to the module, and a module's functions are only in scope once the file uses it"),
            );
        }
    }

    // two passes: signatures, then bodies

    fn check_program(&mut self, program: &Program) -> CheckedProgram {
        for item in &program.items {
            match item {
                ast::Item::Use(u) => self.register_use(u),
                ast::Item::Structure(s) => self.register_structure(s),
                ast::Item::Class(c) => self.register_class(c),
                ast::Item::Interface(i) => self.register_interface(i),
                ast::Item::Kind(k) => self.register_kind(k),
                ast::Item::TypeAlias(a) => self.register_type_alias(a),
                ast::Item::Function(_) => {}
                _ => {}
            }
        }
        // aliases resolve order-free (7.13); signatures register after the table flattens
        self.resolve_alias_table();
        for item in &program.items {
            match item {
                ast::Item::Function(f) => self.register_function_sig(f),
                // C declarations register callables and symbols (17.2)
                ast::Item::CLibrary(c) => self.register_foreign(c),
                // comptime region functions are ordinary callables (16.2)
                ast::Item::Comptime(c) => {
                    for f in &c.functions {
                        self.register_function_sig(f);
                    }
                }
                ast::Item::Class(c) => {
                    // methods register as receiver-first functions (R-2)
                    for (_, m) in &c.methods {
                        self.register_function_sig(m);
                    }
                    if let Some(d) = &c.deinit {
                        self.register_function_sig(d);
                    }
                    for c2 in &c.constructions {
                        self.register_function_sig(c2);
                        // construction clause dispatch: (class, function, params) and set counts (10.3)
                        let pnames = c2.params.iter().skip(1).map(|p| p.name.display()).collect();
                        self.ctor_clauses
                            .push((c.name.display(), c2.name.display(), pnames));
                        if let Some(fields) = self.classes.get(&c.name.display()) {
                            for (n, _, _) in &fields.fields {
                                self.ctor_sets.push((c2.name.display(), n.clone(), 0));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        // built-in iterable protocol: behaves like an interface with give next (11.3)
        self.interfaces
            .entry(ITERABLE_IFACE.to_string())
            .or_insert_with(|| vec![ITERABLE_METHOD.to_string()]);
        // validate class headers after all signatures: extends chains, does claims, inherited fields (10.5/10.6)
        self.validate_class_headers();
        // check the give next protocol's shape (11.3)
        self.validate_iterable_protocol();
        // 12.3: register iface <I> <m> dispatch callables for every requirement
        self.register_iface_callables();
        // pass 2: bodies
        let mut items = Vec::new();
        for item in &program.items {
            match item {
                ast::Item::Use(u) => items.push(CheckedItem::Use {
                    module: u.module.display(),
                    span: u.span,
                }),
                ast::Item::Function(f) => items.push(CheckedItem::Function(self.check_function(f))),
                ast::Item::Comptime(c) => {
                    let mut functions = Vec::new();
                    for f in &c.functions {
                        functions.push(self.check_function(f));
                    }
                    self.current_body = Body::Top;
                    let mut body = Vec::new();
                    let mut exports = Vec::new();
                    for s in &c.body {
                        let checked = self.check_stmt(s);
                        if let CheckedStmtKind::Make { name, value, .. } = &checked.kind {
                            let ty = value.ty.clone();
                            match ty {
                                Type::NumericLit => exports.push((name.clone(), Type::Number)),
                                _ if embeddable(&ty) => exports.push((name.clone(), ty)),
                                Type::Error => self.diags.push(
                                    Diagnostic::error(
                                        "E0411",
                                        format!(
                                            "The type of `{name}` is unknown, so it cannot be embedded."
                                        ),
                                        checked.span,
                                    )
                                    .with_explanation(
                                        "A compile-time constant needs a known type. A call to a function whose return type is inferred (no `returns` clause) is the usual cause: add the clause, or bind a value whose type is explicit.",
                                    )
                                    .with_fix("add `returns a number` to the function this calls"),
                                ),
                                _ => self.diags.push(
                                    Diagnostic::error(
                                        "E0409",
                                        format!(
                                            "`{name}` is {} — a compile-time constant must be a number, decimal, text, boolean, list, map, or pair of those.",
                                            ty.display()
                                        ),
                                        checked.span,
                                    )
                                    .with_explanation(
                                        "Value-level comptime embeds constants built from numbers, decimals, text, booleans, lists, maps, and pairs. Class instances, closures, and structures need the aggregate slice that follows; keep those inside the region for now.",
                                    )
                                    .with_fix("make limit equal to a computed number"),
                                ),
                            }
                        }
                        body.push(checked);
                    }
                    items.push(CheckedItem::Comptime {
                        functions,
                        body,
                        exports,
                        span: c.span,
                    });
                }
                ast::Item::CLibrary(c) => {
                    let functions: Vec<CheckedForeign> = c
                        .functions
                        .iter()
                        .map(|f| CheckedForeign {
                            name: f.name.display(),
                            symbol: f
                                .symbol
                                .clone()
                                .unwrap_or_else(|| f.name.words.join("_")),
                            library: c.library.clone(),
                            params: f
                                .params
                                .iter()
                                .map(|p| self.user_type((&p.ty).into()))
                                .collect(),
                            ret: self.user_type((&f.returns).into()),
                            span: f.span,
                        })
                        .collect();
                    items.push(CheckedItem::Foreign {
                        library: c.library.clone(),
                        functions,
                    });
                }
                ast::Item::Interface(_) => {}
                ast::Item::Class(c) => {
                    let cname = c.name.display();
                    let fields = self
                        .classes
                        .get(&cname)
                        .map(|s| s.fields.clone())
                        .unwrap_or_default();
                    let mut methods: Vec<(String, CheckedFunction)> = Vec::new();
                    for (mname, m) in &c.methods {
                        methods.push((mname.display(), self.check_function(m)));
                    }
                    // copy conformed interface defaults the class does not implement (10.6)
                    {
                        let owned: Vec<String> =
                            c.methods.iter().map(|(n, _)| n.display()).collect();
                        // gather copied defaults to check for name collisions
                        let mut candidates: Vec<(String, String, &ast::FunctionDecl)> = Vec::new();
                        for iname in c.does.iter().map(|n| n.display()) {
                            let defaults: Vec<(&ast::Name, &ast::FunctionDecl)> = program
                                .items
                                .iter()
                                .filter_map(|it| match it {
                                    ast::Item::Interface(i) if i.name.display() == iname => Some(i),
                                    _ => None,
                                })
                                .flat_map(|i| i.methods.iter())
                                .filter_map(|(n, b)| b.as_ref().map(|fd| (n, fd)))
                                .filter(|(n, _)| !owned.contains(&n.display()))
                                .collect();
                            for (n, fd) in defaults {
                                let mname = n
                                    .words
                                    .join(" ")
                                    .strip_prefix(&format!("method {iname} "))
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| n.words.join(" "));
                                candidates.push((iname.clone(), mname, fd));
                            }
                        }
                        // two conformed interfaces with the same default collide; ask for an explicit method (10.6)
                        let mut seen: Vec<(String, String)> = Vec::new();
                        let mut conflicting: Vec<String> = Vec::new();
                        for (iname, mname, _) in &candidates {
                            if let Some(prev_if) =
                                seen.iter().find(|(m, _)| m == mname).map(|(_, i)| i.clone())
                            {
                                if !conflicting.contains(mname) {
                                    self.diags.push(
                                        Diagnostic::error(
                                            "E0382",
                                            format!(
                                                "`{cname}` cannot take `{mname}` from both `{prev_if}` and `{iname}` — the interface defaults conflict."
                                            ),
                                            c.name.span,
                                        )
                                        .with_note(format!(
                                            "both `{prev_if}` and `{iname}` provide a default `can {mname}`"
                                        ))
                                        .with_fix(format!(
                                            "give `{cname}` its own `can {mname}`"
                                        ))
                                        .with_fix_why(
                                            "the class's own method replaces every default — it is the only spelling that says which code runs",
                                        )
                                        .with_explanation(
                                            "When two interfaces' defaults collide, neither is more specific, so the compiler refuses to pick for you.",
                                        ),
                                    );
                                    conflicting.push(mname.clone());
                                }
                                continue;
                            }
                            seen.push((mname.clone(), iname.clone()));
                        }
                        for (mname, fd) in candidates.into_iter().map(|(_, m, fd)| (m, fd)) {
                            if conflicting.contains(&mname) {
                                continue;
                            }
                            let checked = self.check_function_with(
                                fd,
                                Some(&FnOverride {
                                    name: Some(format!("method {cname} {mname}")),
                                    recv_ty: Some(Type::Struct(cname.clone())),
                                }),
                            );
                            self.param_modes.insert(
                                format!("method {cname} {mname}"),
                                fd.params.iter().map(|p| p.mode).collect(),
                            );
                            self.functions.insert(
                                format!("method {cname} {mname}"),
                                Callable {
                                    params: checked.params.iter().map(|p| p.ty.clone()).collect(),
                                    ret: checked.returns.clone().unwrap_or(Type::Error),
                                    can_fail: checked.can_fail,
                                    origin: Origin::User,
                                },
                            );
                            methods.push((mname, checked));
                        }
                    }
                    let mut constructions: Vec<CheckedFunction> = Vec::new();
                    for c2 in &c.constructions {
                        self.check_ctor_body_initialization(c2, &cname);
                        constructions.push(self.check_function(c2));
                    }
                    // finalizer body: can-fail sites rejected (E0377, R-20.3)
                    let deinit = c.deinit.as_ref().map(|d| {
                        let saved = self.in_deinit;
                        self.in_deinit = true;
                        let checked = self.check_function(d);
                        self.in_deinit = saved;
                        checked
                    });
                    items.push(CheckedItem::Class {
                        name: cname,
                        fields,
                        methods,
                        constructions,
                        deinit,
                    });
                }
                ast::Item::Structure(s) => {
                    let sname = s.name.display();
                    let c_layout = self.structs.get(&sname).and_then(|st| st.c_layout.clone());
                    items.push(CheckedItem::Structure(CheckedStructure {
                        name: sname,
                        exported: s.exported,
                        fields: s
                            .fields
                            .iter()
                            .map(|f| {
                                (
                                    f.name.display(),
                                    self.user_type((&f.ty).into()),
                                    f.name.span,
                                )
                            })
                            .collect(),
                        shared: Vec::new(),
                        c_layout,
                    }));
                }
                ast::Item::Kind(k) => {
                    let name = k.name.display();
                    let variants: Vec<(String, Vec<(String, Type, Span)>, Span)> = k
                        .variants
                        .iter()
                        .map(|v| {
                            (
                                v.name.display(),
                                v.fields
                                    .iter()
                                    .map(|(n, t, s)| (n.display(), self.user_type(t.into()), *s))
                                    .collect(),
                                v.span,
                            )
                        })
                        .collect();
                    items.push(CheckedItem::Kind(CheckedKind {
                        name: name.clone(),
                        variants,
                    }))
                }
                ast::Item::TypeAlias(_) => {}
                ast::Item::Test(t) => items.push(CheckedItem::Test(self.check_test(t))),
                ast::Item::Stmt(s) => {
                    self.current_body = Body::Top;
                    items.push(CheckedItem::Stmt(self.check_stmt(s)));
                }
            }
        }
        CheckedProgram {
            items,
            diags: std::mem::take(&mut self.diags),
            node_types: std::mem::take(&mut self.node_types),
            callee_spans: std::mem::take(&mut self.callee_spans),
            read_spans: std::mem::take(&mut self.read_spans),
            lambda_bodies: std::mem::take(&mut self.lambda_bodies),
            iface_dispatch: self.iface_dispatch_tables(),
            resolved_uses: std::mem::take(&mut self.resolved_uses),
        }
    }

    /// Shared vtable source: interface -> [(class, method callee)] sorted by class (12.3).
    fn iface_dispatch_tables(&self) -> Vec<(String, Vec<(String, String)>)> {
        let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
        let mut names: Vec<&String> = self.interfaces.keys().collect();
        names.sort();
        for iname in names {
            let reqs = &self.interfaces[iname];
            if reqs.is_empty() {
                continue;
            }
            let mut entries: Vec<(String, String)> = Vec::new();
            let mut classes: Vec<&String> = self.class_ifaces.keys().collect();
            classes.sort();
            for cname in classes {
                let claims = &self.class_ifaces[cname];
                if !claims.iter().any(|(n, _)| n == iname) {
                    continue;
                }
                for r in reqs {
                    if let Some(callee) = self.resolve_inherited_method(cname, r) {
                        entries.push((cname.clone(), callee));
                    }
                }
            }
            out.push((iname.clone(), entries));
        }
        out
    }

    fn register_use(&mut self, u: &ast::UseDecl) {
        let module = u.module.display();
        if !matches!(
            module.as_str(),
            "math"
                | "random"
                | "standard"
                | "files"
                | "json"
                | "text"
                | "lists"
                | "maps"
                | "time"
                | "errors"
                | "testing"
                | "csv"
                | "environment"
        ) {
            self.diags.push(
                Diagnostic::error(
                    "E0340",
                    format!("There is no module called `{module}`."),
                    u.module.span,
                )
                .with_explanation("The modules are: `standard` (always in scope), `math`, `random`, `text`, `lists`, `maps`, `files`, `json`, `csv`, `time`, `errors`, `testing`, and `environment`.")
                .with_fix("use math"),
            );
        } else if !self.is_used(&module) {
            self.used_modules.push(module);
        }
    }

    /// Record a raw alias target; duplicate or shadowing names are E0371/E0372 (8.4).
    fn register_type_alias(&mut self, a: &ast::TypeAliasDecl) {
        let name = a.name.display();
        if self.aliases.contains_key(&name)
            || self.structs.contains_key(&name)
            || self.kinds.contains_key(&name)
        {
            self.diags.push(
                Diagnostic::error(
                    "E0371",
                    format!("There is already a type called `{name}`."),
                    a.name.span,
                )
                .with_explanation(
                    "Each type name can mean only one type — a new name needs new words.",
                ),
            );
            return;
        }
        self.pending_alias_spans.insert(name.clone(), a.span);
        self.aliases.insert(name, (&a.ty).into());
    }

    /// Flatten alias chains with cycle detection; cycles are E0372 and removed.
    fn resolve_alias_table(&mut self) {
        let alias_spans: HashMap<String, Span> = self.pending_alias_spans.drain().collect();
        let raw: Vec<(String, Type)> = self
            .aliases
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // unknown alias targets are E0373; remove the alias so uses report the real name
        let mut unknown: Vec<String> = Vec::new();
        for (name, ty) in &raw {
            if let Some(missing) = unknown_alias_ref(ty, &raw) {
                if let Some(span) = alias_spans.get(name) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0373",
                            format!("There is no type called `{missing}` — `a type called … is a …` needs a type that exists."),
                            *span,
                        )
                        .with_explanation("A type alias gives a new name to a type you already have — the words after `is a` must name one (like `number`, `text`, or a `structure` you made)."),
                    );
                }
                unknown.push(name.clone());
            }
        }
        for name in &unknown {
            self.aliases.remove(name);
        }
        let raw: Vec<(String, Type)> = raw
            .into_iter()
            .filter(|(n, _)| !unknown.contains(n))
            .collect();
        let mut resolved: HashMap<String, Type> = HashMap::new();
        let mut cyclic: Vec<String> = Vec::new();
        for (name, _) in &raw {
            match self.resolve_one_alias(name, &raw, &mut resolved, &mut Vec::new()) {
                Ok(ty) => {
                    resolved.insert(name.clone(), ty);
                }
                Err(()) => cyclic.push(name.clone()),
            }
        }
        if !cyclic.is_empty() {
            let mut seen: Vec<String> = Vec::new();
            for name in &cyclic {
                if seen.contains(name) {
                    continue;
                }
                seen.push(name.clone());
                if let Some(span) = alias_spans.get(name) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0372",
                            format!("A type cannot be defined in terms of itself: `{name}` is part of a circle of type definitions."),
                            *span,
                        )
                        .with_explanation("A type alias gives a new name to a type you already have — following the names after `is a` must reach a real type, not come back around."),
                    );
                }
            }
            for name in cyclic {
                self.aliases.remove(&name);
            }
        }
        for (k, v) in resolved {
            if self.aliases.contains_key(&k) {
                self.aliases.insert(k, v);
            }
        }
    }

    fn resolve_one_alias(
        &self,
        name: &str,
        raw: &[(String, Type)],
        resolved: &mut HashMap<String, Type>,
        stack: &mut Vec<String>,
    ) -> Result<Type, ()> {
        if let Some(ty) = resolved.get(name) {
            return Ok(ty.clone());
        }
        if stack.iter().any(|s| s == name) {
            return Err(());
        }
        let Some((_, ty)) = raw.iter().find(|(n, _)| n == name) else {
            // structure or kind name (unknown names were already reported)
            return Ok(Type::Struct(name.to_string()));
        };
        stack.push(name.to_string());
        let out = self.resolve_type_alias_refs(ty.clone(), raw, resolved, stack)?;
        stack.pop();
        Ok(out)
    }

    fn resolve_type_alias_refs(
        &self,
        t: Type,
        raw: &[(String, Type)],
        resolved: &mut HashMap<String, Type>,
        stack: &mut Vec<String>,
    ) -> Result<Type, ()> {
        Ok(match t {
            Type::Struct(name)
                if raw.iter().any(|(n, _)| *n == name)
                    && !self.structs.contains_key(&name)
                    && !self.kinds.contains_key(&name) =>
            {
                let inner = self.resolve_one_alias(&name, raw, resolved, stack)?;
                inner
            }
            Type::Struct(name) if self.kinds.contains_key(&name) => Type::Kind(name),
            Type::List(e) => Type::List(Box::new(
                self.resolve_type_alias_refs(*e, raw, resolved, stack)?,
            )),
            Type::Map(k, v) => Type::Map(
                Box::new(self.resolve_type_alias_refs(*k, raw, resolved, stack)?),
                Box::new(self.resolve_type_alias_refs(*v, raw, resolved, stack)?),
            ),
            Type::Pair(a, b) => Type::Pair(
                Box::new(self.resolve_type_alias_refs(*a, raw, resolved, stack)?),
                Box::new(self.resolve_type_alias_refs(*b, raw, resolved, stack)?),
            ),
            Type::Option(e) => Type::Option(Box::new(
                self.resolve_type_alias_refs(*e, raw, resolved, stack)?,
            )),
            Type::Function(ps, r) => Type::Function(
                ps.into_iter()
                    .map(|p| self.resolve_type_alias_refs(p, raw, resolved, stack))
                    .collect::<Result<Vec<_>, ()>>()?,
                Box::new(self.resolve_type_alias_refs(*r, raw, resolved, stack)?),
            ),
            other => other,
        })
    }

    fn register_function_sig(&mut self, f: &ast::FunctionDecl) {
        let name = f.name.display();
        // rewrite kind-typed params when the kind appears later (7.13)
        let params: Vec<Type> = f
            .params
            .iter()
            .map(|p| self.user_type((&p.ty).into()))
            .collect();
        let ret = f
            .returns
            .as_ref()
            .map(|t| self.user_type(t.into()))
            .unwrap_or(Type::Error);
        if self.functions.contains_key(&name) {
            self.diags.push(Diagnostic::error(
                "E0341",
                format!("There is already a function called `{name}`."),
                f.name.span,
            ));
            return;
        }
        if f.exported {
            self.validate_export_signature(f, &params);
        }
        self.functions.insert(
            name.clone(),
            Callable {
                params,
                ret,
                can_fail: f.can_fail,
                origin: Origin::User,
            },
        );
        // 9.6: transfer modes are checked here, erased at runtime
        self.param_modes.insert(
            name.clone(),
            f.params.iter().map(|p| p.mode).collect(),
        );
        // function-value uses resolve to this declaration (goto-def/rename)
        self.function_spans.insert(name, f.name.span);
    }

    /// Register a C library block: callables plus library and symbol mapping (17.2).
    fn register_foreign(&mut self, c: &ast::CLibraryDecl) {
        for f in &c.functions {
            let name = f.name.display();
            if self.functions.contains_key(&name) {
                self.diags.push(Diagnostic::error(
                    "E0341",
                    format!("There is already a function called `{name}`."),
                    f.name.span,
                ));
                continue;
            }
            let params: Vec<Type> = f
                .params
                .iter()
                .map(|p| self.user_type((&p.ty).into()))
                .collect();
            let ret = self.user_type((&f.returns).into());
            self.functions.insert(
                name.clone(),
                Callable {
                    params,
                    ret,
                    can_fail: false,
                    origin: Origin::User,
                },
            );
            self.foreign_sites.insert(
                name,
                (
                    c.library.clone(),
                    f.symbol
                        .clone()
                        .unwrap_or_else(|| f.name.words.join("_")),
                ),
            );
        }
    }

    fn register_structure(&mut self, s: &ast::StructureDecl) {
        let name = s.name.display();
        if self.structs.contains_key(&name) {
            self.diags.push(Diagnostic::error(
                "E0341",
                format!("There is already a structure called `{name}`."),
                s.name.span,
            ));
            return;
        }
        let fields: Vec<(String, Type, Span)> = s
            .fields
            .iter()
            .map(|f| {
                (
                    f.name.display(),
                    self.user_type((&f.ty).into()),
                    f.name.span,
                )
            })
            .collect();
        let c_layout = if s.is_c || s.exported {
            Some(self.build_c_layout(s))
        } else {
            for f in &s.fields {
                if matches!(f.ty, TypeExpr::FixedNumber { .. } | TypeExpr::FixedDecimal { .. }) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0432",
                            format!(
                                "`{}` uses the fixed-size type {}, but fixed-size types are only allowed in a `C structure`.",
                                f.name.display(),
                                f.ty.display()
                            ),
                            f.name.span,
                        )
                        .with_explanation(
                            "Fixed-width C types describe a byte layout. Declare the container as `C structure …` so the layout is fixed and checked, and access it inside `unsafe because …` or `within owning`.",
                        )
                        .with_fix("C structure name"),
                    );
                }
            }
            None
        };
        self.structs.insert(
            name.clone(),
            CheckedStructure {
                name: s.name.display(),
                fields: fields.clone(),
                shared: Vec::new(),
                c_layout,
                exported: s.exported,
            },
        );
        if s.exported {
            self.validate_export_structure(s, &name);
        }
    }

    /// 17.3/M4: exported structures share C's ordinary identifier namespace with
    /// exported functions, and each field needs a unique usable C member name.
    fn validate_export_structure(&mut self, s: &ast::StructureDecl, name: &str) {
        let cname = lagom_ast::c_export_struct_symbol(name);
        if let Some(reason) = reserved_c_symbol(&cname) {
            self.diags.push(
                Diagnostic::error(
                    "E0418",
                    format!("`{cname}` is reserved for the generated library surface."),
                    s.name.span,
                )
                .with_explanation(format!(
                    "The exported structure `{name}` would generate the C type `{cname}`. {reason}, so a C header and library that contains both cannot be compiled or linked."
                ))
                .with_fix("rename the exported structure"),
            );
        } else if let Some(previous) = self
            .exported_struct_types
            .get(&cname)
            .or_else(|| self.exported_symbols.get(&cname))
        {
            self.diags.push(
                Diagnostic::error(
                    "E0419",
                    format!("Two exported declarations would both become the C name `{cname}`."),
                    s.name.span,
                )
                .with_explanation(
                    "A C typedef and a C function share one identifier namespace, and exported structure names become `lagom_<words>` — the same spelling as a `lagom_<words>` export function. Rename one declaration so every generated C name is distinct.",
                )
                .with_note(format!("the other declaration is at byte {}", previous.start))
                .with_fix("rename the exported structure"),
            );
        }
        self.exported_struct_types.insert(cname, s.name.span);
        let mut seen_fields: HashMap<String, Span> = HashMap::new();
        for (j, f) in s.fields.iter().enumerate() {
            let raw = f.name.display();
            let cfield = lagom_ast::c_identifier(&raw, &format!("f{j}"));
            if let Some(previous) = seen_fields.insert(cfield.clone(), f.name.span) {
                self.diags.push(
                    Diagnostic::error(
                        "E0419",
                        format!(
                            "Two fields of exported structure `{name}` would both become the C member `{cfield}`."
                        ),
                        f.name.span,
                    )
                    .with_explanation(
                        "A C member name turns each field's words into underscores, so `foo bar` and `foo_bar` become the same member; a C/C++ keyword or digit-leading name also falls back to `f<index>`. Rename one field so the generated struct has one member per field.",
                    )
                    .with_note(format!("the other field is at byte {}", previous.start))
                    .with_fix("rename one of the fields"),
                );
            }
            if matches!(&f.ty, TypeExpr::FixedNumber { signed: false, bits: 64 }) {
                self.diags.push(
                    Diagnostic::error(
                        "E0416",
                        format!(
                            "`{}` has type unsigned 64 bit number, which cannot cross the C boundary in an exported structure.",
                            f.name.display()
                        ),
                        f.name.span,
                    )
                    .with_explanation(
                        "Lagom's `number` is signed 64-bit, so a C `uint64_t` value above 9223372036854775807 has no exact Lagom value. Use `signed 64 bit number`, or an unsigned 8/16/32-bit field, in an exported structure; keep `unsigned 64 bit number` in a non-exported `C structure` when only the layout is needed.",
                    )
                    .with_fix("change the field to signed 64 bit number"),
                );
            }
        }
    }

    /// Compute a C structure's byte layout (17.3).
    fn build_c_layout(&mut self, s: &ast::StructureDecl) -> CLayout {
        for (label, val) in [("packed", s.packed), ("aligned", s.align)] {
            if let Some(n) = val {
                if n < 1 || n > 4096 || !(n as u64).is_power_of_two() {
                    self.diags.push(
                        Diagnostic::error(
                            "E0433",
                            format!("A C structure {label} size must be a positive power of two (1, 2, 4, 8, …), not {n}."),
                            s.name.span,
                        )
                        .with_explanation("C layouts align fields to power-of-two byte boundaries; `is packed to 1 byte` and `is aligned to 8 bytes` are examples."),
                    );
                }
            }
        }
        if s.exported && s.packed.is_some() && s.align.is_some() {
            self.diags.push(
                Diagnostic::error(
                    "E0433",
                    format!(
                        "Exported structure `{}` cannot combine packing with explicit alignment.",
                        s.name.display()
                    ),
                    s.name.span,
                )
                .with_explanation("The C ABI header and Rust bridge represent a plain packed or explicitly aligned layout; combining both has no portable representation.")
                .with_fix("keep either the packing clause or the alignment clause"),
            );
        }
        if s.fields.is_empty() {
            self.diags.push(
                Diagnostic::error(
                    "E0433",
                    format!("C structure `{}` needs at least one field.", s.name.display()),
                    s.name.span,
                )
                .with_explanation("A C structure's layout is built from its fields; give it at least one fixed-size field."),
            );
        }
        let mut offset: i64 = 0;
        let mut max_natural: i64 = 1;
        let mut fields: Vec<CFieldLayout> = Vec::new();
        for f in &s.fields {
            let (kind, size, natural) = match &f.ty {
                TypeExpr::FixedNumber { signed, bits } => {
                    if !matches!(*bits, 8 | 16 | 32 | 64) {
                        self.diags.push(
                            Diagnostic::error(
                                "E0433",
                                format!("C integers are 8, 16, 32, or 64 bits wide, not {bits}."),
                                f.name.span,
                            )
                            .with_explanation("The fixed-width C integer types are `unsigned 8 bit number`, `unsigned 16 bit number`, `unsigned 32 bit number`, `unsigned 64 bit number`, and the same widths with `signed`."),
                        );
                        (CFieldKind::Unsigned(8), 1, 1)
                    } else {
                        let b = *bits as u32;
                        (
                            if *signed { CFieldKind::Signed(b) } else { CFieldKind::Unsigned(b) },
                            (*bits / 8) as i64,
                            (*bits / 8) as i64,
                        )
                    }
                }
                TypeExpr::FixedDecimal { bits } => {
                    if !matches!(*bits, 32 | 64) {
                        self.diags.push(
                            Diagnostic::error(
                                "E0433",
                                format!("C decimals are 32 or 64 bits wide, not {bits}."),
                                f.name.span,
                            )
                            .with_explanation("The fixed-width C decimal types are `a 32 bit decimal` and `a 64 bit decimal`."),
                        );
                        (CFieldKind::Decimal(32), 4, 4)
                    } else {
                        (CFieldKind::Decimal(*bits as u32), (*bits / 8) as i64, (*bits / 8) as i64)
                    }
                }
                // An `export structure` may spell C's own scalar field types directly.
                TypeExpr::CNumber if s.exported => (CFieldKind::Signed(64), 8, 8),
                TypeExpr::CDecimal if s.exported => (CFieldKind::Decimal(64), 8, 8),
                other => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0433",
                            format!(
                                "`{}` has type {}, but a C structure's fields need fixed-size C types: `unsigned 8/16/32/64 bit number`, `signed 8/16/32/64 bit number`, or `a 32/64 bit decimal`.",
                                f.name.display(),
                                other.display()
                            ),
                            f.name.span,
                        )
                        .with_explanation("Every field of a `C structure` has a known byte width and alignment, so it must be a fixed-size integer or decimal type."),
                    );
                    (CFieldKind::Unsigned(8), 1, 1)
                }
            };
            let field_align = match s.packed {
                Some(p) if p >= 1 => natural.min(p).max(1),
                _ => natural.max(1),
            };
            offset = round_up(offset, field_align);
            fields.push(CFieldLayout {
                name: f.name.display(),
                offset,
                size,
                kind,
            });
            offset += size;
            max_natural = max_natural.max(natural);
        }
        let base_align = match s.packed {
            Some(p) if p >= 1 => max_natural.min(p).max(1),
            _ => max_natural.max(1),
        };
        let struct_align = match s.align {
            Some(a) if a >= 1 => {
                if a < base_align {
                    self.diags.push(
                        Diagnostic::error(
                            "E0433",
                            format!(
                                "`is aligned to {a} bytes` is smaller than the structure's natural alignment of {base_align} bytes.",
                            ),
                            s.name.span,
                        )
                        .with_explanation("A structure's alignment cannot be weaker than the alignment its fields require."),
                    );
                }
                a
            }
            _ => base_align,
        };
        let size = round_up(offset, struct_align.max(1));
        CLayout { size, align: struct_align, packed: s.packed, fields }
    }

    /// Register a class: field table plus name collision check (10.2).
    fn register_class(&mut self, c: &ast::ClassDecl) {
        let name = c.name.display();
        if self.structs.contains_key(&name) || self.classes.contains_key(&name) {
            self.diags.push(Diagnostic::error(
                "E0341",
                format!("There is already a type called `{name}`."),
                c.name.span,
            ));
            return;
        }
        // record base and does claims; validated once all classes register
        if let Some(base) = &c.extends {
            // unconditional; the chain walk reports self-extends
            self.class_base
                .insert(name.clone(), (base.display(), base.span));
        }
        let claims: Vec<(String, Span)> = c.does.iter().map(|n| (n.display(), n.span)).collect();
        self.class_ifaces.insert(name.clone(), claims);
        let fields: Vec<(String, Type, Span)> = c
            .fields
            .iter()
            .map(|f| {
                (
                    f.name.display(),
                    self.user_type((&f.ty).into()),
                    f.name.span,
                )
            })
            .collect();
        let shared: Vec<String> = c
            .fields
            .iter()
            .filter(|f| f.shared)
            .map(|f| f.name.display())
            .collect();
        self.classes.insert(
            name,
            CheckedStructure {
                name: c.name.display(),
                fields,
                shared,
                c_layout: None,
                exported: false,
            },
        );
    }

    /// Register interface requirements and their 12.3 dispatch signatures.
    fn register_iface_callables(&mut self) {
        let entries: Vec<(String, Vec<String>)> = self
            .interfaces
            .iter()
            .map(|(i, reqs)| (i.clone(), reqs.clone()))
            .collect();
        for (iname, reqs) in entries {
            for r in reqs {
                // default declaration carries the real signature; the receiver is re-typed later
                let decl_name = format!("method {iname} {r}");
                let sig = self.functions.get(&decl_name).cloned();
                let callable = match sig {
                    Some(mut c) => {
                        if !c.params.is_empty() {
                            c.params[0] = Type::Iface(iname.clone());
                        }
                        c.origin = Origin::User;
                        c
                    }
                    None => Callable {
                        params: vec![Type::Iface(iname.clone())],
                        ret: Type::Error,
                        can_fail: false,
                        origin: Origin::User,
                    },
                };
                let callee = format!("iface {iname} {r}");
                if !self.functions.contains_key(&callee) {
                    self.functions.insert(callee, callable);
                }
            }
        }
    }

    fn register_interface(&mut self, i: &ast::InterfaceDecl) {
        let name = i.name.display();
        // the built-in iterable name cannot be redeclared (11.3)
        if name == ITERABLE_IFACE {
            self.diags.push(
                Diagnostic::error(
                    "E0395",
                    "`iterable` names the built-in iteration protocol — an interface cannot redeclare it.",
                    i.name.span,
                )
                .with_explanation("A class `does iterable` when it has a `can give next` method that gives back an option; the protocol is built in, not declared.")
                .with_fix("give the interface another name"),
            );
            return;
        }
        if self.interfaces.contains_key(&name) || self.classes.contains_key(&name) {
            self.diags.push(Diagnostic::error(
                "E0341",
                format!("There is already a type or interface called `{name}`."),
                i.name.span,
            ));
            return;
        }
        let reqs: Vec<String> = i.methods.iter().map(|(n, _)| n.display()).collect();
        self.interfaces.insert(name.clone(), reqs);
        // interface default bodies satisfy the requirement for any claiming class (10.6)
        let defaults: Vec<ast::FunctionDecl> = i
            .methods
            .iter()
            .filter_map(|(_, d)| d.as_ref().cloned())
            .collect();
        if !defaults.is_empty() {
            // defaults register as method <iface> <name> to borrow the signature (12.3)
            for d in &defaults {
                self.register_function_sig(d);
            }
            self.interface_defaults.insert(name, defaults);
        }
    }

    /// Check class headers: extends chains, does claims, and the iterable give next shape (10.5/10.6/11.3).
    fn validate_iterable_protocol(&mut self) {
        let claims = self.class_ifaces.clone();
        for (cname, ifaces) in &claims {
            let Some(ispan) = ifaces
                .iter()
                .find(|(i, _)| i == ITERABLE_IFACE)
                .map(|(_, s)| *s)
            else {
                continue;
            };
            let callee = format!("method {cname} {ITERABLE_METHOD}");
            let Some(sig) = self.functions.get(&callee).cloned() else {
                continue;
            };
            if sig.can_fail {
                self.diags.push(
                    Diagnostic::error(
                        "E0396",
                        format!(
                            "`{cname}` does iterable, but its `give next` is declared `can fail` — the loop polls it outside `attempt`."
                        ),
                        ispan,
                    )
                    .with_explanation(
                        "`repeat for each` over an iterable calls `give next` once per pass, in a place that cannot wrap the call in `attempt`. Make the method an ordinary one and handle any failures inside it.",
                    )
                    .with_fix("remove the `can fail` clause from `give next`"),
                );
            }
            if !matches!(sig.ret, Type::Option(_)) {
                self.diags.push(
                    Diagnostic::error(
                        "E0397",
                        format!(
                            "`give next` must give back an option, so `{cname}`'s walk can see its own end."
                        ),
                        ispan,
                    )
                    .with_explanation(
                        "The loop polls `give next` once per pass and stops when it gives back `nothing` — an ordinary return (a number, a text) never ends, and a plain value cannot say the walk is over. Write the method's return as an option: `gives back a number?` for numbers, `a text?` for texts."
                    )
                    .with_fix(format!(
                        "give `give next` a return clause of the form `gives back a <value type>?`"
                    )),
                );
            }
        }
    }

    fn validate_class_headers(&mut self) {
        let claims = self.class_ifaces.clone();
        for (cname, ifaces) in &claims {
            let mut seen: Vec<String> = Vec::new();
            for (iname, ispan) in ifaces {
                if seen.contains(iname) {
                    self.diags.push(Diagnostic::error(
                        "E0381",
                        format!("`{cname}` claims `{iname}` twice."),
                        *ispan,
                    )
                    .with_explanation(
                        "Each interface is claimed once in a class's `does` list — one promise per interface is enough.",
                    ));
                    continue;
                }
                seen.push(iname.clone());
                let Some(reqs) = self.interfaces.get(iname).cloned() else {
                    self.diags.push(
                        Diagnostic::error(
                            "E0379",
                            format!(
                                "`{cname}` does `{iname}`, but there is no interface called `{iname}`."
                            ),
                            *ispan,
                        )
                        .with_explanation(
                            "`does` names an interface declared with `interface` in this program — check the spelling (or add the declaration).",
                        ),
                    );
                    continue;
                };
                let mut missing: Option<String> = None;
                for r in &reqs {
                    let own = self.functions.contains_key(&format!("method {cname} {r}"));
                    // a default body on the interface satisfies the requirement
                    let default = self.interface_defaults.get(iname).map_or(false, |ds| {
                        ds.iter().any(|d| {
                            d.name
                                .display()
                                .strip_prefix("method ")
                                .map_or(false, |rest| {
                                    rest.split_once(' ').map_or(false, |(_, m)| m == r)
                                })
                        })
                    });
                    let inherited = self.class_base.get(cname).map_or(false, |(b, _)| {
                        self.functions.contains_key(&format!("method {b} {r}"))
                    });
                    if !own && !default && !inherited {
                        missing = Some(r.clone());
                        break;
                    }
                }
                if let Some(m) = missing {
                    self.diags.push(
                        Diagnostic::error(
                            "E0378",
                            format!(
                                "`{cname}` says it `does {iname}`, but it has no `can {m}` method."
                            ),
                            *ispan,
                        )
                        .with_note(format!("the interface needs: {}", reqs.join(", ")))
                        .with_explanation(
                            "An interface is a promise: every method it lists must exist on the class — write the missing `can` method (or drop the `does` claim). A `can` line with a body on the interface itself counts as already written.",
                        ),
                    );
                }
            }
        }
        let bases = self.class_base.clone();
        for (cname, (bname, bspan)) in &bases {
            if !self.classes.contains_key(bname) {
                self.diags.push(
                    Diagnostic::error(
                        "E0380",
                        format!(
                            "`{cname}` extends `{bname}`, but there is no class called `{bname}`."
                        ),
                        *bspan,
                    )
                    .with_explanation(
                        "`extends` names a class declared with `class` in this program — check the spelling.",
                    ),
                );
            }
        }
        let names: Vec<String> = self.classes.keys().cloned().collect();
        for cname in &names {
            let mut cur = cname.clone();
            let mut hops = 0usize;
            while let Some((next, span)) = self.class_base.get(&cur).cloned() {
                hops += 1;
                if &next == cname {
                    self.diags.push(Diagnostic::error(
                        "E0380",
                        format!(
                            "`{cname}` extends itself through the chain of `extends` — inheritance must not loop."
                        ),
                        span,
                    ));
                    break;
                }
                if hops > bases.len() {
                    break;
                }
                cur = next;
            }
        }
        // prefix-copy inherited construction clauses (10.5)
        let names: Vec<String> = self.classes.keys().cloned().collect();
        for cname in &names {
            let own: Vec<String> = self
                .ctor_clauses
                .iter()
                .filter(|(c, _, _)| c == cname)
                .map(|(_, f, _)| f.clone())
                .collect();
            let mut inherited: Vec<(String, Vec<String>)> = Vec::new();
            let mut cur = cname.clone();
            let mut hops = 0usize;
            while hops <= self.class_base.len() {
                match self.class_base.get(&cur) {
                    Some((base, _)) => {
                        for (_, f, pn) in self.ctor_clauses.iter().filter(|(c, _, _)| c == base) {
                            if !own.contains(f) && !inherited.iter().any(|(af, _)| af == f) {
                                inherited.push((f.clone(), pn.clone()));
                            }
                        }
                        cur = base.clone();
                    }
                    None => break,
                }
                hops += 1;
            }
            for (f, pn) in inherited {
                self.ctor_clauses.push((cname.clone(), f, pn));
            }
        }
        // prefix-copy inherited fields so positional layout matches (10.5)
        let names: Vec<String> = self.classes.keys().cloned().collect();
        for cname in &names {
            let (inherited, mut inherited_shared): (Vec<(String, Type, Span)>, Vec<String>) = {
                let mut acc: Vec<(String, Type, Span)> = Vec::new();
                let mut chain: Vec<String> = Vec::new();
                let mut cur = cname.clone();
                let mut hops = 0usize;
                while hops <= self.class_base.len() {
                    match self.class_base.get(&cur) {
                        Some((base, _)) => {
                            chain.push(base.clone());
                            cur = base.clone();
                        }
                        None => break,
                    }
                    hops += 1;
                }
                let mut shared: Vec<String> = Vec::new();
                for base in chain.iter().rev() {
                    if let Some(fields) = self.classes.get(base) {
                        acc.extend(fields.fields.iter().cloned());
                        shared.extend(fields.shared.iter().cloned());
                    }
                }
                // inherited shared fields merge into the subclass list (14.4)
                (acc, shared)
            };
            if !inherited.is_empty() {
                if let Some(fields) = self.classes.get_mut(cname) {
                    let own: Vec<String> =
                        fields.fields.iter().map(|(n, _, _)| n.clone()).collect();
                    let mut merged = inherited;
                    merged.retain(|(n, _, _)| !own.contains(n));
                    merged.extend(fields.fields.drain(..));
                    fields.fields = merged;
                    let own_shared = fields.shared.clone();
                    inherited_shared.retain(|n| !own_shared.contains(n));
                    inherited_shared.extend(own_shared);
                    fields.shared = inherited_shared;
                }
            }
        }
    }

    /// Register a kind; variants must be unique within a kind (7.12).
    fn register_kind(&mut self, k: &ast::KindDecl) {
        let name = k.name.display();
        if self.kinds.contains_key(&name) || self.structs.contains_key(&name) {
            self.diags.push(Diagnostic::error(
                "E0341",
                format!("There is already a type called `{name}`."),
                k.name.span,
            ));
            return;
        }
        let mut variants: Vec<(String, Vec<(String, Type, Span)>, Span)> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for v in &k.variants {
            let vname = v.name.display();
            if seen.contains(&vname) {
                self.diags.push(
                    Diagnostic::error(
                        "E0361",
                        format!("The kind `{name}` already has a variant called `{vname}`."),
                        v.name.span,
                    )
                    .with_explanation("A variant's name is how `match` tells the kinds apart — each variant needs its own name."),
                );
                continue;
            }
            seen.push(vname.clone());
            let fields: Vec<(String, Type, Span)> = v
                .fields
                .iter()
                .map(|(n, t, s)| (n.display(), t.into(), *s))
                .collect();
            variants.push((vname, fields, v.span));
        }
        self.kinds.insert(
            name,
            CheckedKind {
                name: k.name.display(),
                variants: variants.clone(),
            },
        );
    }

    fn variant_fields(&self, kind: &str, variant: &str) -> Option<Vec<(String, Type)>> {
        self.kinds
            .get(kind)
            .and_then(|k| k.variants.iter().find(|(n, _, _)| n == variant))
            .map(|(_, fs, _)| fs.iter().map(|(n, t, _)| (n.clone(), t.clone())).collect())
    }

    /// Rewrite a kind name parsed as Struct into Type::Kind.
    fn user_type(&self, t: Type) -> Type {
        match t {
            // aliases are flattened; shadowing is diagnosed at registration
            Type::Struct(name) if self.aliases.contains_key(&name) => {
                self.aliases.get(&name).cloned().unwrap_or(Type::Error)
            }
            Type::Struct(name) if self.kinds.contains_key(&name) => Type::Kind(name),
            Type::List(e) => Type::List(Box::new(self.user_type(*e))),
            Type::Map(k, v) => {
                Type::Map(Box::new(self.user_type(*k)), Box::new(self.user_type(*v)))
            }
            Type::Pair(a, b) => {
                Type::Pair(Box::new(self.user_type(*a)), Box::new(self.user_type(*b)))
            }
            Type::Option(e) => Type::Option(Box::new(self.user_type(*e))),
            Type::Function(ps, r) => Type::Function(
                ps.into_iter().map(|p| self.user_type(p)).collect(),
                Box::new(self.user_type(*r)),
            ),
            other => other,
        }
    }

    /// Swift rule for construction clauses: every field set exactly once (10.3).
    fn check_ctor_body_initialization(&mut self, f: &ast::FunctionDecl, cname: &str) {
        let Some(def) = self.classes.get(cname).cloned() else {
            return;
        };
        let receiver = f
            .params
            .first()
            .map(|p| p.name.display())
            .unwrap_or_default();
        for stmt in &f.body.stmts {
            let Stmt::Set { target, .. } = stmt else {
                continue;
            };
            // field targets: `set <field> of myself to …` or `set <field> to …`
            let fname: Option<String> = if target.accessors.len() == 1 {
                match target.accessors.first() {
                    Some(Accessor::Of { field, .. }) if field.display() == receiver => {
                        Some(target.base.display())
                    }
                    _ => None,
                }
            } else if target.accessors.is_empty()
                && target.base.words.len() == 1
                && def
                    .fields
                    .iter()
                    .any(|(n, _, _)| n == &target.base.display())
            {
                Some(target.base.display())
            } else {
                None
            };
            let Some(fname) = fname else { continue };
            if def.fields.iter().any(|(n, _, _)| n == &fname) {
                if let Some((_, _, count)) = self
                    .ctor_sets
                    .iter_mut()
                    .find(|(sf, sn, _)| sf == &f.name.display() && sn == &fname)
                {
                    *count += 1;
                }
            }
        }
        let fname = f.name.display();
        for (n, _, fspan) in &def.fields {
            let sets = self
                .ctor_sets
                .iter()
                .filter(|(f, name, _)| f == &fname && name == n)
                .map(|(_, _, c)| *c)
                .sum::<usize>();
            if sets == 0 {
                self.diags.push(
                    Diagnostic::error(
                        "E0349",
                        format!("This construction never sets `{n}` — a new {cname} would start without it."),
                        *fspan,
                    )
                    .with_fix(format!("set {n} of myself to …"))
                    .with_fix_why(
                        "every field needs a value before any method can run — the object would otherwise be read before it was whole",
                    )
                    .with_explanation(
                        "A `construction` clause must give every field a value in its body — the Swift rule (10.3).",
                    ),
                );
            } else if sets > 1 {
                self.diags.push(
                    Diagnostic::error(
                        "E0350",
                        format!("This construction sets `{n}` {} times.", sets),
                        f.name.span,
                    )
                    .with_explanation(
                        "A construction sets each field once — a field needs one value.",
                    ),
                );
            }
        }
    }

    fn check_function_with(
        &mut self,
        f: &ast::FunctionDecl,
        ov: Option<&FnOverride>,
    ) -> CheckedFunction {
        let params: Vec<CheckedParam> = f
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let raw: Type = (&p.ty).into();
                let mut ty = self.user_type(raw);
                if i == 0 {
                    if let Some(t) = ov.and_then(|o| o.recv_ty.as_ref()) {
                        ty = t.clone();
                    }
                }
                CheckedParam {
                    name: p.name.display(),
                    ty,
                    span: p.name.span,
                }
            })
            .collect();
        let ret = f.returns.as_ref().map(|t| {
            let raw: Type = t.into();
            self.user_type(raw)
        });
        self.current_returns = ret.clone();
        self.current_can_fail = f.can_fail;
        self.current_body = Body::Function;
        // each function is its own task region
        self.current_fn_display = f.name.display();
        self.saw_spawn_in_body = false;
        // receiver-first function: bare field names read the receiver (10.2)
        let saved_method_class = self.current_method_class.take();
        if let Some(p) = params.first() {
            if let Type::Struct(s) = &p.ty {
                if self.classes.contains_key(s) {
                    self.current_method_class = Some(s.clone());
                }
            }
        }
        // inside an override, `myself` calls resolve to the base method (10.5)
        let saved_checked = self.current_checked_name.take();
        let eff_name = ov
            .and_then(|o| o.name.as_ref())
            .cloned()
            .unwrap_or_else(|| f.name.display());
        if self.current_method_class.is_some() || eff_name.starts_with("iface ") {
            self.current_checked_name = Some(eff_name);
        }
        self.push_scope();
        // parameters live in function scope; prefix-shadowing is rejected in declare (7.0.3)
        for p in &params {
            self.declare(&p.name, p.ty.clone(), false, f.span);
        }
        let body = self.check_block_stmts(&f.body);
        // borrowed params cannot be returned directly (R-7; full escape analysis is M4)
        let borrowed: Vec<String> = f
            .params
            .iter()
            .filter(|p| p.mode == ast::ParamMode::Borrowed)
            .map(|p| p.name.display())
            .collect();
        if !borrowed.is_empty() {
            for stmt in &f.body.stmts {
                if let ast::Stmt::GiveBack { value, span } = stmt {
                    if let ast::Expr::Name { name, .. } = value {
                        if borrowed.contains(&name.display()) {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0405",
                                    "A borrowed value cannot be given back.",
                                    *span,
                                )
                                .with_explanation(
                                    "A borrow is a loan, not a gift: it lives only for the call. Returning it would let the caller keep a reference to a value whose owner may already be gone — the one lifetime rule Lagom keeps without lifetime syntax (9.6, R-7).",
                                )
                                .with_fix("return an owned copy, or return a class reference instead")
                                .with_fix_why(
                                    "an owned result (or an ARC'd class) carries its own lifetime, so nothing outlives the call's borrow",
                                ),
                            );
                        }
                    }
                }
            }
        }
        if let Some(rt) = &ret {
            if !matches!(rt, Type::Error) && !body_gives_back(&f.body) {
                self.diags.push(
                    Diagnostic::error(
                        "E0333",
                        format!("This function promises to gives back a {} but might not.", rt.display()),
                        f.span,
                    )
                    .with_explanation("Every path through a function with a `returns` clause must end in `gives back <value>`.")
                    .with_fix(format!("add `gives back <a {}>` on every path", rt.display())),
                );
            }
        }
        self.pop_scope();
        self.current_returns = None;
        self.current_can_fail = false;
        self.current_method_class = saved_method_class;
        self.current_checked_name = saved_checked;
        CheckedFunction {
            name: ov
                .and_then(|o| o.name.clone())
                .unwrap_or_else(|| f.name.display()),
            name_span: f.name.span,
            params,
            returns: ret,
            can_fail: f.can_fail,
            exported: f.exported,
            body,
            span: f.span,
        }
    }

    /// 17.3/M4: a type that may cross the C ABI boundary.
    fn export_boundary_type(&self, ty: &Type) -> bool {
        match ty {
            Type::CNumber | Type::CDecimal | Type::CString => true,
            Type::Struct(name) => self
                .structs
                .get(name)
                .is_some_and(|s| s.exported && s.c_layout.is_some()),
            _ => false,
        }
    }

    /// Exported functions must fit the C bridge's types (17.3).
    fn validate_export_signature(&mut self, f: &ast::FunctionDecl, params: &[Type]) {
        let name = f.name.display();
        if f.can_fail {
            self.diags.push(
                Diagnostic::error(
                    "E0415",
                    "An exported function cannot fail.",
                    f.span,
                )
                .with_explanation(
                    "A C caller has no way to receive a Lagom failure value: C sees one return value and no error channel. Handle the failure inside the exported function (return a sentinel or a status number) and let an ordinary Lagom wrapper declare `can fail`.",
                )
                .with_fix("remove `can fail` and return a status the C caller can inspect"),
            );
        }
        if f.returns.is_none() {
            self.diags.push(
                Diagnostic::error(
                    "E0417",
                    "An exported function must say `returns`.",
                    f.span,
                )
                .with_explanation(
                    "The generated C header needs the exact C return type. There is no `void` spelling in this build, so name the value the function hands back.",
                )
                .with_fix("returns a C number"),
            );
        }
        for (p, ty) in f.params.iter().zip(params) {
            if p.mode != ast::ParamMode::None {
                self.diags.push(
                    Diagnostic::error(
                        "E0416",
                        "An exported parameter cannot be owned or borrowed.",
                        p.span,
                    )
                    .with_explanation(
                        "Ownership modes are Lagom's internal transfer discipline (9.6); a C caller passes plain values and cannot participate in it.",
                    )
                    .with_fix("pass the value by copying (remove the mode word)"),
                );
            }
            if !self.export_boundary_type(ty) {
                self.diags.push(
                    Diagnostic::error(
                        "E0416",
                        format!(
                            "`{}` cannot cross the C boundary as a parameter.",
                            ty.display()
                        ),
                        p.span,
                    )
                    .with_explanation(
                        "The exported interface carries C's scalar and string types: `C number` (int64_t), `C decimal` (double), `C string` (const char *), and `export structure` types with a fixed C layout. Lists, maps, options, plain structures, and classes have no agreed C layout.",
                    )
                    .with_fix("takes a C number called n"),
                );
            }
        }
        if let Some(ret) = &f.returns {
            let ty: Type = ret.into();
            let ty = self.user_type(ty);
            if !self.export_boundary_type(&ty) {
                self.diags.push(
                    Diagnostic::error(
                        "E0416",
                        format!("`{}` cannot cross the C boundary as a return value.", ty.display()),
                        f.span,
                    )
                    .with_explanation(
                        "The exported interface carries C's scalar and string types: `C number` (int64_t), `C decimal` (double), `C string` (char * owned by the caller), and `export structure` types with a fixed C layout. Lists, maps, options, plain structures, and classes have no agreed C layout.",
                    )
                    .with_fix("returns a C string"),
                );
            }
        }
        let symbol = lagom_ast::c_symbol(&name);
        if let Some(reason) = reserved_c_symbol(&symbol) {
            self.diags.push(
                Diagnostic::error(
                    "E0418",
                    format!("`{symbol}` is reserved for the generated library surface."),
                    f.name.span,
                )
                .with_explanation(format!(
                    "{reason}. The compiler emits it into every library build, so an export with that symbol would collide with (or override) generated code instead of naming a new C entry point."
                ))
                .with_fix("choose another exported name"),
            );
        } else if symbol.starts_with('_') || c_keyword(&symbol) {
            self.diags.push(
                Diagnostic::error(
                    "E0420",
                    format!("`{symbol}` is not usable as a C function name."),
                    f.name.span,
                )
                .with_explanation(
                    "The generated header must parse as C and C++. A name beginning with an underscore is reserved to the C implementation, and a language keyword cannot name a function.",
                )
                .with_fix("rename the exported function (a `lagom_` prefix works)"),
            );
        } else if let Some(previous) = self.exported_struct_types.get(&symbol) {
            self.diags.push(
                Diagnostic::error(
                    "E0419",
                    format!(
                        "The exported function `{name}` and an exported structure would both become the C name `{symbol}`."
                    ),
                    f.name.span,
                )
                .with_explanation(
                    "A C typedef and a C function share one identifier namespace. Exported structures become `lagom_<words>` typedefs, so an exported function with that same C symbol collides with the type in the generated header.",
                )
                .with_note(format!("the other declaration is at byte {}", previous.start))
                .with_fix("rename the exported function or the exported structure"),
            );
        } else if let Some(previous) = self.exported_symbols.insert(symbol.clone(), f.name.span) {
            self.diags.push(
                Diagnostic::error(
                    "E0419",
                    format!("Two exported functions would both become the C symbol `{symbol}`."),
                    f.name.span,
                )
                .with_explanation(
                    "An exported name is its words joined by underscores, so `a b` and `a_b` name the same C function. A C symbol must identify exactly one function.",
                )
                .with_note(format!("the other declaration is at byte {}", previous.start))
                .with_fix("rename one of the exported functions"),
            );
        }
    }

    fn check_function(&mut self, f: &ast::FunctionDecl) -> CheckedFunction {
        self.check_function_with(f, None)
    }

    fn check_test(&mut self, t: &ast::TestDecl) -> CheckedFunction {
        self.current_returns = None;
        self.current_can_fail = false;
        self.current_body = Body::Test;
        self.current_fn_display = t.name.clone();
        self.saw_spawn_in_body = false;
        self.push_scope();
        let body = self.check_block_stmts(&t.body);
        self.pop_scope();
        CheckedFunction {
            name: t.name.clone(),
            name_span: t.name_span,
            params: Vec::new(),
            returns: None,
            can_fail: false,
            exported: false,
            body,
            span: t.span,
        }
    }

    // scopes

    fn push_scope(&mut self) {
        self.scopes.push(Scope {
            bindings: HashMap::new(),
            order: Vec::new(),
        });
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    /// Declare a binding; prefix-ambiguous names are rejected (7.0.3).
    fn declare(&mut self, name: &str, ty: Type, mutable: bool, span: Span) {
        let scope = self.scopes.last_mut().expect("scope stack never empty");
        if let Some(existing) = scope.bindings.get(name) {
            // shadowing problem/result is a lint, not an error (13.1)
            let is_attempt_name = matches!(name, "problem" | "result");
            if is_attempt_name {
                self.diags.push(
                    Diagnostic::warning(
                        "W0332",
                        format!("`{name}` is the special name that `attempt` binds — this shadowing is allowed but can confuse readers."),
                        span,
                    )
                    .with_note(String::from("a different name would read more clearly")),
                );
                scope
                    .bindings
                    .insert(name.to_string(), Binding { ty, mutable, span, moved: false });
                return;
            }
            self.diags.push(
                Diagnostic::error(
                    "E0330",
                    format!("There is already a name `{name}` in this scope."),
                    span,
                )
                .with_label(existing.span, "the first one was made here".to_string()),
            );
            return;
        }
        // prefix clash (7.0.3): `top` vs `top score`
        let prefix_clash = scope.bindings.keys().any(|k| {
            k.starts_with(&(name.to_string() + " ")) || name.starts_with(&(k.clone() + " "))
        });
        if prefix_clash {
            let other = scope
                .bindings
                .keys()
                .find(|k| {
                    let spaced = format!("{k} ");
                    k.starts_with(&(name.to_string() + " ")) || name.starts_with(&spaced)
                })
                .cloned()
                .unwrap_or_default();
            self.diags.push(
                Diagnostic::error(
                    "E0331",
                    format!("The name `{name}` could be confused with `{other}` — Lagom cannot tell them apart when reading."),
                    span,
                )
                .with_explanation("Two names where one starts with the other's words (`top` and `top score`) would make greedy matching ambiguous.")
                .with_fix("rename one of them"),
            );
        }
        scope
            .bindings
            .insert(name.to_string(), Binding { ty, mutable, span, moved: false });
        scope.order.push(name.to_string());
    }

    /// The caller used a binding already moved into an `owned` parameter (9.6).
    fn moved_diagnostic(&self, name: &str, span: Span) -> Diagnostic {
        Diagnostic::error(
            "E0404",
            format!("`{name}` was given away — it is no longer yours to use."),
            span,
        )
        .with_explanation(
            "An `owned` parameter takes the value from the caller: after the call, the value belongs to the callee. Using it again would read something you no longer own.",
        )
        .with_fix(format!(
            "make a copy before the call (`make copy equal to {name}`), or pass the copy"
        ))
        .with_fix_why(
            "the copy stays yours, so the owned call and the later use do not fight over one owner",
        )
        .with_note("If the later use is the point, pass a `borrowed` parameter instead of `owned`.")
    }

    /// Returns false if already moved; non-binding names are ignored.
    fn mark_moved(&mut self, name: &str) -> bool {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(b) = scope.bindings.get_mut(name) {
                if b.moved {
                    return false;
                }
                b.moved = true;
                return true;
            }
        }
        true
    }

    fn lookup(&self, name: &str) -> Option<Binding> {
        // narrowing lookup comes before bindings (8.5)
        for (n, ty) in self.narrowed.iter().rev() {
            if n == name {
                return Some(Binding {
                    ty: ty.clone(),
                    mutable: false,
                    span: Span::default(),
                    moved: false,
                });
            }
        }
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.bindings.get(name) {
                return Some(b.clone());
            }
        }
        None
    }

    fn option_inner(&self, name: &str) -> Option<Type> {
        let b = self.lookup(name)?;
        match b.ty {
            Type::Option(inner) => Some((*inner).clone()),
            _ => None,
        }
    }

    fn scope_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for scope in &self.scopes {
            for n in &scope.order {
                names.push(n.clone());
            }
        }
        for k in self.functions.keys() {
            names.push(k.clone());
        }
        names.sort();
        names.dedup();
        names
    }


    fn check_block_stmts(&mut self, block: &ast::Block) -> Vec<CheckedStmt> {
        self.push_scope();
        let mut out = Vec::new();
        for s in &block.stmts {
            out.push(self.check_stmt(s));
        }
        self.pop_scope();
        out
    }

    fn check_stmt(&mut self, s: &ast::Stmt) -> CheckedStmt {
        match s {
            Stmt::Make {
                mutable,
                name,
                value,
                annotation,
                span,
            } => {
                let expected = annotation.as_ref().map(|t| self.user_type(t.into()));
                let mut vt = self.check_expr(value, expected.as_ref());
                if let Some(ann) = &expected {
                    if !matches!(ann, Type::Error) {
                        self.require_assignable(ann, &vt, "the annotated value");
                        vt.ty = ann.clone();
                    }
                }
                if matches!(name.display().as_str(), "result" | "problem") {
                    self.diags.push(
                        Diagnostic::warning(
                            "W0332",
                            format!("`{}` is the special name that `attempt` binds — this shadowing is allowed but can confuse readers.", name.display()),
                            name.span,
                        )
                        .with_note(String::from("a different name would read more clearly")),
                    );
                }
                self.declare(&name.display(), vt.ty.clone(), *mutable, name.span);
                CheckedStmt {
                    kind: CheckedStmtKind::Make {
                        mutable: *mutable,
                        name: name.display(),
                        value: vt,
                    },
                    span: *span,
                }
            }
            Stmt::Set {
                target,
                value,
                span,
            } => {
                let tt = self.check_target(target, "`set`");
                let vt = self.check_expr(value, Some(&tt.ty));
                self.require_assignable(&tt.ty, &vt, "`set`");
                CheckedStmt {
                    kind: CheckedStmtKind::Set {
                        target: tt,
                        value: vt,
                    },
                    span: *span,
                }
            }
            Stmt::Change {
                decrease,
                target,
                value,
                span,
            } => {
                let what = if *decrease {
                    "`decrease`"
                } else {
                    "`increase`"
                };
                let tt = self.check_target(target, what);
                let vt = self.check_expr(value, Some(&Type::Number));
                if !tt.ty.is_numeric() && !matches!(tt.ty, Type::Error) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0334",
                            format!(
                                "{} needs a number to change, but `{}` is {}.",
                                what.trim_matches('`'),
                                tt.base,
                                tt.ty.display()
                            ),
                            tt.span,
                        )
                        .with_explanation(
                            "`increase` and `decrease` change a number by another number.",
                        ),
                    );
                }
                if !vt.ty.is_numeric() && !matches!(vt.ty, Type::Error) {
                    self.diags.push(Diagnostic::error(
                        "E0334",
                        format!(
                            "{} needs a number, but the amount is {}.",
                            what.trim_matches('`'),
                            vt.ty.display()
                        ),
                        vt.span(),
                    ));
                }
                CheckedStmt {
                    kind: CheckedStmtKind::Change {
                        decrease: *decrease,
                        target: tt,
                        value: vt,
                    },
                    span: *span,
                }
            }
            Stmt::If {
                branches,
                otherwise,
                span,
            } => {
                let mut out_branches = Vec::new();
                for (cond, block) in branches {
                    let ct = self.check_expr(cond, Some(&Type::Boolean));
                    self.require_boolean(&ct, "`if`");
                    let body = self.check_block_stmts(block);
                    out_branches.push((ct, body));
                }
                // inside the otherwise branch of `<name> is nothing`, narrow to inner type (8.5)
                let narrowed = otherwise.as_ref().and_then(|_| {
                    branches.first().and_then(|(cond, _)| {
                        // the parser desugars `x is nothing` to `x == nothing`
                        if let ast::Expr::Binary {
                            op: ast::BinOp::Equal,
                            left,
                            right,
                            ..
                        } = cond
                        {
                            if let (ast::Expr::Name { name, .. }, ast::Expr::Nothing { .. }) =
                                (left.as_ref(), right.as_ref())
                            {
                                let full = name.display();
                                return self.option_inner(&full).map(|inner| (full, inner));
                            }
                        }
                        None
                    })
                });
                let out_otherwise = otherwise.as_ref().map(|b| {
                    if let Some((name, inner)) = narrowed.clone() {
                        self.narrowed.push((name, inner));
                    }
                    let out = self.check_block_stmts(b);
                    if narrowed.is_some() {
                        self.narrowed.pop();
                    }
                    out
                });
                CheckedStmt {
                    kind: CheckedStmtKind::If {
                        branches: out_branches,
                        otherwise: out_otherwise,
                    },
                    span: *span,
                }
            }
            Stmt::Repeat(r) => self.check_repeat(r, s_stmt_span(s)),
            Stmt::Stop { span } => {
                if self.loop_depth == 0 {
                    self.diags.push(
                        Diagnostic::error(
                            "E0335",
                            "`stop` only works inside a `repeat` loop.",
                            *span,
                        )
                        .with_explanation("`stop` ends the turn of the loop it is inside."),
                    );
                }
                CheckedStmt {
                    kind: CheckedStmtKind::Stop,
                    span: *span,
                }
            }
            Stmt::Next { span } => {
                if self.loop_depth == 0 {
                    self.diags.push(
                        Diagnostic::error(
                            "E0335",
                            "`next` only works inside a `repeat` loop.",
                            *span,
                        )
                        .with_explanation("`next` jumps to the loop's next turn."),
                    );
                }
                CheckedStmt {
                    kind: CheckedStmtKind::Next,
                    span: *span,
                }
            }
            Stmt::GiveBack { value, span } => {
                let ret = self.current_returns.clone();
                match (&ret, self.current_body) {
                    (Some(rt), Body::Function) => {
                        let vt = if matches!(rt, Type::Error) {
                            self.check_expr(value, None)
                        } else {
                            self.check_expr(value, Some(rt))
                        };
                        self.require_assignable(rt, &vt, "`gives back`");
                        CheckedStmt {
                            kind: CheckedStmtKind::GiveBack { value: vt },
                            span: *span,
                        }
                    }
                    // returns is optional and inferred when absent (7.8, D-11)
                    (None, Body::Function) => {
                        let vt = self.check_expr(value, None);
                        CheckedStmt {
                            kind: CheckedStmtKind::GiveBack { value: vt },
                            span: *span,
                        }
                    }
                    _ => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0336",
                                "`gives back` only works inside a function.",
                                *span,
                            )
                            .with_explanation(
                                "Tests and top-level statements do not return values.",
                            ),
                        );
                        let vt = self.check_expr(value, None);
                        CheckedStmt {
                            kind: CheckedStmtKind::GiveBack { value: vt },
                            span: *span,
                        }
                    }
                }
            }
            Stmt::FailWith { value, span } => {
                // fail needs can fail, except task bodies which are their own boundary (13.1/14.2)
                if !self.current_can_fail && !self.in_task_body {
                    self.diags.push(
                        Diagnostic::error(
                            "E0337",
                            "This function does not say `can fail`, so it cannot `fail with`.",
                            *span,
                        )
                        .with_explanation("A function must declare `can fail` before it can fail.")
                        .with_fix("add a `can fail` clause to the function")
                        .with_fix_why("the declaration is what grants the failure somewhere honest to go — with `can fail` declared, the caller's `attempt` receives the failure instead of the compiler rejecting the `fail with` line"),
                    );
                }
                let vt = self.check_expr(value, Some(&Type::Text));
                self.require_type(&vt, &Type::Text, "`fail with`", "the failure message");
                CheckedStmt {
                    kind: CheckedStmtKind::FailWith { value: vt },
                    span: *span,
                }
            }
            Stmt::Attempt { expr, tail, span } => self.check_attempt(expr, tail.as_ref(), *span),
            Stmt::CheckThat { expr, span } => {
                let vt = self.check_expr(expr, Some(&Type::Boolean));
                self.require_boolean(&vt, "`check that`");
                CheckedStmt {
                    kind: CheckedStmtKind::CheckThat { expr: vt },
                    span: *span,
                }
            }
            Stmt::TryMany { times, bindings, body, span } => {
                if self.current_body != Body::Test {
                    self.diags.push(
                        Diagnostic::error(
                            "E0414",
                            "A property belongs in a test.",
                            *span,
                        )
                        .with_explanation(
                            "Property blocks sample inputs and assert with `check that`; `lagom test` is the runner that reports a counterexample. Tests are never part of a released program.",
                        )
                        .with_fix("move the property under `test \"…\"`"),
                    );
                }
                self.push_scope();
                let mut checked_bindings = Vec::new();
                for b in bindings {
                    let from = self.check_expr(&b.from, Some(&Type::Number));
                    let to = self.check_expr(&b.to, Some(&Type::Number));
                    for (e, what) in [(&from, "`from`"), (&to, "`to`")] {
                        if !matches!(e.ty, Type::Number | Type::NumericLit) {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0413",
                                    format!("A property's {what} bound must be a number."),
                                    e.span(),
                                )
                                .with_explanation(
                                    "`try many random` samples whole numbers; the bounds describe its inclusive range.",
                                )
                                .with_fix("sample from a number range"),
                            );
                        }
                    }
                    let name = b.name.display();
                    self.declare(&name, Type::Number, false, b.name.span);
                    checked_bindings.push((name, b.name.span, from, to));
                }
                let body = self.check_block_stmts(body);
                self.pop_scope();
                CheckedStmt {
                    kind: CheckedStmtKind::TryMany {
                        times: *times,
                        bindings: checked_bindings,
                        body,
                    },
                    span: *span,
                }
            }
            Stmt::Match {
                scrutinee,
                arms,
                otherwise,
                span,
            } => self.check_match(scrutinee, arms, otherwise, *span),
            Stmt::Unsafe { because, body, span } => {
                // unsafe needs a reason; missing one is an error (18.1)
                let has_reason = matches!(
                    because.as_deref().map(str::trim),
                    Some(reason) if !reason.is_empty()
                );
                if !has_reason {
                    self.diags.push(
                        Diagnostic::error(
                            "E0401",
                            "This `unsafe` region does not say why it is unsafe.",
                            *span,
                        )
                        .with_explanation(
                            "Unsafe regions are accountable, not forbidden: the `because` line is the contract that tells a reader (and you, later) what justifies leaving the safe language. Without it the region is an unexplained escape hatch.",
                        )
                        .with_fix(
                            "unsafe because calling a C function that needs a raw buffer",
                        )
                        .with_fix_why(
                            "the written reason is what turns an escape hatch into a reviewed decision.",
                        )
                        .with_note(
                            "If nothing in the region needs unsafe powers, delete the `unsafe` block and keep its statements.",
                        ),
                    );
                }
                // region body checks in a nested scope
                let saved_unsafe = self.in_unsafe;
                self.in_unsafe += 1;
                let checked = self.check_block_stmts(body);
                self.in_unsafe = saved_unsafe;
                CheckedStmt {
                    kind: CheckedStmtKind::Unsafe { body: checked },
                    span: *span,
                }
            }
            Stmt::Within { arena, body, span } => {
                // owning/arena region body checks in a nested scope (9.6/9.8)
                let saved = self.in_owning;
                self.in_owning += 1;
                let arena_name = arena.as_ref().map(|n| n.display());
                if let Some(name) = &arena_name {
                    self.arena_stack.push(name.clone());
                }
                let checked = self.check_block_stmts(body);
                if arena_name.is_some() {
                    self.arena_stack.pop();
                }
                self.in_owning = saved;
                CheckedStmt {
                    kind: CheckedStmtKind::Within { arena: arena_name, body: checked },
                    span: *span,
                }
            }
            // 14.5: desugars to atomic update(target, delta)
            Stmt::AtomicUpdate { target, value, ordering: _, span } => {
                self.require_unsafe(*span, "Atomic operations");
                let target_te = self.check_name_expr(target, target.span, None);
                let base_ty = match &target_te.ty {
                    Type::AtomicNumber => Some(Type::Number),
                    Type::AtomicBoolean => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("`{}` is an atomic boolean — it cannot be increased; use compare and exchange.", target.display()),
                                *span,
                            )
                            .with_explanation("Only an atomic number supports `increase atomic`."),
                        );
                        None
                    }
                    Type::Error => None,
                    other => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("`increase atomic` needs an atomic number, but `{}` is {}.", target.display(), other.display()),
                                *span,
                            )
                            .with_explanation("Make the binding with `an atomic number` inside an `unsafe` region."),
                        );
                        None
                    }
                };
                let v = self.check_expr(value, base_ty.as_ref());
                if base_ty.is_some() {
                    if !matches!(v.ty, Type::Number | Type::NumericLit | Type::Error) {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("`increase atomic` needs a number to add, but this is {}.", v.ty.display()),
                                *span,
                            )
                            .with_explanation("An atomic number increases by a number."),
                        );
                    }
                }
                let vspan = expr_span(value);
                let call = ast::CallExpr {
                    callee: Name { words: vec!["atomic update".to_string()], span: *span },
                    first: Some(Box::new(ast::Arg { expr: Box::new(target_te.expr), span: target.span })),
                    preps: Vec::new(),
                    and_args: vec![ast::Arg { expr: Box::new(v.expr), span: vspan }],
                    with_args: Vec::new(),
                    using_arg: None,
                    where_expr: None,
                    span: *span,
                };
                self.callee_spans.insert(*span, *span);
                self.node_types.insert(*span, Type::NothingLit);
                CheckedStmt {
                    kind: CheckedStmtKind::ExprStmt {
                        expr: TypedExpr { expr: Expr::Call(Box::new(call)), ty: Type::NothingLit },
                    },
                    span: *span,
                }
            }
            Stmt::CompareAndExchange { target, expected, replacement, ordering: _, span } => {
                self.require_unsafe(*span, "Atomic operations");
                let target_te = self.check_name_expr(target, target.span, None);
                let base_ty = match &target_te.ty {
                    Type::AtomicNumber => Some(Type::Number),
                    Type::AtomicBoolean => Some(Type::Boolean),
                    Type::Error => None,
                    other => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("`compare and exchange` needs an atomic value, but `{}` is {}.", target.display(), other.display()),
                                *span,
                            )
                            .with_explanation("Make the binding with `an atomic number` or `an atomic boolean` inside an `unsafe` region."),
                        );
                        None
                    }
                };
                let e = self.check_expr(expected, base_ty.as_ref());
                let r = self.check_expr(replacement, base_ty.as_ref());
                if let Some(exp) = &base_ty {
                    for (label, te) in [("expected", &e), ("replacement", &r)] {
                        let ok = match exp {
                            Type::Number => matches!(te.ty, Type::Number | Type::NumericLit | Type::Error),
                            Type::Boolean => matches!(te.ty, Type::Boolean | Type::Error),
                            _ => true,
                        };
                        if !ok {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0345",
                                    format!("The {label} value of `compare and exchange` must be {}, but this is {}.", exp.display(), te.ty.display()),
                                    *span,
                                )
                                .with_explanation("The expected and replacement values must match the atomic's own value type."),
                            );
                        }
                    }
                }
                let espan = expr_span(expected);
                let rspan = expr_span(replacement);
                let call = ast::CallExpr {
                    callee: Name { words: vec!["atomic compare exchange".to_string()], span: *span },
                    first: Some(Box::new(ast::Arg { expr: Box::new(target_te.expr), span: target.span })),
                    preps: Vec::new(),
                    and_args: vec![
                        ast::Arg { expr: Box::new(e.expr), span: espan },
                        ast::Arg { expr: Box::new(r.expr), span: rspan },
                    ],
                    with_args: Vec::new(),
                    using_arg: None,
                    where_expr: None,
                    span: *span,
                };
                self.callee_spans.insert(*span, *span);
                self.node_types.insert(*span, Type::NothingLit);
                CheckedStmt {
                    kind: CheckedStmtKind::ExprStmt {
                        expr: TypedExpr { expr: Expr::Call(Box::new(call)), ty: Type::NothingLit },
                    },
                    span: *span,
                }
            }
            Stmt::StartTask {
                body,
                keep_going,
                span,
            } => {
                // task body is a zero-param block-lambda; value discarded (14.2)
                let saved_task = self.in_task_body;
                let saved_spawn = self.saw_spawn_in_body;
                self.in_task_body = true;
                self.check_lambda_expected(&[], &ast::LambdaBody::Block(body.clone()), None, body.span);
                self.in_task_body = saved_task;
                // spawn satisfies the enclosing region's join (14.2)
                self.saw_spawn_in_body = true;
                let _ = saved_spawn;
                CheckedStmt {
                    kind: CheckedStmtKind::StartTask {
                        lambda_span: body.span,
                        keep_going: *keep_going,
                    },
                    span: *span,
                }
            }
            Stmt::WaitForAllTasks { span } => {
                // 14.2: join with no prior spawn in this body is E0390
                if !self.saw_spawn_in_body {
                    self.diags.push(
                        Diagnostic::error(
                            "E0390",
                            "`wait for all tasks` found no `start a task` to wait for.",
                            *span,
                        )
                        .with_explanation(format!(
                            "`wait for all tasks` joins the tasks this {} started. No `start a task` runs before it here, so it waits for nothing — the `wait for all tasks` line wants to come after the task it should join.",
                            if self.current_fn_display.is_empty() { "program" } else { "function" }
                        ))
                        .with_note("If no task was meant to run here, remove the `wait for all tasks` line."),
                    );
                }
                CheckedStmt {
                    kind: CheckedStmtKind::WaitForAllTasks,
                    span: *span,
                }
            }
            Stmt::ExprStmt { expr, span } => {
                // check_expr already reports an unhandled can-fail call (E0302) once
                let vt = self.check_expr(expr, None);
                CheckedStmt {
                    kind: CheckedStmtKind::ExprStmt { expr: vt },
                    span: *span,
                }
            }
        }
    }

    fn check_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[(ast::Pattern, ast::Block)],
        otherwise: &Option<ast::Block>,
        span: Span,
    ) -> CheckedStmt {
        let st = self.check_expr(scrutinee, None);
        let mut out_arms: Vec<(CheckedPattern, Vec<CheckedStmt>)> = Vec::new();
        let mut matched_variant: Option<(String, String)> = None;
        for (pat, block) in arms {
            let cp = self.check_pattern(pat, &st.ty);
            if let CheckedPattern::Variant { kind, variant, .. } = &cp {
                matched_variant = Some((kind.clone(), variant.clone()));
            }
            // arm bindings live in one scope inside the match
            self.push_scope();
            self.declare_pattern_bindings(&cp);
            let body = self.check_block_stmts(block);
            self.pop_scope();
            out_arms.push((cp, body));
        }
        let out_otherwise = otherwise.as_ref().map(|b| {
            self.push_scope();
            let body = self.check_block_stmts(b);
            self.pop_scope();
            body
        });
        self.check_exhaustive(
            &st,
            &out_arms,
            otherwise.is_some(),
            matched_variant.as_ref(),
            span,
        );
        CheckedStmt {
            kind: CheckedStmtKind::Match {
                scrutinee: st,
                arms: out_arms,
                otherwise: out_otherwise,
            },
            span,
        }
    }

    fn check_pattern(&mut self, pat: &ast::Pattern, scrutinee: &Type) -> CheckedPattern {
        match pat {
            ast::Pattern::Literal { value, span } => {
                let lit_ty = match value {
                    ast::PatternLiteral::Int(_) => Type::Number,
                    ast::PatternLiteral::Float(_) => Type::Decimal,
                    ast::PatternLiteral::Text(_) => Type::Text,
                    ast::PatternLiteral::Bool(_) => Type::Boolean,
                    ast::PatternLiteral::Nothing => Type::NothingLit,
                };
                let ok = match (&lit_ty, scrutinee) {
                    (Type::NothingLit, other) => matches!(other, Type::Option(_)),
                    (a, b) => unify_numeric(a, b).is_some() || a == b || matches!(b, Type::Error),
                };
                if !ok {
                    self.diags.push(
                        Diagnostic::error(
                            "E0362",
                            format!(
                                "This pattern matches {} but the matched value is {}.",
                                lit_ty.display(),
                                scrutinee.display()
                            ),
                            *span,
                        )
                        .with_explanation(
                            "A `when` pattern must match the type of the value in `match`.",
                        ),
                    );
                }
                CheckedPattern::Literal {
                    value: value.clone(),
                    span: *span,
                }
            }
            ast::Pattern::Name { name } => {
                let full = name.display();
                if let Type::Kind(kname) = scrutinee {
                    if let Some((vname, fields, vspan)) = self
                        .kinds
                        .get(kname)
                        .and_then(|k| k.variants.iter().find(|(n, _, _)| n == &full).cloned())
                    {
                        if !fields.is_empty() {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0363",
                                    format!("`{vname}` carries values — match them: `when a {vname} with {}`.",
                                        fields.iter().map(|(n, _, _)| n.clone()).collect::<Vec<_>>().join(" and ")),
                                    vspan,
                                ),
                            );
                        }
                        return CheckedPattern::Variant {
                            kind: kname.clone(),
                            variant: vname,
                            fields: Vec::new(),
                        };
                    }
                }
                CheckedPattern::Binding {
                    name: full,
                    span: name.span,
                }
            }
            ast::Pattern::Variant { name, fields, span } => {
                let vname = name.display();
                let (kname, def_fields): (String, Vec<(String, Type)>) = match scrutinee {
                    Type::Kind(k) => match self.variant_fields(k, &vname) {
                        Some(fs) => (k.clone(), fs),
                        None => {
                            let have = self
                                .kinds
                                .get(k)
                                .map(|kk| {
                                    kk.variants
                                        .iter()
                                        .map(|(n, _, _)| n.clone())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                })
                                .unwrap_or_default();
                            self.diags.push(
                                Diagnostic::error(
                                    "E0367",
                                    format!("There is no variant called `{vname}`."),
                                    name.span,
                                )
.with_explanation("A variant pattern names one of the kind's variants: `kind shape` + newline + `is a circle with radius of type number` makes `when a circle with radius r` legal.")
                                .with_note(format!("`{k}`'s variants are: {have}")),
                            );
                            (k.clone(), Vec::new())
                        }
                    },
                    Type::Error => (String::new(), Vec::new()),
                    other => {
                        self.diags.push(Diagnostic::error(
                            "E0363",
                            format!(
                                "`{vname}` is a variant pattern, but the matched value is {}.",
                                other.display()
                            ),
                            *span,
                        ));
                        (String::new(), Vec::new())
                    }
                };
                let mut out_fields: Vec<(String, CheckedPattern)> = Vec::new();
                for (fname, sub) in fields {
                    let fs = fname.display();
                    match def_fields.iter().find(|(n, _)| n == &fs) {
                        Some((_, fty)) => {
                            let sub_checked = self.check_pattern(sub, fty);
                            out_fields.push((fs, sub_checked));
                        }
                        None => {
                            let field_list = def_fields
                                .iter()
                                .map(|(n, _)| n.clone())
                                .collect::<Vec<_>>()
                                .join(", ");
                            self.diags.push(
                                Diagnostic::error(
                                    "E0364",
                                    format!("`{vname}` has no field called `{fs}`."),
                                    fname.span,
                                )
                                .with_note(format!("its fields are: {field_list}")),
                            );
                        }
                    }
                }
                CheckedPattern::Variant {
                    kind: kname,
                    variant: vname,
                    fields: out_fields,
                }
            }
            ast::Pattern::Something { inner, span } => {
                let inner_ty = match scrutinee {
                    Type::Option(t) => (**t).clone(),
                    Type::Error => Type::Error,
                    other => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0365",
                                format!("`something with value` matches an option, but the matched value is {}.", other.display()),
                                *span,
                            )
                            .with_explanation("Only an option (`a … or nothing`) can be `something` or `nothing` — 8.5."),
                        );
                        Type::Error
                    }
                };
                let inner_checked = self.check_pattern(inner, &inner_ty);
                CheckedPattern::Something {
                    inner: Box::new(inner_checked),
                    span: *span,
                }
            }
            ast::Pattern::Pair {
                first,
                second,
                span,
            } => {
                let (ft, st2) = match scrutinee {
                    Type::Pair(a, b) => ((**a).clone(), (**b).clone()),
                    Type::Error => (Type::Error, Type::Error),
                    other => {
                        self.diags.push(Diagnostic::error(
                            "E0365",
                            format!(
                                "`a pair of … and …` matches a pair, but the matched value is {}.",
                                other.display()
                            ),
                            *span,
                        ));
                        (Type::Error, Type::Error)
                    }
                };
                let f = self.check_pattern(first, &ft);
                let s = self.check_pattern(second, &st2);
                CheckedPattern::Pair {
                    first: Box::new(f),
                    second: Box::new(s),
                    span: *span,
                }
            }
            ast::Pattern::Wildcard => CheckedPattern::Wildcard,
        }
    }

    fn declare_pattern_bindings(&mut self, pat: &CheckedPattern) {
        match pat {
            CheckedPattern::Binding { name, span } => {
                self.declare(name, Type::Error, false, *span);
            }
            CheckedPattern::Variant { fields, .. } => {
                for (_, sub) in fields {
                    self.declare_pattern_bindings(sub);
                }
            }
            CheckedPattern::Something { inner, .. } => self.declare_pattern_bindings(inner),
            CheckedPattern::Pair { first, second, .. } => {
                self.declare_pattern_bindings(first);
                self.declare_pattern_bindings(second);
            }
            CheckedPattern::Literal { .. } | CheckedPattern::Wildcard => {}
        }
    }

    /// Exhaustiveness per 7.12: all variants, both option cases, or a catch-all/otherwise.
    fn check_exhaustive(
        &mut self,
        scrutinee: &TypedExpr,
        arms: &[(CheckedPattern, Vec<CheckedStmt>)],
        has_otherwise: bool,
        _matched_variant: Option<&(String, String)>,
        span: Span,
    ) {
        if has_otherwise {
            return;
        }
        let missing = match &scrutinee.ty {
            Type::Kind(kname) => {
                let Some(kind) = self.kinds.get(kname) else {
                    return;
                };
                let mut missing: Vec<String> = Vec::new();
                for (vname, _, _) in &kind.variants {
                    let covered = arms.iter().any(|(p, _)| match p {
                        CheckedPattern::Variant { variant, .. } => variant == vname,
                        CheckedPattern::Binding { name, .. } => name == vname,
                        _ => false,
                    });
                    if !covered {
                        missing.push(vname.clone());
                    }
                }
                if missing.is_empty() {
                    None
                } else {
                    Some(format!(
                        "this `match` misses {} of the kind `{kname}`: {}",
                        missing.len(),
                        missing.join(", ")
                    ))
                }
            }
            Type::Option(_) => {
                let has_nothing = arms.iter().any(|(p, _)| {
                    matches!(
                        p,
                        CheckedPattern::Literal {
                            value: ast::PatternLiteral::Nothing,
                            ..
                        }
                    )
                });
                let has_something = arms
                    .iter()
                    .any(|(p, _)| matches!(p, CheckedPattern::Something { .. }));
                let mut missing: Vec<String> = Vec::new();
                if !has_nothing {
                    missing.push("nothing".into());
                }
                if !has_something {
                    missing.push("something with value …".into());
                }
                if missing.is_empty() {
                    None
                } else {
                    Some(format!("this `match` misses: {}", missing.join(", ")))
                }
            }
            _ => {
                let has_catch_all = arms.iter().any(|(p, _)| {
                    matches!(
                        p,
                        CheckedPattern::Binding { .. }
                            | CheckedPattern::Wildcard
                            | CheckedPattern::Pair { .. }
                    )
                });
                if has_catch_all {
                    None
                } else {
                    Some("this `match` can miss values — add an `otherwise` arm".into())
                }
            }
        };
        if let Some(what) = missing {
            self.diags.push(
                Diagnostic::error("E0360", what, span)
                    .with_explanation("A `match` must handle every case. Add the missing `when` arm, or an `otherwise` arm for everything else.")
                    .with_fix("otherwise\n    …"),
            );
        }
    }

    fn check_repeat(&mut self, r: &ast::Repeat, span: Span) -> CheckedStmt {
        match r {
            Repeat::Count {
                times: (v, _),
                binding,
                body,
                ..
            } => {
                self.loop_depth += 1;
                self.push_scope();
                if let Some(b) = binding {
                    self.declare(&b.display(), Type::Number, false, b.span);
                }
                let out_body = self.check_stmt_list(body);
                self.pop_scope();
                self.loop_depth -= 1;
                CheckedStmt {
                    kind: CheckedStmtKind::RepeatCount {
                        times: *v,
                        binding: binding.as_ref().map(|b| b.display()),
                        body: out_body,
                    },
                    span,
                }
            }
            Repeat::While { cond, body, .. } => {
                let ct = self.check_expr(cond, Some(&Type::Boolean));
                self.require_boolean(&ct, "`repeat while`");
                self.loop_depth += 1;
                self.push_scope();
                let out_body = self.check_stmt_list(body);
                self.pop_scope();
                self.loop_depth -= 1;
                CheckedStmt {
                    kind: CheckedStmtKind::RepeatWhile {
                        cond: ct,
                        body: out_body,
                    },
                    span,
                }
            }
            Repeat::ForEach {
                item,
                index,
                iter,
                body,
                ..
            } => {
                let it = self.check_expr(iter, None);
                let mut poll_elem: Option<Type> = None;
                let elem = match &it.ty {
                    Type::List(e) => (**e).clone(),
                    Type::Map(k, v) => Type::Pair(Box::new((**k).clone()), Box::new((**v).clone())),
                    Type::Error => Type::Error,
                    // iterable poll: element type is the option inside give next's return (11.3)
                    Type::Struct(cname)
                        if self.class_ifaces.get(cname).map_or(false, |set| {
                            set.iter().any(|(i, _)| i == ITERABLE_IFACE)
                        }) =>
                    {
                        let callee = format!("method {cname} {ITERABLE_METHOD}");
                        match self.functions.get(&callee).map(|c| c.ret.clone()) {
                            Some(Type::Option(inner)) => {
                                let inner = (*inner).clone();
                                poll_elem = Some(inner.clone());
                                inner
                            }
                            _ => Type::Error,
                        }
                    }
                    other => {
                        let hint = if let Type::Struct(_) = other {
                            " An ordinary class can walk too: declare `can give next` giving back an option, and claim `does iterable`."
                        } else {
                            ""
                        };
                        self.diags.push(
                            Diagnostic::error(
                                "E0338",
                                format!(
                                    "`for each` needs a list, a map, or a class that `does iterable`, but this is {}.{hint}",
                                    other.display(),
                                ),
                                it.span(),
                            )
                            .with_explanation(
                                "`repeat for each item in <list>` walks through the list's items; a class that `does iterable` walks through its `give next` polls.",
                            ),
                        );
                        Type::Error
                    }
                };
                // streamed walks have no positions
                if poll_elem.is_some() {
                    if let Some(ix) = index {
                        self.diags.push(
                            Diagnostic::error(
                                "E0398",
                                format!(
                                    "`for each` over an iterable takes no comma index — this walk polls `give next` and owns no positions."
                                ),
                                ix.span,
                            )
                            .with_explanation(
                                "Lists and maps count their members; an iterable yields values on demand. Drop the `, name` and count inside the loop yourself if you need to.",
                            ),
                        );
                    }
                }
                self.loop_depth += 1;
                self.push_scope();
                self.declare(&item.display(), elem, false, item.span);
                if poll_elem.is_none() {
                    if let Some(ix) = index {
                        self.declare(&ix.display(), Type::Number, false, ix.span);
                    }
                }
                let out_body = self.check_stmt_list(body);
                self.pop_scope();
                self.loop_depth -= 1;
                CheckedStmt {
                    kind: CheckedStmtKind::RepeatForEach {
                        item: item.display(),
                        index: if poll_elem.is_none() {
                            index.as_ref().map(|i| i.display())
                        } else {
                            None
                        },
                        iter: it,
                        poll_elem,
                        body: out_body,
                    },
                    span,
                }
            }
        }
    }

    fn check_stmt_list(&mut self, block: &ast::Block) -> Vec<CheckedStmt> {
        block.stmts.iter().map(|s| self.check_stmt(s)).collect()
    }

    /// `attempt`: tails bind `problem`/`result`; `as` renames the failure (13.1).
    fn check_attempt(
        &mut self,
        expr: &Expr,
        tail: Option<&ast::AttemptTail>,
        span: Span,
    ) -> CheckedStmt {
        // bare attempt requires can fail on the caller (E0332)
        if tail.is_none() && !self.current_can_fail {
            self.diags.push(
                Diagnostic::error(
                    "E0332",
                    "An `attempt` without a failure branch passes the problem on — this function must say `can fail`.",
                    span,
                )
                .with_explanation("A bare attempt hands any failure to this function's caller, which is only possible if the function declares `can fail`.")
                .with_fix("add a `can fail` clause to this function, or handle it with `if it fails then … otherwise …`"),
            );
        }
        let saved_fail = self.current_can_fail;
        if tail.is_some() {
            self.current_can_fail = false;
        }
        self.attempt_depth += 1;
        let inner = self.check_expr(expr, None);
        self.attempt_depth -= 1;
        self.current_can_fail = saved_fail;

        let mut out_tail = None;
        if let Some(tail) = tail {
            match tail {
                ast::AttemptTail::Propagate => {
                    // `?` needs a caller; finalizers reject it (10.4/R-20.3)
                    if self.in_deinit {
                        self.diags.push(self.finalizer_failure("the attempt", span));
                    } else if !self.current_can_fail {
                        self.diags.push(
                            Diagnostic::error(
                                "E0332",
                                "`and pass the problem on` needs the function itself to say `can fail`.",
                                span,
                            )
                            .with_explanation("Passing a problem on hands it to this function's caller — so this function must be able to fail too.")
                            .with_fix("add a `can fail` clause to this function"),
                        );
                    }
                    // `?` binds `result` for the statements that follow (G-26)
                    self.declare("result", inner.ty.clone(), false, inner.span());
                    out_tail = Some(CheckedAttemptTail::Propagate);
                }
                ast::AttemptTail::IfItFails {
                    then_block,
                    otherwise,
                } => {
                    self.push_scope();
                    self.declare("problem", Type::Text, false, span);
                    let then_body = self.check_stmt_list_scoped(then_block);
                    self.pop_scope();
                    let otherwise_body = otherwise.as_ref().map(|ob| {
                        self.push_scope();
                        self.declare("result", inner.ty.clone(), false, inner.span());
                        let b = self.check_stmt_list_scoped(ob);
                        self.pop_scope();
                        b
                    });
                    out_tail = Some(CheckedAttemptTail::IfItFails {
                        then_block: then_body,
                        otherwise: otherwise_body,
                    });
                }
                ast::AttemptTail::As {
                    name,
                    block,
                    otherwise,
                } => {
                    self.push_scope();
                    self.declare(&name.display(), Type::Text, false, name.span);
                    let as_body = self.check_stmt_list_scoped(block);
                    self.pop_scope();
                    let otherwise_body = otherwise.as_ref().map(|ob| {
                        self.push_scope();
                        self.declare("result", inner.ty.clone(), false, inner.span());
                        let b = self.check_stmt_list_scoped(ob);
                        self.pop_scope();
                        b
                    });
                    out_tail = Some(CheckedAttemptTail::As {
                        name: name.display(),
                        name_span: name.span,
                        block: as_body,
                        otherwise: otherwise_body,
                    });
                }
            }
        }
        CheckedStmt {
            kind: CheckedStmtKind::Attempt {
                inner,
                tail: out_tail,
            },
            span,
        }
    }

    fn check_stmt_list_scoped(&mut self, block: &ast::Block) -> Vec<CheckedStmt> {
        block.stmts.iter().map(|s| self.check_stmt(s)).collect()
    }

    /// Check a set/increase/decrease target; `first of L` means `L at 0` (7.2, G-13).
    fn check_target(&mut self, target: &ast::Target, what: &str) -> TypedTarget {
        let base_name = target.base.display();
        // G-13: rewrite `set first of L` to `set L at 0`
        if base_name == "first"
            && target.accessors.len() >= 1
            && matches!(target.accessors[0], Accessor::Of { .. })
            && self.lookup("first").is_none()
            && self.functions.contains_key("first")
        {
            let base_of = match &target.accessors[0] {
                Accessor::Of { field, span } => {
                    let _ = field;
                    *span
                }
                _ => unreachable!(),
            };
            let mut rewritten = ast::Target {
                base: Name {
                    words: vec!["ps".into()],
                    span: base_of,
                },
                accessors: Vec::new(),
                span: target.span,
            };
            if let Accessor::Of { field, .. } = &target.accessors[0] {
                let _ = field;
            }
            if let Accessor::Of { field, .. } = &target.accessors[0] {
                rewritten.base = field.clone();
            }
            rewritten.accessors.push(Accessor::At {
                index: Expr::Int {
                    value: 0,
                    span: base_of,
                },
                span: base_of,
            });
            for acc in target.accessors.iter().skip(1) {
                rewritten.accessors.push(acc.clone());
            }
            return self.check_target(&rewritten, what);
        }
        // rewrite `score of p` when p carries field score (7.11)
        if !self.lookup(&base_name).is_some() && target.accessors.len() == 1 {
            if let Accessor::Of { field, span } = &target.accessors[0] {
                let arg_name = field.display();
                if self.lookup(&arg_name).is_some() {
                    let arg_ty = self.lookup(&arg_name).map(|b| b.ty).unwrap_or(Type::Error);
                    if let Type::Struct(_) = arg_ty {
                        let rewritten = ast::Target {
                            base: field.clone(),
                            accessors: vec![Accessor::Of {
                                field: target.base.clone(),
                                span: *span,
                            }],
                            span: target.span,
                        };
                        return self.check_target(&rewritten, what);
                    }
                }
            }
        }
        // field-first also when a takes param shadows the field name (10.3)
        if target.accessors.len() == 1 {
            if let Accessor::Of { field, span } = &target.accessors[0] {
                let arg_name = field.display();
                let arg_ty = self.lookup(&arg_name).map(|b| b.ty.clone());
                if let Some(Type::Struct(cname)) = &arg_ty {
                    let shadows_field = self
                        .classes
                        .get(cname)
                        .map_or(false, |d| d.fields.iter().any(|(n, _, _)| n == &base_name));
                    if self.classes.contains_key(cname) && shadows_field {
                        let rewritten = ast::Target {
                            base: field.clone(),
                            accessors: vec![Accessor::Of {
                                field: target.base.clone(),
                                span: *span,
                            }],
                            span: target.span,
                        };
                        return self.check_target(&rewritten, what);
                    }
                }
            }
        }
        // implicit receiver field write inside a method: `set count to 5` (10.2)
        if target.accessors.is_empty()
            && target.base.words.len() == 1
            && self.lookup(&base_name).is_none()
        {
            if let Some(cname) = &self.current_method_class {
                if self
                    .classes
                    .get(cname)
                    .map_or(false, |c| c.fields.iter().any(|(n, _, _)| n == &base_name))
                {
                    let rewritten = ast::Target {
                        base: Name {
                            words: vec!["myself".to_string()],
                            span: target.base.span,
                        },
                        accessors: vec![Accessor::Of {
                            field: target.base.clone(),
                            span: target.base.span,
                        }],
                        span: target.span,
                    };
                    return self.check_target(&rewritten, what);
                }
            }
        }
        let base_binding = match self.lookup(&base_name) {
            Some(b) => {
                if b.moved {
                    self.diags.push(self.moved_diagnostic(&base_name, target.base.span));
                }
                // record the use -> decl edge for mutation targets (rename/references)
                self.resolved_uses.insert(target.base.span, b.span);
                Some(b)
            }
            None => {
                self.diags
                    .push(self.unknown_name(&base_name, target.base.span));
                None
            }
        };
        if let Some(b) = &base_binding {
            // class fields are mutable through any alias; only re-pointing the binding needs changing (9.3)
            let class_ref = matches!(&b.ty, Type::Struct(s) if self.classes.contains_key(s));
            if !b.mutable && !(class_ref && !target.accessors.is_empty()) {
                self.diags.push(
                    Diagnostic::error(
                        "E0339",
                        format!("`{base_name}` was made without `changing`, so it cannot be changed."),
                        target.base.span,
                    )
                    .with_label(b.span, String::from("made here (immutable)"))
                    .with_fix(format!("make changing {base_name} equal to …"))
                    .with_fix_why("`changing` is what makes a binding mutable — only a `changing` binding accepts `set`, `increase`, or `decrease`"),
                );
            }
        }
        let mut out = TypedTarget {
            base: base_name,
            accessors: Vec::new(),
            ty: base_binding.map(|b| b.ty).unwrap_or(Type::Error),
            span: target.span,
        };
        for acc in &target.accessors {
            match acc {
                Accessor::At { index, span } => {
                    // list index must be number; map index must be the key type (7.6)
                    let want = match &out.ty {
                        Type::Map(k, _) => (**k).clone(),
                        _ => Type::Number,
                    };
                    let it = self.check_expr(index, Some(&want));
                    self.require_type(&it, &want, "a list or map index", "the index");
                    out.ty = match out.ty.clone() {
                        Type::List(e) => (*e).clone(),
                        Type::Map(_, v) => (*v).clone(),
                        Type::Error => Type::Error,
                        other => {
                            self.diags.push(Diagnostic::error(
                                "E0342",
                                format!(
                                    "`at` needs a list or a map, but this is {}.",
                                    other.display()
                                ),
                                *span,
                            ));
                            Type::Error
                        }
                    };
                    out.accessors.push(TypedAccessor::At { index: it });
                }
                Accessor::Of { field, span } => {
                    out.ty = match out.ty.clone() {
                        Type::Struct(sname) => {
                            let field_name = field.display();
                            // writing a shared field is method-only too (14.4)
                            self.check_shared_field_access(&sname, &field_name, *span);
                            // C structure field assignment needs unsafe/owning (17.3)
                            self.check_c_struct_access(&sname, *span, "Assigning a field of");
                            match self.struct_or_class_field(&sname, &field_name) {
                                Some(t) => t,
                                None => {
                                    let fields = self.user_type_fields(&sname);
                                    self.diags.push(
                                        Diagnostic::error(
                                            "E0343",
                                            format!(
                                                "`{sname}` has no field called `{field_name}`."
                                            ),
                                            *span,
                                        )
                                        .with_note(format!("its fields are: {fields}")),
                                    );
                                    Type::Error
                                }
                            }
                        }
                        Type::Error => Type::Error,
                        other => {
                            self.diags.push(Diagnostic::error(
                                "E0343",
                                format!(
                                    "`of` reads a structure's field, but `{}` is {}.",
                                    field.display(),
                                    other.display()
                                ),
                                *span,
                            ));
                            Type::Error
                        }
                    };
                    out.accessors.push(TypedAccessor::Of {
                        field: field.display(),
                    });
                }
            }
        }
        let _ = what;
        out
    }

    /// `shared` fields are only readable/writable inside the class's methods (14.4).
    fn check_shared_field_access(&mut self, type_name: &str, field: &str, span: Span) {
        let shared = self
            .classes
            .get(type_name)
            .map_or(false, |c| c.shared.iter().any(|n| n == field));
        if !shared {
            return;
        }
        let allowed = self
            .current_method_class
            .as_deref()
            .map_or(false, |c| self.class_is_or_extends(c, type_name));
        if allowed {
            return;
        }
        self.diags.push(
            Diagnostic::error(
                "E0402",
                format!(
                    "`{field}` is a shared field of `{type_name}` — only `{type_name}`'s own methods may touch it."
                ),
                span,
            )
            .with_explanation(
                "A `shared` field is guarded by its class: entering a method acquires the guard and holds it for the whole body, which is what makes the field safe to share between tasks. Touching the field from outside a method would bypass that guard.",
            )
            .with_fix(format!(
                "add a method to `{type_name}` that does this, and call the method"
            ))
            .with_fix_why(
                "the method body is where the guard is held, so the field is never read or written outside its protection",
            ),
        );
    }

    /// True when `class` is `base` or extends it; walk bounded for cycles.
    fn class_is_or_extends(&self, class: &str, base: &str) -> bool {
        let mut cur = Some(class);
        let mut hops = 0usize;
        while let Some(c) = cur {
            if c == base {
                return true;
            }
            if hops > self.class_base.len() {
                break;
            }
            hops += 1;
            cur = self.class_base.get(c).map(|(b, _)| b.as_str());
        }
        false
    }

    fn struct_field(&self, sname: &str, field: &str) -> Option<Type> {
        self.structs.get(sname).and_then(|s| {
            s.fields
                .iter()
                .find(|(n, _, _)| n == field)
                .map(|(_, t, _)| t.clone())
        })
    }

    /// Class field table; class values share `Type::Struct(name)` (10.2).
    fn class_field(&self, cname: &str, field: &str) -> Option<Type> {
        self.classes.get(cname).and_then(|s| {
            s.fields
                .iter()
                .find(|(n, _, _)| n == field)
                .map(|(_, t, _)| t.clone())
        })
    }

    fn struct_or_class_field(&self, tname: &str, field: &str) -> Option<Type> {
        self.struct_field(tname, field)
            .or_else(|| self.class_field(tname, field))
    }

    fn user_type_fields(&self, tname: &str) -> String {
        self.structs
            .get(tname)
            .or_else(|| self.classes.get(tname))
            .map(|s| {
                s.fields
                    .iter()
                    .map(|(n, _, _)| n.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    }

    fn unknown_name(&self, name: &str, span: Span) -> Diagnostic {
        let mut d = Diagnostic::error(
            "E0344",
            format!("I do not know what `{name}` is. Make it first with `make`."),
            span,
        )
        .with_explanation("Names must be made with `make` (or come from `takes`, `using`, or a loop) before they are used.");
        let suggestions = did_you_mean(name, &self.scope_names());
        if let Some(best) = suggestions.first() {
            d = d.with_fix(format!("did you mean `{best}`?"))
                .with_fix_why(format!(
                    "`{best}` is a name this scope already has — the line then reads the value you made instead of inventing a new one"
                ));
        }
        d
    }

    fn field_names_of(&self, tyname: &str) -> Vec<String> {
        self.structs
            .get(tyname)
            .or_else(|| self.classes.get(tyname))
            .map(|s| s.fields.iter().map(|(n, _, _)| n.clone()).collect())
            .unwrap_or_default()
    }

    /// Closest real field of the type, or None when nothing is close enough.
    fn field_did_you_mean(&self, name: &str, tyname: &str) -> Option<String> {
        did_you_mean(name, &self.field_names_of(tyname)).first().cloned()
    }


    /// Check an expression; `expected` is the inference hint (R-15, D-11).
    fn check_expr(&mut self, e: &Expr, expected: Option<&Type>) -> TypedExpr {
        // record every node's type by span for HIR
        let out = self.check_expr_inner(e, expected);
        self.node_types.insert(expr_span(&out.expr), out.ty.clone());
        out
    }

    fn check_expr_inner(&mut self, e: &Expr, expected: Option<&Type>) -> TypedExpr {
        match e {
            Expr::NewObject { name, fields, span } => {
                // with construction clauses the site calls the matching clause (10.3)
                let cname = name.display();
                if self.ctor_clauses.iter().any(|(c, _, _)| c == &cname) {
                    self.dispatch_construction(name, fields, *span)
                } else {
                    self.check_class_construction(name, fields, *span)
                }
            }
            // channel value: the type phrase is the construction (14.3)
            Expr::ChannelLit { .. } => TypedExpr {
                expr: e.clone(),
                ty: Type::Channel(Box::new(Type::Error)),
            },
            Expr::Int { .. } => {
                // literals unify with the expected numeric type; default number (R-15)
                let ty = match expected {
                    Some(Type::Decimal) => Type::Decimal,
                    Some(Type::NumericLit) => Type::NumericLit,
                    _ => Type::Number,
                };
                TypedExpr {
                    expr: e.clone(),
                    ty,
                }
            }
            Expr::Float { .. } => TypedExpr {
                expr: e.clone(),
                ty: Type::Decimal,
            },
            Expr::Text { .. } => TypedExpr {
                expr: e.clone(),
                ty: Type::Text,
            },
            Expr::Bool { .. } => TypedExpr {
                expr: e.clone(),
                ty: Type::Boolean,
            },
            Expr::Nothing { .. } => TypedExpr {
                expr: e.clone(),
                ty: Type::NothingLit,
            },
            Expr::Name { name, span } => self.check_name_expr(name, *span, expected),
            Expr::Interp { parts, span } => {
                // check interpolation expressions and keep the checked form (S-9)
                let mut out = Vec::new();
                for part in parts {
                    match part {
                        ast::InterpPart::Lit(s) => out.push(ast::InterpPart::Lit(s.clone())),
                        ast::InterpPart::Expr(inner) => {
                            let t = self.check_expr(inner, None);
                            out.push(ast::InterpPart::Expr(t.expr));
                        }
                    }
                }
                TypedExpr {
                    expr: Expr::Interp {
                        parts: out,
                        span: *span,
                    },
                    ty: Type::Text,
                }
            }
            Expr::Group { inner, .. } => self.check_expr(inner, expected),
            Expr::Neg { inner, span } => {
                let it = self.check_expr(inner, expected);
                if !it.ty.is_numeric() && !matches!(it.ty, Type::Error) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0345",
                            format!("You can only negate a number, but this is {}.", it.ty.display()),
                            *span,
                        )
                        .with_explanation("A leading `-` turns a number negative — the value after it must be a number."),
                    );
                }
                TypedExpr {
                    expr: e.clone(),
                    ty: it.ty,
                }
            }
            Expr::Not { inner, span: _ } => {
                let it = self.check_expr(inner, Some(&Type::Boolean));
                self.require_boolean(&it, "`not`");
                TypedExpr {
                    expr: e.clone(),
                    ty: Type::Boolean,
                }
            }
            Expr::Binary {
                op,
                left,
                right,
                span,
            } => self.check_binary(*op, left, right, *span, expected),
            Expr::ListLit { elements, span: _ } => {
                let elem_expected = match expected {
                    Some(Type::List(e)) => Some((**e).clone()),
                    _ => None,
                };
                let mut elem_ty: Option<Type> = None;
                for el in elements {
                    let et = self.check_expr(el, elem_expected.as_ref());
                    match &et.ty {
                        Type::Error => {}
                        t => match &elem_ty {
                            None => elem_ty = Some(t.clone()),
                            Some(prev) => match unify_numeric(prev, t) {
                                Some(u) => elem_ty = Some(u),
                                None => {
                                    self.diags.push(
                                        Diagnostic::error(
                                            "E0346",
                                            format!(
                                                "This list mixes {} and {}.",
                                                prev.display(),
                                                t.display()
                                            ),
                                            expr_span(el),
                                        )
                                        .with_explanation(
                                            "Every item in a list must have the same type.",
                                        ),
                                    );
                                }
                            },
                        },
                    }
                }
                let elem = elem_ty.or(elem_expected).unwrap_or(Type::Error);
                TypedExpr {
                    expr: e.clone(),
                    ty: Type::List(Box::new(elem)),
                }
            }
            Expr::MapLit { entries, .. } => {
                let mut k_ty: Option<Type> = None;
                let mut v_ty: Option<Type> = None;
                for (k, v) in entries {
                    let kt = self.check_expr(k, None);
                    let vt = self.check_expr(v, None);
                    k_ty = Some(unify_opt(k_ty, kt.ty));
                    v_ty = Some(unify_opt(v_ty, vt.ty));
                }
                let k = k_ty.unwrap_or(Type::Error);
                let v = v_ty.unwrap_or(Type::Error);
                TypedExpr {
                    expr: e.clone(),
                    ty: Type::Map(Box::new(k), Box::new(v)),
                }
            }
            Expr::PairLit { first, second, .. } => {
                let ft = self.check_expr(first, None);
                let st = self.check_expr(second, None);
                TypedExpr {
                    expr: e.clone(),
                    ty: Type::Pair(Box::new(ft.ty), Box::new(st.ty)),
                }
            }
            Expr::StructLit { name, fields, span } => {
                // structure literal and variant construction share this shape; sema classifies them
                let sname = name.display();
                if self.classes.contains_key(&sname) {
                    self.check_class_construction(name, fields, *span)
                } else if !self.structs.contains_key(&sname)
                    && self
                        .kinds
                        .values()
                        .any(|k| k.variants.iter().any(|(n, _, _)| n == &sname))
                {
                    let owned: Vec<(Name, Expr)> = fields.clone();
                    self.check_variant_lit(name, &owned, *span)
                } else {
                    self.check_struct_lit(name, fields, *span, e)
                }
            }
            Expr::VariantLit { name, fields, span } => self.check_variant_lit(name, fields, *span),
            Expr::Lambda { params, body, span } => {
                self.check_lambda_expected(params, body, expected, *span)
            }
            Expr::AttemptExpr { expr, span } => {
                // bare attempt expression needs can fail; finalizers reject it (13.1/R-20.3)
                if self.in_deinit {
                    self.diags
                        .push(self.finalizer_failure("this attempt", *span));
                } else if !self.current_can_fail {
                    self.diags.push(
                        Diagnostic::error(
                            "E0332",
                            "An `attempt` without a failure branch passes the problem on — this function must say `can fail`.",
                            *span,
                        )
                        .with_explanation("A bare attempt hands any failure to this function's caller, which is only possible if the function declares `can fail`.")
                        .with_fix("add a `can fail` clause to this function, or handle it with `if it fails then … otherwise …`"),
                    );
                }
                self.attempt_depth += 1;
                let inner = self.check_expr(expr, expected);
                self.attempt_depth -= 1;
                TypedExpr {
                    expr: e.clone(),
                    ty: inner.ty,
                }
            }
            Expr::SomeValue { value, span } => {
                // something with value v: result is an option of v's type (8.5, G-21)
                let inner_ty = match expected {
                    Some(Type::Option(t)) => (**t).clone(),
                    _ => self.check_expr(value, None).ty,
                };
                let inner = self.check_expr(value, Some(&inner_ty));
                if !matches!(inner.ty, Type::Error)
                    && !matches!(inner_ty, Type::Error)
                    && inner.ty != inner_ty
                {
                    self.diags.push(
                        Diagnostic::error(
                            "E0365",
                            format!(
                                "`something with value` was expected to hold a {}, but this value is a {}.",
                                inner_ty.display(),
                                inner.ty.display()
                            ),
                            *span,
                        )
                        .with_explanation("The value inside `something with value` must match the option's inner type — 8.5."),
                    );
                }
                TypedExpr {
                    expr: e.clone(),
                    ty: Type::Option(Box::new(inner_ty)),
                }
            }
            // atomics and raw memory
            Expr::AtomicNew { boolean, span } => {
                self.require_unsafe(*span, "Atomic operations");
                TypedExpr {
                    expr: e.clone(),
                    ty: if *boolean { Type::AtomicBoolean } else { Type::AtomicNumber },
                }
            }
            Expr::AtomicLoad { target, ordering, span } => {
                self.require_unsafe(*span, "Atomic operations");
                let t = self.check_expr(target, None);
                let ty = match &t.ty {
                    Type::AtomicNumber => Type::Number,
                    Type::AtomicBoolean => Type::Boolean,
                    Type::Error => Type::Error,
                    other => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("`load` needs an atomic value, but this is {}.", other.display()),
                                *span,
                            )
                            .with_explanation("Make the binding with `an atomic number` or `an atomic boolean` inside an `unsafe` region."),
                        );
                        Type::Error
                    }
                };
                TypedExpr {
                    expr: Expr::AtomicLoad { target: Box::new(t.expr), ordering: *ordering, span: *span },
                    ty,
                }
            }
            Expr::AtomicStore { value, target, ordering, span } => {
                self.require_unsafe(*span, "Atomic operations");
                let t = self.check_expr(target, None);
                let expected = match &t.ty {
                    Type::AtomicNumber => Some(Type::Number),
                    Type::AtomicBoolean => Some(Type::Boolean),
                    Type::Error => None,
                    other => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("`store` needs an atomic value, but this is {}.", other.display()),
                                *span,
                            )
                            .with_explanation("Make the binding with `an atomic number` or `an atomic boolean` inside an `unsafe` region."),
                        );
                        None
                    }
                };
                let v = self.check_expr(value, expected.as_ref());
                if let Some(exp) = &expected {
                    let ok = match exp {
                        Type::Number => matches!(v.ty, Type::Number | Type::NumericLit | Type::Error),
                        Type::Boolean => matches!(v.ty, Type::Boolean | Type::Error),
                        _ => true,
                    };
                    if !ok {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("This atomic holds {}, but the stored value is {}.", exp.display(), v.ty.display()),
                                *span,
                            )
                            .with_explanation("The stored value must match the atomic's own value type."),
                        );
                    }
                }
                TypedExpr {
                    expr: Expr::AtomicStore {
                        value: Box::new(v.expr),
                        target: Box::new(t.expr),
                        ordering: *ordering,
                        span: *span,
                    },
                    ty: Type::NothingLit,
                }
            }
            Expr::Allocate { elem, size, span } => {
                self.require_raw_or_owning(*span, "Allocating raw memory");
                let elem_ty = Type::from(elem.as_ref());
                let elem_ok = matches!(elem_ty, Type::Byte | Type::Number | Type::Error);
                if !elem_ok {
                    self.diags.push(
                        Diagnostic::error(
                            "E0345",
                            format!("Raw memory can hold `byte` or `number` elements, not {}.", elem_ty.display()),
                            *span,
                        )
                        .with_explanation("A raw pointer names the element type it will read and write: `byte` or `number`."),
                    );
                }
                let s = self.check_expr(size, Some(&Type::Number));
                if !matches!(s.ty, Type::Number | Type::NumericLit | Type::Error) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0345",
                            format!("A raw allocation needs a number of bytes, but this is {}.", s.ty.display()),
                            *span,
                        )
                        .with_explanation("Write the size as a non-negative number of bytes."),
                    );
                }
                TypedExpr {
                    expr: Expr::Allocate { elem: elem.clone(), size: Box::new(s.expr), span: *span },
                    ty: if elem_ok { Type::RawPointer(Box::new(elem_ty)) } else { Type::Error },
                }
            }
            Expr::RawStore { value, pointer, span } => {
                self.require_unsafe(*span, "Raw memory stores");
                let p = self.check_expr(pointer, None);
                let elem = match &p.ty {
                    Type::RawPointer(t) => Some((**t).clone()),
                    Type::Error => None,
                    other => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("`store … at` needs a raw pointer, but this is {}.", other.display()),
                                *span,
                            )
                            .with_explanation("Make the pointer with `allocate N bytes` or `a raw pointer to T with size N`."),
                        );
                        None
                    }
                };
                if let Some(el) = &elem {
                    if !matches!(el, Type::Byte | Type::Number | Type::Error) {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("A raw pointer can only point at `byte` or `number` elements, not {}.", el.display()),
                                *span,
                            )
                            .with_explanation("Raw memory stores write a byte or a number."),
                        );
                    }
                }
                let expected = if matches!(elem, Some(Type::Number)) { Some(Type::Number) } else { None };
                let v = self.check_expr(value, expected.as_ref());
                if let Some(el) = &elem {
                    let ok = match el {
                        Type::Byte | Type::Number => matches!(v.ty, Type::Number | Type::NumericLit | Type::Error),
                        _ => true,
                    };
                    if !ok {
                        self.diags.push(
                            Diagnostic::error(
                                "E0345",
                                format!("A raw store needs a number, but this is {}.", v.ty.display()),
                                *span,
                            )
                            .with_explanation("Raw memory holds bytes (0 to 255) or numbers."),
                        );
                    }
                }
                TypedExpr {
                    expr: Expr::RawStore { value: Box::new(v.expr), pointer: Box::new(p.expr), span: *span },
                    ty: Type::NothingLit,
                }
            }
            Expr::ReinterpretPointer { value, to, span } => {
                self.require_unsafe(*span, "`reinterpret`");
                let v = self.check_expr(value, None);
                let to_ty = Type::from(to.as_ref());
                if !matches!(v.ty, Type::RawPointer(_) | Type::Error) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0345",
                            format!("`reinterpret` needs a raw pointer, but this is {}.", v.ty.display()),
                            *span,
                        )
                        .with_explanation("Reinterpret changes the element type of a raw pointer; it does not turn an ordinary value into a pointer."),
                    );
                }
                if !matches!(to_ty, Type::RawPointer(_) | Type::Error) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0345",
                            format!("`reinterpret … as` needs a raw pointer type, but this is {}.", to_ty.display()),
                            *span,
                        )
                        .with_explanation("Write the target as `a raw pointer to number` or `a raw pointer to byte`."),
                    );
                }
                TypedExpr {
                    expr: Expr::ReinterpretPointer { value: Box::new(v.expr), to: to.clone(), span: *span },
                    ty: to_ty,
                }
            }
            Expr::Call(call) => self.check_call(call, expected),
        }
    }

    /// Raw memory ops need unsafe or owning (18.3).
    fn require_raw_or_owning(&mut self, span: Span, what: &str) {
        if self.in_unsafe == 0 && self.in_owning == 0 {
            self.diags.push(
                Diagnostic::error(
                    "E0430",
                    format!("{what} is only allowed inside an `unsafe because …` or `within owning` region."),
                    span,
                )
                .with_explanation("Raw memory bypasses the safe language's bounds and lifetime checks, so the operation must sit in a region that declares why it is needed.")
                .with_fix("unsafe because manipulating raw memory")
                .with_fix_why("the `unsafe because …` region is the accountability boundary for raw memory (18.1)."),
            );
        }
    }

    /// Atomics and raw pointer derefs need unsafe (14.5/18.1).
    fn require_unsafe(&mut self, span: Span, what: &str) {
        if self.in_unsafe == 0 {
            self.diags.push(
                Diagnostic::error(
                    "E0431",
                    format!("{what} are only allowed inside an `unsafe because …` region."),
                    span,
                )
                .with_explanation("Atomics and raw memory access bypass the safe language's guarantees, so they must sit in an `unsafe` region with a written reason.")
                .with_fix("unsafe because this code needs expert control")
                .with_fix_why("the `unsafe because …` region is the accountability boundary for expert operations (18.1)."),
            );
        }
    }

    /// C structure operations need unsafe or owning (17.3).
    fn check_c_struct_access(&mut self, type_name: &str, span: Span, action: &str) {
        let is_c = self.structs.get(type_name).map_or(false, |s| s.c_layout.is_some());
        if is_c && self.in_unsafe == 0 && self.in_owning == 0 {
            self.diags.push(
                Diagnostic::error(
                    "E0432",
                    format!(
                        "{action} `{type_name}` is a C structure operation, so it is only allowed inside `unsafe because …` or `within owning`."
                    ),
                    span,
                )
                .with_explanation("A C structure has a fixed byte layout and fixed-width fields. Constructing or touching it is an expert operation: mark the region with `unsafe because …`, or run it inside `within owning`.")
                .with_fix("unsafe because this code sets a C structure's layout")
                .with_fix_why("the `unsafe because …` region is the accountability boundary for expert operations (18.1)."),
            );
        }
    }

    /// Variant construction: name must be a variant of one kind (7.12).
    fn check_variant_lit(&mut self, name: &Name, fields: &[(Name, Expr)], span: Span) -> TypedExpr {
        let vname = name.display();
        let owner: Option<(String, Vec<(String, Type)>)> =
            self.kinds.iter().find_map(|(kname, k)| {
                k.variants
                    .iter()
                    .find(|(n, _, _)| n == &vname)
                    .map(|(_, fs, _)| {
                        (
                            kname.clone(),
                            fs.iter().map(|(n, t, _)| (n.clone(), t.clone())).collect(),
                        )
                    })
            });
        let Some((kname, def_fields)) = owner else {
            self.diags.push(
                Diagnostic::error(
                    "E0367",
                    format!("There is no variant called `{vname}`."),
                    name.span,
                )
                .with_explanation("A variant is built with its kind's variants: `kind shape ⏎ is a circle with radius of type number` makes `a circle with radius 5` legal."),
            );
            return TypedExpr {
                expr: Expr::Name {
                    name: name.clone(),
                    span,
                },
                ty: Type::Error,
            };
        };
        let mut out_fields: Vec<(Name, Expr)> = Vec::new();
        for (fname, fexpr) in fields {
            let fs = fname.display();
            let ft = self.check_expr(
                fexpr,
                def_fields.iter().find(|(n, _)| n == &fs).map(|(_, t)| t),
            );
            match def_fields.iter().find(|(n, _)| n == &fs) {
                Some((_, fty)) => {
                    let holder = TypedExpr {
                        expr: fexpr.clone(),
                        ty: ft.ty.clone(),
                    };
                    self.require_assignable(fty, &holder, &format!("the {vname}'s `{fs}` field"));
                    out_fields.push((fname.clone(), ft.expr));
                }
                None => {
                    let field_list = def_fields
                        .iter()
                        .map(|(n, _)| n.clone())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.diags.push(
                        Diagnostic::error(
                            "E0364",
                            format!("`{vname}` has no field called `{fs}`."),
                            fname.span,
                        )
                        .with_note(format!("its fields are: {field_list}")),
                    );
                    out_fields.push((fname.clone(), ft.expr));
                }
            }
        }
        for (fname, fty) in &def_fields {
            if !out_fields.iter().any(|(n, _)| &n.display() == fname) {
                self.diags.push(
                    Diagnostic::error(
                        "E0368",
                        format!(
                            "A `{vname}` needs its `{fname}` field: `a {vname} with {fname} …`."
                        ),
                        span,
                    )
                    .with_note(format!("the field is {}", fty.display())),
                );
            }
        }
        let rebuilt = Expr::VariantLit {
            name: name.clone(),
            fields: out_fields,
            span,
        };
        TypedExpr {
            expr: rebuilt,
            ty: Type::Kind(kname),
        }
    }

    /// Check a desugared lambda with the use site's expected function type (11.1).
    fn check_lambda_expected_lambda(&mut self, lam: &Expr, expected: Option<&Type>) -> TypedExpr {
        match lam {
            Expr::Lambda { params, body, span } => {
                self.check_lambda_expected(params, body, expected, *span)
            }
            other => self.check_expr(other, expected),
        }
    }

    /// Lambda whose parameter types come from the expected function type (11.2).
    fn check_lambda_expected(
        &mut self,
        params: &[Name],
        body: &ast::LambdaBody,
        expected: Option<&Type>,
        span: Span,
    ) -> TypedExpr {
        self.push_scope();
        let mut param_tys: Vec<Type> = Vec::new();
        let expected_params: &[Type] = match expected {
            Some(Type::Function(ps, _)) => ps,
            _ => &[],
        };
        for (i, p) in params.iter().enumerate() {
            let pname = p.display();
            // lambda params have no annotations; types come from the use site (11.1)
            let ty = expected_params.get(i).cloned().unwrap_or(Type::Error);
            self.declare(&pname, ty.clone(), false, p.span);
            param_tys.push(ty);
        }
        let (ret, checked_body) = match body {
            ast::LambdaBody::Block(block) => {
                // block lambda saves/restores the enclosing body context (11.1)
                let saved_body = self.current_body;
                let saved_returns = self.current_returns.clone();
                self.current_body = Body::Function;
                self.current_returns = None;
                let stmts = self.check_block_stmts(block);
                self.current_body = saved_body;
                self.current_returns = saved_returns;
                let mut ret = Type::Error;
                for s in &stmts {
                    if let CheckedStmtKind::GiveBack { value } = &s.kind {
                        ret = value.ty.clone();
                        break;
                    }
                }
                // store checked statements for HIR (11.1)
                self.lambda_bodies.insert(span, stmts.clone());
                (
                    ret,
                    ast::LambdaBody::Block(ast::Block {
                        stmts: vec![],
                        span: block.span,
                    }),
                )
            }
            ast::LambdaBody::Inline(expr) => {
                let inner_expected = expected
                    .and_then(|t| match t {
                        Type::Function(_, r) => Some((**r).clone()),
                        _ => None,
                    })
                    .map(|r| Box::new(r));
                let t = self.check_expr(expr, inner_expected.as_deref());
                (t.ty.clone(), ast::LambdaBody::Inline(Box::new(t.expr)))
            }
        };
        self.pop_scope();
        let rebuilt = Expr::Lambda {
            params: params.to_vec(),
            body: checked_body,
            span,
        };
        TypedExpr {
            expr: rebuilt,
            ty: Type::Function(param_tys, Box::new(ret)),
        }
    }

    fn check_struct_lit(
        &mut self,
        name: &Name,
        fields: &[(Name, Expr)],
        span: Span,
        outer: &Expr,
    ) -> TypedExpr {
        let sname = name.display();
        let def = self.structs.get(&sname).cloned();
        match def {
            None => {
                self.diags.push(
                    Diagnostic::error(
                        "E0347",
                        format!("There is no structure called `{sname}`."),
                        name.span,
                    )
                    .with_explanation(
                        "A construction builds either a structure (`structure player …`) or a kind's variant (`kind shape … is a circle with radius …`).",
                    )
                    .with_note(format!(
                        "if `{sname}` is a variant, its `kind` must be declared first",
                    )),
                );
                TypedExpr {
                    expr: Expr::Name {
                        name: name.clone(),
                        span,
                    },
                    ty: Type::Error,
                }
            }
            Some(def) => {
                if def.c_layout.is_some() {
                    self.check_c_struct_access(&sname, span, "Constructing");
                }
                let mut given: Vec<(String, Type)> = Vec::new();
                let mut out_fields: Vec<(Name, Expr)> = Vec::new();
                for (fname, fexpr) in fields {
                    let ft = self.check_expr(fexpr, None);
                    let fname_s = fname.display();
                    match def.fields.iter().find(|(n, _, _)| n == &fname_s) {
                        Some((_, fty, _)) => {
                            if let Some(layout) = &def.c_layout {
                                if let Some(fl) = layout.fields.iter().find(|fl| fl.name == fname_s) {
                                    if let Some(v) = int_literal_value(fexpr) {
                                        let bad = match fl.kind {
                                            CFieldKind::Unsigned(bits) => {
                                                let max = (1i128 << bits) - 1;
                                                if v < 0 || v > max {
                                                    Some(format!("0 to {max}"))
                                                } else {
                                                    None
                                                }
                                            }
                                            CFieldKind::Signed(bits) => {
                                                let min = -(1i128 << (bits - 1));
                                                let max = (1i128 << (bits - 1)) - 1;
                                                if v < min || v > max {
                                                    Some(format!("{min} to {max}"))
                                                } else {
                                                    None
                                                }
                                            }
                                            CFieldKind::Decimal(_) => None,
                                        };
                                        if let Some(range) = bad {
                                            self.diags.push(
                                                Diagnostic::error(
                                                    "E0434",
                                                    format!(
                                                        "{v} does not fit in the `{fname_s}` field of `{sname}` ({}, range {range}).",
                                                        match fl.kind {
                                                            CFieldKind::Unsigned(b) => format!("unsigned {b} bit number"),
                                                            CFieldKind::Signed(b) => format!("signed {b} bit number"),
                                                            CFieldKind::Decimal(b) => format!("{b} bit decimal"),
                                                        }
                                                    ),
                                                    expr_span(fexpr),
                                                )
                                                .with_explanation("A fixed-width integer holds only the values its bits can represent, so an out-of-range literal is rejected when the structure is constructed."),
                                            );
                                        }
                                    }
                                }
                            }
                            let ft2 = TypedExpr {
                                expr: fexpr.clone(),
                                ty: ft.ty.clone(),
                            };
                            self.require_assignable(
                                fty,
                                &ft2,
                                &format!("the {sname}'s `{fname_s}` field"),
                            );
                            out_fields.push((fname.clone(), ft2.expr));
                        }
                        None => {
                            let fields_list = def
                                .fields
                                .iter()
                                .map(|(n, _, _)| n.clone())
                                .collect::<Vec<_>>()
                                .join(", ");
                            self.diags.push(
                                Diagnostic::error(
                                    "E0348",
                                    format!("`{sname}` has no field called `{fname_s}`."),
                                    fname.span,
                                )
                                .with_note(format!("its fields are: {fields_list}")),
                            );
                        }
                    }
                    given.push((fname_s, ft.ty));
                }
                for (n, _, _) in &def.fields {
                    let count = given.iter().filter(|(g, _)| g == n).count();
                    if count == 0 {
                        self.diags.push(
                            Diagnostic::error(
                                "E0349",
                                format!("This {sname} is missing its `{n}` field."),
                                span,
                            )
                            .with_fix(format!("a {sname} with {n} …"))
                            .with_fix_why(
                                "every field needs a value before anything can read the object — naming the missing field in the construction is what gives it that value",
                            )
                        );
                    } else if count > 1 {
                        self.diags.push(
                            Diagnostic::error(
                                "E0350",
                                format!("This {sname} gives `{n}` twice."),
                                span,
                            )
                            .with_explanation(
                                "A construction sets each field once — a field needs one value.",
                            ),
                        );
                    }
                }
                TypedExpr {
                    expr: outer.clone(),
                    ty: Type::Struct(sname),
                }
            }
        }
    }

    /// Class construction: enforce all fields initialized once (10.3).
    fn check_class_construction(
        &mut self,
        name: &Name,
        fields: &[(Name, Expr)],
        span: Span,
    ) -> TypedExpr {
        let cname = name.display();
        let def = self.classes.get(&cname).cloned();
        let Some(def) = def else {
            self.diags.push(self.unknown_name(&cname, name.span));
            return TypedExpr {
                expr: Expr::Name {
                    name: name.clone(),
                    span,
                },
                ty: Type::Error,
            };
        };
        // with construction clauses, fields belong to the clause body (10.3)
        let has_ctors = self.ctor_clauses.iter().any(|(c, _, _)| c == &cname);
        let mut given: Vec<(String, Type)> = Vec::new();
        // every declared field gets a slot in declaration order; missing ones hold nothing
        let mut out_fields: Vec<(Name, Expr)> = def
            .fields
            .iter()
            .map(|(n, _, sp)| {
                (
                    Name {
                        words: vec![n.clone()],
                        span: *sp,
                    },
                    Expr::Nothing { span: *sp },
                )
            })
            .collect();
        for (fname, fexpr) in fields {
            let ft = self.check_expr(fexpr, None);
            let fname_s = fname.display();
            match def.fields.iter().position(|(n, _, _)| n == &fname_s) {
                Some(ix) => {
                    let fty = def.fields[ix].1.clone();
                    let ft2 = TypedExpr {
                        expr: fexpr.clone(),
                        ty: ft.ty.clone(),
                    };
                    self.require_assignable(
                        &fty,
                        &ft2,
                        &format!("the {cname}'s `{fname_s}` field"),
                    );
                    out_fields[ix] = (fname.clone(), ft2.expr);
                }
                None => {
                    let fields_list = self.user_type_fields(&cname);
                    let mut d = Diagnostic::error(
                        "E0348",
                        format!("`{cname}` has no field called `{fname_s}`."),
                        fname.span,
                    )
                    .with_note(format!("its fields are: {fields_list}"));
                    if let Some(best) = self.field_did_you_mean(&fname_s, &cname) {
                        d = d.with_fix(format!("did you mean `{best}`?"))
                            .with_fix_why(format!(
                                "`{best}` is `{cname}`'s field closest in shape to `{fname_s}` — the constructor then names a field the type owns"
                            ));
                    }
                    self.diags.push(d);
                }
            }
            given.push((fname_s, ft.ty));
        }
        if !has_ctors {
            for (n, _, _) in &def.fields {
                let count = given.iter().filter(|(g, _)| g == n).count();
                if count == 0 {
                    self.diags.push(
                        Diagnostic::error(
                            "E0349",
                            format!("This {cname} is missing its `{n}` field."),
                            span,
                        )
                        .with_fix(format!("a new {cname} with {n} …")),
                    );
                } else if count > 1 {
                    self.diags.push(
                        Diagnostic::error(
                            "E0350",
                            format!("This {cname} gives `{n}` twice."),
                            span,
                        )
                        .with_explanation(
                            "A construction sets each field once — a field needs one value.",
                        ),
                    );
                }
            }
        }
        TypedExpr {
            expr: Expr::NewObject {
                name: name.clone(),
                fields: out_fields,
                span,
            },
            ty: Type::Struct(cname),
        }
    }

    /// Dispatch `a new C with …` to the name-matched construction clause (10.3).
    fn dispatch_construction(
        &mut self,
        name: &Name,
        fields: &[(Name, Expr)],
        span: Span,
    ) -> TypedExpr {
        // depth guard stops the synthesized receiver from dispatching again
        if fields.is_empty() && self.construction_depth > 0 {
            return self.check_class_construction(name, fields, span);
        }
        self.construction_depth += 1;
        let out = self.dispatch_construction_inner(name, fields, span);
        self.construction_depth -= 1;
        out
    }

    fn dispatch_construction_inner(
        &mut self,
        name: &Name,
        fields: &[(Name, Expr)],
        span: Span,
    ) -> TypedExpr {
        let cname = name.display();
        let clauses: Vec<(String, Vec<String>)> = self
            .ctor_clauses
            .iter()
            .filter(|(c, _, _)| c == &cname)
            .map(|(_, fname, pnames)| (fname.clone(), pnames.clone()))
            .collect();
        let labels: Vec<String> = fields.iter().map(|(n, _)| n.display()).collect();
        let want: Vec<&String> = labels.iter().collect();
        let matched = clauses.iter().find(|(_, pnames)| {
            pnames.len() == want.len() && pnames.iter().all(|p| want.contains(&p))
        });
        let Some((fname, pnames)) = matched else {
            let listing = clauses
                .iter()
                .map(|(_, pn)| format!("`construction {} with {}`", cname, pn.join(" and ")))
                .collect::<Vec<_>>()
                .join("  or  ");
            self.diags.push(
                Diagnostic::error(
                    "E0375",
                    if clauses.is_empty() {
                        format!("`{cname}` has no construction clause.")
                    } else {
                        format!("No construction of `{cname}` takes these names.")
                    },
                    span,
                )
                .with_note(if listing.is_empty() {
                    format!("its fields are: {}", self.user_type_fields(&cname))
                } else {
                    format!("its constructions are: {listing}")
                })
                .with_explanation(
                    "A `construction` clause is found by the names after `with` — they must match the clause's `takes` names exactly.",
                ),
            );
            for (_, fexpr) in fields {
                self.check_expr(fexpr, None);
            }
            return TypedExpr {
                expr: Expr::NewObject {
                    name: name.clone(),
                    fields: Vec::new(),
                    span,
                },
                ty: Type::Error,
            };
        };
        // receiver first, then labeled values in clause parameter order
        let mut and_args: Vec<ast::Arg> = Vec::new();
        for p in pnames {
            if let Some((_, fexpr)) = fields.iter().find(|(n, _)| &n.display() == p) {
                and_args.push(ast::Arg {
                    expr: Box::new(fexpr.clone()),
                    span,
                });
            }
        }
        let rebuilt = ast::CallExpr {
            callee: Name {
                words: vec![fname.clone()],
                span: name.span,
            },
            first: Some(Box::new(ast::Arg {
                expr: Box::new(Expr::NewObject {
                    name: name.clone(),
                    fields: Vec::new(),
                    span,
                }),
                span,
            })),
            preps: Vec::new(),
            and_args,
            with_args: Vec::new(),
            using_arg: None,
            where_expr: None,
            span,
        };
        let out = self.check_call(&rebuilt, None);
        // site type is the named class, not the declaring class (10.5)
        TypedExpr {
            expr: out.expr,
            ty: Type::Struct(cname),
        }
    }

    fn check_name_expr(&mut self, name: &Name, span: Span, _expected: Option<&Type>) -> TypedExpr {
        let full = name.display();
        if let Some(b) = self.lookup(&full) {
            // moved bindings cannot be used again; flow-insensitive for now (9.6)
            if b.moved {
                self.diags.push(self.moved_diagnostic(&full, span));
            }
            self.node_types.insert(span, b.ty.clone());
            self.resolved_uses.insert(span, b.span);
            return TypedExpr {
                expr: Expr::Name {
                    name: name.clone(),
                    span,
                },
                ty: b.ty,
            };
        }
        // method call: tail word names the receiver (10.2), e.g. `bump c`
        if name.words.len() >= 2 && !self.functions.contains_key(&full) {
            for split in (1..name.words.len()).rev() {
                let head = name.words[..split].join(" ");
                let recv_ty = self.lookup(&name.words[split..].join(" ")).map(|b| b.ty);
                let recv_class = match &recv_ty {
                    Some(Type::Struct(s)) if self.classes.contains_key(s) => Some(s.clone()),
                    _ => None,
                };
                let Some(cname) = recv_class else { continue };
                let Some(method) = self.resolve_inherited_method(&cname, &head) else {
                    continue;
                };
                let tail_span = self.tail_words_span(span, &name.words, split);
                let arg = Expr::Name {
                    name: Name {
                        words: name.words[split..].to_vec(),
                        span: tail_span,
                    },
                    span: tail_span,
                };
                let call = CallExpr {
                    callee: Name {
                        words: vec![method],
                        span,
                    },
                    first: Some(Box::new(ast::Arg {
                        expr: Box::new(arg),
                        span: tail_span,
                    })),
                    preps: Vec::new(),
                    and_args: Vec::new(),
                    with_args: Vec::new(),
                    using_arg: None,
                    where_expr: None,
                    span,
                };
                return self.check_call(&call, None);
            }
        }
        // bare name: zero-arg function auto-calls; function with params is a function value (11.1)
        if self.functions.contains_key(&full) {
            let sig = self.functions.get(&full).cloned();
            let takes_params = matches!(sig.as_ref().map(|s| s.params.len()), Some(n) if n > 0);
            if takes_params {
                let (params, ret) = match sig {
                    Some(s) => (s.params, s.ret),
                    None => (Vec::new(), Type::Error),
                };
                let fty = Type::Function(params, Box::new(ret));
                self.node_types.insert(span, fty.clone());
                if let Some(decl) = self.function_spans.get(&full) {
                    self.resolved_uses.insert(span, *decl);
                }
                return TypedExpr {
                    expr: Expr::Name {
                        name: name.clone(),
                        span,
                    },
                    ty: fty,
                };
            }
            let call = CallExpr {
                callee: Name {
                    words: vec![full.clone()],
                    span,
                },
                first: None,
                preps: Vec::new(),
                and_args: Vec::new(),
                with_args: Vec::new(),
                using_arg: None,
                where_expr: None,
                span,
            };
            let rebuilt = Expr::Call(Box::new(call));
            let ty = match &rebuilt {
                Expr::Call(c) => self.check_call(c, None).ty,
                _ => unreachable!(),
            };
            return TypedExpr { expr: rebuilt, ty };
        }
        // greedy split: longest callable prefix is the callee, rest is first argument (7.0.3)
        for split in (1..name.words.len()).rev() {
            let head = name.words[..split].join(" ");
            if self.functions.contains_key(&head) {
                // tail words get their own sub-span so HIR type keys stay unique
                let tail_span = self.tail_words_span(span, &name.words, split);
                // record the callee head sub-span for goto-def/rename
                let head_span = self.head_words_span(span, &name.words, split);
                if let Some(decl) = self.function_spans.get(&head) {
                    self.resolved_uses.insert(head_span, *decl);
                }
                let arg = Expr::Name {
                    name: Name {
                        words: name.words[split..].to_vec(),
                        span: tail_span,
                    },
                    span: tail_span,
                };
                let call = CallExpr {
                    callee: Name {
                        words: vec![head],
                        span,
                    },
                    first: Some(Box::new(ast::Arg {
                        expr: Box::new(arg),
                        span: tail_span,
                    })),
                    preps: Vec::new(),
                    and_args: Vec::new(),
                    with_args: Vec::new(),
                    using_arg: None,
                    where_expr: None,
                    span,
                };
                // check through check_call so nested argument splits resolve
                return self.check_call(&call, None);
            }
        }
        // if the head is a method, the receiver words are likely the problem
        if name.words.len() >= 2 {
            let owner = self.method_owner_of_head(&name.words[0]);
            if let Some(cname) = owner {
                self.diags.push(
                    Diagnostic::error(
                        "E0374",
                        format!(
                            "`{}` is a method of class `{cname}` — it needs a {cname} as its receiver, but `{}` is not one.",
                            name.words[0],
                            name.words[1..].join(" ")
                        ),
                        span,
                    )
                    .with_explanation("A method call passes its object first: the words after the method's name must name a made object of the method's class."),
                );
                return TypedExpr {
                    expr: Expr::Name {
                        name: name.clone(),
                        span,
                    },
                    ty: Type::Error,
                };
            }
        }
        // bare field name inside a method body reads the receiver's field (10.2)
        if name.words.len() == 1 {
            if let Some(cname) = &self.current_method_class {
                let is_field = self
                    .classes
                    .get(cname)
                    .map_or(false, |c| c.fields.iter().any(|(n, _, _)| n == &full));
                if is_field {
                    let recv = Expr::Name {
                        name: Name {
                            words: vec!["myself".to_string()],
                            span,
                        },
                        span,
                    };
                    let call = CallExpr {
                        callee: Name {
                            words: vec![full.clone()],
                            span,
                        },
                        first: None,
                        preps: vec![(
                            Prep::Of,
                            ast::Arg {
                                expr: Box::new(recv),
                                span,
                            },
                        )],
                        and_args: Vec::new(),
                        with_args: Vec::new(),
                        using_arg: None,
                        where_expr: None,
                        span,
                    };
                    self.read_spans.insert(call.span);
                    return self.check_call(&call, None);
                }
            }
        }
        let d = self.unknown_name(&full, span);
        self.diags.push(d);
        TypedExpr {
            expr: Expr::Name {
                name: name.clone(),
                span,
            },
            ty: Type::Error,
        }
    }

    fn method_owner_of_head(&self, word: &str) -> Option<String> {
        if !word
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase())
            .unwrap_or(false)
        {
            return None;
        }
        for cname in self.classes.keys() {
            if self.resolve_inherited_method(cname, word).is_some() {
                return Some(cname.clone());
            }
        }
        None
    }

    fn check_call(&mut self, call: &ast::CallExpr, expected: Option<&Type>) -> TypedExpr {
        // greedy callee resolution: whole run first, then longest function prefix (7.0.3)
        let call = self.rejoin_split_builtin(call);
        let resolved = self.resolve_callee(&call);
        // thread the method check through with receiver type known, then guard against re-entry
        let callee = resolved.callee.display();
        if method_callee_class(self, &callee).is_some() {
            // inherited method copy-redirect; `myself` in an override hops to the base method (10.5)
            let resolved = if let Some(cname) = method_callee_class(self, &callee) {
                let mname = callee[format!("method {cname} ").len()..].to_string();
                let eff_class = if resolved
                    .first
                    .as_ref()
                    .map_or(false, |a| matches!(a.expr.as_ref(), ast::Expr::Name { name, .. } if name.display() == "myself"))
                {
                    self.current_method_class.clone().unwrap_or_else(|| cname.clone())
                } else {
                    cname.clone()
                };
                let mut owner = self
                    .resolve_inherited_method(&eff_class, &mname)
                    .unwrap_or_else(|| callee.clone());
                if owner == callee {
                    if let Some(checking) = &self.current_checked_name {
                        if *checking == callee {
                            if let Some((base, _)) = self.class_base.get(&eff_class).cloned() {
                                owner = self
                                    .resolve_inherited_method(&base, &mname)
                                    .unwrap_or(format!("method {base} {mname}"));
                            }
                        }
                    }
                }
                if owner != callee {
                    let mut out = resolved.clone();
                    out.callee = ast::Name {
                        words: vec![owner],
                        span: resolved.callee.span,
                    };
                    out
                } else {
                    resolved
                }
            } else {
                resolved
            };
            // receiver checks against the method's leading parameter type (R-2)
            let receiver_ty = self
                .functions
                .get(&callee)
                .and_then(|s| s.params.first())
                .cloned();
            let mut checked_args: Vec<TypedExpr> = Vec::new();
            if let Some(f) = &resolved.first {
                checked_args.push(self.check_expr(&f.expr, receiver_ty.as_ref()));
            }
            for (_, a) in &resolved.preps {
                checked_args.push(self.check_expr(&a.expr, None));
            }
            for a in &resolved.and_args {
                checked_args.push(self.check_expr(&a.expr, None));
            }
            for (_, a) in &resolved.with_args {
                checked_args.push(self.check_expr(&a.expr, None));
            }
            return self.check_resolved_call(&resolved, expected, checked_args);
        }
        self.check_resolved_call(&resolved, expected, Vec::new())
    }

    /// Rejoin `json text from data` when the type keyword split the callee (7.0.3).
    fn rejoin_split_builtin(&self, call: &ast::CallExpr) -> ast::CallExpr {
        let Some(first) = &call.first else {
            return call.clone();
        };
        let Expr::Call(inner) = first.expr.as_ref() else {
            return call.clone();
        };
        if !inner.first.is_none()
            || !inner.and_args.is_empty()
            || !inner.with_args.is_empty()
            || inner.using_arg.is_some()
            || inner.where_expr.is_some()
            || inner.preps.len() != 1
            || inner.callee.words.len() != 1
            || call.callee.words.len() != 1
        {
            return call.clone();
        }
        let joined = format!("{} {}", call.callee.display(), inner.callee.display());
        if !self.functions.contains_key(&joined) {
            return call.clone();
        }
        let mut out = call.clone();
        out.callee = Name {
            words: vec![joined],
            span: call.callee.span.to(inner.callee.span),
        };
        out.first = inner.first.clone();
        out.preps = inner.preps.clone();
        out.span = call.span;
        out
    }

    /// Sub-span of `span` covering the head words `words[..split]` (the callee).
    fn head_words_span(&self, span: Span, words: &[String], split: usize) -> Span {
        let Some(text) = self.src.get(span.start..span.end) else {
            return span;
        };
        let bytes = text.as_bytes();
        let mut i = 0usize;
        for word in &words[..split] {
            while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            if text[i..].starts_with(word.as_str()) {
                i += word.len();
            } else {
                return span;
            }
        }
        Span {
            start: span.start,
            end: span.start + i,
        }
    }

    fn tail_words_span(&self, span: Span, words: &[String], split: usize) -> Span {
        let Some(text) = self.src.get(span.start..span.end) else {
            return span;
        };
        let bytes = text.as_bytes();
        let mut i = 0usize;
        for word in &words[..split] {
            while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            if text[i..].starts_with(word.as_str()) {
                i += word.len();
            } else {
                return span;
            }
        }
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        Span {
            start: span.start + i,
            end: span.end,
        }
    }

    fn resolve_callee(&self, call: &ast::CallExpr) -> ast::CallExpr {
        let words = &call.callee.words;
        // whole run wins before any split (7.0.3)
        if words.len() > 1 && self.functions.contains_key(&call.callee.display()) {
            return call.clone();
        }
        if words.len() > 1 {
            for split in (1..words.len()).rev() {
                let head = words[..split].join(" ");
                if self.functions.contains_key(&head) {
                    // tail gets its own span; using/where suffixes belong to the outer call (R-3)
                    let tail_span = self.tail_words_span(call.callee.span, words, split);
                    let tail_name = Name {
                        words: words[split..].to_vec(),
                        span: tail_span,
                    };
                    let tail_arg = if call.first.is_none() && call.preps.is_empty() {
                        // tail with no args is a name read; tail with own args stays a call (S-14)
                        Expr::Name {
                            name: tail_name.clone(),
                            span: tail_span,
                        }
                    } else {
                        // tail keeps its first/prep args; and/with stay on the outer call (G-22)
                        Expr::Call(Box::new(ast::CallExpr {
                            callee: tail_name.clone(),
                            first: call.first.clone(),
                            preps: call.preps.clone(),
                            and_args: Vec::new(),
                            with_args: Vec::new(),
                            using_arg: None,
                            where_expr: None,
                            span: tail_span,
                        }))
                    };
                    // move and/with args to the tail call when the tail's arity takes them
                    let tail_str = tail_name.display();
                    let tail_is_fn = self.functions.contains_key(&tail_str);
                    // plain-name tail: preps are the head's extra arguments, not reads (G-25)
                    if !tail_is_fn && !call.preps.is_empty() {
                        if let Some(hsig) = self.functions.get(&head) {
                            let positional = 1 + call.preps.len();
                            let extra = call.and_args.len() + call.with_args.len();
                            if hsig.params.len() == positional
                                && extra == 0
                                && call.using_arg.is_none()
                                && call.where_expr.is_none()
                            {
                                let mut args: Vec<ast::Arg> = Vec::new();
                                if let Some(f) = &call.first {
                                    args.push((**f).clone());
                                }
                                args.push(ast::Arg {
                                    expr: Box::new(Expr::Name {
                                        name: tail_name.clone(),
                                        span: tail_span,
                                    }),
                                    span: tail_span,
                                });
                                for (_, a) in &call.preps {
                                    args.push(a.clone());
                                }
                                let mut first = None;
                                let mut and_args = Vec::new();
                                if args.len() > 1 {
                                    first = Some(Box::new(args.remove(0)));
                                    and_args = args.drain(..).collect();
                                }
                                return ast::CallExpr {
                                    callee: Name {
                                        words: vec![head],
                                        span: call.callee.span,
                                    },
                                    first,
                                    preps: Vec::new(),
                                    and_args,
                                    with_args: Vec::new(),
                                    using_arg: None,
                                    where_expr: None,
                                    span: call.span,
                                };
                            }
                        }
                    }
                    if let Some(tsig) = self.functions.get(&tail_str) {
                        let tail_fed = call.first.as_ref().map_or(0, |_| 1) + call.preps.len();
                        if tsig.params.len() > tail_fed
                            && tsig.params.len()
                                == tail_fed + call.and_args.len() + call.with_args.len()
                            && !(call.and_args.is_empty() && call.with_args.is_empty())
                        {
                            return ast::CallExpr {
                                callee: Name {
                                    words: vec![head],
                                    span: call.callee.span,
                                },
                                first: Some(Box::new(ast::Arg {
                                    expr: Box::new(Expr::Call(Box::new(ast::CallExpr {
                                        callee: tail_name.clone(),
                                        first: call.first.clone(),
                                        preps: call.preps.clone(),
                                        and_args: call.and_args.clone(),
                                        with_args: call.with_args.clone(),
                                        using_arg: None,
                                        where_expr: None,
                                        span: tail_span,
                                    }))),
                                    span: tail_span,
                                })),
                                preps: Vec::new(),
                                and_args: Vec::new(),
                                with_args: Vec::new(),
                                using_arg: call.using_arg.clone(),
                                where_expr: call.where_expr.clone(),
                                span: call.span,
                            };
                        }
                    }
                    return ast::CallExpr {
                        callee: Name {
                            words: vec![head],
                            span: call.callee.span,
                        },
                        first: Some(Box::new(ast::Arg {
                            expr: Box::new(tail_arg),
                            span: tail_span,
                        })),
                        preps: Vec::new(),
                        and_args: call.and_args.clone(),
                        with_args: call.with_args.clone(),
                        using_arg: call.using_arg.clone(),
                        where_expr: call.where_expr.clone(),
                        span: call.span,
                    };
                }
            }
        }
        call.clone()
    }

    /// Desugar `where <expr>` to `taking it giving back <expr>` (R-3, 7.9).
    fn desugar_where(&mut self, call: &ast::CallExpr) -> ast::CallExpr {
        let Some(where_expr) = &call.where_expr else {
            return call.clone();
        };
        let mut out = call.clone();
        // `it` is the implicit single parameter (11.1)
        let it = Name {
            words: vec!["it".to_string()],
            span: expr_span(where_expr),
        };
        out.using_arg = Some(Box::new(Expr::Lambda {
            params: vec![it],
            body: ast::LambdaBody::Inline(Box::new((**where_expr).clone())),
            span: expr_span(where_expr),
        }));
        out.where_expr = None;
        out
    }

    /// Desugar bare `using <expr>` to an inline lambda; bare names stay function values (11.2).
    fn desugar_using(&mut self, call: &ast::CallExpr) -> ast::CallExpr {
        let Some(lam) = &call.using_arg else {
            return call.clone();
        };
        let callee = call.callee.display();
        let is_combine = callee == "combine";
        let is_bare_it_expr = match &**lam {
            Expr::Lambda { .. } => false,
            Expr::Name { .. } => false,
            _ => true,
        };
        if !is_bare_it_expr {
            return call.clone();
        }
        let mut out = call.clone();
        let span = expr_span(lam);
        let mut params = vec![Name {
            words: vec!["it".to_string()],
            span,
        }];
        if is_combine {
            // combine's first `with` name becomes the leading lambda parameter (11.2)
            if let Some((acc, _)) = call.with_args.first() {
                params.insert(0, acc.clone());
            }
        }
        out.using_arg = Some(Box::new(Expr::Lambda {
            params,
            body: ast::LambdaBody::Inline(Box::new((**lam).clone())),
            span,
        }));
        out
    }

    fn check_resolved_call(
        &mut self,
        call: &ast::CallExpr,
        _expected: Option<&Type>,
        checked_pre: Vec<TypedExpr>,
    ) -> TypedExpr {
        // where/using desugar before arity checking (R-3); with-bound names are in scope (§7.15)
        let call = self.desugar_where(call);
        let call = self.desugar_using(&call);
        let mut extra_args: Vec<Expr> = Vec::new();
        let mut checked_extra: Vec<TypedExpr> = Vec::new();
        let mut with_scope: Vec<(String, Type)> = Vec::new();
        if !call.with_args.is_empty() {
            self.push_scope();
            for (wname, warg) in &call.with_args {
                let wt = self.check_expr(&warg.expr, None);
                self.declare(&wname.display(), wt.ty.clone(), false, wname.span);
                with_scope.push((wname.display(), wt.ty.clone()));
            }
        }
        if let Some(lam) = &call.using_arg {
            extra_args.push((**lam).clone());
        }
        let callee = call.callee.display();
        // free all at <name> names an arena, not a value argument (9.8)
        if callee == "free all" {
            self.callee_spans.insert(call.span, call.callee.span);
            let arg = call
                .first
                .as_ref()
                .map(|a| &*a.expr)
                .or_else(|| call.preps.first().map(|(_, a)| &*a.expr))
                .or_else(|| call.and_args.first().map(|a| &*a.expr));
            let name = match arg {
                Some(Expr::Name { name, .. }) => name.display(),
                _ => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0435",
                            "`free all at` needs the name of an enclosing arena.",
                            call.span,
                        )
                        .with_explanation("Write the arena's name after `at`: `free all at scratch`.")
                        .with_fix("free all at scratch"),
                    );
                    String::new()
                }
            };
            self.require_raw_or_owning(call.span, "Freeing an arena");
            match self.arena_stack.last() {
                None => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0435",
                            format!("`free all at {name}` has no enclosing arena — wrap it in `within arena {name}`."),
                            call.span,
                        )
                        .with_explanation("`free all at <name>` releases the allocations of the innermost `within arena <name>` region it sits in (9.8).")
                        .with_fix(format!("within arena {name}"))
                        .with_fix_why("the `within arena <name>` region is what owns the allocations being freed."),
                    );
                }
                Some(top) if *top != name => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0435",
                            format!("`free all at {name}` must name the innermost arena `{top}`."),
                            call.span,
                        )
                        .with_explanation("Only the innermost arena being executed can be freed: freeing an outer arena would dangle the inner one's allocations.")
                        .with_fix(format!("free all at {top}")),
                    );
                }
                _ => {}
            }
            if !with_scope.is_empty() {
                self.pop_scope();
            }
            return TypedExpr {
                expr: Expr::Call(Box::new(call.clone())),
                ty: Type::NothingLit,
            };
        }
        // LOM provenance: call events key on the callee span (26.5)
        self.callee_spans.insert(call.span, call.callee.span);
        let mut args: Vec<&Expr> = Vec::new();
        if let Some(first) = &call.first {
            args.push(&first.expr);
        }
        for (_, a) in &call.preps {
            args.push(&a.expr);
        }
        for a in &call.and_args {
            args.push(&a.expr);
        }
        for (_, a) in &call.with_args {
            args.push(&a.expr);
        }
        args.extend(extra_args.iter());
        let sig = self.functions.get(&callee).cloned();
        match sig {
            None => {
                // function-value binding: rewrite application to `call <callee> <args…>` (11.1)
                if matches!(
                    self.lookup(&callee),
                    Some(Binding {
                        ty: Type::Function(_, _),
                        ..
                    })
                ) {
                    let mut synthetic = CallExpr {
                        callee: Name {
                            words: vec!["call".into()],
                            span: call.callee.span,
                        },
                        first: Some(Box::new(ast::Arg {
                            expr: Box::new(ast::Expr::Name {
                                name: call.callee.clone(),
                                span: call.callee.span,
                            }),
                            span: call.callee.span,
                        })),
                        preps: Vec::new(),
                        and_args: Vec::new(),
                        with_args: Vec::new(),
                        using_arg: call.using_arg.clone(),
                        where_expr: call.where_expr.clone(),
                        span: call.span,
                    };
                    if let Some(f) = &call.first {
                        synthetic.and_args.push((**f).clone());
                    }
                    for (_, a) in &call.preps {
                        synthetic.and_args.push(a.clone());
                    }
                    synthetic.and_args.extend(call.and_args.iter().cloned());
                    let out = self.check_call(&synthetic, None);
                    if !with_scope.is_empty() {
                        self.pop_scope();
                    }
                    return out;
                }
                // method call with receiver in a suffix: `add 5 to c` (10.2)
                {
                    let mut suffixes: Vec<&ast::Arg> = Vec::new();
                    if let Some(f) = &call.first {
                        suffixes.push(f);
                    }
                    for (_, a) in &call.preps {
                        suffixes.push(a);
                    }
                    for a in &call.and_args {
                        suffixes.push(a);
                    }
                    let head = callee.clone();
                    for (i, sarg) in suffixes.iter().enumerate() {
                        // unwrap a receiver with `with` args and carry them to the method call
                        let (rname, inner_with): (&ast::Name, Vec<(ast::Name, ast::Arg)>) =
                            match sarg.expr.as_ref() {
                                ast::Expr::Name { name, .. } => (name, Vec::new()),
                                ast::Expr::Call(c)
                                    if c.callee.words.len() == 1
                                        && c.first.is_none()
                                        && c.preps.is_empty()
                                        && c.and_args.is_empty()
                                        && c.using_arg.is_none()
                                        && c.where_expr.is_none()
                                        && !c.with_args.is_empty() =>
                                {
                                    (&c.callee, c.with_args.clone())
                                }
                                _ => continue,
                            };
                        let Some(b) = self.lookup(&rname.display()) else {
                            continue;
                        };
                        // interface receiver dispatches through the 10.6 vtable when the method is a requirement (12.3)
                        if let Type::Iface(iname) = &b.ty {
                            let iname = iname.clone();
                            let reqs = self.interfaces.get(&iname).cloned().unwrap_or_default();
                            if !reqs.iter().any(|r| r == &head) {
                                let method_span = call.callee.span;
                                self.diags.push(
                                    Diagnostic::error(
                                        "E0384",
                                        format!(
                                            "`{head}` is not a method of `{iname}`, so it cannot be called on `{}`.",
                                            rname.display()
                                        ),
                                        method_span,
                                    )
                                    .with_explanation(format!(
                                        "`{}` is a `{}` value — the constraint promises only `{}`'s methods ({}). Any other call cannot be proven real on every value the function might receive.",
                                        rname.display(),
                                        Type::Iface(iname.clone()).display(),
                                        iname,
                                        if reqs.is_empty() {
                                            "it has no `can` lines".to_string()
                                        } else {
                                            reqs.join(", ")
                                        }
                                    ))
                                    .with_fix(if let Some(best) =
                                        did_you_mean(&head, &reqs).first().cloned()
                                    {
                                        format!(
                                            "did you mean `{best}`? — `{iname}` requires only: {} — or add `{head}` to `{iname}`'s `can` lines if every conforming class should have it",
                                            if reqs.is_empty() {
                                                "nothing".to_string()
                                            } else {
                                                reqs.join(", ")
                                            }
                                        )
                                    } else {
                                        format!(
                                            "call a method `{iname}` requires — or add `{head}` to `{iname}`'s `can` lines if every conforming class should have it"
                                        )
                                    })
                                    .with_fix_why(
                                        "the constraint guarantees exactly the interface's requirement methods — calling only those keeps the body true for every argument it will ever receive"
                                    ),
                                );
                                return TypedExpr {
                                    expr: self.rebuild_call(&call, Vec::new()),
                                    ty: Type::Error,
                                };
                            }
                            let mut rebuilt = ast::CallExpr {
                                callee: Name {
                                    words: vec![format!("iface {iname} {}", head)],
                                    span: call.callee.span,
                                },
                                first: Some(Box::new(ast::Arg {
                                    expr: Box::new(ast::Expr::Name {
                                        name: rname.clone(),
                                        span: rname.span,
                                    }),
                                    span: rname.span,
                                })),
                                preps: Vec::new(),
                                and_args: Vec::new(),
                                with_args: {
                                    let mut w = call.with_args.clone();
                                    w.extend(inner_with);
                                    w
                                },
                                using_arg: call.using_arg.clone(),
                                where_expr: call.where_expr.clone(),
                                span: call.span,
                            };
                            for (j, other) in suffixes.iter().enumerate() {
                                if j != i {
                                    rebuilt.and_args.push((*other).clone());
                                }
                            }
                            return self.check_call(&rebuilt, _expected);
                        }
                        let Type::Struct(s) = b.ty.clone() else {
                            continue;
                        };
                        if !self.classes.contains_key(&s) {
                            continue;
                        }
                        if suffixes.len() == 1 && self.struct_or_class_field(&s, &head).is_some() {
                            break;
                        }
                        let Some(method) = self.resolve_inherited_method(&s, &head) else {
                            continue;
                        };
                        let mut rebuilt = ast::CallExpr {
                            callee: Name {
                                words: vec![method],
                                span: call.callee.span,
                            },
                            first: Some(Box::new(ast::Arg {
                                expr: Box::new(ast::Expr::Name {
                                    name: rname.clone(),
                                    span: rname.span,
                                }),
                                span: rname.span,
                            })),
                            preps: Vec::new(),
                            and_args: Vec::new(),
                            with_args: {
                                let mut w = call.with_args.clone();
                                w.extend(inner_with);
                                w
                            },
                            using_arg: call.using_arg.clone(),
                            where_expr: call.where_expr.clone(),
                            span: call.span,
                        };
                        for (j, other) in suffixes.iter().enumerate() {
                            if j != i {
                                rebuilt.and_args.push((*other).clone());
                            }
                        }
                        return self.check_call(&rebuilt, _expected);
                    }
                }
                // flowing read: non-function callee with one prep arg (`name of p`, `things at 2`) (7.6/7.11)
                if call.first.is_none()
                    && call.and_args.is_empty()
                    && call.with_args.is_empty()
                    && call.preps.len() == 1
                {
                    let (prep, arg_expr, arg_span) = {
                        let (p, a) = &call.preps[0];
                        (*p, &a.expr, a.span)
                    };
                    match prep {
                        Prep::Of => {
                            let base = self.check_expr(arg_expr, None);
                            let rebuilt = self.rebuild_call(&call, vec![base.clone()]);
                            self.read_spans.insert(call.span);
                            let out = self.field_read(&callee, base, rebuilt, arg_span);
                            if !with_scope.is_empty() {
                                self.pop_scope();
                            }
                            return out;
                        }
                        Prep::At => {
                            let base = self.check_name_expr(&call.callee, call.callee.span, None);
                            let idx_expected = match &base.ty {
                                Type::List(_) => Some(Type::Number),
                                Type::Map(k, _) => Some((**k).clone()),
                                _ => None,
                            };
                            let index = self.check_expr(arg_expr, idx_expected.as_ref());
                            let rebuilt = self.rebuild_call(&call, vec![index.clone()]);
                            self.read_spans.insert(call.span);
                            let out = self.index_read(base, index, rebuilt, arg_span);
                            if !with_scope.is_empty() {
                                self.pop_scope();
                            }
                            return out;
                        }
                        _ => {}
                    }
                }
                if self.lookup(&callee).is_some() {
                    self.diags.push(
                        Diagnostic::error(
                            "E0351",
                            format!("`{callee}` is a value, not a function — it cannot take arguments."),
                            call.callee.span,
                        )
                        .with_explanation("Only functions take arguments — compute with the value instead (for example, `total plus 3`), or call a function that exists."),
                    );
                } else {
                    let d = self.unknown_name(&callee, call.callee.span);
                    self.diags.push(d);
                }
                for a in &args {
                    self.check_expr(a, None);
                }
                let out = TypedExpr {
                    expr: self.rebuild_call(&call, Vec::new()),
                    ty: Type::Error,
                };
                if !with_scope.is_empty() {
                    self.pop_scope();
                }
                return out;
            }
            Some(sig) => {
                let n_pre = args.len() - extra_args.len();
                let mut checked: Vec<TypedExpr> =
                    if checked_pre.len() == n_pre && !checked_pre.is_empty() {
                        checked_pre
                    } else {
                        args.iter()
                            .take(n_pre)
                            .map(|a| self.check_expr(a, None))
                            .collect()
                    };
                // derive the using lambda's parameter type from the combinator's list element type (11.2)
                if !extra_args.is_empty() {
                    // map/keep take one formal; combine takes (accumulator, element) (11.2)
                    let elem: Option<Type> = match callee.as_str() {
                        "map" | "keep" | "combine" => checked.first().and_then(|c| match &c.ty {
                            Type::List(e) => Some((**e).clone()),
                            _ => None,
                        }),
                        _ => None,
                    };
                    let acc: Option<Type> = match callee.as_str() {
                        "combine" => checked.get(1).map(|c| c.ty.clone()),
                        _ => None,
                    };
                    let ret_expected: Option<Type> = match callee.as_str() {
                        "keep" => Some(Type::Boolean),
                        "combine" => acc.clone(),
                        _ => None,
                    };
                    for lam in &extra_args {
                        let expected_fn = elem.as_ref().map(|e| {
                            let mut ps = Vec::new();
                            if let Some(a) = &acc {
                                ps.push(a.clone());
                            }
                            ps.push(e.clone());
                            Type::Function(
                                ps,
                                Box::new(ret_expected.clone().unwrap_or(Type::Error)),
                            )
                        });
                        let lt = self.check_lambda_expected_lambda(lam, expected_fn.as_ref());
                        if !matches!(lt.ty, Type::Function(_, _) | Type::Error) {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0366",
                                    format!("`using` needs a function, but this is {}.", lt.ty.display()),
                                    lt.span(),
                                )
                                .with_explanation("A `using` argument is applied to each element — write a lambda: `using it plus 5` or `taking n giving back n times 2`."),
                            );
                        }
                        checked_extra.push(lt);
                    }
                }
                checked.extend(checked_extra.iter().cloned());
                let n = checked.len();
                // C calls are only legal inside unsafe (17.2/18.1)
                if self.foreign_sites.contains_key(&callee) && self.in_unsafe == 0 {
                    self.diags.push(
                        Diagnostic::error(
                            "E0408",
                            format!("`{callee}` is a C function — call it inside `unsafe because …`."),
                            call.callee.span,
                        )
                        .with_explanation(
                            "A C call crosses the boundary where Lagom's guarantees stop: the C function may use raw memory, and its contract is the C library's. The `unsafe` region is where that risk is named and reviewed (18.1).",
                        )
                        .with_fix(format!(
                            "unsafe because calling {}",
                            self.foreign_sites
                                .get(&callee)
                                .map(|(lib, _)| lib.clone())
                                .unwrap_or_else(|| "a C library".to_string())
                        )),
                    );
                }
                // owning-tier parameters need within owning; owned moves the argument (9.6)
                if let Some(modes) = self.param_modes.get(&callee).cloned() {
                    if modes.iter().any(|m| *m != ast::ParamMode::None) {
                        if self.in_owning == 0 {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0406",
                                    format!("`{callee}` uses ownership modes — call it inside `within owning`."),
                                    call.callee.span,
                                )
                                .with_explanation(
                                    "`owned` and `borrowed` are the expert tier's marks (9.6): they tell the checker who owns each value during the call. Ownership discipline is only in force inside a `within owning` region, so calling such a function outside one cannot be checked.",
                                )
                                .with_fix("wrap the call in `within owning`"),
                                );
                        } else {
                            for (i, mode) in modes.iter().enumerate() {
                                if *mode != ast::ParamMode::Owned || i >= args.len() {
                                    continue;
                                }
                                if let ast::Expr::Name { name, span } = args[i] {
                                    if name.display() == "myself" {
                                        continue;
                                    }
                                    if !self.mark_moved(&name.display()) {
                                        self.diags
                                            .push(self.moved_diagnostic(&name.display(), *span));
                                    }
                                }
                            }
                        }
                    }
                }
                let (ty, can_fail) = match callee.as_str() {
                    // output/input
                    "say" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        }
                        (Type::Text, false)
                    }
                    "ask" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(&checked[0], &Type::Text, "`ask`", "the question");
                        }
                        (Type::Text, false)
                    }
                    // tasks and channels
                    "send" => {
                        // send <v> to <ch>: the channel must ride the `to` prep (E0391)
                        if n == 2 && !call.preps.iter().any(|(p, _)| *p == ast::Prep::To) {
                            self.diags.push(self.channel_call_needs_prep(&callee, call.callee.span));
                        } else if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            let ch = &checked[1];
                            match &ch.ty {
                                Type::Channel(elem) => {
                                    let want = (**elem).clone();
                                    self.require_assignable(&want, &checked[0], "the message to send");
                                }
                                Type::Error => {}
                                other => {
                                    let other = other.clone();
                                    let sp = ch.span();
                                    self.diags.push(self.send_needs_channel(other, sp));
                                }
                            }
                        }
                        (Type::NothingLit, false)
                    }
                    "receive" => {
                        // receive from <ch>: the channel must ride the `from` prep (E0391)
                        if n == 1 && !call.preps.iter().any(|(p, _)| *p == ast::Prep::From) {
                            self.diags.push(self.channel_call_needs_prep(&callee, call.callee.span));
                        } else if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            let ch = &checked[0];
                            if !matches!(ch.ty, Type::Channel(_) | Type::Error) {
                                let other = ch.ty.clone();
                                let sp = ch.span();
                                self.diags.push(self.receive_needs_channel(&other, sp));
                            }
                        }
                        // message type; empty-channel failure is a runtime failure, catchable by attempt
                        let elem = checked
                            .first()
                            .and_then(|c| match &c.ty {
                                Type::Channel(e) => Some((**e).clone()),
                                _ => None,
                            })
                            .unwrap_or(Type::Error);
                        (elem, false)
                    }
                    // conversions (D-39); number from text can fail
                    "number" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`number from`",
                                "the text to convert",
                            );
                        }
                        (Type::Number, true)
                    }
                    "decimal" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`decimal from`",
                                "the text to convert",
                            );
                        }
                        (Type::Decimal, true)
                    }
                    "text" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        }
                        (Type::Text, false)
                    }
                    "random" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        }
                        for c in &checked {
                            self.require_type(c, &Type::Number, "`random from … to …`", "a number");
                        }
                        (Type::Number, false)
                    }
                    // collection queries
                    "first" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                            (Type::Error, false)
                        } else {
                            match &checked[0].ty {
                                Type::List(e) => (Type::Option(e.clone()), false),
                                Type::Error => (Type::Error, false),
                                other => {
                                    self.diags.push(
                                        Diagnostic::error(
                                            "E0352",
                                            format!("`first of` needs a list, but this is {}.", other.display()),
                                            checked[0].span(),
                                        )
                                        .with_explanation("`first of` answers a list's first item — `nothing` when the list is empty (D-34)."),
                                    );
                                    (Type::Error, false)
                                }
                            }
                        }
                    }
                    "size" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            match &checked[0].ty {
                                Type::List(_)
                                | Type::Map(_, _)
                                | Type::Text
                                | Type::CString
                                | Type::Error => {}
                                Type::Struct(sname)
                                    if self
                                        .structs
                                        .get(sname)
                                        .map_or(false, |s| s.c_layout.is_some()) => {}
                                other => {
                                    self.diags.push(
                                        Diagnostic::error(
                                            "E0352",
                                            format!("`size of` needs a list, map, or text, but this is {}.", other.display()),
                                            checked[0].span(),
                                        )
                                        .with_explanation("`size of` counts what has items: a list, a map, or a piece of text."),
                                    );
                                }
                            }
                        }
                        (Type::Number, false)
                    }
                    "join" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::List(Box::new(Type::Text)),
                                "`join`",
                                "a list of text",
                            );
                        }
                        (Type::Text, false)
                    }
                    // M4 text module: `starts with`, `ends with`, `replace`.
                    "starts with" | "ends with" | "replace" => {
                        if !self.is_used("text") {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0353",
                                    format!("`{callee}` is in the `text` module — write `use text` at the top of the file."),
                                    call.callee.span,
                                )
                                .with_fix("use text")
                                .with_fix_why("the name belongs to the `text` module, and a module's functions are only in scope once the file uses it"),
                            );
                        }
                        let want = if callee == "replace" { 3 } else { 2 };
                        if n != want {
                            self.diags
                                .push(self.bad_arity(&callee, want, n, call.callee.span));
                        } else {
                            for (i, c) in checked.iter().enumerate() {
                                self.require_type(
                                    c,
                                    &Type::Text,
                                    &format!("`{callee}`"),
                                    ["the text", "the old text", "the new text"].get(i).copied().unwrap_or("the text"),
                                );
                            }
                        }
                        (if callee == "replace" { Type::Text } else { Type::Boolean }, false)
                    }
                    // text operations
                    "uppercase" | "lowercase" | "trim" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                &format!("`{callee}`"),
                                "the text",
                            );
                        }
                        (Type::Text, false)
                    }
                    // math
                    "square root" | "floor" => {
                        if !self.is_used("math") {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0353",
                                    format!("`{callee}` is in the `math` module — write `use math` at the top of the file."),
                                    call.callee.span,
                                )
                                .with_fix("use math")
                                .with_fix_why("the name belongs to the `math` module, and a module's functions are only in scope once the file uses it"),
                            );
                        }
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Number,
                                &format!("`{callee}`"),
                                "a number",
                            );
                        }
                        let ty = if callee == "square root" {
                            Type::Decimal
                        } else {
                            Type::Number
                        };
                        (ty, false)
                    }
                    "bigger" | "smaller" => {
                        if !self.is_used("math") {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0353",
                                    format!("`{callee}` is in the `math` module — write `use math` at the top of the file."),
                                    call.callee.span,
                                )
                                .with_fix("use math")
                                .with_fix_why("the name belongs to the `math` module, and a module's functions are only in scope once the file uses it"),
                            );
                        }
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Number,
                                &format!("`{callee}`"),
                                "a number",
                            );
                            self.require_type(
                                &checked[1],
                                &Type::Number,
                                &format!("`{callee}`"),
                                "a number",
                            );
                        }
                        (Type::Number, false)
                    }
                    // combinators (11.2): list plus function argument; `with start` is combine's seed
                    "map" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        }
                        if let Some(f) = checked.get(1) {
                            self.require_function_of_1(f, &callee);
                        }
                        match checked.first().map(|c| c.ty.clone()) {
                            Some(Type::List(e)) => (
                                Type::List(Box::new(self.apply_result(&e, checked.get(1)))),
                                false,
                            ),
                            Some(Type::Error) => (Type::Error, false),
                            Some(other) => {
                                self.diags.push(self.combinator_needs_list(
                                    &callee,
                                    &other,
                                    call.callee.span,
                                ));
                                (Type::Error, false)
                            }
                            None => (Type::Error, false),
                        }
                    }
                    "keep" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        }
                        if let Some(f) = checked.get(1) {
                            self.require_predicate(f, &callee);
                        }
                        match checked.first().map(|c| c.ty.clone()) {
                            Some(t) if matches!(t, Type::List(_) | Type::Error) => (t, false),
                            Some(other) => {
                                self.diags.push(self.combinator_needs_list(
                                    &callee,
                                    &other,
                                    call.callee.span,
                                ));
                                (Type::Error, false)
                            }
                            None => (Type::Error, false),
                        }
                    }
                    "combine" => {
                        // combine: 3 arguments (list, start, function); result type is the start type (11.2)
                        if n != 3 {
                            self.diags
                                .push(self.bad_arity(&callee, 3, n, call.callee.span));
                        }
                        let start_ty = checked.get(1).map(|c| c.ty.clone()).unwrap_or(Type::Error);
                        if let Some(f) = checked.get(2) {
                            self.require_function_of_2(f, &callee, &start_ty);
                        }
                        match checked.first().map(|c| c.ty.clone()) {
                            Some(Type::List(_)) | Some(Type::Error) | None => (start_ty, false),
                            Some(other) => {
                                self.diags.push(self.combinator_needs_list(
                                    &callee,
                                    &other,
                                    call.callee.span,
                                ));
                                (Type::Error, false)
                            }
                        }
                    }
                    // text builtins: split/join/trim/contains (docs/07)
                    "split" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`split … and …`",
                                "the text",
                            );
                            self.require_type(
                                &checked[1],
                                &Type::Text,
                                "`split … and …`",
                                "the separator",
                            );
                        }
                        (Type::List(Box::new(Type::Text)), false)
                    }
                    "contains" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            self.require_type(&checked[0], &Type::Text, "`contains`", "the text");
                            self.require_type(
                                &checked[1],
                                &Type::Text,
                                "`contains`",
                                "the piece to look for",
                            );
                        }
                        (Type::Boolean, false)
                    }
                    "sort" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        }
                        match checked.first().map(|c| c.ty.clone()) {
                            Some(t) if matches!(t, Type::List(_) | Type::Error) => (t, false),
                            Some(other) => {
                                self.diags.push(self.combinator_needs_list(
                                    &callee,
                                    &other,
                                    call.callee.span,
                                ));
                                (Type::Error, false)
                            }
                            None => (Type::Error, false),
                        }
                    }
                    // deallocate releases a raw allocation early (18.3)
                    "deallocate" => {
                        self.require_raw_or_owning(call.span, "Deallocating raw memory");
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else if !matches!(checked[0].ty, Type::RawPointer(_) | Type::Error) {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0345",
                                    format!("`deallocate` needs a raw pointer, but this is {}.", checked[0].ty.display()),
                                    call.span,
                                )
                                .with_explanation("Only a pointer made by `allocate` or `a raw pointer to T with size N` can be deallocated."),
                            );
                        }
                        (Type::NothingLit, false)
                    }
                    "load byte" => {
                        self.require_unsafe(call.span, "Raw memory loads");
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            match &checked[0].ty {
                                Type::RawPointer(elem) if matches!(**elem, Type::Byte) => {}
                                Type::Error => {}
                                other => {
                                    self.diags.push(
                                        Diagnostic::error(
                                            "E0345",
                                            format!("`load byte` needs a raw pointer to byte, but this is {}.", other.display()),
                                            call.span,
                                        )
                                        .with_explanation("Make the buffer with `allocate N bytes` or `a raw pointer to byte with size N`."),
                                    );
                                }
                            }
                        }
                        (Type::Number, false)
                    }
                    // files module: every op can fail (19.1, 13.1)
                    "open file" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`open file at …`",
                                "the file path",
                            );
                        }
                        (Type::Text, true)
                    }
                    "write file" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`write file at path`",
                                "the text to write",
                            );
                            self.require_type(
                                &checked[1],
                                &Type::Text,
                                "`write file at path`",
                                "the file path",
                            );
                        }
                        (Type::Text, true)
                    }
                    "append file" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`append file at path`",
                                "the text to append",
                            );
                            self.require_type(
                                &checked[1],
                                &Type::Text,
                                "`append file at path`",
                                "the file path",
                            );
                        }
                        (Type::Text, true)
                    }
                    "delete file" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`delete file at …`",
                                "the file path",
                            );
                        }
                        (Type::Text, true)
                    }
                    "file exists" | "file size" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                &format!("`{callee} at …`"),
                                "the file path",
                            );
                        }
                        let ty = if callee == "file exists" {
                            Type::Boolean
                        } else {
                            Type::Number
                        };
                        (ty, false)
                    }
                    // network module: listeners and connections are numeric handles; only port/close cannot fail
                    "open listener" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Number,
                                "`open listener at <port>`",
                                "the port",
                            );
                        }
                        (Type::Number, true)
                    }
                    // open connection reads `at <port> to <host>`
                    "open connection" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Number,
                                "`open connection at <port> to <host>`",
                                "the port",
                            );
                            self.require_type(
                                &checked[1],
                                &Type::Text,
                                "`open connection at <port> to <host>`",
                                "the host",
                            );
                        }
                        (Type::Number, true)
                    }
                    "expect connection" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Number,
                                "`expect connection from <listener>`",
                                "the listener",
                            );
                        }
                        (Type::Number, true)
                    }
                    "put" => {
                        if n != 2 {
                            self.diags
                                .push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`put <text> at <connection>`",
                                "the message",
                            );
                            self.require_type(
                                &checked[1],
                                &Type::Number,
                                "`put <text> at <connection>`",
                                "the connection",
                            );
                        }
                        (Type::Number, true)
                    }
                    "take" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Number,
                                "`take from <connection>`",
                                "the connection",
                            );
                        }
                        (Type::Text, true)
                    }
                    "port" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Number,
                                "`port of <listener>`",
                                "the listener",
                            );
                        }
                        (Type::Number, false)
                    }
                    "close" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Number,
                                "`close <listener or connection>`",
                                "the listener or connection",
                            );
                        }
                        (Type::NothingLit, false)
                    }
                    // M4 batteries: csv, environment, time, testing, errors
                    "parse csv" => {
                        self.require_module_used(&callee, "csv", call.callee.span);
                        if n != 1 {
                            self.diags.push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(&checked[0], &Type::Text, "`parse csv`", "the CSV text");
                        }
                        (Type::List(Box::new(Type::List(Box::new(Type::Text)))), true)
                    }
                    "csv text" => {
                        self.require_module_used(&callee, "csv", call.callee.span);
                        if n != 1 {
                            self.diags.push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::List(Box::new(Type::List(Box::new(Type::Text)))),
                                "`csv text from`",
                                "a list of rows of text",
                            );
                        }
                        (Type::Text, false)
                    }
                    "environment variable" => {
                        self.require_module_used(&callee, "environment", call.callee.span);
                        if n != 1 {
                            self.diags.push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(&checked[0], &Type::Text, "`environment variable`", "the variable's name");
                        }
                        (Type::Option(Box::new(Type::Text)), false)
                    }
                    "environment variables" => {
                        self.require_module_used(&callee, "environment", call.callee.span);
                        if n != 0 {
                            self.diags.push(self.bad_arity(&callee, 0, n, call.callee.span));
                        }
                        (Type::Map(Box::new(Type::Text), Box::new(Type::Text)), false)
                    }
                    "current time" | "monotonic time" => {
                        self.require_module_used(&callee, "time", call.callee.span);
                        if n != 0 {
                            self.diags.push(self.bad_arity(&callee, 0, n, call.callee.span));
                        }
                        (Type::Number, false)
                    }
                    "utc time" => {
                        self.require_module_used(&callee, "time", call.callee.span);
                        if n != 1 {
                            self.diags.push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(&checked[0], &Type::Number, "`utc time from`", "the time in milliseconds");
                        }
                        (Type::Text, false)
                    }
                    "ensure equal" | "ensure different" => {
                        self.require_module_used(&callee, "testing", call.callee.span);
                        if n != 2 {
                            self.diags.push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            let lt = &checked[0].ty;
                            let rt = &checked[1].ty;
                            let ok = match (lt, rt) {
                                (Type::Error, _) | (_, Type::Error) => true,
                                (Type::NothingLit, other) | (other, Type::NothingLit) => {
                                    matches!(other, Type::Option(_) | Type::NothingLit)
                                }
                                (a, b) => {
                                    unify_numeric(a, b).is_some()
                                        || a == b
                                        || option_holds(a, b)
                                        || option_holds(b, a)
                                }
                            };
                            if !ok {
                                self.diags.push(
                                    Diagnostic::error(
                                        "E0355",
                                        format!(
                                            "You cannot compare {} with {}.",
                                            lt.display(),
                                            rt.display()
                                        ),
                                        call.span,
                                    )
                                    .with_explanation("Two values can be compared only when they have the same type."),
                                );
                            }
                        }
                        (Type::NothingLit, false)
                    }
                    "error" => {
                        self.require_module_used(&callee, "errors", call.callee.span);
                        if n != 1 {
                            self.diags.push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(&checked[0], &Type::Text, "`error from`", "the error message");
                        }
                        (Type::Text, false)
                    }
                    "annotate error" => {
                        self.require_module_used(&callee, "errors", call.callee.span);
                        if n != 2 {
                            self.diags.push(self.bad_arity(&callee, 2, n, call.callee.span));
                        } else {
                            self.require_type(&checked[0], &Type::Text, "`annotate error`", "the error message");
                            self.require_type(&checked[1], &Type::Text, "`annotate error`", "the context");
                        }
                        (Type::Text, false)
                    }
                    // json module: `json from text` can fail; `json text from value` formats
                    "json" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        } else {
                            self.require_type(
                                &checked[0],
                                &Type::Text,
                                "`json from …`",
                                "the JSON text",
                            );
                        }
                        (Type::Map(Box::new(Type::Text), Box::new(Type::Text)), true)
                    }
                    "json text" => {
                        if n != 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        }
                        (Type::Text, false)
                    }
                    "call" => {
                        // call <closure> [with args…]: apply a closure value (11.1)
                        if n < 1 {
                            self.diags
                                .push(self.bad_arity(&callee, 1, n, call.callee.span));
                        }
                        let ty = match checked.first().map(|c| c.ty.clone()) {
                            Some(Type::Function(_, ret)) => *ret,
                            _ => Type::Error,
                        };
                        (ty, false)
                    }
                    // method call: receiver is the first parameter; dispatch keyed on receiver type (10.2/R-2)
                    _ if is_method_call(self, &callee, checked.first().map(|c| &c.ty)) => {
                        if n != sig.params.len() {
                            self.diags.push(self.bad_arity(
                                &callee,
                                sig.params.len(),
                                n,
                                call.callee.span,
                            ));
                        } else {
                            for (i, c) in checked.iter().enumerate() {
                                if let Some(pt) = sig.params.get(i) {
                                    if !matches!(pt, Type::Error) && !matches!(c.ty, Type::Error) {
                                        self.require_assignable(pt, c, "an argument");
                                    }
                                }
                            }
                        }
                        let ret = if matches!(sig.ret, Type::Error) {
                            Type::Error
                        } else {
                            sig.ret.clone()
                        };
                        (ret, sig.can_fail)
                    }
                    // user functions
                    _ => {
                        if n != sig.params.len() {
                            self.diags.push(self.bad_arity(
                                &callee,
                                sig.params.len(),
                                n,
                                call.callee.span,
                            ));
                        }
                        for (i, c) in checked.iter().enumerate() {
                            if let Some(pt) = sig.params.get(i) {
                                if !matches!(pt, Type::Error) && !matches!(c.ty, Type::Error) {
                                    self.require_assignable(pt, c, "an argument");
                                }
                            }
                        }
                        // unhandled can-fail call needs attempt; finalizers reject it (13.1/R-20.3)
                        if sig.can_fail && self.attempt_depth == 0 {
                            if self.in_deinit {
                                self.diags.push(self.finalizer_failure(&callee, call.span));
                            } else {
                                self.diags.push(self.unhandled_failure(&callee, call.span));
                            }
                        }
                        let ret = if matches!(sig.ret, Type::Error) {
                            Type::Error
                        } else {
                            sig.ret.clone()
                        };
                        (ret, sig.can_fail)
                    }
                };
                // unhandled can-fail site: E0302, or E0377 inside a finalizer
                if can_fail && self.attempt_depth == 0 && !matches!(sig.origin, Origin::User) {
                    if self.in_deinit {
                        self.diags.push(self.finalizer_failure(&callee, call.span));
                    } else {
                        self.diags.push(self.unhandled_failure(&callee, call.span));
                    }
                }
                let rebuilt = self.rebuild_call(&call, checked);
                TypedExpr { expr: rebuilt, ty }
            }
        }
    }

    fn rebuild_call(&self, call: &ast::CallExpr, checked: Vec<TypedExpr>) -> Expr {
        let mut it = checked.into_iter();
        let mut out = call.clone();
        if let Some(first) = out.first.as_mut() {
            if let Some(t) = it.next() {
                first.expr = Box::new(t.expr);
            }
        }
        for (_, a) in out.preps.iter_mut() {
            if let Some(t) = it.next() {
                a.expr = Box::new(t.expr);
            }
        }
        for a in out.and_args.iter_mut() {
            if let Some(t) = it.next() {
                a.expr = Box::new(t.expr);
            }
        }
        for (_, a) in out.with_args.iter_mut() {
            if let Some(t) = it.next() {
                a.expr = Box::new(t.expr);
            }
        }
        // swap in the checked using lambda so HIR lowers it (R-3)
        if out.using_arg.is_some() {
            if let Some(t) = it.next() {
                out.using_arg = Some(Box::new(t.expr));
            }
        }
        Expr::Call(Box::new(out))
    }

    /// Flowing field read `name of p`; type from the field table.
    fn field_read(&mut self, field: &str, base: TypedExpr, rebuilt: Expr, span: Span) -> TypedExpr {
        if let Type::Struct(sname) = &base.ty {
            self.check_c_struct_access(sname, span, "Reading a field of");
        }
        let ty = match &base.ty {
            Type::Struct(sname) => match self.struct_or_class_field(sname, field) {
                Some(t) => t,
                None => {
                    let fields = self.user_type_fields(sname);
                    let mut d = Diagnostic::error(
                        "E0343",
                        format!("`{sname}` has no field called `{field}`."),
                        span,
                    )
                    .with_note(format!("its fields are: {fields}"));
                    if let Some(best) = self.field_did_you_mean(field, sname) {
                        d = d.with_fix(format!("did you mean `{best}`?"))
                            .with_fix_why(format!(
                                "`{best}` is `{sname}`'s field closest in shape to `{field}` — the read then names a field the type owns"
                            ));
                    }
                    self.diags.push(d);
                    Type::Error
                }
            },
            Type::Error => Type::Error,
            other => {
                self.diags.push(
                    Diagnostic::error(
                        "E0343",
                        format!("`of` reads a structure's field, but `{field}` was used on {}, which is not a structure.", other.display()),
                        span,
                    ),
                );
                Type::Error
            }
        };
        // reading a shared field is method-only (14.4)
        if let Type::Struct(sname) = &base.ty {
            self.check_shared_field_access(sname, field, span);
        }
        TypedExpr { expr: rebuilt, ty }
    }

    fn index_read(
        &mut self,
        base: TypedExpr,
        index: TypedExpr,
        rebuilt: Expr,
        span: Span,
    ) -> TypedExpr {
        let ty = match &base.ty {
            Type::List(e) => {
                if !matches!(index.ty, Type::Number | Type::Error) {
                    self.diags.push(Diagnostic::error(
                        "E0342",
                        format!(
                            "A list index must be a number, but this is {}.",
                            index.ty.display()
                        ),
                        span,
                    ));
                }
                (**e).clone()
            }
            Type::Map(_, v) => {
                if !matches!(index.ty, Type::Error) && !same_key_type(&base.ty, &index.ty) {
                    self.diags.push(Diagnostic::error(
                        "E0342",
                        format!(
                            "This map is keyed by {} but the key is {}.",
                            map_key_display(&base.ty),
                            index.ty.display()
                        ),
                        span,
                    ));
                }
                (**v).clone()
            }
            Type::Text => {
                // §7.7: indexing text yields a one-character text (0-based code point)
                if !matches!(index.ty, Type::Number | Type::Error) {
                    self.diags.push(Diagnostic::error(
                        "E0342",
                        format!(
                            "A text index must be a number, but this is {}.",
                            index.ty.display()
                        ),
                        span,
                    ));
                }
                Type::Text
            }
            Type::Error => Type::Error,
            other => {
                self.diags.push(
                    Diagnostic::error(
                        "E0342",
                        format!("`at` needs a list, a map, or text, but this is {}.", other.display()),
                        span,
                    )
                    .with_explanation("`at` reads one item from a list, one entry from a map, or one character from text."),
                );
                Type::Error
            }
        };
        TypedExpr { expr: rebuilt, ty }
    }

    /// Where a binding was made, for the secondary label (M2).
    fn binding_label(&self, name: &str, what: &str) -> Option<(Span, String)> {
        let b = self
            .scopes
            .iter()
            .rev()
            .find_map(|s| s.bindings.get(name))?;
        Some((
            b.span,
            format!(
                "{what} (made at line {})",
                lagom_diagnostics::SourceFile::new("", self.src)
                    .line_col(b.span.start)
                    .0
            ),
        ))
    }

    fn unhandled_failure(&self, callee: &str, span: Span) -> Diagnostic {
        // fix wraps the student's actual call, not a skeleton
        let call = self
            .src
            .get(span.start..span.end.min(self.src.len()))
            .unwrap_or("")
            .trim();
        Diagnostic::error(
            "E0302",
            format!("`{callee}` can fail, so this call must be wrapped in `attempt`."),
            span,
        )
        .with_explanation("A function that can fail must be handled: wrap the call in `attempt … if it fails then … otherwise …`, bind the problem with `as`, or pass it on with `and pass the problem on`.")
        .with_fix(format!("attempt {call} if it fails then\n    say problem\notherwise\n    say result"))
        .with_fix_why(format!("the `attempt` turns the error into a value your program handles on the `if it fails` branch — the failure from `{callee}` can no longer escape unhandled"))
    }

    /// Unhandled can-fail site inside a finalizer (E0377, R-20.3).
    fn finalizer_failure(&self, what: &str, span: Span) -> Diagnostic {
        Diagnostic::error(
            "E0377",
            format!("{what} can fail, and `before last reference disappears` may not fail."),
            span,
        )
        .with_explanation("A finalizer runs cleanup when the program drops an object's last reference. It has no caller to hand a failure to, so a failing cleanup is a bug class, not a feature (R-20.3). Wrap the call in `attempt … if it fails then … otherwise …` so the failure is handled right here, or do the risky work while the object is still alive.")
        .with_fix(format!("attempt {what} if it fails then\n    say problem\notherwise\n    say result"))
        .with_fix_why("an `attempt` with both branches handles the failure inside the finalizer, so dropping the object can never raise an error nobody receives")
    }

    fn bad_arity(&self, callee: &str, want: usize, got: usize, span: Span) -> Diagnostic {
        Diagnostic::error(
            "E0354",
            format!(
                "`{callee}` needs {want} value{}, but this call gives {got}.",
                if want == 1 { "" } else { "s" }
            ),
            span,
        )
    }

    /// using argument for map/combine must be a one-parameter function (11.2).
    fn require_function_of_1(&mut self, f: &TypedExpr, callee: &str) {
        match &f.ty {
            Type::Function(params, _) if params.len() == 1 => {}
            Type::Function(params, _) => {
                self.diags.push(                                Diagnostic::error(
                                    "E0369",
                                    format!("`{callee}` applies a function taking one value, but this function takes {}.", params.len()),
                                    f.span(),
                                )
                                .with_explanation("The combinator calls its function once per element — the function takes exactly the element."),
                );
            }
            Type::Error => {}
            other => {
                self.diags.push(
                    Diagnostic::error(
                        "E0366",
                        format!("`{callee}` needs a function, but this is {}.", other.display()),
                        f.span(),
                    )
                    .with_explanation("Write the per-element step as a lambda: `using it plus 5` or `taking n giving back n times 2`."),
                );
            }
        }
    }

    /// keep's using/where argument must return boolean.
    fn require_predicate(&mut self, f: &TypedExpr, callee: &str) {
        match &f.ty {
            Type::Function(_, ret) if matches!(**ret, Type::Boolean | Type::Error) => {}
            Type::Function(_, ret) => {
                self.diags.push(
                    Diagnostic::error(
                        "E0369",
                        format!("`{callee}` keeps elements whose function answers true, but this function gives back {}.", ret.display()),
                        f.span(),
                    ),
                );
            }
            Type::Error => {}
            other => {
                self.diags.push(
                    Diagnostic::error(
                        "E0366",
                        format!("`{callee}` needs a function, but this is {}.", other.display()),
                        f.span(),
                    )
                    .with_explanation("Write the test as a `where` clause: `keep scores where it is at least 80`."),
                );
            }
        }
    }

    /// combine's using argument takes (accumulator, element) and returns the accumulator type (11.2).
    fn require_function_of_2(&mut self, f: &TypedExpr, callee: &str, acc_ty: &Type) {
        match &f.ty {
            Type::Function(params, ret) if params.len() == 2 => {
                if !matches!(**ret, Type::Error)
                    && !matches!(acc_ty, Type::Error)
                    && *ret.clone() != *acc_ty
                {
                    self.diags.push(
                        Diagnostic::error(
                            "E0369",
                            format!(
                                "`{callee}` gives back the accumulated value, but this function answers {} while the start value is {}.",
                                ret.display(),
                                acc_ty.display()
                            ),
                            f.span(),
                        ),
                    );
                }
            }
            Type::Function(params, _) => {
                self.diags.push(
                    Diagnostic::error(
                        "E0369",
                        format!(
                            "`{callee}` applies a function taking the accumulated value and each element (two values), but this function takes {}.",
                            params.len()
                        ),
                        f.span(),
                    ),
                );
            }
            Type::Error => {}
            other => {
                self.diags.push(
                    Diagnostic::error(
                        "E0366",
                        format!(
                            "`{callee}` needs a function, but this is {}.",
                            other.display()
                        ),
                        f.span(),
                    )
                    .with_explanation("Write the fold step as a lambda: `using start plus it`."),
                );
            }
        }
    }

    /// map's result element type: function return if known, else input element type.
    fn apply_result(&self, elem: &Type, f: Option<&TypedExpr>) -> Type {
        match f.map(|t| &t.ty) {
            Some(Type::Function(_, ret)) if !matches!(**ret, Type::Error) => (**ret).clone(),
            _ => elem.clone(),
        }
    }

    fn combinator_needs_list(&self, callee: &str, got: &Type, span: Span) -> Diagnostic {
        Diagnostic::error(
            "E0370",
            format!("`{callee}` works on a list, but this is {}.", got.display()),
            span,
        )
        .with_explanation("The combinators walk a list one element at a time.")
    }

    fn send_needs_channel(&self, got: Type, span: Span) -> Diagnostic {
        Diagnostic::error(
            "E0393",
            format!(
                "`send … to` sends into a channel, but this is {}.",
                got.display()
            ),
            span,
        )
        .with_explanation(
            "A channel is made with `a channel of <type>` — `send` queues the value on it and `receive from` takes it back out.",
        )
        .with_note("Write the channel you meant: `send … to <a channel of …>`.")
    }

    /// send/receive need the to/from prep form (14.3).
    fn channel_call_needs_prep(&self, callee: &str, span: Span) -> Diagnostic {
        let (fix, fix_why) = if callee == "send" {
            (
                "`send <value> to <channel>`",
                "the `to` prep is what marks the second argument as the channel — with it, the send queues the value on the channel instead of calling an unknown function",
            )
        } else {
            (
                "`receive from <channel>`",
                "the `from` prep is what marks the argument as the channel — with it, the receive dequeues the oldest value instead of calling an unknown function",
            )
        };
        Diagnostic::error(
            "E0391",
            format!(
                "`{callee}` is channel vocabulary, but this call is missing the `{}` that carries the channel.",
                if callee == "send" { "to" } else { "from" }
            ),
            span,
        )
        .with_explanation(format!(
            "`send` and `receive` are not ordinary functions: `send <value> to <channel>` queues a value and `receive from <channel>` takes one out. Written as a comma call, nothing says which argument is the channel, so the call cannot run."
        ))
        .with_fix(fix)
        .with_fix_why(fix_why)
        .with_concept("Channels (14.3)")
    }

    fn receive_needs_channel(&self, got: &Type, span: Span) -> Diagnostic {
        Diagnostic::error(
            "E0394",
            format!(
                "`receive from` reads a channel, but this is {}.",
                got.display()
            ),
            span,
        )
        .with_explanation(
            "A channel is made with `a channel of <type>` — `receive from` dequeues the oldest value a task sent.",
        )
        .with_note("Write the channel you meant: `receive from <a channel of …>`.")
    }

    // binary operators

    fn check_binary(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
        span: Span,
        expected: Option<&Type>,
    ) -> TypedExpr {
        // equality is structural for same-typed values; nothing only compares to options (D-30, 8.5)
        if matches!(op, BinOp::Equal | BinOp::NotEqual) {
            let lt = self.check_expr(left, None);
            let rt = self.check_expr(right, None);
            let ok = match (&lt.ty, &rt.ty) {
                (Type::Error, _) | (_, Type::Error) => true,
                (Type::NothingLit, other) | (other, Type::NothingLit) => {
                    matches!(other, Type::Option(_) | Type::NothingLit)
                }
                (a, b) => {
                    unify_numeric(a, b).is_some()
                        || a == b
                        // options compare transparently by their contained value (R-6)
                        || option_holds(a, b)
                        || option_holds(b, a)
                }
            };
            if !ok {
                self.diags.push(
                    Diagnostic::error(
                        "E0355",
                        format!(
                            "You cannot compare {} with {}.",
                            lt.ty.display(),
                            rt.ty.display()
                        ),
                        span,
                    )
                    .with_explanation(
                        "Two values can be compared only when they have the same type.",
                    ),
                );
            }
            return TypedExpr {
                expr: e_binary(op, &lt.expr, &rt.expr, span),
                ty: Type::Boolean,
            };
        }
        // ordering is numbers only; no truthiness (8.3)
        if matches!(
            op,
            BinOp::Greater | BinOp::Less | BinOp::AtLeast | BinOp::AtMost
        ) {
            let lt = self.check_expr(left, None);
            let rt = self.check_expr(right, None);
            let numeric = (lt.ty.is_numeric() || matches!(lt.ty, Type::Error))
                && (rt.ty.is_numeric() || matches!(rt.ty, Type::Error));
            if !numeric {
                let mut d = Diagnostic::error(
                    "E0356",
                    format!(
                        "`is {}` needs two numbers, but got {} and {}.",
                        op_word(op),
                        lt.ty.display(),
                        rt.ty.display()
                    ),
                    span,
                )
                .with_explanation("Ordering (bigger/smaller) only makes sense for numbers.");
                // point at where the non-numeric value was made (M2)
                for side in [&lt, &rt] {
                    if let Expr::Name { name, .. } = &side.expr {
                        if let Some((sp, label)) =
                            self.binding_label(&name.display(), "the value was made here")
                        {
                            d = d.with_label(sp, label);
                        }
                    }
                }
                if matches!(rt.ty, Type::Text) || matches!(lt.ty, Type::Text) {
                    // quote the right operand as text for the fix
                    let right_text = match &right {
                        Expr::Text { value, .. } => format!("\"{value}\""),
                        _ => String::from("…"),
                    };
                    d = d.with_fix(format!("is equal to {right_text}"));
                    d = d.with_fix_why("text has no bigger/smaller order in Lagom — equality is the comparison text supports, and this keeps the text value the program already has");
                }
                self.diags.push(d);
            }
            return TypedExpr {
                expr: e_binary(op, &lt.expr, &rt.expr, span),
                ty: Type::Boolean,
            };
        }
        // and on a one-arg call is an argument separator, not a conjunction (G-22)
        if op == BinOp::And {
            // bare name run that is a callable prefix: finish the call before checking (G-22)
            if let Expr::Name { name, .. } = left {
                let full = name.display();
                if self.lookup(&full).is_none() {
                    for split in (1..name.words.len()).rev() {
                        let head = name.words[..split].join(" ");
                        if self.functions.contains_key(&head) {
                            let tail_span = self.tail_words_span(span, &name.words, split);
                            let first_arg = ast::Arg {
                                expr: Box::new(Expr::Name {
                                    name: Name {
                                        words: name.words[split..].to_vec(),
                                        span: tail_span,
                                    },
                                    span: tail_span,
                                }),
                                span: tail_span,
                            };
                            let mut call = ast::CallExpr {
                                callee: Name {
                                    words: vec![head],
                                    span: name.span,
                                },
                                first: Some(Box::new(first_arg)),
                                preps: Vec::new(),
                                and_args: Vec::new(),
                                with_args: Vec::new(),
                                using_arg: None,
                                where_expr: None,
                                span: name.span,
                            };
                            let mut cursor: &Expr = right;
                            let mut hoisted_using: Option<Box<Expr>> = None;
                            let mut hoisted_where: Option<Box<Expr>> = None;
                            loop {
                                match cursor {
                                    Expr::Binary {
                                        op: BinOp::And,
                                        right: r,
                                        ..
                                    } => {
                                        let rsp = expr_span(r);
                                        call.and_args.push(ast::Arg {
                                            expr: Box::new((**r).clone()),
                                            span: rsp,
                                        });
                                        cursor = match r.as_ref() {
                                            Expr::Binary {
                                                op: BinOp::And,
                                                right: r2,
                                                ..
                                            } => r2.as_ref(),
                                            _ => break,
                                        };
                                    }
                                    other => {
                                        // parser closes the final and-arg with using/where; move it to the outer call (R-3)
                                        if let Some((stripped, using, whr)) =
                                            and_arg_with_suffix(other)
                                        {
                                            let osp = expr_span(other);
                                            call.and_args.push(ast::Arg {
                                                expr: Box::new(stripped),
                                                span: osp,
                                            });
                                            hoisted_using = using;
                                            hoisted_where = whr;
                                        } else {
                                            let osp = expr_span(other);
                                            call.and_args.push(ast::Arg {
                                                expr: Box::new(other.clone()),
                                                span: osp,
                                            });
                                        }
                                        break;
                                    }
                                }
                            }
                            call.and_args.reverse();
                            call.using_arg = hoisted_using.or(call.using_arg.take());
                            call.where_expr = hoisted_where.or(call.where_expr.take());
                            call.span = span;
                            return self.check_call(&call, expected);
                        }
                    }
                }
            }
            let lt = self.check_expr(left, None);
            if is_single_arg_call(&lt.expr) {
                let mut call = match &lt.expr {
                    Expr::Call(c) => (**c).clone(),
                    _ => unreachable!(),
                };
                let mut cursor: &Expr = right;
                let mut hoisted_using: Option<Box<Expr>> = None;
                let mut hoisted_where: Option<Box<Expr>> = None;
                loop {
                    match cursor {
                        Expr::Binary {
                            op: BinOp::And,
                            left: l,
                            right: r,
                            ..
                        } => {
                            let rsp = self.check_expr(r, None);
                            let _ = rsp;
                            cursor = l;
                            let rspan = expr_span(r);
                            call.and_args.push(ast::Arg {
                                expr: Box::new((**r).clone()),
                                span: rspan,
                            });
                        }
                        other => {
                            // hoist the sentence's using/where suffix to the outer call (R-3)
                            if let Some((stripped, using, whr)) = and_arg_with_suffix(other) {
                                let osp = expr_span(other);
                                call.and_args.push(ast::Arg {
                                    expr: Box::new(stripped),
                                    span: osp,
                                });
                                hoisted_using = using;
                                hoisted_where = whr;
                            } else {
                                let osp = expr_span(other);
                                call.and_args.push(ast::Arg {
                                    expr: Box::new(other.clone()),
                                    span: osp,
                                });
                            }
                            break;
                        }
                    }
                }
                call.and_args.reverse();
                call.using_arg = hoisted_using.or(call.using_arg.take());
                call.where_expr = hoisted_where.or(call.where_expr.take());
                call.span = span;
                return self.check_call(&call, expected);
            }
            let rt = self.check_expr(right, Some(&Type::Boolean));
            self.require_boolean(&lt, "`and`");
            self.require_boolean(&rt, "`or`");
            return TypedExpr {
                expr: e_binary(op, &lt.expr, &rt.expr, span),
                ty: Type::Boolean,
            };
        }
        if matches!(op, BinOp::Or) {
            let lt = self.check_expr(left, Some(&Type::Boolean));
            let rt = self.check_expr(right, Some(&Type::Boolean));
            self.require_boolean(&lt, "`or`");
            self.require_boolean(&rt, "`or`");
            return TypedExpr {
                expr: e_binary(op, &lt.expr, &rt.expr, span),
                ty: Type::Boolean,
            };
        }
        // arithmetic: numeric; mixed promotes to decimal; text plus text concatenates (G-20)
        let lt = self.check_expr(left, None);
        let rt = self.check_expr(right, expected);
        // C boundary types compute as their safe underlying type (17.2)
        let lty = c_underlying(&lt.ty);
        let rty = c_underlying(&rt.ty);
        if op == BinOp::Add && matches!(lty, Type::Text) && matches!(rty, Type::Text) {
            return TypedExpr {
                expr: e_binary(op, &lt.expr, &rt.expr, span),
                ty: Type::Text,
            };
        }
        if !lty.is_numeric() && !matches!(lt.ty, Type::Error) {
            self.diags.push(
                Diagnostic::error(
                    "E0357",
                    format!(
                        "Arithmetic needs numbers, but the left side is {}.",
                        lt.ty.display()
                    ),
                    lt.span(),
                )
                .with_explanation(format!("`{}` works on numbers and decimals.", op_word(op))),
            );
        }
        if !rty.is_numeric() && !matches!(rt.ty, Type::Error) {
            self.diags.push(
                Diagnostic::error(
                    "E0357",
                    format!(
                        "Arithmetic needs numbers, but the right side is {}.",
                        rt.ty.display()
                    ),
                    rt.span(),
                )
                .with_explanation(format!("`{}` works on numbers and decimals.", op_word(op))),
            );
        }
        let ty = match op {
            BinOp::Div => Type::Decimal,
            _ => {
                let l = if matches!(lt.ty, Type::Error) {
                    Type::Number
                } else {
                    lty
                };
                let r = if matches!(rt.ty, Type::Error) {
                    Type::Number
                } else {
                    rty
                };
                unify_numeric(&l, &r).unwrap_or(Type::Error)
            }
        };
        TypedExpr {
            expr: e_binary(op, &lt.expr, &rt.expr, span),
            ty,
        }
    }

    fn require_boolean(&mut self, t: &TypedExpr, what: &str) {
        match &t.ty {
            Type::Boolean | Type::Error => {}
            Type::Text => {
                self.diags.push(
                    Diagnostic::error(
                        "E0358",
                        "A text is not a yes-or-no value.",
                        t.span(),
                    )
                    .with_explanation("`if`, `while`, `not`, and `and`/`or` need a condition that is true or false.")
                    .with_fix("compare it, like `size of name is greater than 0`"),
                );
            }
            other => {
                self.diags.push(Diagnostic::error(
                    "E0358",
                    format!(
                        "{what} needs a yes-or-no (boolean) value, but this is {}.",
                        other.display()
                    ),
                    t.span(),
                ));
            }
        }
    }

    fn require_type(&mut self, t: &TypedExpr, want: &Type, what: &str, role: &str) {
        if matches!(t.ty, Type::Error) || matches!(want, Type::Error) {
            return;
        }
        // C boundary values satisfy builtins expecting their underlying type (17.2)
        let ok = numeric_or_same(want, &t.ty)
            || (is_c_boundary(&t.ty) && numeric_or_same(want, &c_underlying(&t.ty)));
        if !ok {
            self.diags.push(Diagnostic::error(
                "E0359",
                format!(
                    "{what} needs {role} to be {}, but it is {}.",
                    want.display(),
                    t.ty.display()
                ),
                t.span(),
            ));
        }
    }

    fn require_assignable(&mut self, want: &Type, got: &TypedExpr, what: &str) {
        if matches!(want, Type::Error) || matches!(got.ty, Type::Error) {
            return;
        }
        // the one implicit conversion: number where decimal is expected (D-10)
        let ok = match (want, &got.ty) {
            (Type::Decimal, Type::Number) | (Type::Decimal, Type::NumericLit) => true,
            (Type::Number, Type::Decimal) | (Type::Number, Type::NumericLit) => false,
            // nothing assigns into any option type (8.5)
            (Type::Option(_), Type::NothingLit) => true,
            // a bare T assigns into T? (8.5); the lift is a no-op at runtime
            (Type::Option(inner), t) if **inner == t.clone() => true,
            // anything is the top type (8.2/12.1)
            (Type::Anything, _) => true,
            // C number accepts safe numbers/literals and converts back at the boundary (17.2)
            (Type::CNumber, Type::Number) | (Type::CNumber, Type::NumericLit) => true,
            (Type::Number, Type::CNumber) => true,
            (Type::Decimal, Type::CDecimal) => true,
            (Type::Text, Type::CString) => true,
            (Type::CDecimal, Type::Decimal)
            | (Type::CDecimal, Type::Number)
            | (Type::CDecimal, Type::NumericLit) => true,
            // C string parameters accept Lagom text and marshal a C copy (17.2)
            (Type::CString, Type::Text) => true,
            // subclass is assignable to its base (10.5)
            (Type::Struct(w), Type::Struct(g)) if w != g && self.is_base_of(w, g) => true,
            // list of anything accepts lists of concrete values (12.1)
            (Type::List(w), Type::List(_)) if matches!(**w, Type::Anything) => true,
            // constrained parameter takes any value satisfying its interface (12.3)
            (Type::Iface(i), t) => self.value_satisfies(i, &t.clone()),
            // constraints distribute over list elements (12.3)
            (Type::List(w), Type::List(g))
                if matches!(&**w, Type::Iface(_)) && !matches!(&**g, Type::Error) =>
            {
                match (&**w, &**g) {
                    (Type::Iface(i), g) if !self.value_satisfies(i, g) => {
                        let elem = TypedExpr {
                            expr: got.expr.clone(),
                            ty: (*g).clone(),
                        };
                        self.constraint_violation(i, &elem, what);
                        return;
                    }
                    _ => true,
                }
            }
            (a, b) => a == b,
        };
        if !ok {
            // E0383 for constraint violations; they need their own causal fix
            if let Type::Iface(i) = want {
                self.constraint_violation(i, got, what);
                return;
            }
            // name the value's origin and give a causal fix (M2)
            let mut d = Diagnostic::error(
                "E0360",
                format!("{what} needs {}, but got {}.", want.display(), got.ty.display()),
                got.span(),
            )
            .with_fix(format!(
                "use {} here — or, if {} is what you meant, change the annotation to `of type {}`",
                article_value(want.display()),
                got.ty.display(),
                got.ty.display()
            ))
            .with_fix_why(format!(
                "a value has one type — either give it the {} it needs or change the annotation to {}",
                want.display(),
                got.ty.display()
            ));
            if let Expr::Name { name, .. } = &got.expr {
                if let Some((sp, label)) =
                    self.binding_label(&name.display(), "the value was made here")
                {
                    d = d.with_label(sp, label);
                }
            }
            self.diags.push(d);
        }
    }

    /// Does `t` satisfy interface `iname` (12.3)?
    fn value_satisfies(&self, iname: &str, t: &Type) -> bool {
        match t {
            Type::Error | Type::Anything => true, // recovery keeps checking
            Type::Struct(s) | Type::Kind(s) => self
                .class_ifaces
                .get(s)
                .map_or(false, |list| list.iter().any(|(n, _)| n == iname)),
            Type::Iface(have) => have == iname,
            Type::List(e) => self.value_satisfies(iname, e),
            _ => builtin_satisfies(iname, t),
        }
    }

    /// 12.3 violation: what failed, why, and the fix (pass a conforming value).
    fn constraint_violation(&mut self, iname: &str, got: &TypedExpr, what: &str) {
        let ty = got.ty.clone();
        let (why, fix, fix_why) = if !self.interfaces.contains_key(iname) {
            (
                format!(
                    "the constraint names `{iname}`, but no interface with that name is declared in this program — the promise cannot be checked (or kept)"
                ),
                format!(
                    "declare it (`interface {iname}` with its `can` lines) — or correct the spelling in `that does {iname}`"
                ),
                "a constraint is a promise about the argument; the promise names an interface that must exist".to_string(),
            )
        } else if matches!(ty, Type::Struct(_)) {
            (
                format!(
                    "the value's class `{}` does not do `{iname}` — the function's body will call `{iname}`'s methods on it, and this class has none of them guaranteed",
                    ty.display()
                ),
                format!(
                    "make the class keep the same promise (`class {} does {iname}`) — or pass a class that does {iname}",
                    ty.display()
                ),
                format!(
                    "with `does {iname}` the class has every method `{iname}` requires, so the body's calls on the value are real"
                ),
            )
        } else {
            (
                format!(
                    "a {} does not satisfy `{iname}` — {}",
                    ty.display(),
                    match iname {
                        "comparable" => "only numbers, decimals, and classes that do `comparable` can be ordered",
                        "addable" => "only numbers, decimals, text, and classes that do `addable` can be combined with `plus`",
                        _ => "the value must be a class that does the interface, or a built-in the operator table covers",
                    }
                ),
                format!(
                    "pass a value that satisfies `{iname}` here — {}",
                    if matches!(ty, Type::Text) && iname == "comparable" {
                        "text has no bigger/smaller order; compare its length (`size of …`) or the number the text stands for (`number from …`)".to_string()
                    } else {
                        format!("a number (for `{iname}`), or a class that does `{iname}`")
                    }
                ),
                format!(
                    "the function's body may call `{iname}`'s methods on this value — the argument must be something those methods exist for"
                ),
            )
        };
        let mut d = Diagnostic::error(
            "E0383",
            format!(
                "{what} needs a value that does `{iname}`, but got {}.",
                ty.display()
            ),
            got.span(),
        )
        .with_explanation(format!(
            "`takes … that does {iname}` is a promise about the argument: every call site passes a value that satisfies {iname}. {why}"
        ))
        .with_fix(fix)
        .with_fix_why(fix_why);
        if let Expr::Name { name, .. } = &got.expr {
            if let Some((sp, label)) = self.binding_label(&name.display(), "the value was made here") {
                d = d.with_label(sp, label);
            }
        }
        self.diags.push(d);
    }
}


fn e_binary(op: BinOp, left: &Expr, right: &Expr, span: Span) -> Expr {
    Expr::Binary {
        op,
        left: Box::new(left.clone()),
        right: Box::new(right.clone()),
        span,
    }
}

/// True when `t` names an undeclared structure/kind and is not an alias.
fn unknown_alias_ref(t: &Type, raw: &[(String, Type)]) -> Option<String> {
    match t {
        Type::Struct(name) => Some(name.clone()),
        Type::Kind(name) => Some(name.clone()),
        _ => None,
    }
    .filter(|name| !raw.iter().any(|(n, _)| n == name))
}

/// Built-in interface table (12.3): comparable = numeric; addable = number, decimal, text.
fn builtin_satisfies(iname: &str, ty: &Type) -> bool {
    match (iname, ty) {
        ("comparable", Type::Number | Type::Decimal | Type::NumericLit) => true,
        ("addable", Type::Number | Type::Decimal | Type::NumericLit | Type::Text) => true,
        _ => false,
    }
}

fn article_value(display: String) -> String {
    if display.starts_with("a ") || display.starts_with("an ") || display.ends_with("s") {
        display
    } else {
        format!("a {display} value")
    }
}

fn s_stmt_span(s: &Stmt) -> Span {
    match s {
        Stmt::Make { span, .. }
        | Stmt::Set { span, .. }
        | Stmt::Change { span, .. }
        | Stmt::If { span, .. }
        | Stmt::Stop { span }
        | Stmt::Next { span }
        | Stmt::GiveBack { span, .. }
        | Stmt::FailWith { span, .. }
        | Stmt::Attempt { span, .. }
        | Stmt::CheckThat { span, .. }
        | Stmt::TryMany { span, .. }
        | Stmt::Match { span, .. }
        | Stmt::ExprStmt { span, .. }
        | Stmt::StartTask { span, .. }
        | Stmt::Unsafe { span, .. }
        | Stmt::Within { span, .. }
        | Stmt::AtomicUpdate { span, .. }
        | Stmt::CompareAndExchange { span, .. }
        | Stmt::WaitForAllTasks { span } => *span,
        Stmt::Repeat(r) => *repeat_span(r),
    }
}

fn repeat_span(r: &Repeat) -> &Span {
    match r {
        Repeat::Count { span, .. } | Repeat::While { span, .. } | Repeat::ForEach { span, .. } => {
            span
        }
    }
}

fn body_gives_back(block: &ast::Block) -> bool {
    block.stmts.iter().any(|s| stmt_gives_back(s))
}

/// True when every path of the statement returns (E0360 handles missing cases, 7.12).
fn stmt_gives_back(s: &ast::Stmt) -> bool {
    match s {
        ast::Stmt::GiveBack { .. } | ast::Stmt::FailWith { .. } => true,
        // regions and unsafe blocks return when their body does
        ast::Stmt::Within { body, .. } | ast::Stmt::Unsafe { body, .. } => {
            body_gives_back(body)
        }
        // attempt with both tails returns when both return; missing otherwise falls through
        ast::Stmt::Attempt {
            tail:
                Some(ast::AttemptTail::IfItFails {
                    then_block,
                    otherwise,
                }),
            ..
        } => {
            body_gives_back(then_block) && otherwise.as_ref().map(body_gives_back).unwrap_or(false)
        }
        ast::Stmt::Attempt {
            tail: Some(ast::AttemptTail::As {
                block, otherwise, ..
            }),
            ..
        } => body_gives_back(block) && otherwise.as_ref().map(body_gives_back).unwrap_or(false),
        ast::Stmt::Match {
            arms, otherwise, ..
        } => {
            !arms.is_empty()
                && arms.iter().all(|(_, b)| body_gives_back(b))
                && otherwise.as_ref().map(body_gives_back).unwrap_or(true)
        }
        ast::Stmt::If {
            branches,
            otherwise,
            ..
        } => {
            !branches.is_empty()
                && branches.iter().all(|(_, b)| body_gives_back(b))
                && otherwise.as_ref().map(body_gives_back).unwrap_or(false)
        }
        _ => false,
    }
}

fn op_word(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "plus",
        BinOp::Sub => "minus",
        BinOp::Mul => "times",
        BinOp::Div => "divided by",
        BinOp::DivEvenly => "divided evenly by",
        BinOp::Rem => "remainder of",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::Equal => "equal to",
        BinOp::NotEqual => "not equal to",
        BinOp::Greater => "greater than",
        BinOp::Less => "less than",
        BinOp::AtLeast => "at least",
        BinOp::AtMost => "at most",
    }
}

/// Safe type under a C boundary type (17.2): number, decimal, text.
fn c_underlying(t: &Type) -> Type {
    match t {
        Type::CNumber => Type::Number,
        Type::CDecimal => Type::Decimal,
        Type::CString => Type::Text,
        other => other.clone(),
    }
}

fn is_c_boundary(t: &Type) -> bool {
    matches!(t, Type::CNumber | Type::CDecimal | Type::CString)
}

/// Compiler/runtime-owned C symbols an export may not claim.
fn reserved_c_symbol(symbol: &str) -> Option<&'static str> {
    match symbol {
        "lagom_free_string" => {
            Some("It is the string-release function every generated header declares")
        }
        "lagom_main" => Some("It is the generated program entry"),
        "lagom_library_init" => Some("It is the generated one-time registration body"),
        _ if symbol.starts_with("lagom_c_export_") => {
            Some("It is the generated C wrapper name for an export")
        }
        _ if symbol.starts_with("rt_") => Some("It is the Lagom runtime's C-function prefix"),
        _ => None,
    }
}

/// C/C++ keywords and leading underscores are reserved for exports.
fn c_keyword(name: &str) -> bool {
    lagom_ast::is_c_cpp_keyword(name)
}

/// Numeric unification: mixed number/decimal promotes; literals bend (S-3, R-15).
fn unify_numeric(a: &Type, b: &Type) -> Option<Type> {
    // C boundary types unify as their safe underlying type (17.2)
    let (a, b) = (c_underlying(a), c_underlying(b));
    let (a, b) = (&a, &b);
    match (a, b) {
        (Type::Error, _) | (_, Type::Error) => Some(Type::Error),
        (Type::Number, Type::Number) => Some(Type::Number),
        (Type::Decimal, Type::Decimal) => Some(Type::Decimal),
        (Type::NumericLit, other) | (other, Type::NumericLit) => {
            if other.is_numeric() {
                Some(if matches!(other, Type::NumericLit) {
                    Type::Number
                } else {
                    other.clone()
                })
            } else {
                None
            }
        }
        (Type::Number, Type::Decimal) | (Type::Decimal, Type::Number) => Some(Type::Decimal),
        _ if a == b => Some(a.clone()),
        _ => None,
    }
}

/// True when option `opt` holds a value of type `v` (R-6).
fn option_holds(opt: &Type, v: &Type) -> bool {
    match opt {
        Type::Option(inner) => matches!(v, Type::Option(_) | Type::NothingLit) || **inner == *v,
        _ => false,
    }
}

/// Value shapes comptime can embed (16.2): no classes or closures.
fn embeddable(t: &Type) -> bool {
    match t {
        Type::Number | Type::NumericLit | Type::Decimal | Type::Text | Type::Boolean => true,
        Type::List(e) => embeddable(e),
        Type::Map(k, v) => embeddable(k) && embeddable(v),
        Type::Pair(a, b) => embeddable(a) && embeddable(b),
        _ => false,
    }
}

fn same_key_type(map: &Type, key: &Type) -> bool {
    match map {
        Type::Map(k, _) => unify_numeric(k, key).is_some() || **k == *key,
        _ => false,
    }
}

fn map_key_display(map: &Type) -> String {
    match map {
        Type::Map(k, _) => k.display(),
        _ => "?".into(),
    }
}

fn unify_opt(a: Option<Type>, b: Type) -> Type {
    match a {
        None => b,
        Some(prev) => match unify_numeric(&prev, &b) {
            Some(u) => u,
            None if prev == b => prev,
            None => Type::Error,
        },
    }
}

fn numeric_or_same(want: &Type, got: &Type) -> bool {
    unify_numeric(want, got).is_some() || want == got
}

/// Did-you-mean candidates: containment plus edit distance, best first.
fn did_you_mean(name: &str, candidates: &[String]) -> Vec<String> {
    let lower = name.to_lowercase();
    let mut scored: Vec<(usize, &String)> = Vec::new();
    for c in candidates {
        let cl = c.to_lowercase();
        if cl == lower {
            continue; // exact match would not have been an error
        }
        let d = one_edit_distance(&lower, &cl);
        // containment only counts for names of at least 3 characters
        let containment =
            (cl.contains(&lower) || lower.contains(&cl)) && lower.chars().count() >= 3;
        // distance must stay below the typo's length so short names don't suggest nonsense
        let within_length = d < lower.chars().count();
        if containment || (d <= 2 && within_length) {
            scored.push((d, c));
        }
    }
    scored.sort();
    scored.dedup_by(|a, b| a.1 == b.1);
    scored.into_iter().map(|(_, c)| c.clone()).take(3).collect()
}

/// Optimal-string-alignment distance for name suggestions.
fn one_edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (al, bl) = (a.len(), b.len());
    if al == 0 {
        return bl;
    }
    if bl == 0 {
        return al;
    }
    let inf = al + bl;
    // DP rows padded with inf so transposition neighbours stay in bounds
    let mut d = vec![vec![inf; bl + 2]; al + 2];
    for (i, row) in d.iter_mut().enumerate().skip(1) {
        row[1] = i - 1;
    }
    for (j, cell) in d[1].iter_mut().enumerate().skip(1) {
        *cell = j - 1;
    }
    for i in 1..=al {
        for j in 1..=bl {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i + 1][j + 1] = (d[i][j] + cost).min(d[i + 1][j] + 1).min(d[i][j + 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i + 1][j + 1] = d[i + 1][j + 1].min(d[i - 1][j - 1] + 1);
            }
        }
    }
    d[al + 1][bl + 1]
}


#[cfg(test)]
mod tests {
    use super::*;
    use lagom_parser::parse;

    /// Parse and check; panic on errors.
    fn check_ok(src: &str) -> CheckedProgram {
        TEST_SRC.with(|s| *s.borrow_mut() = src.to_string());
        let (p, errs) = parse(src);
        assert!(
            errs.is_empty(),
            "parser rejected:\n{src}\n{}",
            errs.iter().map(render).collect::<Vec<_>>().join("\n")
        );
        let out = check(&p, src);
        assert_no_errors(src, &out.diags.items);
        out
    }

    /// Parse and check; expect a diagnostic with the given code.
    fn check_err(src: &str, code: &str) -> Vec<Diagnostic> {
        TEST_SRC.with(|s| *s.borrow_mut() = src.to_string());
        let (p, errs) = parse(src);
        let mut all = errs;
        let out = check(&p, src);
        all.extend(out.diags.items);
        assert!(
            all.iter().any(|d| d.code == code),
            "expected {code} for:\n{src}\ngot: {}",
            all.iter().map(render).collect::<Vec<_>>().join("\n")
        );
        all
    }

    fn render(d: &Diagnostic) -> String {
        let f =
            lagom_diagnostics::SourceFile::new("test.lagom", TEST_SRC.with(|s| s.borrow().clone()));
        lagom_diagnostics::render_student(&f, d)
    }


    /// `say greet who` splits into say(greet(who)); regression: nested call was untyped.
    #[test]
    fn effect_call_with_name_argument_splits_and_checks() {
        let out = check_ok(
            "function greet\n    takes text called name\n    returns a text\n    gives back \"Hello, {name}!\"\n\nmake who equal to \"bo\"\nsay greet who\n",
        );
        let last = out.items.last().expect("a statement");
        let CheckedItem::Stmt(s) = last else {
            panic!("expected a statement")
        };
        let CheckedStmtKind::ExprStmt { expr } = &s.kind else {
            panic!("expected an effect statement")
        };
        let Expr::Call(outer) = &expr.expr else {
            panic!("expected a call, got {:?}", expr.expr)
        };
        assert_eq!(outer.callee.display(), "say");
        let arg = outer.first.as_ref().expect("say takes the greeting");
        let Expr::Call(inner) = arg.expr.as_ref() else {
            panic!("the argument must be a checked call, got {:?}", arg.expr)
        };
        assert_eq!(inner.callee.display(), "greet");
        let inner_arg = inner.first.as_ref().expect("greet takes the name");
        let Expr::Name { name: n, .. } = inner_arg.expr.as_ref() else {
            panic!("expected the name argument")
        };
        assert_eq!(n.display(), "who");
    }

    /// Interpolation keeps the checked form of embedded calls (S-9).
    #[test]
    fn interpolation_keeps_checked_call_form() {
        let out = check_ok(
            "function greet\n    takes text called name\n    returns a text\n    gives back \"Hello, {name}!\"\n\nmake who equal to \"bo\"\nsay \"{greet who}\"\n",
        );
        let last = out.items.last().expect("a statement");
        let CheckedItem::Stmt(s) = last else {
            panic!("expected a statement")
        };
        let CheckedStmtKind::ExprStmt { expr } = &s.kind else {
            panic!("expected an effect statement")
        };
        let Expr::Call(outer) = &expr.expr else {
            panic!("expected a call")
        };
        assert_eq!(outer.callee.display(), "say");
        let arg = outer.first.as_ref().expect("the formatted text");
        let Expr::Interp { parts, .. } = arg.expr.as_ref() else {
            panic!("expected interpolation, got {:?}", arg.expr)
        };
        let has_call = parts
            .iter()
            .any(|p| matches!(p, ast::InterpPart::Expr(e) if matches!(e, Expr::Call(_))));
        assert!(
            has_call,
            "the interpolated call must stay a call: {parts:?}"
        );
    }

    /// `say square root of 16` splits into two checked calls.
    #[test]
    fn greedy_split_reaches_builtins() {
        let out = check_ok("use math\nsay square root of 16\n");
        let last = out.items.last().expect("a statement");
        let CheckedItem::Stmt(s) = last else {
            panic!("expected a statement")
        };
        let CheckedStmtKind::ExprStmt { expr } = &s.kind else {
            panic!("expected an effect statement")
        };
        let Expr::Call(outer) = &expr.expr else {
            panic!("expected a call")
        };
        assert_eq!(outer.callee.display(), "say");
        let arg = outer.first.as_ref().expect("the root");
        let Expr::Call(inner) = arg.expr.as_ref() else {
            panic!("expected nested call, got {:?}", arg.expr)
        };
        assert_eq!(inner.callee.display(), "square root");
    }

    /// `remainder of a and b` checks as the Rem operator.
    #[test]
    fn remainder_of_call_form_checks() {
        check_ok("make total equal to 7\nmake rest equal to remainder of total and 2\n");
        check_err(
            "make total equal to 7\nmake rest equal to remainder of total and \"x\"",
            "E0357",
        );
    }


    const SHAPE_PROGRAM: &str = "\
kind shape
    is a circle with radius of type number
    is a blank\n\
\nfunction describe
    takes shape called s
    returns text
    match s
        when a circle with radius r
            gives back \"round\"
        when blank
            gives back \"empty\"
\nmake f equal to a circle with radius 2
say describe f\n";

    #[test]
    fn kind_declares_and_matches() {
        check_ok(SHAPE_PROGRAM);
    }

    #[test]
    fn match_missing_variant_diagnoses() {
        let src = "kind shape\n    is a circle with radius of type number\n    is a blank\n\nfunction describe\n    takes shape called s\n    match s\n        when a circle with radius r\n            gives back \"round\"";
        check_err(src, "E0360");
    }

    #[test]
    fn variant_lit_unknown_name_and_missing_field() {
        check_err("make x equal to a circle with radius 2", "E0347");
        check_err(
            "kind shape\n    is a circle with radius of type number\nmake x equal to a circle",
            "E0368",
        );
    }

    #[test]
    fn option_types_check() {
        check_ok(
            "function head\n    takes text? called maybe\n    returns text?\n    gives back maybe\n\nmake m equal to first of a list of \"x\"\nsay m",
        );
        check_err("make bad equal to nothing plus 1", "E0357");
    }

    #[test]
    fn match_option_arms() {
        check_ok(
            "make m equal to first of a list of \"x\"\nmatch m\n    when nothing\n        say \"empty\"\n    when something with value v\n        say v",
        );
        check_err(
            "match 5\n    when something with value v\n        say v\n    otherwise\n        say \"other\"",
            "E0365",
        );
    }


    #[test]
    fn field_typos_suggest_the_closest_real_field() {
        let src = "class player\n    has score of type number\n    has name of type text\n\nmake p equal to a new player with score 0 and name \"bo\"\nsay scoer of p\n";
        let diags = check_err(src, "E0343");
        let page = diags
            .iter()
            .find(|d| d.code == "E0343")
            .map(render)
            .expect("the read diagnostic");
        assert!(
            page.contains("did you mean `score`?"),
            "the one-typo read suggests the real field:\n{page}"
        );
        assert!(
            page.contains("field closest in shape"),
            "the why names the type's field table:\n{page}"
        );
        let far =
            "class player\n    has score of type number\n\nmake p equal to a new player with score 0\nsay zzzz of p\n";
        let diags = check_err(far, "E0343");
        let page = diags
            .iter()
            .find(|d| d.code == "E0343")
            .map(render)
            .expect("the read diagnostic");
        assert!(
            !page.contains("did you mean"),
            "no suggestion when nothing is close enough:\n{page}"
        );
        let ctor = "class player\n    has score of type number\n\nmake p equal to a new player with scoer 0\n";
        let diags = check_err(ctor, "E0348");
        let page = diags
            .iter()
            .find(|d| d.code == "E0348")
            .map(render)
            .expect("the constructor diagnostic");
        assert!(
            page.contains("did you mean `score`?"),
            "the constructor suggests:\n{page}"
        );
    }

    #[test]
    fn pair_patterns_destructure() {
        // `a` is reserved, and an ExprStmt would greedily attach `plus` to `say` (R-4)
        check_ok(
            "make p equal to a pair of 1 and 2\nmatch p\n    when a pair of x and y\n        make total equal to x plus y\n        say total",
        );
    }

    #[test]
    fn lambdas_type_and_check() {
        check_ok("make double equal to taking n giving back n times 2\nmake raised equal to map a list of 1, 2 using double");
        check_ok("make raised equal to map a list of 1, 2 using it plus 5");
        check_ok("make passing equal to keep a list of 85, 40 where it is at least 80");
        check_ok("make total equal to combine a list of 1, 2 with start 0 using start plus it");
        check_err(
            "make broken thing equal to 5\nmake also broken equal to map a list of 1 using broken thing",
            "E0366",
        );
        check_err("make broken equal to map 5 using it plus 1", "E0370");
    }

    #[test]
    fn type_aliases_are_transparent() {
        check_ok("a type called score is a number\nmake s equal to 15 of type score\nsay s");
        check_ok(
            "a type called score is a number\na type called scores is a list of score\nmake xs equal to a list of 1, 2 of type scores\nsay size of xs",
        );
        check_ok(
            "a type called score is a number\n\nfunction total\n    takes score called s\n    returns a score\n    gives back s plus 1\n\nsay total 4",
        );
        check_ok(
            "a type called tally is a count\na type called count is a number\nmake t equal to 3 of type tally\nsay t",
        );
        check_ok(
            "a type called count is a number\na type called tally is a count\nmake t equal to 3 of type tally\nsay t",
        );
        check_ok(
            "a type called score is a number\nmake s equal to 2 of type score\nif s is greater than 1\n    say \"big\"",
        );
        check_err(
            "a type called score is a number\na type called score is a text",
            "E0371",
        );
        check_err(
            "structure player\n    has name of type text\n\na type called player is a number",
            "E0371",
        );
        check_err("a type called score is a score", "E0372");
        check_err(
            "a type called left is a right\na type called right is a left",
            "E0372",
        );
        check_err("a type called gem is a jewel", "E0373");
    }

    #[test]
    fn files_and_json_check() {
        check_ok(
            "use files\nuse json\nattempt write file \"hi\" at \"out.txt\" if it fails then\n    say problem\notherwise\n    say result\nmake data equal to a map from \"a\" to 1\nsay json text from data",
        );
        check_err("use files\nwrite file \"hi\" at \"out.txt\"", "E0302");
    }

    #[test]
    fn text_module_surface() {
        check_ok(
            "make parts equal to split \"a,b,c\" and \",\"\nsay size of parts\nmake joined equal to join parts\nsay contains \"hello\" and \"ell\"",
        );
    }

    // M1 spec-extract corpus (docs/13 §3/§4, 00 §7.12/§8.5/§11/§13.1).

    #[test]
    fn m1_corpus_kind_three_forms() {
        check_ok(SHAPE_PROGRAM);
        check_ok(
            "kind shape\n    is a circle with radius of type number\n    is a rectangle with width of type number and height of type number\n    is a blank\n\nfunction describe\n    takes shape called s\n    returns text\n    match s\n        when a circle with radius r\n            gives back \"round, {r}\"\n        when a rectangle with width w and height h\n            gives back \"boxy\"\n        when blank\n            gives back \"empty\"",
        );
    }

    #[test]
    fn m1_corpus_match_on_every_pattern_form() {
        check_ok("match 3\n    when 3\n        say \"three\"\n    when other\n        say other");
        check_ok(SHAPE_PROGRAM);
        check_ok(
            "make m equal to first of a list of \"x\"\nmatch m\n    when nothing\n        say \"empty\"\n    when something with value v\n        say v",
        );
        check_ok(
            "make p equal to a pair of 1 and 2\nmatch p\n    when a pair of x and y\n        make total equal to x plus y\n        say total",
        );
        check_ok(
            "match \"go\"\n    when \"stop\"\n        say \"halted\"\n    otherwise\n        say \"rolling\"",
        );
    }

    #[test]
    fn m1_corpus_exhaustiveness_names_missing_case() {
        let src = "kind shape\n    is a circle with radius of type number\n    is a blank\n\nfunction describe\n    takes shape called s\n    match s\n        when a circle with radius r\n            gives back \"round\"";
        let diags = check_err(src, "E0360");
        let shown = diags
            .iter()
            .map(|d| d.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            shown.contains("blank"),
            "missing case must be named: {shown}"
        );
        check_err(
            "make m equal to first of a list of \"x\"\nmatch m\n    when nothing\n        say \"empty\"",
            "E0360",
        );
    }

    #[test]
    fn m1_corpus_option_both_spellings_and_construction() {
        check_ok(
            "function head\n    takes a list of text called xs\n    returns a text or nothing\n    if size of xs is equal to 0\n        gives back nothing\n    gives back something with value \"head\"\n\nsay head of a list of \"a\"",
        );
        check_ok(
            "function head\n    takes a list of text called xs\n    returns text?\n    gives back nothing\n\nmake m equal to head of a list of \"a\"\nsay m",
        );
        check_err(
            "match 5\n    when something with value v\n        say v\n    otherwise\n        say \"other\"",
            "E0365",
        );
    }

    #[test]
    fn m1_corpus_flow_narrowing_and_say_printing() {
        check_ok(
            "make m equal to first of a list of \"x\"\nif m is nothing\n    say \"empty\"\notherwise\n    say \"first is {m}\"",
        );
        check_ok("make m equal to first of a list of \"x\"\nif m is something\n    say \"got one\"\notherwise\n    say \"none\"");
    }

    #[test]
    fn m1_corpus_lambdas_all_forms() {
        check_ok("function double\n    takes number called n\n    returns number\n    gives back n times 2\n\nmake raised equal to map a list of 1, 2 using double");
        check_ok("make raised equal to map a list of 1, 2 using it plus 5");
        check_ok("make raised equal to map a list of 1, 2 using taking n giving back n times 2");
        check_ok("make double equal to a function taking n\n    gives back n times 2\n\nmake raised equal to map a list of 1, 2 using double");
    }

    #[test]
    fn m1_corpus_combinators_with_labeled_start() {
        check_ok("make scores equal to a list of 85, 92, 78\nmake raised equal to map scores using it plus 5");
        check_ok("make scores equal to a list of 85, 92, 78\nmake passing equal to keep scores where it is at least 80");
        check_ok("make scores equal to a list of 85, 92, 78\nmake total equal to combine scores with start 0 using start plus it");
    }

    #[test]
    fn m1_corpus_files_all_operations() {
        check_ok(
            "use files\nattempt open file at \"data.txt\" if it fails then\n    say problem\notherwise\n    say result",
        );
        check_ok(
            "use files\nattempt write file \"a\" at \"b.txt\" if it fails then\n    say problem\notherwise\n    say result",
        );
        check_ok(
            "use files\nattempt append file \"a\" at \"b.txt\" if it fails then\n    say problem\notherwise\n    say result",
        );
        check_ok(
            "use files\nattempt delete file at \"b.txt\" if it fails then\n    say problem\notherwise\n    say result",
        );
        check_ok(
            "use files\nmake p equal to \"b.txt\"\nmake here equal to file exists at p\nmake big equal to file size at p\nsay here",
        );
        check_err("use files\nwrite file \"hi\" at \"out.txt\"", "E0302");
        check_err("use files\nsay open file at \"gone.txt\"", "E0302");
    }

    #[test]
    fn m1_corpus_json_round_trip() {
        // json parse input comes from a file: braces clash with interpolation
        check_ok(
            "use files\nuse json\nattempt open file at \"data.json\" if it fails then\n    say problem\notherwise\n    attempt json from result if it fails then\n        say problem\n    otherwise\n        say size of result\nmake data equal to a map from \"a\" to 1\nsay json text from data",
        );
        check_err("use json\nmake data equal to json from \"bad\"", "E0302");
    }

    #[test]
    fn m1_corpus_result_propagation_forms() {
        check_ok(
            "function risky\n    can fail\n    fail with \"boom\"\n\nattempt risky if it fails then\n    say problem\notherwise\n    say result",
        );
        check_ok(
            "function risky\n    can fail\n    fail with \"boom\"\n\nattempt risky as trouble\n    say trouble",
        );
        check_ok(
            "function risky\n    can fail\n    fail with \"boom\"\n\nfunction caller\n    can fail\n    attempt risky and pass the problem on\n\nattempt caller if it fails then\n    say problem\notherwise\n    say result",
        );
    }

    #[test]
    fn m1_corpus_error_kinds_are_ordinary_kinds() {
        // variant lines use the article form (7.12; docs/14 G-24)
        check_ok(
            "kind file problem\n    is a missing with path of type text\n    is a denied with path of type text\n\nfunction explain\n    takes file problem called p\n    returns text\n    match p\n        when a missing with path f\n            gives back \"no file at {f}\"\n        when a denied with path f\n            gives back \"denied: {f}\"",
        );
    }

    #[test]
    fn m1_corpus_call_grammar_suffix_order() {
        check_ok("make big ones equal to keep a list of \"aaaa\", \"b\" where size of it is greater than 2");
        check_ok("make raised equal to map a list of 1, 2 using it plus 5\nmake doubled equal to map raised using taking n giving back n times 2");
        check_err("make it equal to 5", "E0208");
    }

    #[test]
    fn m1_corpus_diagnostic_surface_covers_new_features() {
        check_err(
            "match 5\n    when \"five\"\n        say \"five\"\n    otherwise\n        say \"other\"",
            "E0362",
        );
        check_err(
            "kind shape\n    is a circle with radius of type number\nmake s equal to a circle with radius 1\nmatch s\n    when circle\n        say \"round\"",
            "E0363",
        );
        check_err(
            "kind shape\n    is a circle with radius of type number\nmake s equal to a circle with radius 1\nmatch s\n    when a circle with diameter d\n        say d",
            "E0364",
        );
        check_err(
            "kind shape\n    is a circle with radius of type number\nmake s equal to a circle with radius 1\nmatch s\n    when a triangle with side t\n        say t",
            "E0367",
        );
        check_err(
            "kind shape\n    is a circle with radius of type number\nmake s equal to a triangle with side 1",
            "E0347",
        );
        check_err(
            "kind shape\n    is a circle with radius of type number\nmake s equal to a circle",
            "E0368",
        );
        check_err(
            "make broken thing equal to 5\nmake also broken equal to map a list of 1 using broken thing",
            "E0366",
        );
        check_err("make broken equal to map 5 using it plus 1", "E0370");
    }

    thread_local! {
        static TEST_SRC: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }

    fn assert_no_errors(src: &str, diags: &[Diagnostic]) {
        let errs: Vec<Diagnostic> = diags
            .iter()
            .filter(|d| d.severity == lagom_diagnostics::Severity::Error)
            .cloned()
            .collect();
        assert!(
            errs.is_empty(),
            "expected clean check for:\n{src}\ngot:\n{}",
            errs.iter().map(render).collect::<Vec<_>>().join("\n")
        );
    }


    #[test]
    fn bindings_resolve_and_multiword_names_work() {
        check_ok("make top score equal to 10\nsay top score");
        check_ok("make changing total equal to 0\nset total to 5\nincrease total by 2");
    }

    #[test]
    fn greedy_split_callee_arg() {
        check_ok("\nfunction greet\n    takes text called name\n    say name\n\nmake name equal to \"bo\"\ngreet name");
    }

    #[test]
    fn unknown_name_diagnoses() {
        check_err("say scoer", "E0344");
    }

    /// 2-letter unknown names get no containment suggestion; typos still suggest (M2).
    #[test]
    fn short_unknown_names_get_no_false_suggestion() {
        let diags = check_err("make split equal to \"a, b\"\nsay it", "E0344");
        let e = diags.iter().find(|d| d.code == "E0344").expect("E0344");
        assert!(
            e.fix.is_none(),
            "no misleading suggestion, got: {:?}",
            e.fix
        );
        let diags = check_err("make score equal to 1\nsay scoer", "E0344");
        let e = diags.iter().find(|d| d.code == "E0344").expect("E0344");
        assert!(
            e.fix.as_deref().unwrap_or_default().contains("score"),
            "suggests the real name: {:?}",
            e.fix
        );
    }

    #[test]
    fn prefix_name_clash_rejected_at_declaration() {
        check_err("make top equal to 1\nmake top score equal to 2", "E0331");
    }

    #[test]
    fn exact_redeclaration_diagnoses() {
        check_err("make x equal to 1\nmake x equal to 2", "E0330");
    }


    #[test]
    fn immutable_rebind_diagnoses() {
        check_err("make score equal to 10\nset score to 5", "E0339");
    }
    #[test]
    fn mutable_targets_pass() {
        check_ok("make changing score equal to 10\nset score to 5");
    }

    #[test]
    fn change_needs_numbers() {
        check_err("make changing t equal to \"hi\"\nincrease t by 1", "E0334");
    }


    #[test]
    fn number_is_the_literal_default() {
        let src = "make x equal to 5";
        let out = check_ok(src);
        match &out.items[0] {
            CheckedItem::Stmt(s) => match &s.kind {
                CheckedStmtKind::Make { value, .. } => assert!(matches!(value.ty, Type::Number)),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn literal_unifies_with_decimal_context() {
        check_ok("make scores equal to a list of 1.5, 0\nsay size of scores");
    }

    #[test]
    fn division_promotes_to_decimal() {
        let out = check_ok("make half equal to 5 divided by 2");
        match &out.items[0] {
            CheckedItem::Stmt(s) => match &s.kind {
                CheckedStmtKind::Make { value, .. } => assert!(matches!(value.ty, Type::Decimal)),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mixed_arithmetic_promotes() {
        check_ok("make x equal to 1 plus 2.5");
    }

    #[test]
    fn annotated_number_receiving_text_diagnoses() {
        check_err("make n equal to \"hi\" of type number", "E0360");
    }

    #[test]
    fn text_plus_text_concatenates() {
        check_ok("make greeting equal to \"Hello, \" plus \"world\"");
        check_err("make bad equal to \"age: \" plus 5", "E0357");
    }

    #[test]
    fn decimal_to_number_is_not_implicit() {
        check_err(
            "\nfunction f\n    returns a number\n    gives back 1.5",
            "E0360",
        );
    }

    #[test]
    fn returns_inferred_when_absent() {
        check_ok("\nfunction count down\n    takes number called n\n    if n is at most 0\n        gives back 0\n    gives back count down n minus 1");
    }


    #[test]
    fn no_truthiness_for_text() {
        let errs = check_err(
            "make name equal to \"bo\"\nif name\n    say \"yes\"",
            "E0358",
        );
        let d = errs.iter().find(|d| d.code == "E0358").unwrap();
        assert!(
            d.fix.is_some(),
            "the teaching diagnostic suggests the size comparison"
        );
    }

    #[test]
    fn boolean_ops_strictly_boolean() {
        check_ok("if true and false or true\n    say \"y\"");
        check_err("if 1 and 2\n    say \"y\"", "E0358");
    }

    #[test]
    fn equality_needs_same_types() {
        check_err("if \"a\" is equal to 1\n    say \"no\"", "E0355");
    }

    #[test]
    fn structural_equality_of_collections_types() {
        check_ok("make a equal to a list of 1, 2\nmake b equal to a list of 1, 2\nif a is equal to b\n    say \"same\"");
    }

    #[test]
    fn ordering_needs_numbers() {
        check_err("if \"a\" is greater than \"b\"\n    say \"no\"", "E0356");
    }


    #[test]
    fn first_of_list_is_option() {
        check_ok("make scores equal to a list of 1, 2\nmake maybe equal to first of scores\nif maybe is nothing\n    say \"empty\"\notherwise\n    say maybe");
    }

    #[test]
    fn nothing_against_plain_value_diagnoses() {
        check_err(
            "make n equal to 5\nif n is nothing\n    say \"no\"",
            "E0355",
        );
    }

    #[test]
    fn is_something_works() {
        check_ok("make maybe equal to first of a list of \"x\"\nif maybe is something\n    say \"got one\"");
    }


    #[test]
    fn list_element_mismatch_diagnoses() {
        check_err("make things equal to a list of 1, \"a\"", "E0346");
    }

    #[test]
    fn struct_roundtrip() {
        check_ok("structure player\n    has name of type text\n    has score of type number\n\nmake p equal to a player with name \"bo\" and score 0\nsay name of p\nmake changing ps equal to a list of p\nset first of ps to p");
    }

    #[test]
    fn unknown_field_diagnoses() {
        check_err("structure player\n    has name of type text\n\nmake p equal to a player with nick \"bo\"", "E0348");
    }

    #[test]
    fn missing_field_diagnoses() {
        check_err("structure player\n    has name of type text\n    has score of type number\n\nmake p equal to a player with name \"bo\"", "E0349");
    }

    #[test]
    fn field_write_on_wrong_type_diagnoses() {
        check_err("make n equal to 5\nset n of p to 1", "E0343");
    }


    #[test]
    fn call_arity_and_types() {
        check_ok("\nfunction add\n    takes number called a\n    takes number called b\n    returns a number\n    gives back a plus b\n\nsay add 2 and 3");
        check_err("\nfunction add\n    takes number called a\n    returns a number\n    gives back a\n\nsay add 2 and 3", "E0354");
    }

    #[test]
    fn recursion_resolves_file_relative() {
        check_ok("\nfunction count down\n    takes number called n\n    if n is at most 0\n        gives back 0\n    gives back count down n minus 1");
    }

    #[test]
    fn unhandled_can_fail_call_is_compile_error() {
        check_err("\nfunction divide\n    takes number called top\n    takes number called bottom\n    returns a number\n    can fail\n    gives back top divided by bottom\n\nsay divide 10 and 0", "E0302");
    }

    #[test]
    fn attempt_handles_can_fail() {
        check_ok("\nfunction divide\n    takes number called top\n    takes number called bottom\n    returns a decimal\n    can fail\n    if bottom is equal to 0\n        fail with \"cannot divide by zero\"\n    gives back top divided by bottom\n\nattempt divide 10 and 0 if it fails then\n    say problem\notherwise\n    say result");
    }

    #[test]
    fn as_binding_and_propagation() {
        check_ok("\nfunction divide\n    takes number called top\n    takes number called bottom\n    returns a decimal\n    can fail\n    gives back top divided by bottom\n\nattempt divide 1 and 2 as problem\n    say problem");
        check_err("\nfunction divide\n    takes number called top\n    returns a decimal\n    can fail\n    gives back top\n\nfunction inner\n    attempt divide 1 and 2 and pass the problem on", "E0332");
    }

    #[test]
    fn bare_attempt_needs_can_fail_function() {
        check_err("\nfunction divide\n    takes number called top\n    returns a number\n    can fail\n    gives back top\n\nmake x equal to attempt divide 1 and 2", "E0332");
    }

    #[test]
    fn fail_with_needs_can_fail() {
        check_err("function f\n    fail with \"no\"", "E0337");
        check_ok("function f\n    can fail\n    fail with \"yes\"");
    }

    #[test]
    fn returns_contract() {
        check_err("\nfunction f\n    returns a number", "E0333");
        check_err("gives back 1", "E0336");
    }

    #[test]
    fn conversion_can_fail_and_types() {
        check_ok("make answer equal to ask \"n?\"\nattempt number from answer if it fails then\n    say \"not a number\"\notherwise\n    say result");
        check_err(
            "make answer equal to ask \"n?\"\nmake n equal to number from answer",
            "E0302",
        );
        check_err("make n equal to number from 5", "E0359");
    }


    #[test]
    fn all_three_loop_forms_check() {
        check_ok("repeat 3 times\n    say \"hi\"");
        check_ok(
            "make changing n equal to 3\nrepeat while n is greater than 0\n    decrease n by 1",
        );
        check_ok("make things equal to a list of 1, 2\nrepeat for each item, position in things\n    say position");
    }

    #[test]
    fn loop_var_scopes() {
        check_ok("make things equal to a list of 1\nrepeat for each item in things\n    say item");
        check_err(
            "make things equal to a list of 1\nrepeat for each item in things\n    increase item by 1",
            "E0339",
        );
    }

    #[test]
    fn for_each_needs_a_list() {
        check_err("repeat for each item in 5\n    say item", "E0338");
    }

    #[test]
    fn stop_next_need_a_loop() {
        check_err("stop", "E0335");
        check_err("next", "E0335");
        check_ok("repeat 3 times\n    stop");
        check_ok("repeat 3 times\n    next");
    }

    #[test]
    fn check_that_needs_boolean() {
        check_ok("test \"math\"\n    check that 2 plus 2 is equal to 4");
        check_err("\ntest \"bad\"\n    check that 5", "E0358");
    }


    #[test]
    fn math_requires_use() {
        check_err("say square root of 16", "E0353");
        check_ok("use math\nsay square root of 16");
        check_ok("use math for square root\nsay square root of 16");
    }

    #[test]
    fn unknown_module_diagnoses() {
        check_err("use rocket", "E0340");
    }

    #[test]
    fn random_from_two_numbers() {
        check_ok("make roll equal to random from 1 to 6");
        check_err("make roll equal to random from 1", "E0354");
    }

    #[test]
    fn interpolation_checks_inner_exprs() {
        check_ok("make name equal to \"bo\"\nsay \"hello {name}, you have {2 plus 3} points\"");
        check_err("make name equal to \"bo\"\nsay \"hello {nope}\"", "E0344");
    }

    #[test]
    fn shadowing_attempt_names_lints() {
        let out = check_ok(
            "\nfunction divide\n    takes number called top\n    returns a decimal\n    can fail\n    gives back top\n\nattempt divide 1 as problem\n    make problem equal to \"x\"\n    say problem\notherwise\n    make result equal to 1\n    say result",
        );
        assert!(
            out.diags.items.iter().any(|d| d.code == "W0332"),
            "expected the shadow lint"
        );
    }
}

/// G-22: true when `e` is a call with exactly one positional arg and nothing else.
fn is_single_arg_call(e: &Expr) -> bool {
    match e {
        Expr::Call(c) => {
            c.first.is_some()
                && c.preps.is_empty()
                && c.and_args.is_empty()
                && c.with_args.is_empty()
                && c.using_arg.is_none()
                && c.where_expr.is_none()
        }
        Expr::Group { inner, .. } => is_single_arg_call(inner),
        _ => false,
    }
}

/// G-22: strip a wrongly attached using/where suffix from an and-arg (R-3).
fn and_arg_with_suffix(e: &Expr) -> Option<(Expr, Option<Box<Expr>>, Option<Box<Expr>>)> {
    let Expr::Call(c) = e else { return None };
    if c.first.is_some() || !c.preps.is_empty() || !c.and_args.is_empty() || !c.with_args.is_empty()
    {
        return None;
    }
    if c.using_arg.is_none() && c.where_expr.is_none() {
        return None;
    }
    if c.callee.words.len() != 1 {
        return None;
    }
    Some((
        Expr::Name {
            name: c.callee.clone(),
            span: c.callee.span,
        },
        c.using_arg.clone(),
        c.where_expr.clone(),
    ))
}
/// Class that owns this method, if any.
fn method_callee_class(cx: &Checker<'_>, callee: &str) -> Option<String> {
    if !callee.starts_with("method ") {
        return None;
    }
    let rest = &callee["method ".len()..];
    let (cname, mname) = rest.split_once(' ')?;
    let cls = cx.classes.get(cname)?;
    let _ = mname;
    let _ = cls;
    Some(cname.to_string())
}

impl Checker<'_> {
    /// Resolve `method <c> <m>` through the base chain (10.5).
    fn resolve_inherited_method(&self, cname: &str, mname: &str) -> Option<String> {
        let mut cur = cname.to_string();
        let mut hops = 0usize;
        loop {
            let owner = format!("method {cur} {mname}");
            if self.functions.contains_key(&owner) {
                return Some(owner);
            }
            match self.class_base.get(&cur) {
                Some((base, _)) if hops <= self.class_base.len() => {
                    cur = base.clone();
                    hops += 1;
                }
                _ => return None,
            }
        }
    }

    /// Is `base` an ancestor of `derived` (or the same class)?
    fn is_base_of(&self, base: &str, derived: &str) -> bool {
        let mut cur = derived;
        let mut hops = 0usize;
        while hops <= self.class_base.len() {
            if cur == base {
                return true;
            }
            match self.class_base.get(cur) {
                Some((b, _)) => cur = b,
                None => return false,
            }
            hops += 1;
        }
        false
    }
}

/// Method dispatch guard: callee is a method and receiver has that class's type.
fn is_method_call(cx: &Checker<'_>, callee: &str, receiver: Option<&Type>) -> bool {
    let Some(cname) = method_callee_class(cx, callee) else {
        return false;
    };
    match receiver {
        None => true,
        Some(Type::Struct(s)) => *s == cname || cx.classes.contains_key(s),
        Some(Type::Error) => true,
        Some(_) => false,
    }
}

/// Round `value` up to a multiple of `align` (power of two).
fn round_up(value: i64, align: i64) -> i64 {
    if align <= 1 {
        value
    } else {
        ((value + align - 1) / align) * align
    }
}

/// Integer value of a literal, including a negated literal.
fn int_literal_value(e: &Expr) -> Option<i128> {
    match e {
        Expr::Int { value, .. } => Some(*value as i128),
        Expr::Neg { inner, .. } => match inner.as_ref() {
            Expr::Int { value, .. } => Some(-(*value as i128)),
            _ => None,
        },
        _ => None,
    }
}

pub fn expr_span(e: &Expr) -> Span {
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
        | Expr::StructLit { span, .. }
        | Expr::VariantLit { span, .. }
        | Expr::SomeValue { span, .. }
        | Expr::Lambda { span, .. }
        | Expr::AttemptExpr { span, .. }
        | Expr::Allocate { span, .. }
        | Expr::RawStore { span, .. }
        | Expr::ReinterpretPointer { span, .. }
        | Expr::AtomicNew { span, .. }
        | Expr::AtomicLoad { span, .. }
        | Expr::AtomicStore { span, .. }
        | Expr::ChannelLit { span, .. } => *span,
        Expr::Call(c) => c.span,
    }
}

#[cfg(test)]
mod coverage_sema_unit {
    use super::*;
    use lagom_diagnostics::Severity;
    use lagom_parser::parse;

    fn analyze(src: &str) -> (CheckedProgram, Vec<Diagnostic>) {
        let (p, perrs) = parse(src);
        assert!(
            perrs.is_empty(),
            "parse errors for:\n{src}\n{:?}",
            perrs
                .iter()
                .map(|d| (d.code, d.message.clone()))
                .collect::<Vec<_>>()
        );
        let out = check(&p, src);
        let diags = out.diags.items.clone();
        (out, diags)
    }

    fn valid(src: &str) -> CheckedProgram {
        let (out, diags) = analyze(src);
        let errors: Vec<(&str, String)> = diags
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error))
            .map(|d| (d.code, d.message.clone()))
            .collect();
        assert!(
            errors.is_empty(),
            "expected a valid program:\n{src}\ngot: {errors:?}"
        );
        out
    }

    fn diagnostics(src: &str) -> Vec<Diagnostic> {
        analyze(src).1
    }

    fn expect_error(src: &str, code: &str) -> Diagnostic {
        let diags = diagnostics(src);
        let all: Vec<&str> = diags.iter().map(|d| d.code).collect();
        diags
            .into_iter()
            .find(|d| d.code == code)
            .unwrap_or_else(|| panic!("expected {code} for:\n{src}\ngot: {all:?}"))
    }

    fn error_count(src: &str, code: &str) -> usize {
        diagnostics(src)
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error) && d.code == code)
            .count()
    }

    fn make_type(src: &str, name: &str) -> Type {
        let out = valid(src);
        for item in out.items.iter().rev() {
            if let CheckedItem::Stmt(s) = item {
                if let CheckedStmtKind::Make { name: n, value, .. } = &s.kind {
                    if n == name {
                        return value.ty.clone();
                    }
                }
            }
        }
        panic!("no make named `{name}` in:\n{src}");
    }

    fn name(words: &str) -> Name {
        Name {
            words: words.split_whitespace().map(String::from).collect(),
            span: Span::default(),
        }
    }


    #[test]
    fn cov_type_display_primitives() {
        assert_eq!(Type::Number.display(), "number");
        assert_eq!(Type::Decimal.display(), "decimal");
        assert_eq!(Type::Text.display(), "text");
        assert_eq!(Type::Boolean.display(), "boolean");
        assert_eq!(Type::NothingLit.display(), "nothing");
        assert_eq!(Type::NumericLit.display(), "number");
        assert_eq!(Type::Failure.display(), "a failure value");
        assert_eq!(Type::Anything.display(), "anything");
        assert_eq!(Type::CNumber.display(), "C number");
        assert_eq!(Type::CDecimal.display(), "C decimal");
        assert_eq!(Type::CString.display(), "C string");
        assert_eq!(Type::Struct("player".into()).display(), "player");
        assert_eq!(Type::Kind("shape".into()).display(), "shape");
        assert_eq!(Type::Iface("printable".into()).display(), "anything that does printable");
        assert_eq!(
            Type::Error.display(),
            "an unknown type (because of an earlier error)"
        );
    }

    #[test]
    fn cov_type_display_composites() {
        assert_eq!(
            Type::List(Box::new(Type::Number)).display(),
            "a list of number"
        );
        assert_eq!(
            Type::Channel(Box::new(Type::Text)).display(),
            "a channel of text"
        );
        assert_eq!(
            Type::Map(Box::new(Type::Text), Box::new(Type::Number)).display(),
            "a map from text to number"
        );
        assert_eq!(
            Type::Map(
                Box::new(Type::Text),
                Box::new(Type::List(Box::new(Type::Number)))
            )
            .display(),
            "a map from text to a list of number"
        );
        assert_eq!(
            Type::Pair(Box::new(Type::Number), Box::new(Type::Text)).display(),
            "a pair of number and text"
        );
        assert_eq!(
            Type::Option(Box::new(Type::Text)).display(),
            "a text or nothing"
        );
        assert_eq!(
            Type::Function(vec![Type::Number, Type::Text], Box::new(Type::Boolean)).display(),
            "a function from number and text to boolean"
        );
        assert_eq!(
            Type::Function(vec![Type::Number], Box::new(Type::Number)).display(),
            "a function from number to number"
        );
    }

    #[test]
    fn cov_type_from_type_expr_all_variants() {
        assert_eq!(Type::from(&TypeExpr::Number), Type::Number);
        assert_eq!(Type::from(&TypeExpr::Decimal), Type::Decimal);
        assert_eq!(Type::from(&TypeExpr::Text), Type::Text);
        assert_eq!(Type::from(&TypeExpr::Boolean), Type::Boolean);
        assert_eq!(Type::from(&TypeExpr::CNumber), Type::CNumber);
        assert_eq!(Type::from(&TypeExpr::CDecimal), Type::CDecimal);
        assert_eq!(Type::from(&TypeExpr::CString), Type::CString);
        assert_eq!(
            Type::from(&TypeExpr::List(Box::new(TypeExpr::Number))),
            Type::List(Box::new(Type::Number))
        );
        assert_eq!(
            Type::from(&TypeExpr::Channel(Box::new(TypeExpr::Text))),
            Type::Channel(Box::new(Type::Text))
        );
        assert_eq!(
            Type::from(&TypeExpr::Map(
                Box::new(TypeExpr::Text),
                Box::new(TypeExpr::Number)
            )),
            Type::Map(Box::new(Type::Text), Box::new(Type::Number))
        );
        assert_eq!(
            Type::from(&TypeExpr::Pair(
                Box::new(TypeExpr::Number),
                Box::new(TypeExpr::Text)
            )),
            Type::Pair(Box::new(Type::Number), Box::new(Type::Text))
        );
        assert_eq!(
            Type::from(&TypeExpr::OptionT(Box::new(TypeExpr::Text))),
            Type::Option(Box::new(Type::Text))
        );
        assert_eq!(
            Type::from(&TypeExpr::User(name("shape"))),
            Type::Struct("shape".into())
        );
        assert_eq!(Type::from(&TypeExpr::TypeParam { iface: None }), Type::Anything);
        assert_eq!(
            Type::from(&TypeExpr::TypeParam {
                iface: Some(("drawable".into(), Span::default()))
            }),
            Type::Iface("drawable".into())
        );
        assert_eq!(Type::from(&TypeExpr::Inferred), Type::Error);
    }

    #[test]
    fn cov_is_numeric_variants() {
        for t in [
            Type::Number,
            Type::Decimal,
            Type::NumericLit,
            Type::CNumber,
            Type::CDecimal,
        ] {
            assert!(t.is_numeric(), "{} should be numeric", t.display());
        }
        for t in [
            Type::Text,
            Type::Boolean,
            Type::NothingLit,
            Type::CString,
            Type::Failure,
            Type::Error,
            Type::Anything,
        ] {
            assert!(!t.is_numeric(), "{} should not be numeric", t.display());
        }
    }

    #[test]
    fn cov_unify_numeric_matrix() {
        let cases: &[(Type, Type, Option<Type>)] = &[
            (Type::Number, Type::Number, Some(Type::Number)),
            (Type::Decimal, Type::Decimal, Some(Type::Decimal)),
            (Type::Number, Type::Decimal, Some(Type::Decimal)),
            (Type::Decimal, Type::Number, Some(Type::Decimal)),
            (Type::NumericLit, Type::NumericLit, Some(Type::Number)),
            (Type::NumericLit, Type::Number, Some(Type::Number)),
            (Type::Number, Type::NumericLit, Some(Type::Number)),
            (Type::NumericLit, Type::Decimal, Some(Type::Decimal)),
            (Type::Decimal, Type::NumericLit, Some(Type::Decimal)),
            (Type::CNumber, Type::Number, Some(Type::Number)),
            (Type::CNumber, Type::CDecimal, Some(Type::Decimal)),
            (Type::CString, Type::Text, Some(Type::Text)),
            (Type::CString, Type::Number, None),
            (Type::Error, Type::Text, Some(Type::Error)),
            (Type::Text, Type::Error, Some(Type::Error)),
            (Type::Number, Type::Text, None),
            (Type::Boolean, Type::Boolean, Some(Type::Boolean)),
            (
                Type::List(Box::new(Type::Number)),
                Type::List(Box::new(Type::Number)),
                Some(Type::List(Box::new(Type::Number))),
            ),
        ];
        for (a, b, want) in cases {
            assert_eq!(
                unify_numeric(a, b),
                *want,
                "unify_numeric({}, {})",
                a.display(),
                b.display()
            );
        }
    }

    #[test]
    fn cov_numeric_or_same_rules() {
        assert!(numeric_or_same(&Type::Number, &Type::NumericLit));
        assert!(numeric_or_same(&Type::Decimal, &Type::Number));
        assert!(numeric_or_same(&Type::Text, &Type::Text));
        assert!(!numeric_or_same(&Type::Text, &Type::Number));
        assert!(!numeric_or_same(&Type::Boolean, &Type::Number));
        assert!(numeric_or_same(
            &Type::List(Box::new(Type::Number)),
            &Type::List(Box::new(Type::Number))
        ));
    }

    #[test]
    fn cov_option_holds_rules() {
        assert!(option_holds(&Type::Option(Box::new(Type::Number)), &Type::Number));
        assert!(option_holds(
            &Type::Option(Box::new(Type::Number)),
            &Type::Option(Box::new(Type::Number))
        ));
        assert!(option_holds(&Type::Option(Box::new(Type::Text)), &Type::NothingLit));
        assert!(!option_holds(&Type::Option(Box::new(Type::Number)), &Type::Text));
        assert!(!option_holds(&Type::Number, &Type::Number));
        assert!(!option_holds(&Type::NothingLit, &Type::NothingLit));
    }

    #[test]
    fn cov_embeddable_rules() {
        for t in [
            Type::Number,
            Type::NumericLit,
            Type::Decimal,
            Type::Text,
            Type::Boolean,
            Type::List(Box::new(Type::Number)),
            Type::Map(Box::new(Type::Text), Box::new(Type::Number)),
            Type::Pair(Box::new(Type::Number), Box::new(Type::Text)),
            Type::List(Box::new(Type::Map(
                Box::new(Type::Text),
                Box::new(Type::Pair(Box::new(Type::Number), Box::new(Type::Boolean))),
            ))),
        ] {
            assert!(embeddable(&t), "{} should be embeddable", t.display());
        }
        for t in [
            Type::NothingLit,
            Type::Option(Box::new(Type::Number)),
            Type::Channel(Box::new(Type::Number)),
            Type::Struct("player".into()),
            Type::Kind("shape".into()),
            Type::Function(vec![Type::Number], Box::new(Type::Number)),
            Type::Iface("printable".into()),
            Type::CNumber,
            Type::Failure,
            Type::Error,
            Type::Anything,
        ] {
            assert!(!embeddable(&t), "{} should not be embeddable", t.display());
        }
    }

    #[test]
    fn cov_same_key_type_and_display() {
        let map_text = Type::Map(Box::new(Type::Text), Box::new(Type::Number));
        let map_num = Type::Map(Box::new(Type::Number), Box::new(Type::Text));
        assert!(same_key_type(&map_text, &Type::Text));
        assert!(!same_key_type(&map_text, &Type::Number));
        assert!(same_key_type(&map_num, &Type::NumericLit));
        assert!(same_key_type(&map_num, &Type::Decimal));
        assert!(!same_key_type(&Type::Text, &Type::Text));
        assert_eq!(map_key_display(&map_text), "text");
        assert_eq!(map_key_display(&map_num), "number");
        assert_eq!(map_key_display(&Type::List(Box::new(Type::Number))), "?");
    }

    #[test]
    fn cov_unify_opt_rules() {
        assert_eq!(unify_opt(None, Type::Number), Type::Number);
        assert_eq!(
            unify_opt(Some(Type::Number), Type::NumericLit),
            Type::Number
        );
        assert_eq!(
            unify_opt(Some(Type::Number), Type::Decimal),
            Type::Decimal
        );
        assert_eq!(unify_opt(Some(Type::Text), Type::Text), Type::Text);
        assert_eq!(unify_opt(Some(Type::Text), Type::Number), Type::Error);
        assert_eq!(
            unify_opt(Some(Type::Option(Box::new(Type::Number))), Type::NothingLit),
            Type::Error
        );
    }

    #[test]
    fn cov_article_value_rules() {
        assert_eq!(article_value("number".into()), "a number value");
        assert_eq!(article_value("decimal".into()), "a decimal value");
        assert_eq!(article_value("text".into()), "a text value");
        assert_eq!(article_value("a list of numbers".into()), "a list of numbers");
        assert_eq!(article_value("an error".into()), "an error");
        assert_eq!(article_value("numbers".into()), "numbers");
    }

    #[test]
    fn cov_c_underlying_and_boundary() {
        assert_eq!(c_underlying(&Type::CNumber), Type::Number);
        assert_eq!(c_underlying(&Type::CDecimal), Type::Decimal);
        assert_eq!(c_underlying(&Type::CString), Type::Text);
        assert_eq!(c_underlying(&Type::Text), Type::Text);
        assert_eq!(
            c_underlying(&Type::List(Box::new(Type::CNumber))),
            Type::List(Box::new(Type::CNumber))
        );
        assert!(is_c_boundary(&Type::CNumber));
        assert!(is_c_boundary(&Type::CDecimal));
        assert!(is_c_boundary(&Type::CString));
        assert!(!is_c_boundary(&Type::Number));
        assert!(!is_c_boundary(&Type::Text));
    }

    #[test]
    fn cov_reserved_c_symbol_table() {
        for s in [
            "lagom_free_string",
            "lagom_main",
            "lagom_library_init",
            "lagom_c_export_0",
            "lagom_c_export_anything",
            "rt_init_once",
            "rt_say",
            "rt_",
        ] {
            assert!(reserved_c_symbol(s).is_some(), "`{s}` must be reserved");
        }
        for s in ["add", "lagom_add", "lagom", "rt", "my_rt_thing", "lagom_c_"] {
            assert!(reserved_c_symbol(s).is_none(), "`{s}` must be allowed");
        }
    }

    #[test]
    fn cov_c_keyword_table() {
        for k in [
            "int", "char", "while", "const", "nullptr", "true", "export", "double",
            "struct", "template", "class",
        ] {
            assert!(c_keyword(k), "`{k}` is a C/C++ keyword");
        }
        for k in ["number", "lagom", "add", "Class", "INT", "mine"] {
            assert!(!c_keyword(k), "`{k}` is not a C/C++ keyword");
        }
    }

    #[test]
    fn cov_builtin_satisfies_rules() {
        assert!(builtin_satisfies("comparable", &Type::Number));
        assert!(builtin_satisfies("comparable", &Type::Decimal));
        assert!(builtin_satisfies("comparable", &Type::NumericLit));
        assert!(!builtin_satisfies("comparable", &Type::Text));
        assert!(!builtin_satisfies("comparable", &Type::Boolean));
        assert!(builtin_satisfies("addable", &Type::Number));
        assert!(builtin_satisfies("addable", &Type::Decimal));
        assert!(builtin_satisfies("addable", &Type::NumericLit));
        assert!(builtin_satisfies("addable", &Type::Text));
        assert!(!builtin_satisfies("addable", &Type::Boolean));
        assert!(!builtin_satisfies("printable", &Type::Text));
        assert!(!builtin_satisfies("comparable", &Type::CNumber));
    }

    #[test]
    fn cov_op_word_all_operators() {
        assert_eq!(op_word(BinOp::Add), "plus");
        assert_eq!(op_word(BinOp::Sub), "minus");
        assert_eq!(op_word(BinOp::Mul), "times");
        assert_eq!(op_word(BinOp::Div), "divided by");
        assert_eq!(op_word(BinOp::DivEvenly), "divided evenly by");
        assert_eq!(op_word(BinOp::Rem), "remainder of");
        assert_eq!(op_word(BinOp::And), "and");
        assert_eq!(op_word(BinOp::Or), "or");
        assert_eq!(op_word(BinOp::Equal), "equal to");
        assert_eq!(op_word(BinOp::NotEqual), "not equal to");
        assert_eq!(op_word(BinOp::Greater), "greater than");
        assert_eq!(op_word(BinOp::Less), "less than");
        assert_eq!(op_word(BinOp::AtLeast), "at least");
        assert_eq!(op_word(BinOp::AtMost), "at most");
    }

    #[test]
    fn cov_one_edit_distance_cases() {
        assert_eq!(one_edit_distance("score", "score"), 0);
        assert_eq!(one_edit_distance("score", "scor"), 1);
        assert_eq!(one_edit_distance("score", "scores"), 1);
        assert_eq!(one_edit_distance("score", "scoer"), 1);
        assert_eq!(one_edit_distance("score", "store"), 1);
        assert_eq!(one_edit_distance("", "a"), 1);
        assert_eq!(one_edit_distance("a", ""), 1);
        assert_eq!(one_edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn cov_did_you_mean_ranking_and_limits() {
        let candidates = |xs: &[&str]| -> Vec<String> { xs.iter().map(|s| s.to_string()).collect() };
        let hits = did_you_mean("scoer", &candidates(&["score", "store", "tally"]));
        assert_eq!(hits.first().map(String::as_str), Some("score"));
        assert!(!hits.iter().any(|h| h == "tally"), "unrelated name suggested: {hits:?}");
        assert!(did_you_mean("score", &candidates(&["score"])).is_empty());
        assert_eq!(did_you_mean("SCOR", &candidates(&["score"])), vec!["score"]);
        assert!(did_you_mean("it", &candidates(&["split", "put"])).is_empty());
        assert_eq!(did_you_mean("sco", &candidates(&["score"])), vec!["score"]);
        let many = candidates(&["aab", "aaa", "aac", "aad"]);
        let hits = did_you_mean("aax", &many);
        assert_eq!(hits.len(), 3, "{hits:?}");
        assert_eq!(did_you_mean("it", &candidates(&["in"])), vec!["in"]);
        assert!(did_you_mean("it", &candidates(&["so"])).is_empty());
    }


    #[test]
    fn cov_alias_chain_resolves_order_free_and_through_structures() {
        let src = r#"
a type called tally is a count
a type called count is a number
a type called score is a number
structure record
    has value of type score
function bump
    takes tally called n
    returns tally
    gives back n
make r equal to a record with value 3
make changing t equal to 4 of type tally
make u equal to bump t
increase t by 1
make total equal to (value of r) plus u plus t
say total
"#;
        let out = valid(src);
        assert!(out.diags.items.is_empty(), "no warnings either");
        assert_eq!(make_type(src, "t"), Type::Number);
        assert_eq!(make_type(src, "u"), Type::Number);
        assert_eq!(make_type(src, "total"), Type::Number);
    }

    #[test]
    fn cov_alias_targets_can_be_compound_types() {
        let src = r#"
a type called scores is a list of number
a type called lookup is a map from text to scores
a type called entry is a pair of text and scores
make s equal to a list of 1 of type scores
make l equal to a map from "a" to s of type lookup
make e equal to a pair of "a" and s of type entry
say size of l
say first of s
"#;
        valid(src);
        assert_eq!(
            make_type(
                "a type called scores is a list of number\nmake s equal to a list of 1 of type scores",
                "s"
            ),
            Type::List(Box::new(Type::Number))
        );
        assert_eq!(
            make_type(
                "a type called maybe is a text?\nmake m equal to nothing of type maybe",
                "m"
            ),
            Type::Option(Box::new(Type::Text))
        );
    }

    #[test]
    fn cov_alias_annotations_pin_literal_types() {
        let src = r#"
a type called ratio is a decimal
a type called label is a text
make r equal to 1 of type ratio
make l equal to "x" of type label
make changing acc equal to r
increase acc by 1
"#;
        valid(src);
        assert_eq!(make_type(src, "r"), Type::Decimal);
        assert_eq!(make_type(src, "l"), Type::Text);
        expect_error(
            "a type called ratio is a decimal\nmake r equal to \"x\" of type ratio",
            "E0360",
        );
    }

    #[test]
    fn cov_alias_duplicate_e0371() {
        let d = expect_error(
            "a type called score is a number\na type called score is a text",
            "E0371",
        );
        assert!(d.message.contains("score"), "{}", d.message);
        expect_error(
            "structure player\n    has name of type text\na type called player is a number",
            "E0371",
        );
        expect_error(
            "kind shape\n    is a blank\na type called shape is a text",
            "E0371",
        );
    }

    #[test]
    fn cov_alias_cycles_e0372_self_and_mutual() {
        assert_eq!(error_count("a type called score is a score", "E0372"), 1);
        assert_eq!(
            error_count(
                "a type called left is a right\na type called right is a left",
                "E0372"
            ),
            2
        );
        assert!(error_count(
            "a type called loop is a list of loop",
            "E0372"
        ) >= 1);
    }

    #[test]
    fn cov_alias_unknown_target_e0373() {
        let d = expect_error("a type called gem is a jewel", "E0373");
        assert!(d.message.contains("jewel"), "{}", d.message);
        let d = expect_error("a type called tally is a score", "E0373");
        assert!(d.message.contains("score"), "{}", d.message);
    }

    #[test]
    fn cov_known_and_unknown_modules() {
        valid("use math\nuse standard\nuse files\nuse json\nsay 1");
        let d = expect_error("use rocket\nsay 1", "E0340");
        assert!(d.message.contains("rocket"), "{}", d.message);
        expect_error("use drawing\nsay 1", "E0340");
    }

    #[test]
    fn cov_duplicate_top_level_declarations_e0341() {
        let two_fns = "function tally\n    returns a number\n    gives back 1\nfunction tally\n    returns a number\n    gives back 2";
        assert_eq!(error_count(two_fns, "E0341"), 1);
        let two_structs = "structure point\n    has x of type number\nstructure point\n    has y of type number";
        assert_eq!(error_count(two_structs, "E0341"), 1);
        assert_eq!(
            error_count(
                "structure point\n    has x of type number\nclass point\n    has y of type number",
                "E0341"
            ),
            1
        );
        assert_eq!(
            error_count(
                "class point\n    has x of type number\nclass point\n    has y of type number",
                "E0341"
            ),
            1
        );
        assert_eq!(
            error_count(
                "kind shape\n    is a blank\nkind shape\n    is a dot",
                "E0341"
            ),
            1
        );
        assert_eq!(
            error_count(
                "interface drawable\n    can draw\ninterface drawable\n    can paint",
                "E0341"
            ),
            1
        );
        assert_eq!(
            error_count(
                "class drawable\n    has x of type number\ninterface drawable\n    can draw",
                "E0341"
            ),
            1
        );
        assert_eq!(
            error_count(
                "function labs\n    returns a number\n    gives back 1\nfrom the C library \"libc\"\n    function labs\n        takes a C number called n\n        returns a C number",
                "E0341"
            ),
            1
        );
        assert_eq!(
            error_count(
                "kind shape\n    is a circle with radius of type number\n    is a circle with side of type number",
                "E0361"
            ),
            1
        );
    }

    #[test]
    fn cov_exact_redeclaration_in_one_scope_e0330() {
        let d = expect_error("make count equal to 1\nmake count equal to 2", "E0330");
        assert!(d.message.contains("count"), "{}", d.message);
        assert!(!d.labels.is_empty(), "points at the first binding");
        let param_dup = "function f\n    takes number called n\n    takes number called n\n    returns a number\n    gives back n";
        assert_eq!(error_count(param_dup, "E0330"), 1);
        assert_eq!(
            error_count(
                "make things equal to a list of 1\nrepeat for each x in things\n    make x equal to 2\n    say x",
                "E0330"
            ),
            1
        );
    }

    #[test]
    fn cov_nested_scope_shadowing_is_allowed() {
        valid(r#"
make score equal to 1
if true
    make score equal to "shadow"
    say score
say score
function f
    takes number called n
    returns a number
    if true
        make n equal to 2
        gives back n
    gives back n
make z equal to f 3
say z
"#);
    }

    #[test]
    fn cov_prefix_clash_both_orders_e0331() {
        let a = expect_error(
            "make top equal to 1\nmake top score equal to 2",
            "E0331",
        );
        assert!(a.message.contains("confused"), "{}", a.message);
        let b = expect_error(
            "make top score equal to 2\nmake top equal to 1",
            "E0331",
        );
        assert!(b.message.contains("confused"), "{}", b.message);
        valid("make top equal to 1\nmake topic equal to 2\nsay top plus topic");
        valid("make top score equal to 1\nmake top bonus equal to 2\nmake sum equal to (top score) plus (top bonus)\nsay sum");
    }

    #[test]
    fn cov_unknown_name_suggestion_and_no_false_suggestion() {
        let d = expect_error("make score equal to 10\nsay scoer", "E0344");
        assert!(
            d.fix.as_deref().unwrap_or("").contains("did you mean `score`?"),
            "{:?}",
            d.fix
        );
        let d = expect_error("say ab", "E0344");
        assert!(
            d.fix.is_none(),
            "short unknown names must not get a guess: {:?}",
            d.fix
        );
    }

    #[test]
    fn cov_resolved_uses_maps_use_to_declaration() {
        let src = "make top score equal to 7\nsay top score\n";
        let out = valid(src);
        let decl = src.find("top score").unwrap();
        let used = src.rfind("top score").unwrap();
        let use_span = Span::new(used, used + "top score".len());
        let target = out
            .resolved_uses
            .get(&use_span)
            .unwrap_or_else(|| panic!("missing use edge: {:?}", out.resolved_uses));
        assert_eq!(target.start, decl, "points at the declaration: {target:?}");
        assert!(target.end >= decl + "top score".len());
        let src2 = "make changing total equal to 1\nincrease total by 1\n";
        let out2 = valid(src2);
        let decl2 = src2.find("total").unwrap();
        let used2 = src2.rfind("total").unwrap();
        let entry = out2
            .resolved_uses
            .iter()
            .find(|(k, _)| k.start == used2)
            .unwrap_or_else(|| panic!("missing mutation edge: {:?}", out2.resolved_uses));
        assert_eq!(entry.1.start, decl2, "mutation points at declaration");
    }

    #[test]
    fn cov_callee_spans_and_read_spans_are_recorded() {
        let src = "structure p\n    has x of type number\nmake pt equal to a p with x 1\nmake a equal to x of pt\n";
        let out = valid(src);
        assert!(!out.callee_spans.is_empty(), "field-read call gets a callee edge");
        assert!(!out.read_spans.is_empty(), "field read is classified as a read");
        let src2 = "function double\n    takes number called n\n    returns a number\n    gives back n times 2\nmake y equal to double 3\n";
        let out2 = valid(src2);
        let call_pos = src2.rfind("double 3").unwrap();
        let cal_pos = src2.rfind("double").unwrap();
        assert!(
            out2.callee_spans
                .values()
                .any(|sp| sp.start == cal_pos && sp.end == cal_pos + "double".len()),
            "callee_spans: {:?}",
            out2.callee_spans
        );
        let _ = call_pos;
    }

    #[test]
    fn cov_function_values_and_zero_arg_calls() {
        let src = r#"
function two
    returns a number
    gives back 2
function double
    takes number called n
    returns a number
    gives back n times 2
make x equal to two
make f equal to double
make xs equal to a list of 1, 2
make ys equal to map xs using double
make z equal to f 3
say x plus z plus size of ys
"#;
        let out = valid(src);
        assert_eq!(make_type(src, "x"), Type::Number);
        assert_eq!(
            make_type(src, "f"),
            Type::Function(vec![Type::Number], Box::new(Type::Number))
        );
        assert_eq!(make_type(src, "z"), Type::Number);
        let _ = out;
    }

    #[test]
    fn cov_calling_a_non_function_value_e0351() {
        let d = expect_error("make v equal to 5\nmake w equal to v 3", "E0351");
        assert!(d.message.contains("not a function"), "{}", d.message);
    }


    #[test]
    fn cov_boolean_operators_type_and_strictness() {
        assert_eq!(make_type("make b equal to true and false", "b"), Type::Boolean);
        assert_eq!(make_type("make b equal to true or false", "b"), Type::Boolean);
        assert_eq!(make_type("make b equal to not false", "b"), Type::Boolean);
        valid("say ((true and true) and (false or true))");
        expect_error("say (1 and true)", "E0358");
        expect_error("say (true and 1)", "E0358");
        expect_error("say (true and \"x\")", "E0358");
        expect_error("say (1 or false)", "E0358");
        expect_error("say (false or 2)", "E0358");
        expect_error("say (not 5)", "E0358");
        let d = expect_error("say (not \"x\")", "E0358");
        assert!(
            d.message.contains("text is not a yes-or-no value"),
            "{}",
            d.message
        );
        let src = "make a equal to true\nmake b equal to false\nmake c equal to a and (a or b)\nsay c";
        assert_eq!(make_type(src, "c"), Type::Boolean);
    }

    #[test]
    fn cov_comparison_operators_return_boolean() {
        for src in [
            "make b equal to (1 is equal to 1)",
            "make b equal to (1 is not equal to 2)",
            "make b equal to (2 is greater than 1)",
            "make b equal to (1 is less than 2)",
            "make b equal to (2 is at least 2)",
            "make b equal to (1 is at most 1)",
            "make b equal to (2 is greater than 1.5)",
            "make b equal to (1.5 is less than 2)",
        ] {
            assert_eq!(make_type(src, "b"), Type::Boolean, "{src}");
        }
        valid("say (1.5 is at least 1)\nsay (1 is at most 1.5)\nsay (true is equal to false)\nsay (\"a\" is not equal to \"b\")");
    }

    #[test]
    fn cov_ordering_rejects_non_numbers_e0356() {
        let d = expect_error("if \"a\" is greater than \"b\"\n    say 1", "E0356");
        assert!(d.message.contains("needs two numbers"), "{}", d.message);
        assert!(
            d.fix.as_deref().unwrap_or("").contains("is equal to \"b\""),
            "fix: {:?}",
            d.fix
        );
        expect_error("if true is less than false\n    say 1", "E0356");
        expect_error("if 1 is at least \"x\"\n    say 1", "E0356");
        expect_error("if \"x\" is at most 1\n    say 1", "E0356");
    }

    #[test]
    fn cov_equality_rules_e0355_and_options() {
        expect_error("if 1 is equal to \"x\"\n    say 1", "E0355");
        expect_error("if true is not equal to 1\n    say 1", "E0355");
        expect_error("if a list of 1 is equal to a list of \"a\"\n    say 1", "E0355");
        expect_error("if nothing is equal to 5\n    say 1", "E0355");
        expect_error(
            "structure p\n    has x of type number\nstructure q\n    has x of type number\nmake a equal to a p with x 1\nmake b equal to a q with x 1\nif a is equal to b\n    say 1",
            "E0355",
        );
        valid(r#"
make xs equal to a list of 1, 2
make ys equal to a list of 1, 2
if xs is equal to ys
    say "same"
make ages equal to a map from "a" to 1
make ages2 equal to a map from "a" to 1
if ages is not equal to ages2
    say "diff"
make p equal to a pair of 1 and "a"
make q equal to a pair of 1 and "a"
if p is equal to q
    say "pair"
make m equal to first of a list of 7
if m is equal to 7
    say "present"
if m is equal to something with value 7
    say "wrapped"
if nothing is equal to nothing
    say "absent"
if m is nothing
    say "none"
"#);
    }

    #[test]
    fn cov_arithmetic_typing_and_promotion() {
        assert_eq!(make_type("make x equal to 1 plus 2", "x"), Type::Number);
        assert_eq!(make_type("make x equal to 1 minus 2", "x"), Type::Number);
        assert_eq!(make_type("make x equal to 1 times 2", "x"), Type::Number);
        assert_eq!(make_type("make x equal to 1 divided by 2", "x"), Type::Decimal);
        assert_eq!(make_type("make x equal to 1 divided evenly by 2", "x"), Type::Number);
        assert_eq!(make_type("make x equal to 7 remainder of 2", "x"), Type::Number);
        assert_eq!(make_type("make x equal to 7 modulo 2", "x"), Type::Number);
        assert_eq!(make_type("make x equal to 1 plus 2.0", "x"), Type::Decimal);
        assert_eq!(make_type("make x equal to 2.0 minus 1", "x"), Type::Decimal);
        assert_eq!(make_type("make x equal to 1.5 times 2", "x"), Type::Decimal);
        assert_eq!(make_type("make x equal to 5.0 divided evenly by 2", "x"), Type::Decimal);
        assert_eq!(make_type("make x equal to 5 divided evenly by 2.0", "x"), Type::Decimal);
        assert_eq!(make_type("make x equal to 7.5 remainder of 2", "x"), Type::Decimal);
        assert_eq!(make_type("make x equal to \"a\" plus \"b\"", "x"), Type::Text);
        assert_eq!(error_count("make x equal to \"a\" minus 1", "E0357"), 1);
        assert_eq!(error_count("make x equal to 1 minus \"a\"", "E0357"), 1);
        assert_eq!(error_count("make x equal to \"a\" minus \"b\"", "E0357"), 2);
        assert_eq!(error_count("make x equal to \"a\" plus 1", "E0357"), 1);
        assert_eq!(error_count("make x equal to 1 plus true", "E0357"), 1);
    }

    #[test]
    fn cov_unary_negation_types_and_errors() {
        assert_eq!(make_type("make x equal to -5", "x"), Type::Number);
        assert_eq!(make_type("make x equal to -(1.5)", "x"), Type::Decimal);
        let d = expect_error("make x equal to -\"a\"", "E0345");
        assert!(d.message.contains("only negate a number"), "{}", d.message);
        expect_error("make x equal to -true", "E0345");
        expect_error("make x equal to -(a list of 1)", "E0345");
    }

    #[test]
    fn cov_decimal_annotations_and_widening() {
        assert_eq!(make_type("make d equal to 1 of type decimal", "d"), Type::Decimal);
        assert_eq!(make_type("make d equal to 1.5", "d"), Type::Decimal);
        expect_error("make n equal to 1.5 of type number", "E0360");
        valid("make d equal to 1.5\nmake e equal to d\nfunction f\n    takes decimal called x\n    returns decimal\n    gives back x\nsay f 2");
        expect_error(
            "function f\n    takes number called x\n    returns a number\n    gives back x\nsay f 1.5",
            "E0360",
        );
    }

    #[test]
    fn cov_math_builtins_types_and_errors() {
        valid("use math\nsay square root of 16\nsay floor of 2.5\nsay bigger of 3 and 4\nsay smaller of 3 and 4");
        assert_eq!(make_type("use math\nmake r equal to square root of 9", "r"), Type::Decimal);
        assert_eq!(make_type("use math\nmake r equal to floor of 2.5", "r"), Type::Number);
        assert_eq!(make_type("use math\nmake r equal to bigger of 3 and 4", "r"), Type::Number);
        expect_error("use math\nsay square root of \"x\"", "E0359");
        expect_error("use math\nsay square root of 16 and 4", "E0354");
        expect_error("use math\nsay bigger of 3", "E0354");
        expect_error("use math\nsay smaller of 3 and \"x\"", "E0359");
        for src in [
            "say floor of 2.5",
            "say bigger of 1 and 2",
            "say smaller of 1 and 2",
        ] {
            expect_error(src, "E0353");
        }
    }

    #[test]
    fn cov_remainder_of_call_form_type() {
        assert_eq!(
            make_type("make r equal to remainder of 7 and 2", "r"),
            Type::Number
        );
        expect_error("make r equal to remainder of 7 and \"x\"", "E0357");
        expect_error("make r equal to remainder of \"x\" and 2", "E0357");
    }


    #[test]
    fn cov_immutable_targets_are_refused_e0339() {
        let d = expect_error("make score equal to 10\nset score to 5", "E0339");
        assert!(d.message.contains("without `changing`"), "{}", d.message);
        assert!(!d.labels.is_empty(), "label points at declaration");
        assert!(d.fix.as_deref().unwrap_or("").contains("make changing score"), "{:?}", d.fix);
        expect_error("make score equal to 10\nincrease score by 1", "E0339");
        expect_error("make score equal to 10\ndecrease score by 1", "E0339");
        expect_error("make flag equal to true\nset flag to false", "E0339");
        expect_error("make score equal to 10\nif true\n    set score to 1", "E0339");
        expect_error(
            "structure p\n    has x of type number\nmake changing q equal to a p with x 1\nmake p equal to q\nset x of p to 2",
            "E0339",
        );
    }

    #[test]
    fn cov_mutable_targets_and_assignment_types() {
        valid(r#"
make changing n equal to 1
set n to 2
increase n by 3
decrease n by 1
make changing d equal to 1.5
set d to 2
increase d by 1
decrease d by 0.5
make changing s equal to "a"
set s to "b"
"#);
        expect_error("make changing n equal to 1\nset n to \"x\"", "E0360");
        expect_error("make changing n equal to 1\nset n to 2.5", "E0360");
        expect_error(
            "make changing n equal to 1\nset n to nothing",
            "E0360",
        );
    }

    #[test]
    fn cov_change_requires_numeric_target_and_amount_e0334() {
        let d = expect_error("make changing label equal to \"x\"\nincrease label by 1", "E0334");
        assert!(d.message.contains("needs a number to change"), "{}", d.message);
        let d = expect_error("make changing n equal to 1\nincrease n by \"x\"", "E0334");
        assert!(d.message.contains("amount is text"), "{}", d.message);
        expect_error("make changing n equal to 1\ndecrease n by \"x\"", "E0334");
        expect_error("make changing b equal to true\ndecrease b by 1", "E0334");
        expect_error("make changing n equal to 1\nincrease n by true", "E0334");
        valid("make changing n equal to 1\nincrease n by 2.5\nsay n");
    }

    #[test]
    fn cov_collection_targets_and_first_rewrite() {
        valid(r#"
make changing xs equal to a list of 1, 2
set xs at 0 to 9
make changing ages equal to a map from "a" to 1
set ages at "a" to 2
make changing ys equal to a list of 3, 4
set first of ys to 10
"#);
        expect_error(
            "make xs equal to a list of 1, 2\nset xs at 0 to 9",
            "E0339",
        );
        expect_error(
            "make changing xs equal to a list of 1, 2\nset xs at \"a\" to 9",
            "E0359",
        );
        expect_error(
            "make changing ages equal to a map from \"a\" to 1\nset ages at 1 to 9",
            "E0359",
        );
        expect_error(
            "make changing n equal to 1\nset n at 0 to 2",
            "E0342",
        );
        expect_error("set missing to 1", "E0344");
        expect_error(
            "structure p\n    has x of type number\nmake changing q equal to a p with x 1\nset y of q to 2",
            "E0343",
        );
    }


    #[test]
    fn cov_returns_inference_and_contract() {
        valid("function two\n    gives back 2\nmake x equal to two\nsay x");
        valid("function half\n    gives back 1 divided by 2\nmake x equal to half\nsay x");
        assert_eq!(
            make_type("function two\n    returns a number\n    gives back 2\nmake x equal to two", "x"),
            Type::Number
        );
        assert_eq!(
            make_type("function half\n    returns a decimal\n    gives back 1 divided by 2\nmake x equal to half", "x"),
            Type::Decimal
        );
        expect_error(
            "function f\n    returns a number\n    gives back \"x\"",
            "E0360",
        );
        expect_error(
            "function f\n    returns a number\n    gives back 1.5",
            "E0360",
        );
        valid("function f\n    returns a decimal\n    gives back 2");
        let d = expect_error("function f\n    returns a number", "E0333");
        assert!(d.message.contains("promises to gives back"), "{}", d.message);
        expect_error("function f\n    returns a number\n    say 1", "E0333");
        expect_error(
            "function f\n    returns a number\n    if true\n        gives back 1",
            "E0333",
        );
    }

    #[test]
    fn cov_structural_returns_satisfy_contract() {
        valid(r#"
function pick
    takes boolean called flag
    returns a number
    if flag
        gives back 1
    otherwise
        gives back 2
kind shape
    is a blank
    is a circle with radius of type number
function radius
    takes shape called s
    returns a number
    match s
        when a circle with radius r
            gives back r
        when blank
            gives back 0
function risky
    returns a number
    can fail
    fail with "boom"
function safe
    returns a number
    attempt risky if it fails then
        gives back 0
    otherwise
        gives back result
function wrapped
    returns a number
    unsafe because testing the return contract
        gives back 1
function scoped
    returns a number
    within owning
        gives back 1
function fallible
    returns a number
    can fail
    fail with "no value"
"#);
        expect_error(
            "kind shape\n    is a blank\n    is a circle with radius of type number\nfunction f\n    takes shape called s\n    returns a number\n    match s\n        when a circle with radius r\n            gives back r\n        when blank\n            say 1",
            "E0333",
        );
        expect_error(
            "function risky\n    returns a number\n    can fail\n    fail with \"x\"\nfunction f\n    returns a number\n    attempt risky if it fails then\n        gives back 0",
            "E0333",
        );
    }

    #[test]
    fn cov_gives_back_outside_function_e0336() {
        let d = expect_error("gives back 1", "E0336");
        assert!(d.message.contains("only works inside a function"), "{}", d.message);
        expect_error("test \"t\"\n    gives back 1", "E0336");
    }

    #[test]
    fn cov_fail_with_capability_e0337() {
        let d = expect_error("function f\n    fail with \"no\"", "E0337");
        assert!(d.message.contains("does not say `can fail`"), "{}", d.message);
        valid("function f\n    can fail\n    fail with \"no\"");
        valid("start a task\n    fail with \"task failed\"\nwait for all tasks");
        expect_error(
            "function f\n    can fail\n    fail with 5",
            "E0359",
        );
    }

    #[test]
    fn cov_unhandled_can_fail_calls_e0302() {
        const RISKY: &str = "function risky\n    returns a number\n    can fail\n    fail with \"boom\"\n";
        let d = expect_error(&format!("{RISKY}say risky"), "E0302");
        assert!(d.message.contains("must be wrapped in `attempt`"), "{}", d.message);
        assert!(d.fix.as_deref().unwrap_or("").contains("attempt risky"), "{:?}", d.fix);
        expect_error(&format!("{RISKY}make x equal to risky"), "E0302");
        expect_error("function noisy\n    can fail\n    say 1\nnoisy", "E0302");
        valid(&format!("{RISKY}attempt risky if it fails then\n    say problem\notherwise\n    say result"));
        valid(&format!("{RISKY}attempt risky as trouble\n    say trouble"));
        valid(&format!("{RISKY}function caller\n    can fail\n    attempt risky and pass the problem on"));
    }

    #[test]
    fn cov_bare_attempt_and_propagation_need_can_fail_e0332() {
        const RISKY: &str = "function risky\n    returns a number\n    can fail\n    fail with \"boom\"\n";
        expect_error(&format!("make x equal to attempt risky\n{RISKY}"), "E0332");
        expect_error(
            &format!("function caller\n    attempt risky and pass the problem on\n{RISKY}"),
            "E0332",
        );
        valid(&format!("{RISKY}function caller\n    can fail\n    attempt risky and pass the problem on"));
        valid(&format!("{RISKY}function caller\n    can fail\n    attempt risky\n    say 1"));
    }

    #[test]
    fn cov_attempt_tail_scopes_and_types() {
        const RISKY: &str = "function risky\n    returns a number\n    can fail\n    fail with \"boom\"\n";
        valid(&format!(
            "attempt risky if it fails then\n    make label equal to uppercase of problem\n    say label\notherwise\n    make doubled equal to result plus 1\n    say doubled\n{RISKY}"
        ));
        expect_error(
            &format!("attempt risky if it fails then\n    say result\notherwise\n    say problem\n{RISKY}"),
            "E0344",
        );
        expect_error(
            &format!("attempt risky as err\n    make bad equal to err plus 1\n{RISKY}"),
            "E0357",
        );
        valid(&format!(
            "attempt risky as err\n    say err\notherwise\n    make doubled equal to result times 2\n    say doubled\n{RISKY}"
        ));
    }

    #[test]
    fn cov_check_that_and_boolean_position() {
        valid("test \"t\"\n    check that 2 plus 2 is equal to 4");
        let d = expect_error("test \"t\"\n    check that 5", "E0358");
        assert!(d.message.contains("yes-or-no"), "{}", d.message);
        expect_error("test \"t\"\n    check that \"x\"", "E0358");
    }

    #[test]
    fn cov_call_arity_and_argument_types() {
        const ADD: &str = "function add\n    takes number called a\n    takes number called b\n    returns a number\n    gives back a plus b\n";
        let d = expect_error(&format!("{ADD}make x equal to add 1"), "E0354");
        assert!(d.message.contains("needs 2 values"), "{}", d.message);
        expect_error(&format!("{ADD}make x equal to add 1 and 2 and 3"), "E0354");
        expect_error(&format!("{ADD}make x equal to add \"a\" and 2"), "E0360");
        valid(&format!("{ADD}make x equal to add 1 and 2\nmake y equal to add x and 3\nsay y"));
        expect_error(
            "make n equal to ask 5",
            "E0359",
        );
    }

    #[test]
    fn cov_combinator_type_errors_and_results() {
        const LI: &str = "make xs equal to a list of 1, 2\n";
        expect_error(
            &format!("{LI}make broken equal to 5\nmake out equal to map xs using broken"),
            "E0366",
        );
        expect_error(
            &format!("{LI}make out equal to map xs using taking a and b giving back a"),
            "E0369",
        );
        expect_error(
            &format!("{LI}make out equal to keep xs using taking n giving back n plus 1"),
            "E0369",
        );
        expect_error(
            &format!("{LI}make out equal to combine xs with start 0 using taking n giving back n"),
            "E0369",
        );
        expect_error(
            &format!("{LI}make out equal to combine xs with start 0 using taking a and b giving back \"x\""),
            "E0369",
        );
        expect_error("make out equal to map 5 using it plus 1", "E0370");
        expect_error("make out equal to keep 5 where it is greater than 1", "E0370");
        expect_error(
            "make out equal to combine 5 with start 0 using start plus it",
            "E0370",
        );
        expect_error("make out equal to sort 5", "E0370");
        assert_eq!(
            make_type(
                &format!("{LI}make ys equal to map xs using it plus 5"),
                "ys"
            ),
            Type::List(Box::new(Type::Number))
        );
        assert_eq!(
            make_type(
                &format!("{LI}make ys equal to map xs using text from it"),
                "ys"
            ),
            Type::List(Box::new(Type::Text))
        );
        assert_eq!(
            make_type(
                &format!("{LI}make ys equal to keep xs where it is greater than 1"),
                "ys"
            ),
            Type::List(Box::new(Type::Number))
        );
        assert_eq!(
            make_type(
                &format!("{LI}make ys equal to combine xs with start 0 using start plus it"),
                "ys"
            ),
            Type::Number
        );
        assert_eq!(
            make_type(
                &format!("{LI}make ys equal to sort xs"),
                "ys"
            ),
            Type::List(Box::new(Type::Number))
        );
    }

    #[test]
    fn cov_property_blocks_scope_and_bounds() {
        valid(r#"
test "property"
    try many random n from 1 to 100, m from 5 to 10
        make total equal to n plus m
        check that total is at least 6
"#);
        let d = expect_error(
            "try many random n from 1 to 10\n    check that n is greater than 0",
            "E0414",
        );
        assert!(d.message.contains("belongs in a test"), "{}", d.message);
        expect_error(
            "test \"t\"\n    try many random n from \"a\" to 10\n        check that true",
            "E0413",
        );
        expect_error(
            "test \"t\"\n    try many random n from 1 to \"b\"\n        check that true",
            "E0413",
        );
        expect_error(
            "test \"t\"\n    try many random n from 1 to 10\n        increase n by 1",
            "E0339",
        );
        expect_error(
            "test \"t\"\n    try many random n from 1 to 10\n        say n\nsay n",
            "E0344",
        );
    }


    #[test]
    fn cov_conditions_must_be_boolean() {
        for src in [
            "if 1\n    say 1",
            "if \"x\"\n    say 1",
            "if true\n    say 1\notherwise if 2\n    say 2",
            "repeat while 1\n    say 1",
            "repeat while \"x\"\n    say 1",
        ] {
            expect_error(src, "E0358");
        }
        valid("if true\n    say 1\notherwise if false\n    say 2\notherwise\n    say 3");
    }

    #[test]
    fn cov_option_narrowing_in_otherwise_branch() {
        let src = r#"
make m equal to first of a list of 3
if m is nothing
    say "none"
otherwise
    make n equal to m plus 1
    say n
if m is something
    say m
otherwise
    say 0
"#;
        valid(src);
        expect_error(
            "make m equal to first of a list of 3\nmake n equal to m plus 1",
            "E0357",
        );
    }

    #[test]
    fn cov_loop_forms_scoping_and_types() {
        valid(r#"
repeat 3 times using i
    make x equal to i plus 1
    say x
make changing n equal to 3
repeat while n is greater than 0
    decrease n by 1
make xs equal to a list of 1, 2
repeat for each item, index in xs
    make sum equal to item plus index
    say sum
make ages equal to a map from "a" to 1
repeat for each entry, index in ages
    match entry
        when a pair of key and value
            say key
            say value
    say index
"#);
        expect_error(
            "repeat 3 times using i\n    increase i by 1",
            "E0339",
        );
        let out = valid("repeat 3 times using i\n    make x equal to i plus 1\nsay 0");
        assert!(!out.node_types.is_empty());
        expect_error(
            "make xs equal to a list of 1\nrepeat for each item in xs\n    say item\nsay item",
            "E0344",
        );
        expect_error(
            "repeat 3 times using i\n    say i\nsay i",
            "E0344",
        );
        valid("repeat 2 times using i\n    repeat 2 times using j\n        say i plus j");
    }

    #[test]
    fn cov_for_each_requires_iterable_e0338() {
        let d = expect_error("repeat for each item in 5\n    say item", "E0338");
        assert!(d.message.contains("for each` needs a list"), "{}", d.message);
        expect_error("repeat for each item in \"abc\"\n    say item", "E0338");
        expect_error("repeat for each item in true\n    say item", "E0338");
        let d = expect_error(
            "class box\n    has x of type number\nmake b equal to a new box with x 1\nrepeat for each item in b\n    say item",
            "E0338",
        );
        assert!(d.message.contains("does iterable"), "{}", d.message);
    }

    #[test]
    fn cov_stop_and_next_need_a_loop_e0335() {
        for src in [
            "stop",
            "next",
            "if true\n    stop",
            "if true\n    next",
            "function f\n    stop",
            "function f\n    next",
        ] {
            expect_error(src, "E0335");
        }
        valid(r#"
repeat 3 times
    stop
repeat 3 times
    next
make changing n equal to 2
repeat while n is greater than 0
    decrease n by 1
    if n is equal to 1
        next
    stop
make xs equal to a list of 1
repeat for each x in xs
    if x is equal to 1
        stop
    next
"#);
    }

    #[test]
    fn cov_match_patterns_and_exhaustiveness() {
        valid("match 3\n    when 3\n        say \"three\"\n    when other\n        say other");
        valid("match true\n    when true\n        say 1\n    otherwise\n        say 0");
        expect_error(
            "match true\n    when true\n        say 1\n    when false\n        say 0",
            "E0360",
        );
        expect_error(
            "match 5\n    when \"five\"\n        say 1\n    otherwise\n        say 2",
            "E0362",
        );
        expect_error(
            "match 5\n    when nothing\n        say 1\n    otherwise\n        say 2",
            "E0362",
        );
        valid("match 1.5\n    when 1.5\n        say \"x\"\n    otherwise\n        say \"y\"");
        valid("match \"a\"\n    when \"a\"\n        say 1\n    otherwise\n        say 2");
        let missing_some = "make m equal to first of a list of 1\nmatch m\n    when nothing\n        say 0";
        let d = expect_error(missing_some, "E0360");
        assert!(d.message.contains("something with value"), "{}", d.message);
        let missing_none = "make m equal to first of a list of 1\nmatch m\n    when something with value v\n        say v";
        let d = expect_error(missing_none, "E0360");
        assert!(d.message.contains("nothing"), "{}", d.message);
        valid("make p equal to a pair of 1 and 2\nmatch p\n    when a pair of x and y\n        say x plus y");
        expect_error(
            "match 1\n    when a pair of x and y\n        say x\n    otherwise\n        say 2",
            "E0365",
        );
        expect_error(
            "match 5\n    when something with value v\n        say v\n    otherwise\n        say 2",
            "E0365",
        );
    }

    #[test]
    fn cov_kind_pattern_errors_e0363_e0364_e0367() {
        const KIND: &str = "kind shape\n    is a circle with radius of type number\n    is a blank\n";
        expect_error(
            &format!("{KIND}make s equal to a circle with radius 1\nmatch s\n    when circle\n        say 1\n    when blank\n        say 2"),
            "E0363",
        );
        expect_error(
            &format!("{KIND}make s equal to a circle with radius 1\nmatch s\n    when a circle with diameter d\n        say d\n    when blank\n        say 2"),
            "E0364",
        );
        expect_error(
            &format!("{KIND}make s equal to a circle with radius 1\nmatch s\n    when a triangle with side t\n        say t\n    otherwise\n        say 2"),
            "E0367",
        );
        expect_error(
            "match 5\n    when a circle with radius r\n        say r\n    otherwise\n        say 0",
            "E0363",
        );
        expect_error(
            "match 5\n    when n\n        increase n by 1",
            "E0339",
        );
    }

    #[test]
    fn cov_match_exhaustiveness_over_kinds() {
        const KIND: &str = "kind shape\n    is a circle with radius of type number\n    is a blank\n";
        valid(&format!("{KIND}make s equal to a circle with radius 1\nmatch s\n    when a circle with radius r\n        say r\n    when blank\n        say 0"));
        let src = format!("{KIND}make s equal to a circle with radius 1\nmatch s\n    when a circle with radius r\n        say r");
        let d = expect_error(&src, "E0360");
        assert!(d.message.contains("blank"), "{}", d.message);
        valid(&format!("{KIND}make s equal to a circle with radius 1\nmatch s\n    when a circle with radius r\n        say r\n    otherwise\n        say 0"));
    }


    #[test]
    fn cov_list_literal_types_and_mixing() {
        assert_eq!(
            make_type("make xs equal to a list of 1, 2", "xs"),
            Type::List(Box::new(Type::Number))
        );
        assert_eq!(
            make_type("make xs equal to a list of 1, 2.5", "xs"),
            Type::List(Box::new(Type::Decimal))
        );
        assert_eq!(
            make_type("make xs equal to a list of 1.5, 2", "xs"),
            Type::List(Box::new(Type::Decimal))
        );
        assert_eq!(
            make_type(
                "make xs equal to a list of 1, 2 of type a list of decimal",
                "xs"
            ),
            Type::List(Box::new(Type::Decimal))
        );
        let d = expect_error("make things equal to a list of 1, \"a\"", "E0346");
        assert!(d.message.contains("mixes number and text"), "{}", d.message);
        expect_error(
            "make things equal to a list of a list of 1, a list of \"a\"",
            "E0346",
        );
    }

    #[test]
    fn cov_map_and_pair_literal_types() {
        assert_eq!(
            make_type("make ages equal to a map from \"a\" to 1", "ages"),
            Type::Map(Box::new(Type::Text), Box::new(Type::Number))
        );
        assert_eq!(
            make_type("make ages equal to a map from \"a\" to 1, \"b\" to 2.5", "ages"),
            Type::Map(Box::new(Type::Text), Box::new(Type::Decimal))
        );
        assert_eq!(
            make_type("make p equal to a pair of 1 and \"a\"", "p"),
            Type::Pair(Box::new(Type::Number), Box::new(Type::Text))
        );
    }

    #[test]
    fn cov_index_reads_types_and_e0342() {
        assert_eq!(
            make_type(
                "make xs equal to a list of \"a\", \"b\"\nmake x equal to xs at 0",
                "x"
            ),
            Type::Text
        );
        assert_eq!(
            make_type(
                "make ages equal to a map from \"a\" to 1\nmake x equal to ages at \"a\"",
                "x"
            ),
            Type::Number
        );
        assert_eq!(
            make_type("make greeting equal to \"abc\"\nmake x equal to greeting at 0", "x"),
            Type::Text
        );
        expect_error(
            "make xs equal to a list of 1\nmake x equal to xs at \"a\"",
            "E0342",
        );
        expect_error(
            "make xs equal to a list of 1\nmake x equal to xs at true",
            "E0342",
        );
        expect_error(
            "make ages equal to a map from \"a\" to 1\nmake x equal to ages at 1",
            "E0342",
        );
        expect_error("make n equal to 5\nmake x equal to n at 0", "E0342");
        expect_error("make greeting equal to \"abc\"\nmake x equal to greeting at \"a\"", "E0342");
        expect_error("make flag equal to true\nmake x equal to flag at 0", "E0342");
    }

    #[test]
    fn cov_struct_construction_fields_and_errors() {
        const S: &str = "structure player\n    has name of type text\n    has score of type number\n";
        let src = format!(
            "{S}make p equal to a player with name \"bo\" and score 3\nmake s equal to score of p\nmake n equal to name of p"
        );
        assert_eq!(make_type(&src, "s"), Type::Number);
        assert_eq!(make_type(&src, "n"), Type::Text);
        let d = expect_error(
            &format!("{S}make p equal to a player with name \"bo\""),
            "E0349",
        );
        assert!(d.message.contains("missing its `score` field"), "{}", d.message);
        expect_error(
            &format!("{S}make p equal to a player with name \"a\" and name \"b\" and score 1"),
            "E0350",
        );
        let d = expect_error(
            &format!("{S}make p equal to a player with nmae \"bo\" and score 1"),
            "E0348",
        );
        assert!(d.message.contains("no field called `nmae`"), "{}", d.message);
        assert!(
            d.notes.iter().any(|n| n.contains("name") && n.contains("score")),
            "{:?}",
            d.notes
        );
        expect_error(
            &format!("{S}make p equal to a player with name 5 and score 1"),
            "E0360",
        );
        expect_error(
            "make p equal to a player with name \"bo\"",
            "E0347",
        );
    }

    #[test]
    fn cov_struct_field_reads_and_of_errors() {
        const S: &str = "structure player\n    has name of type text\n    has score of type number\nmake p equal to a player with name \"bo\" and score 1\n";
        let d = expect_error(&format!("{S}say scoer of p"), "E0343");
        assert!(d.message.contains("no field called `scoer`"), "{}", d.message);
        assert!(
            d.fix.as_deref().unwrap_or("").contains("did you mean `score`?"),
            "{:?}",
            d.fix
        );
        let d = expect_error("say x of 5", "E0343");
        assert!(d.message.contains("not a structure"), "{}", d.message);
        expect_error("say x of \"text\"", "E0343");
    }

    #[test]
    fn cov_variant_construction_errors() {
        const K: &str = "kind shape\n    is a circle with radius of type number\n    is a blank\n";
        let src = format!("{K}make s equal to a circle with radius 2\nsay s");
        assert_eq!(make_type(&src, "s"), Type::Kind("shape".into()));
        let d = expect_error(&format!("{K}make s equal to a circle"), "E0368");
        assert!(d.message.contains("radius"), "{}", d.message);
        let d = expect_error(&format!("{K}make s equal to a circle with diameter 2"), "E0364");
        assert!(d.message.contains("no field called `diameter`"), "{}", d.message);
        expect_error(
            &format!("{K}make s equal to a circle with radius \"x\""),
            "E0360",
        );
        expect_error(
            "make s equal to a playmaker with name \"bo\"",
            "E0347",
        );
    }

    #[test]
    fn cov_option_types_and_assignability() {
        assert_eq!(
            make_type("make m equal to first of a list of \"x\"", "m"),
            Type::Option(Box::new(Type::Text))
        );
        assert_eq!(
            make_type("make m equal to 5 of type number?", "m"),
            Type::Option(Box::new(Type::Number))
        );
        assert_eq!(
            make_type("make m equal to something with value 5", "m"),
            Type::Option(Box::new(Type::Number))
        );
        valid("make m equal to nothing of type number?\nsay m");
        valid("function f\n    takes text? called x\n    returns text?\n    gives back x\nmake m equal to f nothing");
        expect_error("make m equal to \"x\" of type number?", "E0360");
        expect_error(
            "make m equal to first of a list of 1\nif m is equal to \"x\"\n    say 1",
            "E0355",
        );
        expect_error(
            "make changing m equal to nothing of type number?\nset m to something with value \"x\"",
            "E0365",
        );
    }

    #[test]
    fn cov_first_and_size_errors_e0352() {
        expect_error("say first of 5", "E0352");
        expect_error("say first of \"abc\"", "E0352");
        let d = expect_error("say size of 5", "E0352");
        assert!(d.message.contains("needs a list, map, or text"), "{}", d.message);
        expect_error("say size of true", "E0352");
        expect_error("make s equal to size of 1 and 2", "E0354");
        expect_error(
            "make xs equal to a list of 1, 2\nmake j equal to join xs",
            "E0359",
        );
        assert_eq!(
            make_type("make s equal to size of a list of 1, 2", "s"),
            Type::Number
        );
        assert_eq!(
            make_type("make s equal to size of a map from \"a\" to 1", "s"),
            Type::Number
        );
        assert_eq!(
            make_type("make mt equal to a list of \"a\", \"b\"\nmake j equal to join mt", "j"),
            Type::Text
        );
    }


    #[test]
    fn cov_text_builtin_types_and_errors() {
        let src = r#"
make text parts equal to split "a,b,c" and ","
say size of parts
make joined equal to join parts
make found equal to contains "hello" and "ell"
make up equal to uppercase of "lagom"
make low equal to lowercase of "LAGOM"
make cleaned equal to trim of "  hi  "
make label equal to text from 5
make nums equal to a list of 2, 1
make sorted equal to sort nums
"#;
        let src = src.replace("make text parts", "make parts");
        valid(&src);
        assert_eq!(make_type(&src, "parts"), Type::List(Box::new(Type::Text)));
        assert_eq!(make_type(&src, "joined"), Type::Text);
        assert_eq!(make_type(&src, "found"), Type::Boolean);
        assert_eq!(make_type(&src, "up"), Type::Text);
        assert_eq!(make_type(&src, "low"), Type::Text);
        assert_eq!(make_type(&src, "cleaned"), Type::Text);
        assert_eq!(make_type(&src, "label"), Type::Text);
        assert_eq!(
            make_type(&src, "sorted"),
            Type::List(Box::new(Type::Number))
        );
        expect_error("uppercase 5", "E0359");
        expect_error("trim 5", "E0359");
        expect_error("lowercase true", "E0359");
        expect_error("make s equal to split \"a\" and 5", "E0359");
        expect_error("make s equal to split 5 and \"a\"", "E0359");
        expect_error("make b equal to contains \"a\" and 5", "E0359");
        expect_error("make b equal to contains 5 and \"a\"", "E0359");
        expect_error("lowercase \"a\" and \"b\"", "E0354");
        expect_error("make b equal to contains \"a\"", "E0354");
        expect_error("make s equal to split \"a\"", "E0354");
        expect_error("make n equal to 5\nmake j equal to join n", "E0359");
    }

    #[test]
    fn cov_conversion_random_and_ask_rules() {
        valid(r#"
attempt number from "42" if it fails then
    say problem
otherwise
    make n equal to result
    say n
attempt decimal from "1.5" if it fails then
    say problem
otherwise
    make d equal to result
    say d
make response equal to ask "name? "
say response
make roll equal to random from 1 to 6
say roll
make label equal to text from 12
say label
"#);
        assert_eq!(
            make_type("make label equal to text from 12", "label"),
            Type::Text
        );
        assert_eq!(
            make_type("make response equal to ask \"q\"", "response"),
            Type::Text
        );
        assert_eq!(
            make_type("make roll equal to random from 1 to 6", "roll"),
            Type::Number
        );
        expect_error("make answer equal to ask \"q\"\nsay number from answer", "E0302");
        expect_error(
            "make answer equal to ask \"q\"\nsay decimal from answer",
            "E0302",
        );
        let handle = |call: &str| {
            format!("attempt {call} if it fails then\n    say problem\notherwise\n    say result")
        };
        expect_error(&handle("number from 5"), "E0359");
        expect_error(&handle("decimal from 5"), "E0359");
        let d = expect_error(&handle("number from \"1\" and \"2\""), "E0354");
        assert!(d.message.contains("needs 1 value"), "{}", d.message);
        expect_error("make roll equal to random from 1", "E0354");
        expect_error("make roll equal to random from \"a\" to 6", "E0359");
        expect_error("make roll equal to random from 1 to \"b\"", "E0359");
        expect_error("make a equal to ask 5", "E0359");
        expect_error("make a equal to ask \"a\" and \"b\"", "E0354");
        expect_error("say 1 and 2", "E0354");
    }

    #[test]
    fn cov_files_builtin_type_rules() {
        valid(r#"
use files
attempt write file "hi" at "out.txt" if it fails then
    say problem
otherwise
    say result
attempt append file "hi" at "out.txt" if it fails then
    say problem
otherwise
    say result
attempt delete file at "out.txt" if it fails then
    say problem
otherwise
    say result
attempt open file at "out.txt" if it fails then
    say problem
otherwise
    make content equal to result
    say content
"#);
        assert_eq!(
            make_type("use files\nmake sz equal to file size at \"x\"", "sz"),
            Type::Number
        );
        assert_eq!(
            make_type("use files\nmake ex equal to file exists at \"x\"", "ex"),
            Type::Boolean
        );
        expect_error("use files\nwrite file \"hi\" at \"out.txt\"", "E0302");
        expect_error("use files\nsay open file at \"gone.txt\"", "E0302");
        expect_error("use files\ndelete file at \"gone.txt\"", "E0302");
        expect_error(
            "use files\nattempt write file 5 at \"out\" if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "use files\nattempt append file \"x\" at 5 if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "use files\nattempt delete file at 5 if it fails then\n    say problem",
            "E0359",
        );
        expect_error("use files\nmake ex equal to file exists at 5", "E0359");
        expect_error("use files\nmake sz equal to file size at 5", "E0359");
        expect_error(
            "use files\nattempt open file at 5 if it fails then\n    say problem",
            "E0359",
        );
    }

    #[test]
    fn cov_network_builtin_type_rules() {
        valid(r#"
attempt open listener at 8080 if it fails then
    say problem
otherwise
    make listener equal to result
    attempt expect connection from listener if it fails then
        say problem
    otherwise
        make connection equal to result
        attempt put "hi" at connection if it fails then
            say problem
        otherwise
            make sent equal to result
        attempt take from connection if it fails then
            say problem
        otherwise
            make got equal to result
            say got
        close connection
    say port of listener
    close listener
attempt open connection at 8080 to "localhost" if it fails then
    say problem
otherwise
    say result
"#);
        assert_eq!(
            make_type("make p equal to port of 1", "p"),
            Type::Number
        );
        valid("close 1");
        expect_error("open listener at 8080", "E0302");
        expect_error(
            "attempt open listener at \"8080\" if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "attempt open connection at \"8080\" to \"localhost\" if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "attempt open connection at 8080 to 5 if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "attempt expect connection from \"x\" if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "attempt put 5 at 1 if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "attempt put \"hi\" at \"x\" if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "attempt take from \"x\" if it fails then\n    say problem",
            "E0359",
        );
        expect_error("make p equal to port of \"x\"", "E0359");
        expect_error("close \"x\"", "E0359");
    }

    #[test]
    fn cov_json_builtin_type_rules() {
        valid(r#"
use json
attempt json from "1" if it fails then
    say problem
otherwise
    make parsed equal to result
    say parsed
make payload equal to a map from "a" to 1
make formatted equal to json text from payload
say formatted
"#);
        assert_eq!(
            make_type("use json\nmake t equal to json text from 5", "t"),
            Type::Text
        );
        expect_error("use json\nmake m equal to json from \"1\"", "E0302");
        expect_error(
            "use json\nattempt json from 5 if it fails then\n    say problem",
            "E0359",
        );
        expect_error(
            "use json\nattempt json from \"1\" and \"2\" if it fails then\n    say problem",
            "E0354",
        );
    }


    #[test]
    fn cov_class_fields_methods_and_construction() {
        let src = r#"
class counter
    has count of type number
    can bump
        increase count of myself by 1
    can total
        returns a number
        gives back count of myself
    can add
        takes number called amount
        increase count of myself by amount
make c equal to a new counter with count 0
bump c
add 5 to c
make t equal to total of c
say t
set count of c to 2
make s equal to count of c
say s
"#;
        let out = valid(src);
        match &out.items[0] {
            CheckedItem::Class {
                name,
                fields,
                methods,
                constructions,
                deinit,
            } => {
                assert_eq!(name, "counter");
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].0, "count");
                assert_eq!(fields[0].1, Type::Number);
                assert_eq!(
                    methods.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
                    vec!["bump", "total", "add"]
                );
                assert!(constructions.is_empty());
                assert!(deinit.is_none());
            }
            other => panic!("{other:?}"),
        }
        valid(src);
        valid(r#"
class square
    has side of type number
    can area
        returns a number
        gives back side times side
make s equal to a new square with side 3
say area of s
"#);
        expect_error("class c\n    has count of type number\nmake x equal to a new c", "E0349");
        expect_error(
            "class c\n    has count of type number\nmake x equal to a new c with count 1 and count 2",
            "E0350",
        );
        let d = expect_error(
            "class c\n    has count of type number\nmake x equal to a new c with cuont 1",
            "E0348",
        );
        assert!(
            d.fix.as_deref().unwrap_or("").contains("did you mean `count`?"),
            "{:?}",
            d.fix
        );
        expect_error(
            "class c\n    has count of type number\nmake x equal to a new c with count \"x\"",
            "E0360",
        );
        let d = expect_error(
            "class counter\n    has count of type number\n    can bump\n        set count of myself to 1\nmake c equal to 5\nbump c",
            "E0374",
        );
        assert!(d.message.contains("method of class"), "{}", d.message);
        expect_error(
            "class counter\n    has count of type number\n    can add\n        takes number called amount\n        increase count of myself by amount\nmake c equal to a new counter with count 0\nadd \"x\" to c",
            "E0360",
        );
        let d = expect_error(
            "class c\n    has count of type number\nmake x equal to a new c with count 0\nsay cuont of x",
            "E0343",
        );
        assert!(d.message.contains("no field called `cuont`"), "{}", d.message);
    }

    #[test]
    fn cov_class_construction_clauses_rules() {
        let valid_src = r#"
class box
    has width of type number
    has height of type number
    construction
        takes number called width
        takes number called height
        set width of myself to width
        set height of myself to height
make b equal to a new box with width 3 and height 4
say width of b
"#;
        let out = valid(valid_src);
        match &out.items[0] {
            CheckedItem::Class { constructions, .. } => {
                assert_eq!(constructions.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        let d = expect_error(
            "class box\n    has width of type number\n    has height of type number\n    construction\n        takes number called width\n        takes number called height\n        set width of myself to width\n        set height of myself to height\nmake b equal to a new box with width 3",
            "E0375",
        );
        assert!(d.message.contains("No construction of `box`"), "{}", d.message);
        expect_error(
            "class box\n    has width of type number\n    construction\n        takes number called width\n        set width of myself to width\nmake b equal to a new box with w 3",
            "E0375",
        );
        let d = expect_error(
            "class box\n    has width of type number\n    construction\n        takes number called width\n        say width\nmake b equal to a new box with width 3",
            "E0349",
        );
        assert!(d.message.contains("never sets `width`"), "{}", d.message);
        let d = expect_error(
            "class box\n    has width of type number\n    construction\n        takes number called width\n        set width of myself to width\n        set width of myself to width\nmake b equal to a new box with width 3",
            "E0350",
        );
        assert!(d.message.contains("sets `width` 2 times"), "{}", d.message);
    }

    #[test]
    fn cov_class_inheritance_fields_methods_and_is_a() {
        let src = r#"
class animal
    has name of type text
    can describe
        returns text
        gives back name of myself
class dog extends animal
    has tricks of type number
    can show
        say describe of myself
function greet
    takes animal called a
    returns text
    gives back describe of a
make d equal to a new dog with name "rex" and tricks 2
show d
say greet d
"#;
        let out = valid(src);
        let dog = out
            .items
            .iter()
            .find_map(|i| match i {
                CheckedItem::Class { name, fields, .. } if name == "dog" => Some(fields.clone()),
                _ => None,
            })
            .expect("dog class");
        let names: Vec<&str> = dog.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, vec!["name", "tricks"], "inherited fields come first");
        expect_error(
            "class animal\n    has name of type text\nclass dog extends animal\n    has tricks of type number\nfunction f\n    takes dog called d\n    returns number\n    gives back 1\nmake pet equal to a new animal with name \"x\"\nsay f pet",
            "E0360",
        );
        let d = expect_error(
            "class dog extends animal\n    has x of type number",
            "E0380",
        );
        assert!(d.message.contains("no class called `animal`"), "{}", d.message);
        expect_error(
            "class loop extends loop\n    has x of type number",
            "E0380",
        );
        let cycle = "class left extends right\n    has x of type number\nclass right extends left\n    has y of type number";
        assert!(error_count(cycle, "E0380") >= 1, "cycle rejected");
    }


    #[test]
    fn cov_interface_conformance_and_defaults() {
        let src = r#"
interface printable
    can print
class badge does printable
    can print
        say "badge"
make b equal to a new badge
print b
"#;
        let out = valid(src);
        let table = out
            .iface_dispatch
            .iter()
            .find(|(i, _)| i == "printable")
            .expect("printable dispatch table");
        assert!(
            table
                .1
                .contains(&("badge".to_string(), "method badge print".to_string())),
            "dispatch table: {:?}",
            table
        );
        let src2 = r#"
interface greeter
    can greet
        returns text
        gives back "hi"
class person does greeter
    has name of type text
make p equal to a new person with name "bo"
say greet of p
"#;
        let out2 = valid(src2);
        assert!(
            out2.iface_dispatch
                .iter()
                .any(|(i, entries)| i == "greeter"
                    && entries.contains(&("person".to_string(), "method person greet".to_string()))),
            "default copied into the dispatch table"
        );
        let d = expect_error(
            "interface printable\n    can print\nclass badge does printable\n    has name of type text",
            "E0378",
        );
        assert!(d.message.contains("has no `can print` method"), "{}", d.message);
        let d = expect_error(
            "class sled does vehicle\n    has x of type number",
            "E0379",
        );
        assert!(d.message.contains("no interface called `vehicle`"), "{}", d.message);
        let d = expect_error(
            "interface printable\n    can print\nclass badge does printable and printable\n    can print\n        say 1",
            "E0381",
        );
        assert!(d.message.contains("claims `printable` twice"), "{}", d.message);
        expect_error(
            "interface walker\n    can go\n        takes number called steps\n        say \"walking\"\ninterface runner\n    can go\n        takes text called path\n        say \"running\"\nclass bot does walker and runner\n    has label of type text\nmake b equal to a new bot with label \"x\"",
            "E0382",
        );
    }

    #[test]
    fn cov_constrained_generics_satisfaction() {
        const COMPARABLE: &str = "interface comparable\n    can compare to\n        takes anything called other\n        gives back true\nfunction biggest item\n    takes a list of some type that does comparable called items\n    returns some type\n    gives back first of items\n";
        let d = expect_error(
            &format!("{COMPARABLE}make words equal to a list of \"b\", \"a\"\nsay biggest item words"),
            "E0383",
        );
        assert!(d.message.contains("needs a value that does `comparable`"), "{}", d.message);
        valid(&format!(
            "{COMPARABLE}make nums equal to a list of 1, 2\nsay biggest item nums"
        ));
        valid(r#"
function consume
    takes some type that does addable called x
    say x
make a equal to consume 5
make b equal to consume "s"
"#);
        expect_error(
            "function consume\n    takes some type that does addable called x\n    say x\nmake a equal to consume true",
            "E0383",
        );
        let d = expect_error(
            "function f\n    takes some type that does ghost called x\n    say x\nmake n equal to f 5",
            "E0383",
        );
        assert!(d.message.contains("does `ghost`"), "{}", d.message);
        const IFACE: &str = "interface printable\n    can print\nclass badge does printable\n    can print\n        say \"badge\"\n";
        valid(&format!(
            "{IFACE}function show\n    takes some type that does printable called thing\n    print of thing\nmake b equal to a new badge\nshow b"
        ));
        expect_error(
            &format!("{IFACE}function show\n    takes some type that does printable called thing\n    echo of thing\nmake b equal to a new badge\nshow b"),
            "E0384",
        );
    }

    #[test]
    fn cov_iterable_protocol_valid_and_errors() {
        let src = r#"
class count down does iterable
    has left of type number
    can give next
        returns a number or nothing
        if (left of myself) is equal to 0
            gives back nothing
        set left of myself to (left of myself) - 1
        gives back (left of myself) + 1
make walk equal to a new count down with left 2
repeat for each turn in walk
    make x equal to turn plus 1
    say x
"#;
        valid(src);
        expect_error(
            &format!("{src}repeat for each turn, i in walk\n    say turn"),
            "E0398",
        );
        let d = expect_error(
            "class bad does iterable\n    can give next\n        returns a number or nothing\n        can fail\n        gives back nothing",
            "E0396",
        );
        assert!(d.message.contains("give next"), "{}", d.message);
        let d = expect_error(
            "class bad does iterable\n    can give next\n        returns a number\n        gives back 1",
            "E0397",
        );
        assert!(d.message.contains("option"), "{}", d.message);
        let d = expect_error("interface iterable\n    can give next", "E0395");
        assert!(d.message.contains("built-in iteration protocol"), "{}", d.message);
        expect_error(
            "class empty does iterable\n    has x of type number",
            "E0378",
        );
    }

    #[test]
    fn cov_shared_field_access_rules() {
        const CLASS: &str = "class tally\n    has shared count of type number guarded by a lock\n    can add one\n        increase count of myself by 1\n    can total\n        returns a number\n        gives back count of myself\n";
        valid(&format!(
            "{CLASS}make t equal to a new tally with count 0\nadd one of t\nsay total of t"
        ));
        let read = format!("{CLASS}make t equal to a new tally with count 0\nsay count of t");
        let d = expect_error(&read, "E0402");
        assert!(d.message.contains("shared field"), "{}", d.message);
        expect_error(
            &format!("{CLASS}make t equal to a new tally with count 0\nset count of t to 1"),
            "E0402",
        );
        expect_error(
            &format!("{CLASS}make t equal to a new tally with count 0\nincrease count of t by 1"),
            "E0402",
        );
        valid(r#"
class base
    has shared total of type number guarded by a lock
    can bump
        increase total of myself by 1
class child extends base
    has extra of type number
    can more
        increase total of myself by 1
make c equal to a new child with total 0 and extra 1
more of c
"#);
    }

    #[test]
    fn cov_finalizer_can_fail_rules() {
        let out = valid(r#"
class holder
    has gem of type text
    before last reference disappears
        say "gone"
"#);
        match &out.items[0] {
            CheckedItem::Class { deinit, .. } => assert!(deinit.is_some()),
            other => panic!("{other:?}"),
        }
        let d = expect_error(
            "use files\nclass holder\n    has gem of type text\n    before last reference disappears\n        append file \"log\" at \"log.txt\"\nsay \"go\"",
            "E0377",
        );
        assert!(d.message.contains("may not fail"), "{}", d.message);
        valid(r#"
use files
class holder
    has gem of type text
    before last reference disappears
        attempt append file "log" at "log.txt" if it fails then
            say problem
say "go"
"#);
    }


    #[test]
    fn cov_tasks_region_rules() {
        valid("start a task\n    say 1\nwait for all tasks");
        valid("start a task keep going\n    fail with \"x\"\nwait for all tasks");
        let d = expect_error("wait for all tasks\nsay 1", "E0390");
        assert!(d.message.contains("found no `start a task`"), "{}", d.message);
        let src = "start a task\n    say 1\nwait for all tasks\nfunction f\n    wait for all tasks\nf";
        assert_eq!(error_count(src, "E0390"), 1);
        valid("function f\n    start a task\n        say 1\n    wait for all tasks\nf");
    }

    #[test]
    fn cov_channel_rules() {
        valid("make m equal to a channel of text\nsend \"x\" to m\nsay receive from m");
        let d = expect_error(
            "make m equal to a channel of text\nsend \"x\", m",
            "E0391",
        );
        assert!(d.message.contains("missing the `to`"), "{}", d.message);
        let d = expect_error("make m equal to a channel of text\nreceive m", "E0391");
        assert!(d.message.contains("missing the `from`"), "{}", d.message);
        let d = expect_error("make m equal to 5\nsend \"x\" to m", "E0393");
        assert!(d.message.contains("sends into a channel"), "{}", d.message);
        let d = expect_error("make m equal to 5\nreceive from m", "E0394");
        assert!(d.message.contains("reads a channel"), "{}", d.message);
        expect_error("make m equal to a channel of text\nsend \"x\"", "E0354");
    }

    #[test]
    fn cov_ownership_modes_region_and_moves() {
        const MEASURE: &str = "function measure\n    takes an owned text called s\n    returns a number\n    within owning\n        gives back size of s\n";
        valid(&format!(
            "{MEASURE}within owning\n    make greeting equal to \"hello\"\n    say measure greeting"
        ));
        let d = expect_error(
            &format!("{MEASURE}make greeting equal to \"hello\"\nsay measure greeting"),
            "E0406",
        );
        assert!(d.message.contains("uses ownership modes"), "{}", d.message);
        let d = expect_error(
            &format!("{MEASURE}within owning\n    make greeting equal to \"hello\"\n    say measure greeting\n    say greeting"),
            "E0404",
        );
        assert!(d.message.contains("given away"), "{}", d.message);
        expect_error(
            &format!("{MEASURE}within owning\n    make greeting equal to \"hello\"\n    say measure greeting\n    say measure greeting"),
            "E0404",
        );
        valid(&format!("{MEASURE}within owning\n    say measure \"hello\""));
        let borrowed = "function look\n    takes a borrowed text called s\n    returns a number\n    within owning\n        gives back size of s\n";
        valid(&format!(
            "{borrowed}within owning\n    make greeting equal to \"hello\"\n    say look greeting\n    say greeting"
        ));
    }

    #[test]
    fn cov_borrowed_returns_and_owned_returns() {
        let d = expect_error(
            "function steal\n    takes a borrowed text called s\n    returns text\n    gives back s",
            "E0405",
        );
        assert!(d.message.contains("borrowed value cannot be given back"), "{}", d.message);
        valid("function retain\n    takes an owned text called s\n    returns text\n    gives back s");
        valid("function look\n    takes a borrowed text called s\n    returns a number\n    within owning\n        gives back size of s");
    }


    #[test]
    fn cov_unsafe_regions_and_foreign_calls() {
        let d = expect_error("unsafe\n    say \"raw\"", "E0401");
        assert!(d.message.contains("does not say why"), "{}", d.message);
        valid("unsafe because reading a raw buffer\n    say \"raw\"");
        const LIBC: &str = "from the C library \"libc\"\n    function labs\n        takes a C number called n\n        returns a C number\n";
        let d = expect_error(&format!("{LIBC}say labs 42"), "E0408");
        assert!(d.message.contains("call it inside `unsafe because"), "{}", d.message);
        assert!(
            d.fix.as_deref().unwrap_or("").contains("unsafe because calling libc"),
            "{:?}",
            d.fix
        );
        valid(&format!(
            "{LIBC}unsafe because absolute value\n    say labs 42"
        ));
        valid(r#"
from the C library "libsqlite3"
    function sqlite version
        is called "sqlite3_libversion_number"
        returns a C number
unsafe because reading the version
    say sqlite version
"#);
        valid(r#"
function bump
    takes a C number called n
    returns a number
    gives back n plus 1
function measure
    takes a C string called s
    returns a number
    gives back size of s
"#);
    }

    #[test]
    fn cov_export_signature_rules() {
        valid(r#"
export function twice
    takes a C number called n
    returns a C number
    gives back n times 2
"#);
        let d = expect_error(
            "export function risky\n    takes a C number called n\n    returns a C number\n    can fail\n    gives back n",
            "E0415",
        );
        assert!(d.message.contains("cannot fail"), "{}", d.message);
        let d = expect_error(
            "export function silent\n    takes a C number called n\n    gives back n",
            "E0417",
        );
        assert!(d.message.contains("must say `returns`"), "{}", d.message);
        let d = expect_error(
            "export function f\n    takes an owned C number called n\n    returns a C number\n    gives back n",
            "E0416",
        );
        assert!(d.message.contains("cannot be owned or borrowed"), "{}", d.message);
        let d = expect_error(
            "export function f\n    takes a list of numbers called xs\n    returns a C number\n    gives back 0",
            "E0416",
        );
        assert!(d.message.contains("cannot cross the C boundary"), "{}", d.message);
        let d = expect_error(
            "export function f\n    takes a C number called n\n    returns a text\n    gives back \"x\"",
            "E0416",
        );
        assert!(d.message.contains("return value"), "{}", d.message);
        for name in [
            "lagom_free_string",
            "lagom_main",
            "lagom_library_init",
            "rt init once",
            "lagom c export_0",
        ] {
            let src = format!(
                "export function {name}\n    takes a C number called n\n    returns a C number\n    gives back n"
            );
            let d = expect_error(&src, "E0418");
            assert!(d.message.contains("reserved"), "{name}: {}", d.message);
        }
        let d = expect_error(
            "export function int\n    takes a C number called n\n    returns a C number\n    gives back n",
            "E0420",
        );
        assert!(d.message.contains("not usable as a C function name"), "{}", d.message);
        let d = expect_error(
            "export function same name\n    takes a C number called n\n    returns a C number\n    gives back n\nexport function same_name\n    takes a C number called n\n    returns a C number\n    gives back n",
            "E0419",
        );
        assert!(d.message.contains("would both become"), "{}", d.message);
    }

    #[test]
    fn cov_comptime_region_exports_and_errors() {
        let src = r#"
at compile time
    make count equal to 2 plus 3
    make flag equal to true
    make ratio equal to 1.5
    make label equal to "hi"
    make table equal to a list of 1, 2
    make ages equal to a map from "a" to 1
    make pt equal to a pair of 1 and "x"
say count
"#;
        let out = valid(src);
        let exports = out
            .items
            .iter()
            .find_map(|i| match i {
                CheckedItem::Comptime { exports, .. } => Some(exports.clone()),
                _ => None,
            })
            .expect("comptime item");
        let find = |name: &str| {
            exports
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| panic!("missing export {name}: {exports:?}"))
        };
        assert_eq!(find("count"), Type::Number);
        assert_eq!(find("flag"), Type::Boolean);
        assert_eq!(find("ratio"), Type::Decimal);
        assert_eq!(find("label"), Type::Text);
        assert_eq!(find("table"), Type::List(Box::new(Type::Number)));
        assert_eq!(
            find("ages"),
            Type::Map(Box::new(Type::Text), Box::new(Type::Number))
        );
        assert_eq!(
            find("pt"),
            Type::Pair(Box::new(Type::Number), Box::new(Type::Text))
        );
        valid(r#"
at compile time
    function triple
        takes a number called n
        returns a number
        gives back n times 3
    make limit equal to triple 14
say limit
"#);
        expect_error(
            "structure p\n    has x of type number\nat compile time\n    make pt equal to a p with x 1",
            "E0409",
        );
        expect_error(
            "at compile time\n    make f equal to taking x giving back x",
            "E0409",
        );
        expect_error(
            "class c\n    has x of type number\nat compile time\n    make o equal to a new c with x 1",
            "E0409",
        );
        let d = expect_error(
            "at compile time\n    function f\n        gives back 1\n    make x equal to f",
            "E0411",
        );
        assert!(d.message.contains("type of `x` is unknown"), "{}", d.message);
    }


    #[test]
    fn cov_side_tables_lambda_bodies_and_node_types() {
        let src = r#"
make double equal to a function taking n
    gives back n times 2
start a task
    say 1
wait for all tasks
make changing count equal to 1
make total equal to count plus 2.5
if total is greater than 1
    say (true and false)
"#;
        let out = valid(src);
        assert!(
            out.lambda_bodies.len() >= 2,
            "block lambda and task body both record checked bodies: {}",
            out.lambda_bodies.len()
        );
        assert!(
            out.node_types.values().any(|t| *t == Type::Decimal),
            "decimal expression recorded: {:?}",
            out.node_types.values().collect::<Vec<_>>()
        );
        assert!(out.node_types.values().any(|t| *t == Type::Boolean));
        assert!(out.node_types.values().any(|t| *t == Type::Number));
    }

    #[test]
    fn cov_test_blocks_checked_items_and_counts() {
        let out = valid(
            "test \"one\"\n    check that 2 plus 2 is equal to 4\ntest \"two\"\n    make x equal to 1\n    check that x is equal to 1\nmake y equal to 2",
        );
        let tests: Vec<&CheckedFunction> = out
            .items
            .iter()
            .filter_map(|i| match i {
                CheckedItem::Test(f) => Some(f),
                _ => None,
            })
            .collect();
        assert_eq!(tests.len(), 2);
        assert!(tests.iter().all(|t| !t.body.is_empty()));
        assert!(out.items.iter().any(|i| matches!(i, CheckedItem::Stmt(_))));
        expect_error(
            "test \"t\"\n    make only here equal to 1\nsay only here",
            "E0344",
        );
    }

    #[test]
    fn cov_use_imports_and_module_surface() {
        valid("use math for square root, floor\nsay square root of 16\nsay floor of 2.5");
        valid("use files for open file, write file\nattempt open file at \"x\" if it fails then\n    say problem");
        valid("use json\nmake data equal to a map from \"a\" to 1\nsay json text from data");
    }

    #[test]
    fn cov_attempt_expression_and_finalizer_rejection() {
        valid(r#"
function risky
    returns a number
    can fail
    fail with "x"
function caller
    can fail
    make x equal to attempt risky
    gives back x
"#);
        let d = expect_error(
            "use files\nclass holder\n    has gem of type text\n    before last reference disappears\n        make content equal to attempt open file at \"x\"",
            "E0377",
        );
        assert!(d.message.contains("this attempt"), "{}", d.message);
    }

    #[test]
    fn cov_c_boundary_assignability() {
        valid(r#"
export function width
    takes a C string called s
    returns a C number
    gives back 0
make n equal to width "hi"
"#);
        expect_error(
            "export function width\n    takes a C string called s\n    returns a C number\n    gives back 0\nmake n equal to width 5",
            "E0360",
        );
    }

    #[test]
    fn cov_builtin_arity_errors_more() {
        for src in [
            "uppercase \"a\" and \"b\"",
            "trim \"a\" and \"b\"",
            "make x equal to text from 1 and 2",
            "make x equal to file exists at \"a\" and \"b\"",
            "use json\nmake x equal to json text from 1 and 2",
        ] {
            expect_error(src, "E0354");
        }
        for src in [
            "use files\nattempt open file at \"a\" and \"b\" if it fails then\n    say problem",
            "attempt put \"x\" at 1 and 2 if it fails then\n    say problem",
            "attempt take from 1 and 2 if it fails then\n    say problem",
            "attempt expect connection from 1 and 2 if it fails then\n    say problem",
        ] {
            expect_error(src, "E0354");
        }
    }

    #[test]
    fn cov_generic_anything_and_list_anything() {
        valid(r#"
function show
    takes anything called x
    say x
function counter
    takes a list of anything called items
    returns a number
    gives back size of items
make a equal to show 1
make b equal to show "s"
make n equal to counter a list of 1, 2
make m equal to counter a list of "a"
"#);
    }

    #[test]
    fn cov_param_prefix_clash_in_function_scope() {
        let src = "function f\n    takes number called total\n    takes number called total score\n    returns number\n    gives back total";
        expect_error(src, "E0331");
    }

    #[test]
    fn cov_diagnostic_metadata_examples() {
        let samples: &[(&str, &str)] = &[
            ("function risky\n    returns a number\n    can fail\n    fail with \"x\"\nsay risky", "E0302"),
            ("make score equal to 10\nsay scoer", "E0344"),
            ("if \"a\" is greater than \"b\"\n    say 1", "E0356"),
            ("make x equal to \"a\" minus 1", "E0357"),
            ("unsafe\n    say 1", "E0401"),
            (
                "from the C library \"libc\"\n    function labs\n        takes a C number called n\n        returns a C number\nsay labs 42",
                "E0408",
            ),
        ];
        for (src, code) in samples {
            let d = expect_error(src, code);
            assert!(d.message.len() > 5, "{code} message too short: {}", d.message);
            assert!(
                d.explanation.as_deref().map_or(false, |e| !e.is_empty()),
                "{code} has an explanation"
            );
            assert!(d.span.end >= d.span.start, "{code} has a valid span");
        }
        let d = expect_error("make x equal to 1\nset x to 2", "E0339");
        assert!(d.fix.is_some());
        assert!(d.fix_why.is_some());
        assert!(!d.labels.is_empty());
        let d = expect_error(
            "function risky\n    returns a number\n    can fail\n    fail with \"x\"\nsay risky",
            "E0302",
        );
        assert!(d.fix.is_some());
        assert!(d.fix_why.is_some());
    }

    #[test]
    fn cov_interface_dispatch_sorted_and_inherited() {
        let out = valid(r#"
interface printable
    can print
class zed does printable
    can print
        say "z"
class alpha does printable
    can print
        say "a"
class plain
    has x of type number
"#);
        let entries = out
            .iface_dispatch
            .iter()
            .find(|(i, _)| i == "printable")
            .map(|(_, e)| e.clone())
            .expect("printable table");
        assert_eq!(
            entries,
            vec![
                ("alpha".to_string(), "method alpha print".to_string()),
                ("zed".to_string(), "method zed print".to_string()),
            ]
        );
        let out = valid(r#"
interface printable
    can print
class base
    can print
        say "base"
class child extends base does printable
    has x of type number
"#);
        let entries = out
            .iface_dispatch
            .iter()
            .find(|(i, _)| i == "printable")
            .map(|(_, e)| e.clone())
            .expect("printable table");
        assert!(
            entries.contains(&("child".to_string(), "method base print".to_string())),
            "inherited callee: {entries:?}"
        );
    }

    #[test]
    fn cov_interpolation_text_and_grouping_types() {
        let src = r#"
make n equal to 2
make s equal to "x{n} {1 plus 2}"
say s
make flag equal to true
make m equal to first of a list of 1
say "{flag} {m}"
"#;
        valid(src);
        assert_eq!(make_type(src, "s"), Type::Text);
        assert_eq!(make_type("make x equal to (1 plus 2)", "x"), Type::Number);
        assert_eq!(make_type("make x equal to (1.5)", "x"), Type::Decimal);
        assert_eq!(make_type("make x equal to (true and false)", "x"), Type::Boolean);
    }

    #[test]
    fn cov_option_pattern_binding_type_narrow() {
        valid(r#"
make m equal to first of a list of 1
match m
    when nothing
        say 0
    when something with value v
        make x equal to v plus 1
        say x
"#);
        expect_error(
            "make m equal to first of a list of 1\nmatch m\n    when nothing\n        say 0\n    when something with value v\n        make x equal to v plus \"a\"",
            "E0357",
        );
    }

    #[test]
    fn cov_kind_pattern_binding_types() {
        const K: &str = "kind shape\n    is a circle with radius of type number\n";
        valid(&format!(
            "{K}make s equal to a circle with radius 2\nmatch s\n    when a circle with radius r\n        make x equal to r plus 1\n        say x"
        ));
        expect_error(
            &format!("{K}make s equal to a circle with radius 2\nmatch s\n    when a circle with radius r\n        make x equal to r plus \"a\""),
            "E0357",
        );
    }

    #[test]
    fn cov_class_method_returns_contract() {
        let d = expect_error(
            "class c\n    has x of type number\n    can get\n        returns a number\n        say 1",
            "E0333",
        );
        assert!(d.message.contains("promises to gives back"), "{}", d.message);
        valid(r#"
class c
    has x of type number
    can get
        returns a number
        gives back x of myself
make o equal to a new c with x 5
say get of o
"#);
    }

    #[test]
    fn cov_redefining_builtin_function_e0341() {
        let d = expect_error(
            "function say\n    takes text called s\n    returns a number\n    gives back 1",
            "E0341",
        );
        assert!(d.message.contains("already a function called `say`"), "{}", d.message);
        expect_error(
            "function map\n    takes number called n\n    returns a number\n    gives back n",
            "E0341",
        );
        expect_error(
            "function size\n    takes number called n\n    returns a number\n    gives back n",
            "E0341",
        );
    }

    #[test]
    fn cov_export_zero_param_and_c_arithmetic() {
        valid("export function answer\n    returns a C number\n    gives back 42");
        valid(r#"
function half
    takes a C number called n
    returns decimal
    gives back n divided by 2
function fixed
    returns a C number
    gives back 65
"#);
        assert_eq!(
            make_type(
                "function fixed\n    returns a C number\n    gives back 65\nmake x equal to fixed",
                "x"
            ),
            Type::CNumber
        );
    }

    #[test]
    fn cov_effect_call_statements_and_unknown_calls() {
        valid(r#"
function greet
    takes text called name
    say name
greet "bo"
"#);
        expect_error(
            "function greet\n    takes text called name\n    say name\ngreet 5",
            "E0360",
        );
        let d = expect_error("ghost 1", "E0344");
        assert!(d.message.contains("ghost"), "{}", d.message);
    }
}
