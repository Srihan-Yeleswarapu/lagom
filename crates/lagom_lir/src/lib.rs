// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The Lagom LIR (backend-neutral machine shape) — M0 subset.
//!
//! Spec anchor: 00 §22.3 (LIR: "backend-neutral machine shape"), §23 (the
//! Cranelift backend consumes LIR), doc 08 (the one-LIR-many-backends rule).
//!
//! The M0 shape is deliberately small — the backend contract is "one LIR
//! op = one lowering decision", never "re-derive semantics":
//!
//! - **Slots** replace MIR locals: an index into the frame (params first,
//!   then locals). The frame is an array of values, every slot always
//!   initialized (`nothing` for fall-through paths — the MIR verifier's
//!   implicit-return guarantee).
//! - **Control flow is explicit**: blocks + terminators straight from MIR's
//!   CFG (LIR does not re-derive loops or pads).
//! - **Everything runtime-shaped is precomputed**: interned string constants
//!   (addressable in the data section), numeric op discriminants, and the
//!   1-based source line of every span (traps render without touching the
//!   source).
//! - **The error model is a return flag** (13.1): a call site's `failed`
//!   boolean drives the branch to the pad; `Fail { catch: None }` becomes
//!   `ReturnFailed` — the flag propagates up the frame chain untouched.

use lagom_diagnostics::Span;
use lagom_mir::MirProgram;

// ---------------------------------------------------------------------------
// Program structure
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LirProgram {
    pub functions: Vec<LirFunction>,
    /// Interned string constants, in stable order (data-section layout).
    pub strings: Vec<String>,
    /// Structures in declaration order (field registration at program start).
    pub structs: Vec<(String, Vec<String>)>,
    /// 10.4 finalizers: `(class name, deinit function name)` in declaration
    /// order — registered with the runtime at program start so objects of
    /// the class run the function at their last-reference drop.
    pub deinits: Vec<(String, String)>,
    /// 12.3/10.6: interface → `(class, method callee)` entries — the vtables
    /// backing body-side dispatch on constrained parameters.
    pub iface_dispatch: Vec<(String, Vec<(String, String)>)>,
    /// The function name invoked by the entry shim's `lagom_main`.
    pub entry: String,
    /// 17.3: the C-ABI exports, in declaration order. Codegen emits one
    /// wrapper each; `lagom build --library` writes the matching header.
    pub exports: Vec<LirExport>,
}

/// 17.3: the C type an exported signature position carries. The bridge is
/// deliberately small: C's integer, its double, and a NUL-terminated string.
pub use lagom_ast::c_symbol;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportAbi {
    /// `C number` - `int64_t` by value.
    Number,
    /// `C decimal` - `double` by value.
    Decimal,
    /// `C string` - `const char *` in, owned `char *` out.
    Text,
}

