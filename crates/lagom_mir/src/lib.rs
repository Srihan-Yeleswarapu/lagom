// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The Lagom MIR (semantic core) — M0 subset.
//!
//! Spec anchor: 00 §22.2 (the semantic core), §22.4 (verifier; debug/release
//! is *checks*, never semantics), §26.5 (the LOM instrumentation pass), doc 08
//! stage responsibilities.
//!
//! M0 scope per the implementation brief: control flow, calls, list/struct
//! ops, error propagation, say/ask — **without** M1+ forms (no coroutine
//! frames, closure environments, move/borrow markers, or ARC ops; §22.2 lists
//! them, but M0's values need none).
//!
//! The frozen form is a **CFG, not a statement tree**: every function is a
//! vector of `Block`s, each terminated by exactly one `Term`. Failure
//! propagation is explicit (13.1): `Term::Fail` names the innermost attempt's
//! landing pad; the pad's `catch_pads` entry says which local receives the
//! error message. `await`/spawn are M1 — no suspended frames yet.
//!
//! **LOM hooks (§26.5) are part of the stage contract, not a bolt-on:**
//! `instrument(&mut prog, cfg)` is *the* named pass doc 08 owns — dev builds
//! get function-entry snapshots, binding provenance, and failure events;
//! release builds are stripped and stay silent (the release-identity
//! invariant, enforced and tested here).

use lagom_diagnostics::Span;
pub use lagom_sema::Type;

// ---------------------------------------------------------------------------
// Program structure
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MirProgram {
    pub items: Vec<MirItem>,
    /// Structures in declaration order (layout input for backends).
    pub structs: Vec<MirStruct>,
    /// 10.4 finalizers: `(class name, deinit function name)` — the backends
    /// register each so the runtime can run it at the last-reference drop.
    pub deinits: Vec<(String, String)>,
    /// 12.3: interface → `(class, method callee)` vtable entries, passed
    /// through to the backends for body-side dispatch on constrained params.
    pub iface_dispatch: Vec<(String, Vec<(String, String)>)>,
    /// Kinds in declaration order (7.12): each kind's variants register their
    /// field lists with the backends' struct tables (a variant value is a
    /// struct value named by the variant).
    pub kinds: Vec<MirKind>,
    /// 17.2: the foreign functions. A call whose callee names one of these is
    /// a C call at execution time (the interpreter resolves the symbol; the
    /// native backend refuses until its ABI lowering lands).
    pub foreign: Vec<MirForeign>,
}

/// One foreign function (17.2) as MIR carries it.
#[derive(Debug, Clone)]
pub struct MirForeign {
    pub name: String,
    pub symbol: String,
    pub library: String,
    pub params: Vec<Type>,
    pub ret: Type,
}

impl MirForeign {
    /// 17.2: whether a parameter is C's floating type (the native bridge's
    /// only argument-shape distinction is number vs decimal).
    pub fn param_is_decimal(&self, i: usize) -> bool {
        matches!(self.params.get(i), Some(Type::CDecimal))
    }

    pub fn ret_is_decimal(&self) -> bool {
        matches!(self.ret, Type::CDecimal)
    }

    pub fn param_is_string(&self, i: usize) -> bool {
        matches!(self.params.get(i), Some(Type::CString))
    }

    pub fn ret_is_string(&self) -> bool {
        matches!(self.ret, Type::CString)
    }

    /// C strings need the interpreter's marshalling in this build; the
    /// native scalar bridge cannot pass or return them yet.
    pub fn has_string_surface(&self) -> bool {
        self.ret == Type::CString || self.params.iter().any(|t| *t == Type::CString)
    }
}

impl MirProgram {
    /// The first foreign call in the program, if any — the native backend's
    /// refusal names it so a `lagom build` failure is actionable.
    pub fn first_foreign_call(&self) -> Option<String> {
        let foreign: std::collections::HashSet<&str> =
            self.foreign.iter().map(|f| f.name.as_str()).collect();
        for item in &self.items {
            let f = match item {
                MirItem::Main(f)
                | MirItem::Function(f)
                | MirItem::Test(f)
                | MirItem::Comptime(f) => f,
            };
            for block in &f.blocks {
                for instr in &block.instrs {
                    if let Instr::Call { callee, .. } = instr {
                        if foreign.contains(callee.as_str()) {
                            return Some(callee.clone());
                        }
                    }
                }
            }
        }
        None
    }

