// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! 16.2's value-level comptime at M3: evaluate each `at compile time` region with the same interpreter the REPL and tests use, then embed its exported constants into the program's entry so runtime never repeats the work.
//!
//! Scope of this slice: exported bindings may be numbers, decimals, text, or booleans (sema refuses anything else with E0409).
//! Lists, maps, and aggregate constants are the constant-pool slice that follows; the region itself may still build and validate them at compile time.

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

/// Builds the MIR that materializes a computed constant, recursing through lists, maps, and pairs.
/// Scalars are operands; aggregates get a fresh `%comptime` temporary whose construction instructions are emitted before the bind that uses it.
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
            // Class instances and closures carry identity; sema refuses them as exports (E0409), so this is unreachable for a clean program.
            _ => None,
        }
    }
}

/// Evaluate every comptime region and replace the placeholder bindings in the entry with the computed constants.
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
        // A standalone program whose entry is the region: functions stay callable, the runtime script and tests stay out of the way.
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

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use crate::{frontend, run_interpreted};

    fn run(src: &str) -> Vec<String> {
        let (host, outcome) = run_interpreted(src, Vec::new(), None);
        assert!(
            matches!(outcome, lagom_interp::RunOutcome::Completed),
            "program failed: {outcome:?}"
        );
        host.stdout
    }

    fn frontend_diags(src: &str) -> Vec<lagom_diagnostics::Diagnostic> {
        match frontend(src) {
            Err(FrontendError::Diagnostics(ds)) => ds,
            Err(other) => panic!("expected diagnostics, got {other:?}"),
            Ok(_) => panic!("expected diagnostics, but the front end accepted the source"),
        }
    }

    #[test]
    fn number_constant_is_embedded_and_runs() {
        let src = "at compile time\n    make limit equal to 42\n\nsay limit\n";
        assert_eq!(run(src), vec!["42"]);
    }

    #[test]
    fn text_decimal_and_boolean_constants_are_embedded() {
        let src = "at compile time\n    make greeting equal to \"hello\"\n    make ratio equal to 1.5\n    make flag equal to true\n\nsay greeting\nsay ratio\nsay flag\n";
        assert_eq!(run(src), vec!["hello", "1.5", "true"]);
    }

    #[test]
    fn function_inside_the_region_computes_the_constant() {
        let src = "at compile time\n    function triple\n        takes a number called n\n        returns a number\n        gives back n times 3\n\n    make limit equal to triple 14\n\nsay limit\n";
        assert_eq!(run(src), vec!["42"]);
    }

    #[test]
    fn top_level_function_can_be_called_during_comptime() {
        let src = "function double\n    takes number called n\n    returns a number\n    gives back n times 2\n\nat compile time\n    make x equal to double 21\n\nsay x\n";
        assert_eq!(run(src), vec!["42"]);
    }

    #[test]
    fn list_constant_is_embedded_for_indexing() {
        let src = "at compile time\n    make table equal to a list of 1, 2, 3\n\nsay table at 0\nsay table at 2\nsay size of table\n";
        assert_eq!(run(src), vec!["1", "3", "3"]);
    }

    #[test]
    fn map_constant_is_embedded_for_lookup() {
        let src = "at compile time\n    make ages equal to a map from \"bo\" to 30, \"ana\" to 11\n\nsay ages at \"bo\"\nsay ages at \"ana\"\nsay size of ages\n";
        assert_eq!(run(src), vec!["30", "11", "2"]);
    }

    #[test]
    fn pair_constant_is_embedded() {
        let src = "at compile time\n    make p equal to a pair of 1 and 2\n\nsay p\n";
        assert_eq!(run(src), vec!["(1, 2)"]);
    }

    #[test]
    fn nested_aggregates_are_embedded_recursively() {
        let src = "at compile time\n    make xs equal to a list of a list of 1, 2\n    make m equal to a map from \"a\" to a pair of true and 1.5\n\nsay xs at 0\nsay m at \"a\"\n";
        assert_eq!(run(src), vec!["[1, 2]", "(true, 1.5)"]);
    }

    #[test]
    fn loops_and_mutation_run_during_comptime() {
        let src = "at compile time\n    make changing total equal to 0\n    repeat 3 times using i\n        increase total by i\n\nsay total\n";
        assert_eq!(run(src), vec!["3"]);
    }

    #[test]
    fn mutation_without_a_loop_binding_is_embedded() {
        let src = "at compile time\n    make changing i equal to 0\n    repeat 3 times\n        increase i by 1\n\nsay i\n";
        assert_eq!(run(src), vec!["3"]);
    }

    #[test]
    fn runtime_does_not_repeat_compile_time_output() {
        let src = "at compile time\n    function noisy\n        returns a number\n        say \"computing at compile time\"\n        gives back 7\n\n    make limit equal to noisy\n\nsay limit\n";
        assert_eq!(run(src), vec!["7"]);
    }

    #[test]
    fn multiple_regions_all_evaluate() {
        let src = "at compile time\n    make alpha equal to 1\n\nat compile time\n    make beta equal to 2\n\nsay alpha plus beta\n";
        assert_eq!(run(src), vec!["3"]);
    }

    #[test]
    fn running_evaluate_when_there_are_no_regions_is_a_no_op() {
        let mut fe = frontend("say 1\n").expect("clean");
        assert!(evaluate(&mut fe.mir, "say 1\n").is_ok());
    }

    #[test]
    fn region_panic_is_reported_as_a_compile_time_panic() {
        let ds = frontend_diags("at compile time\n    make x equal to 1 divided by 0\n\nsay x\n");
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].code, "E0410");
        assert!(ds[0].message.contains("panicked"), "{}", ds[0].message);
        assert!(ds[0].message.contains("divide by zero"), "{}", ds[0].message);
    }

    #[test]
    fn region_failure_is_reported_as_a_compile_time_failure() {
        let ds = frontend_diags("at compile time\n    start a task\n        fail with \"boom\"\n    wait for all tasks\n\nsay \"never\"\n");
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].code, "E0410");
        assert!(ds[0].message.contains("failed: boom"), "{}", ds[0].message);
        assert!(ds[0].message.starts_with("This `at compile time` region failed"), "{}", ds[0].message);
    }

    #[test]
    fn structure_export_is_refused_by_the_checker() {
        let src = "structure point\n    has x of type number\n    has y of type number\n\nat compile time\n    make p equal to a point with x 1 and y 2\n\nsay \"x\"\n";
        let ds = frontend_diags(src);
        assert!(ds.iter().any(|d| d.code == "E0409"), "{ds:?}");
        assert!(
            ds.iter().any(|d| d.message.contains("list, map, or pair")),
            "the diagnostic names embeddable shapes: {ds:?}"
        );
    }

    #[test]
    fn inferred_return_in_region_is_diagnosed() {
        let src = "at compile time\n    function triple\n        takes a number called n\n        gives back n times 3\n\n    make limit equal to triple 14\n\nsay limit\n";
        let ds = frontend_diags(src);
        assert!(ds.iter().any(|d| d.code == "E0411"), "{ds:?}");
    }

    #[test]
    fn boolean_expression_and_decimal_division_are_embedded() {
        let src = "at compile time\n    make ok equal to 3 is greater than 2\n    make half equal to 7 divided by 2\n\nsay ok\nsay half\n";
        assert_eq!(run(src), vec!["true", "3.5"]);
    }
}
