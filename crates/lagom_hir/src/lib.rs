// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom HIR (desugared, still high-level), M0 subset.
//!
//! Spec anchor: 00 §22.1, §21.1 (pipeline stage 5), doc 08 §2 (the HIR span-retention contract).
//! All sugar eliminated:
//!
//! - clauses → typed signatures (HIR is the canonical holder for backends),
//! - flowing reads/calls → ordinary call/field/index nodes (sema's rebuilt calls are classified here: reads were rebuilt as `Call`s with one prepositional argument; HIR turns them back into `Field`/`Index` nodes),
//! - string interpolation → a `format`-parts node (S-9's printing applies at runtime, in one place, with no per-type special cases),
//! - `make`/`set`/`increase`/`decrease` → binding/mutation statements (`increase`/`decrease` keep the one-mutation-form invariant by MIR),
//! - operator words → operator nodes (7.3's ladder, already flat),
//! - `of type` annotations → checked-and-dropped (the binding's type is the contract; the annotation lives in the checked type),
//! - option narrowing is not HIR work: M0 sees it as the ordinary comparison `x is equal to nothing` (8.5's narrowing is enforced by sema's comparability rules; M1 adds flow typing as its own pass).
//!
//! Span retention (doc 08 §2): every node keeps the span of the source it came from, including desugared pieces.
//! Static types ride on every expression node, read from sema's per-node type table (keyed by span).
//! The Cranelift backend needs per-node types; the interpreter can dispatch on values but reads the same table for provenance.

use std::collections::{HashMap, HashSet};

use lagom_diagnostics::Span;
use lagom_ast as lagom_ast_pub;
use lagom_sema::{
    CheckedAttemptTail, CheckedItem, CheckedProgram, CheckedStmt, CheckedStmtKind, Type, TypedExpr,
};

// Program structure

#[derive(Debug, Clone)]
pub struct HirProgram {
    pub items: Vec<HirItem>,
    /// 10.4 finalizers: `(class name, deinit function name)` in declaration order.
    /// The backends hook each to the last-reference drop of its class.
    pub deinits: Vec<(String, String)>,
    /// 12.3: interface → `(class, method callee)` dispatch tables, passed through from sema.
    /// Both backends register them for body-side method calls on constrained parameters (the 10.6 vtable).
    pub iface_dispatch: Vec<(String, Vec<(String, String)>)>,
    /// 17.2: foreign functions in declaration order.
    /// Calls resolve by the display name; the library + C symbol are what the backend needs.
    pub foreign: Vec<HirForeign>,
}

/// One C function declaration (17.2) as HIR carries it.
#[derive(Debug, Clone)]
pub struct HirForeign {
    pub name: String,
    pub symbol: String,
    pub library: String,
    pub params: Vec<Type>,
    pub ret: Type,
}

#[derive(Debug, Clone)]
pub enum HirItem {
    Use { module: String, span: Span },
    Function(HirFunction),
    Structure(HirStructure),
    /// A test body is a zero-parameter function (`lagom test` calls each).
    Test(HirFunction),
    /// `kind` (7.12): the sum-type declaration, carried for the backends' variant tables (tag assignment, constructor generation).
    Kind(HirKind),
    /// A top-level statement.
    /// The driver concatenates these into the program entry at M0 (§19.1's script model).
    Main(HirStmt),
    /// 16.2: a compile-time region lowered to a zero-parameter body.
    /// It is evaluated during compilation and never runs at program start.
    Comptime(HirComptime),
}

/// One `at compile time` region (16.2).
/// `exports` names the bindings whose values are embedded into the program as constants; their runtime slots are declared by placeholder `Bind`s emitted alongside this item.
#[derive(Debug, Clone)]
pub struct HirComptime {
    pub name: String,
    pub body: Vec<HirStmt>,
    pub exports: Vec<(String, Type)>,
    pub span: Span,
}

/// A kind (7.12): name + variants in declaration order.
#[derive(Debug, Clone)]
pub struct HirKind {
    pub name: String,
    /// (variant name, fields (name, type, span), decl span).
    pub variants: Vec<(String, Vec<(String, Type, Span)>, Span)>,
}

#[derive(Debug, Clone)]
pub struct HirFunction {
    pub name: String,
    pub name_span: Span,
    pub params: Vec<(String, Type, Span)>,
    pub ret: Type,
    pub can_fail: bool,
    /// 17.3: `export function`: the C-ABI entry point flag carried to the native backend (the interpreter runs it like any other function).
    pub exported: bool,
    /// False = inferred from the body's `gives back` (7.8's optional `returns`).
    pub ret_declared: bool,
    pub body: Vec<HirStmt>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct HirStructure {
    pub name: String,
    /// (name, type, decl span) in declaration order.
    pub fields: Vec<(String, Type, Span)>,
}

// Statements

#[derive(Debug, Clone)]
pub struct HirStmt {
    pub kind: HirStmtKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum HirStmtKind {
    /// `make`/`make changing`: a binding.
    Bind {
        mutable: bool,
        name: String,
        name_span: Span,
        value: HirExpr,
    },
    /// `set <target> to <value>`.
    Assign {
        target: HirPlace,
        value: HirExpr,
    },
    /// `increase`/`decrease`: kept as a distinct op through MIR (the runtime needs the read-modify-write origin for LOM events and overflow traps).
    AssignOp {
        target: HirPlace,
        /// true = add (`increase`), false = subtract (`decrease`).
        increase: bool,
        value: HirExpr,
    },
    If {
        branches: Vec<(HirExpr, Vec<HirStmt>, Span)>,
        otherwise: Option<Vec<HirStmt>>,
    },
    /// `repeat 10 times using i`: MIR lowers to init/test/inc.
    RepeatCount {
        times: i64,
        times_span: Span,
        binding: Option<(String, Span)>,
        body: Vec<HirStmt>,
    },
    RepeatWhile {
        cond: HirExpr,
        body: Vec<HirStmt>,
    },
    RepeatForEach {
        item: (String, Span),
        index: Option<(String, Span)>,
        iter: HirExpr,
        /// 11.3: `Some(elem)`: the walk polls a `does iterable` class and ends when `give next` gives back `nothing`; `None` walks a list/map by position.
        /// The type system lives in sema.
        poll_elem: Option<lagom_sema::Type>,
        body: Vec<HirStmt>,
    },
    Stop,
    Next,
    Return {
        value: HirExpr,
    },
    /// `fail with <text>`: the failure form (13.1).
    Fail {
        message: HirExpr,
    },
    /// `attempt <expr> [tail]`: the capability boundary, statement form.
    Attempt {
        inner: HirExpr,
        tail: Option<HirAttemptTail>,
    },
    /// `check that <expr>`: a test assertion (5.1).
    /// The runtime renders the comparison on failure (docs/13 G-4).
    /// When the expression is a comparison, its operator and operand expressions ride along (cloned) so the runtime can render doc 13's G-4 failure format naming both sides.
    Check {
        expr: HirExpr,
        cmp: Option<(BinOp, Box<HirExpr>, Box<HirExpr>)>,
    },
    /// The sampled bindings a property check reports on failure.
    /// Lowered by `try many random`; every `Check` inside gets the sampled values.
    PropertyContext {
        bindings: Vec<(String, HirExpr)>,
        body: Vec<HirStmt>,
    },
    /// An expression evaluated for effect (`say …`, a bare call).
    Effect(HirExpr),
    /// `start a task` (14.2): the task body as a zero-param block lambda (the same `HirExprKind::Lambda` the closure machinery lowers); `keep_going` selects the supervision mode at the join.
    StartTask {
        task: HirExpr,
        keep_going: bool,
    },
    /// `wait for all tasks` (14.2): join every task this function spawned so far; a task's failure (unless `keep going`) re-raises here.
    WaitAllTasks,
    /// `send <v> to <ch>` (14.3): queue a deep-copied value on the channel.
    SendToChannel {
        value: Box<HirExpr>,
        channel: Box<HirExpr>,
    },
    /// `match <scrutinee>` (7.12): checked arms + optional `otherwise`.
    /// Arm order is source order; MIR lowers to a tag switch.
    Match {
        scrutinee: HirExpr,
        arms: Vec<(HirPattern, Vec<HirStmt>)>,
        otherwise: Option<Vec<HirStmt>>,
    },
    /// `unsafe [because …]` (18.1): the accountability region.
    /// It has no runtime representation (MIR emits its body inline), but the node survives so a later raw-operation slice can gate operations at the region boundary without re-parsing.
    Unsafe {
        body: Vec<HirStmt>,
    },
    /// `within owning` (9.6): the ownership region.
    /// The tier changes annotations and runtime cost, never results (9.1), so the runtime node is transparent (MIR emits its body inline), while the boundary stays in HIR for a later borrow/drop elaboration to hang on.
    Within {
        body: Vec<HirStmt>,
    },
}

/// A checked `when` pattern (7.12/7.15's pattern production).
#[derive(Debug, Clone)]
pub enum HirPattern {
    /// A literal comparison (`when 0`, `when "quit"`, `when nothing`).
    Literal { value: HirPatternLiteral, span: Span },
    /// A variant tag test with destructured fields (`when a circle with radius r`); the field list is in declaration order.
    Variant { kind: String, variant: String, fields: Vec<(String, HirPattern)> },
    /// `something with value <pattern>` (8.5).
    Something { inner: Box<HirPattern>, span: Span },
    /// `a pair of <pattern> and <pattern>` (7.15 pair).
    Pair { first: Box<HirPattern>, second: Box<HirPattern>, span: Span },
    /// A catch-all binding name.
    Binding { name: String, span: Span },
    /// `_` (if spelled); M1 programs use named bindings.
    Wildcard,
}

#[derive(Debug, Clone)]
pub enum HirPatternLiteral {
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
    Nothing,
}

#[derive(Debug, Clone)]
pub enum HirAttemptTail {
    /// `and pass the problem on`.
    Propagate,
    /// `if it fails then … otherwise …`: binds `problem` / `result` (13.1).
    IfItFails {
        then_block: Vec<HirStmt>,
        otherwise: Option<Vec<HirStmt>>,
    },
    /// `as <name> …`: binds the error under a chosen name.
    As {
        name: String,
        name_span: Span,
        block: Vec<HirStmt>,
        otherwise: Option<Vec<HirStmt>>,
    },
}

// Places (assignment targets)

/// An assignment target: a local, or a path through containers/structs.
/// HIR keeps the path; MIR lowers to explicit load/store sequences.
#[derive(Debug, Clone)]
pub struct HirPlace {
    pub base: String,
    pub base_span: Span,
    /// Accessor path in source order.
    pub path: Vec<HirAccess>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum HirAccess {
    /// `at <expr>`: list index or map key.
    Index(HirExpr),
    /// `of <field>`: struct field.
    Field(String, Span),
}

// Expressions

#[derive(Debug, Clone)]
pub struct HirExpr {
    pub kind: HirExprKind,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum HirExprKind {
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
    /// The option sentinel (8.5).
    Nothing,
    /// A local binding read.
    Local(String),
    /// An ordinary call: user function or builtin, arguments in call order.
    /// All sugar (flowing form, `and`-args, `with`-labels) is gone.
    Call {
        callee: String,
        callee_span: Span,
        args: Vec<HirExpr>,
    },
    /// A flowing field read: `name of p`.
    Field {
        base: Box<HirExpr>,
        field: String,
        field_span: Span,
    },
    /// A flowing index read: `things at 2`.
    Index {
        base: Box<HirExpr>,
        index: Box<HirExpr>,
    },
    /// Struct construction: `a player with name "bo" and score 0`, fields in declaration order (7.11 makes construction order-insensitive; the checker validated completeness).
    StructLit {
        name: String,
        fields: Vec<(String, HirExpr, Span)>,
    },
    /// Class construction (10.2): `a new counter with count 5`.
    /// Same field shape as struct construction, but the backends build an ARC'd reference object (9.3), not a value.
    NewObject {
        name: String,
        fields: Vec<(String, HirExpr, Span)>,
    },
    List(Vec<HirExpr>),
    Map(Vec<(HirExpr, HirExpr)>),
    Pair(Box<HirExpr>, Box<HirExpr>),
    Unary {
        op: UnOp,
        inner: Box<HirExpr>,
    },
    Binary {
        op: BinOp,
        left: Box<HirExpr>,
        right: Box<HirExpr>,
    },
    /// Interpolation desugared to format-parts (7.7): literal chunks plus operand expressions.
    /// The runtime's `format` applies S-9's per-type printing in one place.
    Format {
        parts: Vec<HirFormatPart>,
    },
    /// A bare attempt in expression position (13.1/R-20.1): evaluates to the success value; propagation is the enclosing function's `can fail`.
    Attempt(Box<HirExpr>),
    /// Variant construction (7.12): `a circle with radius 5`.
    /// The kind is the checked type; `variant` names the tag.
    VariantLit {
        variant: String,
        /// (field name, value) in source order.
        fields: Vec<(String, HirExpr)>,
    },
    /// A lambda (11.1): parameters (inferred types from the use site), body.
    /// The block form's statements ride in `body_stmts`; an inline lambda has exactly one `Return`-shaped value expression in `body`.
    Lambda {
        params: Vec<(String, Type, Span)>,
        ret: Type,
        body: Box<HirExpr>,
        /// The block form's checked statements (§11.1: a full function); empty for the inline form.
        body_stmts: Vec<HirStmt>,
        span: Span,
        /// Stable name for the synthetic closure function (the MIR pending queue and codegen's lambda table key on it; None = auto-number).
        name: Option<String>,
    },
    /// `a channel of T` (14.3): construct a typed FIFO channel value.
    /// The element type only types the queue; both backends build the same runtime shape.
    NewChannel { span: Span },
    /// `send <v> to <ch>` (14.3): queue a deep-copied value on the channel.
    SendToChannel {
        value: Box<HirExpr>,
        channel: Box<HirExpr>,
    },
    /// `receive from <ch>` (14.3): dequeue one message (the empty-wait rule: the join barrier runs first, then the dequeue fails on still-empty).
    ReceiveFrom { channel: Box<HirExpr>, span: Span },
}

#[derive(Debug, Clone)]
pub enum HirFormatPart {
    Lit(String),
    /// An interpolated expression (the LOM provenance names it as "the `{total}` in this text").
    Value(HirExpr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

/// The M0 operator set (7.3).
/// `Div` promotes (D-10); `DivEvenly` floors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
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

// Lowering

/// Lower a checked program to HIR.
pub fn lower(program: CheckedProgram) -> HirProgram {
    let LowerTables { types, callee_spans, reads, lambda_bodies } = LowerTables {
        types: program.node_types,
        callee_spans: program.callee_spans,
        reads: program.read_spans,
        lambda_bodies: program.lambda_bodies,
    };
    let mut lx = Lowerer {
        types: &types,
        callee_spans: &callee_spans,
        reads: &reads,
        lambda_bodies: &lambda_bodies,
    };
    let mut items = Vec::new();
    let mut deinits: Vec<(String, String)> = Vec::new();
    let mut foreign: Vec<HirForeign> = Vec::new();
    let mut comptime_seq = 0usize;
    for item in program.items {
        match item {
            CheckedItem::Use { module, span } => items.push(HirItem::Use { module, span }),
            CheckedItem::Function(f) => items.push(HirItem::Function(lx.function(f))),
            CheckedItem::Structure(s) => items.push(HirItem::Structure(HirStructure {
                name: s.name,
                fields: s.fields,
            })),
            // A class lowers to its field-table Structure (the backends' field indexing is positional and shared) plus its methods as the receiver-first functions they were checked into (R-2).
            CheckedItem::Class { name, fields, methods, constructions, deinit } => {
                items.push(HirItem::Structure(HirStructure { name: name.clone(), fields }));
                for (_, m) in methods {
                    items.push(HirItem::Function(lx.function(m)));
                }
                for c in constructions {
                    items.push(HirItem::Function(lx.function(c)));
                }
                // 10.4: the finalizer rides as an ordinary function; the (class → finalizer) table tells the backends to hook it to the last-reference drop.
                if let Some(d) = deinit {
                    deinits.push((name.clone(), d.name.clone()));
                    items.push(HirItem::Function(lx.function(d)));
                }
            }
            CheckedItem::Test(t) => items.push(HirItem::Test(lx.function(t))),
            CheckedItem::Foreign { library, functions } => {
                for f in functions {
                    foreign.push(HirForeign {
                        name: f.name,
                        symbol: f.symbol,
                        library: library.clone(),
                        params: f.params,
                        ret: f.ret,
                    });
                }
            }
            CheckedItem::Comptime { functions, body, exports, span } => {
                // The region's functions are ordinary functions.
                for f in functions {
                    items.push(HirItem::Function(lx.function(f)));
                }
                // One placeholder bind per exported name: the driver replaces its value with the compile-time constant after evaluation.
                // The local (and its type) must exist in main's scope either way, because runtime code reads the name.
                for (name, ty) in &exports {
                    let value = placeholder_expr(ty, span);
                    items.push(HirItem::Main(HirStmt {
                        kind: HirStmtKind::Bind {
                            mutable: false,
                            name: name.clone(),
                            name_span: span,
                            value,
                        },
                        span,
                    }));
                }
                comptime_seq += 1;
                items.push(HirItem::Comptime(HirComptime {
                    name: format!("%comptime {comptime_seq}"),
                    body: body.into_iter().map(|s| lx.stmt(s)).collect(),
                    exports,
                    span,
                }));
            }
            CheckedItem::Kind(k) => items.push(HirItem::Kind(HirKind { name: k.name, variants: k.variants })),
            CheckedItem::Stmt(s) => items.push(HirItem::Main(lx.stmt(s))),
        }
    }
    HirProgram { items, deinits, iface_dispatch: program.iface_dispatch, foreign }
}

/// 16.2: a default value of `ty`, used to declare the runtime slot of a compile-time export.
/// The driver replaces the value with the evaluated constant; the shape and type here only need to be valid MIR.
fn placeholder_expr(ty: &Type, span: Span) -> HirExpr {
    let kind = match ty {
        Type::Number | Type::NumericLit => HirExprKind::Int(0),
        Type::Decimal => HirExprKind::Float(0.0),
        Type::Text => HirExprKind::Text(String::new()),
        Type::Boolean => HirExprKind::Bool(false),
        Type::List(_) => HirExprKind::List(Vec::new()),
        Type::Map(_, _) => HirExprKind::Map(Vec::new()),
        Type::Pair(a, b) => HirExprKind::Pair(
            Box::new(placeholder_expr(a, span)),
            Box::new(placeholder_expr(b, span)),
        ),
        // sema refuses every other export type (E0409).
        _ => HirExprKind::Int(0),
    };
    HirExpr { kind, ty: ty.clone(), span }
}

/// Owned side tables from sema; the `Lowerer` borrows them.
struct LowerTables {
    types: HashMap<Span, Type>,
    callee_spans: HashMap<Span, Span>,
    reads: HashSet<Span>,
    lambda_bodies: HashMap<Span, Vec<CheckedStmt>>,
}

struct Lowerer<'t> {
    types: &'t HashMap<Span, Type>,
    callee_spans: &'t HashMap<Span, Span>,
    reads: &'t HashSet<Span>,
    lambda_bodies: &'t HashMap<Span, Vec<CheckedStmt>>,
}

impl<'t> Lowerer<'t> {
    /// The checked type of the node at `span`.
    /// The type table covers every node sema checked; interpolation bodies re-lex with local spans, so those children may be absent; they fall back to the node default (`Error`), which the interpreter handles and the backend never sees in a clean program.
    fn ty(&self, span: Span, fallback: Type) -> Type {
        self.types.get(&span).cloned().unwrap_or(fallback)
    }