    /// The first call to a foreign function the native scalar bridge cannot
    /// marshal (any C string in its signature), if one exists.
    pub fn first_unsupported_foreign_call(&self) -> Option<String> {
        let unsupported: std::collections::HashSet<&str> = self
            .foreign
            .iter()
            .filter(|f| f.has_string_surface())
            .map(|f| f.name.as_str())
            .collect();
        if unsupported.is_empty() {
            return None;
        }
        for item in &self.items {
            let f = match item {
                MirItem::Main(f)
                | MirItem::Function(f)
                | MirItem::Test(f)
                | MirItem::Comptime(f) => f,
            };
            for block in &f.blocks {
                for instr in &block.instrs {
                    if let Instr::Call { callee, .. } = instr {
                        if unsupported.contains(callee.as_str()) {
                            return Some(callee.clone());
                        }
                    }
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct MirStruct {
    pub name: String,
    /// (field, type) in declaration order.
    pub fields: Vec<(String, Type)>,
    pub span: Span,
}

/// One kind (7.12): name + variants in declaration order.
#[derive(Debug, Clone)]
pub struct MirKind {
    pub name: String,
    /// (variant name, fields (field, type)) in declaration order.
    pub variants: Vec<(String, Vec<(String, Type)>)>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum MirItem {
    /// A top-level statement batch — the driver concatenates these into the
    /// program entry (the script model, §19.1).
    Main(MirFunction),
    Function(MirFunction),
    /// A test body, zero parameters (the test runner calls each).
    Test(MirFunction),
    /// 16.2: an `at compile time` body. The driver evaluates it during
    /// compilation; it never runs at program start, so the native backend and
    /// LIR skip it.
    Comptime(MirFunction),
}

/// The capability set (§22.2: capabilities are explicit on functions). M0 has
/// exactly one; `wait` arrives with M1's `can wait`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    Fail,
}

#[derive(Debug, Clone)]
pub struct MirFunction {
    pub name: String,
    pub name_span: Span,
    pub params: Vec<LocalId>,
    /// `None` = the function returns no value (script/test bodies).
    pub ret: Option<Type>,
    pub can_fail: bool,
    /// 17.3: a C-ABI export; LIR turns these into wrappers with the C
    /// signature and `lagom build --library` emits the header and artifact.
    pub exported: bool,
    pub capabilities: Vec<Capability>,
    pub locals: Vec<Local>,
    pub blocks: Vec<Block>,
    /// Attempt landing pads: `(pad block, local receiving the message)`.
    pub catch_pads: Vec<(BlockId, LocalId)>,
    /// True for script bodies the driver concatenates into `main`.
    pub is_entry: bool,
    pub span: Span,
}

impl MirFunction {
    pub fn local(&self, id: LocalId) -> &Local {
        &self.locals[id.0]
    }

    pub fn local_ty(&self, id: LocalId) -> Type {
        self.locals[id.0].ty.clone()
    }

    pub fn block(&self, id: BlockId) -> &Block {
        &self.blocks[id.0]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalId(pub usize);

#[derive(Debug, Clone)]
pub struct Local {
    /// Source name, or a `%temp` for compiler temporaries.
    pub name: String,
    pub ty: Type,
    /// True for `make changing` bindings and loop machinery.
    pub mutable: bool,
    /// Where the binding/temporary was created (LOM provenance).
    pub span: Span,
}

impl Local {
    /// True when this local corresponds to a source binding (not `%temp`).
    pub fn is_source_binding(&self) -> bool {
        !self.name.starts_with('%')
    }
}

#[derive(Debug, Clone)]
pub struct Block {
    pub id: BlockId,
    /// Human-readable role — LOM names blocks in source words.
    pub label: String,
    pub instrs: Vec<Instr>,
    pub term: Term,
    /// Where a failure raised *by an instruction in this block* (a failing
    /// `Call`/`Convert`) goes: the innermost attempt's landing pad. `None`
    /// means the failure propagates out of the function (13.1). Explicit
    /// `fail with` carries its own target in `Term::Fail`.
    pub pad_on_fail: Option<BlockId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub usize);

// ---------------------------------------------------------------------------
// Values and instructions
// ---------------------------------------------------------------------------

/// An operand: an immediate or a local read. The type of `Local` lives in the
/// function's local table (`MirFunction::local_ty`); immediates self-describe.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
    /// The option sentinel (8.5).
    Nothing,
    Local(LocalId),
}

impl Operand {
    /// The type of an immediate. For `Local`, consult the local table — this
    /// returns `Type::Error` as a deliberate "not self-describing" marker.
    pub fn immediate_ty(&self) -> Type {
        match self {
            Operand::Int(_) => Type::Number,
            Operand::Float(_) => Type::Decimal,
            Operand::Text(_) => Type::Text,
            Operand::Bool(_) => Type::Boolean,
            Operand::Nothing => Type::Option(Box::new(Type::Error)),
            Operand::Local(_) => Type::Error,
        }
    }

    pub fn as_local(&self) -> Option<LocalId> {
        match self {
            Operand::Local(id) => Some(*id),
            _ => None,
        }
    }
}

/// The M0 value operations. §22.2's explicit memory ops are M0-reduced to
/// named locals (`Copy`) plus structured reads/writes; lists and structs are
/// runtime-managed values at M0 (ARC ops arrive with M1's reference types).
#[derive(Debug, Clone)]
pub enum Instr {
    /// `dest = value`.
    Copy { dest: LocalId, value: Operand, span: Span },
    /// `dest = op operand` (numeric negation / boolean not).
    Unary { dest: LocalId, op: UnOp, operand: Operand, span: Span },
    /// `dest = left op right`.
    Binary { dest: LocalId, op: BinOp, left: Operand, right: Operand, span: Span },
    /// `dest = callee(args)` — a user function call.
    Call { dest: LocalId, callee: String, callee_span: Span, args: Vec<Operand>, span: Span },
    /// `say value` (S-9 formatting applies in the runtime's one printing place).
    Say { value: Operand, span: Span },
    /// `dest = ask question` (reads one line of stdin as text).
    Ask { dest: LocalId, question: Operand, span: Span },
    /// `dest = Name { field: v, … }`.
    StructNew { dest: LocalId, name: String, fields: Vec<(String, Operand)>, span: Span },
    /// `dest = a new Name with field v …` (10.2) — an ARC'd reference object
    /// (9.3): identity-bearing, shared by every alias, fields mutable in
    /// place through `set`/`increase`.
    ObjectNew { dest: LocalId, name: String, fields: Vec<(String, Operand)>, span: Span },
    /// `dest = base.field`.
    FieldGet { dest: LocalId, base: Operand, field: String, field_span: Span, span: Span },
    /// `base.field = value`.
    FieldSet { base: Operand, field: String, value: Operand, span: Span },
    /// `dest = base[index]` — list index read or map key lookup.
    IndexGet { dest: LocalId, base: Operand, index: Operand, span: Span },
    /// `dest = base[index]` by insertion position — the map-iteration read.
    /// Distinct from `IndexGet`, whose map form looks up the index *as a key*.
    MapEntryAt { dest: LocalId, map: Operand, index: Operand, span: Span },
    /// `base[index] = value` — list element store or map insert.
    IndexSet { base: Operand, index: Operand, value: Operand, span: Span },
    /// `dest = [a, b, …]`.
    ListNew { dest: LocalId, elements: Vec<Operand>, span: Span },
    /// `dest = { k: v, … }`.
    MapNew { dest: LocalId, entries: Vec<(Operand, Operand)>, span: Span },
    /// `dest = (a, b)`.
    PairNew { dest: LocalId, first: Operand, second: Operand, span: Span },
    /// `dest = "a" ++ b ++ …` — interpolation lowered here (7.7); the runtime
    /// formats each part with S-9's rules in one place.
    Format { dest: LocalId, parts: Vec<FormatPart>, span: Span },
    /// `dest = convert value` — the conversion builtins (`number from …` can
    /// fail; 13.1/D-39).
    Convert { dest: LocalId, conv: Conv, value: Operand, span: Span },
    /// `dest = json from text` — parse JSON text (can fail; §19.1).
    JsonParse { dest: LocalId, text: Operand, span: Span },
    /// `dest = json text from value` — format a value as JSON (cannot fail).
    JsonFormat { dest: LocalId, value: Operand, span: Span },
    /// File operations (§19.1, can fail per §13.1). `op`:
    /// 0 read (`open file at p`), 1 write, 2 append, 3 delete,
    /// 4 exists (never fails), 5 size.
    FileOp { dest: LocalId, op: FileOp, a: Operand, b: Option<Operand>, span: Span },
    /// Network operations — same shape as `FileOp` (the `b` slot carries the
    /// second argument where an op needs two; see `NetOp`'s doc for the
    /// handle story). Both backends share one registry per run.
    NetOp { dest: LocalId, op: NetOp, a: Operand, b: Option<Operand>, span: Span },
    /// `dest = random from lo to hi`.
    Random { dest: LocalId, lo: Operand, hi: Operand, span: Span },
    /// `dest = first of list` — the option-producing head query (S-13).
    FirstOf { dest: LocalId, list: Operand, span: Span },
    /// `dest = size of value`.
    SizeOf { dest: LocalId, value: Operand, span: Span },
    /// `dest = join list`.
    Join { dest: LocalId, list: Operand, span: Span },
    /// `dest = op value` — the text operations.
    TextOp { dest: LocalId, op: TextOp, value: Operand, span: Span },
    /// `dest = op value` — the `math` module (G-9).
    MathOp { dest: LocalId, op: MathOp, value: Operand, span: Span },
    /// `dest = text split by sep` (docs/07's student text set). One op so
    /// both backends share the splitter.
    SplitText { dest: LocalId, text: Operand, sep: Operand, span: Span },
    /// `dest = sorted list` (comparison on the runtime's ordering rules).
    SortList { dest: LocalId, list: Operand, span: Span },
    /// `dest = the variant tag of value` — the kind scrutinee's variant name
    /// (7.12's tag read). Nothing when the value is not a variant.
    VariantTag { dest: LocalId, value: Operand, span: Span },
    /// `dest = pair.first | pair.second` (7.15 pair destructure). `second`
    /// selects the right half.
    PairGet { dest: LocalId, pair: Operand, second: bool, span: Span },
    /// `dest = a closure over function with captures [c, …]` (11.1). The
    /// closure value is the function name plus its captured locals; calling
    /// one is `CallClosure`.
    MakeClosure { dest: LocalId, function: String, captures: Vec<Operand>, span: Span },
    /// `dest = call f(args…)` — apply a closure value (11.1/11.2). The
    /// closure's captures ride inside the closure value; `args` are the
    /// call-site arguments. A failing closure routes like `Call`.
    CallClosure { dest: LocalId, f: Operand, args: Vec<Operand>, span: Span },
    /// `start a task` (14.2): schedule the zero-param closure to run at the
    /// region's join point. `keep_going` selects the supervision mode — this
    /// task's failure is consumed at the join instead of re-raised.
    SpawnTask { f: Operand, keep_going: bool, span: Span },
    /// `wait for all tasks` (14.2) / the region's implicit join: run every
    /// task this function spawned so far, in spawn order, to completion;
    /// then re-raise the first non-`keep going` failure at this site.
    DrainTasks { span: Span },
    /// `send value to channel` (14.3): queue a deep-copied value.
    SendChannel { value: Operand, channel: Operand, span: Span },
    /// `dest = receive from channel` (14.3): dequeue; the empty-wait rule
    /// runs the join barrier first, then fails on still-empty.
    ReceiveChannel { dest: LocalId, channel: Operand, span: Span },
    /// `dest = a channel of T` (14.3): build the typed FIFO channel value.
    NewChannel { dest: LocalId, span: Span },
    /// `dest = map list with f` / `keep list with f` / `combine list start f`
    /// (11.2). The combinators are one MIR op each so both backends share
    /// the loop; `f` is a closure value.
    MapList { dest: LocalId, list: Operand, f: Operand, span: Span },
    KeepList { dest: LocalId, list: Operand, f: Operand, span: Span },
    CombineList { dest: LocalId, list: Operand, start: Operand, f: Operand, span: Span },
    /// `check that value` — a test assertion; the runtime renders the
    /// comparison on failure (docs/13 G-4, doc 09's report format). When the
    /// checked expression *is* a comparison, its operator and operands ride
    /// along so the failure can name both sides.
    Check {
        value: Operand,
        cmp: Option<(BinOp, Operand, Operand)>,
        /// `try many random` bindings, rendered with a failing check so the
        /// report shows the counterexample; empty for an ordinary check.
        context: Vec<(String, Operand)>,
        span: Span,
    },

    // ----- LOM event probes (§26.5) — emitted only by `instrument` in dev -----
    /// Function entry with argument snapshots (provenance: the parameter's
    /// own binding site).
    EventFunctionEntry { function: String, args: Vec<(String, Operand)> },
    /// Function exit with the returned value's snapshot, immediately before
    /// a normal `Return` terminator. Failures unwind without an exit event:
    /// the failing frame is still part of what the report shows.
    EventFunctionExit { function: String, value: Operand },
    /// A binding record: where a value came from (26.5's value provenance).
    EventBind { name: String, value: Operand, site: Span },
    /// A failure about to propagate (the ring's payoff record).
    EventFail { message: Operand },
}

impl Instr {
    /// The source span that produced this instruction (the debugger's line
    /// granularity; LOM probes carry the binding site or the default span).
    pub fn span(&self) -> Span {
        match self {
            Instr::Copy { span, .. }
            | Instr::Unary { span, .. }
            | Instr::Binary { span, .. }
            | Instr::Call { span, .. }
            | Instr::Say { span, .. }
            | Instr::Ask { span, .. }
            | Instr::StructNew { span, .. }
            | Instr::ObjectNew { span, .. }
            | Instr::FieldGet { span, .. }
            | Instr::FieldSet { span, .. }
            | Instr::IndexGet { span, .. }
            | Instr::MapEntryAt { span, .. }
            | Instr::IndexSet { span, .. }
            | Instr::ListNew { span, .. }
            | Instr::MapNew { span, .. }
            | Instr::PairNew { span, .. }
            | Instr::Format { span, .. }
            | Instr::Convert { span, .. }
            | Instr::JsonParse { span, .. }
            | Instr::JsonFormat { span, .. }
            | Instr::FileOp { span, .. }
            | Instr::NetOp { span, .. }
            | Instr::Random { span, .. }
            | Instr::FirstOf { span, .. }
            | Instr::SizeOf { span, .. }
            | Instr::Join { span, .. }
            | Instr::TextOp { span, .. }
            | Instr::MathOp { span, .. }
            | Instr::SplitText { span, .. }
            | Instr::SortList { span, .. }
            | Instr::VariantTag { span, .. }
            | Instr::PairGet { span, .. }
            | Instr::MakeClosure { span, .. }
            | Instr::CallClosure { span, .. }
            | Instr::SpawnTask { span, .. }
            | Instr::DrainTasks { span }
            | Instr::SendChannel { span, .. }
            | Instr::ReceiveChannel { span, .. }
            | Instr::NewChannel { span, .. }
            | Instr::MapList { span, .. }
            | Instr::KeepList { span, .. }
            | Instr::CombineList { span, .. }
            | Instr::Check { span, .. } => *span,
            Instr::EventFunctionEntry { .. }
            | Instr::EventFunctionExit { .. }
            | Instr::EventFail { .. } => Span::default(),
            Instr::EventBind { site, .. } => *site,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

/// The M0 operator set (7.3). `Div` promotes (D-10); `DivEvenly` floors.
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
    /// Text containment (`contains`, docs/07's student text set).
    Contains,
    /// G-27: `bigger of a and b` — the maximum of two numbers.
    Max,
    /// G-27: `smaller of a and b` — the minimum of two numbers.
    Min,
}

#[derive(Debug, Clone)]
pub enum FormatPart {
    Lit(String),
    Value(Operand),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conv {
    ToNumber,
    ToDecimal,
    ToText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextOp {
    Uppercase,
    Lowercase,
    Trim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathOp {
    SquareRoot,
    Floor,
}

/// G-27: the §7.8 `bigger of a and b` / `smaller of a and b` max/min calls
/// lower to a binary instruction (they compare two numbers).

/// The file operations (§19.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOp {
    Read,
    Write,
    Append,
    Delete,
    Exists,
    Size,
}

/// The network operations (M2's sockets/HTTP surface). Listeners and
/// connections are *number handles*: the value type stays `number`, the
/// backend lookup transforms the detection. Hosts are text and ports are
/// numbers. Every op except `Port`/`Close` can fail (§13.1); the failure
/// value is the message text (S-10).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NetOp {
    /// `open listener at <port>` — bind TCP and store the listener.
    Listen,
    /// `port of <listener>` — the port actually bound (port 0 → ephemeral).
    Port,
    /// `expect connection from <listener>` — accept one connection.
    Accept,
    /// `open connection to <host> at <port>` — connect out (TCP).
    Connect,
    /// `put <text> at <connection>` — write all the bytes; gives back the count.
    Put,
    /// `take from <connection>` — read one chunk (blocking; ≤ 64 KiB), as text.
    Take,
    /// `close <listener-or-connection>` — stop that endpoint.
    Close,
}

// ---------------------------------------------------------------------------
// Terminators — the CFG edges
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Term {
    /// Unconditional jump.
    Goto(BlockId),
    /// `if cond → then, else otherwise`.
    Branch { cond: Operand, then: BlockId, otherwise: BlockId },
    /// `stop` — leave the enclosing loop.
    Break { target: BlockId },
    /// `next` — continue the enclosing loop.
    Continue { target: BlockId },
    /// `gives back value`.
    Return { value: Operand },
    /// `fail with message` — jump to `catch` (the innermost attempt's landing
    /// pad), or out of the function when `catch` is `None` (13.1: the caller
    /// sees the failure; sema's E0302 check proves every path is caught or the
    /// function declares `can fail`).
    Fail { message: Operand, catch: Option<BlockId>, span: Span },
    /// Builder-internal marker for a block not yet terminated. The verifier
    /// rejects it in finished functions (§22.4).
    #[doc(hidden)]
    Unreachable,
}

// ---------------------------------------------------------------------------
// Construction: HIR → MIR (structural)
// ---------------------------------------------------------------------------

/// Lower a checked-and-desugared program to MIR. Structural only — run
/// [`instrument`] afterwards to add the LOM probes a build mode needs.
pub fn lower(program: lagom_hir::HirProgram) -> MirProgram {
    let mut structs: Vec<MirStruct> = Vec::new();
    let mut kinds: Vec<MirKind> = Vec::new();
    let mut items: Vec<MirItem> = Vec::new();
    let deinits: Vec<(String, String)> = program.deinits.clone();
    let iface_dispatch = program.iface_dispatch.clone();
    let foreign: Vec<MirForeign> = program
        .foreign
        .iter()
        .map(|f| MirForeign {
            name: f.name.clone(),
            symbol: f.symbol.clone(),
            library: f.library.clone(),
            params: f.params.clone(),
            ret: f.ret.clone(),
        })
        .collect();
    // Lambda lowering is a two-phase affair inside `lower`: every lowering
    // pass shares one `pending` queue so lambdas in lambdas also land.
    let mut pending: Vec<(lagom_hir::HirExprKind, Vec<(String, Type)>)> = Vec::new();
    // First-class function names (11.1): every function used as a VALUE gets
    // a synthetic forwarding closure so the uniform closure ABI applies. Two
    // passes (bodies may reference functions declared later).
    for item in &program.items {
        if let lagom_hir::HirItem::Function(f) = item {
            pending.push((lagom_hir::HirExprKind::Lambda {
                params: f.params.iter().map(|(n, t, s)| (n.clone(), t.clone(), *s)).collect(),
                ret: f.ret.clone(),
                body: Box::new(lagom_hir::HirExpr {
                    kind: lagom_hir::HirExprKind::Call {
                        callee: f.name.clone(),
                        callee_span: f.span,
                        args: f
                            .params
                            .iter()
                            .map(|(n, t, s)| lagom_hir::HirExpr {
                                kind: lagom_hir::HirExprKind::Local(n.clone()),
                                ty: t.clone(),
                                span: *s,
                            })
                            .collect(),
                    },
                    ty: f.ret.clone(),
                    span: f.span,
                }),
                span: f.span,
                name: Some(format!("%lambda fn:{}", f.name)),
                body_stmts: Vec::new(),
            }, Vec::new()));
        }
    }
    // Top-level statements merge into ONE script body (§19.1's script model —
    // sema already checked them against one shared top-level scope).
    let mut script: Vec<lagom_hir::HirStmt> = Vec::new();
    let fn_names = program_function_names(&program);
    for item in program.items {
        match item {
            lagom_hir::HirItem::Use { .. } => {}
            lagom_hir::HirItem::Structure(s) => structs.push(MirStruct {
                name: s.name,
                fields: s.fields.iter().map(|(n, t, _)| (n.clone(), t.clone())).collect(),
                span: Span::default(),
            }),
            lagom_hir::HirItem::Kind(k) => {
                // A variant value is a struct value named by the variant
                // (§7.12's tagged-union reading): each variant registers its
                // field list in the struct table, so construction/field ops
                // share the struct machinery on both backends.
                let mut mvariants: Vec<(String, Vec<(String, Type)>)> = Vec::new();
                for (vname, fields, vspan) in k.variants {
                    let fty: Vec<(String, Type)> =
                        fields.iter().map(|(n, t, _)| (n.clone(), t.clone())).collect();
                    structs.push(MirStruct { name: vname.clone(), fields: fty.clone(), span: vspan });
                    mvariants.push((vname, fty));
                }
                kinds.push(MirKind { name: k.name, variants: mvariants, span: Span::default() });
            }
            lagom_hir::HirItem::Function(f) => {
                let (mf, mut lambdas) = lower_function(f, false, &fn_names);
                items.push(MirItem::Function(mf));
                pending.append(&mut lambdas);
            }
            lagom_hir::HirItem::Test(f) => {
                let (mf, mut lambdas) = lower_function(f, false, &fn_names);
                items.push(MirItem::Test(mf));
                pending.append(&mut lambdas);
            }
            lagom_hir::HirItem::Comptime(c) => {
                let (mut mf, mut lambdas) = lower_script(c.body, &fn_names);
                mf.name = c.name;
                mf.is_entry = false;
                mf.span = c.span;
                items.push(MirItem::Comptime(mf));
                pending.append(&mut lambdas);
            }
            lagom_hir::HirItem::Main(stmt) => script.push(stmt),
        }
    }
    if !script.is_empty() {
        let (main, mut lambdas) = lower_script(script, &fn_names);
        items.push(MirItem::Main(main));
        pending.append(&mut lambdas);
    }
    // Drain the lambda queue breadth-first: lowering one lambda may enqueue
    // more (a lambda inside a lambda).
    let mut n = 0;
    while let Some((kind, site_caps)) = pending.first().cloned() {
        pending.remove(0);
        if let lagom_hir::HirExprKind::Lambda { params, ret, body, body_stmts, span, name } = kind {
            // The HIR-assigned stable name wins (codegen's lambda table and
            // the MakeClosure site must agree); auto-number the rest.
            let name = name.unwrap_or_else(|| {
                let assigned = format!("%lambda a{n}");
                n += 1;
                assigned
            });
            let (f, more) = lower_lambda(&name, params, ret, body, body_stmts, site_caps, span, &fn_names);
            items.push(MirItem::Function(f));
            pending.extend(more);
        }
    }
    MirProgram { items, structs, kinds, deinits, iface_dispatch, foreign }
}

/// The build-mode configuration — a compile-time choice, not a runtime
/// switch (§26.5: "observability is a build mode, not a runtime cost you opt
/// out of").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LomConfig {
    pub dev: bool,
}

impl LomConfig {
    pub const DEV: LomConfig = LomConfig { dev: true };
    pub const RELEASE: LomConfig = LomConfig { dev: false };
}

fn lower_function(
    f: lagom_hir::HirFunction,
    is_entry: bool,
    fn_names: &std::collections::HashSet<String>,
) -> (MirFunction, Vec<(lagom_hir::HirExprKind, Vec<(String, Type)>)>) {
    let mut lx = FunctionLowerer::new_named(f.name.clone(), Some(f.ret.clone()), f.can_fail, is_entry, f.span, fn_names.clone());
    lx.exported = f.exported;
    for (name, ty, span) in &f.params {
        let id = lx.new_local(name, ty.clone(), false, *span);
        lx.declare(name, id);
        lx.params.push(id);
    }
    lx.push_block("entry");
    for s in f.body {
        lx.stmt(s);
    }
    let pending = std::mem::take(&mut lx.pending_lambdas);
    (lx.finish(), pending)
}

/// The program's user-function names (first-class function reads, 11.1).
fn program_function_names(program: &lagom_hir::HirProgram) -> std::collections::HashSet<String> {
    program
        .items
        .iter()
        .filter_map(|i| match i {
            lagom_hir::HirItem::Function(f) => Some(f.name.clone()),
            _ => None,
        })
        .collect()
}

fn lower_script(stmts: Vec<lagom_hir::HirStmt>, fn_names: &std::collections::HashSet<String>) -> (MirFunction, Vec<(lagom_hir::HirExprKind, Vec<(String, Type)>)>) {
    let span = stmts.first().map(|s| s.span).unwrap_or_default();
    let mut lx = FunctionLowerer::new_named("main".to_string(), None, false, true, span, fn_names.clone());
    lx.push_block("entry");
    for s in stmts {
        lx.stmt(s);
    }
    let pending = std::mem::take(&mut lx.pending_lambdas);
    (lx.finish(), pending)
}

/// A lambda becomes a synthetic function `%lambda N` whose ONE parameter is
/// the args list `[captures…, formals…]` (the uniform closure ABI: both
/// backends call it identically). Returns the function plus any nested
/// lambdas its body enqueued.
fn lower_lambda(
    name: &str,
    params: Vec<(String, Type, Span)>,
    _ret: Type,
    body: Box<lagom_hir::HirExpr>,
    body_stmts: Vec<lagom_hir::HirStmt>,
    // The closure's captures with their make-site types (the make-site owns
    // the scope; this deferred lowering only unpacks what it is given).
    captures: Vec<(String, Type)>,
    span: Span,
    fn_names: &std::collections::HashSet<String>,
) -> (MirFunction, Vec<(lagom_hir::HirExprKind, Vec<(String, Type)>)>) {
    let mut lx = FunctionLowerer::new_named(name.to_string(), Some(Type::Error), false, false, span, fn_names.clone());
    // The single parameter: the packed args list.
    let args_local = lx.new_local("%args", Type::List(Box::new(Type::Error)), false, span);
    lx.params.push(args_local);
    lx.push_block("entry");
    lx.unpack_packed(&params, captures, args_local, span);
    if !body_stmts.is_empty() {
        // The block form (§11.1: a full function): lower every checked
        // statement; the `gives back` inside lowers to a Return terminators.
        for s in body_stmts {
            lx.stmt(s);
        }
        // A body ending without a `gives back` falls off the end: return
        // nothing (matches the interpreter's fall-off default).
        if !lx.is_terminated() {
            let nothing = lx.new_local("%ret0", Type::Error, true, span);
            lx.emit(Instr::Copy { dest: nothing, value: Operand::Nothing, span });
            lx.terminate(Term::Return { value: Operand::Local(nothing) });
        }
    } else {
        let v = lx.expr(*body);
        lx.terminate(Term::Return { value: Operand::Local(v) });
    }
    let pending = std::mem::take(&mut lx.pending_lambdas);
    (lx.finish(), pending)
}

struct FunctionLowerer {
    name: String,
    ret: Option<Type>,
    can_fail: bool,
    /// 17.3: whether this is an `export function` (see `MirFunction`).
    exported: bool,
    is_entry: bool,
    span: Span,
    params: Vec<LocalId>,
    locals: Vec<Local>,
    scopes: Vec<std::collections::HashMap<String, LocalId>>,
    blocks: Vec<Block>,
    active: BlockId,
    /// Function names visible in this program (first-class functions, 11.1):
    /// a bare read of one lowers to a closure value over the forwarding
    /// lambda `%lambda fn:<name>`, not a local read (which would be Nothing).
    function_names: std::collections::HashSet<String>,
    /// Stack of open attempt pads — a `Fail` inside binds to the innermost.
    catches: Vec<BlockId>,
    /// `(join, cond)` of each enclosing loop, innermost last.
    loop_targets: Vec<(BlockId, BlockId)>,
    catch_pads: Vec<(BlockId, LocalId)>,
    /// Lambdas discovered while lowering this function; `lower` turns them
    /// into synthetic functions after the walk.
    /// The lambda queue: the kind to lower plus the captures (name, make-site
    /// type) the closure packed — the synthetic function unpacks them.
    pending_lambdas: Vec<(lagom_hir::HirExprKind, Vec<(String, Type)>)>,
    /// Every binding this function declared, with its type (`make`s and
    /// formals). The MakeClosure site consults it so each capture's entry in
    /// the pending queue carries the same type the unpack will declare.
    captured_types: std::collections::HashMap<String, Type>,
    /// Monotonic synthetic-lambda name source, seeded per enclosing function
    /// so names are unique across the whole program: `pending_lambdas.len()`
    /// resets after every drain, and each user function gets a fresh
    /// `FunctionLowerer`, so a bare counter would give two functions each
    /// holding one lambda the same `%lambda s0` — a duplicate-definition
    /// error in codegen. Seeding from the (unique) enclosing function name
    /// keeps every synthetic name program-unique.
    lambda_seq: usize,
    /// 14.2: whether an unrejoined `start a task` ran in this body — the
    /// implicit region join is injected at function end when it did.
    saw_spawn: bool,
    /// Sampled property bindings visible to checks in the current body.
    property_bindings: Vec<(String, lagom_hir::HirExpr)>,
}

impl FunctionLowerer {
    fn new_named(
        name: String,
        ret: Option<Type>,
        can_fail: bool,
        is_entry: bool,
        span: Span,
        function_names: std::collections::HashSet<String>,
    ) -> Self {
        // Seed the synthetic-lambda counter from the enclosing function's
        // name so names stay unique across the whole program (see
        // `lambda_seq`). The hash is stable for a given input program, so
        // codegen's symbol table stays deterministic.
        let seed = name.split_whitespace().map(|w| w.len()).sum::<usize>()
            + name.len() * 31;
        FunctionLowerer::new_seeded(name, ret, can_fail, is_entry, span, function_names, seed)
    }

    fn new_seeded(
        name: String,
        ret: Option<Type>,
        can_fail: bool,
        is_entry: bool,
        span: Span,
        function_names: std::collections::HashSet<String>,
        seed: usize,
    ) -> Self {
        FunctionLowerer {
            name,
            ret,
            can_fail,
            exported: false,
            is_entry,
            span,
            params: Vec::new(),
            locals: Vec::new(),
            scopes: vec![std::collections::HashMap::new()],
            blocks: Vec::new(),
            active: BlockId(0),
            function_names,
            catches: Vec::new(),
            loop_targets: Vec::new(),
            catch_pads: Vec::new(),
            pending_lambdas: Vec::new(),
            captured_types: std::collections::HashMap::new(),
            lambda_seq: seed,
            saw_spawn: false,
            property_bindings: Vec::new(),
        }
    }

    /// A unique synthetic-lambda name (see `lambda_seq`). The enclosing
    /// function's name is baked in: two functions each holding one lambda
    /// must not collide on `%lambda s0`.
    fn next_lambda_name(&mut self) -> String {
        let tag: String = self.name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        let name = format!("%lambda {}s{}", tag, self.lambda_seq);
        self.lambda_seq += 1;
        name
    }

    fn new_local(&mut self, name: &str, ty: Type, mutable: bool, span: Span) -> LocalId {
        let id = LocalId(self.locals.len());
        self.locals.push(Local { name: name.to_string(), ty, mutable, span });
        id
    }

    fn declare(&mut self, name: &str, id: LocalId) {
        self.scopes.last_mut().unwrap().insert(name.to_string(), id);
    }

    /// Unpack the synthetic function's single packed args list into
    /// read-only locals — formals first, captures after (the uniform closure
    /// ABI both backends call through). Captures unpack like formals: the
    /// body can read them, and without the unpack the name resolves to a
    /// Nothing default and the capture is silently lost.
    fn unpack_packed(
        &mut self,
        formals: &[(String, Type, Span)],
        captures: Vec<(String, Type)>,
        args_local: LocalId,
        span: Span,
    ) {
        for (i, (pname, pty, pspan)) in formals.iter().enumerate() {
            let slot = self.new_local(&format!("%arg{i}"), pty.clone(), false, *pspan);
            let idx = self.new_local("%ix", Type::Number, false, span);
            self.emit(Instr::Copy { dest: idx, value: Operand::Int(i as i64), span });
            let dest = self.new_local("%unpack", pty.clone(), false, span);
            self.emit(Instr::IndexGet { dest, base: Operand::Local(args_local), index: Operand::Local(idx), span });
            self.emit(Instr::Copy { dest: slot, value: Operand::Local(dest), span });
            self.declare(pname, slot);
        }
        let nf = formals.len();
        for (j, (cname, cty)) in captures.iter().enumerate() {
            let i = nf + j;
            let slot = self.new_local(&format!("%cap{j}"), cty.clone(), false, span);
            let idx = self.new_local("%ix", Type::Number, false, span);
            self.emit(Instr::Copy { dest: idx, value: Operand::Int(i as i64), span });
            let dest = self.new_local("%unpack", cty.clone(), false, span);
            self.emit(Instr::IndexGet { dest, base: Operand::Local(args_local), index: Operand::Local(idx), span });
            self.emit(Instr::Copy { dest: slot, value: Operand::Local(dest), span });
            self.declare(cname, slot);
        }
    }

    fn resolve(&self, name: &str) -> Option<LocalId> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }

    fn local_ty(&self, id: LocalId) -> Type {
        self.locals[id.0].ty.clone()
    }

    fn emit(&mut self, instr: Instr) {
        self.blocks[self.active.0].instrs.push(instr);
    }

    fn terminate(&mut self, term: Term) {
        self.blocks[self.active.0].term = term;
    }

    fn is_terminated(&self) -> bool {
        !matches!(self.blocks[self.active.0].term, Term::Unreachable)
    }

    /// If the active block has no terminator, give it one and open a fresh
    /// continuation block (statements after `stop`/`gives back`/`fail`).
    fn chain(&mut self, label: &str) {
        if self.is_terminated() {
            self.push_block(label);
        }
    }

    /// Create a fresh unterminated block **without** leaving the current one
    /// active — reserve the block, fill it later with `set_active`.
    fn reserve_block(&mut self, label: &str) -> BlockId {
        let id = BlockId(self.blocks.len());
        self.blocks.push(Block {
            id,
            label: label.to_string(),
            instrs: Vec::new(),
            term: Term::Unreachable,
            pad_on_fail: None,
        });
        id
    }

    /// Create a fresh unterminated block and make it active (the entry block,
    /// and fall-through continuations after terminators).
    fn push_block(&mut self, label: &str) -> BlockId {
        let id = self.reserve_block(label);
        self.active = id;
        id
    }

    fn set_active(&mut self, id: BlockId) {
        self.active = id;
    }

    /// Give the active block a `Goto target` terminator if it is still open.
    /// (A block that already ended in `stop`/`gives back`/`fail` needs nothing;
    /// its chained continuation block is the one that flows onward.)
    fn end_with_goto(&mut self, target: BlockId) {
        if !self.is_terminated() {
            self.terminate(Term::Goto(target));
        }
    }



    fn finish(mut self) -> MirFunction {
        // 14.2: the region's implicit join. Any task this function spawned
        // without an explicit `wait for all tasks` joins here — one injected
        // DrainTasks in the entry block before the fall-out, so the structured
        // guarantee (no orphaned tasks) is a property of the MIR itself.
        if self.saw_spawn {
            self.emit(Instr::DrainTasks { span: self.span });
            self.saw_spawn = false;
        }
        // Any block still unterminated gets an implicit return. For reachable
        // straight-line ends this is the natural fall-out; sema has already
        // proved every *reachable* path gives back when one is required.
        for b in &mut self.blocks {
            if matches!(b.term, Term::Unreachable) {
                b.term = Term::Return { value: Operand::Nothing };
            }
        }
        let capabilities = if self.can_fail { vec![Capability::Fail] } else { Vec::new() };
        MirFunction {
            name: self.name,
            name_span: self.span,
            params: self.params,
            ret: self.ret,
            can_fail: self.can_fail,
            exported: self.exported,
            capabilities,
            locals: self.locals,
            blocks: self.blocks,
            catch_pads: self.catch_pads,
            is_entry: self.is_entry,
            span: self.span,
        }
    }

    // ----- expressions -----

    /// Evaluate `e` to an operand (an immediate when it already is one).
    fn op(&mut self, e: lagom_hir::HirExpr) -> Operand {
        let fn_value = match &e.kind {
            lagom_hir::HirExprKind::Local(name)
                if self.resolve(name).is_none() && self.function_names.contains(name) =>
            {
                // A first-class function read (11.1): lower to the closure
                // value over the forwarding lambda, not a local read.
                let ty = e.ty.clone();
                let span = e.span;
                let fname = format!("%lambda fn:{}", name);
                let dest = self.new_local("%t", ty, true, span);
                self.emit(Instr::MakeClosure { dest, function: fname, captures: Vec::new(), span });
                Some(dest)
            }
            _ => None,
        };
        if let Some(id) = fn_value {
            return Operand::Local(id);
        }
        match e.kind {
            lagom_hir::HirExprKind::Int(v) => Operand::Int(v),
            lagom_hir::HirExprKind::Float(v) => Operand::Float(v),
            lagom_hir::HirExprKind::Text(v) => Operand::Text(v),
            lagom_hir::HirExprKind::Bool(v) => Operand::Bool(v),
            lagom_hir::HirExprKind::Nothing => Operand::Nothing,
            lagom_hir::HirExprKind::Local(name) => match self.resolve(&name) {
                Some(id) => Operand::Local(id),
                // Unreachable in clean programs; sema rejects unknown names.
                None => Operand::Nothing,
            },
            _ => Operand::Local(self.expr(e)),
        }
    }

    /// Evaluate `e` into a fresh local and return its id.
    /// Two expressions in order (a helper for multi-operand statements).
    fn expr2(&mut self, a: lagom_hir::HirExpr, b: lagom_hir::HirExpr) -> (LocalId, LocalId) {
        let la = self.expr(a);
        let lb = self.expr(b);
        (la, lb)
    }

    fn expr(&mut self, e: lagom_hir::HirExpr) -> LocalId {
        let span = e.span;
        let ty = e.ty.clone();
        match e.kind {
            lagom_hir::HirExprKind::Int(v) => self.immediate(Operand::Int(v), ty, span),
            lagom_hir::HirExprKind::Float(v) => self.immediate(Operand::Float(v), ty, span),
            lagom_hir::HirExprKind::Text(v) => self.immediate(Operand::Text(v), ty, span),
            lagom_hir::HirExprKind::Bool(v) => self.immediate(Operand::Bool(v), ty, span),
            lagom_hir::HirExprKind::Nothing => self.immediate(Operand::Nothing, ty, span),
            lagom_hir::HirExprKind::Local(name) => match self.resolve(&name) {
                Some(id) => self.immediate(Operand::Local(id), ty, span),
                None if self.function_names.contains(&name) => {
                    // First-class function read (11.1): the value is a
                    // closure over the forwarding lambda `%lambda fn:<name>`
                    // (registered for every function in `lower`).
                    let fname = format!("%lambda fn:{}", name);
                    let dest = self.new_local("%t", ty, true, span);
                    self.emit(Instr::MakeClosure { dest, function: fname, captures: Vec::new(), span });
                    dest
                }
                None => {
                    let id = self.new_local(&name, ty.clone(), false, span);
                    self.immediate(Operand::Local(id), ty, span)
                }
            },
            lagom_hir::HirExprKind::Call { callee, callee_span: _, args } if callee == "call" => {
                // Calling a closure value (11.1/11.2): `call f with x`. The
                // callee expression is the closure operand; `args` are the
                // call-site arguments.
                let mut it = args.into_iter();
                let fv = it.next().expect("call arity checked by sema");
                let f = self.op(fv);
                let cargs = it.map(|a| self.op(a)).collect();
                let dest = self.new_local("%t", ty, true, span);
                self.emit(Instr::CallClosure { dest, f, args: cargs, span });
                dest
            }
            lagom_hir::HirExprKind::Call { callee, callee_span, args } => {
                self.call_expr(callee, callee_span, args, ty, span)
            }
            lagom_hir::HirExprKind::VariantLit { variant, fields } => {
                // A variant value is a struct value named by the variant
                // (the shared struct machinery, 7.12).
                let dest = self.new_local("%t", ty, true, span);
                let fields = fields
                    .into_iter()
                    .map(|(n, v)| {
                        let v = self.op(v);
                        (n, v)
                    })
                    .collect();
                self.emit(Instr::StructNew { dest, name: variant, fields, span });
                dest
            }
            lagom_hir::HirExprKind::Lambda { params, ret, body, body_stmts, span: lspan, name } => {
                // Enqueue the lambda for its own synthetic function; the
                // value here is the closure over it (uniform list ABI).
                let lname = name.unwrap_or_else(|| self.next_lambda_name());
                let formals: Vec<String> = params.iter().map(|(n, _, _)| n.clone()).collect();
                // The capture walk covers both lambda shapes: an inline
                // expression body, and the block form's statement body
                // (14.2's `start a task` builds exactly that — a body that
                // only sends to the channel has no expression reads at all).
                let mut names: Vec<String> = Vec::new();
                collect_free(&body.kind, &formals, &mut names);
                for s in &body_stmts {
                    collect_free_stmt(&s.kind, &formals, &mut names);
                }
                // (name, LocalId) pairs, in capture order.
                let resolved = self.resolve_captures(names);
                // The synthetic function unpacks by NAME, so the queue
                // carries each capture's make-site type (the type of the
                // local the closure reads).
                let site_caps: Vec<(String, Type)> = resolved
                    .iter()
                    .map(|(n, _, t)| (n.clone(), t.clone()))
                    .collect();
                self.pending_lambdas.push((lagom_hir::HirExprKind::Lambda {
                    params: params.clone(),
                    ret,
                    body: body.clone(),
                    body_stmts: body_stmts.clone(),
                    span: lspan,
                    name: Some(lname.clone()),
                }, site_caps));
                let dest = self.new_local("%t", ty, true, span);
                let caps: Vec<Operand> = resolved
                    .into_iter()
                    .map(|(_, id, _)| Operand::Local(id))
                    .collect();
                self.emit(Instr::MakeClosure { dest, function: lname, captures: caps, span });
                dest
            }
            // 14.3: a send in value position still queues — its value is
            // nothing (a clean program never reads it).
            lagom_hir::HirExprKind::SendToChannel { value, channel } => {
                let dest = self.new_local("%t", ty, true, span);
                let vp = self.op(*value);
                let cp = self.op(*channel);
                self.emit(Instr::SendChannel { value: vp, channel: cp, span });
                self.emit(Instr::Copy {
                    dest,
                    value: Operand::Nothing,
                    span,
                });
                dest
            }
            // 14.3: the channel construction and the receive query.
            lagom_hir::HirExprKind::NewChannel { span: cspan } => {
                let dest = self.new_local("%t", ty, true, span);
                self.emit(Instr::NewChannel { dest, span: cspan });
                dest
            }
            lagom_hir::HirExprKind::ReceiveFrom { channel, span: rspan } => {
                let c = self.expr(*channel);
                let dest = self.new_local("%t", ty, true, span);
                self.emit(Instr::ReceiveChannel {
                    dest,
                    channel: Operand::Local(c),
                    span: rspan,
                });
                dest
            }
            lagom_hir::HirExprKind::Field { base, field, field_span } => {
                let dest = self.new_local("%t", ty, true, span);
                let b = self.op(*base);
                self.emit(Instr::FieldGet { dest, base: b, field, field_span, span });
                dest
            }
            lagom_hir::HirExprKind::Index { base, index } => {
                let dest = self.new_local("%t", ty, true, span);
                let b = self.op(*base);
                let i = self.op(*index);
                self.emit(Instr::IndexGet { dest, base: b, index: i, span });
                dest
            }
            lagom_hir::HirExprKind::StructLit { name, fields } => {
                let dest = self.new_local("%t", ty, true, span);
                let fields = fields
                    .into_iter()
                    .map(|(n, v, _)| {
                        let v = self.op(v);
                        (n, v)
                    })
                    .collect();
                self.emit(Instr::StructNew { dest, name, fields, span });
                dest
            }
            lagom_hir::HirExprKind::NewObject { name, fields } => {
                // Class construction (10.2): the ARC'd reference object
                // (9.3) — its own instruction so the backends build a
                // shared, mutable object rather than a struct value.
                let dest = self.new_local("%t", ty, true, span);
                let fields = fields
                    .into_iter()
                    .map(|(n, v, _)| {
                        let v = self.op(v);
                        (n, v)
                    })
                    .collect();
                self.emit(Instr::ObjectNew { dest, name, fields, span });
                dest
            }
            lagom_hir::HirExprKind::List(elems) => {
                let dest = self.new_local("%t", ty, true, span);
                let elems = elems.into_iter().map(|e| self.op(e)).collect();
                self.emit(Instr::ListNew { dest, elements: elems, span });
                dest
            }
            lagom_hir::HirExprKind::Map(entries) => {
                let dest = self.new_local("%t", ty, true, span);
                let entries = entries
                    .into_iter()
                    .map(|(k, v)| (self.op(k), self.op(v)))
                    .collect();
                self.emit(Instr::MapNew { dest, entries, span });
                dest
            }
            lagom_hir::HirExprKind::Pair(f, s) => {
                let dest = self.new_local("%t", ty, true, span);
                let f = self.op(*f);
                let s = self.op(*s);
                self.emit(Instr::PairNew { dest, first: f, second: s, span });
                dest
            }
            lagom_hir::HirExprKind::Unary { op, inner } => {
                let dest = self.new_local("%t", ty, true, span);
                let i = self.op(*inner);
                let op = match op {
                    lagom_hir::UnOp::Neg => UnOp::Neg,
                    lagom_hir::UnOp::Not => UnOp::Not,
                };
                self.emit(Instr::Unary { dest, op, operand: i, span });
                dest
            }
            lagom_hir::HirExprKind::Binary { op, left, right } => {
                let dest = self.new_local("%t", ty, true, span);
                let l = self.op(*left);
                let r = self.op(*right);
                self.emit(Instr::Binary { dest, op: lower_binop(op), left: l, right: r, span });
                dest
            }
            lagom_hir::HirExprKind::Format { parts } => {
                let dest = self.new_local("%t", ty, true, span);
                let parts = parts
                    .into_iter()
                    .map(|p| match p {
                        lagom_hir::HirFormatPart::Lit(s) => FormatPart::Lit(s),
                        lagom_hir::HirFormatPart::Value(e) => FormatPart::Value(self.op(e)),
                    })
                    .collect();
                self.emit(Instr::Format { dest, parts, span });
                dest
            }
            lagom_hir::HirExprKind::Attempt(inner) => {
                // A bare attempt in expression position (13.1/R-20.1,
                // G-15 in docs/14): the success value flows on; a failure
                // propagates out of the enclosing function (sema required
                // `can fail`). This is *not* caught here — the catch pad is
                // the statement-form tails' job. The inner call may Fail,
                // which is exactly the propagation.
                let inner_id = self.expr(*inner);
                self.immediate(Operand::Local(inner_id), ty, span)
            }
        }
    }

    /// Deduplicate (first occurrence keeps order) and resolve to locals,
    /// carrying each capture's type (the pending queue unpacks by NAME, so
    /// the type must come from this scope, not the use site).
    fn resolve_captures(&self, names: Vec<String>) -> Vec<(String, LocalId, Type)> {
        let mut out: Vec<(String, LocalId, Type)> = Vec::new();
        for n in names {
            if out.iter().any(|(o, _, _)| *o == n) {
                continue;
            }
            if let Some(id) = self.resolve(&n) {
                let ty = self
                    .captured_types
                    .get(&n)
                    .cloned()
                    .unwrap_or_else(|| self.local_ty(id));
                out.push((n, id, ty));
            }
        }
        out
    }

    fn immediate(&mut self, value: Operand, ty: Type, span: Span) -> LocalId {
        let dest = self.new_local("%t", ty, true, span);
        self.emit(Instr::Copy { dest, value, span });
        dest
    }

    fn call_expr(
        &mut self,
        callee: String,
        callee_span: Span,
        args: Vec<lagom_hir::HirExpr>,
        ty: Type,
        span: Span,
    ) -> LocalId {
        match callee.as_str() {
            "say" => {
                // `say` produces no value; a clean program never reads one.
                let a = args.into_iter().next().expect("say arity checked by sema");
                let v = self.expr(a);
                self.emit(Instr::Say { value: Operand::Local(v), span });
                self.immediate(Operand::Text(String::new()), Type::Text, span)
            }
            "ask" => {
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("ask arity checked by sema");
                let q = self.op(a);
                self.emit(Instr::Ask { dest, question: q, span });
                dest
            }
            "number" | "decimal" | "text" => {
                let conv = match callee.as_str() {
                    "number" => Conv::ToNumber,
                    "decimal" => Conv::ToDecimal,
                    _ => Conv::ToText,
                };
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("conversion arity checked");
                let v = self.op(a);
                self.emit(Instr::Convert { dest, conv, value: v, span });
                dest
            }
            "random" => {
                let dest = self.new_local("%t", ty, true, span);
                let mut it = args.into_iter();
                let lo = self.op(it.next().expect("random arity checked"));
                let hi = self.op(it.next().expect("random arity checked"));
                self.emit(Instr::Random { dest, lo, hi, span });
                dest
            }
            "first" => {
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("first arity checked");
                let v = self.op(a);
                self.emit(Instr::FirstOf { dest, list: v, span });
                dest
            }
            "size" => {
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("size arity checked");
                let v = self.op(a);
                self.emit(Instr::SizeOf { dest, value: v, span });
                dest
            }
            "join" => {
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("join arity checked");
                let v = self.op(a);
                self.emit(Instr::Join { dest, list: v, span });
                dest
            }
            "uppercase" | "lowercase" | "trim" => {
                let op = match callee.as_str() {
                    "uppercase" => TextOp::Uppercase,
                    "lowercase" => TextOp::Lowercase,
                    _ => TextOp::Trim,
                };
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("text op arity checked");
                let v = self.op(a);
                self.emit(Instr::TextOp { dest, op, value: v, span });
                dest
            }
            "square root" | "floor" => {
                let op = if callee == "square root" { MathOp::SquareRoot } else { MathOp::Floor };
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("math op arity checked");
                let v = self.op(a);
                self.emit(Instr::MathOp { dest, op, value: v, span });
                dest
            }
            "bigger" | "smaller" => {
                // §7.6/§7.8: `bigger of a and b` — the maximum (G-27).
                let dest = self.new_local("%t", ty, true, span);
                let mut it = args.into_iter();
                let a = self.op(it.next().expect("bigger arity checked"));
                let b = self.op(it.next().expect("bigger arity checked"));
                self.emit(Instr::Binary {
                    dest,
                    op: if callee == "bigger" { BinOp::Max } else { BinOp::Min },
                    left: a.into(),
                    right: b.into(),
                    span,
                });
                dest
            }
            "json" => {
                // `json from text` — parse (can fail; §19.1).
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("json arity checked");
                let v = self.op(a);
                self.emit(Instr::JsonParse { dest, text: v, span });
                dest
            }
            "json text" => {
                // `json text from value` — format (cannot fail).
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("json text arity checked");
                let v = self.op(a);
                self.emit(Instr::JsonFormat { dest, value: v, span });
                dest
            }
            "open file" | "write file" | "append file" | "delete file" | "file exists"
            | "file size" => {
                let op = match callee.as_str() {
                    "open file" => FileOp::Read,
                    "write file" => FileOp::Write,
                    "append file" => FileOp::Append,
                    "delete file" => FileOp::Delete,
                    "file exists" => FileOp::Exists,
                    _ => FileOp::Size,
                };
                let dest = self.new_local("%t", ty, true, span);
                let mut it = args.into_iter();
                let a = self.op(it.next().expect("file arity checked"));
                let b = it.next().map(|x| self.op(x));
                self.emit(Instr::FileOp { dest, op, a, b, span });
                dest
            }
            "open listener" | "port" | "expect connection" | "open connection" | "put"
            | "take" | "close" => {
                // Sockets (M2): handle-form names below; args are the same
                // two-slot shape the file ops use.
                let op = match callee.as_str() {
                    "open listener" => NetOp::Listen,
                    "port" => NetOp::Port,
                    "expect connection" => NetOp::Accept,
                    "open connection" => NetOp::Connect,
                    "put" => NetOp::Put,
                    "take" => NetOp::Take,
                    _ => NetOp::Close,
                };
                let dest = self.new_local("%t", ty, true, span);
                let mut it = args.into_iter();
                let a = self.op(it.next().expect("net arity checked"));
                let b = it.next().map(|x| self.op(x));
                self.emit(Instr::NetOp { dest, op, a, b, span });
                dest
            }
            "map" | "keep" | "combine" => {
                // The combinators are one MIR op each (§11.2) so both
                // backends share the loop; `f` is a closure value.
                let dest = self.new_local("%t", ty, true, span);
                let mut it = args.into_iter();
                let l = self.op(it.next().expect("combinator arity checked"));
                match callee.as_str() {
                    "map" | "keep" => {
                        let fv = self.op(it.next().expect("combinator arity checked"));
                        if callee == "map" {
                            self.emit(Instr::MapList { dest, list: l, f: fv, span });
                        } else {
                            self.emit(Instr::KeepList { dest, list: l, f: fv, span });
                        }
                    }
                    _ => {
                        let s = self.op(it.next().expect("combine arity checked"));
                        let fv = self.op(it.next().expect("combine arity checked"));
                        self.emit(Instr::CombineList { dest, list: l, start: s, f: fv, span });
                    }
                }
                dest
            }
            "split" => {
                // `split text and separator` desugars to an IndexGet loop in
                // HIR? No — it is one runtime op (docs/07's student set),
                // lowered as a TextOp with the separator packed alongside.
                let dest = self.new_local("%t", ty, true, span);
                let mut it = args.into_iter();
                let a = self.op(it.next().expect("split arity checked"));
                let b = self.op(it.next().expect("split arity checked"));
                self.emit(Instr::SplitText { dest, text: a, sep: b, span });
                dest
            }
            "contains" => {
                let dest = self.new_local("%t", ty, true, span);
                let mut it = args.into_iter();
                let a = self.op(it.next().expect("contains arity checked"));
                let b = self.op(it.next().expect("contains arity checked"));
                self.emit(Instr::Binary {
                    dest,
                    op: BinOp::Contains,
                    left: a,
                    right: b,
                    span,
                });
                dest
            }
            "sort" => {
                let dest = self.new_local("%t", ty, true, span);
                let a = args.into_iter().next().expect("sort arity checked");
                let v = self.op(a);
                self.emit(Instr::SortList { dest, list: v, span });
                dest
            }
            "call" => {
                // Apply a closure value (11.1): `call f with x`.
                let dest = self.new_local("%t", ty, true, span);
                let mut it = args.into_iter();
                let f = self.op(it.next().expect("call arity checked"));
                let cargs = it.map(|a| self.op(a)).collect();
                self.emit(Instr::CallClosure { dest, f, args: cargs, span });
                dest
            }
            _ => {
                let dest = self.new_local("%t", ty, true, span);
                let args = args.into_iter().map(|a| self.op(a)).collect();
                self.emit(Instr::Call { dest, callee, callee_span, args, span });
                dest
            }
        }
    }

    // ----- statements -----

    fn stmt(&mut self, s: lagom_hir::HirStmt) {
        let span = s.span;
        // Capture analysis walks the statement's kind; taking ownership and
        // reconstructing keeps the match arms free of a borrow of `s`.
        match s.kind {
            lagom_hir::HirStmtKind::Bind { mutable, name, name_span, value } => {
                let v = self.expr(value);
                let ty = self.local_ty(v);
                let id = self.new_local(&name, ty.clone(), mutable, name_span);
                self.emit(Instr::Copy { dest: id, value: Operand::Local(v), span });
                // 14.3's shared-queue rule rides the type: a make-site whose
                // value is a channel constructs a NEW channel here (a clean
                // program never does this — the fresh channel is unreachable
                // through the name), but a task-body make of the same name
                // shadows with its own channel instead of aliasing the
                // capture, so a capture write can never leak into a later
                // `make` of the same name.
                if !matches!(ty, Type::Channel(_)) {
                    self.captured_types.insert(name.clone(), ty.clone());
                }
                self.declare(&name, id);
            }
            lagom_hir::HirStmtKind::Assign { target, value } => {
                let v = self.expr(value);
                self.store_place(&target, Operand::Local(v), span);
            }
            lagom_hir::HirStmtKind::AssignOp { target, increase, value } => {
                // Read-modify-write: the one mutation form. `increase`/
                // `decrease` stay distinct at HIR for LOM/overflow checks;
                // MIR expands to load/op/store.
                let rhs = self.expr(value);
                let op = if increase { BinOp::Add } else { BinOp::Sub };
                self.read_modify_write(&target, rhs, op, span);
            }
            lagom_hir::HirStmtKind::If { branches, otherwise } => {
                self.lower_if(branches, otherwise)
            }
            lagom_hir::HirStmtKind::RepeatCount { times, times_span: _, binding, body } => {
                self.lower_count_loop(times, binding, body, span)
            }
            lagom_hir::HirStmtKind::RepeatWhile { cond, body } => {
                self.lower_while_loop(cond, body)
            }
            lagom_hir::HirStmtKind::RepeatForEach { item, index, iter, body, poll_elem } => {
                match poll_elem {
                    // 11.3 protocol iteration: call `next` on the iterator
                    // each round (vtable dispatch already in MIR), Some →
                    // bind, None (Nothing) → done.
                    Some(elem_ty) => {
                        self.lower_for_each_generic(item, index, iter, body, elem_ty, span)
                    }
                    // List iteration: the M0 index desugaring.
                    None => self.lower_for_each(item, index, iter, body, span),
                }
            }
            lagom_hir::HirStmtKind::Stop => {
                let (join, _) = *self
                    .loop_targets
                    .last()
                    .expect("`stop` outside a loop is rejected by sema");
                self.terminate(Term::Break { target: join });
                self.chain("after stop");
            }
            lagom_hir::HirStmtKind::Next => {
                let (_, cond) = *self
                    .loop_targets
                    .last()
                    .expect("`next` outside a loop is rejected by sema");
                self.terminate(Term::Continue { target: cond });
                self.chain("after next");
            }
            lagom_hir::HirStmtKind::Return { value } => {
                let v = self.expr(value);
                self.terminate(Term::Return { value: Operand::Local(v) });
                self.chain("after gives back");
            }
            lagom_hir::HirStmtKind::Fail { message } => {
                let m = self.expr(message);
                self.terminate(Term::Fail {
                    message: Operand::Local(m),
                    catch: self.catches.last().copied(),
                    span,
                });
                self.chain("after fail");
            }
            lagom_hir::HirStmtKind::Attempt { inner, tail } => {
                self.lower_attempt(inner, tail, span)
            }
            lagom_hir::HirStmtKind::Check { expr, cmp } => {
                // Property checks carry their sampled bindings so a failure
                // names the counterexample, not just the comparison.
                let context_exprs = self.property_bindings.clone();
                let context: Vec<(String, Operand)> = context_exprs
                    .into_iter()
                    .map(|(name, e)| (name, self.op(e)))
                    .collect();
                // G-4: when the checked expression is a comparison, evaluate
                // its two sides once and reuse the operands for both the
                // boolean value and the failure report.
                let (value, cmp_mir) = match cmp {
                    Some((op, l, r)) => {
                        let op = lower_binop(op);
                        let lv = self.expr(*l);
                        let rv = self.expr(*r);
                        let dest = self.new_local("%cond", Type::Boolean, true, span);
                        self.emit(Instr::Binary {
                            dest,
                            op,
                            left: Operand::Local(lv),
                            right: Operand::Local(rv),
                            span,
                        });
                        (
                            dest,
                            Some((op, Operand::Local(lv), Operand::Local(rv))),
                        )
                    }
                    None => (self.expr(expr), None),
                };
                self.emit(Instr::Check {
                    value: Operand::Local(value),
                    cmp: cmp_mir,
                    context,
                    span,
                });
            }
            lagom_hir::HirStmtKind::PropertyContext { bindings, body } => {
                let saved = std::mem::replace(&mut self.property_bindings, bindings);
                for s in body {
                    self.stmt(s);
                }
                self.property_bindings = saved;
            }
            lagom_hir::HirStmtKind::Effect(e) => self.effect(e, span),
            lagom_hir::HirStmtKind::Match { scrutinee, arms, otherwise } => {
                self.lower_match(scrutinee, arms, otherwise, span)
            }
            // 14.2 structured tasks: the body rides as a zero-param lambda —
            // enqueue the synthetic function exactly like the Lambda expr
            // path, then emit the spawn. The closure value is not kept: a
            // task returns nothing (v0.1 resolution).
            lagom_hir::HirStmtKind::StartTask { task, keep_going } => {
                let flocal = self.expr(task);
                self.emit(Instr::SpawnTask {
                    f: Operand::Local(flocal),
                    keep_going,
                    span,
                });
                self.saw_spawn = true;
            }
            // 14.2: the explicit join. Tasks spawned before it run to
            // completion here (spawn order); supervision fires after.
            lagom_hir::HirStmtKind::WaitAllTasks => {
                self.emit(Instr::DrainTasks { span });
                self.saw_spawn = false;
            }
            // 18.1: the `unsafe` region is transparent at runtime — its body
            // is the enclosing body. The accountability check lives in sema.
            lagom_hir::HirStmtKind::Unsafe { body } => {
                for s in body {
                    self.stmt(s);
                }
            }
            // 9.6: the ownership tier is transparent at runtime — tiers
            // change annotations and cost, never results (9.1).
            lagom_hir::HirStmtKind::Within { body } => {
                for s in body {
                    self.stmt(s);
                }
            }
            // 14.3 channels: send is a statement (queues a copy); receive in
            // statement position discards the value.
            lagom_hir::HirStmtKind::SendToChannel { value, channel } => {
                let (v, c) = self.expr2(*value, *channel);
                self.emit(Instr::SendChannel {
                    value: Operand::Local(v),
                    channel: Operand::Local(c),
                    span,
                });
            }
        }
    }

    /// `match <scrutinee>` (7.12): a pattern-test chain. Each arm's test
    /// evaluates in the pre-match block (straight-line flow); a passing test
    /// branches to the arm body with the destructured bindings declared, and
    /// every body flows into the shared join. Exhaustiveness was proved by
    /// sema, so the join is reachable from at least one arm (or `otherwise`).
    fn lower_match(
        &mut self,
        scrutinee: lagom_hir::HirExpr,
        arms: Vec<(lagom_hir::HirPattern, Vec<lagom_hir::HirStmt>)>,
        otherwise: Option<Vec<lagom_hir::HirStmt>>,
        span: Span,
    ) {
        let scrut = self.expr(scrutinee);
        let scrut_op = Operand::Local(scrut);
        let join = self.reserve_block("match join");
        let n_arms = arms.len();
        for (i, (pat, body)) in arms.into_iter().enumerate() {
            // The next arm's test block (or the otherwise/join fallthrough).
            let next = if i + 1 < n_arms {
                self.reserve_block(&format!("match test {}", i + 1))
            } else if otherwise.is_some() {
                self.reserve_block("match otherwise")
            } else {
                join
            };
            // Emit this arm's test into the CURRENT block; `lower_pattern_test`
            // returns the local holding the boolean and leaves active flow in
            // the current block.
            let cond = self.lower_pattern_test(&pat, &scrut_op, span);
            let body_b = self.reserve_block(&format!("match arm {i} body"));
            self.terminate(Term::Branch {
                cond: Operand::Local(cond),
                then: body_b,
                otherwise: next,
            });
            self.set_active(body_b);
            // Bind the pattern's destructured fields, then run the body in a
            // fresh scope (the bindings end at the arm boundary).
            self.scopes.push(std::collections::HashMap::new());
            self.declare_pattern(&pat, &scrut_op, span);
            for s in body {
                self.stmt(s);
            }
            self.scopes.pop();
            self.end_with_goto(join);
            self.set_active(next);
        }
        if let Some(else_body) = otherwise {
            for s in else_body {
                self.stmt(s);
            }
            self.end_with_goto(join);
        }
        // Without an `otherwise` the last arm's fallthrough block IS the join
        // (`next == join` — no otherwise block was reserved); a `join → join`
        // goto here would be an infinite loop.
        self.set_active(join);
    }

    /// Evaluate one pattern as a boolean test against `value`. Destructuring
    /// is NOT done here (see `declare_pattern`) — the test only decides.
    /// `nothing` and `something with value` are option tests (8.5): the
    /// sentinel `Nothing` is the runtime tag; `something` is *not* the
    /// sentinel.
    fn lower_pattern_test(
        &mut self,
        pat: &lagom_hir::HirPattern,
        value: &Operand,
        span: Span,
    ) -> LocalId {
        match pat {
            lagom_hir::HirPattern::Literal { value: lit, .. } => {
                let lit_op = match lit {
                    lagom_hir::HirPatternLiteral::Int(v) => Operand::Int(*v),
                    lagom_hir::HirPatternLiteral::Float(v) => Operand::Float(*v),
                    lagom_hir::HirPatternLiteral::Text(v) => Operand::Text(v.clone()),
                    lagom_hir::HirPatternLiteral::Bool(v) => Operand::Bool(*v),
                    lagom_hir::HirPatternLiteral::Nothing => Operand::Nothing,
                };
                let dest = self.new_local("%t", Type::Boolean, true, span);
                self.emit(Instr::Binary {
                    dest,
                    op: BinOp::Equal,
                    left: value.clone(),
                    right: lit_op,
                    span,
                });
                dest
            }
            lagom_hir::HirPattern::Variant { variant, .. } => {
                // A variant test: the value's tag equals the variant name
                // (a variant value is a struct value named by its variant).
                let tag = self.new_local("%tag", Type::Text, true, span);
                self.emit(Instr::VariantTag { dest: tag, value: value.clone(), span });
                let dest = self.new_local("%t", Type::Boolean, true, span);
                self.emit(Instr::Binary {
                    dest,
                    op: BinOp::Equal,
                    left: Operand::Local(tag),
                    right: Operand::Text(variant.clone()),
                    span,
                });
                dest
            }
            lagom_hir::HirPattern::Something { .. } => {
                // `when something with value …`: an option that is not the
                // `nothing` sentinel.
                let tag = self.new_local("%tag", Type::Text, true, span);
                self.emit(Instr::VariantTag { dest: tag, value: value.clone(), span });
                let dest = self.new_local("%t", Type::Boolean, true, span);
                self.emit(Instr::Binary {
                    dest,
                    op: BinOp::Equal,
                    left: Operand::Local(tag),
                    right: Operand::Text("something".to_string()),
                    span,
                });
                dest
            }
            lagom_hir::HirPattern::Pair { .. } => {
                // A pair pattern matches every pair (sema treats it as the
                // pair type's exhaustive arm).
                let one = self.new_local("%t", Type::Boolean, true, span);
                self.emit(Instr::Copy { dest: one, value: Operand::Bool(true), span });
                one
            }
            lagom_hir::HirPattern::Binding { .. } | lagom_hir::HirPattern::Wildcard => {
                let one = self.new_local("%t", Type::Boolean, true, span);
                self.emit(Instr::Copy { dest: one, value: Operand::Bool(true), span });
                one
            }
        }
    }

    /// Bind a matched pattern's destructured fields in the current scope.
    /// Must mirror `lower_pattern_test`'s shape decision for truthiness.
    fn declare_pattern(&mut self, pat: &lagom_hir::HirPattern, value: &Operand, span: Span) {
        match pat {
            lagom_hir::HirPattern::Literal { .. } | lagom_hir::HirPattern::Wildcard => {}
            lagom_hir::HirPattern::Binding { name, span: nspan } => {
                let ty = match value {
                    Operand::Local(id) => self.local_ty(*id),
                    _ => Type::Error,
                };
                let id = self.new_local(name, ty, false, *nspan);
                self.emit(Instr::Copy { dest: id, value: value.clone(), span });
                self.declare(name, id);
            }
            lagom_hir::HirPattern::Variant { fields, .. } => {
                // `when a circle with radius r`: each field reads off the
                // variant value (a variant value is a struct value named by
                // the variant, so FieldGet works).
                for (fname, fpat) in fields {
                    let flocal = self.new_local("%t", Type::Error, true, span);
                    self.emit(Instr::FieldGet {
                        dest: flocal,
                        base: value.clone(),
                        field: fname.clone(),
                        field_span: span,
                        span,
                    });
                    self.declare_pattern(fpat, &Operand::Local(flocal), span);
                }
            }
            lagom_hir::HirPattern::Something { inner, .. } => {
                // `something with value <p>`: the bound value IS the
                // scrutinee (D-34 — an option's payload is the value itself,
                // the sentinel only marks absence).
                self.declare_pattern(inner, value, span);
            }
            lagom_hir::HirPattern::Pair { first, second, .. } => {
                let f = self.new_local("%t", Type::Error, true, span);
                self.emit(Instr::PairGet { dest: f, pair: value.clone(), second: false, span });
                self.declare_pattern(first, &Operand::Local(f), span);
                let s = self.new_local("%t", Type::Error, true, span);
                self.emit(Instr::PairGet { dest: s, pair: value.clone(), second: true, span });
                self.declare_pattern(second, &Operand::Local(s), span);
            }
        }
    }

    fn effect(&mut self, e: lagom_hir::HirExpr, span: Span) {
        match e.kind {
            lagom_hir::HirExprKind::Call { callee, args, .. } if callee == "say" => {
                let a = args.into_iter().next().expect("say arity checked by sema");
                let v = self.expr(a);
                self.emit(Instr::Say { value: Operand::Local(v), span });
            }
            // 14.3: `send <v> to <ch>` in statement position — queue and
            // continue (the HIR rewrites the call into this op; the generic
            // Call arm below would emit a user call for a builtin and the
            // send would silently no-op).
            lagom_hir::HirExprKind::SendToChannel { value, channel } => {
                let vp = self.op(*value);
                let cp = self.op(*channel);
                self.emit(Instr::SendChannel { value: vp, channel: cp, span });
            }
            lagom_hir::HirExprKind::Call { callee: _, callee_span: _, args: _ } => {
                // A call for effect — `close c`, `put t at c`, `expect
                // connection from l` run bare in statement position, and
                // method calls ran here before them. Route through expr():
                // its builtin dispatch owns the op lowering (NetOp, FileOp,
                // Convert, …), and user calls lower through the same
                // Instr::Call the generic arm used (the value simply goes
                // into an unused temp instead of %ignored).
                let _ = self.expr(e);
            }
            _ => {
                self.expr(e);
            }
        }
    }

    // ----- control flow -----

    /// `if`-chains: the condition evaluates in the block that precedes the
    /// branch (straight-line flow), each body falls into the shared join.
    fn lower_if(
        &mut self,
        branches: Vec<(lagom_hir::HirExpr, Vec<lagom_hir::HirStmt>, Span)>,
        otherwise: Option<Vec<lagom_hir::HirStmt>>,
    ) {
        let join = self.reserve_block("if join");
        for (i, (cond, body, _bspan)) in branches.into_iter().enumerate() {
            // Active block: the pre-if block (first branch) or the previous
            // branch's fallthrough test block. Evaluate the condition here,
            // then branch.
            let c = self.expr(cond);
            let then_b = self.reserve_block(&format!("if body {i}"));
            let next_test = self.reserve_block(&format!("if test {}", i + 1));
            self.terminate(Term::Branch {
                cond: Operand::Local(c),
                then: then_b,
                otherwise: next_test,
            });
            // Fill the body.
            self.set_active(then_b);
            for s in body {
                self.stmt(s);
            }
            self.end_with_goto(join);
            // Continue the test chain.
            self.set_active(next_test);
        }
        // Otherwise path: the last test block falls through here.
        if let Some(else_body) = otherwise {
            for s in else_body {
                self.stmt(s);
            }
        }
        self.end_with_goto(join);
        self.set_active(join);
    }

    fn lower_count_loop(
        &mut self,
        times: i64,
        binding: Option<(String, Span)>,
        body: Vec<lagom_hir::HirStmt>,
        span: Span,
    ) {
        // init (active) → test → body → increment → test … ; join after.
        let times_local = self.new_local("%times", Type::Number, true, span);
        self.emit(Instr::Copy { dest: times_local, value: Operand::Int(times), span });
        let counter = self.new_local("%i", Type::Number, true, span);
        self.emit(Instr::Copy { dest: counter, value: Operand::Int(0), span });

        let test = self.reserve_block("loop test");
        let incr = self.reserve_block("loop increment");
        let join = self.reserve_block("loop join");
        self.terminate(Term::Goto(test));

        self.set_active(test);
        let cond = self.new_local("%cond", Type::Boolean, true, span);
        let i_copy = self.new_local("%i_copy", Type::Number, true, span);
        self.emit(Instr::Copy { dest: i_copy, value: Operand::Local(counter), span });
        self.emit(Instr::Binary {
            dest: cond,
            op: BinOp::Less,
            left: Operand::Local(i_copy),
            right: Operand::Local(times_local),
            span,
        });
        let body_b = self.reserve_block("loop body");
        self.terminate(Term::Branch { cond: Operand::Local(cond), then: body_b, otherwise: join });

        self.set_active(body_b);
        if let Some((name, name_span)) = binding {
            let id = self.new_local(&name, Type::Number, false, name_span);
            self.emit(Instr::Copy { dest: id, value: Operand::Local(counter), span });
            self.declare(&name, id);
        }
        self.scopes.push(std::collections::HashMap::new());
        self.loop_targets.push((join, incr));
        for s in body {
            self.stmt(s);
        }
        self.loop_targets.pop();
        self.scopes.pop();
        self.end_with_goto(incr);

        // Increment: counter = counter + 1, then back to the test.
        self.set_active(incr);
        let one = self.new_local("%one", Type::Number, true, span);
        self.emit(Instr::Copy { dest: one, value: Operand::Int(1), span });
        let next_i = self.new_local("%next_i", Type::Number, true, span);
        self.emit(Instr::Binary {
            dest: next_i,
            op: BinOp::Add,
            left: Operand::Local(counter),
            right: Operand::Local(one),
            span,
        });
        self.emit(Instr::Copy { dest: counter, value: Operand::Local(next_i), span });
        self.terminate(Term::Goto(test));

        self.set_active(join);
    }

    fn lower_while_loop(&mut self, cond: lagom_hir::HirExpr, body: Vec<lagom_hir::HirStmt>) {
        let test = self.reserve_block("while test");
        let join = self.reserve_block("while join");
        self.terminate(Term::Goto(test));

        self.set_active(test);
        let c = self.expr(cond);
        let body_b = self.reserve_block("while body");
        self.terminate(Term::Branch { cond: Operand::Local(c), then: body_b, otherwise: join });

        self.set_active(body_b);
        self.scopes.push(std::collections::HashMap::new());
        self.loop_targets.push((join, test));
        for s in body {
            self.stmt(s);
        }
        self.loop_targets.pop();
        self.scopes.pop();
        self.end_with_goto(test);

        self.set_active(join);
    }

    fn lower_for_each(
        &mut self,
        item: (String, Span),
        index: Option<(String, Span)>,
        iter: lagom_hir::HirExpr,
        body: Vec<lagom_hir::HirStmt>,
        span: Span,
    ) {
        // M0 desugars `repeat for each x in list` to index iteration over
        // `size of list` — one loop form reaches the backend.
        let list = self.expr(iter);
        let list_ty = self.local_ty(list);
        let is_map = matches!(list_ty, Type::Map(..));
        let size_local = self.new_local("%size", Type::Number, true, span);
        self.emit(Instr::SizeOf { dest: size_local, value: Operand::Local(list), span });
        let counter = self.new_local("%i", Type::Number, true, span);
        self.emit(Instr::Copy { dest: counter, value: Operand::Int(0), span });

        let test = self.reserve_block("for each test");
        let incr = self.reserve_block("for each increment");
        let join = self.reserve_block("for each join");
        self.terminate(Term::Goto(test));

        self.set_active(test);
        let cond = self.new_local("%cond", Type::Boolean, true, span);
        let i_copy = self.new_local("%i_copy", Type::Number, true, span);
        self.emit(Instr::Copy { dest: i_copy, value: Operand::Local(counter), span });
        self.emit(Instr::Binary {
            dest: cond,
            op: BinOp::Less,
            left: Operand::Local(i_copy),
            right: Operand::Local(size_local),
            span,
        });
        let body_b = self.reserve_block("for each body");
        self.terminate(Term::Branch { cond: Operand::Local(cond), then: body_b, otherwise: join });

        self.set_active(body_b);
        let elem = self.new_local("%elem", element_of(&list_ty), true, span);
        if is_map {
            // Maps iterate by insertion position, yielding a `(key, value)`
            // pair; numeric `IndexGet` would look up the counter as a key.
            self.emit(Instr::MapEntryAt {
                dest: elem,
                map: Operand::Local(list),
                index: Operand::Local(counter),
                span,
            });
        } else {
            self.emit(Instr::IndexGet {
                dest: elem,
                base: Operand::Local(list),
                index: Operand::Local(counter),
                span,
            });
        }
        let (item_name, item_span) = item;
        let item_local = self.new_local(&item_name, element_of(&list_ty), false, item_span);
        self.emit(Instr::Copy { dest: item_local, value: Operand::Local(elem), span });
        self.declare(&item_name, item_local);
        if let Some((iname, ispan)) = index {
            let il = self.new_local(&iname, Type::Number, false, ispan);
            self.emit(Instr::Copy { dest: il, value: Operand::Local(counter), span });
            self.declare(&iname, il);
        }
        self.scopes.push(std::collections::HashMap::new());
        self.loop_targets.push((join, incr));
        for s in body {
            self.stmt(s);
        }
        self.loop_targets.pop();
        self.scopes.pop();
        self.end_with_goto(incr);

        // Increment: counter = counter + 1, then back to the test.
        self.set_active(incr);
        let one = self.new_local("%one", Type::Number, true, span);
        self.emit(Instr::Copy { dest: one, value: Operand::Int(1), span });
        let next_i = self.new_local("%next_i", Type::Number, true, span);
        self.emit(Instr::Binary {
            dest: next_i,
            op: BinOp::Add,
            left: Operand::Local(counter),
            right: Operand::Local(one),
            span,
        });
        self.emit(Instr::Copy { dest: counter, value: Operand::Local(next_i), span });
        self.terminate(Term::Goto(test));

        self.set_active(join);
    }

    // 11.3 protocol iteration — lowering for `does iterable` classes:
    //
    //   loop:
    //     poll = iface iterable give next (it)  ← vtable dispatch (12.3)
    //     if poll = nothing → done
    //     bind item = poll; body; counter++
    //     goto loop
    //
    // The `iface …` callee rides the interp's vtable dispatch (and codegen's
    // shared registry path), so the receiver's own `give next` runs even when
    // its concrete class is only a narrowed alias away. The explicit counter
    // keeps `next round` (which jumps to `increment`) from repeating an index.
    fn lower_for_each_generic(
        &mut self,
        item: (String, Span),
        index: Option<(String, Span)>,
        iter: lagom_hir::HirExpr,
        body: Vec<lagom_hir::HirStmt>,
        elem_ty: Type,
        span: Span,
    ) {
        // 11.3: `poll` yields the next element or `nothing` at the end —
        // S-13's `first of` convention, which both backends compare through
        // their shared `values_equal`.
        let it = self.expr(iter);
        let counter = self.new_local("%i", Type::Number, true, span);
        self.emit(Instr::Copy { dest: counter, value: Operand::Int(0), span });

        let loop_head = self.reserve_block("for each poll");
        let body_b = self.reserve_block("for each body");
        let incr = self.reserve_block("for each increment");
        let done = self.reserve_block("for each done");
        self.terminate(Term::Goto(loop_head));

        self.set_active(loop_head);
        let poll = self.new_local("%poll", elem_ty.clone(), true, span);
        self.emit(Instr::Call {
            dest: poll,
            callee: "iface iterable give next".to_string(),
            callee_span: span,
            args: vec![Operand::Local(it)],
            span,
        });
        let exhausted = self.new_local("%exhausted", Type::Boolean, true, span);
        self.emit(Instr::Binary {
            dest: exhausted,
            op: BinOp::Equal,
            left: Operand::Local(poll),
            right: Operand::Nothing,
            span,
        });
        self.terminate(Term::Branch {
            cond: Operand::Local(exhausted),
            then: done,
            otherwise: body_b,
        });

        self.set_active(body_b);
        let (item_name, item_span) = item;
        let item_local = self.new_local(&item_name, elem_ty.clone(), false, item_span);
        self.emit(Instr::Copy { dest: item_local, value: Operand::Local(poll), span });
        self.declare(&item_name, item_local);
        if let Some((iname, ispan)) = index {
            let il = self.new_local(&iname, Type::Number, false, ispan);
            self.emit(Instr::Copy { dest: il, value: Operand::Local(counter), span });
            self.declare(&iname, il);
        }
        self.scopes.push(std::collections::HashMap::new());
        self.loop_targets.push((done, incr));
        for s in body {
            self.stmt(s);
        }
        self.loop_targets.pop();
        self.scopes.pop();
        self.end_with_goto(incr);

        // Increment: counter = counter + 1, then back to the poll.
        self.set_active(incr);
        let one = self.new_local("%one", Type::Number, true, span);
        self.emit(Instr::Copy { dest: one, value: Operand::Int(1), span });
        let next_i = self.new_local("%next_i", Type::Number, true, span);
        self.emit(Instr::Binary {
            dest: next_i,
            op: BinOp::Add,
            left: Operand::Local(counter),
            right: Operand::Local(one),
            span,
        });
        self.emit(Instr::Copy { dest: counter, value: Operand::Local(next_i), span });
        self.terminate(Term::Goto(loop_head));

        self.set_active(done);
    }

    // ----- attempts (13.1) -----

    fn lower_attempt(
        &mut self,
        inner: lagom_hir::HirExpr,
        tail: Option<lagom_hir::HirAttemptTail>,
        span: Span,
    ) {
        match tail {
            None => self.attempt_bare(inner, span),
            Some(lagom_hir::HirAttemptTail::Propagate) => self.attempt_propagate(inner, span),
            Some(lagom_hir::HirAttemptTail::IfItFails { then_block, otherwise }) => {
                self.attempt_if_it_fails(inner, then_block, otherwise, span)
            }
            Some(lagom_hir::HirAttemptTail::As { name, name_span, block, otherwise }) => {
                self.attempt_as(inner, name, name_span, block, otherwise, span)
            }
        }
    }

    /// Shared try/pad setup: reserves the join and catch blocks, evaluates
    /// `inner` in the **current** (pre-attempt) block — it may `Fail` to the
    /// pad, exactly the propagation 13.1 describes — then terminates the
    /// pre-block with `Goto(cont)` for the success path. Leaves the pad
    /// active with `problem` registered in `catch_pads` (not in scopes — the
    /// tail decides that). Returns `(join, pad, result, problem)`.
    fn attempt_try(
        &mut self,
        inner: lagom_hir::HirExpr,
        span: Span,
    ) -> (BlockId, BlockId, LocalId, LocalId) {
        let pad = self.reserve_block("attempt catch");
        self.catches.push(pad);
        // The inner expression evaluates in its OWN block with `pad_on_fail`
        // set: instruction-level failures (a failing `Call`/`Convert`) land
        // exactly on this attempt's pad — not on any attempt surrounding the
        // whole statement.
        let try_b = self.reserve_block("attempt try");
        self.blocks[try_b.0].pad_on_fail = Some(pad);
        // The pre-attempt block flows into the try block — the attempt's
        // inner evaluation is its own block so instruction-level failures
        // route exactly to this pad (and `finish` cannot mistake the
        // pre-attempt block for a fallen-off end).
        self.terminate(Term::Goto(try_b));
        self.set_active(try_b);
        let result = self.expr(inner);
        // Success continues in its own block — distinct from the failure
        // branch, so the pad's body can fall through without running the
        // success body.
        let succ = self.reserve_block("attempt success");
        self.terminate(Term::Goto(succ));
        // The pad: the runtime writes the caught message into `problem`.
        self.set_active(pad);
        let problem = self.new_local("problem", Type::Text, false, span);
        self.catch_pads.push((pad, problem));
        self.catches.pop();
        (succ, pad, result, problem)
    }

    /// `attempt <expr>` — the bare statement form: failures inside the
    /// attempt are handled here (the pad catches them), but the pad itself
    /// re-fails outward — a bare attempt handles the boundary, not the
    /// problem (13.1: a bare attempt propagates; sema required `can fail`).
    fn attempt_bare(&mut self, inner: lagom_hir::HirExpr, span: Span) {
        let (cont, _pad, _result, problem) = self.attempt_try(inner, span);
        // The pad is still active (attempt_try leaves it so). A caught
        // failure re-fails outward toward the *outer* pad, or leaves the
        // function (`catch: None`) when there is none — 13.1's propagation.
        self.terminate(Term::Fail {
            message: Operand::Local(problem),
            catch: self.catches.last().copied(),
            span,
        });
        self.set_active(cont);
    }

    /// `attempt <expr> and pass the problem on` — re-fail from the pad toward
    /// the *outer* pad (or out of the function; sema required `can fail`).
    /// G-26: the readable `?` forwards the success value — the statements
    /// after the propagate read it as `result` (13.1's attempt-flowing
    /// reading; propagation short-circuits so `result` only exists on the
    /// success path). `result` is declared in the enclosing scope, so the
    /// statement list's remaining statements lower naturally on this path.
    fn attempt_propagate(&mut self, inner: lagom_hir::HirExpr, span: Span) {
        let (cont, pad, result, problem) = self.attempt_try(inner, span);
        // Failure path: re-fail outward.
        self.set_active(pad);
        // `catches` was popped inside `attempt_try`, so `.last()` is the
        // *outer* pad; none means the failure leaves this function.
        self.terminate(Term::Fail {
            message: Operand::Local(problem),
            catch: self.catches.last().copied(),
            span,
        });
        // Success path: bind `result` in the enclosing scope; the rest of the
        // statement list continues here (the ordinary continuation).
        self.set_active(cont);
        self.declare("result", result);
    }

    /// `attempt <expr> if it fails then … otherwise …` — `problem` bound in
    /// the failure branch, `result` in the success branch (13.1).
    fn attempt_if_it_fails(
        &mut self,
        inner: lagom_hir::HirExpr,
        then_block: Vec<lagom_hir::HirStmt>,
        otherwise: Option<Vec<lagom_hir::HirStmt>>,
        span: Span,
    ) {
        let (succ, pad, result, problem) = self.attempt_try(inner, span);
        let join = self.reserve_block("attempt join");
        // Failure branch (from the pad).
        self.set_active(pad);
        self.scopes.push(std::collections::HashMap::new());
        self.declare("problem", problem);
        for s in then_block {
            self.stmt(s);
        }
        self.scopes.pop();
        self.end_with_goto(join);
        // Success branch (its own block, where `result` is bound).
        self.set_active(succ);
        self.scopes.push(std::collections::HashMap::new());
        self.declare("result", result);
        for s in otherwise.into_iter().flatten() {
            self.stmt(s);
        }
        self.scopes.pop();
        self.end_with_goto(join);
        self.set_active(join);
    }

    /// `attempt <expr> as <name> … otherwise …` — the error bound under the
    /// chosen name (13.1).
    fn attempt_as(
        &mut self,
        inner: lagom_hir::HirExpr,
        name: String,
        name_span: Span,
        block: Vec<lagom_hir::HirStmt>,
        otherwise: Option<Vec<lagom_hir::HirStmt>>,
        span: Span,
    ) {
        let (succ, pad, result, problem) = self.attempt_try(inner, span);
        let join = self.reserve_block("attempt join");
        self.set_active(pad);
        let as_local = self.new_local(&name, Type::Text, false, name_span);
        self.emit(Instr::Copy { dest: as_local, value: Operand::Local(problem), span });
        self.scopes.push(std::collections::HashMap::new());
        self.declare(&name, as_local);
        for s in block {
            self.stmt(s);
        }
        self.scopes.pop();
        self.end_with_goto(join);
        self.set_active(succ);
        self.scopes.push(std::collections::HashMap::new());
        self.declare("result", result);
        for s in otherwise.into_iter().flatten() {
            self.stmt(s);
        }
        self.scopes.pop();
        self.end_with_goto(join);
        self.set_active(join);
    }

    // ----- places -----

    fn store_place(&mut self, target: &lagom_hir::HirPlace, value: Operand, span: Span) {
        let base = self
            .resolve(&target.base)
            .unwrap_or_else(|| self.new_local(&target.base, Type::Error, true, target.base_span));
        if target.path.is_empty() {
            // A plain variable: the place *is* the binding's local.
            self.emit(Instr::Copy { dest: base, value, span });
            return;
        }
        let mut cur_base = Operand::Local(base);
        let n = target.path.len();
        for (i, access) in target.path.iter().enumerate() {
            let last = i + 1 == n;
            match access {
                lagom_hir::HirAccess::Field(field, fspan) => {
                    if last {
                        self.emit(Instr::FieldSet {
                            base: cur_base.clone(),
                            field: field.clone(),
                            value: value.clone(),
                            span,
                        });
                    } else {
                        let tmp = self.new_local("%fp", Type::Error, true, span);
                        self.emit(Instr::FieldGet {
                            dest: tmp,
                            base: cur_base.clone(),
                            field: field.clone(),
                            field_span: *fspan,
                            span,
                        });
                        cur_base = Operand::Local(tmp);
                    }
                }
                lagom_hir::HirAccess::Index(idx) => {
                    let idx_op = self.op(idx.clone());
                    if last {
                        self.emit(Instr::IndexSet {
                            base: cur_base.clone(),
                            index: idx_op,
                            value: value.clone(),
                            span,
                        });
                    } else {
                        let tmp = self.new_local("%ip", Type::Error, true, span);
                        self.emit(Instr::IndexGet {
                            dest: tmp,
                            base: cur_base.clone(),
                            index: idx_op,
                            span,
                        });
                        cur_base = Operand::Local(tmp);
                    }
                }
            }
        }
    }

    fn read_modify_write(
        &mut self,
        target: &lagom_hir::HirPlace,
        rhs: LocalId,
        op: BinOp,
        span: Span,
    ) {
        let base = self
            .resolve(&target.base)
            .unwrap_or_else(|| self.new_local(&target.base, Type::Error, true, target.base_span));
        let n = target.path.len();
        if n == 0 {
            let sum = self.new_local("%sum", Type::Error, true, span);
            self.emit(Instr::Binary {
                dest: sum,
                op,
                left: Operand::Local(base),
                right: Operand::Local(rhs),
                span,
            });
            self.emit(Instr::Copy { dest: base, value: Operand::Local(sum), span });
            return;
        }
        let mut cur_base = Operand::Local(base);
        for (i, access) in target.path.iter().enumerate() {
            let last = i + 1 == n;
            match access {
                lagom_hir::HirAccess::Field(field, fspan) => {
                    let tmp = self.new_local("%rmw", Type::Error, true, span);
                    self.emit(Instr::FieldGet {
                        dest: tmp,
                        base: cur_base.clone(),
                        field: field.clone(),
                        field_span: *fspan,
                        span,
                    });
                    if last {
                        let sum = self.new_local("%sum", Type::Error, true, span);
                        self.emit(Instr::Binary {
                            dest: sum,
                            op,
                            left: Operand::Local(tmp),
                            right: Operand::Local(rhs),
                            span,
                        });
                        self.emit(Instr::FieldSet {
                            base: cur_base.clone(),
                            field: field.clone(),
                            value: Operand::Local(sum),
                            span,
                        });
                    } else {
                        cur_base = Operand::Local(tmp);
                    }
                }
                lagom_hir::HirAccess::Index(idx) => {
                    let idx_op = self.op(idx.clone());
                    let tmp = self.new_local("%rmw", Type::Error, true, span);
                    self.emit(Instr::IndexGet {
                        dest: tmp,
                        base: cur_base.clone(),
                        index: idx_op.clone(),
                        span,
                    });
                    if last {
                        let sum = self.new_local("%sum", Type::Error, true, span);
                        self.emit(Instr::Binary {
                            dest: sum,
                            op,
                            left: Operand::Local(tmp),
                            right: Operand::Local(rhs),
                            span,
                        });
                        self.emit(Instr::IndexSet {
                            base: cur_base.clone(),
                            index: idx_op,
                            value: Operand::Local(sum),
                            span,
                        });
                    } else {
                        cur_base = Operand::Local(tmp);
                    }
                }
            }
        }
    }
}

fn element_of(ty: &Type) -> Type {
    match ty {
        Type::List(e) => (**e).clone(),
        Type::Map(k, v) => Type::Pair(k.clone(), v.clone()),
        _ => Type::Error,
    }
}

/// Collect a lambda body's free names (7.0.3's longest reading applies per
/// name run): everything the body mentions that is not a formal. The closure
/// packs these at make-site.
fn collect_free(kind: &lagom_hir::HirExprKind, bound: &[String], out: &mut Vec<String>) {
    let push = |n: &str, bound: &[String], out: &mut Vec<String>| {
        if !bound.iter().any(|b| b == n) && !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    };
    match kind {
        lagom_hir::HirExprKind::Local(n) => push(n, bound, out),
        lagom_hir::HirExprKind::Binary { left, right, .. }
        | lagom_hir::HirExprKind::Pair(left, right) => {
            collect_free(&left.kind, bound, out);
            collect_free(&right.kind, bound, out);
        }
        lagom_hir::HirExprKind::Unary { inner, .. }
        | lagom_hir::HirExprKind::Attempt(inner)
        | lagom_hir::HirExprKind::Field { base: inner, .. }
        | lagom_hir::HirExprKind::Index { base: inner, .. } => {
            collect_free(&inner.kind, bound, out);
        }
        lagom_hir::HirExprKind::Call { args, .. } => {
            for a in args {
                collect_free(&a.kind, bound, out);
            }
        }
        lagom_hir::HirExprKind::List(elems) => {
            for e in elems {
                collect_free(&e.kind, bound, out);
            }
        }
        // 14.2/14.3: a task body that sends to or receives from a channel
        // captures the channel binding — the queue is shared (a copy of the
        // channel IS the same queue).
        lagom_hir::HirExprKind::SendToChannel { value, channel } => {
            collect_free(&value.kind, bound, out);
            collect_free(&channel.kind, bound, out);
        }
        lagom_hir::HirExprKind::ReceiveFrom { channel, .. } => {
            collect_free(&channel.kind, bound, out);
        }
        // `a channel of T` names a type, not a value: nothing free.
        lagom_hir::HirExprKind::Lambda { params, body, .. } => {
            let mut inner_bound: Vec<String> = bound.to_vec();
            for (p, _, _) in params {
                inner_bound.push(p.clone());
            }
            collect_free(&body.kind, &inner_bound, out);
        }
        _ => {}
    }
}

/// The statement-level companion of [`collect_free`]: walks every nested
/// expression and body so a block-form lambda's captures are the free names
/// of its WHOLE body (14.2's `start a task` has statement-only bodies — a
/// body that only sends on a channel has no expression reads at all).
fn collect_free_stmt(kind: &lagom_hir::HirStmtKind, bound: &[String], out: &mut Vec<String>) {
    use lagom_hir::HirStmtKind as S;
    match kind {
        S::Bind { name, value, .. } => {
            collect_free(&value.kind, bound, out);
            // A `make` inside the body shadows any outer binding from the
            // statements AFTER it, but the value expression above is checked
            // before the name exists — walk the rest with the name bound.
            let mut inner = bound.to_vec();
            inner.push(name.clone());
            let _ = inner;
        }
        S::Assign { target, value } | S::AssignOp { target, value, .. } => {
            collect_free_place(target, bound, out);
            collect_free(&value.kind, bound, out);
        }
        S::PropertyContext { bindings, body } => {
            for (_, e) in bindings {
                collect_free(&e.kind, bound, out);
            }
            let mut inner = bound.to_vec();
            inner.extend(bindings.iter().map(|(n, _)| n.clone()));
            walk_stmts(body, &inner, out);
        }
        S::If { branches, otherwise } => {
            for (cond, body, _) in branches {
                collect_free(&cond.kind, bound, out);
                walk_stmts(body, bound, out);
            }
            if let Some(otherwise) = otherwise {
                walk_stmts(otherwise, bound, out);
            }
        }
        S::RepeatCount { body, .. } => walk_stmts(body, bound, out),
        // 18.1: the region is transparent — its body's free names are the
        // enclosing body's, so a lambda capturing through an `unsafe` region
        // sees them.
        S::Unsafe { body } => walk_stmts(body, bound, out),
        S::Within { body } => walk_stmts(body, bound, out),
        S::RepeatWhile { cond, body } => {
            collect_free(&cond.kind, bound, out);
            walk_stmts(body, bound, out);
        }
        S::RepeatForEach { iter, body, .. } => {
            collect_free(&iter.kind, bound, out);
            walk_stmts(body, bound, out);
        }
        S::Return { value } | S::Fail { message: value } => collect_free(&value.kind, bound, out),
        S::Attempt { inner, tail } => {
            collect_free(&inner.kind, bound, out);
            // 13.1's handlers are part of the statement: a name used ONLY in
            // `if it fails then …` / `otherwise …` is still a capture of an
            // enclosing lambda (the concurrent-server task counts its
            // requests from inside the success arm).
            match tail {
                Some(lagom_hir::HirAttemptTail::IfItFails { then_block, otherwise }) => {
                    walk_stmts(then_block, bound, out);
                    if let Some(otherwise) = otherwise {
                        walk_stmts(otherwise, bound, out);
                    }
                }
                Some(lagom_hir::HirAttemptTail::As { name, block, otherwise, .. }) => {
                    let mut inner_bound = bound.to_vec();
                    inner_bound.push(name.clone());
                    walk_stmts(block, &inner_bound, out);
                    if let Some(otherwise) = otherwise {
                        walk_stmts(otherwise, bound, out);
                    }
                }
                Some(lagom_hir::HirAttemptTail::Propagate) | None => {}
            }
        }
        S::Check { expr, cmp } => {
            collect_free(&expr.kind, bound, out);
            if let Some((_, l, r)) = cmp {
                collect_free(&l.kind, bound, out);
                collect_free(&r.kind, bound, out);
            }
        }
        S::Effect(e) => collect_free(&e.kind, bound, out),
        S::StartTask { task, .. } => collect_free(&task.kind, bound, out),
        S::SendToChannel { value, channel } => {
            collect_free(&value.kind, bound, out);
            collect_free(&channel.kind, bound, out);
        }
        S::Stop | S::Next | S::WaitAllTasks => {}
        // A `match` body: the arm pattern bindings are new names, but the
        // capture walk is conservative on the scrutinee and arm bodies — a
        // shadowed name captured here only over-captures (harmless: an
        // unused capture value is never read by the unpacked formals).
        S::Match { .. } => {}
    }
}

/// Walk every statement in a nested body, rebinding the body's own `make`s
/// and loop bindings as it goes (a shadowed name is never captured).
fn walk_stmts(stmts: &[lagom_hir::HirStmt], bound: &[String], out: &mut Vec<String>) {
    use lagom_hir::HirStmtKind as S;
    let mut bound = bound.to_vec();
    for s in stmts {
        collect_free_stmt(&s.kind, &bound, out);
        match &s.kind {
            S::Bind { name, .. } => bound.push(name.clone()),
            S::RepeatCount { binding, .. } => {
                if let Some((n, _)) = binding {
                    bound.push(n.clone());
                }
            }
            S::RepeatForEach { item, index, .. } => {
                bound.push(item.0.clone());
                if let Some((n, _)) = index {
                    bound.push(n.clone());
                }
            }
            _ => {}
        }
    }
}

/// The place side of the free walk: the base name is read (a field/index
/// write reads the base object first); accessor paths carry expressions.
fn collect_free_place(target: &lagom_hir::HirPlace, bound: &[String], out: &mut Vec<String>) {
    let push = |n: &str, out: &mut Vec<String>| {
        if !bound.iter().any(|b| b == n) && !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    };
    push(&target.base, out);
    for access in &target.path {
        if let lagom_hir::HirAccess::Index(e) = access {
            collect_free(&e.kind, bound, out);
        }
    }
}

fn lower_binop(op: lagom_hir::BinOp) -> BinOp {
    use lagom_hir::BinOp as H;
    match op {
        H::Add => BinOp::Add,
        H::Sub => BinOp::Sub,
        H::Mul => BinOp::Mul,
        H::Div => BinOp::Div,
        H::DivEvenly => BinOp::DivEvenly,
        H::Rem => BinOp::Rem,
        H::And => BinOp::And,
        H::Or => BinOp::Or,
        H::Equal => BinOp::Equal,
        H::NotEqual => BinOp::NotEqual,
        H::Greater => BinOp::Greater,
        H::Less => BinOp::Less,
        H::AtLeast => BinOp::AtLeast,
        H::AtMost => BinOp::AtMost,
    }
}

// ---------------------------------------------------------------------------
// The LOM instrumentation pass (§26.5)
// ---------------------------------------------------------------------------

/// Add the LOM probes a build mode needs. This is *the* named pass doc 08
/// owns: dev builds get function-entry snapshots, binding provenance, and
/// failure events; release builds are stripped of any probes and stay silent
/// (the release-identity invariant — a tested property, §26.5).
///
/// Returns the number of probes present for dev (0 for release).
pub fn instrument(prog: &mut MirProgram, cfg: LomConfig) -> usize {
    match cfg {
        LomConfig { dev: false } => {
            // Release: strip any probe that could have arrived (idempotent)
            // and emit nothing — "release builds are silent".
            for item in &mut prog.items {
                let f = match item {
                    MirItem::Main(f)
                | MirItem::Function(f)
                | MirItem::Test(f)
                | MirItem::Comptime(f) => f,
                };
                for b in &mut f.blocks {
                    b.instrs.retain(|i| !is_event(i));
                }
            }
            0
        }
        LomConfig { dev: true } => {
            let mut added = 0;
            for item in &mut prog.items {
                let f = match item {
                    MirItem::Main(f)
                | MirItem::Function(f)
                | MirItem::Test(f)
                | MirItem::Comptime(f) => f,
                };
                // Function entry: snapshot the parameters. The script entry
                // (`main`) is not a called function, so it stays out of the
                // profile's call counts; every other function is recorded,
                // including zero-parameter functions.
                if !f.params.is_empty() || !f.is_entry {
                    let args: Vec<(String, Operand)> = f
                        .params
                        .iter()
                        .map(|id| (f.local(*id).name.clone(), Operand::Local(*id)))
                        .collect();
                    if let Some(entry) = f.blocks.first_mut() {
                        entry
                            .instrs
                            .insert(0, Instr::EventFunctionEntry { function: f.name.clone(), args });
                        added += 1;
                    }
                }
                // Binding provenance: after every Copy into a source binding
                // (not a `%temp`), record where the value came from.
                let mut bind_probes: Vec<(usize, usize, Instr)> = Vec::new();
                for (bi, b) in f.blocks.iter().enumerate() {
                    for (ii, instr) in b.instrs.iter().enumerate() {
                        if let Instr::Copy { dest, value, .. } = instr {
                            let local = f.local(*dest);
                            if local.is_source_binding() {
                                bind_probes.push((
                                    bi,
                                    ii + 1,
                                    Instr::EventBind {
                                        name: local.name.clone(),
                                        value: value.clone(),
                                        site: local.span,
                                    },
                                ));
                            }
                        }
                    }
                }
                for (bi, ii, probe) in bind_probes.into_iter().rev() {
                    f.blocks[bi].instrs.insert(ii, probe);
                    added += 1;
                }
                // Function exits and failures: before their terminators.
                // `main` has no entry probe, so it gets no exit probe either.
                let exit_function = (!f.is_entry).then(|| f.name.clone());
                for b in &mut f.blocks {
                    if let Term::Return { value } = &b.term {
                        if let Some(function) = &exit_function {
                            b.instrs.push(Instr::EventFunctionExit {
                                function: function.clone(),
                                value: value.clone(),
                            });
                            added += 1;
                        }
                    }
                    if let Term::Fail { message, .. } = &b.term {
                        b.instrs.push(Instr::EventFail { message: message.clone() });
                        added += 1;
                    }
                }
            }
            added
        }
    }
}

pub fn is_event(i: &Instr) -> bool {
    matches!(
        i,
        Instr::EventFunctionEntry { .. }
            | Instr::EventFunctionExit { .. }
            | Instr::EventBind { .. }
            | Instr::EventFail { .. }
    )
}

// ---------------------------------------------------------------------------
// The event ring and the failure report (§26.5, doc 09's v1 shape)
// ---------------------------------------------------------------------------

/// The bounded in-memory event ring (fixed budget, oldest evicted — 26.5's
/// "no unbounded recording, ever"). The dropped count is reported, not
/// hidden: a truncated ring must not silently present itself as complete.
pub struct EventRing {
    events: Vec<LomEvent>,
    capacity: usize,
    dropped: usize,
}

impl LomEvent {
    /// A failure event with no recorded frame context, for tests and legacy
    /// callers that only exercise the message shape.
    pub fn failure(message: impl Into<String>) -> LomEvent {
        LomEvent::Failure {
            message: message.into(),
            function: "main".into(),
            stack: Vec::new(),
        }
    }
}

impl EventRing {
    pub fn new(capacity: usize) -> EventRing {
        EventRing { events: Vec::new(), capacity, dropped: 0 }
    }

    pub fn push(&mut self, event: LomEvent) {
        if self.capacity == 0 {
            self.dropped += 1;
            return;
        }
        if self.events.len() >= self.capacity {
            self.events.remove(0);
            self.dropped += 1;
        }
        self.events.push(event);
    }

    pub fn events(&self) -> &[LomEvent] {
        &self.events
    }

    /// How many events were evicted (oldest first) to stay within the budget.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

/// One recorded event. Values are pre-rendered by the runtime (it owns S-9's
/// formatting); `site` is the byte offset of the binding's source span.
#[derive(Debug, Clone, PartialEq)]
pub enum LomEvent {
    FunctionEntry { function: String, args: Vec<(String, String)> },
    /// A function returned normally; failures unwind without this event.
    FunctionExit {
        function: String,
        value: String,
    },
    Bind { name: String, value: String, site: usize },
    /// A failure and the frame that produced it. `stack` is the active
    /// called-function stack from outermost to innermost (the entry frame is
    /// not stored; the renderer adds the report root). Propagation records
    /// the caller's stack on each re-raise, so the first event of a grouped
    /// propagation keeps the failing frame's chain.
    Failure {
        message: String,
        function: String,
        stack: Vec<String>,
    },
    /// `start a task` queued its body (doc 06 §10). `owner` is the function
    /// that executed the spawn; `keep_going` is the supervision mode the
    /// spawn declared.
    TaskSpawn {
        function: String,
        owner: String,
        keep_going: bool,
    },
    /// The join reached the task and its body is about to run.
    TaskStart {
        function: String,
    },
    /// The task body returned; `failed` records a failure even when the
    /// task declared `keep going` (the event is observational).
    TaskEnd {
        function: String,
        failed: bool,
    },
    /// The region join completed, having run `count` task bodies.
    TaskJoin {
        count: usize,
    },
}

/// Render a dev-build failure report from the ring (26.5's payoff artifact;
/// doc 09 owns the final format). `src` turns offsets into line numbers
/// ("bound at line 12") and lets the report quote each binding's own line —
/// the provenance chain in source words, not just line numbers.
///
/// The report answers the 26.5 questions in order: what happened (the
/// failure), what the program was doing (the call chain and bindings), and
/// the concept the failure teaches (26.5's answer 8, via the
/// [`concept_for_message`] lesson table — a report teaches only what it
/// knows; unmatched messages get no footer). When the ring evicted events
/// the report says so — a truncated history never poses as complete.
pub fn failure_report(ring: &EventRing, function: &str, src: &str) -> String {
    let mut out = String::new();
    out.push_str("— what happened —\n");
    out.push_str(&format!("in `{function}`, a failure was not handled.\n"));
    if ring.is_empty() {
        out.push_str("(no recorded events — the failure happened before any binding was recorded.)\n");
        return out;
    }
    if ring.dropped() > 0 {
        out.push_str(&format!(
            "(the {} oldest events were dropped to stay inside the fixed event budget — this report shows the most recent {}.)\n",
            ring.dropped(),
            ring.len()
        ));
    }
    out.push_str("— what the program was doing —\n");
    let events = ring.events();
    let mut skip_until = 0;
    for (index, e) in events.iter().enumerate() {
        if index < skip_until {
            continue;
        }
        match e {
            LomEvent::FunctionEntry { function, args } => {
                out.push_str(&format!("called `{function}` with {}.\n", fmt_args(args)));
            }
            LomEvent::FunctionExit { function, value } => {
                out.push_str(&format!("`{function}` returned {value}.\n"));
            }
            LomEvent::Bind { name, value, site } => {
                let line = line_of(src, *site);
                let mut row = format!("`{name}` became {value} (line {line})");
                if let Some(source_line) = source_line_of(src, *site) {
                    row.push_str(&format!(": `{source_line}`"));
                }
                row.push('\n');
                out.push_str(&row);
            }
            LomEvent::Failure {
                message,
                function: failing_function,
                stack,
            } => {
                let mut repeated = 1;
                let initial_stack = stack;
                let mut previous_stack = stack;
                while let Some(LomEvent::Failure {
                    message: next,
                    stack: next_stack,
                    ..
                }) = events.get(index + repeated)
                {
                    if next != message
                        || !is_unwind_continuation(initial_stack, previous_stack, next_stack)
                    {
                        break;
                    }
                    repeated += 1;
                    previous_stack = next_stack;
                }
                skip_until = index + repeated;
                out.push_str(&format!("it failed with: {message}"));
                if repeated > 1 {
                    out.push_str(&format!(
                        " (the same failure propagated through {repeated} recorded events)"
                    ));
                }
                out.push('\n');
                let mut chain = if stack.is_empty() {
                    vec![failing_function.clone()]
                } else {
                    stack.clone()
                };
                if chain.first().map(String::as_str) != Some(function) {
                    chain.insert(0, function.to_string());
                }
                out.push_str(&format!("  call chain: {}\n", chain.join(" → ")));
            }
            LomEvent::TaskSpawn {
                function,
                owner,
                keep_going,
            } => {
                out.push_str(&format!(
                    "started a task `{function}` in `{owner}`{}.\n",
                    if *keep_going { " (keep going)" } else { "" }
                ));
            }
            LomEvent::TaskStart { function } => {
                out.push_str(&format!("the task `{function}` began.\n"));
            }
            LomEvent::TaskEnd { function, failed } => {
                out.push_str(&format!(
                    "the task `{function}` {}.\n",
                    if *failed { "failed" } else { "finished" }
                ));
            }
            LomEvent::TaskJoin { count } => {
                out.push_str(&format!(
                    "waited for {count} task{}.\n",
                    if *count == 1 { "" } else { "s" }
                ));
            }
        }
    }
    // 26.5's answer 8: the concept, linked from the failure's own words.
    if let Some(failure) = ring.events().iter().rev().find_map(|e| match e {
        LomEvent::Failure { message, .. } => Some(message.as_str()),
        _ => None,
    }) {
        if let Some(lesson) = concept_for_message(failure) {
            out.push_str(&format!("— the concept —\n{lesson}\n"));
        }
    }
    out
}

/// Whether `next` continues a propagation group that began at `initial`:
/// the message can be re-raised while the failing stack shrinks, and the
/// call-return boundary may record the new shallower stack twice. An equal
/// non-empty stack at the group's initial depth is a separate failure, not
/// propagation; repeated empty stacks are allowed because the entry frame
/// has no stored frame to pop.
fn is_unwind_continuation(initial: &[String], previous: &[String], next: &[String]) -> bool {
    if next.len() > previous.len() {
        return false;
    }
    if next.len() == previous.len() {
        return next.is_empty() || (next == previous && previous.len() < initial.len());
    }
    previous[..next.len()] == *next
}

/// The trimmed source line containing byte offset `off` (the report's
/// quoted provenance). `None` when the offset is outside the source.
fn source_line_of(src: &str, off: usize) -> Option<String> {
    let off = off.min(src.len());
    let start = src[..off].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = src[start..].find('\n').map(|i| start + i).unwrap_or(src.len());
    let line = src.get(start..end)?.trim();
    if line.is_empty() { None } else { Some(line.to_string()) }
}

/// The lesson matching a failure message, or `None` (an honest report
/// teaches only what it knows — never guesses a concept).
pub fn concept_for_message(message: &str) -> Option<&'static str> {
    let m = message.to_ascii_lowercase();
    if m.contains("past the end") || m.contains("cannot be negative") {
        Some("a list index counts from 0 and stops before the list's size — `at` reads one item that must exist")
    } else if m.contains("is not a number") || m.contains("is not a decimal") {
        Some("text and numbers are different kinds of values; `number from` parses text that must look like a number")
    } else if m.contains("divide by zero") || m.contains("divide evenly by zero") || m.contains("remainder of zero") {
        Some("dividing by zero has no answer — check the bottom value before dividing")
    } else if m.contains("end of input") {
        Some("`ask` reads one line; a program that asks more times than there are answers runs out of input")
    } else if m.contains("overflow") {
        Some("`number` is a 64-bit integer (D-10); values past its largest size cannot be stored honestly")
    } else {
        None
    }
}

fn fmt_args(args: &[(String, String)]) -> String {
    if args.is_empty() {
        return "no arguments".to_string();
    }
    args.iter()
        .map(|(n, v)| format!("`{n}` = {v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The 1-based line containing byte offset `off`.
pub fn line_of(src: &str, off: usize) -> usize {
    src[..off.min(src.len())].bytes().filter(|b| *b == b'\n').count() + 1
}

/// The rendered step/value timeline from a dev run — `--trace`'s data
/// (26.5: what the program did, in order, with the values it bound). Shares
/// the ring with the failure report, so a trace and its post-mortem agree.
/// Truncation is stated, never hidden (same honesty rule as the report).
#[derive(Debug, Clone, PartialEq)]
pub struct TraceReport {
    /// The steps in ring order — oldest first, newest last.
    pub steps: Vec<TraceStep>,
    /// How many oldest events were evicted before these steps were recorded.
    pub dropped: usize,
    /// The run's end: completed, or the failure/panic message.
    pub ended: String,
}

/// One timeline step: what the program did and the values it used.
#[derive(Debug, Clone, PartialEq)]
pub enum TraceStep {
    /// `ask` entered a function: the call and its arguments.
    Call { function: String, args: Vec<(String, String)> },
    /// A binding was made (26.5's provenance: the value and its site).
    Bind { name: String, value: String, line: usize },
    /// A function returned normally, with its returned value.
    FunctionExit {
        function: String,
        value: String,
    },
    /// A failure was produced (handled or not — the trace shows the flow),
    /// with the frame that produced it and its active call stack.
    Failure {
        message: String,
        function: String,
        stack: Vec<String>,
    },
    /// A task body was queued, began, ended, or the join completed.
    TaskSpawn {
        function: String,
        owner: String,
        keep_going: bool,
    },
    TaskStart {
        function: String,
    },
    TaskEnd {
        function: String,
        failed: bool,
    },
    TaskJoin {
        count: usize,
    },
}

impl std::fmt::Display for TraceReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.dropped > 0 {
            writeln!(
                f,
                "(the {} oldest steps were dropped to stay inside the fixed event budget — this trace shows the most recent {}.)",
                self.dropped,
                self.steps.len()
            )?;
        }
        if self.steps.is_empty() {
            writeln!(f, "(no recorded steps — nothing bound or called during the run.)")?;
        }
        let mut skip_until = 0;
        for (i, step) in self.steps.iter().enumerate() {
            if i < skip_until {
                continue;
            }
            match step {
                TraceStep::Call { function, args } => {
                    writeln!(f, "{:>4}. call {} ({})", i + 1, function, fmt_args(args))?;
                }
                TraceStep::Bind { name, value, line } => {
                    writeln!(f, "{:>4}. bound `{name}` = {value} (line {line})", i + 1)?;
                }
                TraceStep::FunctionExit { function, value } => {
                    writeln!(f, "{:>4}. `{function}` returned {value}", i + 1)?;
                }
                TraceStep::Failure {
                    message,
                    function,
                    stack,
                } => {
                    let mut repeated = 1;
                    let initial_stack = stack;
                    let mut previous_stack = stack;
                    while let Some(TraceStep::Failure {
                        message: next,
                        stack: next_stack,
                        ..
                    }) = self.steps.get(i + repeated)
                    {
                        if next != message
                            || !is_unwind_continuation(initial_stack, previous_stack, next_stack)
                        {
                            break;
                        }
                        repeated += 1;
                        previous_stack = next_stack;
                    }
                    skip_until = i + repeated;
                    write!(f, "{:>4}. failure: {message} in `{function}`", i + 1)?;
                    if repeated > 1 {
                        write!(
                            f,
                            " (the same failure propagated through {repeated} recorded events)"
                        )?;
                    }
                    writeln!(f)?;
                }
                TraceStep::TaskSpawn {
                    function,
                    owner,
                    keep_going,
                } => {
                    writeln!(
                        f,
                        "{:>4}. started a task `{function}` in `{owner}`{}",
                        i + 1,
                        if *keep_going { " (keep going)" } else { "" }
                    )?;
                }
                TraceStep::TaskStart { function } => {
                    writeln!(f, "{:>4}. the task `{function}` began", i + 1)?;
                }
                TraceStep::TaskEnd { function, failed } => {
                    writeln!(
                        f,
                        "{:>4}. the task `{function}` {}",
                        i + 1,
                        if *failed { "failed" } else { "finished" }
                    )?;
                }
                TraceStep::TaskJoin { count } => {
                    writeln!(
                        f,
                        "{:>4}. waited for {count} task{}",
                        i + 1,
                        if *count == 1 { "" } else { "s" }
                    )?;
                }
            }
        }
        writeln!(f, "end: {}", self.ended)
    }
}

/// The run's end, stated in the timeline's own words — mir cannot see the
/// interpreter, so the driver translates its outcome into this.
#[derive(Debug, Clone, PartialEq)]
pub enum TraceEnd {
    Completed,
    Failed(String),
    Panicked(String),
}

/// Render the timeline from a dev run's ring and its end status.
pub fn trace_report(ring: &EventRing, ended: &TraceEnd, src: &str) -> TraceReport {
    let steps = ring
        .events()
        .iter()
        .map(|e| match e {
            LomEvent::FunctionEntry { function, args } => TraceStep::Call {
                function: function.clone(),
                args: args.clone(),
            },
            LomEvent::FunctionExit { function, value } => TraceStep::FunctionExit {
                function: function.clone(),
                value: value.clone(),
            },
            LomEvent::Bind { name, value, site } => TraceStep::Bind {
                name: name.clone(),
                value: value.clone(),
                line: line_of(src, *site),
            },
            LomEvent::Failure {
                message,
                function,
                stack,
            } => TraceStep::Failure {
                message: message.clone(),
                function: function.clone(),
                stack: stack.clone(),
            },
            LomEvent::TaskSpawn {
                function,
                owner,
                keep_going,
            } => TraceStep::TaskSpawn {
                function: function.clone(),
                owner: owner.clone(),
                keep_going: *keep_going,
            },
            LomEvent::TaskStart { function } => TraceStep::TaskStart {
                function: function.clone(),
            },
            LomEvent::TaskEnd { function, failed } => TraceStep::TaskEnd {
                function: function.clone(),
                failed: *failed,
            },
            LomEvent::TaskJoin { count } => TraceStep::TaskJoin { count: *count },
        })
        .collect();
    let ended = match ended {
        TraceEnd::Completed => "the run completed.".to_string(),
        TraceEnd::Failed(message) => format!("an unhandled failure: {message}"),
        TraceEnd::Panicked(message) => format!("a panic: {message}"),
    };
    TraceReport { steps, dropped: ring.dropped(), ended }
}

// ---------------------------------------------------------------------------
// Verifier (§22.4)
// ---------------------------------------------------------------------------

/// Check the IR invariants: no unterminated blocks, dense ordered ids, only
/// in-range edges. `lagom build --verify-ir` runs this (22.4).
pub fn verify(prog: &MirProgram) -> Result<(), String> {
    for item in &prog.items {
        let f = match item {
            MirItem::Main(f)
            | MirItem::Function(f)
            | MirItem::Test(f)
            | MirItem::Comptime(f) => f,
        };
        if f.blocks.is_empty() {
            return Err(format!("`{}` has no blocks", f.name));
        }
        for (i, b) in f.blocks.iter().enumerate() {
            if b.id.0 != i {
                return Err(format!(
                    "`{}` block {} is out of order (expected {i})",
                    f.name, b.id.0
                ));
            }
            if matches!(b.term, Term::Unreachable) {
                return Err(format!(
                    "`{}` block {} (\"{}\") has no terminator",
                    f.name, b.id.0, b.label
                ));
            }
            match &b.term {
                Term::Branch { then, otherwise, .. } => {
                    if then.0 >= f.blocks.len() || otherwise.0 >= f.blocks.len() {
                        return Err(format!("`{}` block {} branches out of range", f.name, b.id.0));
                    }
                }
                Term::Goto(t) | Term::Break { target: t, .. } | Term::Continue { target: t, .. } => {
                    if t.0 >= f.blocks.len() {
                        return Err(format!("`{}` block {} jumps out of range", f.name, b.id.0));
                    }
                }
                _ => {}
            }
        }
        for pad in &f.catch_pads {
            if pad.0 .0 >= f.blocks.len() {
                return Err(format!("`{}` has a catch pad out of range", f.name));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests — the canonical corpus, lowered and verified
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use lagom_hir as hir;
    use lagom_parser::parse;
    use lagom_sema::check;

    fn build(src: &str) -> MirProgram {
        let (ast, pdiags) = parse(src);
        assert!(pdiags.is_empty(), "parse errors in test source: {pdiags:?}");
        let checked = check(&ast, src);
        assert!(
            checked.diags.items.is_empty(),
            "sema errors in test source: {:?}",
            checked
                .diags
                .items
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        let h = hir::lower(checked);
        let m = lower(h);
        verify(&m).expect("MIR must verify");
        m
    }

    fn main_of(prog: &MirProgram) -> &MirFunction {
        prog.items
            .iter()
            .find_map(|i| match i {
                MirItem::Main(f) => Some(f),
                _ => None,
            })
            .expect("the program has a script body")
    }

    fn instrs(f: &MirFunction) -> Vec<&Instr> {
        f.blocks.iter().flat_map(|b| b.instrs.iter()).collect()
    }

    // ----- hello world, end to end -----

    #[test]
    fn hello_world_end_to_end() {
        let m = build("say \"hello world\"");
        let f = main_of(&m);
        let says = instrs(f).iter().filter(|i| matches!(i, Instr::Say { .. })).count();
        assert_eq!(says, 1);
    }

    #[test]
    fn hello_world_through_every_stage() {
        // AST → sema → HIR → MIR on one canonical line.
        let src = "say \"hello world\"";
        let (ast, _) = parse(src);
        let h = hir::lower(check(&ast, src));
        assert!(matches!(h.items[0], hir::HirItem::Main(_)));
        let m = lower(h);
        verify(&m).unwrap();
        assert_eq!(m.items.len(), 1);
    }

    // ----- bindings and arithmetic -----

    #[test]
    fn bind_lowers_to_copy_with_named_local() {
        let m = build("make score equal to 5\nsay score");
        let f = main_of(&m);
        assert!(f.locals.iter().any(|l| l.name == "score" && !l.mutable));
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::Say { .. })));
    }

    #[test]
    fn mutable_binding_is_marked() {
        let m = build("make changing lives equal to 3");
        let f = main_of(&m);
        let lives = f.locals.iter().find(|l| l.name == "lives").expect("lives local");
        assert!(lives.mutable);
    }

    #[test]
    fn arithmetic_lowers_to_binary_chain() {
        let m = build("say 2 plus 3 times 4");
        let f = main_of(&m);
        let bins: Vec<_> = instrs(f)
            .iter()
            .filter_map(|i| match i {
                Instr::Binary { op, .. } => Some(*op),
                _ => None,
            })
            .collect();
        assert_eq!(bins, vec![BinOp::Mul, BinOp::Add], "times binds first (7.3)");
    }

    #[test]
    fn interpolation_becomes_format_parts() {
        let m = build(
            "make name equal to \"bo\"\nsay \"hi {name}, you have {2 plus 3} points\"",
        );
        let f = main_of(&m);
        let fmt = instrs(f)
            .iter()
            .find_map(|i| match i {
                Instr::Format { parts, .. } => Some(parts),
                _ => None,
            })
            .expect("a Format instruction");
        assert_eq!(fmt.len(), 5, "Lit, Value, Lit, Value, Lit");
        assert!(matches!(&fmt[0], FormatPart::Lit(s) if s.contains("hi ")));
        assert!(matches!(&fmt[1], FormatPart::Value(_)));
        assert!(matches!(&fmt[3], FormatPart::Value(_)));
    }

    // ----- control flow -----

    #[test]
    fn count_loop_has_test_body_join_blocks() {
        let m = build("repeat 3 times using i\n    say i");
        let f = main_of(&m);
        let labels: Vec<_> = f.blocks.iter().map(|b| b.label.clone()).collect();
        assert!(labels.iter().any(|l| l == "loop test"), "labels: {labels:?}");
        assert!(labels.iter().any(|l| l == "loop body"), "labels: {labels:?}");
        assert!(labels.iter().any(|l| l == "loop join"), "labels: {labels:?}");
        let test = f.blocks.iter().find(|b| b.label == "loop test").unwrap();
        assert!(matches!(test.term, Term::Branch { .. }));
        let incr = f.blocks.iter().find(|b| b.label == "loop increment").unwrap();
        assert!(matches!(incr.term, Term::Goto(t) if t == test.id));
        assert!(f.locals.iter().any(|l| l.name == "i" && !l.mutable));
    }

    #[test]
    fn while_loop_returns_to_test() {
        let m = build(
            "make changing n equal to 3\nrepeat while n is greater than 0\n    set n to n minus 1",
        );
        let f = main_of(&m);
        let test = f.blocks.iter().find(|b| b.label == "while test").unwrap();
        // The body falls through back to the test (its own block when the
        // body has no terminators).
        let body = f.blocks.iter().find(|b| b.label == "while body").unwrap();
        assert!(matches!(body.term, Term::Goto(t) if t == test.id), "body term: {:?}", body.term);
    }

    #[test]
    fn for_each_desugars_to_index_loop() {
        let m = build(
            "make things equal to a list of 1, 2, 3\nrepeat for each t in things\n    say t",
        );
        let f = main_of(&m);
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::SizeOf { .. })));
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::IndexGet { .. })));
        assert!(f.locals.iter().any(|l| l.name == "t"));
    }

    #[test]
    fn stop_breaks_to_join_and_next_continues_to_test() {
        let m = build("repeat 10 times\n    if 2 is greater than 1\n        stop");
        let f = main_of(&m);
        let join = f.blocks.iter().find(|b| b.label == "loop join").unwrap();
        let brk = f
            .blocks
            .iter()
            .find(|b| matches!(b.term, Term::Break { .. }))
            .expect("a Break terminator");
        match &brk.term {
            Term::Break { target } => assert_eq!(*target, join.id),
            _ => unreachable!(),
        }

        let m2 = build(
            "make changing i equal to 0\nrepeat while i is less than 10\n    set i to i plus 1\n    next",
        );
        let f2 = main_of(&m2);
        let test = f2.blocks.iter().find(|b| b.label == "while test").unwrap();
        let cont = f2
            .blocks
            .iter()
            .find(|b| matches!(b.term, Term::Continue { .. }))
            .expect("a Continue terminator");
        match &cont.term {
            Term::Continue { target } => assert_eq!(*target, test.id),
            _ => unreachable!(),
        }
    }

    // ----- data -----

    #[test]
    fn list_and_index_read() {
        let m = build("make things equal to a list of 1, 2, 3\nsay things at 2");
        let f = main_of(&m);
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::ListNew { .. })));
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::IndexGet { .. })));
    }

    #[test]
    fn struct_new_and_field_read() {
        let m = build(
            "structure player\n    has name of type text\n    has score of type number\nmake p equal to a player with name \"bo\" and score 0\nsay name of p",
        );
        let f = main_of(&m);
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::StructNew { .. })));
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::FieldGet { .. })));
        let s = m.structs.iter().find(|s| s.name == "player").expect("player struct");
        assert_eq!(
            s.fields,
            vec![("name".to_string(), Type::Text), ("score".to_string(), Type::Number)]
        );
    }

    #[test]
    fn field_and_index_writes() {
        let m = build(
            "structure player\n    has name of type text\n    has score of type number\nmake changing p equal to a player with name \"bo\" and score 0\nset score of p to 10\nmake changing things equal to a list of \"a\", \"b\"\nset things at 1 to \"c\"",
        );
        let f = main_of(&m);
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::FieldSet { .. })));
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::IndexSet { .. })));
    }

    #[test]
    fn increase_is_read_modify_write() {
        let m = build("make changing score equal to 1\nincrease score by 5");
        let f = main_of(&m);
        let adds: Vec<_> = instrs(f)
            .iter()
            .filter_map(|i| match i {
                Instr::Binary { op, .. } => Some(*op),
                _ => None,
            })
            .collect();
        assert!(adds.contains(&BinOp::Add), "expected an Add in {adds:?}");
    }

    // ----- errors and conversions -----

    #[test]
    fn conversions_become_convert_and_ask() {
        let m = build(
            "make answer equal to ask \"pick\"\nattempt number from answer if it fails then\n    say \"no\"\notherwise\n    say result",
        );
        let f = main_of(&m);
        assert!(instrs(f).iter().any(|i| matches!(i, Instr::Ask { .. })));
        assert!(
            instrs(f).iter().any(|i| matches!(i, Instr::Convert { conv: Conv::ToNumber, .. })),
            "the attempt's inner conversion lowers to Convert"
        );
    }

    #[test]
    fn attempt_with_tail_builds_catch_pad() {
        let m = build(
            "function divide\n    takes number called top\n    takes number called bottom\n    returns a decimal\n    can fail\n    gives back top divided by bottom\nattempt divide 10 and 0 if it fails then\n    say \"no\"\notherwise\n    say \"ok\"",
        );
        let f = main_of(&m);
        assert_eq!(f.catch_pads.len(), 1);
        let (pad, problem) = f.catch_pads[0];
        assert_eq!(f.local(problem).name, "problem");
        assert_eq!(f.local(problem).ty, Type::Text);
        assert_eq!(f.block(pad).label, "attempt catch");
        // The failing function carries the Fail capability.
        let divf = m
            .items
            .iter()
            .find_map(|i| match i {
                MirItem::Function(f) if f.name == "divide" => Some(f),
                _ => None,
            })
            .expect("the divide function");
        assert!(divf.can_fail);
        assert_eq!(divf.capabilities, vec![Capability::Fail]);
    }

    #[test]
    fn fail_targets_innermost_pad() {
        let m = build(
            "function risky business\n    can fail\n    fail with \"boom\"\nattempt risky business if it fails then\n    say \"caught\"\notherwise\n    say \"no\"",
        );
        // The caller's main has one pad; the failing function's Fail has none
        // inside itself.
        let f = main_of(&m);
        assert_eq!(f.catch_pads.len(), 1);
        let rf = m
            .items
            .iter()
            .find_map(|i| match i {
                MirItem::Function(f) if f.name == "risky business" => Some(f),
                _ => None,
            })
            .expect("the failing function");
        let fail = rf
            .blocks
            .iter()
            .find(|b| matches!(b.term, Term::Fail { .. }))
            .expect("fail with is a Fail");
        match &fail.term {
            Term::Fail { catch, .. } => assert!(catch.is_none(), "top-level fail propagates out"),
            _ => unreachable!(),
        }
    }

    #[test]
    fn propagate_reaches_the_outer_pad() {
        // `inner step` fails; `outer step` catches it with its own pad; the
        // script body has no attempt at all.
        let m = build(
            "function inner step\n    can fail\n    fail with \"x\"\nfunction outer step\n    attempt inner step if it fails then\n        say \"zero\"\n    otherwise\n        say \"one\"\nouter step\nsay \"done\"",
        );
        let outerf = m
            .items
            .iter()
            .find_map(|i| match i {
                MirItem::Function(f) if f.name == "outer step" => Some(f),
                _ => None,
            })
            .expect("outer step");
        assert_eq!(outerf.catch_pads.len(), 1, "outer's attempt makes one pad");
        let f = main_of(&m);
        assert_eq!(f.catch_pads.len(), 0, "main has no attempt here");
    }

    #[test]
    fn as_tail_binds_the_chosen_name() {
        let m = build(
            "function divide\n    takes number called top\n    takes number called bottom\n    returns a decimal\n    can fail\n    gives back top divided by bottom\nattempt divide 10 and 0 as problem\n    say problem\notherwise\n    say result",
        );
        let f = main_of(&m);
        assert!(f.locals.iter().any(|l| l.name == "problem" && l.ty == Type::Text));
        // `result` is a scope alias for the attempt's success value — the
        // call-result local — not a separate local. The otherwise branch
        // (the "attempt success" block) must `say` that local.
        let succ = f
            .blocks
            .iter()
            .find(|b| b.label == "attempt success")
            .expect("success block");
        let says = succ
            .instrs
            .iter()
            .filter_map(|i| match i {
                Instr::Say { value, .. } => Some(value),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(says.len(), 1);
        let said = says[0].as_local().expect("say reads a local");
        assert_eq!(f.local_ty(said), Type::Decimal, "the call's success value");
    }

    // ----- LOM: the pass, the ring, the report -----

    #[test]
    fn dev_instrumentation_adds_probes_release_adds_none() {
        let src = "make score equal to 5\nsay score";
        let (ast, _) = parse(src);
        let h = hir::lower(check(&ast, src));

        let mut dev = lower(h.clone());
        let dev_added = instrument(&mut dev, LomConfig::DEV);
        assert!(dev_added >= 1, "dev builds emit bind probes");
        assert_eq!(count_events(&dev), dev_added);

        let mut rel = lower(h);
        let rel_added = instrument(&mut rel, LomConfig::RELEASE);
        assert_eq!(rel_added, 0);
        assert_eq!(count_events(&rel), 0, "release builds are silent (26.5)");
    }

    fn count_events(prog: &MirProgram) -> usize {
        prog.items
            .iter()
            .map(|item| {
                let f = match item {
                    MirItem::Main(f)
                | MirItem::Function(f)
                | MirItem::Test(f)
                | MirItem::Comptime(f) => f,
                };
                f.blocks
                    .iter()
                    .map(|b| b.instrs.iter().filter(|i| is_event(i)).count())
                    .sum::<usize>()
            })
            .sum()
    }

    #[test]
    fn function_entry_probe_snapshots_params() {
        let mut prog = build(
            "function greet well\n    takes text called name\n    say name\ngreet well \"bo\"",
        );
        let added = instrument(&mut prog, LomConfig::DEV);
        assert!(added >= 1);
        let g = prog
            .items
            .iter()
            .find_map(|i| match i {
                MirItem::Function(f) if f.name == "greet well" => Some(f),
                _ => None,
            })
            .unwrap();
        let entry = &g.blocks[0];
        assert!(matches!(
            &entry.instrs[0],
            Instr::EventFunctionEntry { function, args }
                if function == "greet well" && args.len() == 1 && args[0].0 == "name"
        ));
    }

    #[test]
    fn function_exit_probe_snapshots_the_return_value() {
        let src = "function double\n    takes number called n\n    gives back n times 2\ndouble of 3";
        let mut prog = build(src);
        instrument(&mut prog, LomConfig::DEV);
        let double = prog
            .items
            .iter()
            .find_map(|i| match i {
                MirItem::Function(f) if f.name == "double" => Some(f),
                _ => None,
            })
            .unwrap();
        let exit = double
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .find_map(|i| match i {
                Instr::EventFunctionExit { function, .. } => Some(function),
                _ => None,
            });
        assert_eq!(exit.map(String::as_str), Some("double"));
    }

    #[test]
    fn failure_report_renders_the_active_call_chain() {
        let src = "say 1";
        let mut ring = EventRing::new(8);
        ring.push(LomEvent::Failure {
            message: "boom".into(),
            function: "inner".into(),
            stack: vec!["outer".into(), "inner".into()],
        });
        ring.push(LomEvent::Failure {
            message: "boom".into(),
            function: "outer".into(),
            stack: vec!["outer".into()],
        });
        ring.push(LomEvent::Failure {
            message: "boom".into(),
            function: "main".into(),
            stack: Vec::new(),
        });
        let report = failure_report(&ring, "main", src);
        assert_eq!(report.matches("it failed with: boom").count(), 1, "{report}");
        assert!(
            report.contains("call chain: main → outer → inner"),
            "the first event of a propagation group keeps the failing frame: {report}"
        );

        let mut independent = EventRing::new(8);
        for _ in 0..2 {
            independent.push(LomEvent::Failure {
                message: "boom".into(),
                function: "inner".into(),
                stack: vec!["inner".into()],
            });
        }
        let report = failure_report(&independent, "main", src);
        assert_eq!(
            report.matches("it failed with: boom").count(),
            2,
            "equal stacks are independent failures: {report}"
        );
    }

    #[test]
    fn repeated_failures_are_grouped_in_reports_and_traces() {
        let src = "say 1\n";
        let mut ring = EventRing::new(8);
        for _ in 0..3 {
            ring.push(LomEvent::failure("boom"));
        }
        let report = failure_report(&ring, "main", src);
        assert_eq!(report.matches("it failed with: boom").count(), 1, "{report}");
        assert!(
            report.contains("propagated through 3 recorded events"),
            "{report}"
        );

        let trace = format!("{}", trace_report(&ring, &TraceEnd::Completed, src));
        assert_eq!(trace.matches("failure: boom").count(), 1, "{trace}");
        assert!(
            trace.contains("propagated through 3 recorded events"),
            "{trace}"
        );
    }

    #[test]
    fn function_exits_render_in_reports_and_traces() {
        let src = "function double\n";
        let mut ring = EventRing::new(8);
        ring.push(LomEvent::FunctionExit {
            function: "double".into(),
            value: "6".into(),
        });
        let report = failure_report(&ring, "main", src);
        assert!(report.contains("`double` returned 6."), "{report}");
        let trace = format!("{}", trace_report(&ring, &TraceEnd::Completed, src));
        assert!(trace.contains("`double` returned 6"), "{trace}");
    }

    #[test]
    fn ring_is_bounded_and_evicts_oldest() {
        let mut ring = EventRing::new(2);
        ring.push(LomEvent::Bind { name: "a".into(), value: "1".into(), site: 0 });
        ring.push(LomEvent::Bind { name: "b".into(), value: "2".into(), site: 0 });
        ring.push(LomEvent::Bind { name: "c".into(), value: "3".into(), site: 0 });
        assert_eq!(ring.len(), 2);
        assert!(matches!(ring.events()[0], LomEvent::Bind { ref name, .. } if name == "b"));
    }

    /// M2: the report quotes each binding's own source line — provenance in
    /// source words, not bare line numbers (26.5's "in source words").
    #[test]
    fn failure_report_quotes_each_bindings_source_line() {
        let src = "make bottom equal to 0\nsay bottom";
        let mut ring = EventRing::new(8);
        ring.push(LomEvent::Bind {
            name: "bottom".to_string(),
            value: "0".to_string(),
            site: src.find("bottom").unwrap_or(0),
        });
        ring.push(LomEvent::failure("cannot divide by zero."));
        let report = failure_report(&ring, "main", src);
        assert!(report.contains("`bottom` became 0 (line 1): `make bottom equal to 0`"), "{report}");
    }

    /// M2: a truncated ring says so — the report never poses as complete.
    #[test]
    fn truncated_ring_is_reported_not_hidden() {
        let src = "say 1";
        let mut ring = EventRing::new(4);
        for k in 0..10 {
            ring.push(LomEvent::Bind {
                name: format!("x{k}"),
                value: k.to_string(),
                site: 0,
            });
        }
        assert_eq!(ring.dropped(), 6);
        let report = failure_report(&ring, "main", src);
        assert!(report.contains("6 oldest events were dropped"), "{report}");
    }

    /// M2: 26.5's answer 8 — the report links the concept the failure
    /// teaches, and stays silent for messages no lesson matches.
    #[test]
    fn failure_report_links_the_concept_only_when_known() {
        let src = "say 1";
        let mut ring = EventRing::new(8);
        ring.push(LomEvent::failure(
            "index 5 is past the end of this list (2 items).",
        ));
        let report = failure_report(&ring, "main", src);
        assert!(report.contains("— the concept —"), "{report}");
        assert!(report.contains("counts from 0"), "{report}");

        let mut quiet = EventRing::new(8);
        quiet.push(LomEvent::failure("something no lesson covers"));
        let report = failure_report(&quiet, "main", src);
        assert!(!report.contains("the concept"), "{report}");
    }

    #[test]
    fn failure_report_names_values_and_lines() {
        let src = "make bottom equal to 0\nsay bottom";
        let mut ring = EventRing::new(16);
        ring.push(LomEvent::Bind { name: "bottom".into(), value: "0".into(), site: 5 });
        ring.push(LomEvent::failure("divided by zero"));
        let report = failure_report(&ring, "divide", src);
        assert!(report.contains("`bottom` became 0"), "{report}");
        assert!(report.contains("line 1"), "{report}");
        assert!(report.contains("divided by zero"), "{report}");
        assert!(report.contains("in `divide`"), "{report}");
    }

    /// Task lifecycle events render in both the failure report and the
    /// timeline, with the spawn's supervision mode and the end's failure.
    #[test]
    fn task_events_render_in_reports_and_traces() {
        let src = "start a task\n";
        let mut ring = EventRing::new(8);
        ring.push(LomEvent::TaskSpawn {
            function: "%lambda main 1".into(),
            owner: "main".into(),
            keep_going: true,
        });
        ring.push(LomEvent::TaskStart {
            function: "%lambda main 1".into(),
        });
        ring.push(LomEvent::TaskEnd {
            function: "%lambda main 1".into(),
            failed: true,
        });
        ring.push(LomEvent::TaskJoin { count: 1 });

        let report = failure_report(&ring, "main", src);
        assert!(
            report.contains("started a task `%lambda main 1` in `main` (keep going)."),
            "{report}"
        );
        assert!(report.contains("the task `%lambda main 1` began."), "{report}");
        assert!(report.contains("the task `%lambda main 1` failed."), "{report}");
        assert!(report.contains("waited for 1 task."), "{report}");

        let trace = format!("{}", trace_report(&ring, &TraceEnd::Completed, src));
        assert!(
            trace.contains("started a task `%lambda main 1` in `main` (keep going)"),
            "{trace}"
        );
        assert!(trace.contains("the task `%lambda main 1` began"), "{trace}");
        assert!(
            trace.contains("the task `%lambda main 1` failed"),
            "{trace}"
        );
        assert!(trace.contains("waited for 1 task"), "{trace}");
    }

    #[test]
    fn empty_ring_report_is_honest() {
        let ring = EventRing::new(16);
        let report = failure_report(&ring, "main", "say 1");
        assert!(report.contains("no recorded events"), "{report}");
    }

    // ----- verifier -----

    #[test]
    fn verifier_rejects_open_blocks() {
        // All `build` fixtures already ran `verify`; prove the negative too.
        let mut prog = build("say 1");
        let f = match &mut prog.items[0] {
            MirItem::Main(f) => f,
            _ => unreachable!(),
        };
        f.blocks[0].term = Term::Unreachable;
        assert!(verify(&prog).is_err());
    }

    #[test]
    fn multiple_statements_lower_in_order() {
        let m = build("say 1\nsay 2\nsay 3");
        let f = main_of(&m);
        let says = instrs(f).iter().filter(|i| matches!(i, Instr::Say { .. })).count();
        assert_eq!(says, 3);
        assert_eq!(f.blocks.len(), 1, "straight-line code stays one block");
    }
}
