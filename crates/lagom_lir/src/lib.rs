// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom LIR (backend-neutral machine shape), M0 subset.
//!
//! Spec anchor: 00 §22.3 (LIR: "backend-neutral machine shape"), §23 (the Cranelift backend consumes LIR), doc 08 (the one-LIR-many-backends rule).
//!
//! The M0 shape is deliberately small: the backend contract is "one LIR op = one lowering decision", never "re-derive semantics":
//!
//! - Slots replace MIR locals: an index into the frame (params first, then locals). The frame is an array of values, every slot always initialized (`nothing` for fall-through paths; the MIR verifier's implicit-return guarantee).
//! - Control flow is explicit: blocks + terminators straight from MIR's CFG (LIR does not re-derive loops or pads).
//! - Everything runtime-shaped is precomputed: interned string constants (addressable in the data section), numeric op discriminants, and the 1-based source line of every span (traps render without touching the source).
//! - The error model is a return flag (13.1): a call site's `failed` boolean drives the branch to the pad; `Fail { catch: None }` becomes `ReturnFailed`; the flag propagates up the frame chain untouched.

use lagom_diagnostics::Span;
use lagom_mir::MirProgram;

// Program structure

#[derive(Debug, Clone)]
pub struct LirProgram {
    pub functions: Vec<LirFunction>,
    /// Interned string constants, in stable order (data-section layout).
    pub strings: Vec<String>,
    /// Structures in declaration order (field registration at program start).
    pub structs: Vec<(String, Vec<String>)>,
    /// 10.4 finalizers: `(class name, deinit function name)` in declaration order: registered with the runtime at program start so objects of the class run the function at their last-reference drop.
    pub deinits: Vec<(String, String)>,
    /// 12.3/10.6: interface → `(class, method callee)` entries, the vtables backing body-side dispatch on constrained parameters.
    pub iface_dispatch: Vec<(String, Vec<(String, String)>)>,
    /// The function name invoked by the entry shim's `lagom_main`.
    pub entry: String,
    /// 17.3: the C-ABI exports, in declaration order.
    /// Codegen emits one wrapper each; `lagom build --library` writes the matching header.
    pub exports: Vec<LirExport>,
}

/// 17.3: the C type an exported signature position carries.
/// The bridge is deliberately small: C's integer, its double, and a NUL-terminated string.
pub use lagom_ast::c_symbol;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportAbi {
    /// `C number`: `int64_t` by value.
    Number,
    /// `C decimal`: `double` by value.
    Decimal,
    /// `C string`: `const char *` in, owned `char *` out.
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
    /// Where a failure raised by an instruction in this block goes.
    pub pad_on_fail: Option<BlockId>,
}

// Operands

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

/// A frame slot index (params first, then locals: the frame layout).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockId(pub usize);

// Instructions: one op per lowering decision

#[derive(Debug, Clone)]
pub enum LirInstr {
    /// `dest = operand` (a binding copy; values deep-clone via `rt_clone`).
    Copy { dest: SlotId, value: LirOperand, span: Span },
    /// `dest = op operand` (op: 0 neg, 1 not).
    Unary { dest: SlotId, op: i64, operand: LirOperand, line: i64 },
    /// `dest = left op right` (op: the `lagom_mir::BinOp` discriminant).
    Binary { dest: SlotId, op: i64, left: LirOperand, right: LirOperand, line: i64 },
    /// `dest = callee(args…)`: a user call; the failed flag is explicit.
    Call { dest: SlotId, callee: String, args: Vec<LirOperand>, line: i64 },
    /// 17.2: a direct C call.
    /// The symbol is extern; the driver links the declared library.
    /// Only C number/C decimal shapes reach LIR (the driver refuses string signatures for the native backend).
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
    /// `dest = iface <I> <m>(receiver, args…)` (12.3/10.6): vtable dispatch on the receiver's runtime class, the native counterpart of the interpreter's `iface_dispatch` lookup.
    /// Failure rides the out triple like [`LirInstr::Call`].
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
    /// `dest = a new Name with field value …` (10.2): an ARC'd reference object: shared by every alias, fields mutable in place (9.3).
    ObjectNew { dest: SlotId, name: StrId, fields: Vec<(StrId, LirOperand)>, line: i64 },
    /// `dest = base.field` (field as an interned name).
    FieldGet { dest: SlotId, base: LirOperand, field: StrId, line: i64 },
    /// `base.field = value`: the base slot receives the rebuilt box.
    FieldSet { base: SlotId, field: StrId, value: LirOperand, line: i64 },
    /// `dest = base[index]`: list index read or map key lookup.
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
    /// `dest = lit₁ val₁ … `: interpolation built by runtime chaining.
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
    /// `check that value`: a failed check crashes with G-4's comparison rendering (has_cmp/cmp_op carry the operands when the checked expression was a comparison).
    Check { value: LirOperand, has_cmp: bool, cmp_op: i64, left: LirOperand, right: LirOperand, line: i64 },

    // M1 (7.12/8.5/11/19.1): one LIR op per MIR op.
    // The lowering decision is already made upstream; these are pure carriers.
    /// `dest = the variant tag of value` (7.12): the variant name as text; `nothing` for the option sentinel.
    VariantTag { dest: SlotId, value: LirOperand, line: i64 },
    /// `dest = pair.first | pair.second`.
    PairGet { dest: SlotId, pair: LirOperand, second: bool, line: i64 },
    /// `dest = closure(function, [captures…])`.
    MakeClosure { dest: SlotId, function: StrId, captures: Vec<LirOperand>, line: i64 },
    /// `dest = f(args…)` applying a closure value (11.1); can fail.
    CallClosure { dest: SlotId, f: LirOperand, args: Vec<LirOperand>, line: i64 },
    /// `start a task` (14.2): enqueue the closure value at `f`.
    SpawnTask { f: LirOperand, keep_going: bool, line: i64 },
    /// `wait for all tasks` / the region's implicit join (14.2).
    DrainTasks { line: i64 },
    /// `send value to channel` (14.3).
    SendChannel { value: LirOperand, channel: LirOperand, line: i64 },
    /// `dest = receive from channel` (14.3); can fail on still-empty.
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
    /// `dest = json from text`; can fail.
    JsonParse { dest: SlotId, text: LirOperand, line: i64 },
    /// `dest = json text from value`; cannot fail.
    JsonFormat { dest: SlotId, value: LirOperand, line: i64 },
    /// File ops (§19.1; op: 0 read, 1 write, 2 append, 3 delete, 4 exists, 5 size).
    /// All but `exists` can fail.
    FileOp { dest: SlotId, op: i64, a: LirOperand, b: Option<LirOperand>, line: i64 },
    /// Network operations (M2: the sockets/HTTP surface; handles are numbers).
    /// `op`: 0 listen, 1 port, 2 accept, 3 connect, 4 put, 5 take, 6 close.
    /// Same arg shape as `FileOp`.
    NetOp { dest: SlotId, op: i64, a: LirOperand, b: Option<LirOperand>, line: i64 },