    fn function(&mut self, f: lagom_sema::CheckedFunction) -> HirFunction {
        let ret_declared = f.returns.is_some();
        let body: Vec<HirStmt> = f.body.into_iter().map(|s| self.stmt(s)).collect();
        HirFunction {
            name: f.name,
            name_span: f.name_span,
            params: f.params.into_iter().map(|p| (p.name, p.ty, p.span)).collect(),
            ret: f.returns.unwrap_or(Type::Number),
            can_fail: f.can_fail,
            exported: f.exported,
            ret_declared,
            body,
            span: f.span,
        }
    }

    fn stmt(&mut self, s: CheckedStmt) -> HirStmt {
        let span = s.span;
        let kind = match s.kind {
            CheckedStmtKind::Make { mutable, name, value } => HirStmtKind::Bind {
                mutable,
                name_span: span,
                name,
                value: self.expr(value),
            },
            CheckedStmtKind::Set { target, value } => HirStmtKind::Assign {
                target: self.target(target),
                value: self.expr(value),
            },
            CheckedStmtKind::Change { decrease, target, value } => HirStmtKind::AssignOp {
                target: self.target(target),
                increase: !decrease,
                value: self.expr(value),
            },
            CheckedStmtKind::If { branches, otherwise } => HirStmtKind::If {
                branches: branches
                    .into_iter()
                    .map(|(c, b)| {
                        let cspan = c.span();
                        (self.expr(c), b.into_iter().map(|s| self.stmt(s)).collect(), cspan)
                    })
                    .collect(),
                otherwise: otherwise.map(|b| b.into_iter().map(|s| self.stmt(s)).collect()),
            },
            CheckedStmtKind::RepeatCount { times, binding, body } => HirStmtKind::RepeatCount {
                times,
                times_span: span,
                binding: binding.map(|b| (b, span)),
                body: body.into_iter().map(|s| self.stmt(s)).collect(),
            },
            CheckedStmtKind::RepeatWhile { cond, body } => HirStmtKind::RepeatWhile {
                cond: self.expr(cond),
                body: body.into_iter().map(|s| self.stmt(s)).collect(),
            },
            CheckedStmtKind::RepeatForEach {
                item,
                index,
                iter,
                poll_elem,
                body,
            } => {
                let ispan = iter.span();
                let mut lowered = self.expr(iter);
                lowered.span = ispan;
                HirStmtKind::RepeatForEach {
                    item: (item, span),
                    index: index.map(|i| (i, span)),
                    iter: lowered,
                    poll_elem,
                    body: body.into_iter().map(|s| self.stmt(s)).collect(),
                }
            }
            CheckedStmtKind::Unsafe { body } => HirStmtKind::Unsafe {
                body: body.into_iter().map(|s| self.stmt(s)).collect(),
            },
            CheckedStmtKind::Within { body } => HirStmtKind::Within {
                body: body.into_iter().map(|s| self.stmt(s)).collect(),
            },
            CheckedStmtKind::Stop => HirStmtKind::Stop,
            CheckedStmtKind::Next => HirStmtKind::Next,
            CheckedStmtKind::GiveBack { value } => HirStmtKind::Return {
                value: self.expr(value),
            },
            CheckedStmtKind::FailWith { value } => HirStmtKind::Fail {
                message: self.expr(value),
            },
            CheckedStmtKind::Attempt { inner, tail } => HirStmtKind::Attempt {
                inner: self.expr(inner),
                tail: tail.map(|t| self.tail(t)),
            },
            CheckedStmtKind::CheckThat { expr } => {
                // Extract the comparison shape (G-4) before consuming expr: when the checked expression IS a comparison, lower it once and reuse the two operand nodes for both the boolean value and the failure report's sides.
                let cmp_shape = match &expr.expr {
                    lagom_ast::Expr::Binary { op, left, right, .. } => {
                        match op {
                            lagom_ast::BinOp::Equal
                            | lagom_ast::BinOp::NotEqual
                            | lagom_ast::BinOp::Greater
                            | lagom_ast::BinOp::Less
                            | lagom_ast::BinOp::AtLeast
                            | lagom_ast::BinOp::AtMost => Some((*op, left, right)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                match cmp_shape {
                    Some((op, left, right)) => {
                        let lspan = lagom_sema::expr_span(left);
                        let rspan = lagom_sema::expr_span(right);
                        let lty = self.ty(lspan, Type::Error);
                        let rty = self.ty(rspan, Type::Error);
                        let l = self.expr(TypedExpr { expr: (**left).clone(), ty: lty });
                        let r = self.expr(TypedExpr { expr: (**right).clone(), ty: rty });
                        let bop = lower_binop(op);
                        let value = HirExpr {
                            kind: HirExprKind::Binary {
                                op: bop,
                                left: Box::new(l.clone()),
                                right: Box::new(r.clone()),
                            },
                            ty: Type::Boolean,
                            span: expr.span(),
                        };
                        HirStmtKind::Check {
                            expr: value,
                            cmp: Some((bop, Box::new(l), Box::new(r))),
                        }
                    }
                    None => HirStmtKind::Check {
                        expr: self.expr(expr),
                        cmp: None,
                    },
                }
            }
            CheckedStmtKind::TryMany { times, bindings, body } => {
                let mut inner = Vec::with_capacity(bindings.len() + 1);
                let mut context = Vec::with_capacity(bindings.len());
                for (name, name_span, from, to) in bindings {
                    let from = self.expr(from);
                    let to = self.expr(to);
                    let value = HirExpr {
                        kind: HirExprKind::Call {
                            callee: "random".to_string(),
                            callee_span: name_span,
                            args: vec![from, to],
                        },
                        ty: Type::Number,
                        span: name_span,
                    };
                    inner.push(HirStmt {
                        kind: HirStmtKind::Bind {
                            mutable: false,
                            name: name.clone(),
                            name_span,
                            value,
                        },
                        span: name_span,
                    });
                    context.push((
                        name.clone(),
                        HirExpr {
                            kind: HirExprKind::Local(name.clone()),
                            ty: Type::Number,
                            span: name_span,
                        },
                    ));
                }
                inner.push(HirStmt {
                    kind: HirStmtKind::PropertyContext {
                        bindings: context,
                        body: body.into_iter().map(|s| self.stmt(s)).collect(),
                    },
                    span,
                });
                HirStmtKind::RepeatCount {
                    times,
                    times_span: span,
                    binding: None,
                    body: inner,
                }
            }
            CheckedStmtKind::Match { scrutinee, arms, otherwise } => {
                let scrut = self.expr(scrutinee);
                let out_arms = arms
                    .into_iter()
                    .map(|(pat, body)| {
                        let hp = self.pattern(pat);
                        let hb = body.into_iter().map(|s| self.stmt(s)).collect();
                        (hp, hb)
                    })
                    .collect();
                let out_otherwise =
                    otherwise.map(|b| b.into_iter().map(|s| self.stmt(s)).collect());
                HirStmtKind::Match { scrutinee: scrut, arms: out_arms, otherwise: out_otherwise }
            }
            CheckedStmtKind::ExprStmt { expr } => {
                HirStmtKind::Effect(self.expr(expr))
            }
            // 14.2: the task body rides the lambda side table exactly like a block lambda; MIR enqueues the synthetic function and emits the spawn.
            // `keep_going` selects the supervision mode at the join.
            CheckedStmtKind::StartTask {
                lambda_span,
                keep_going,
            } => {
                // The task body IS a zero-param block lambda: reuse the block form's lowering (checked statements from the side table, full-function semantics) so a task body can do anything a function can.
                // The closure value is discarded at the spawn.
                let lspan = lambda_span;
                let (lbody, _ret, body_stmts) = match self.lambda_bodies.get(&lspan) {
                    Some(stmts) => {
                        let lowered: Vec<HirStmt> =
                            stmts.clone().into_iter().map(|s| self.stmt(s)).collect();
                        (HirExprKind::Nothing, Type::Error, lowered)
                    }
                    None => (HirExprKind::Nothing, Type::Error, Vec::new()),
                };
                HirStmtKind::StartTask {
                    task: HirExpr {
                        kind: HirExprKind::Lambda {
                            params: Vec::new(),
                            ret: Type::Error,
                            body: Box::new(HirExpr {
                                kind: lbody,
                                ty: Type::Error,
                                span: lspan,
                            }),
                            body_stmts,
                            span: lspan,
                            name: None,
                        },
                        ty: Type::Error,
                        // The closure VALUE is built at the spawn statement; its body's first line belongs to the synthetic function, not to the enclosing frame.
                        // Keeping lspan here made a breakpoint on a task-body line stop in the spawner before the task ever ran.
                        span,
                    },
                    keep_going,
                }
            }
            CheckedStmtKind::WaitForAllTasks => HirStmtKind::WaitAllTasks,
        };
        HirStmt { kind, span }
    }

    /// Lower a checked pattern.
    /// Field sub-patterns keep their spans; binding spans are the binding's own (the MIR uses them for the local slot).
    fn pattern(&mut self, p: lagom_sema::CheckedPattern) -> HirPattern {
        match p {
            lagom_sema::CheckedPattern::Literal { value, span } => {
                HirPattern::Literal { value: lower_pattern_literal(value), span }
            }
            lagom_sema::CheckedPattern::Variant { kind, variant, fields } => HirPattern::Variant {
                kind,
                variant,
                fields: fields
                    .into_iter()
                    .map(|(n, sub)| (n, self.pattern(sub)))
                    .collect(),
            },
            lagom_sema::CheckedPattern::Something { inner, span } => {
                HirPattern::Something { inner: Box::new(self.pattern(*inner)), span }
            }
            lagom_sema::CheckedPattern::Pair { first, second, span } => HirPattern::Pair {
                first: Box::new(self.pattern(*first)),
                second: Box::new(self.pattern(*second)),
                span,
            },
            lagom_sema::CheckedPattern::Binding { name, span } => HirPattern::Binding { name, span },
            lagom_sema::CheckedPattern::Wildcard => HirPattern::Wildcard,
        }
    }

    fn tail(&mut self, t: CheckedAttemptTail) -> HirAttemptTail {
        match t {
            CheckedAttemptTail::Propagate => HirAttemptTail::Propagate,
            CheckedAttemptTail::IfItFails { then_block, otherwise } => HirAttemptTail::IfItFails {
                then_block: then_block.into_iter().map(|s| self.stmt(s)).collect(),
                otherwise: otherwise.map(|b| b.into_iter().map(|s| self.stmt(s)).collect()),
            },
            CheckedAttemptTail::As { name, name_span, block, otherwise } => HirAttemptTail::As {
                name,
                name_span,
                block: block.into_iter().map(|s| self.stmt(s)).collect(),
                otherwise: otherwise.map(|b| b.into_iter().map(|s| self.stmt(s)).collect()),
            },
        }
    }

    fn target(&mut self, t: lagom_sema::TypedTarget) -> HirPlace {
        HirPlace {
            base: t.base,
            base_span: t.span,
            path: t
                .accessors
                .into_iter()
                .map(|a| match a {
                    lagom_sema::TypedAccessor::At { index } => {
                        let ispan = index.span();
                        let mut e = self.expr(index);
                        e.span = ispan;
                        HirAccess::Index(e)
                    }
                    lagom_sema::TypedAccessor::Of { field } => {
                        HirAccess::Field(field, t.span)
                    }
                })
                .collect(),
            span: t.span,
        }
    }

    fn expr(&mut self, e: TypedExpr) -> HirExpr {
        let span = e.span();
        let ty = self.ty(span, e.ty.clone());
        let kind = self.expr_kind(e);
        HirExpr { kind, ty, span }
    }

    fn expr_kind(&mut self, e: TypedExpr) -> HirExprKind {
        match e.expr {
            lagom_ast::Expr::Int { value, .. } => HirExprKind::Int(value),
            lagom_ast::Expr::Float { value, .. } => HirExprKind::Float(value),
            lagom_ast::Expr::Text { value, .. } => HirExprKind::Text(value),
            lagom_ast::Expr::Bool { value, .. } => HirExprKind::Bool(value),
            lagom_ast::Expr::Nothing { .. } => HirExprKind::Nothing,
            lagom_ast::Expr::Name { name, .. } => HirExprKind::Local(name.display()),
            lagom_ast::Expr::Interp { parts, .. } => HirExprKind::Format {
                parts: parts
                    .into_iter()
                    .map(|p| match p {
                        lagom_ast::InterpPart::Lit(s) => HirFormatPart::Lit(s),
                        lagom_ast::InterpPart::Expr(inner) => {
                            let ispan = lagom_sema::expr_span(&inner);
                            let ity = self.ty(ispan, Type::Error);
                            let mut lowered = self.expr(TypedExpr { expr: inner, ty: ity.clone() });
                            lowered.ty = ity;
                            HirFormatPart::Value(lowered)
                        }
                    })
                    .collect(),
            },
            lagom_ast::Expr::Group { inner, .. } => {
                // Parenthesization is not semantic; the inner expression is lowered with the group's own span preserved on the child.
                let ispan = lagom_sema::expr_span(&inner);
                let ity = self.ty(ispan, Type::Error);
                let mut lowered = self.expr(TypedExpr { expr: *inner, ty: ity });
                lowered.span = ispan;
                lowered.kind
            }
            lagom_ast::Expr::Neg { inner, .. } => {
                let ispan = lagom_sema::expr_span(&inner);
                let ity = self.ty(ispan, Type::Error);
                let mut lowered = self.expr(TypedExpr { expr: *inner, ty: ity });
                lowered.span = ispan;
                HirExprKind::Unary {
                    op: UnOp::Neg,
                    inner: Box::new(lowered),
                }
            }
            lagom_ast::Expr::Not { inner, .. } => {
                let ispan = lagom_sema::expr_span(&inner);
                let ity = self.ty(ispan, Type::Boolean);
                let mut lowered = self.expr(TypedExpr { expr: *inner, ty: ity });
                lowered.span = ispan;
                HirExprKind::Unary {
                    op: UnOp::Not,
                    inner: Box::new(lowered),
                }
            }
            lagom_ast::Expr::Binary { op, left, right, .. } => {
                let lspan = lagom_sema::expr_span(&left);
                let rspan = lagom_sema::expr_span(&right);
                let lty = self.ty(lspan, Type::Error);
                let rty = self.ty(rspan, Type::Error);
                let mut l = self.expr(TypedExpr { expr: *left, ty: lty });
                let mut r = self.expr(TypedExpr { expr: *right, ty: rty });
                l.span = lspan;
                r.span = rspan;
                HirExprKind::Binary {
                    op: lower_binop(op),
                    left: Box::new(l),
                    right: Box::new(r),
                }
            }
            // 14.3: `a channel of T`: the element type types the queue only; the runtime value is the channel itself.
            lagom_ast::Expr::ChannelLit { span, .. } => HirExprKind::NewChannel { span },
            lagom_ast::Expr::ListLit { elements, .. } => HirExprKind::List(
                elements
                    .into_iter()
                    .map(|el| {
                        let es = lagom_sema::expr_span(&el);
                        let ety = self.ty(es, Type::Error);
                        let mut lowered = self.expr(TypedExpr { expr: el, ty: ety });
                        lowered.span = es;
                        lowered
                    })
                    .collect(),
            ),
            lagom_ast::Expr::MapLit { entries, .. } => HirExprKind::Map(
                entries
                    .into_iter()
                    .map(|(k, v)| {
                        let ks = lagom_sema::expr_span(&k);
                        let vs = lagom_sema::expr_span(&v);
                        let kty = self.ty(ks, Type::Error);
                        let vty = self.ty(vs, Type::Error);
                        let mut lk = self.expr(TypedExpr { expr: k, ty: kty });
                        let mut lv = self.expr(TypedExpr { expr: v, ty: vty });
                        lk.span = ks;
                        lv.span = vs;
                        (lk, lv)
                    })
                    .collect(),
            ),
            lagom_ast::Expr::PairLit { first, second, .. } => {
                let fs = lagom_sema::expr_span(&first);
                let ss = lagom_sema::expr_span(&second);
                let fty = self.ty(fs, Type::Error);
                let sty = self.ty(ss, Type::Error);
                let mut f = self.expr(TypedExpr { expr: *first, ty: fty });
                let mut s = self.expr(TypedExpr { expr: *second, ty: sty });
                f.span = fs;
                s.span = ss;
                HirExprKind::Pair(Box::new(f), Box::new(s))
            }
            lagom_ast::Expr::StructLit { name, fields, .. } => HirExprKind::StructLit {
                name: name.display(),
                fields: fields
                    .into_iter()
                    .map(|(n, v)| {
                        let vs = lagom_sema::expr_span(&v);
                        let vty = self.ty(vs, Type::Error);
                        let mut lowered = self.expr(TypedExpr { expr: v, ty: vty });
                        lowered.span = vs;
                        (n.display(), lowered, n.span)
                    })
                    .collect(),
            },
            lagom_ast::Expr::NewObject { name, fields, .. } => HirExprKind::NewObject {
                name: name.display(),
                fields: fields
                    .into_iter()
                    .map(|(n, v)| {
                        let vs = lagom_sema::expr_span(&v);
                        let vty = self.ty(vs, Type::Error);
                        let mut lowered = self.expr(TypedExpr { expr: v, ty: vty });
                        lowered.span = vs;
                        (n.display(), lowered, n.span)
                    })
                    .collect(),
            },
            lagom_ast::Expr::AttemptExpr { expr, .. } => {
                let ispan = lagom_sema::expr_span(&expr);
                let ity = self.ty(ispan, Type::Error);
                let mut lowered = self.expr(TypedExpr { expr: *expr, ty: ity });
                lowered.span = ispan;
                HirExprKind::Attempt(Box::new(lowered))
            }
            lagom_ast::Expr::VariantLit { name, fields, .. } => HirExprKind::VariantLit {
                variant: name.display(),
                fields: fields
                    .into_iter()
                    .map(|(n, v)| {
                        let vs = lagom_sema::expr_span(&v);
                        let vty = self.ty(vs, Type::Error);
                        let mut lowered = self.expr(TypedExpr { expr: v, ty: vty });
                        lowered.span = vs;
                        (n.display(), lowered)
                    })
                    .collect(),
            },
            lagom_ast::Expr::Lambda { params, body, span } => {
                // Inline lambdas carry their value expression; the block form (§11.1: a full function) carries its checked statements.
                // Sema records them in the `lambda_bodies` side table keyed by the lambda's span, and MIR lowers them inside the synthetic closure function.
                let (lbody, ret, body_stmts) = match body {
                    lagom_ast::LambdaBody::Inline(inner) => {
                        let ispan = lagom_sema::expr_span(&inner);
                        let ity = self.ty(ispan, Type::Error);
                        let mut lowered = self.expr(TypedExpr { expr: (*inner).clone(), ty: ity });
                        lowered.span = ispan;
                        (lowered, Type::Error, Vec::new())
                    }
                    lagom_ast::LambdaBody::Block(_) => {
                        match self.lambda_bodies.get(&span) {
                            Some(stmts) => {
                                let lowered: Vec<HirStmt> =
                                    stmts.clone().into_iter().map(|s| self.stmt(s)).collect();
                                // The checked return type rides the lambda's node type (recorded at the lambda's span).
                                let rty = self.ty(span, Type::Error);
                                let r = match rty {
                                    Type::Function(_, r) => (*r).clone(),
                                    other => other,
                                };
                                (HirExpr { kind: HirExprKind::Nothing, ty: r.clone(), span }, r, lowered)
                            }
                            None => (
                                HirExpr { kind: HirExprKind::Nothing, ty: Type::Error, span },
                                Type::Error,
                                Vec::new(),
                            ),
                        }
                    }
                };
                HirExprKind::Lambda {
                    params: params
                        .into_iter()
                        .map(|p| {
                            let pname = p.display();
                            let pty = self.ty(p.span, Type::Error);
                            (pname, pty, p.span)
                        })
                        .collect(),
                    ret,
                    body: Box::new(lbody),
                    body_stmts,
                    span,
                    name: None,
                }
            }
            lagom_ast::Expr::SomeValue { value, .. } => {
                // G-21: the option construction IS the value (options are value-or-`nothing` at the value level, D-34), so no wrapper instruction is needed on either backend.
                let vspan = lagom_sema::expr_span(&value);
                let vty = self.ty(vspan, Type::Error);
                let mut lowered = self.expr(TypedExpr { expr: *value, ty: vty });
                lowered.span = vspan;
                lowered.kind
            }
            lagom_ast::Expr::Call(call) => self.call(*call),
        }
    }

    /// Classify a resolved call.
    /// Sema tags flowing reads precisely (`read_spans`): `name of p` becomes `Field`, `things at 2` becomes `Index`; everything else is an ordinary `Call`, args in call order.
    fn call(&mut self, call: lagom_ast::CallExpr) -> HirExprKind {
        let callee = call.callee.display();
        let callee_span = *self
            .callee_spans
            .get(&call.span)
            .unwrap_or(&call.callee.span);
        // 14.3 channel builtins: `send v to ch` (a statement-shaped call) and `receive from ch` (a value-producing read) lower to dedicated ops so both backends share the queue semantics, not ordinary calls.
        if callee == "send" {
            let first = call.first.as_ref().map(|a| (*a.expr).clone());
            let chan = call
                .preps
                .iter()
                .find(|(p, _)| *p == lagom_ast::Prep::To)
                .map(|(_, a)| (*a.expr).clone());
            if let (Some(value), Some(channel)) = (first, chan) {
                let vspan = lagom_sema::expr_span(&value);
                let vty = self.ty(vspan, Type::Error);
                let value = self.expr(TypedExpr { expr: value, ty: vty });
                let cspan = lagom_sema::expr_span(&channel);
                let cty = self.ty(cspan, Type::Error);
                let channel = self.expr(TypedExpr { expr: channel, ty: cty });
                return HirExprKind::SendToChannel {
                    value: Box::new(value),
                    channel: Box::new(channel),
                };
            }
        }
        if callee == "receive" {
            let chan = call
                .preps
                .iter()
                .find(|(p, _)| *p == lagom_ast::Prep::From)
                .map(|(_, a)| (*a.expr).clone());
            if let Some(channel) = chan {
                let cspan = lagom_sema::expr_span(&channel);
                let cty = self.ty(cspan, Type::Error);
                let channel = self.expr(TypedExpr { expr: channel, ty: cty });
                return HirExprKind::ReceiveFrom {
                    channel: Box::new(channel),
                    span: call.span,
                };
            }
        }
        let is_read = self.reads.contains(&call.span);
        if is_read {
            if let Some((lagom_ast::Prep::Of, a)) = call.preps.first() {
                let base_ty = self.ty(a.span, Type::Error);
                let mut base = self.expr(TypedExpr { expr: *a.expr.clone(), ty: base_ty });
                base.span = a.span;
                return HirExprKind::Field {
                    base: Box::new(base),
                    field: callee,
                    field_span: callee_span,
                };
            }
            if let Some(at) = call.preps.iter().find(|(p, _)| *p == lagom_ast::Prep::At) {
                // `at` read: the callee is the base name, the `at` argument the index (`things at 2`).
                // The parser puts prepositional arguments in `preps`, not `first`.
                let base_ty = self.ty(call.callee.span, Type::Error);
                let base = HirExpr {
                    kind: HirExprKind::Local(callee.clone()),
                    ty: base_ty.clone(),
                    span: call.callee.span,
                };
                let idx_ty = self.ty(at.1.span, Type::Error);
                let mut index = self.expr(TypedExpr { expr: (*at.1.expr).clone(), ty: idx_ty });
                index.span = at.1.span;
                return HirExprKind::Index {
                    base: Box::new(base),
                    index: Box::new(index),
                };
            }
        }
        // Ordinary call: gather args in call order.
        let mut args: Vec<lagom_ast::Expr> = Vec::new();
        if let Some(first) = call.first {
            args.push(*first.expr);
        }
        for (_, a) in call.preps {
            args.push(*a.expr);
        }
        for a in call.and_args {
            args.push(*a.expr);
        }
        for (_, a) in call.with_args {
            args.push(*a.expr);
        }
        // The `using` lambda survives sema's rebuild (the desugared inline lambda is the checked form) and is the trailing argument (R-3's fixed suffix order).
        // Append it so MIR's combinator ops see the closure value as their function operand.
        if let Some(lam) = call.using_arg {
            args.push(*lam);
        }
        let lowered: Vec<HirExpr> = args
            .into_iter()
            .map(|a| {
                let aspan = lagom_sema::expr_span(&a);
                let aty = self.ty(aspan, Type::Error);
                let mut l = self.expr(TypedExpr { expr: a, ty: aty });
                l.span = aspan;
                l
            })
            .collect();
        HirExprKind::Call { callee, callee_span, args: lowered }
    }
}

fn lower_pattern_literal(value: lagom_ast_pub::PatternLiteral) -> HirPatternLiteral {
    match value {
        lagom_ast_pub::PatternLiteral::Int(v) => HirPatternLiteral::Int(v),
        lagom_ast_pub::PatternLiteral::Float(v) => HirPatternLiteral::Float(v),
        lagom_ast_pub::PatternLiteral::Text(v) => HirPatternLiteral::Text(v),
        lagom_ast_pub::PatternLiteral::Bool(v) => HirPatternLiteral::Bool(v),
        lagom_ast_pub::PatternLiteral::Nothing => HirPatternLiteral::Nothing,
    }
}

fn lower_binop(op: lagom_ast::BinOp) -> BinOp {
    use lagom_ast::BinOp::*;
    match op {
        Add => BinOp::Add,
        Sub => BinOp::Sub,
        Mul => BinOp::Mul,
        Div => BinOp::Div,
        DivEvenly => BinOp::DivEvenly,
        Rem => BinOp::Rem,
        And => BinOp::And,
        Or => BinOp::Or,
        Equal => BinOp::Equal,
        NotEqual => BinOp::NotEqual,
        Greater => BinOp::Greater,
        Less => BinOp::Less,
        AtLeast => BinOp::AtLeast,
        AtMost => BinOp::AtMost,
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;
    use lagom_diagnostics::Span;
    use lagom_sema::CheckedPattern;

    /// Parse, check and lower a complete program; panics with the diagnostic list
    /// when a stage rejects the test source.
    fn lower_src(src: &str) -> HirProgram {
        let (program, diags) = lagom_parser::parse(src);
        assert!(
            diags.is_empty(),
            "parse errors for {src:?}: {:?}",
            diags.iter().map(|d| (&d.code, &d.message)).collect::<Vec<_>>()
        );
        let checked = lagom_sema::check(&program, src);
        assert!(
            !checked.diags.has_errors(),
            "sema errors for {src:?}: {:?}",
            checked
                .diags
                .items
                .iter()
                .filter(|d| matches!(d.severity, lagom_diagnostics::Severity::Error))
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        lower(checked)
    }

    fn mains(p: &HirProgram) -> Vec<&HirStmt> {
        p.items
            .iter()
            .filter_map(|i| match i {
                HirItem::Main(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    fn function<'a>(p: &'a HirProgram, name: &str) -> &'a HirFunction {
        p.items
            .iter()
            .find_map(|i| match i {
                HirItem::Function(f) | HirItem::Test(f) if f.name == name => Some(f),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no function named {name} in {:?}", p.items))
    }

    fn test_function(p: &HirProgram) -> &HirFunction {
        p.items
            .iter()
            .find_map(|i| match i {
                HirItem::Test(f) => Some(f),
                _ => None,
            })
            .expect("a test function")
    }

    fn binding<'a>(p: &'a HirProgram, name: &str) -> &'a HirExpr {
        mains(p)
            .iter()
            .find_map(|s| match &s.kind {
                HirStmtKind::Bind { name: n, value, .. } if n == name => Some(value),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no top-level binding named {name}"))
    }

    fn effect_expr(stmt: &HirStmt) -> &HirExpr {
        match &stmt.kind {
            HirStmtKind::Effect(e) => e,
            other => panic!("expected an effect statement, got {other:?}"),
        }
    }

    fn call_of(e: &HirExpr) -> (&str, &[HirExpr]) {
        match &e.kind {
            HirExprKind::Call { callee, args, .. } => (callee.as_str(), args.as_slice()),
            other => panic!("expected a call, got {other:?}"),
        }
    }

    fn binary_of(e: &HirExpr) -> (BinOp, &HirExpr, &HirExpr) {
        match &e.kind {
            HirExprKind::Binary { op, left, right } => (*op, left, right),
            other => panic!("expected a binary expression, got {other:?}"),
        }
    }

    // ---- direct helper coverage ----

    #[test]
    fn lower_binop_maps_every_ast_operator_distinctly() {
        use lagom_ast_pub::BinOp as A;
        let cases = [
            (A::Add, BinOp::Add),
            (A::Sub, BinOp::Sub),
            (A::Mul, BinOp::Mul),
            (A::Div, BinOp::Div),
            (A::DivEvenly, BinOp::DivEvenly),
            (A::Rem, BinOp::Rem),
            (A::And, BinOp::And),
            (A::Or, BinOp::Or),
            (A::Equal, BinOp::Equal),
            (A::NotEqual, BinOp::NotEqual),
            (A::Greater, BinOp::Greater),
            (A::Less, BinOp::Less),
            (A::AtLeast, BinOp::AtLeast),
            (A::AtMost, BinOp::AtMost),
        ];
        assert_eq!(cases.len(), 14);
        for (ast_op, hir_op) in cases {
            assert_eq!(lower_binop(ast_op), hir_op, "mapping for {ast_op:?}");
        }
        assert_ne!(lower_binop(A::And), lower_binop(A::Or));
        assert_ne!(lower_binop(A::Div), lower_binop(A::DivEvenly));
    }

    #[test]
    fn lower_pattern_literal_maps_every_ast_literal() {
        use lagom_ast_pub::PatternLiteral as P;
        assert!(matches!(lower_pattern_literal(P::Int(7)), HirPatternLiteral::Int(7)));
        assert!(matches!(lower_pattern_literal(P::Float(1.5)), HirPatternLiteral::Float(f) if f == 1.5));
        match lower_pattern_literal(P::Text("go".into())) {
            HirPatternLiteral::Text(t) => assert_eq!(t, "go"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(lower_pattern_literal(P::Bool(true)), HirPatternLiteral::Bool(true)));
        assert!(matches!(lower_pattern_literal(P::Bool(false)), HirPatternLiteral::Bool(false)));
        assert!(matches!(lower_pattern_literal(P::Nothing), HirPatternLiteral::Nothing));
        assert!(matches!(lower_pattern_literal(P::Int(0)), HirPatternLiteral::Int(0)));
        assert!(!matches!(lower_pattern_literal(P::Int(0)), HirPatternLiteral::Nothing));
    }

    #[test]
    fn lowerer_pattern_covers_wildcard_binding_and_literals() {
        let types = HashMap::new();
        let callee_spans = HashMap::new();
        let reads = HashSet::new();
        let lambda_bodies = HashMap::new();
        let mut lx = Lowerer {
            types: &types,
            callee_spans: &callee_spans,
            reads: &reads,
            lambda_bodies: &lambda_bodies,
        };
        assert!(matches!(lx.pattern(CheckedPattern::Wildcard), HirPattern::Wildcard));
        match lx.pattern(CheckedPattern::Binding { name: "x".into(), span: Span::new(1, 2) }) {
            HirPattern::Binding { name, span } => {
                assert_eq!(name, "x");
                assert_eq!(span, Span::new(1, 2));
            }
            other => panic!("{other:?}"),
        }
        match lx.pattern(CheckedPattern::Literal {
            value: lagom_ast_pub::PatternLiteral::Int(4),
            span: Span::new(3, 4),
        }) {
            HirPattern::Literal { value: HirPatternLiteral::Int(4), span } => {
                assert_eq!(span, Span::new(3, 4));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn placeholder_expr_covers_every_value_type() {
        let sp = Span::new(5, 9);
        let cases: Vec<(Type, fn(&HirExprKind) -> bool)> = vec![
            (Type::Number, |k| matches!(k, HirExprKind::Int(0))),
            (Type::NumericLit, |k| matches!(k, HirExprKind::Int(0))),
            (Type::Decimal, |k| matches!(k, HirExprKind::Float(f) if *f == 0.0)),
            (Type::Text, |k| matches!(k, HirExprKind::Text(t) if t.is_empty())),
            (Type::Boolean, |k| matches!(k, HirExprKind::Bool(false))),
            (Type::List(Box::new(Type::Number)), |k| matches!(k, HirExprKind::List(v) if v.is_empty())),
            (
                Type::Map(Box::new(Type::Text), Box::new(Type::Number)),
                |k| matches!(k, HirExprKind::Map(v) if v.is_empty()),
            ),
            (Type::Pair(Box::new(Type::Number), Box::new(Type::Text)), |k| {
                matches!(k, HirExprKind::Pair(a, b)
                    if matches!(a.kind, HirExprKind::Int(0))
                        && matches!(&b.kind, HirExprKind::Text(t) if t.is_empty()))
            }),
            // Types sema refuses as exports still produce a valid placeholder shape.
            (Type::Struct("player".into()), |k| matches!(k, HirExprKind::Int(0))),
            (Type::Error, |k| matches!(k, HirExprKind::Int(0))),
        ];
        for (ty, check) in cases {
            let e = placeholder_expr(&ty, sp);
            assert_eq!(e.span, sp);
            assert_eq!(e.ty, ty);
            assert!(check(&e.kind), "placeholder kind for {ty:?} was {:?}", e.kind);
        }
    }

    // ---- binary and unary operators ----

    #[test]
    fn every_binary_operator_lowers_to_its_own_hir_operator() {
        let src = "\
make a equal to 1 plus 2
make b equal to 1 minus 2
make c equal to 1 times 2
make d equal to 1 divided by 2
make e equal to 1 divided evenly by 2
make f equal to 1 remainder of 2
make g equal to true and false
make h equal to true or false
make i equal to 1 is equal to 2
make j equal to 1 is not equal to 2
make k equal to 1 is greater than 2
make l equal to 1 is less than 2
make m equal to 1 is at least 2
make n equal to 1 is at most 2
";
        let p = lower_src(src);
        let expected = [
            ("a", BinOp::Add),
            ("b", BinOp::Sub),
            ("c", BinOp::Mul),
            ("d", BinOp::Div),
            ("e", BinOp::DivEvenly),
            ("f", BinOp::Rem),
            ("g", BinOp::And),
            ("h", BinOp::Or),
            ("i", BinOp::Equal),
            ("j", BinOp::NotEqual),
            ("k", BinOp::Greater),
            ("l", BinOp::Less),
            ("m", BinOp::AtLeast),
            ("n", BinOp::AtMost),
        ];
        for (name, want) in expected {
            let e = binding(&p, name);
            let (op, left, right) = binary_of(e);
            assert_eq!(op, want, "operator for {name}");
            assert!(
                matches!(left.kind, HirExprKind::Int(1) | HirExprKind::Bool(true)),
                "left operand of {name}: {left:?}"
            );
            assert!(
                matches!(right.kind, HirExprKind::Int(2) | HirExprKind::Bool(false)),
                "right operand of {name}: {right:?}"
            );
            match want {
                BinOp::And | BinOp::Or => assert_eq!(e.ty, Type::Boolean, "{name}"),
                BinOp::Equal | BinOp::NotEqual | BinOp::Greater | BinOp::Less | BinOp::AtLeast | BinOp::AtMost => {
                    assert_eq!(e.ty, Type::Boolean, "{name}")
                }
                BinOp::Div => assert_eq!(e.ty, Type::Decimal, "true division promotes to decimal"),
                _ => assert_eq!(e.ty, Type::Number, "{name}"),
            }
        }
    }

    #[test]
    fn boolean_operators_keep_precedence_and_short_circuit_nodes_distinct() {
        // or binds looser than and, and not binds tighter than and.
        let p = lower_src(
            "make a equal to true or false and true\n\
             make b equal to true and false or true\n\
             make c equal to not true and false\n\
             make d equal to not (true and false)\n",
        );
        let (op, l, r) = binary_of(binding(&p, "a"));
        assert_eq!(op, BinOp::Or);
        assert!(matches!(l.kind, HirExprKind::Bool(true)));
        let (inner_op, inner_l, inner_r) = binary_of(r);
        assert_eq!(inner_op, BinOp::And);
        assert!(matches!(inner_l.kind, HirExprKind::Bool(false)));
        assert!(matches!(inner_r.kind, HirExprKind::Bool(true)));

        let (op, l, r) = binary_of(binding(&p, "b"));
        assert_eq!(op, BinOp::Or);
        let (inner_op, inner_l, inner_r) = binary_of(l);
        assert_eq!(inner_op, BinOp::And);
        assert!(matches!(inner_l.kind, HirExprKind::Bool(true)));
        assert!(matches!(inner_r.kind, HirExprKind::Bool(false)));
        assert!(matches!(r.kind, HirExprKind::Bool(true)));

        let (op, l, r) = binary_of(binding(&p, "c"));
        assert_eq!(op, BinOp::And);
        match &l.kind {
            HirExprKind::Unary { op: UnOp::Not, inner } => {
                assert!(matches!(inner.kind, HirExprKind::Bool(true)))
            }
            other => panic!("expected not true, got {other:?}"),
        }
        assert!(matches!(r.kind, HirExprKind::Bool(false)));

        // `not (true and false)` is a Unary over the grouped And, not a Bool.
        match &binding(&p, "d").kind {
            HirExprKind::Unary { op: UnOp::Not, inner } => {
                let (inner_op, _, _) = binary_of(inner);
                assert_eq!(inner_op, BinOp::And);
            }
            other => panic!("expected not(...), got {other:?}"),
        }
    }

    #[test]
    fn arithmetic_precedence_and_associativity_are_preserved() {
        let p = lower_src(
            "make a equal to 1 plus 2 times 3\n\
             make b equal to 1 minus 2 minus 3\n\
             make c equal to 1 times 2 plus 3\n\
             make d equal to 18 divided evenly by 4\n",
        );
        let (op, l, r) = binary_of(binding(&p, "a"));
        assert_eq!(op, BinOp::Add);
        assert!(matches!(l.kind, HirExprKind::Int(1)));
        let (rop, rl, rr) = binary_of(r);
        assert_eq!(rop, BinOp::Mul);
        assert!(matches!(rl.kind, HirExprKind::Int(2)));
        assert!(matches!(rr.kind, HirExprKind::Int(3)));

        let (op, l, r) = binary_of(binding(&p, "b"));
        assert_eq!(op, BinOp::Sub, "subtraction is left-associative");
        assert!(matches!(r.kind, HirExprKind::Int(3)));
        let (lop, _, _) = binary_of(l);
        assert_eq!(lop, BinOp::Sub);

        let (op, l, r) = binary_of(binding(&p, "c"));
        assert_eq!(op, BinOp::Add);
        let (lop, _, _) = binary_of(l);
        assert_eq!(lop, BinOp::Mul);
        assert!(matches!(r.kind, HirExprKind::Int(3)));

        let (op, _, _) = binary_of(binding(&p, "d"));
        assert_eq!(op, BinOp::DivEvenly);
    }

    #[test]
    fn unary_neg_and_not_lower_to_different_unary_ops() {
        let p = lower_src("make a equal to -5\nmake b equal to not false\n");
        match &binding(&p, "a").kind {
            HirExprKind::Unary { op, inner } => {
                assert_eq!(*op, UnOp::Neg);
                assert!(matches!(inner.kind, HirExprKind::Int(5)));
            }
            other => panic!("expected negation, got {other:?}"),
        }
        assert_eq!(binding(&p, "a").ty, Type::Number);
        match &binding(&p, "b").kind {
            HirExprKind::Unary { op, inner } => {
                assert_eq!(*op, UnOp::Not);
                assert!(matches!(inner.kind, HirExprKind::Bool(false)));
            }
            other => panic!("expected logical not, got {other:?}"),
        }
        assert_eq!(binding(&p, "b").ty, Type::Boolean);
    }

    // ---- check that / comparisons ----

    #[test]
    fn check_that_extracts_every_comparison_operator() {
        let p = lower_src(
            "test \"comparisons\"\n\
             \x20   check that 1 is equal to 2\n\
             \x20   check that 1 is not equal to 2\n\
             \x20   check that 1 is greater than 2\n\
             \x20   check that 1 is less than 2\n\
             \x20   check that 1 is at least 2\n\
             \x20   check that 1 is at most 2\n",
        );
        let t = test_function(&p);
        assert_eq!(t.name, "comparisons");
        assert!(t.params.is_empty());
        assert!(!t.can_fail);
        let expected = [
            BinOp::Equal,
            BinOp::NotEqual,
            BinOp::Greater,
            BinOp::Less,
            BinOp::AtLeast,
            BinOp::AtMost,
        ];
        assert_eq!(t.body.len(), expected.len());
        for (stmt, want) in t.body.iter().zip(expected) {
            match &stmt.kind {
                HirStmtKind::Check { expr, cmp: Some((op, l, r)) } => {
                    assert_eq!(*op, want);
                    let (bop, bl, br) = binary_of(expr);
                    assert_eq!(bop, want, "the value expression mirrors the comparison");
                    assert!(matches!(bl.kind, HirExprKind::Int(1)));
                    assert!(matches!(br.kind, HirExprKind::Int(2)));
                    assert!(matches!(l.kind, HirExprKind::Int(1)));
                    assert!(matches!(r.kind, HirExprKind::Int(2)));
                    assert_eq!(expr.ty, Type::Boolean);
                }
                other => panic!("expected Check with comparison, got {other:?}"),
            }
        }
    }

    #[test]
    fn check_that_lowers_compound_operands_and_plain_predicates() {
        let p = lower_src(
            "test \"mix\"\n\
             \x20   check that 1 plus 2 is equal to 3\n\
             \x20   check that true\n",
        );
        let t = test_function(&p);
        match &t.body[0].kind {
            HirStmtKind::Check { expr, cmp: Some((op, l, r)) } => {
                assert_eq!(*op, BinOp::Equal);
                let (lop, _, _) = binary_of(l);
                assert_eq!(lop, BinOp::Add, "left side keeps its arithmetic node");
                assert!(matches!(r.kind, HirExprKind::Int(3)));
                let (bop, _, _) = binary_of(expr);
                assert_eq!(bop, BinOp::Equal);
            }
            other => panic!("{other:?}"),
        }
        match &t.body[1].kind {
            HirStmtKind::Check { expr, cmp: None } => {
                assert!(matches!(expr.kind, HirExprKind::Bool(true)));
            }
            other => panic!("expected a plain Check, got {other:?}"),
        }
    }

    // ---- bindings, mutation targets, control flow ----

    #[test]
    fn bindings_keep_mutability_and_types_and_erase_annotations() {
        let p = lower_src(
            "a type called score is a number\n\
             make x equal to 1\n\
             make changing y equal to 1.5\n\
             make z equal to 0 of type score\n",
        );
        let stmts = mains(&p);
        assert_eq!(p.items.len(), 3, "the type alias emits no HIR item");
        assert_eq!(stmts.len(), 3);
        match &stmts[0].kind {
            HirStmtKind::Bind { mutable, name, value, .. } => {
                assert!(!mutable);
                assert_eq!(name, "x");
                assert_eq!(value.ty, Type::Number);
                assert!(matches!(value.kind, HirExprKind::Int(1)));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[1].kind {
            HirStmtKind::Bind { mutable, name, value, .. } => {
                assert!(mutable);
                assert_eq!(name, "y");
                assert_eq!(value.ty, Type::Decimal);
                assert!(matches!(value.kind, HirExprKind::Float(f) if f == 1.5));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[2].kind {
            HirStmtKind::Bind { name, value, .. } => {
                assert_eq!(name, "z");
                assert_eq!(value.ty, Type::Number, "alias resolves to its target type");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn assignment_targets_lower_accessors_and_change_direction() {
        let p = lower_src(
            "make changing xs equal to a list of 1, 2\n\
             set xs at 0 to 9\n\
             increase xs at 1 by 3\n\
             decrease xs at 1 by 2\n",
        );
        let stmts = mains(&p);
        match &stmts[1].kind {
            HirStmtKind::Assign { target, value } => {
                assert_eq!(target.base, "xs");
                assert_eq!(target.path.len(), 1);
                match &target.path[0] {
                    HirAccess::Index(e) => assert!(matches!(e.kind, HirExprKind::Int(0))),
                    other => panic!("{other:?}"),
                }
                assert!(matches!(value.kind, HirExprKind::Int(9)));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[2].kind {
            HirStmtKind::AssignOp { target, increase, value } => {
                assert!(*increase);
                assert_eq!(target.base, "xs");
                match &target.path[0] {
                    HirAccess::Index(e) => assert!(matches!(e.kind, HirExprKind::Int(1))),
                    other => panic!("{other:?}"),
                }
                assert!(matches!(value.kind, HirExprKind::Int(3)));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[3].kind {
            HirStmtKind::AssignOp { increase, value, .. } => {
                assert!(!*increase, "decrease must keep increase=false");
                assert!(matches!(value.kind, HirExprKind::Int(2)));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn if_chain_keeps_branch_order_and_otherwise() {
        let p = lower_src(
            "make n equal to 2\n\
             if n is equal to 1\n\
             \x20   say \"one\"\n\
             otherwise if n is equal to 2\n\
             \x20   say \"two\"\n\
             otherwise\n\
             \x20   say \"many\"\n",
        );
        let stmts = mains(&p);
        match &stmts[1].kind {
            HirStmtKind::If { branches, otherwise } => {
                assert_eq!(branches.len(), 2);
                let (op0, _, _) = binary_of(&branches[0].0);
                let (op1, _, _) = binary_of(&branches[1].0);
                assert_eq!(op0, BinOp::Equal);
                assert_eq!(op1, BinOp::Equal);
                assert_eq!(branches[0].1.len(), 1);
                assert_eq!(branches[1].1.len(), 1);
                let (c0, args0) = call_of(effect_expr(&branches[0].1[0]));
                assert_eq!(c0, "say");
                assert!(matches!(args0[0].kind, HirExprKind::Text(ref t) if t == "one"));
                let (c1, args1) = call_of(effect_expr(&branches[1].1[0]));
                assert_eq!(c1, "say");
                assert!(matches!(args1[0].kind, HirExprKind::Text(ref t) if t == "two"));
                let other = otherwise.as_ref().expect("otherwise branch");
                assert_eq!(other.len(), 1);
                let (c2, args2) = call_of(effect_expr(&other[0]));
                assert_eq!(c2, "say");
                assert!(matches!(args2[0].kind, HirExprKind::Text(ref t) if t == "many"));
            }
            other => panic!("expected If, got {other:?}"),
        }
    }

    #[test]
    fn all_loop_forms_lower_with_bindings_and_condition() {
        let p = lower_src(
            "repeat 3 times using i\n\
             \x20   say i\n\
             repeat 2 times\n\
             \x20   stop\n\
             make changing n equal to 1\n\
             repeat while n is less than 3\n\
             \x20   increase n by 1\n\
             repeat for each word, position in a list of \"a\"\n\
             \x20   next\n\
             repeat for each x in a list of 1\n\
             \x20   say x\n",
        );
        let stmts = mains(&p);
        match &stmts[0].kind {
            HirStmtKind::RepeatCount { times, binding, body, .. } => {
                assert_eq!(*times, 3);
                assert_eq!(binding.as_ref().map(|(n, _)| n.as_str()), Some("i"));
                assert_eq!(body.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        match &stmts[1].kind {
            HirStmtKind::RepeatCount { times, binding, body, .. } => {
                assert_eq!(*times, 2);
                assert!(binding.is_none());
                assert!(matches!(body[0].kind, HirStmtKind::Stop));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[3].kind {
            HirStmtKind::RepeatWhile { cond, body } => {
                let (op, _, _) = binary_of(cond);
                assert_eq!(op, BinOp::Less);
                assert_eq!(body.len(), 1);
                assert!(matches!(body[0].kind, HirStmtKind::AssignOp { increase: true, .. }));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[4].kind {
            HirStmtKind::RepeatForEach { item, index, iter, poll_elem, body } => {
                assert_eq!(item.0, "word");
                assert_eq!(index.as_ref().map(|(n, _)| n.as_str()), Some("position"));
                assert!(matches!(iter.kind, HirExprKind::List(_)));
                assert!(poll_elem.is_none(), "list iteration is positional");
                assert!(matches!(body[0].kind, HirStmtKind::Next));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[5].kind {
            HirStmtKind::RepeatForEach { item, index, poll_elem, .. } => {
                assert_eq!(item.0, "x");
                assert!(index.is_none());
                assert!(poll_elem.is_none());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn iterable_class_walk_keeps_poll_element_type_and_dispatch() {
        let p = lower_src(
            "class count down does iterable\n\
             \x20   has left of type number\n\
             \x20   can give next\n\
             \x20       returns a number or nothing\n\
             \x20       if (left of myself) is equal to 0\n\
             \x20           gives back nothing\n\
             \x20       set left of myself to (left of myself) - 1\n\
             \x20       gives back (left of myself) + 1\n\
             \n\
             make walk equal to a new count down with left 3\n\
             repeat for each turn in walk\n\
             \x20   say turn\n",
        );
        let stmts = mains(&p);
        match &stmts[1].kind {
            HirStmtKind::RepeatForEach { item, index, iter, poll_elem, .. } => {
                assert_eq!(item.0, "turn");
                assert!(index.is_none());
                assert_eq!(poll_elem, &Some(Type::Number), "polled element type");
                assert!(matches!(&iter.kind, HirExprKind::Local(n) if n == "walk"));
            }
            other => panic!("{other:?}"),
        }
        let table = p
            .iface_dispatch
            .iter()
            .find(|(name, _)| name == "iterable")
            .expect("iterable dispatch table");
        assert!(
            table
                .1
                .contains(&("count down".to_string(), "method count down give next".to_string())),
            "dispatch table: {:?}",
            table
        );
    }

    #[test]
    fn stop_next_return_and_fail_lower_to_distinct_statements() {
        let p = lower_src(
            "function work\n\
             \x20   takes a list of number called xs\n\
             \x20   returns a number\n\
             \x20   can fail\n\
             \x20   repeat for each x in xs\n\
             \x20       if x is greater than 10\n\
             \x20           stop\n\
             \x20       if x is less than 0\n\
             \x20           next\n\
             \x20   if size of xs is equal to 0\n\
             \x20       fail with \"empty\"\n\
             \x20   gives back 1\n",
        );
        let f = function(&p, "work");
        assert!(f.can_fail);
        assert_eq!(f.ret, Type::Number);
        assert!(f.ret_declared);
        assert_eq!(f.params.len(), 1);
        assert_eq!(f.params[0].0, "xs");
        assert_eq!(f.params[0].1, Type::List(Box::new(Type::Number)));
        let loop_body = match &f.body[0].kind {
            HirStmtKind::RepeatForEach { body, .. } => body,
            other => panic!("{other:?}"),
        };
        let stop_if = match &loop_body[0].kind {
            HirStmtKind::If { branches, .. } => &branches[0].1,
            other => panic!("{other:?}"),
        };
        assert!(matches!(stop_if[0].kind, HirStmtKind::Stop));
        let next_if = match &loop_body[1].kind {
            HirStmtKind::If { branches, .. } => &branches[0].1,
            other => panic!("{other:?}"),
        };
        assert!(matches!(next_if[0].kind, HirStmtKind::Next));
        let fail_if = match &f.body[1].kind {
            HirStmtKind::If { branches, .. } => &branches[0].1,
            other => panic!("{other:?}"),
        };
        match &fail_if[0].kind {
            HirStmtKind::Fail { message } => {
                assert!(matches!(message.kind, HirExprKind::Text(ref t) if t == "empty"));
            }
            other => panic!("{other:?}"),
        }
        match &f.body[2].kind {
            HirStmtKind::Return { value } => assert!(matches!(value.kind, HirExprKind::Int(1))),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn attempt_tails_lower_to_propagate_if_it_fails_and_as() {
        let p = lower_src(
            "function inner\n\
             \x20   can fail\n\
             \x20   fail with \"boom\"\n\
             function outer\n\
             \x20   can fail\n\
             \x20   attempt inner and pass the problem on\n\
             attempt inner if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   say result\n\
             attempt inner as failure\n\
             \x20   say failure\n\
             otherwise\n\
             \x20   say result\n",
        );
        let outer = function(&p, "outer");
        match &outer.body[0].kind {
            HirStmtKind::Attempt { inner, tail: Some(HirAttemptTail::Propagate) } => {
                match &inner.kind {
                    HirExprKind::Call { callee, .. } => assert_eq!(callee, "inner"),
                    HirExprKind::Local(name) => assert_eq!(name, "inner"),
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        let stmts = mains(&p);
        // First Main of the script is the if-it-fails attempt.
        let attempted: Vec<&HirStmt> = stmts
            .iter()
            .copied()
            .filter(|s| matches!(s.kind, HirStmtKind::Attempt { .. }))
            .collect();
        assert_eq!(attempted.len(), 2);
        match &attempted[0].kind {
            HirStmtKind::Attempt { tail: Some(HirAttemptTail::IfItFails { then_block, otherwise }), .. } => {
                assert_eq!(then_block.len(), 1);
                let (callee, args) = call_of(effect_expr(&then_block[0]));
                assert_eq!(callee, "say");
                assert!(matches!(&args[0].kind, HirExprKind::Local(n) if n == "problem"));
                let other = otherwise.as_ref().expect("otherwise");
                assert_eq!(other.len(), 1);
                let (callee, args) = call_of(effect_expr(&other[0]));
                assert_eq!(callee, "say");
                assert!(matches!(&args[0].kind, HirExprKind::Local(n) if n == "result"));
            }
            other => panic!("{other:?}"),
        }
        match &attempted[1].kind {
            HirStmtKind::Attempt { tail: Some(HirAttemptTail::As { name, block, otherwise, .. }), .. } => {
                assert_eq!(name, "failure");
                assert_eq!(block.len(), 1);
                let (callee, args) = call_of(effect_expr(&block[0]));
                assert_eq!(callee, "say");
                assert!(matches!(&args[0].kind, HirExprKind::Local(n) if n == "failure"));
                assert!(otherwise.as_ref().map(|o| o.len()) == Some(1));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn attempt_in_expression_position_lowers_to_attempt_node() {
        let p = lower_src(
            "function risky\n\
             \x20   takes a number called n\n\
             \x20   returns a number\n\
             \x20   can fail\n\
             \x20   fail with \"boom\"\n\
             function caller\n\
             \x20   can fail\n\
             \x20   returns a number\n\
             \x20   make x equal to attempt risky 3\n\
             \x20   gives back x\n",
        );
        let caller = function(&p, "caller");
        match &caller.body[0].kind {
            HirStmtKind::Bind { value, .. } => match &value.kind {
                HirExprKind::Attempt(inner) => {
                    let (callee, args) = call_of(inner);
                    assert_eq!(callee, "risky");
                    assert_eq!(args.len(), 1);
                    assert!(matches!(args[0].kind, HirExprKind::Int(3)));
                    assert_eq!(value.ty, Type::Number);
                }
                other => panic!("expected Attempt, got {other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn try_many_random_expands_to_repeat_count_random_binds_and_context() {
        let p = lower_src(
            "test \"property\"\n\
             \x20   try many random n from 1 to 10, m from 2 to 5\n\
             \x20       check that n is at least 1\n",
        );
        let t = test_function(&p);
        match &t.body[0].kind {
            HirStmtKind::RepeatCount { times, binding, body, .. } => {
                assert_eq!(*times, 100, "default trial count");
                assert!(binding.is_none());
                assert_eq!(body.len(), 3);
                match &body[0].kind {
                    HirStmtKind::Bind { name, value, mutable, .. } => {
                        assert_eq!(name, "n");
                        assert!(!mutable);
                        let (callee, args) = call_of(value);
                        assert_eq!(callee, "random");
                        assert_eq!(args.len(), 2);
                        assert!(matches!(args[0].kind, HirExprKind::Int(1)));
                        assert!(matches!(args[1].kind, HirExprKind::Int(10)));
                    }
                    other => panic!("{other:?}"),
                }
                match &body[1].kind {
                    HirStmtKind::Bind { name, value, .. } => {
                        assert_eq!(name, "m");
                        let (callee, args) = call_of(value);
                        assert_eq!(callee, "random");
                        assert!(matches!(args[0].kind, HirExprKind::Int(2)));
                        assert!(matches!(args[1].kind, HirExprKind::Int(5)));
                    }
                    other => panic!("{other:?}"),
                }
                match &body[2].kind {
                    HirStmtKind::PropertyContext { bindings, body } => {
                        assert_eq!(bindings.len(), 2);
                        assert_eq!(bindings[0].0, "n");
                        assert!(matches!(&bindings[0].1.kind, HirExprKind::Local(x) if x == "n"));
                        assert_eq!(bindings[1].0, "m");
                        assert!(matches!(&bindings[1].1.kind, HirExprKind::Local(x) if x == "m"));
                        assert_eq!(body.len(), 1);
                        match &body[0].kind {
                            HirStmtKind::Check { cmp: Some((op, _, _)), .. } => {
                                assert_eq!(*op, BinOp::AtLeast)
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

    // ---- patterns, options, collections ----

    #[test]
    fn match_lowers_every_pattern_form_and_literal_kind() {
        let p = lower_src(
            "kind shape\n\
             \x20   is a circle with radius of type number\n\
             \x20   is a blank\n\
             \n\
             make s equal to a circle with radius 2\n\
             match s\n\
             \x20   when a circle with radius r\n\
             \x20       say r\n\
             \x20   when blank\n\
             \x20       say \"blank\"\n\
             match 1.5\n\
             \x20   when 1.5\n\
             \x20       say \"float\"\n\
             \x20   otherwise\n\
             \x20       say \"other\"\n\
             match 2\n\
             \x20   when 2\n\
             \x20       say \"int\"\n\
             \x20   otherwise\n\
             \x20       say \"other\"\n\
             match \"x\"\n\
             \x20   when \"x\"\n\
             \x20       say \"text\"\n\
             \x20   otherwise\n\
             \x20       say \"other\"\n\
             match true\n\
             \x20   when true\n\
             \x20       say \"bool\"\n\
             \x20   otherwise\n\
             \x20       say \"other\"\n\
             make m equal to first of a list of 5\n\
             match m\n\
             \x20   when nothing\n\
             \x20       say \"none\"\n\
             \x20   when something with value v\n\
             \x20       say v\n\
             match a pair of 1 and \"two\"\n\
             \x20   when a pair of x and y\n\
             \x20       say x\n\
             \x20   otherwise\n\
             \x20       say \"no\"\n",
        );
        let stmts = mains(&p);
        // First match: kind patterns.
        match &stmts[1].kind {
            HirStmtKind::Match { scrutinee, arms, otherwise } => {
                assert!(matches!(scrutinee.kind, HirExprKind::Local(ref n) if n == "s"));
                assert_eq!(arms.len(), 2);
                assert!(otherwise.is_none());
                match &arms[0].0 {
                    HirPattern::Variant { kind, variant, fields } => {
                        assert_eq!(kind, "shape");
                        assert_eq!(variant, "circle");
                        assert_eq!(fields.len(), 1);
                        assert_eq!(fields[0].0, "radius");
                        assert!(matches!(&fields[0].1, HirPattern::Binding { name, .. } if name == "r"));
                    }
                    other => panic!("{other:?}"),
                }
                match &arms[1].0 {
                    HirPattern::Variant { kind, variant, fields } => {
                        assert_eq!(kind, "shape");
                        assert_eq!(variant, "blank");
                        assert!(fields.is_empty());
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        // Literal patterns of each type, one match per scrutinee type.
        match &stmts[2].kind {
            HirStmtKind::Match { arms, otherwise, .. } => {
                assert!(otherwise.is_some());
                assert!(matches!(&arms[0].0, HirPattern::Literal { value: HirPatternLiteral::Float(f), .. } if *f == 1.5));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[3].kind {
            HirStmtKind::Match { arms, .. } => {
                assert!(matches!(&arms[0].0, HirPattern::Literal { value: HirPatternLiteral::Int(2), .. }));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[4].kind {
            HirStmtKind::Match { arms, .. } => {
                assert!(matches!(&arms[0].0, HirPattern::Literal { value: HirPatternLiteral::Text(t), .. } if t == "x"));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[5].kind {
            HirStmtKind::Match { arms, otherwise, .. } => {
                assert!(matches!(&arms[0].0, HirPattern::Literal { value: HirPatternLiteral::Bool(true), .. }));
                assert!(otherwise.is_some());
            }
            other => panic!("{other:?}"),
        }
        // Option match.
        match &stmts[7].kind {
            HirStmtKind::Match { arms, .. } => {
                assert!(matches!(&arms[0].0, HirPattern::Literal { value: HirPatternLiteral::Nothing, .. }));
                match &arms[1].0 {
                    HirPattern::Something { inner, .. } => {
                        assert!(matches!(inner.as_ref(), HirPattern::Binding { name, .. } if name == "v"));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        // Pair pattern.
        if let HirStmtKind::Match { arms, otherwise, .. } = &stmts[8].kind {
            match &arms[0].0 {
                HirPattern::Pair { first, second, .. } => {
                    assert!(matches!(first.as_ref(), HirPattern::Binding { name, .. } if name == "x"));
                    assert!(matches!(second.as_ref(), HirPattern::Binding { name, .. } if name == "y"));
                }
                other => panic!("{other:?}"),
            }
            assert!(otherwise.is_some());
        } else {
            panic!("expected pair match, got {:?}", stmts[8].kind);
        }
    }

    #[test]
    fn something_with_value_erases_to_its_payload_with_option_type() {
        let p = lower_src(
            "make a equal to something with value 5\n\
             make b equal to something with value (1 plus 2)\n\
             make c equal to first of a list of 5\n",
        );
        let a = binding(&p, "a");
        assert_eq!(a.ty, Type::Option(Box::new(Type::Number)));
        assert!(matches!(a.kind, HirExprKind::Int(5)), "option wrapper is erased");
        let b = binding(&p, "b");
        assert_eq!(b.ty, Type::Option(Box::new(Type::Number)));
        let (op, _, _) = binary_of(b);
        assert_eq!(op, BinOp::Add);
        assert!(matches!(binding(&p, "c").kind, HirExprKind::Call { .. }));
    }

    #[test]
    fn interpolation_lowers_to_ordered_format_parts() {
        let p = lower_src(
            "make n equal to 2\n\
             say \"a{n plus 1}b{2}b\"\n\
             say \"plain\"\n",
        );
        let stmts = mains(&p);
        let (callee, args) = call_of(effect_expr(&stmts[1]));
        assert_eq!(callee, "say");
        match &args[0].kind {
            HirExprKind::Format { parts } => {
                assert_eq!(parts.len(), 5);
                assert!(matches!(&parts[0], HirFormatPart::Lit(s) if s == "a"));
                match &parts[1] {
                    HirFormatPart::Value(e) => {
                        let (op, l, r) = binary_of(e);
                        assert_eq!(op, BinOp::Add);
                        assert!(matches!(&l.kind, HirExprKind::Local(n) if n == "n"));
                        assert!(matches!(r.kind, HirExprKind::Int(1)));
                        assert_eq!(e.ty, Type::Number);
                    }
                    other => panic!("{other:?}"),
                }
                assert!(matches!(&parts[2], HirFormatPart::Lit(s) if s == "b"));
                match &parts[3] {
                    HirFormatPart::Value(e) => {
                        assert!(matches!(e.kind, HirExprKind::Int(2)));
                        assert_eq!(e.ty, Type::Number);
                    }
                    other => panic!("{other:?}"),
                }
                assert!(matches!(&parts[4], HirFormatPart::Lit(s) if s == "b"));
            }
            other => panic!("expected Format, got {other:?}"),
        }
        let (callee, args) = call_of(effect_expr(&stmts[2]));
        assert_eq!(callee, "say");
        assert!(matches!(&args[0].kind, HirExprKind::Text(t) if t == "plain"));
    }

    #[test]
    fn list_map_and_pair_literals_keep_order_and_types() {
        let p = lower_src(
            "make xs equal to a list of 1, 2, 3\n\
             make m equal to a map from \"a\" to 1, \"b\" to 2\n\
             make p equal to a pair of 4 and \"five\"\n",
        );
        match &binding(&p, "xs").kind {
            HirExprKind::List(items) => {
                assert_eq!(items.len(), 3);
                assert!(matches!(items[0].kind, HirExprKind::Int(1)));
                assert!(matches!(items[1].kind, HirExprKind::Int(2)));
                assert!(matches!(items[2].kind, HirExprKind::Int(3)));
                assert!(items.iter().all(|i| i.ty == Type::Number));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(binding(&p, "xs").ty, Type::List(Box::new(Type::Number)));
        match &binding(&p, "m").kind {
            HirExprKind::Map(entries) => {
                assert_eq!(entries.len(), 2);
                assert!(matches!(&entries[0].0.kind, HirExprKind::Text(k) if k == "a"));
                assert!(matches!(entries[0].1.kind, HirExprKind::Int(1)));
                assert!(matches!(&entries[1].0.kind, HirExprKind::Text(k) if k == "b"));
                assert!(matches!(entries[1].1.kind, HirExprKind::Int(2)));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            binding(&p, "m").ty,
            Type::Map(Box::new(Type::Text), Box::new(Type::Number))
        );
        match &binding(&p, "p").kind {
            HirExprKind::Pair(a, b) => {
                assert!(matches!(a.kind, HirExprKind::Int(4)));
                assert!(matches!(&b.kind, HirExprKind::Text(t) if t == "five"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            binding(&p, "p").ty,
            Type::Pair(Box::new(Type::Number), Box::new(Type::Text))
        );
    }

    // ---- declarations ----

    #[test]
    fn structures_and_kinds_carry_fields_and_variants_in_order() {
        let p = lower_src(
            "structure point\n\
             \x20   has x of type number\n\
             \x20   has y of type text\n\
             kind shape\n\
             \x20   is a circle with radius of type number\n\
             \x20   is a blank\n\
             \x20   is a rect with width of type number and height of type number\n\
             make pt equal to a point with y \"a\" and x 1\n",
        );
        let structure = p
            .items
            .iter()
            .find_map(|i| match i {
                HirItem::Structure(s) if s.name == "point" => Some(s),
                _ => None,
            })
            .expect("point structure");
        assert_eq!(structure.fields.len(), 2);
        assert_eq!(structure.fields[0].0, "x");
        assert_eq!(structure.fields[0].1, Type::Number);
        assert_eq!(structure.fields[1].0, "y");
        assert_eq!(structure.fields[1].1, Type::Text);

        let kind = p
            .items
            .iter()
            .find_map(|i| match i {
                HirItem::Kind(k) if k.name == "shape" => Some(k),
                _ => None,
            })
            .expect("shape kind");
        assert_eq!(kind.variants.len(), 3);
        assert_eq!(kind.variants[0].0, "circle");
        assert_eq!(kind.variants[0].1.len(), 1);
        assert_eq!(kind.variants[0].1[0].0, "radius");
        assert_eq!(kind.variants[0].1[0].1, Type::Number);
        assert_eq!(kind.variants[1].0, "blank");
        assert!(kind.variants[1].1.is_empty());
        assert_eq!(kind.variants[2].0, "rect");
        assert_eq!(kind.variants[2].1.len(), 2);
        assert_eq!(kind.variants[2].1[0].0, "width");
        assert_eq!(kind.variants[2].1[0].1, Type::Number);
        assert_eq!(kind.variants[2].1[1].0, "height");
        assert_eq!(kind.variants[2].1[1].1, Type::Number);

        // Construction preserves source field order and lowers to StructLit.
        match &binding(&p, "pt").kind {
            HirExprKind::StructLit { name, fields } => {
                assert_eq!(name, "point");
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].0, "y");
                assert!(matches!(&fields[0].1.kind, HirExprKind::Text(t) if t == "a"));
                assert_eq!(fields[1].0, "x");
                assert!(matches!(fields[1].1.kind, HirExprKind::Int(1)));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(binding(&p, "pt").ty, Type::Struct("point".into()));
    }

    #[test]
    fn variant_literal_keeps_variant_name_fields_and_kind_type() {
        let p = lower_src(
            "kind shape\n\
             \x20   is a circle with radius of type number\n\
             \x20   is a blank\n\
             make s equal to a circle with radius 2\n",
        );
        let s = binding(&p, "s");
        assert_eq!(s.ty, Type::Kind("shape".into()));
        match &s.kind {
            HirExprKind::VariantLit { variant, fields } => {
                assert_eq!(variant, "circle");
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].0, "radius");
                assert!(matches!(fields[0].1.kind, HirExprKind::Int(2)));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn closures_lower_inline_where_and_block_forms() {
        let p = lower_src(
            "make ys equal to map a list of 1, 2 using taking n giving back n times 2\n\
             make zs equal to keep a list of 1, 2 where it is greater than 1\n\
             make twice equal to a function taking n\n\
             \x20   gives back n times 2\n",
        );
        // Inline lambda is the trailing call argument.
        let (callee, args) = call_of(binding(&p, "ys"));
        assert_eq!(callee, "map");
        assert_eq!(args.len(), 2);
        match &args[1].kind {
            HirExprKind::Lambda { params, body, body_stmts, name, .. } => {
                assert_eq!(params.len(), 1);
                assert_eq!(params[0].0, "n");
                let (op, l, r) = binary_of(body);
                assert_eq!(op, BinOp::Mul);
                assert!(matches!(&l.kind, HirExprKind::Local(x) if x == "n"));
                assert!(matches!(r.kind, HirExprKind::Int(2)));
                assert!(body_stmts.is_empty());
                assert!(name.is_none());
            }
            other => panic!("{other:?}"),
        }
        // where desugars to an inline lambda over `it`.
        let (callee, args) = call_of(binding(&p, "zs"));
        assert_eq!(callee, "keep");
        match &args[1].kind {
            HirExprKind::Lambda { params, body, .. } => {
                assert_eq!(params.len(), 1);
                assert_eq!(params[0].0, "it");
                let (op, l, _) = binary_of(body);
                assert_eq!(op, BinOp::Greater);
                assert!(matches!(&l.kind, HirExprKind::Local(x) if x == "it"));
            }
            other => panic!("{other:?}"),
        }
        // Block lambda keeps its statements and computed return type.
        match &binding(&p, "twice").kind {
            HirExprKind::Lambda { params, ret, body_stmts, body, .. } => {
                assert_eq!(params.len(), 1);
                assert_eq!(params[0].0, "n");
                assert_eq!(*ret, Type::Number);
                assert_eq!(body_stmts.len(), 1);
                match &body_stmts[0].kind {
                    HirStmtKind::Return { value } => {
                        let (op, _, _) = binary_of(value);
                        assert_eq!(op, BinOp::Mul);
                    }
                    other => panic!("{other:?}"),
                }
                assert!(matches!(body.kind, HirExprKind::Nothing));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn class_fields_methods_constructions_and_new_objects_lower() {
        let p = lower_src(
            "class counter\n\
             \x20   has count of type number\n\
             \x20   construction\n\
             \x20       takes number called start\n\
             \x20       set count of myself to start\n\
             \x20   can bump\n\
             \x20       increase count of myself by 1\n\
             \n\
             make c equal to a new counter with start 5\n\
             bump c\n\
             say count of c\n",
        );
        let structure = p
            .items
            .iter()
            .find_map(|i| match i {
                HirItem::Structure(s) if s.name == "counter" => Some(s),
                _ => None,
            })
            .expect("class lowers to a field table");
        assert_eq!(structure.fields.len(), 1);
        assert_eq!(structure.fields[0].0, "count");
        assert_eq!(structure.fields[0].1, Type::Number);

        let bump = function(&p, "method counter bump");
        assert!(!bump.exported);
        assert!(!bump.can_fail);
        assert_eq!(bump.params.len(), 1);
        assert_eq!(bump.params[0].0, "myself");
        assert_eq!(bump.params[0].1, Type::Struct("counter".into()));
        match &bump.body[0].kind {
            HirStmtKind::AssignOp { target, increase, value } => {
                assert!(*increase);
                assert_eq!(target.base, "myself");
                match &target.path[0] {
                    HirAccess::Field(name, _) => assert_eq!(name, "count"),
                    other => panic!("{other:?}"),
                }
                assert!(matches!(value.kind, HirExprKind::Int(1)));
            }
            other => panic!("{other:?}"),
        }

        let construction = function(&p, "construction counter");
        assert!(construction.ret_declared);
        assert_eq!(construction.ret, Type::Struct("counter".into()));
        assert_eq!(construction.params.len(), 2);
        assert_eq!(construction.params[0].0, "myself");
        assert_eq!(construction.params[1].0, "start");
        assert_eq!(construction.params[1].1, Type::Number);

        // `a new counter with start 5` becomes a call to the construction clause:
        // the synthesized object receiver first, then the constructor's arguments.
        match &binding(&p, "c").kind {
            HirExprKind::Call { callee, args, .. } => {
                assert_eq!(callee, "construction counter");
                assert_eq!(args.len(), 2);
                match &args[0].kind {
                    HirExprKind::NewObject { name, fields } => {
                        assert_eq!(name, "counter");
                        assert_eq!(fields.len(), 1, "the receiver starts with its field table");
                        assert_eq!(fields[0].0, "count");
                    }
                    other => panic!("expected the receiver NewObject, got {other:?}"),
                }
                assert!(matches!(args[1].kind, HirExprKind::Int(5)), "constructor argument: {:?}", args[1]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(binding(&p, "c").ty, Type::Struct("counter".into()));

        // Method call carries the receiver as the first argument.
        let stmts = mains(&p);
        let (callee, args) = call_of(effect_expr(&stmts[1]));
        assert_eq!(callee, "method counter bump");
        assert_eq!(args.len(), 1);
        assert!(matches!(&args[0].kind, HirExprKind::Local(n) if n == "c"));

        // Flowing field read becomes a Field node.
        let (callee, args) = call_of(effect_expr(&stmts[2]));
        assert_eq!(callee, "say");
        match &args[0].kind {
            HirExprKind::Field { base, field, .. } => {
                assert_eq!(field, "count");
                assert!(matches!(&base.kind, HirExprKind::Local(n) if n == "c"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn direct_class_construction_lowers_to_new_object() {
        let p = lower_src(
            "class box\n\
             \x20   has count of type number\n\
             make c equal to a new box with count 2\n",
        );
        match &binding(&p, "c").kind {
            HirExprKind::NewObject { name, fields } => {
                assert_eq!(name, "box");
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].0, "count");
                assert!(matches!(fields[0].1.kind, HirExprKind::Int(2)));
                assert_eq!(fields[0].1.ty, Type::Number);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(binding(&p, "c").ty, Type::Struct("box".into()));
    }

    #[test]
    fn finalizer_is_registered_and_lowered_as_function() {
        let p = lower_src(
            "class doc\n\
             \x20   has n of type number\n\
             \x20   before last reference disappears\n\
             \x20       say n of myself\n\
             make d equal to a new doc with n 1\n",
        );
        assert_eq!(p.deinits, vec![("doc".to_string(), "deinit doc".to_string())]);
        let deinit = function(&p, "deinit doc");
        assert!(!deinit.can_fail);
        assert_eq!(deinit.params.len(), 1);
        assert_eq!(deinit.params[0].0, "myself");
        assert_eq!(deinit.params[0].1, Type::Struct("doc".into()));
        assert_eq!(deinit.body.len(), 1);
        let (callee, args) = call_of(effect_expr(&deinit.body[0]));
        assert_eq!(callee, "say");
        assert!(matches!(args[0].kind, HirExprKind::Field { .. }));
    }

    #[test]
    fn interfaces_carry_dispatch_tables_and_lower_iface_calls() {
        let p = lower_src(
            "interface printable\n\
             \x20   can print\n\
             class card does printable\n\
             \x20   has rank of type number\n\
             \x20   can print\n\
             \x20       say rank of myself\n\
             function show\n\
             \x20   takes anything that does printable called value\n\
             \x20   print of value\n\
             make v equal to a new card with rank 7\n\
             show v\n",
        );
        let table = p
            .iface_dispatch
            .iter()
            .find(|(name, _)| name == "printable")
            .expect("printable dispatch table");
        assert_eq!(
            table.1,
            vec![("card".to_string(), "method card print".to_string())]
        );
        let show = function(&p, "show");
        assert_eq!(show.params.len(), 1);
        assert_eq!(show.params[0].0, "value");
        assert_eq!(show.params[0].1, Type::Iface("printable".into()));
        match &show.body[0].kind {
            HirStmtKind::Effect(e) => {
                let (callee, args) = call_of(e);
                assert_eq!(callee, "iface printable print");
                assert_eq!(args.len(), 1);
                assert!(matches!(&args[0].kind, HirExprKind::Local(n) if n == "value"));
                assert_eq!(args[0].ty, Type::Iface("printable".into()));
            }
            other => panic!("{other:?}"),
        }
        let method = function(&p, "method card print");
        assert_eq!(method.params[0].0, "myself");
        assert_eq!(method.params[0].1, Type::Struct("card".into()));
    }

    #[test]
    fn foreign_declarations_collect_into_program_foreign_list() {
        let p = lower_src(
            "from the C library \"libsqlite3\"\n\
             \x20   function sqlite version\n\
             \x20       is called \"sqlite3_libversion_number\"\n\
             \x20       returns a C number\n\
             \x20   function increment\n\
             \x20       takes a C number called n\n\
             \x20       returns a C number\n",
        );
        assert_eq!(p.foreign.len(), 2);
        let version = &p.foreign[0];
        assert_eq!(version.name, "sqlite version");
        assert_eq!(version.symbol, "sqlite3_libversion_number");
        assert_eq!(version.library, "libsqlite3");
        assert!(version.params.is_empty());
        assert_eq!(version.ret, Type::CNumber);
        let increment = &p.foreign[1];
        assert_eq!(increment.name, "increment");
        assert_eq!(increment.symbol, "increment", "default symbol is the display name words");
        assert_eq!(increment.params, vec![Type::CNumber]);
        assert_eq!(increment.ret, Type::CNumber);
    }

    #[test]
    fn exported_functions_carry_the_export_flag_and_signature() {
        let p = lower_src(
            "export function add two\n\
             \x20   takes a C number called a\n\
             \x20   takes a C number called b\n\
             \x20   returns a C number\n\
             \x20   gives back a plus b\n\
             function plain\n\
             \x20   say \"hi\"\n",
        );
        let exported = function(&p, "add two");
        assert!(exported.exported);
        assert!(exported.ret_declared);
        assert_eq!(exported.ret, Type::CNumber);
        assert_eq!(exported.params.len(), 2);
        assert_eq!(exported.params[0].0, "a");
        assert_eq!(exported.params[0].1, Type::CNumber);
        assert_eq!(exported.params[1].0, "b");
        assert_eq!(exported.params[1].1, Type::CNumber);
        assert_eq!(exported.body.len(), 1);
        let plain = function(&p, "plain");
        assert!(!plain.exported);
        assert!(!plain.ret_declared);
        assert_eq!(plain.ret, Type::Number, "undeclared return defaults to number");
        assert!(plain.params.is_empty());
    }

    #[test]
    fn comptime_region_emits_placeholder_bind_comptime_body_and_exports() {
        let p = lower_src(
            "at compile time\n\
             \x20   make limit equal to 3\n\
             \n\
             say limit\n",
        );
        // Order: placeholder Main bind, then the Comptime item, then the script statement.
        let placeholder = match &p.items[0] {
            HirItem::Main(s) => s,
            other => panic!("expected placeholder Main first, got {other:?}"),
        };
        match &placeholder.kind {
            HirStmtKind::Bind { mutable, name, value, .. } => {
                assert!(!mutable);
                assert_eq!(name, "limit");
                assert!(matches!(value.kind, HirExprKind::Int(0)));
                assert_eq!(value.ty, Type::Number);
            }
            other => panic!("{other:?}"),
        }
        match &p.items[1] {
            HirItem::Comptime(c) => {
                assert_eq!(c.name, "%comptime 1");
                assert_eq!(c.exports, vec![("limit".to_string(), Type::Number)]);
                assert_eq!(c.body.len(), 1);
                match &c.body[0].kind {
                    HirStmtKind::Bind { name, value, .. } => {
                        assert_eq!(name, "limit");
                        assert!(matches!(value.kind, HirExprKind::Int(3)));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("expected Comptime item, got {other:?}"),
        }
        // The runtime reads the placeholder through an ordinary script statement.
        assert!(matches!(p.items[2], HirItem::Main(_)));
        let (callee, args) = call_of(effect_expr(&mains(&p)[1]));
        assert_eq!(callee, "say");
        assert!(matches!(&args[0].kind, HirExprKind::Local(n) if n == "limit"));
        assert_eq!(args[0].ty, Type::Number);
    }

    #[test]
    fn comptime_list_and_pair_exports_get_typed_placeholders() {
        let p = lower_src(
            "at compile time\n\
             \x20   make xs equal to a list of 1\n\
             \n\
             say xs\n",
        );
        match &p.items[0] {
            HirItem::Main(s) => match &s.kind {
                HirStmtKind::Bind { name, value, .. } => {
                    assert_eq!(name, "xs");
                    assert!(matches!(&value.kind, HirExprKind::List(v) if v.is_empty()));
                    assert_eq!(value.ty, Type::List(Box::new(Type::Number)));
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        let p = lower_src(
            "at compile time\n\
             \x20   make pt equal to a pair of 1 and \"x\"\n\
             \n\
             say pt\n",
        );
        match &p.items[0] {
            HirItem::Main(s) => match &s.kind {
                HirStmtKind::Bind { name, value, .. } => {
                    assert_eq!(name, "pt");
                    match &value.kind {
                        HirExprKind::Pair(a, b) => {
                            assert!(matches!(a.kind, HirExprKind::Int(0)));
                            assert!(matches!(&b.kind, HirExprKind::Text(t) if t.is_empty()));
                        }
                        other => panic!("{other:?}"),
                    }
                    assert_eq!(
                        value.ty,
                        Type::Pair(Box::new(Type::Number), Box::new(Type::Text))
                    );
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    // ---- tasks, channels, regions ----

    #[test]
    fn tasks_and_channels_lower_to_dedicated_nodes() {
        let p = lower_src(
            "make msg equal to a channel of text\n\
             start a task\n\
             \x20   send \"hi\" to msg\n\
             wait for all tasks\n\
             say receive from msg\n",
        );
        let stmts = mains(&p);
        let msg = binding(&p, "msg");
        assert!(matches!(msg.kind, HirExprKind::NewChannel { .. }));
        assert!(matches!(msg.ty, Type::Channel(_)));
        match &stmts[1].kind {
            HirStmtKind::StartTask { task, keep_going } => {
                assert!(!*keep_going);
                match &task.kind {
                    HirExprKind::Lambda { params, body_stmts, .. } => {
                        assert!(params.is_empty());
                        assert_eq!(body_stmts.len(), 1);
                        let e = effect_expr(&body_stmts[0]);
                        match &e.kind {
                            HirExprKind::SendToChannel { value, channel } => {
                                assert!(matches!(&value.kind, HirExprKind::Text(t) if t == "hi"));
                                assert!(matches!(&channel.kind, HirExprKind::Local(n) if n == "msg"));
                            }
                            other => panic!("{other:?}"),
                        }
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(stmts[2].kind, HirStmtKind::WaitAllTasks));
        let (callee, args) = call_of(effect_expr(&stmts[3]));
        assert_eq!(callee, "say");
        match &args[0].kind {
            HirExprKind::ReceiveFrom { channel, .. } => {
                assert!(matches!(&channel.kind, HirExprKind::Local(n) if n == "msg"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn start_task_keep_going_lowers_its_supervision_flag() {
        let p = lower_src(
            "start a task keep going\n\
             \x20   say \"x\"\n\
             wait for all tasks\n",
        );
        match &mains(&p)[0].kind {
            HirStmtKind::StartTask { task, keep_going } => {
                assert!(*keep_going);
                match &task.kind {
                    HirExprKind::Lambda { body_stmts, .. } => {
                        assert_eq!(body_stmts.len(), 1);
                        let (callee, _) = call_of(effect_expr(&body_stmts[0]));
                        assert_eq!(callee, "say");
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(mains(&p)[1].kind, HirStmtKind::WaitAllTasks));
    }

    #[test]
    fn unsafe_and_within_regions_lower_their_bodies_transparently() {
        let p = lower_src(
            "unsafe because testing the region\n\
             \x20   say 1\n\
             within owning\n\
             \x20   make x equal to 2\n",
        );
        let stmts = mains(&p);
        match &stmts[0].kind {
            HirStmtKind::Unsafe { body } => {
                assert_eq!(body.len(), 1);
                let (callee, args) = call_of(effect_expr(&body[0]));
                assert_eq!(callee, "say");
                assert!(matches!(args[0].kind, HirExprKind::Int(1)));
            }
            other => panic!("{other:?}"),
        }
        match &stmts[1].kind {
            HirStmtKind::Within { body } => {
                assert_eq!(body.len(), 1);
                assert!(matches!(body[0].kind, HirStmtKind::Bind { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ordinary_functions_keep_params_can_fail_and_inferred_return() {
        let p = lower_src(
            "function double\n\
             \x20   takes number called n\n\
             \x20   returns a number\n\
             \x20   gives back n times 2\n\
             function maybe\n\
             \x20   takes text called s\n\
             \x20   can fail\n\
             \x20   fail with s\n",
        );
        let double = function(&p, "double");
        assert!(double.ret_declared);
        assert_eq!(double.ret, Type::Number);
        assert!(!double.can_fail);
        assert_eq!(double.params.len(), 1);
        assert_eq!(double.params[0].0, "n");
        assert_eq!(double.params[0].1, Type::Number);
        let maybe = function(&p, "maybe");
        assert!(maybe.can_fail);
        assert!(!maybe.ret_declared);
        assert_eq!(maybe.ret, Type::Number);
        assert_eq!(maybe.params[0].0, "s");
        assert_eq!(maybe.params[0].1, Type::Text);
        match &maybe.body[0].kind {
            HirStmtKind::Fail { message } => {
                assert!(matches!(&message.kind, HirExprKind::Local(n) if n == "s"));
            }
            other => panic!("{other:?}"),
        }
    }
}
