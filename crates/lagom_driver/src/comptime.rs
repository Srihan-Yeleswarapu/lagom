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
use lagom_mir::{Instr, MirFunction, MirItem, MirProgram, Operand};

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

/// Turn a computed value into the MIR immediate that carries it. `None` means
/// the value is outside this slice's export surface (sema already refused it).
fn constant_operand(v: &Value) -> Option<Operand> {
    match v {
        Value::Number(n) => Some(Operand::Int(*n)),
        Value::Decimal(d) => Some(Operand::Float(*d)),
        Value::Text(s) => Some(Operand::Text(s.as_str().to_string())),
        Value::Boolean(b) => Some(Operand::Bool(*b)),
        _ => None,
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
        for block in &mut main.blocks {
            for instr in &mut block.instrs {
                let Instr::Copy { dest, value, .. } = instr else {
                    continue;
                };
                let name = main.locals[dest.0].name.clone();
                if !pending.remove(&name) {
                    continue;
                }
                let Some(v) = values.get(name.as_str()) else {
                    continue;
                };
                let Some(op) = constant_operand(v) else {
                    return Err(compile_time_error(
                        &f,
                        format!(
                            "`{name}` computed a value this build cannot embed yet; export a number, decimal, text, or boolean."
                        ),
                    ));
                };
                *value = op;
            }
        }
    }
    Ok(())
}