impl ExportAbi {
    /// The C spelling used in the generated header.
    pub fn c_type(self, param: bool) -> &'static str {
        match self {
            ExportAbi::Number => "int64_t",
            ExportAbi::Decimal => "double",
            ExportAbi::Text if param => "const char *",
            ExportAbi::Text => "char *",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LirExport {
    /// The internal Lagom function the wrapper calls.
    pub function: String,
    /// The public C symbol (`lagom add` -> `lagom_add`).
    pub symbol: String,
    pub params: Vec<ExportAbi>,
    pub ret: ExportAbi,
}

impl LirProgram {
    /// The data-section offset of an interned string.
    pub fn string_offset(&self, id: StrId) -> usize {
        self.strings[..id.0].iter().map(|s| s.len() + 1).sum()
    }
}

/// A handle into [`LirProgram::strings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StrId(pub usize);

#[derive(Debug, Clone)]
pub struct LirFunction {
    pub name: String,
    /// The interned name (probe and report strings use it).
    pub name_id: StrId,
    pub params: usize,
    /// `None` = a script/test body (returns no value).
    pub ret: Option<()>,
    pub can_fail: bool,
    pub slots: usize,
    /// Interned names of the source bindings, in slot order (LOM probes).
    pub slot_names: Vec<Option<StrId>>,
    pub blocks: Vec<LirBlock>,
    /// Attempt landing pads: `(pad block, slot receiving the message)`.
    pub catch_pads: Vec<(BlockId, SlotId)>,
}

#[derive(Debug, Clone)]
pub struct LirBlock {
    pub label: String,
    pub instrs: Vec<LirInstr>,
    pub term: LirTerm,
    /// Where a failure raised by an *instruction* in this block goes.
    pub pad_on_fail: Option<BlockId>,
}

// ---------------------------------------------------------------------------
// Operands
// ---------------------------------------------------------------------------

/// A value source: a slot read or an immediate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LirOperand {
    /// An immediate number (payload = bits as i64).
    Int(i64),
    /// An immediate decimal (payload = f64 bits).
    FloatBits(i64),
    /// An immediate boolean.
    Bool(bool),
    /// The option sentinel.
    Nothing,
    /// An immediate string constant.
    Str(StrId),
    /// A frame slot read.
    Slot(SlotId),
}

impl LirOperand {
    pub fn float_bits(d: f64) -> LirOperand {
        LirOperand::FloatBits(d.to_bits() as i64)
    }
}

/// A frame slot index (params first, then locals — the frame layout).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockId(pub usize);

// ---------------------------------------------------------------------------
// Instructions — one op per lowering decision
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum LirInstr {
    /// `dest = operand` (a binding copy — values deep-clone via `rt_clone`).
    Copy { dest: SlotId, value: LirOperand, span: Span },
    /// `dest = op operand` (op: 0 neg, 1 not).
    Unary { dest: SlotId, op: i64, operand: LirOperand, line: i64 },
    /// `dest = left op right` (op: the `lagom_mir::BinOp` discriminant).
    Binary { dest: SlotId, op: i64, left: LirOperand, right: LirOperand, line: i64 },
    /// `dest = callee(args…)` — a user call; the failed flag is explicit.
    Call { dest: SlotId, callee: String, args: Vec<LirOperand>, line: i64 },
    /// 17.2: a direct C call. The symbol is extern; the driver links the
    /// declared library. Only C number/C decimal shapes reach LIR (the driver
    /// refuses string signatures for the native backend).
    CallForeign {
        dest: SlotId,
        symbol: String,
        args: Vec<LirOperand>,
        arg_decimals: Vec<bool>,
        arg_strings: Vec<bool>,
        ret_decimal: bool,
        ret_string: bool,
        line: i64,
    },
    /// `dest = iface <I> <m>(receiver, args…)` (12.3/10.6): vtable dispatch
    /// on the receiver's runtime class — the native counterpart of the
    /// interpreter's `iface_dispatch` lookup. Failure rides the out triple
    /// like [`LirInstr::Call`].
    CallIface {
        dest: SlotId,
        iface: String,
        method: String,
        args: Vec<LirOperand>,
        line: i64,
    },
    /// `say value`.
    Say { value: LirOperand, line: i64 },
    /// `dest = ask question`.
    Ask { dest: SlotId, question: LirOperand, line: i64 },
    /// `dest = Name { field: value, … }`.
    StructNew { dest: SlotId, name: StrId, fields: Vec<(StrId, LirOperand)>, line: i64 },
    /// `dest = a new Name with field value …` (10.2) — an ARC'd reference
    /// object: shared by every alias, fields mutable in place (9.3).
    ObjectNew { dest: SlotId, name: StrId, fields: Vec<(StrId, LirOperand)>, line: i64 },
    /// `dest = base.field` (field as an interned name).
    FieldGet { dest: SlotId, base: LirOperand, field: StrId, line: i64 },
    /// `base.field = value` — the base slot receives the rebuilt box.
    FieldSet { base: SlotId, field: StrId, value: LirOperand, line: i64 },
    /// `dest = base[index]` — list index read or map key lookup.
    IndexGet { dest: SlotId, base: LirOperand, index: LirOperand, line: i64 },
    /// `dest = map[index]` by insertion position (map iteration).
    MapEntryAt { dest: SlotId, map: LirOperand, index: LirOperand, line: i64 },
    /// `base[index] = value`.
    IndexSet { base: SlotId, index: LirOperand, value: LirOperand, line: i64 },
    /// `dest = [a, b, …]`.
    ListNew { dest: SlotId, elements: Vec<LirOperand>, line: i64 },
    /// `dest = { k: v, … }`.
    MapNew { dest: SlotId, entries: Vec<(LirOperand, LirOperand)>, line: i64 },
    /// `dest = (a, b)`.
    PairNew { dest: SlotId, first: LirOperand, second: LirOperand, line: i64 },
    /// `dest = lit₁ val₁ … ` — interpolation built by runtime chaining.
    Format { dest: SlotId, parts: Vec<FormatPart>, line: i64 },
    /// `dest = convert value` (conv: 0 number, 1 decimal, 2 text).
    Convert { dest: SlotId, conv: i64, value: LirOperand, line: i64 },
    /// `dest = random from lo to hi`.
    Random { dest: SlotId, lo: LirOperand, hi: LirOperand, line: i64 },
    /// `dest = first of list`.
    FirstOf { dest: SlotId, list: LirOperand, line: i64 },
    /// `dest = size of value`.
    SizeOf { dest: SlotId, value: LirOperand, line: i64 },
    /// `dest = join list`.
    Join { dest: SlotId, list: LirOperand, line: i64 },
    /// `dest = op value` (op: 0 uppercase, 1 lowercase, 2 trim).
    TextOp { dest: SlotId, op: i64, value: LirOperand, line: i64 },
    /// `dest = op value` (op: 0 square root, 1 floor).
    MathOp { dest: SlotId, op: i64, value: LirOperand, line: i64 },
    /// `check that value` — a failed check crashes with G-4's comparison
    /// rendering (has_cmp/cmp_op carry the operands when the checked
    /// expression was a comparison).
    Check { value: LirOperand, has_cmp: bool, cmp_op: i64, left: LirOperand, right: LirOperand, line: i64 },

    // ----- M1 (7.12/8.5/11/19.1): one LIR op per MIR op — the lowering
    // decision is already made upstream; these are pure carriers. -----
    /// `dest = the variant tag of value` (7.12): the variant name as text;
    /// `nothing` for the option sentinel.
    VariantTag { dest: SlotId, value: LirOperand, line: i64 },
    /// `dest = pair.first | pair.second`.
    PairGet { dest: SlotId, pair: LirOperand, second: bool, line: i64 },
    /// `dest = closure(function, [captures…])`.
    MakeClosure { dest: SlotId, function: StrId, captures: Vec<LirOperand>, line: i64 },
    /// `dest = f(args…)` applying a closure value (11.1) — can fail.
    CallClosure { dest: SlotId, f: LirOperand, args: Vec<LirOperand>, line: i64 },
    /// `start a task` (14.2): enqueue the closure value at `f`.
    SpawnTask { f: LirOperand, keep_going: bool, line: i64 },
    /// `wait for all tasks` / the region's implicit join (14.2).
    DrainTasks { line: i64 },
    /// `send value to channel` (14.3).
    SendChannel { value: LirOperand, channel: LirOperand, line: i64 },
    /// `dest = receive from channel` (14.3) — can fail on still-empty.
    ReceiveChannel { dest: SlotId, channel: LirOperand, line: i64 },
    /// `dest = a channel of T` (14.3).
    NewChannel { dest: SlotId, line: i64 },
    /// `dest = map/keep list with f` (which selects the op).
    MapList { dest: SlotId, list: LirOperand, f: LirOperand, is_map: bool, line: i64 },
    /// `dest = combine list start f`.
    CombineList { dest: SlotId, list: LirOperand, start: LirOperand, f: LirOperand, line: i64 },
    /// `dest = text split by sep`.
    SplitText { dest: SlotId, text: LirOperand, sep: LirOperand, line: i64 },
    /// `dest = sorted list`.
    SortList { dest: SlotId, list: LirOperand, line: i64 },
    /// `dest = json from text` — can fail.
    JsonParse { dest: SlotId, text: LirOperand, line: i64 },
    /// `dest = json text from value` — cannot fail.
    JsonFormat { dest: SlotId, value: LirOperand, line: i64 },
    /// File ops (§19.1; op: 0 read, 1 write, 2 append, 3 delete, 4 exists,
    /// 5 size). All but `exists` can fail.
    FileOp { dest: SlotId, op: i64, a: LirOperand, b: Option<LirOperand>, line: i64 },
    /// Network operations (M2: the sockets/HTTP surface; handles are
    /// numbers). `op`: 0 listen, 1 port, 2 accept, 3 connect, 4 put,
    /// 5 take, 6 close. Same arg shape as `FileOp`.
    NetOp { dest: SlotId, op: i64, a: LirOperand, b: Option<LirOperand>, line: i64 },

    // ----- LOM probes (§26.5): dev builds emit these; release builds drop
    // them in this very lowering (the release-identity boundary) -----
    /// Function-entry probe with argument snapshots.
    LomEntry { function: StrId, args: Vec<(StrId, LirOperand)> },
    /// Function-exit probe with the returned value's snapshot.
    LomExit { function: StrId, value: LirOperand },
    /// Binding-record probe (`site` = byte offset for the line number).
    LomBind { name: StrId, value: LirOperand, site: i64 },
    /// Failure-record probe (before a `Fail` term / routed failure).
    LomFail { message: LirOperand },
}

#[derive(Debug, Clone)]
pub enum FormatPart {
    Lit(StrId),
    Value(LirOperand),
}

// ---------------------------------------------------------------------------
// Terminators
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum LirTerm {
    Goto(BlockId),
    /// `if cond → then, else otherwise` (a non-boolean condition is a crash
    /// inside rt's helper — impossible in checked programs).
    Branch { cond: LirOperand, then: BlockId, otherwise: BlockId },
    Break(BlockId),
    Continue(BlockId),
    /// `gives back value` — `Nothing` for script bodies.
    Return(LirOperand),
    /// `fail with message` with no enclosing pad: propagate the failure to
    /// the caller (the failed flag; the message stays in the fail slot).
    ReturnFailed { message: LirOperand, line: i64 },
    /// `fail with message` into this function's pad.
    FailInFrame { message: LirOperand, catch: BlockId },
    /// Unreachable in verified programs (kept for round-trips).
    Unreachable,
}

// ---------------------------------------------------------------------------
// The lowering (MIR → LIR)
// ---------------------------------------------------------------------------

/// Lower a verified MIR program to LIR. `dev` selects the LOM probe policy
/// (§26.5): dev builds keep the probes, release builds never emit them —
/// the release-identity boundary is this parameter, a compile-time choice.
pub fn lower(prog: &MirProgram, dev: bool) -> LirProgram {
    let mut inr = Interner::new();

    let structs: Vec<(String, Vec<String>)> = prog
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.fields.iter().map(|(n, _)| n.clone()).collect()))
        .collect();

    // S-12/D-32: `test` blocks run on the interpreter backend (`lagom test`),
    // never in native code. LIR carries the script and functions only, so
    // `lagom build`/`lagom run` are unaffected by tests and the entry is
    // always the script body.
    // 17.2: foreign calls lower to direct external calls. The signature is
    // reduced to the one distinction codegen needs: number vs decimal.
    let foreign: std::collections::HashMap<String, ForeignSig> = prog
        .foreign
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                ForeignSig {
                    symbol: f.symbol.clone(),
                    arg_decimals: (0..f.params.len()).map(|i| f.param_is_decimal(i)).collect(),
                    arg_strings: (0..f.params.len()).map(|i| f.param_is_string(i)).collect(),
                    ret_decimal: f.ret_is_decimal(),
                    ret_string: f.ret_is_string(),
                },
            )
        })
        .collect();
    let mut functions = Vec::new();
    for item in &prog.items {
        match item {
            lagom_mir::MirItem::Main(f) | lagom_mir::MirItem::Function(f) => {
                functions.push(lower_function(f, dev, &mut inr, &foreign))
            }
            lagom_mir::MirItem::Test(_) | lagom_mir::MirItem::Comptime(_) => {}
        }
    }

    // The entry: the script body only. A program with no top-level
    // statements (a library of functions, or tests only) has no script to
    // run — the native binary initializes the runtime and exits 0 (tests
    // stay on the interpreter per S-12).
    // 17.3: exported functions become C wrappers. Sema has already refused
    // anything outside the bridge types, so a missing ABI mapping here is a
    // compiler bug. Fail loudly instead of silently emitting a header and a
    // library that omit a symbol the program declared.
    let exports: Vec<LirExport> = prog
        .items
        .iter()
        .filter_map(|i| match i {
            lagom_mir::MirItem::Function(f) if f.exported => Some(LirExport {
                function: f.name.clone(),
                symbol: c_symbol(&f.name),
                params: f
                    .params
                    .iter()
                    .map(|id| {
                        export_abi(&f.local(*id).ty)
                            .expect("sema validates exported parameter types")
                    })
                    .collect(),
                ret: export_abi(
                    f.ret
                        .as_ref()
                        .expect("sema requires an exported function to declare returns"),
                )
                .expect("sema validates an exported return type"),
            }),
            _ => None,
        })
        .collect();

    let entry = prog
        .items
        .iter()
        .filter(|i| matches!(i, lagom_mir::MirItem::Main(f) if f.is_entry))
        .last()
        .or_else(|| prog.items.iter().find(|i| matches!(i, lagom_mir::MirItem::Main(_))))
        .map(|i| match i {
            lagom_mir::MirItem::Main(f) => f.name.clone(),
            _ => unreachable!("filtered above"),
        })
        .unwrap_or_default();

    LirProgram {
        functions,
        strings: inr.strings,
        structs,
        deinits: prog.deinits.clone(),
        iface_dispatch: prog.iface_dispatch.clone(),
        entry,
        exports,
    }
}

