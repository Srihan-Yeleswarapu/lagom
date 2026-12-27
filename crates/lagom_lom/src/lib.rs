// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom Observability Model (§26.5), M0 public surface.
//!
//! Spec anchors: 00 §26.5 (the event ring, provenance records, and the failure report), D-32 (LOM failure report v1 at M0, on the interpreter backend), and doc 13 §5 (`lagom_lom`: "event ring, provenance records, failure report, the interpreter hook").
//!
//! The M0 implementation keeps the ring's storage in `lagom_mir`, because the IR layer owns the event vocabulary its probes emit.
//! This crate is the facade for it: one stable import surface for the driver, the runtime shim, and the tests.
//! The §26.5 contract (bounded ring, provenance records, the same failure-report renderer on the interpreter and the native runtime) is named here.

pub use lagom_mir::{
    failure_report, instrument, line_of, EventRing, LomConfig, LomEvent,
};

/// The lesson write-up linked from the failure report.
/// 26.5's answer 8 ("the concept") comes from the `lagom explain` pipeline; the runtime links the lesson whose content the failure names.
pub fn concept_link(code: &str) -> Option<&'static str> {
    match code {
        "index" | "bounds" => Some(
            "a list index counts from 0, and stops before the list's size — `at` reads one item that must exist",
        ),
        "convert" | "number" => Some(
            "text and numbers are different kinds of values; `number from` parses text that must look like a number",
        ),
        "divide" | "zero" => Some(
            "dividing by zero has no answer — check the bottom value before dividing",
        ),
        "ask" | "input" => Some(
            "`ask` reads one line; a program that asks more times than there are answers runs out of input",
        ),
        "overflow" => Some(
            "`number` is a 64-bit integer (D-10); values past its largest size cannot be stored honestly",
        ),
        _ => None,
    }
}

/// Add the concept footer to a rendered report when the failure message matches a known lesson (26.5's answer 8).
/// Appends nothing when no lesson matches.
pub fn with_concept_link(report: &str, message: &str) -> String {
    let m = message.to_ascii_lowercase();
    let code = if m.contains("past the end") || m.contains("negative") {
        "index"
    } else if m.contains("not a number") || m.contains("is not a decimal") {
        "convert"
    } else if m.contains("divide by zero") || m.contains("remainder of zero") {
        "divide"
    } else if m.contains("end of input") {
        "ask"
    } else if m.contains("overflow") {
        "overflow"
    } else {
        return report.to_string();
    };
    match concept_link(code) {
        Some(lesson) => format!("{report}\n— the concept —\n{lesson}\n"),
        None => report.to_string(),
    }
}

/// The ring capacity M0 ships with.
/// 26.5's bounded ring means the report shows the last `capacity` events; memory does not grow with the run.
pub const RING_CAPACITY: usize = 256;