    // LOM probes (§26.5): dev builds emit these; release builds drop them in this very lowering (the release-identity boundary).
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

// Terminators

#[derive(Debug, Clone)]
pub enum LirTerm {
    Goto(BlockId),
    /// `if cond → then, else otherwise` (a non-boolean condition is a crash inside rt's helper; impossible in checked programs).
    Branch { cond: LirOperand, then: BlockId, otherwise: BlockId },
    Break(BlockId),
    Continue(BlockId),
    /// `gives back value`: `Nothing` for script bodies.
    Return(LirOperand),
    /// `fail with message` with no enclosing pad: propagate the failure to the caller (the failed flag; the message stays in the fail slot).
    ReturnFailed { message: LirOperand, line: i64 },
    /// `fail with message` into this function's pad.
    FailInFrame { message: LirOperand, catch: BlockId },
    /// Unreachable in verified programs (kept for round-trips).
    Unreachable,
}

// The lowering (MIR → LIR)

/// Lower a verified MIR program to LIR.
/// `dev` selects the LOM probe policy (§26.5): dev builds keep the probes, release builds never emit them; the release-identity boundary is this parameter, a compile-time choice.
pub fn lower(prog: &MirProgram, dev: bool) -> LirProgram {
    let mut inr = Interner::new();

    let structs: Vec<(String, Vec<String>)> = prog
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.fields.iter().map(|(n, _)| n.clone()).collect()))
        .collect();

    // S-12/D-32: `test` blocks run on the interpreter backend (`lagom test`), never in native code.
    // LIR carries the script and functions only, so `lagom build`/`lagom run` are unaffected by tests and the entry is always the script body.
    // 17.2: foreign calls lower to direct external calls.
    // The signature is reduced to the one distinction codegen needs: number vs decimal.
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

    // The entry: the script body only.
    // A program with no top-level statements (a library of functions, or tests only) has no script to run; the native binary initializes the runtime and exits 0 (tests stay on the interpreter per S-12).
    // 17.3: exported functions become C wrappers.
    // Sema has already refused anything outside the bridge types, so a missing ABI mapping here is a compiler bug.
    // Fail loudly instead of silently emitting a header and a library that omit a symbol the program declared.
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
            // 12.3/10.6 vtable dispatch: split the `iface <I> <m>` callee into its two names so the runtime lookup has them directly.
            // The method keeps its full multi-word name: 11.3's `give next` and §70's `compare to` are frozen shapes, so a first-word split would truncate the row key on the native path (the interp splits with `split_once`, which already keeps the whole rest).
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

        // LOM probes: dev keeps, release drops (§26.5's boundary)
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

        // M1 instructions: pure carriers (one MIR op = one LIR op)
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
        // 14.2/14.3: tasks and channels, one LIR op per MIR op.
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