/// 17.3: the C bridge's type mapping, shared by the wrapper and the header.
fn export_abi(ty: &lagom_mir::Type) -> Option<ExportAbi> {
    match ty {
        lagom_mir::Type::CNumber => Some(ExportAbi::Number),
        lagom_mir::Type::CDecimal => Some(ExportAbi::Decimal),
        lagom_mir::Type::CString => Some(ExportAbi::Text),
        _ => None,
    }
}

/// The string pool: deduplicated, stable-order, data-section ready.
#[derive(Default)]
struct Interner {
    strings: Vec<String>,
    seen: std::collections::HashMap<String, StrId>,
}

impl Interner {
    fn new() -> Interner {
        Interner::default()
    }

    fn intern(&mut self, s: &str) -> StrId {
        if let Some(id) = self.seen.get(s) {
            return *id;
        }
        let id = StrId(self.strings.len());
        self.strings.push(s.to_string());
        self.seen.insert(s.to_string(), id);
        id
    }
}

/// The native bridge's view of one C function (17.2).
struct ForeignSig {
    symbol: String,
    arg_decimals: Vec<bool>,
    arg_strings: Vec<bool>,
    ret_decimal: bool,
    ret_string: bool,
}

fn lower_function(
    f: &lagom_mir::MirFunction,
    dev: bool,
    inr: &mut Interner,
    foreign: &std::collections::HashMap<String, ForeignSig>,
) -> LirFunction {
    let name_id = inr.intern(&f.name);
    let mut slot_names: Vec<Option<StrId>> = Vec::new();
    for l in &f.locals {
        let id = if l.is_source_binding() && l.name != "result" && l.name != "problem" {
            Some(inr.intern(&l.name))
        } else {
            None
        };
        slot_names.push(id);
    }
    // Pads' message locals (`result`/`problem`) report by their source name.
    for (_pad, local) in &f.catch_pads {
        let name = &f.local(*local).name;
        slot_names[local.0] = Some(inr.intern(name));
    }

    let mut blocks = Vec::new();
    for b in &f.blocks {
        let mut instrs = Vec::new();
        for i in &b.instrs {
            lower_instr(i, dev, inr, &mut instrs, foreign);
        }
        let term = match &b.term {
            lagom_mir::Term::Goto(t) => LirTerm::Goto(BlockId(t.0)),
            lagom_mir::Term::Branch { cond, then, otherwise } => LirTerm::Branch {
                cond: lower_operand(cond, inr),
                then: BlockId(then.0),
                otherwise: BlockId(otherwise.0),
            },
            lagom_mir::Term::Break { target } => LirTerm::Break(BlockId(target.0)),
            lagom_mir::Term::Continue { target } => LirTerm::Continue(BlockId(target.0)),
            lagom_mir::Term::Return { value } => LirTerm::Return(lower_operand(value, inr)),
            lagom_mir::Term::Fail { message, catch, span } => {
                let message = lower_operand(message, inr);
                let line = line_of(span);
                match catch {
                    Some(pad) => LirTerm::FailInFrame { message, catch: BlockId(pad.0) },
                    None => LirTerm::ReturnFailed { message, line },
                }
            }
            lagom_mir::Term::Unreachable => LirTerm::Unreachable,
        };
        blocks.push(LirBlock {
            label: b.label.clone(),
            instrs,
            term,
            pad_on_fail: b.pad_on_fail.map(|p| BlockId(p.0)),
        });
    }

    LirFunction {
        name: f.name.clone(),
        name_id,
        params: f.params.len(),
        ret: f.ret.clone().map(|_| ()),
        can_fail: f.can_fail,
        slots: f.locals.len(),
        slot_names,
        blocks,
        catch_pads: f.catch_pads.iter().map(|(b, l)| (BlockId(b.0), SlotId(l.0))).collect(),
    }
}