/// A fresh dev-mode ring with the M0 capacity.
pub fn dev_ring() -> EventRing {
    EventRing::new(RING_CAPACITY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lagom_mir::{instrument, LomConfig, MirProgram};

    fn frontend(src: &str) -> MirProgram {
        let (program, diags) = lagom_parser::parse(src);
        assert!(diags.is_empty(), "parse errors: {diags:?}");
        let checked = lagom_sema::check(&program, src);
        assert!(
            !checked.diags.has_errors(),
            "sema errors: {:?}",
            checked
                .diags
                .items
                .iter()
                .map(|d| d.message.clone())
                .collect::<Vec<_>>()
        );
        lagom_mir::lower(lagom_hir::lower(checked))
    }

    const SRC: &str = r#"
function double
    takes number called x
    returns a number
    gives back x plus x

make start equal to 3
make doubled equal to double start
say doubled
"#;

    #[test]
    fn dev_build_records_provenance_events() {
        let mut prog = frontend(SRC);
        instrument(&mut prog, LomConfig::DEV);
        assert!(
            prog.items.iter().any(|i| match i {
                lagom_mir::MirItem::Function(f) => f
                    .blocks
                    .iter()
                    .any(|b| b
                        .instrs
                        .iter()
                        .any(|ins| matches!(ins, lagom_mir::Instr::EventFunctionEntry { .. }))),
                _ => false,
            }),
            "dev instrumentation must add entry events"
        );
    }

    #[test]
    fn release_build_records_nothing() {
        let mut prog = frontend(SRC);
        instrument(&mut prog, LomConfig::RELEASE);
        let probe_free = prog.items.iter().all(|i| match i {
            lagom_mir::MirItem::Function(f)
            | lagom_mir::MirItem::Main(f)
            | lagom_mir::MirItem::Test(f)
            | lagom_mir::MirItem::Comptime(f) => f
                .blocks
                .iter()
                .all(|b| b.instrs.iter().all(|ins| !lagom_mir::is_event(ins))),
        });
        assert!(probe_free, "release builds must carry no probe instructions");
    }

    #[test]
    fn ring_is_bounded() {
        let mut ring = dev_ring();
        for k in 0..(RING_CAPACITY * 3) {
            ring.push(LomEvent::Bind {
                name: format!("x{k}"),
                value: k.to_string(),
                site: 0,
            });
        }
        assert_eq!(ring.len(), RING_CAPACITY);
    }

    #[test]
    fn failure_report_names_the_failing_values_origin() {
        let mut ring = dev_ring();
        ring.push(LomEvent::FunctionEntry {
            function: "double".to_string(),
            args: vec![("x".to_string(), "0".to_string())],
        });
        ring.push(LomEvent::Bind {
            name: "doubled".to_string(),
            value: "0".to_string(),
            site: SRC.find("doubled").unwrap_or(0),
        });
        ring.push(LomEvent::failure("you divided by zero"));
        let report = with_concept_link(
            &failure_report(&ring, "lagom program", SRC),
            "you divided by zero",
        );
        assert!(report.contains("`double` with `x` = 0"), "{report}");
        assert!(report.contains("`doubled` became 0 (line"), "{report}");
        assert!(report.contains("it failed with: you divided by zero"), "{report}");
    }

    /// 26.5's answer 8: the concept footer names the lesson the failure teaches.
    /// It stays absent for messages no lesson matches.
    #[test]
    fn known_failures_link_their_concept_and_unknown_ones_stay_honest() {
        let hit = with_concept_link("— what happened —\n", "index 5 is past the end of this list (2 items).");
        assert!(hit.contains("— the concept —"), "{hit}");
        assert!(hit.contains("counts from 0"), "{hit}");
        let quiet = with_concept_link("— what happened —\n", "something no lesson covers");
        assert!(!quiet.contains("the concept"), "{quiet}");
    }

    #[test]
    fn empty_ring_report_is_honest_about_silence() {
        let report = failure_report(&dev_ring(), "program", SRC);
        assert!(report.contains("no recorded events"), "{report}");
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;

    #[test]
    fn concept_link_maps_every_known_code_and_rejects_unknown() {
        assert!(concept_link("index").is_some());
        assert_eq!(concept_link("index"), concept_link("bounds"));
        assert!(concept_link("convert").is_some());
        assert_eq!(concept_link("convert"), concept_link("number"));
        assert!(concept_link("divide").is_some());
        assert_eq!(concept_link("divide"), concept_link("zero"));
        assert!(concept_link("ask").is_some());
        assert_eq!(concept_link("ask"), concept_link("input"));
        assert!(concept_link("overflow").is_some());
        assert_eq!(concept_link("unknown"), None);
        assert_eq!(concept_link("Index"), None, "codes are matched exactly");
        assert_eq!(concept_link(""), None);
    }

    #[test]
    fn concept_link_text_matches_the_teaching_lessons() {
        assert!(concept_link("index").unwrap().contains("counts from 0"));
        assert!(concept_link("index").unwrap().contains("stops before"));
        assert!(concept_link("convert").unwrap().contains("number from"));
        assert!(concept_link("divide").unwrap().contains("dividing by zero"));
        assert!(concept_link("ask").unwrap().contains("runs out of input"));
        assert!(concept_link("overflow").unwrap().contains("64-bit"));
    }

    fn linked_for(message: &str) -> Option<String> {
        let report = "— what happened —";
        let out = with_concept_link(report, message);
        if out == report {
            None
        } else {
            Some(out)
        }
    }

    #[test]
    fn with_concept_link_appends_the_matching_lesson_exactly() {
        let report = "body";
        let out = with_concept_link(report, "index 2 is past the end of this list");
        assert_eq!(
            out,
            format!("{report}\n— the concept —\n{}\n", concept_link("index").unwrap())
        );
    }

    #[test]
    fn with_concept_link_index_triggers_on_past_the_end_or_negative() {
        let two = concept_link("index").unwrap();
        for msg in [
            "index 5 is past the end of this list (2 items).",
            "a negative index cannot name an item",
            "PAST THE END",
            "NEGATIVE index",
        ] {
            let out = with_concept_link("r", msg);
            assert!(out.contains(two), "message {msg:?} should link index: {out}");
            assert!(out.contains("— the concept —"), "{out}");
        }
    }

    #[test]
    fn with_concept_link_convert_triggers_on_number_and_decimal_words() {
        let lesson = concept_link("convert").unwrap();
        for msg in [
            "\"x\" is not a number — a number is digits",
            "\"x\" is not a decimal",
            "NOT A NUMBER",
            "IS NOT A DECIMAL",
        ] {
            let out = with_concept_link("r", msg);
            assert!(out.contains(lesson), "message {msg:?} should link convert: {out}");
        }
    }

    #[test]
    fn with_concept_link_divide_triggers_on_divide_and_remainder() {
        let lesson = concept_link("divide").unwrap();
        for msg in [
            "divide by zero",
            "you cannot divide by zero here",
            "remainder of zero has no answer",
            "DIVIDE BY ZERO",
            "REMAINDER OF ZERO",
        ] {
            let out = with_concept_link("r", msg);
            assert!(out.contains(lesson), "message {msg:?} should link divide: {out}");
        }
    }

    #[test]
    fn with_concept_link_ask_and_overflow_triggers() {
        let ask = with_concept_link("r", "end of input");
        assert!(ask.contains(concept_link("ask").unwrap()), "{ask}");
        let ask_up = with_concept_link("r", "END OF INPUT");
        assert!(ask_up.contains(concept_link("ask").unwrap()), "{ask_up}");
        let over = with_concept_link("r", "number overflow");
        assert!(over.contains(concept_link("overflow").unwrap()), "{over}");
        let over_up = with_concept_link("r", "OVERFLOW");
        assert!(over_up.contains(concept_link("overflow").unwrap()), "{over_up}");
    }

    #[test]
    fn with_concept_link_leaves_unmatched_messages_untouched() {
        let report = "— what happened —\nsomething broke";
        assert_eq!(with_concept_link(report, "something broke"), report);
        assert_eq!(with_concept_link(report, ""), report);
        assert_eq!(with_concept_link(report, "boom"), report);
        assert_eq!(linked_for("boom"), None);
    }

    #[test]
    fn with_concept_link_uses_first_matching_trigger_in_priority_order() {
        // A message that matches both index and divide links the index lesson.
        let out = with_concept_link("r", "negative index and divide by zero");
        assert!(out.contains(concept_link("index").unwrap()), "{out}");
        assert!(!out.contains(concept_link("divide").unwrap()), "{out}");
        // convert beats divide when both appear.
        let out = with_concept_link("r", "not a number and divide by zero");
        assert!(out.contains(concept_link("convert").unwrap()), "{out}");
        // divide beats ask when both appear.
        let out = with_concept_link("r", "divide by zero then end of input");
        assert!(out.contains(concept_link("divide").unwrap()), "{out}");
    }

    #[test]
    fn ring_capacity_is_the_documented_256_and_a_fresh_ring_is_empty() {
        assert_eq!(RING_CAPACITY, 256);
        let ring = dev_ring();
        assert_eq!(ring.len(), 0);
        assert!(ring.is_empty());
        assert_eq!(ring.dropped(), 0);
    }

    #[test]
    fn dev_ring_keeps_only_the_last_capacity_events() {
        let mut ring = dev_ring();
        for k in 0..(RING_CAPACITY + 10) {
            ring.push(LomEvent::Bind {
                name: format!("x{k}"),
                value: k.to_string(),
                site: 0,
            });
        }
        assert_eq!(ring.len(), RING_CAPACITY);
        assert_eq!(ring.dropped(), 10);
        let events = ring.events();
        match &events[0] {
            LomEvent::Bind { name, .. } => assert_eq!(name, "x10"),
            other => panic!("expected a Bind, got {other:?}"),
        }
        match events.last().unwrap() {
            LomEvent::Bind { name, .. } => {
                assert_eq!(name, &format!("x{}", RING_CAPACITY + 9))
            }
            other => panic!("expected a Bind, got {other:?}"),
        }
    }
}
