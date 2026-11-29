// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! 16.2's value-level comptime at M3: evaluate each `at compile time` region
//! with the same interpreter the REPL and tests use, then embed its exported
//! constants into the program's entry so runtime never repeats the work.
//!
//! Scope of this slice: exported bindings may be numbers, decimals, text, or
//! booleans (sema refuses anything else with E0409). Lists, maps, and
//! aggregate constants are the constant-pool slice that follows; the region
//! itself may still build and validate them at compile time.

use std::collections::{HashMap, HashSet};

use lagom_diagnostics::Diagnostic;
use lagom_interp::{Interp, RunOutcome, Value};
use lagom_mir::{Instr, Local, LocalId, MirFunction, MirItem, MirProgram, Operand};
use lagom_sema::Type;

use crate::pipeline::FrontendError;

fn compile_time_error(f: &MirFunction, message: String) -> FrontendError {
    FrontendError::Diagnostics(vec![Diagnostic::error(
        "E0410",
        message,
        f.span,
    )
    .with_explanation(
        "An `at compile time` region runs while the program is being built. A failure here means the compile-time work could not produce its constants, so there is no program to run.",
    )])
}

/// Builds the MIR that materializes a computed constant, recursing through
/// lists, maps, and pairs. Scalars are operands; aggregates get a fresh
/// `%comptime` temporary whose construction instructions are emitted before
/// the bind that uses it.
struct ConstBuilder<'a> {
    locals: &'a mut Vec<Local>,
    seq: usize,
    span: lagom_diagnostics::Span,
}

impl ConstBuilder<'_> {
    fn temp(&mut self, ty: &Type) -> LocalId {
        let id = LocalId(self.locals.len());
        self.locals.push(Local {
            name: format!("%comptime {}", self.seq),
            ty: ty.clone(),
            mutable: true,
            span: self.span,
        });
        self.seq += 1;
        id
    }

    fn build(&mut self, v: &Value, ty: &Type, out: &mut Vec<Instr>) -> Option<Operand> {
        match v {
            Value::Number(n) => Some(Operand::Int(*n)),
            Value::Decimal(d) => Some(Operand::Float(*d)),
            Value::Text(s) => Some(Operand::Text(s.as_str().to_string())),
            Value::Boolean(b) => Some(Operand::Bool(*b)),
            Value::Nothing => Some(Operand::Nothing),
            Value::List(items) => {
                let elem = match ty {
                    Type::List(e) => (**e).clone(),
                    _ => Type::Anything,
                };
                let mut elements = Vec::with_capacity(items.len());
                for item in items {
                    elements.push(self.build(item, &elem, out)?);
                }
                let dest = self.temp(ty);
                out.push(Instr::ListNew { dest, elements, span: self.span });
                Some(Operand::Local(dest))
            }
            Value::Map(entries) => {
                let (key_ty, val_ty) = match ty {
                    Type::Map(k, v) => ((**k).clone(), (**v).clone()),
                    _ => (Type::Anything, Type::Anything),
                };
                let mut built = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    built.push((
                        self.build(k, &key_ty, out)?,
                        self.build(v, &val_ty, out)?,
                    ));
                }
                let dest = self.temp(ty);
                out.push(Instr::MapNew { dest, entries: built, span: self.span });
                Some(Operand::Local(dest))
            }
            Value::Pair(a, b) => {
                let (a_ty, b_ty) = match ty {
                    Type::Pair(a, b) => ((**a).clone(), (**b).clone()),
                    _ => (Type::Anything, Type::Anything),
                };
                let first = self.build(a, &a_ty, out)?;
                let second = self.build(b, &b_ty, out)?;
                let dest = self.temp(ty);
                out.push(Instr::PairNew { dest, first, second, span: self.span });
                Some(Operand::Local(dest))
            }
            // Class instances and closures carry identity; sema refuses them
            // as exports (E0409), so this is unreachable for a clean program.
            _ => None,
        }
    }
}

/// Evaluate every comptime region and replace the placeholder bindings in the
/// entry with the computed constants.
pub fn evaluate(mir: &mut MirProgram, src: &str) -> Result<(), FrontendError> {
    let regions: Vec<MirFunction> = mir
        .items
        .iter()
        .filter_map(|i| match i {
            MirItem::Comptime(f) => Some(f.clone()),
            _ => None,
        })
        .collect();
    if regions.is_empty() {
        return Ok(());
    }
    for f in regions {
        // A standalone program whose entry is the region: functions stay
        // callable, the runtime script and tests stay out of the way.
        let mut tmp = mir.clone();
        tmp.items.retain(|i| matches!(i, MirItem::Function(_)));
        let mut entry = f.clone();
        entry.is_entry = true;
        tmp.items.push(MirItem::Main(entry));
        let mut interp = Interp::release(&mut tmp);
        match interp.run(&tmp, src) {
            RunOutcome::Completed => {}
            RunOutcome::Failed { message, .. } => {
                return Err(compile_time_error(
                    &f,
                    format!("This `at compile time` region failed: {message}"),
                ))
            }
            RunOutcome::Panicked { message, .. } => {
                return Err(compile_time_error(
                    &f,
                    format!("This `at compile time` region panicked: {message}"),
                ))
            }
        }
        let values: HashMap<&str, &Value> = interp
            .entry_values()
            .iter()
            .map(|(name, v)| (name.as_str(), v))
            .collect();
        if values.is_empty() {
            continue;
        }
        let Some(main) = mir.items.iter_mut().find_map(|i| match i {
            MirItem::Main(m) if m.is_entry => Some(m),
            _ => None,
        }) else {
            continue;
        };
        let mut pending: HashSet<String> = values.keys().map(|n| n.to_string()).collect();
        let mut seq = 0usize;
        for block in &mut main.blocks {
            let old = std::mem::take(&mut block.instrs);
            let mut rebuilt = Vec::with_capacity(old.len());
            for instr in old {
                let Instr::Copy { dest, span, .. } = &instr else {
                    rebuilt.push(instr);
                    continue;
                };
                let name = main.locals[dest.0].name.clone();
                if !pending.remove(&name) {
                    rebuilt.push(instr);
                    continue;
                }
                let Some(v) = values.get(name.as_str()) else {
                    rebuilt.push(instr);
                    continue;
                };
                let ty = main.locals[dest.0].ty.clone();
                let mut builder = ConstBuilder {
                    locals: &mut main.locals,
                    seq,
                    span: *span,
                };
                let Some(op) = builder.build(v, &ty, &mut rebuilt) else {
                    return Err(compile_time_error(
                        &f,
                        format!(
                            "`{name}` computed a value this build cannot embed yet; export numbers, decimals, text, booleans, lists, maps, or pairs of those."
                        ),
                    ));
                };
                seq = builder.seq;
                rebuilt.push(Instr::Copy {
                    dest: *dest,
                    value: op,
                    span: *span,
                });
            }
            block.instrs = rebuilt;
        }
    }
    Ok(())
}