fn lower_instr(
    i: &lagom_mir::Instr,
    dev: bool,
    inr: &mut Interner,
    out: &mut Vec<LirInstr>,
    foreign: &std::collections::HashMap<String, ForeignSig>,
) {
    use lagom_mir::Instr as M;
    match i {
        M::Copy { dest, value, span } => out.push(LirInstr::Copy {
            dest: SlotId(dest.0),
            value: lower_operand(value, inr),
            span: *span,
        }),
        M::Unary { dest, op, operand, span } => out.push(LirInstr::Unary {
            dest: SlotId(dest.0),
            op: match op {
                lagom_mir::UnOp::Neg => 0,
                lagom_mir::UnOp::Not => 1,
            },
            operand: lower_operand(operand, inr),
            line: line_of(span),
        }),
        M::Binary { dest, op, left, right, span } => out.push(LirInstr::Binary {
            dest: SlotId(dest.0),
            op: binop_discriminant(op),
            left: lower_operand(left, inr),
            right: lower_operand(right, inr),
            line: line_of(span),
        }),
        M::Call { dest, callee, args, span, .. } if callee.starts_with("iface ") => {
            // 12.3/10.6 vtable dispatch: split the `iface <I> <m>` callee
            // into its two names so the runtime lookup has them directly.
            // The method keeps its full multi-word name — 11.3's `give next`
            // and §70's `compare to` are frozen shapes, so a first-word split
            // would truncate the row key on the native path (the interp
            // splits with `split_once`, which already keeps the whole rest).
            let mut words = callee.split(' ');
            let _ = words.next();
            let iface = words.next().unwrap_or_default().to_string();
            let method = words.collect::<Vec<_>>().join(" ");
            out.push(LirInstr::CallIface {
                dest: SlotId(dest.0),
                iface,
                method,
                args: args.iter().map(|a| lower_operand(a, inr)).collect(),
                line: line_of(span),
            });
        }
        M::Call { dest, callee, args, span, .. } if foreign.contains_key(callee) => {
            let f = &foreign[callee];
            out.push(LirInstr::CallForeign {
                dest: SlotId(dest.0),
                symbol: f.symbol.clone(),
                args: args.iter().map(|a| lower_operand(a, inr)).collect(),
                arg_decimals: f.arg_decimals.clone(),
                arg_strings: f.arg_strings.clone(),
                ret_decimal: f.ret_decimal,
                ret_string: f.ret_string,
                line: line_of(span),
            });
        }
        M::Call { dest, callee, args, span, .. } => out.push(LirInstr::Call {
            dest: SlotId(dest.0),
            callee: callee.clone(),
            args: args.iter().map(|a| lower_operand(a, inr)).collect(),
            line: line_of(span),
        }),
        M::Say { value, span } => out.push(LirInstr::Say {
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::Ask { dest, question, span } => out.push(LirInstr::Ask {
            dest: SlotId(dest.0),
            question: lower_operand(question, inr),
            line: line_of(span),
        }),
        M::StructNew { dest, name, fields, span } => out.push(LirInstr::StructNew {
            dest: SlotId(dest.0),
            name: inr.intern(name),
            fields: fields
                .iter()
                .map(|(n, v)| (inr.intern(n), lower_operand(v, inr)))
                .collect(),
            line: line_of(span),
        }),
        M::ObjectNew { dest, name, fields, span } => out.push(LirInstr::ObjectNew {
            dest: SlotId(dest.0),
            name: inr.intern(name),
            fields: fields
                .iter()
                .map(|(n, v)| (inr.intern(n), lower_operand(v, inr)))
                .collect(),
            line: line_of(span),
        }),
        M::FieldGet { dest, base, field, span, .. } => out.push(LirInstr::FieldGet {
            dest: SlotId(dest.0),
            base: lower_operand(base, inr),
            field: inr.intern(field),
            line: line_of(span),
        }),
        M::FieldSet { base, field, value, span, .. } => out.push(LirInstr::FieldSet {
            base: SlotId(base.as_local().map(|l| l.0).unwrap_or(0)),
            field: inr.intern(field),
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::IndexGet { dest, base, index, span } => out.push(LirInstr::IndexGet {
            dest: SlotId(dest.0),
            base: lower_operand(base, inr),
            index: lower_operand(index, inr),
            line: line_of(span),
        }),
        M::MapEntryAt { dest, map, index, span } => out.push(LirInstr::MapEntryAt {
            dest: SlotId(dest.0),
            map: lower_operand(map, inr),
            index: lower_operand(index, inr),
            line: line_of(span),
        }),
        M::IndexSet { base, index, value, span, .. } => out.push(LirInstr::IndexSet {
            base: SlotId(base.as_local().map(|l| l.0).unwrap_or(0)),
            index: lower_operand(index, inr),
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::ListNew { dest, elements, span } => out.push(LirInstr::ListNew {
            dest: SlotId(dest.0),
            elements: elements.iter().map(|e| lower_operand(e, inr)).collect(),
            line: line_of(span),
        }),
        M::MapNew { dest, entries, span } => out.push(LirInstr::MapNew {
            dest: SlotId(dest.0),
            entries: entries
                .iter()
                .map(|(k, v)| {
                    (
                        lower_operand(k, inr),
                        lower_operand(v, inr),
                    )
                })
                .collect(),
            line: line_of(span),
        }),
        M::PairNew { dest, first, second, span } => out.push(LirInstr::PairNew {
            dest: SlotId(dest.0),
            first: lower_operand(first, inr),
            second: lower_operand(second, inr),
            line: line_of(span),
        }),
        M::Format { dest, parts, span } => out.push(LirInstr::Format {
            dest: SlotId(dest.0),
            parts: parts
                .iter()
                .map(|p| match p {
                    lagom_mir::FormatPart::Lit(s) => FormatPart::Lit(inr.intern(s)),
                    lagom_mir::FormatPart::Value(v) => {
                        FormatPart::Value(lower_operand(v, inr))
                    }
                })
                .collect(),
            line: line_of(span),
        }),
        M::Convert { dest, conv, value, span } => out.push(LirInstr::Convert {
            dest: SlotId(dest.0),
            conv: match conv {
                lagom_mir::Conv::ToNumber => 0,
                lagom_mir::Conv::ToDecimal => 1,
                lagom_mir::Conv::ToText => 2,
            },
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::Random { dest, lo, hi, span } => out.push(LirInstr::Random {
            dest: SlotId(dest.0),
            lo: lower_operand(lo, inr),
            hi: lower_operand(hi, inr),
            line: line_of(span),
        }),
        M::FirstOf { dest, list, span } => out.push(LirInstr::FirstOf {
            dest: SlotId(dest.0),
            list: lower_operand(list, inr),
            line: line_of(span),
        }),
        M::SizeOf { dest, value, span } => out.push(LirInstr::SizeOf {
            dest: SlotId(dest.0),
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::Join { dest, list, span } => out.push(LirInstr::Join {
            dest: SlotId(dest.0),
            list: lower_operand(list, inr),
            line: line_of(span),
        }),
        M::TextOp { dest, op, value, span } => out.push(LirInstr::TextOp {
            dest: SlotId(dest.0),
            op: match op {
                lagom_mir::TextOp::Uppercase => 0,
                lagom_mir::TextOp::Lowercase => 1,
                lagom_mir::TextOp::Trim => 2,
            },
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::MathOp { dest, op, value, span } => out.push(LirInstr::MathOp {
            dest: SlotId(dest.0),
            op: match op {
                lagom_mir::MathOp::SquareRoot => 0,
                lagom_mir::MathOp::Floor => 1,
            },
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::Check { value, cmp, span, .. } => out.push(LirInstr::Check {
            value: lower_operand(value, inr),
            has_cmp: cmp.is_some(),
            cmp_op: cmp.as_ref().map(|(op, _, _)| binop_discriminant(op)).unwrap_or(0),
            left: cmp
                .as_ref()
                .map(|(_, l, _)| lower_operand(l, inr))
                .unwrap_or(LirOperand::Nothing),
            right: cmp
                .as_ref()
                .map(|(_, _, r)| lower_operand(r, inr))
                .unwrap_or(LirOperand::Nothing),
            line: line_of(span),
        }),

        // ----- LOM probes: dev keeps, release drops (§26.5's boundary) -----
        M::EventFunctionEntry { function, args } if dev => out.push(LirInstr::LomEntry {
            function: inr.intern(function),
            args: args
                .iter()
                .map(|(n, v)| (inr.intern(n), lower_operand(v, inr)))
                .collect(),
        }),
        M::EventFunctionExit { function, value } if dev => out.push(LirInstr::LomExit {
            function: inr.intern(function),
            value: lower_operand(value, inr),
        }),
        M::EventBind { name, value, site } if dev => out.push(LirInstr::LomBind {
            name: inr.intern(name),
            value: lower_operand(value, inr),
            site: site.start as i64,
        }),
        M::EventFail { message } if dev => out.push(LirInstr::LomFail {
            message: lower_operand(message, inr),
        }),
        M::EventFunctionEntry { .. }
        | M::EventFunctionExit { .. }
        | M::EventBind { .. }
        | M::EventFail { .. } => {}

        // ----- M1 instructions: pure carriers (one MIR op = one LIR op) -----
        M::VariantTag { dest, value, span } => out.push(LirInstr::VariantTag {
            dest: SlotId(dest.0),
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::PairGet { dest, pair, second, span } => out.push(LirInstr::PairGet {
            dest: SlotId(dest.0),
            pair: lower_operand(pair, inr),
            second: *second,
            line: line_of(span),
        }),
        M::MakeClosure { dest, function, captures, span } => out.push(LirInstr::MakeClosure {
            dest: SlotId(dest.0),
            function: inr.intern(function),
            captures: captures.iter().map(|c| lower_operand(c, inr)).collect(),
            line: line_of(span),
        }),
        M::CallClosure { dest, f, args, span } => out.push(LirInstr::CallClosure {
            dest: SlotId(dest.0),
            f: lower_operand(f, inr),
            args: args.iter().map(|a| lower_operand(a, inr)).collect(),
            line: line_of(span),
        }),
        // 14.2/14.3: tasks and channels — one LIR op per MIR op.
        M::SpawnTask { f, keep_going, span } => out.push(LirInstr::SpawnTask {
            f: lower_operand(f, inr),
            keep_going: *keep_going,
            line: line_of(span),
        }),
        M::DrainTasks { span } => out.push(LirInstr::DrainTasks { line: line_of(span) }),
        M::SendChannel { value, channel, span } => out.push(LirInstr::SendChannel {
            value: lower_operand(value, inr),
            channel: lower_operand(channel, inr),
            line: line_of(span),
        }),
        M::ReceiveChannel { dest, channel, span } => out.push(LirInstr::ReceiveChannel {
            dest: SlotId(dest.0),
            channel: lower_operand(channel, inr),
            line: line_of(span),
        }),
        M::NewChannel { dest, span } => out.push(LirInstr::NewChannel {
            dest: SlotId(dest.0),
            line: line_of(span),
        }),
        M::MapList { dest, list, f, span } => out.push(LirInstr::MapList {
            dest: SlotId(dest.0),
            list: lower_operand(list, inr),
            f: lower_operand(f, inr),
            is_map: true,
            line: line_of(span),
        }),
        M::KeepList { dest, list, f, span } => out.push(LirInstr::MapList {
            dest: SlotId(dest.0),
            list: lower_operand(list, inr),
            f: lower_operand(f, inr),
            is_map: false,
            line: line_of(span),
        }),
        M::CombineList { dest, list, start, f, span } => out.push(LirInstr::CombineList {
            dest: SlotId(dest.0),
            list: lower_operand(list, inr),
            start: lower_operand(start, inr),
            f: lower_operand(f, inr),
            line: line_of(span),
        }),
        M::SplitText { dest, text, sep, span } => out.push(LirInstr::SplitText {
            dest: SlotId(dest.0),
            text: lower_operand(text, inr),
            sep: lower_operand(sep, inr),
            line: line_of(span),
        }),
        M::SortList { dest, list, span } => out.push(LirInstr::SortList {
            dest: SlotId(dest.0),
            list: lower_operand(list, inr),
            line: line_of(span),
        }),
        M::JsonParse { dest, text, span } => out.push(LirInstr::JsonParse {
            dest: SlotId(dest.0),
            text: lower_operand(text, inr),
            line: line_of(span),
        }),
        M::JsonFormat { dest, value, span } => out.push(LirInstr::JsonFormat {
            dest: SlotId(dest.0),
            value: lower_operand(value, inr),
            line: line_of(span),
        }),
        M::FileOp { dest, op, a, b, span } => out.push(LirInstr::FileOp {
            dest: SlotId(dest.0),
            op: match op {
                lagom_mir::FileOp::Read => 0,
                lagom_mir::FileOp::Write => 1,
                lagom_mir::FileOp::Append => 2,
                lagom_mir::FileOp::Delete => 3,
                lagom_mir::FileOp::Exists => 4,
                lagom_mir::FileOp::Size => 5,
            },
            a: lower_operand(a, inr),
            b: b.as_ref().map(|x| lower_operand(x, inr)),
            line: line_of(span),
        }),
        M::NetOp { dest, op, a, b, span } => out.push(LirInstr::NetOp {
            dest: SlotId(dest.0),
            op: match op {
                lagom_mir::NetOp::Listen => 0,
                lagom_mir::NetOp::Port => 1,
                lagom_mir::NetOp::Accept => 2,
                lagom_mir::NetOp::Connect => 3,
                lagom_mir::NetOp::Put => 4,
                lagom_mir::NetOp::Take => 5,
                lagom_mir::NetOp::Close => 6,
            },
            a: lower_operand(a, inr),
            b: b.as_ref().map(|x| lower_operand(x, inr)),
            line: line_of(span),
        }),
    }
}

fn lower_operand(op: &lagom_mir::Operand, inr: &mut Interner) -> LirOperand {
    match op {
        lagom_mir::Operand::Int(v) => LirOperand::Int(*v),
        lagom_mir::Operand::Float(v) => LirOperand::float_bits(*v),
        lagom_mir::Operand::Text(s) => LirOperand::Str(inr.intern(s)),
        lagom_mir::Operand::Bool(b) => LirOperand::Bool(*b),
        lagom_mir::Operand::Nothing => LirOperand::Nothing,
        lagom_mir::Operand::Local(id) => LirOperand::Slot(SlotId(id.0)),
    }
}

/// The `lagom_mir::BinOp` discriminant (the rt's table order).
pub fn binop_discriminant(op: &lagom_mir::BinOp) -> i64 {
    match op {
        lagom_mir::BinOp::Add => 0,
        lagom_mir::BinOp::Sub => 1,
        lagom_mir::BinOp::Mul => 2,
        lagom_mir::BinOp::Div => 3,
        lagom_mir::BinOp::DivEvenly => 4,
        lagom_mir::BinOp::Rem => 5,
        lagom_mir::BinOp::And => 6,
        lagom_mir::BinOp::Or => 7,
        lagom_mir::BinOp::Equal => 8,
        lagom_mir::BinOp::NotEqual => 9,
        lagom_mir::BinOp::Greater => 10,
        lagom_mir::BinOp::Less => 11,
        lagom_mir::BinOp::AtLeast => 12,
        lagom_mir::BinOp::AtMost => 13,
        lagom_mir::BinOp::Contains => 14,
        lagom_mir::BinOp::Max => 15,
        lagom_mir::BinOp::Min => 16,
    }
}

/// The 1-based source line of a span (precomputed — the backend never sees
/// the source text).
fn line_of(span: &lagom_diagnostics::Span) -> i64 {
    // Doc 08: the driver hands the source to the pipeline once; LIR carries
    // line numbers so backends and traps stay source-free. The M0 driver
    // lowers per-function with the source position already baked into spans;
    // the line number is computed here from the *program source* the caller
    // provides through `lower_with_source`.
    line_of_with(span)
}

thread_local! {
    /// The program source for line computation (set once per compilation).
    static SOURCE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Set the source text for line computation (call before `lower`).
pub fn set_source(src: &str) {
    SOURCE.with(|s| *s.borrow_mut() = src.to_string());
}

fn line_of_with(span: &Span) -> i64 {
    SOURCE.with(|s| lagom_mir::line_of(&s.borrow(), span.start) as i64)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Source → LIR through the frozen pipeline (parse → check → HIR → MIR).
    fn to_lir(src: &str) -> LirProgram {
        let (ast, pdiags) = lagom_parser::parse(src);
        assert!(pdiags.is_empty(), "parse errors in test source: {pdiags:?}");
        let checked = lagom_sema::check(&ast, src);
        assert!(
            checked.diags.items.is_empty(),
            "sema errors in test source {src:?}: {:?}",
            checked.diags.items.iter().map(|d| (&d.code, &d.message)).collect::<Vec<_>>()
        );
        let m = lagom_mir::lower(lagom_hir::lower(checked));
        lagom_mir::verify(&m).expect("MIR must verify");
        set_source(src);
        lower(&m, true)
    }

    #[test]
    fn hello_world_lowers_to_slots_and_interned_strings() {
        let lir = to_lir("say \"Hello, world!\"");
        assert_eq!(lir.entry, "main");
        // Function names intern alongside constants (probes and reports use
        // the same pool).
        assert_eq!(lir.strings, vec!["main".to_string(), "Hello, world!".to_string()]);
        let main = &lir.functions[0];
        assert_eq!(main.name, "main");
        assert!(main.ret.is_none());
        // `say` materializes its value into a local, then Say reads it (the
        // call-shape lowering — every say goes through a slot).
        assert!(matches!(
            main.blocks[0].instrs[1],
            LirInstr::Say { value: LirOperand::Slot(_), .. }
        ));
    }

    #[test]
    fn string_interning_is_deduplicated_and_stable() {
        let lir = to_lir("say \"hi\"\nsay \"hi\"");
        // "main" + one deduplicated constant.
        assert_eq!(lir.strings.len(), 2, "the same constant interns once: {:?}", lir.strings);
        let lir = to_lir("say \"a\"\nsay \"b\"");
        assert_eq!(lir.strings, vec!["main".to_string(), "a".to_string(), "b".to_string()]);
    }

    #[test]
    fn bindings_map_to_slots_and_dev_keeps_probes() {
        // Dev builds instrument the MIR (26.5) *before* lowering, so the
        // probes arrive as real MIR instructions.
        let src = "make x equal to 5\nsay x";
        let (ast, _) = lagom_parser::parse(src);
        let checked = lagom_sema::check(&ast, src);
        let mut m = lagom_mir::lower(lagom_hir::lower(checked));
        lagom_mir::instrument(&mut m, lagom_mir::LomConfig::DEV);
        set_source(src);
        let lir = lower(&m, true);
        let main = &lir.functions[0];
        assert!(main.slot_names.iter().any(|n| n.is_some()), "source bindings carry names");
        let has_bind = main
            .blocks
            .iter()
            .any(|b| b.instrs.iter().any(|i| matches!(i, LirInstr::LomBind { .. })));
        assert!(has_bind, "dev lowering keeps EventBind probes");
    }

    #[test]
    fn release_drops_all_probes() {
        let (ast, _) = lagom_parser::parse("make x equal to 5\nsay x");
        let checked = lagom_sema::check(&ast, "make x equal to 5\nsay x");
        let m = lagom_mir::lower(lagom_hir::lower(checked));
        let instrumented = {
            let mut m = m;
            lagom_mir::instrument(&mut m, lagom_mir::LomConfig::DEV);
            m
        };
        set_source("make x equal to 5\nsay x");
        let lir = lower(&instrumented, false);
        let has_probes = lir.functions.iter().any(|f| {
            f.blocks.iter().any(|b| {
                b.instrs.iter().any(|i| {
                    matches!(
                        i,
                        LirInstr::LomBind { .. }
                            | LirInstr::LomEntry { .. }
                            | LirInstr::LomExit { .. }
                            | LirInstr::LomFail { .. }
                    )
                })
            })
        });
        assert!(!has_probes, "release lowering must emit zero LOM probes");
    }

    #[test]
    fn fail_with_without_pad_becomes_return_failed() {
        let lir = to_lir(
            "function risky business\n    can fail\n    fail with \"boom\"\nfunction wrapper\n    attempt risky business if it fails then\n        say problem\n    otherwise\n        say \"no\"\nwrapper",
        );
        let risky = lir.functions.iter().find(|f| f.name == "risky business").unwrap();
        let has_fail = risky.blocks.iter().any(|b| matches!(b.term, LirTerm::ReturnFailed { .. }));
        assert!(has_fail, "`fail with` at a no-pad boundary lowers to ReturnFailed");
        let wrapper = lir.functions.iter().find(|f| f.name == "wrapper").unwrap();
        assert!(
            !wrapper.catch_pads.is_empty(),
            "the attempt's pad survives into LIR"
        );
    }

    #[test]
    fn lines_are_precomputed_from_spans() {
        let lir = to_lir("say 1 divided by 0");
        let main = &lir.functions[0];
        // The division is a Binary; the `say` reads its slot after (the
        // call-shape lowering routes say's value through a local).
        match &main.blocks[0].instrs[0] {
            LirInstr::Binary { line, .. } => assert_eq!(*line, 1, "the trap line is baked in"),
            other => panic!("expected a Binary, got {other:?}"),
        }
        match &main.blocks[0].instrs[1] {
            LirInstr::Say { line, .. } => assert_eq!(*line, 1),
            other => panic!("expected a Say, got {other:?}"),
        }
        let lir = to_lir("say \"a\"\nsay 1 divided by 0");
        // Line 1: say's materialization + Say. Line 2: Binary + Say.
        match &lir.functions[0].blocks[0].instrs[2] {
            LirInstr::Binary { line, .. } => assert_eq!(*line, 2),
            other => panic!("expected a Binary, got {other:?}"),
        }
    }

    #[test]
    fn structs_register_their_field_names() {
        let lir = to_lir("structure player\n    has name of type text\n    has score of type number\n\nmake p equal to a player with name \"bo\" and score 7\nsay name of p");
        assert_eq!(lir.structs.len(), 1);
        assert_eq!(lir.structs[0], ("player".to_string(), vec!["name".to_string(), "score".to_string()]));
    }
}