/// The 1-based source line of a span (precomputed; the backend never sees the source text).
fn line_of(span: &lagom_diagnostics::Span) -> i64 {
    // Doc 08: the driver hands the source to the pipeline once; LIR carries line numbers so backends and traps stay source-free.
    // The M0 driver lowers per-function with the source position already baked into spans; the line number is computed here from the program source the caller provides through `lower_with_source`.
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

// Tests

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
        // Function names intern alongside constants (probes and reports use the same pool).
        assert_eq!(lir.strings, vec!["main".to_string(), "Hello, world!".to_string()]);
        let main = &lir.functions[0];
        assert_eq!(main.name, "main");
        assert!(main.ret.is_none());
        // `say` materializes its value into a local, then Say reads it (the call-shape lowering: every say goes through a slot).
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
        // Dev builds instrument the MIR (26.5) before lowering, so the probes arrive as real MIR instructions.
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
        // The division is a Binary; the `say` reads its slot after (the call-shape lowering routes say's value through a local).
        match &main.blocks[0].instrs[0] {
            LirInstr::Binary { line, .. } => assert_eq!(*line, 1, "the trap line is baked in"),
            other => panic!("expected a Binary, got {other:?}"),
        }
        match &main.blocks[0].instrs[1] {
            LirInstr::Say { line, .. } => assert_eq!(*line, 1),
            other => panic!("expected a Say, got {other:?}"),
        }
        let lir = to_lir("say \"a\"\nsay 1 divided by 0");
        // Line 1: say's materialization + Say.
        // Line 2: Binary + Say.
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

    // ---- extended lowering coverage ----

    fn fn_named<'a>(lir: &'a LirProgram, name: &str) -> &'a LirFunction {
        lir.functions
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| {
                panic!(
                    "no LIR function named {name}; have {:?}",
                    lir.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
                )
            })
    }

    fn main_fn(lir: &LirProgram) -> &LirFunction {
        fn_named(lir, "main")
    }

    fn has_instr(lir: &LirProgram, f: impl Fn(&LirInstr) -> bool) -> bool {
        lir.functions
            .iter()
            .flat_map(|fun| &fun.blocks)
            .flat_map(|b| &b.instrs)
            .any(|i| f(i))
    }

    fn has_term(lir: &LirProgram, f: impl Fn(&LirTerm) -> bool) -> bool {
        lir.functions
            .iter()
            .flat_map(|fun| &fun.blocks)
            .any(|b| f(&b.term))
    }

    #[test]
    fn all_fourteen_language_binary_ops_get_exact_discriminants_in_order() {
        let lir = to_lir(
            "make a equal to 1 plus 2\n\
             make b equal to 1 minus 2\n\
             make c equal to 1 times 2\n\
             make d equal to 1 divided by 2\n\
             make e equal to 1 divided evenly by 2\n\
             make f equal to 1 remainder of 2\n\
             make g equal to true and false\n\
             make h equal to true or false\n\
             make i equal to 1 is equal to 2\n\
             make j equal to 1 is not equal to 2\n\
             make k equal to 1 is greater than 2\n\
             make l equal to 1 is less than 2\n\
             make m equal to 1 is at least 2\n\
             make n equal to 1 is at most 2\n",
        );
        let ops: Vec<i64> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::Binary { op, .. } => Some(*op),
                _ => None,
            })
            .collect();
        assert_eq!(ops, (0..=13).collect::<Vec<i64>>());
        // And and Or are distinct discriminants (6 and 7), never collapsed.
        assert_ne!(ops[6], ops[7]);
        assert_eq!(ops[6], binop_discriminant(&lagom_mir::BinOp::And));
        assert_eq!(ops[7], binop_discriminant(&lagom_mir::BinOp::Or));
    }

    #[test]
    fn contains_bigger_and_smaller_use_discriminants_14_15_16() {
        let lir = to_lir(
            "use math\n\
             make c equal to contains \"hello\" and \"ell\"\n\
             make big equal to bigger of 1 and 2\n\
             make small equal to smaller of 1 and 2\n",
        );
        let ops: Vec<i64> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::Binary { op, .. } => Some(*op),
                _ => None,
            })
            .collect();
        assert_eq!(ops, vec![14, 15, 16]);
    }

    #[test]
    fn unary_neg_and_not_lower_to_different_codes() {
        let lir = to_lir("make a equal to -5\nmake b equal to not false\n");
        let unaries: Vec<(i64, i64)> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::Unary { op, line, .. } => Some((*op, *line)),
                _ => None,
            })
            .collect();
        assert_eq!(unaries, vec![(0, 1), (1, 2)]);
    }

    #[test]
    fn conversions_lower_to_expected_conv_codes() {
        let lir = to_lir(
            "attempt number from \"42\" if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   say result\n\
             attempt decimal from \"1.5\" if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   say result\n\
             say text from 12\n",
        );
        let convs: Vec<i64> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::Convert { conv, .. } => Some(*conv),
                _ => None,
            })
            .collect();
        assert_eq!(convs, vec![0, 1, 2]);
    }

    #[test]
    fn text_and_math_ops_lower_to_expected_codes_and_lines() {
        let lir = to_lir(
            "use math\n\
             say uppercase of \"a\"\n\
             say lowercase of \"A\"\n\
             say trim of \" x \"\n\
             say square root of 9\n\
             say floor of 1.5\n",
        );
        let texts: Vec<(i64, i64)> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::TextOp { op, line, .. } => Some((*op, *line)),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec![(0, 2), (1, 3), (2, 4)]);
        let maths: Vec<(i64, i64)> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::MathOp { op, line, .. } => Some((*op, *line)),
                _ => None,
            })
            .collect();
        assert_eq!(maths, vec![(0, 5), (1, 6)]);
    }

    #[test]
    fn file_ops_lower_their_codes_and_keep_the_optional_second_operand() {
        let lir = to_lir(
            "use files\n\
             attempt open file at \"data.txt\" if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   say result\n\
             attempt write file \"hi\" at \"out.txt\" if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   say result\n\
             attempt append file \"more\" at \"out.txt\" if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   say result\n\
             attempt delete file at \"out.txt\" if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   say result\n\
             make p equal to \"out.txt\"\n\
             make here equal to file exists at p\n\
             make big equal to file size at p\n\
             say here\n\
             say big\n",
        );
        let ops: Vec<(i64, bool)> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::FileOp { op, b, .. } => Some((*op, b.is_some())),
                _ => None,
            })
            .collect();
        assert_eq!(
            ops,
            vec![(0, false), (1, true), (2, true), (3, false), (4, false), (5, false)],
            "read, write, append, delete, exists, size; only write/append carry the path as b"
        );
    }

    #[test]
    fn net_ops_lower_all_seven_codes() {
        let lir = to_lir(
            "attempt open listener at 8093 if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   make listener equal to result\n\
             \x20   attempt expect connection from listener if it fails then\n\
             \x20       say problem\n\
             \x20   otherwise\n\
             \x20       make connection equal to result\n\
             \x20       attempt open connection at 8093 to \"localhost\" if it fails then\n\
             \x20           say problem\n\
             \x20       otherwise\n\
             \x20           attempt put \"GET /\" at connection if it fails then\n\
             \x20               say problem\n\
             \x20           otherwise\n\
             \x20               attempt take from connection if it fails then\n\
             \x20                   say problem\n\
             \x20               otherwise\n\
             \x20                   say port of listener\n\
             \x20                   close connection\n\
             \x20                   close listener\n",
        );
        let ops: Vec<i64> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::NetOp { op, .. } => Some(*op),
                _ => None,
            })
            .collect();
        assert_eq!(
            ops,
            vec![0, 2, 3, 4, 5, 1, 6, 6],
            "listen, accept, connect, put, take, port, close, close"
        );
        let mut sorted = ops.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted, vec![0, 1, 2, 3, 4, 5, 6], "all seven net op codes lower");
    }

    #[test]
    fn foreign_calls_carry_symbol_and_argument_and_return_flags() {
        let lir = to_lir(
            "from the C library \"libm\"\n\
             \x20   function twice\n\
             \x20       takes a C number called n\n\
             \x20       returns a C number\n\
             \x20   function scale\n\
             \x20       takes a C decimal called x\n\
             \x20       returns a C decimal\n\
             \x20   function strlen\n\
             \x20       takes a C string called s\n\
             \x20       returns a C number\n\
             \x20   function label\n\
             \x20       takes a C number called n\n\
             \x20       returns a C string\n\
             unsafe because calling C to exercise every bridge shape\n\
             \x20   say twice 2\n\
             \x20   say scale 1.5\n\
             \x20   say strlen \"abc\"\n\
             \x20   say label 1\n",
        );
        let calls: Vec<(String, Vec<bool>, Vec<bool>, bool, bool)> = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::CallForeign {
                    symbol,
                    arg_decimals,
                    arg_strings,
                    ret_decimal,
                    ret_string,
                    ..
                } => Some((
                    symbol.clone(),
                    arg_decimals.clone(),
                    arg_strings.clone(),
                    *ret_decimal,
                    *ret_string,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            vec![
                ("twice".to_string(), vec![false], vec![false], false, false),
                ("scale".to_string(), vec![true], vec![false], true, false),
                ("strlen".to_string(), vec![false], vec![true], false, false),
                ("label".to_string(), vec![false], vec![false], false, true),
            ]
        );
    }

    #[test]
    fn interface_dispatch_calls_lower_to_call_iface_and_keep_full_method_names() {
        let lir = to_lir(
            "interface printable\n\
             \x20   can print\n\
             class card does printable\n\
             \x20   has rank of type number\n\
             \x20   can print\n\
             \x20       say rank of myself\n\
             function show\n\
             \x20   takes anything that does printable called value\n\
             \x20   print of value\n",
        );
        let show = fn_named(&lir, "show");
        let found = show
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .find_map(|i| match i {
                LirInstr::CallIface { iface, method, args, .. } => {
                    Some((iface.clone(), method.clone(), args.len()))
                }
                _ => None,
            });
        assert_eq!(found, Some(("printable".to_string(), "print".to_string(), 1)));

        // The iterable loop polls `iface iterable give next`: the multi-word method must survive intact.
        let lir = to_lir(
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
        let found = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .find_map(|i| match i {
                LirInstr::CallIface { iface, method, .. } => {
                    Some((iface.clone(), method.clone()))
                }
                _ => None,
            });
        assert_eq!(
            found,
            Some(("iterable".to_string(), "give next".to_string())),
            "the whole method name after `iface iterable` is kept"
        );
    }

    #[test]
    fn exported_functions_become_lir_exports_in_declaration_order() {
        let lir = to_lir(
            "export function add two\n\
             \x20   takes a C number called a\n\
             \x20   takes a C number called b\n\
             \x20   returns a C number\n\
             \x20   gives back a plus b\n\
             export function scale\n\
             \x20   takes a C decimal called x\n\
             \x20   returns a C decimal\n\
             \x20   gives back x\n\
             function helper\n\
             \x20   takes number called n\n\
             \x20   returns number\n\
             \x20   gives back n\n",
        );
        assert_eq!(lir.exports.len(), 2);
        let first = &lir.exports[0];
        assert_eq!(first.function, "add two");
        assert_eq!(first.symbol, "add_two", "the C symbol joins name words with underscores");
        assert_eq!(first.params, vec![ExportAbi::Number, ExportAbi::Number]);
        assert_eq!(first.ret, ExportAbi::Number);
        let second = &lir.exports[1];
        assert_eq!(second.function, "scale");
        assert_eq!(second.symbol, "scale");
        assert_eq!(second.params, vec![ExportAbi::Decimal]);
        assert_eq!(second.ret, ExportAbi::Decimal);
    }

    #[test]
    fn deinits_and_iface_dispatch_tables_pass_through() {
        let lir = to_lir(
            "interface printable\n\
             \x20   can print\n\
             class card does printable\n\
             \x20   can print\n\
             \x20       say \"card\"\n\
             class doc\n\
             \x20   before last reference disappears\n\
             \x20       say \"bye\"\n\
             make v equal to a new card\n\
             make d equal to a new doc\n",
        );
        assert_eq!(lir.deinits, vec![("doc".to_string(), "deinit doc".to_string())]);
        assert!(fn_named(&lir, "deinit doc").blocks.len() >= 1);
        assert!(
            lir.iface_dispatch
                .iter()
                .any(|(name, table)| name == "printable"
                    && table.contains(&("card".to_string(), "method card print".to_string()))),
            "iface_dispatch: {:?}",
            lir.iface_dispatch
        );
        assert!(lir.iface_dispatch.iter().any(|(name, _)| name == "iterable"));
    }

    #[test]
    fn entry_is_main_for_scripts_and_empty_for_libraries_and_test_only_files() {
        let script = to_lir("say 1\n");
        assert_eq!(script.entry, "main");
        assert_eq!(script.functions.len(), 1);
        assert_eq!(script.functions[0].name, "main");

        let library = to_lir(
            "function double\n\
             \x20   takes number called n\n\
             \x20   returns a number\n\
             \x20   gives back n times 2\n",
        );
        assert_eq!(library.entry, "");
        assert_eq!(library.functions[0].name, "double");
        assert!(
            library
                .functions
                .iter()
                .all(|f| f.name == "double" || f.name.starts_with("%lambda")),
            "a library carries its functions plus synthetic forwarding closures: {:?}",
            library.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
        );

        let test_only = to_lir("test \"t\"\n    check that true\n");
        assert_eq!(test_only.entry, "");
        assert!(test_only.functions.is_empty(), "test blocks never reach native LIR");

        let with_comptime = to_lir(
            "at compile time\n\
             \x20   make x equal to 1\n\
             \n\
             say x\n",
        );
        assert_eq!(with_comptime.entry, "main");
        assert_eq!(
            with_comptime.functions.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            vec!["main"],
            "the comptime body is evaluated before LIR and emitted as no function"
        );
    }

    #[test]
    fn attempts_lower_catch_pads_pad_on_fail_and_named_message_slots() {
        let lir = to_lir(
            "function parse\n\
             \x20   takes text called s\n\
             \x20   returns a number\n\
             \x20   can fail\n\
             \x20   attempt number from s if it fails then\n\
             \x20       gives back 0\n\
             \x20   otherwise\n\
             \x20       gives back result\n",
        );
        let parse = fn_named(&lir, "parse");
        assert!(parse.can_fail);
        assert_eq!(parse.params, 1);
        assert!(parse.ret.is_some());
        assert_eq!(parse.slot_names.len(), parse.slots);
        assert_eq!(parse.catch_pads.len(), 1);
        let (pad_block, slot) = parse.catch_pads[0];
        assert!(pad_block.0 < parse.blocks.len());
        assert!(slot.0 < parse.slots);
        let name_id = parse.slot_names[slot.0].expect("pad message slot keeps its source name");
        assert_eq!(lir.strings[name_id.0], "problem");
        // The parameter `s` keeps its name.
        let s_id = parse.slot_names[0].expect("parameter slot is named");
        assert_eq!(lir.strings[s_id.0], "s");
        assert!(
            parse.blocks.iter().any(|b| b.pad_on_fail == Some(pad_block)),
            "the try block routes instruction failures to the catch pad"
        );
    }

    #[test]
    fn slot_names_mark_source_bindings_and_leave_temporaries_unnamed() {
        let lir = to_lir(
            "function f\n\
             \x20   takes number called n\n\
             \x20   returns a number\n\
             \x20   gives back n plus 1\n",
        );
        let f = fn_named(&lir, "f");
        assert_eq!(lir.strings[f.name_id.0], "f");
        assert_eq!(f.slot_names.len(), f.slots);
        let n_id = f.slot_names[0].expect("parameter n is a source binding");
        assert_eq!(lir.strings[n_id.0], "n");
        assert!(
            f.slot_names.iter().any(|n| n.is_none()),
            "temporaries stay unnamed: {:?}",
            f.slot_names
        );
    }

    #[test]
    fn format_lowering_interleaves_interned_literals_and_value_slots() {
        let lir = to_lir("make n equal to 2\nsay \"a{n}b\"\n");
        let format = main_fn(&lir)
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .find(|i| matches!(i, LirInstr::Format { .. }))
            .expect("a Format instruction");
        match format {
            LirInstr::Format { parts, line, .. } => {
                assert_eq!(*line, 2);
                assert_eq!(parts.len(), 3);
                match &parts[0] {
                    FormatPart::Lit(id) => assert_eq!(lir.strings[id.0], "a"),
                    other => panic!("{other:?}"),
                }
                match &parts[1] {
                    FormatPart::Value(LirOperand::Slot(_)) => {}
                    other => panic!("expected a slot value part, got {other:?}"),
                }
                match &parts[2] {
                    FormatPart::Lit(id) => assert_eq!(lir.strings[id.0], "b"),
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn structs_objects_fields_collections_and_patterns_emit_their_own_instrs() {
        let lir = to_lir(
            "kind shape\n\
             \x20   is a circle with radius of type number\n\
             \x20   is a blank\n\
             structure point\n\
             \x20   has x of type number\n\
             \x20   has y of type number\n\
             class box\n\
             \x20   has count of type number\n\
             \x20   can reset\n\
             \x20       set count of myself to 0\n\
             make p equal to a point with x 1 and y 2\n\
             make s equal to a circle with radius 2\n\
             match s\n\
             \x20   when a circle with radius r\n\
             \x20       say r\n\
             \x20   when blank\n\
             \x20       say \"blank\"\n\
             make pr equal to a pair of 1 and \"two\"\n\
             match pr\n\
             \x20   when a pair of left and right\n\
             \x20       say left\n\
             \x20   otherwise\n\
             \x20       say \"no\"\n\
             make changing xs equal to a list of 1, 2\n\
             set xs at 0 to 9\n\
             say xs at 1\n\
             make m equal to a map from \"a\" to 1\n\
             say m at \"a\"\n\
             repeat for each entry in m\n\
             \x20   say entry\n\
             make b equal to a new box with count 2\n\
             reset b\n\
             say count of b\n\
             say x of p\n",
        );
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::StructNew { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::ObjectNew { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::FieldGet { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::FieldSet { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::ListNew { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::MapNew { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::PairNew { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::IndexGet { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::IndexSet { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::MapEntryAt { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::PairGet { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::VariantTag { .. })));

        // Spot-check field names and object names are interned into the pool.
        let field_set = lir
            .functions
            .iter()
            .flat_map(|f| &f.blocks)
            .flat_map(|b| &b.instrs)
            .find_map(|i| match i {
                LirInstr::FieldSet { field, .. } => Some(*field),
                _ => None,
            })
            .expect("FieldSet");
        assert_eq!(lir.strings[field_set.0], "count");
        let object_new = lir
            .functions
            .iter()
            .flat_map(|f| &f.blocks)
            .flat_map(|b| &b.instrs)
            .find_map(|i| match i {
                LirInstr::ObjectNew { name, .. } => Some(*name),
                _ => None,
            })
            .expect("ObjectNew");
        assert_eq!(lir.strings[object_new.0], "box");
    }

    #[test]
    fn closures_combinators_and_builtin_ops_emit_their_instructions() {
        let lir = to_lir(
            "use json\n\
             make ys equal to map a list of 1, 2 using taking n giving back n times 2\n\
             make zs equal to keep a list of 1, 2 where it is greater than 1\n\
             make total equal to combine a list of 1, 2 with start 0 using start plus it\n\
             make parts equal to split \"a,b\" and \",\"\n\
             make joined equal to join parts\n\
             make ordered equal to sort a list of 2, 1\n\
             make ell inside equal to contains \"hello\" and \"ell\"\n\
             make first one equal to first of parts\n\
             make count equal to size of parts\n\
             make roll equal to random from 1 to 6\n\
             make data equal to a map from \"a\" to 1\n\
             say json text from data\n\
             attempt json from \"[1, 2]\" if it fails then\n\
             \x20   say problem\n\
             otherwise\n\
             \x20   say result\n\
             make triple equal to a function taking n\n\
             \x20   gives back n times 3\n\
             say triple of 4\n",
        );
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::MakeClosure { .. })));
        assert!(
            has_instr(&lir, |i| matches!(i, LirInstr::CallClosure { .. })),
            "triple of 4 applies the closure via CallClosure"
        );
        let maps: Vec<bool> = lir
            .functions
            .iter()
            .flat_map(|f| &f.blocks)
            .flat_map(|b| &b.instrs)
            .filter_map(|i| match i {
                LirInstr::MapList { is_map, .. } => Some(*is_map),
                _ => None,
            })
            .collect();
        assert!(maps.contains(&true), "map combinator: {maps:?}");
        assert!(maps.contains(&false), "keep combinator: {maps:?}");
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::CombineList { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::SplitText { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::Join { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::SortList { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::FirstOf { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::SizeOf { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::Random { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::JsonFormat { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::JsonParse { .. })));
    }

    #[test]
    fn tasks_and_channels_lower_to_their_instruction_codes() {
        let lir = to_lir(
            "make inbox equal to a channel of text\n\
             start a task\n\
             \x20   send \"one\" to inbox\n\
             start a task keep going\n\
             \x20   send \"two\" to inbox\n\
             wait for all tasks\n\
             say receive from inbox\n",
        );
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::NewChannel { .. })));
        assert_eq!(
            lir.functions
                .iter()
                .flat_map(|f| &f.blocks)
                .flat_map(|b| &b.instrs)
                .filter(|i| matches!(i, LirInstr::SendChannel { .. }))
                .count(),
            2
        );
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::ReceiveChannel { .. })));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::DrainTasks { .. })));
        let keeps: Vec<bool> = lir
            .functions
            .iter()
            .flat_map(|f| &f.blocks)
            .flat_map(|b| &b.instrs)
            .filter_map(|i| match i {
                LirInstr::SpawnTask { keep_going, .. } => Some(*keep_going),
                _ => None,
            })
            .collect();
        assert_eq!(keeps, vec![false, true], "spawn flags stay distinct");
    }

    #[test]
    fn ask_and_user_function_calls_lower_to_ask_and_call_with_lines() {
        let lir = to_lir(
            "function double\n\
             \x20   takes number called n\n\
             \x20   returns a number\n\
             \x20   gives back n times 2\n\
             make name equal to ask \"who?\"\n\
             say double (size of name)\n",
        );
        let main = main_fn(&lir);
        let ask = main
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .find_map(|i| match i {
                LirInstr::Ask { line, question, .. } => Some((*line, matches!(question, LirOperand::Str(_)))),
                _ => None,
            });
        assert_eq!(ask, Some((5, true)));
        let call = main
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .find_map(|i| match i {
                LirInstr::Call { callee, line, .. } if callee == "double" => Some(*line),
                _ => None,
            });
        assert_eq!(call, Some(6));
        assert!(has_instr(&lir, |i| matches!(i, LirInstr::SizeOf { .. })));
    }

    #[test]
    fn control_flow_and_failure_terms_lower_to_every_terminator_shape() {
        let lir = to_lir(
            "function risky\n\
             \x20   takes number called n\n\
             \x20   returns a number\n\
             \x20   can fail\n\
             \x20   if n is less than 0\n\
             \x20       fail with \"negative\"\n\
             \x20   gives back n\n\
             function work\n\
             \x20   takes number called n\n\
             \x20   returns a number\n\
             \x20   if n is equal to 0\n\
             \x20       gives back 1\n\
             \x20   repeat 3 times\n\
             \x20       if n is equal to 1\n\
             \x20           stop\n\
             \x20       next\n\
             \x20   attempt risky n if it fails then\n\
             \x20       gives back 0\n\
             \x20   otherwise\n\
             \x20       gives back result\n",
        );
        assert!(has_term(&lir, |t| matches!(t, LirTerm::Goto(_))));
        assert!(has_term(&lir, |t| matches!(t, LirTerm::Branch { .. })));
        assert!(has_term(&lir, |t| matches!(t, LirTerm::Break(_))));
        assert!(has_term(&lir, |t| matches!(t, LirTerm::Continue(_))));
        assert!(has_term(&lir, |t| matches!(t, LirTerm::Return(_))));
        assert!(has_term(&lir, |t| matches!(t, LirTerm::ReturnFailed { .. })));
        let risky = fn_named(&lir, "risky");
        let failed = risky
            .blocks
            .iter()
            .find_map(|b| match &b.term {
                LirTerm::ReturnFailed { message, line } => Some((message.clone(), *line)),
                _ => None,
            })
            .expect("fail with at a function boundary becomes ReturnFailed");
        assert_eq!(failed.1, 6, "the line of fail with is baked in");
        assert!(matches!(failed.0, LirOperand::Slot(_) | LirOperand::Str(_)));
    }

    #[test]
    fn lom_probes_keep_all_four_probe_kinds_with_sites_in_dev_and_vanish_in_release() {
        let src = "make x equal to 1\n\
                   make y equal to x plus 1\n\
                   function twice\n\
                   \x20   takes number called n\n\
                   \x20   returns a number\n\
                   \x20   gives back n times 2\n\
                   function risky\n\
                   \x20   can fail\n\
                   \x20   fail with \"boom\"\n\
                   say twice y\n";
        let (ast, pdiags) = lagom_parser::parse(src);
        assert!(pdiags.is_empty(), "{pdiags:?}");
        let checked = lagom_sema::check(&ast, src);
        assert!(checked.diags.items.is_empty(), "{:?}", checked.diags.items);
        let mut m = lagom_mir::lower(lagom_hir::lower(checked));
        lagom_mir::verify(&m).expect("MIR verifies");
        lagom_mir::instrument(&mut m, lagom_mir::LomConfig::DEV);
        set_source(src);
        let lir = lower(&m, true);

        let main = main_fn(&lir);
        let binds: Vec<(String, i64)> = main
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter_map(|i| match i {
                LirInstr::LomBind { name, site, .. } => {
                    Some((lir.strings[name.0].clone(), *site))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            binds,
            vec![("x".to_string(), 0), ("y".to_string(), 18)],
            "binding probes keep the binding's source byte offset"
        );
        assert!(
            !main.blocks.iter().flat_map(|b| b.instrs.iter()).any(|i| matches!(
                i,
                LirInstr::LomEntry { .. } | LirInstr::LomExit { .. }
            )),
            "the script entry gets no entry/exit probes"
        );

        let twice = fn_named(&lir, "twice");
        let entry = twice
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .find_map(|i| match i {
                LirInstr::LomEntry { function, args } => Some((*function, args.clone())),
                _ => None,
            })
            .expect("LomEntry in twice");
        assert_eq!(lir.strings[entry.0.0], "twice");
        assert_eq!(entry.1.len(), 1);
        assert_eq!(lir.strings[entry.1[0].0 .0], "n");
        assert!(matches!(entry.1[0].1, LirOperand::Slot(_)));
        assert!(twice
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .any(|i| matches!(i, LirInstr::LomExit { .. })));

        let risky = fn_named(&lir, "risky");
        assert!(risky
            .blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .any(|i| matches!(i, LirInstr::LomFail { .. })));

        // Release lowering drops every probe kind from the same instrumented program.
        let release = lower(&m, false);
        assert!(!has_instr(&release, |i| matches!(
            i,
            LirInstr::LomEntry { .. }
                | LirInstr::LomExit { .. }
                | LirInstr::LomBind { .. }
                | LirInstr::LomFail { .. }
        )));
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;
    use lagom_diagnostics::Span;
    use lagom_mir::{
        BinOp as MirBinOp, Block, BlockId as MirBlockId, Capability, Instr as MirInstr,
        Local, MirFunction, MirItem, MirProgram, Operand, Term, Type,
    };
    use std::collections::HashSet;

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

    fn mir_function(
        name: &str,
        blocks: Vec<Block>,
        locals: Vec<Local>,
        ret: Option<Type>,
        can_fail: bool,
        is_entry: bool,
    ) -> MirFunction {
        MirFunction {
            name: name.to_string(),
            name_span: Span::new(0, 1),
            params: Vec::new(),
            ret,
            can_fail,
            exported: false,
            capabilities: if can_fail { vec![Capability::Fail] } else { Vec::new() },
            locals,
            blocks,
            catch_pads: Vec::new(),
            is_entry,
            span: Span::new(0, 1),
        }
    }

    fn mir_program(items: Vec<MirItem>) -> MirProgram {
        MirProgram {
            items,
            structs: Vec::new(),
            deinits: Vec::new(),
            iface_dispatch: Vec::new(),
            kinds: Vec::new(),
            foreign: Vec::new(),
        }
    }

    fn block(id: usize, instrs: Vec<MirInstr>, term: Term, pad_on_fail: Option<MirBlockId>) -> Block {
        Block {
            id: MirBlockId(id),
            label: format!("b{id}"),
            instrs,
            term,
            pad_on_fail,
        }
    }

    #[test]
    fn binop_discriminant_covers_all_seventeen_variants_with_unique_values() {
        let cases = [
            (MirBinOp::Add, 0),
            (MirBinOp::Sub, 1),
            (MirBinOp::Mul, 2),
            (MirBinOp::Div, 3),
            (MirBinOp::DivEvenly, 4),
            (MirBinOp::Rem, 5),
            (MirBinOp::And, 6),
            (MirBinOp::Or, 7),
            (MirBinOp::Equal, 8),
            (MirBinOp::NotEqual, 9),
            (MirBinOp::Greater, 10),
            (MirBinOp::Less, 11),
            (MirBinOp::AtLeast, 12),
            (MirBinOp::AtMost, 13),
            (MirBinOp::Contains, 14),
            (MirBinOp::Max, 15),
            (MirBinOp::Min, 16),
        ];
        assert_eq!(cases.len(), 17);
        let mut seen = HashSet::new();
        for (op, want) in cases {
            assert_eq!(binop_discriminant(&op), want, "discriminant for {op:?}");
            assert!(seen.insert(want), "discriminant {want} is duplicated");
        }
        assert_eq!(seen.len(), 17);
    }

    #[test]
    fn export_abi_c_type_uses_param_and_return_spellings() {
        assert_eq!(ExportAbi::Number.c_type(true), "int64_t");
        assert_eq!(ExportAbi::Number.c_type(false), "int64_t");
        assert_eq!(ExportAbi::Decimal.c_type(true), "double");
        assert_eq!(ExportAbi::Decimal.c_type(false), "double");
        assert_eq!(ExportAbi::Text.c_type(true), "const char *");
        assert_eq!(ExportAbi::Text.c_type(false), "char *");
    }

    #[test]
    fn export_abi_helper_maps_only_c_bridge_types() {
        assert_eq!(export_abi(&Type::CNumber), Some(ExportAbi::Number));
        assert_eq!(export_abi(&Type::CDecimal), Some(ExportAbi::Decimal));
        assert_eq!(export_abi(&Type::CString), Some(ExportAbi::Text));
        assert_eq!(export_abi(&Type::Number), None);
        assert_eq!(export_abi(&Type::Decimal), None);
        assert_eq!(export_abi(&Type::Text), None);
        assert_eq!(export_abi(&Type::Boolean), None);
        assert_eq!(export_abi(&Type::List(Box::new(Type::CNumber))), None);
        assert_eq!(export_abi(&Type::Error), None);
    }

    #[test]
    fn float_bits_encodes_ieee_754_bits() {
        for d in [0.0_f64, -0.0, 1.5, -2.25, 1e300, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                LirOperand::float_bits(d),
                LirOperand::FloatBits(d.to_bits() as i64),
                "bits for {d}"
            );
        }
        let nan = LirOperand::float_bits(f64::NAN);
        match nan {
            LirOperand::FloatBits(bits) => {
                let bits = bits as u64;
                assert!(f64::from_bits(bits).is_nan());
                assert_ne!(bits & 0x7ff0_0000_0000_0000, 0, "exponent is all ones");
            }
            other => panic!("{other:?}"),
        }
        // Distinct decimals produce distinct bit patterns.
        assert_ne!(LirOperand::float_bits(1.5), LirOperand::float_bits(2.5));
        assert_eq!(LirOperand::float_bits(1.5), LirOperand::float_bits(1.5));
    }

    #[test]
    fn string_offset_sums_lengths_plus_nul_terminators() {
        let lir = to_lir("say \"hello\"\nsay \"\"\nsay \"x\"\n");
        // Strings: "main", "hello", "", "x" (in first-seen order).
        assert_eq!(lir.strings, vec!["main", "hello", "", "x"]);
        assert_eq!(lir.string_offset(StrId(0)), 0);
        assert_eq!(lir.string_offset(StrId(1)), 5);
        assert_eq!(lir.string_offset(StrId(2)), 5 + 6);
        assert_eq!(lir.string_offset(StrId(3)), 5 + 6 + 1);
    }

    #[test]
    fn interner_deduplicates_and_keeps_first_seen_order() {
        let mut inr = Interner::new();
        assert_eq!(inr.intern("a"), StrId(0));
        assert_eq!(inr.intern("b"), StrId(1));
        assert_eq!(inr.intern("a"), StrId(0), "repeat returns the existing id");
        assert_eq!(inr.intern("c"), StrId(2));
        assert_eq!(inr.intern("b"), StrId(1));
        assert_eq!(inr.strings, vec!["a".to_string(), "b".to_string(), "c".to_string()]);
    }

    #[test]
    fn every_mir_terminator_lowers_to_its_lir_counterpart() {
        let terms = vec![
            block(0, vec![], Term::Goto(MirBlockId(1)), None),
            block(
                1,
                vec![],
                Term::Branch { cond: Operand::Bool(true), then: MirBlockId(2), otherwise: MirBlockId(3) },
                None,
            ),
            block(2, vec![], Term::Break { target: MirBlockId(0) }, None),
            block(3, vec![], Term::Continue { target: MirBlockId(1) }, None),
            block(4, vec![], Term::Return { value: Operand::Int(7) }, None),
            block(
                5,
                vec![],
                Term::Fail { message: Operand::Text("boom".into()), catch: None, span: Span::new(0, 2) },
                Some(MirBlockId(6)),
            ),
            block(
                6,
                vec![],
                Term::Fail { message: Operand::Text("caught".into()), catch: Some(MirBlockId(5)), span: Span::new(0, 2) },
                None,
            ),
            block(7, vec![], Term::Unreachable, None),
        ];
        let f = mir_function(
            "terms",
            terms,
            Vec::new(),
            Some(Type::Number),
            true,
            false,
        );
        set_source("say 1\n");
        let lir = lower(&mir_program(vec![MirItem::Function(f)]), true);
        let lf = &lir.functions[0];
        assert_eq!(lf.blocks.len(), 8);
        assert!(matches!(lf.blocks[0].term, LirTerm::Goto(super::BlockId(1))));
        match &lf.blocks[1].term {
            LirTerm::Branch { cond, then, otherwise } => {
                assert_eq!(*cond, LirOperand::Bool(true));
                assert_eq!(*then, super::BlockId(2));
                assert_eq!(*otherwise, super::BlockId(3));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(lf.blocks[2].term, LirTerm::Break(super::BlockId(0))));
        assert!(matches!(lf.blocks[3].term, LirTerm::Continue(super::BlockId(1))));
        match &lf.blocks[4].term {
            LirTerm::Return(v) => assert_eq!(*v, LirOperand::Int(7)),
            other => panic!("{other:?}"),
        }
        match &lf.blocks[5].term {
            LirTerm::ReturnFailed { message, line } => {
                match message {
                    LirOperand::Str(id) => assert_eq!(lir.strings[id.0], "boom"),
                    other => panic!("{other:?}"),
                }
                assert_eq!(*line, 1);
            }
            other => panic!("{other:?}"),
        }
        match &lf.blocks[6].term {
            LirTerm::FailInFrame { message, catch } => {
                match message {
                    LirOperand::Str(id) => assert_eq!(lir.strings[id.0], "caught"),
                    other => panic!("{other:?}"),
                }
                assert_eq!(*catch, super::BlockId(5));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(lf.blocks[7].term, LirTerm::Unreachable));
        assert_eq!(lf.blocks[5].pad_on_fail, Some(super::BlockId(6)));
        assert_eq!(lf.can_fail, true);
        assert!(lf.ret.is_some());
    }

    #[test]
    fn check_instruction_lowers_with_and_without_comparison_operands() {
        let checks = vec![
            MirInstr::Check {
                value: Operand::Bool(false),
                cmp: Some((MirBinOp::Equal, Operand::Int(1), Operand::Int(2))),
                context: vec![("n".to_string(), Operand::Int(3))],
                span: Span::new(0, 1),
            },
            MirInstr::Check {
                value: Operand::Bool(true),
                cmp: Some((MirBinOp::NotEqual, Operand::Int(4), Operand::Int(5))),
                context: Vec::new(),
                span: Span::new(0, 1),
            },
            MirInstr::Check {
                value: Operand::Bool(true),
                cmp: None,
                context: Vec::new(),
                span: Span::new(0, 1),
            },
        ];
        let blocks = vec![block(
            0,
            checks,
            Term::Return { value: Operand::Nothing },
            None,
        )];
        let f = mir_function("main", blocks, Vec::new(), None, false, true);
        set_source("test\n");
        let lir = lower(&mir_program(vec![MirItem::Main(f)]), true);
        assert_eq!(lir.entry, "main");
        let lf = &lir.functions[0];
        let lowered: Vec<&LirInstr> = lf.blocks[0].instrs.iter().collect();
        assert_eq!(lowered.len(), 3);
        match lowered[0] {
            LirInstr::Check { value, has_cmp, cmp_op, left, right, .. } => {
                assert_eq!(*value, LirOperand::Bool(false));
                assert!(*has_cmp);
                assert_eq!(*cmp_op, 8, "Equal discriminant");
                assert_eq!(*left, LirOperand::Int(1));
                assert_eq!(*right, LirOperand::Int(2));
            }
            other => panic!("{other:?}"),
        }
        match lowered[1] {
            LirInstr::Check { has_cmp, cmp_op, left, right, .. } => {
                assert!(*has_cmp);
                assert_eq!(*cmp_op, 9, "NotEqual discriminant");
                assert_eq!(*left, LirOperand::Int(4));
                assert_eq!(*right, LirOperand::Int(5));
            }
            other => panic!("{other:?}"),
        }
        match lowered[2] {
            LirInstr::Check { has_cmp, cmp_op, left, right, .. } => {
                assert!(!*has_cmp);
                assert_eq!(*cmp_op, 0);
                assert_eq!(*left, LirOperand::Nothing);
                assert_eq!(*right, LirOperand::Nothing);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn lowered_operands_preserve_all_immediate_shapes() {
        // A direct MIR function with each immediate operand shape, lowered to LIR.
        let locals = vec![Local {
            name: "count".to_string(),
            ty: Type::Number,
            mutable: false,
            span: Span::new(0, 1),
        }];
        let blocks = vec![block(
            0,
            vec![
                MirInstr::Copy { dest: lagom_mir::LocalId(0), value: Operand::Int(5), span: Span::new(0, 1) },
                MirInstr::Copy { dest: lagom_mir::LocalId(0), value: Operand::Float(2.5), span: Span::new(0, 1) },
                MirInstr::Copy { dest: lagom_mir::LocalId(0), value: Operand::Text("txt".into()), span: Span::new(0, 1) },
                MirInstr::Copy { dest: lagom_mir::LocalId(0), value: Operand::Bool(true), span: Span::new(0, 1) },
                MirInstr::Copy { dest: lagom_mir::LocalId(0), value: Operand::Nothing, span: Span::new(0, 1) },
                MirInstr::Copy { dest: lagom_mir::LocalId(0), value: Operand::Local(lagom_mir::LocalId(0)), span: Span::new(0, 1) },
            ],
            Term::Return { value: Operand::Nothing },
            None,
        )];
        let f = mir_function("main", blocks, locals, None, false, true);
        set_source("x\n");
        let lir = lower(&mir_program(vec![MirItem::Main(f)]), true);
        assert_eq!(lir.entry, "main");
        let instrs = &lir.functions[0].blocks[0].instrs;
        assert_eq!(instrs.len(), 6);
        let values: Vec<LirOperand> = instrs
            .iter()
            .map(|i| match i {
                LirInstr::Copy { value, .. } => *value,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(values[0], LirOperand::Int(5));
        assert_eq!(values[1], LirOperand::FloatBits(2.5_f64.to_bits() as i64));
        match values[2] {
            LirOperand::Str(id) => assert_eq!(lir.strings[id.0], "txt"),
            other => panic!("{other:?}"),
        }
        assert_eq!(values[3], LirOperand::Bool(true));
        assert_eq!(values[4], LirOperand::Nothing);
        assert_eq!(values[5], LirOperand::Slot(SlotId(0)));
        let slot_id = lir.functions[0].slot_names[0].expect("named source binding");
        assert_eq!(lir.strings[slot_id.0], "count");
    }
}
