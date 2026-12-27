// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The debugger's teaching pane (00 §26.3, doc 09 §5): what changed at this stop, in source words.
//! One tracker serves the terminal debugger and the DAP adapter, so the two panes cannot describe the same step differently.
//!
//! The interpreter's local list includes every named local from function entry, initialized to the `nothing` sentinel.
//! A first stop would therefore list every not-yet-assigned local as "new"; those are not changes a student made, so the tracker treats `nothing` as unseen and only reports a value that arrives or changes.
//! A local that becomes `nothing` is reported once (it changed), then forgotten until it is assigned again.

use std::collections::HashMap;

/// One visible change at a stop: a new binding or a changed value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    /// `None` for a binding that first became visible at this stop.
    pub before: Option<String>,
    pub after: String,
}

impl Change {
    pub fn kind(&self) -> &'static str {
        if self.before.is_some() {
            "changed"
        } else {
            "new"
        }
    }
}

/// Per-function memory of the last observed values.
/// A frame's values are remembered by function name.
/// Recursion shares the slot, so a call re-entering the same body reports its own values.
#[derive(Default)]
pub struct ChangeTracker {
    frames: HashMap<String, HashMap<String, String>>,
}

impl ChangeTracker {
    /// Compare this stop's locals with the last stop in the same function and remember the new values.
    /// `locals` are already formatted (S-9).
    pub fn observe(&mut self, function: &str, locals: &[(String, String)]) -> Vec<Change> {
        let previous = self.frames.entry(function.to_string()).or_default();
        let mut changes = Vec::new();
        let mut next = HashMap::new();
        for (name, value) in locals {
            if value == "nothing" {
                // Unassigned is not a change.
                // A value that just became `nothing` is a real change and is reported once.
                if let Some(before) = previous.get(name) {
                    changes.push(Change {
                        name: name.clone(),
                        before: Some(before.clone()),
                        after: value.clone(),
                    });
                }
                continue;
            }
            next.insert(name.clone(), value.clone());
            match previous.get(name) {
                Some(before) if before != value => changes.push(Change {
                    name: name.clone(),
                    before: Some(before.clone()),
                    after: value.clone(),
                }),
                Some(_) => {}
                None => changes.push(Change {
                    name: name.clone(),
                    before: None,
                    after: value.clone(),
                }),
            }
        }
        *previous = next;
        changes
    }

    /// Render changes as the pane's lines (`new n = 4`, `score: 1 -> 2`), capped so a large frame does not bury the source line.
    pub fn render(changes: &[Change]) -> Vec<String> {
        let mut lines: Vec<String> = changes
            .iter()
            .take(8)
            .map(|change| match &change.before {
                Some(before) => format!("{}: {before} -> {}", change.name, change.after),
                None => format!("new {} = {}", change.name, change.after),
            })
            .collect();
        if changes.len() > 8 {
            lines.push(format!("… and {} more", changes.len() - 8));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locals(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn unassigned_nothing_is_not_a_change() {
        let mut tracker = ChangeTracker::default();
        let changes = tracker.observe(
            "main",
            &locals(&[("score", "nothing"), ("total", "nothing")]),
        );
        assert!(changes.is_empty(), "no values yet: {changes:?}");
    }

    #[test]
    fn a_first_value_is_new_and_a_later_value_is_a_change() {
        let mut tracker = ChangeTracker::default();
        let first = tracker.observe("main", &locals(&[("score", "1")]));
        assert_eq!(
            first,
            vec![Change {
                name: "score".into(),
                before: None,
                after: "1".into()
            }]
        );
        let second = tracker.observe("main", &locals(&[("score", "2")]));
        assert_eq!(
            second,
            vec![Change {
                name: "score".into(),
                before: Some("1".into()),
                after: "2".into()
            }]
        );
        assert_eq!(ChangeTracker::render(&second), vec!["score: 1 -> 2"]);
    }

    #[test]
    fn an_unchanged_value_is_silent_and_frames_are_separate() {
        let mut tracker = ChangeTracker::default();
        tracker.observe("main", &locals(&[("score", "1")]));
        assert!(tracker
            .observe("main", &locals(&[("score", "1")]))
            .is_empty());
        let in_function = tracker.observe("double", &locals(&[("n", "41")]));
        assert_eq!(ChangeTracker::render(&in_function), vec!["new n = 41"]);
    }

    #[test]
    fn becoming_nothing_is_reported_once() {
        let mut tracker = ChangeTracker::default();
        tracker.observe("main", &locals(&[("maybe", "4")]));
        let gone = tracker.observe("main", &locals(&[("maybe", "nothing")]));
        assert_eq!(ChangeTracker::render(&gone), vec!["maybe: 4 -> nothing"]);
        assert!(tracker
            .observe("main", &locals(&[("maybe", "nothing")]))
            .is_empty());
    }

    #[test]
    fn the_pane_caps_a_large_frame() {
        let changes: Vec<Change> = (0..10)
            .map(|i| Change {
                name: format!("v{i}"),
                before: None,
                after: i.to_string(),
            })
            .collect();
        let lines = ChangeTracker::render(&changes);
        assert_eq!(lines.len(), 9, "eight values plus the remainder line");
        assert_eq!(lines.last().unwrap(), "… and 2 more");
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    fn locals(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    #[test]
    fn kind_is_new_without_a_before_value_and_changed_with_one() {
        let fresh = Change { name: "x".into(), before: None, after: "1".into() };
        let moved = Change { name: "x".into(), before: Some("1".into()), after: "2".into() };
        assert_eq!(fresh.kind(), "new");
        assert_eq!(moved.kind(), "changed");
    }

    #[test]
    fn eight_changes_fill_the_pane_without_a_remainder_line() {
        let changes: Vec<Change> = (0..8)
            .map(|i| Change { name: format!("v{i}"), before: None, after: i.to_string() })
            .collect();
        let lines = ChangeTracker::render(&changes);
        assert_eq!(lines.len(), 8, "exactly eight rows, no overflow line: {lines:?}");
        assert!(!lines.iter().any(|l| l.contains("more")), "{lines:?}");
        assert_eq!(lines[0], "new v0 = 0");
        assert_eq!(lines[7], "new v7 = 7");
    }

    #[test]
    fn nine_changes_report_exactly_one_more() {
        let changes: Vec<Change> = (0..9)
            .map(|i| Change { name: format!("v{i}"), before: Some("old".into()), after: i.to_string() })
            .collect();
        let lines = ChangeTracker::render(&changes);
        assert_eq!(lines.len(), 9, "eight rows plus overflow: {lines:?}");
        assert_eq!(lines[8], "… and 1 more");
        assert_eq!(lines[0], "v0: old -> 0");
    }

    #[test]
    fn render_of_no_changes_is_empty() {
        assert!(ChangeTracker::render(&[]).is_empty());
    }

    #[test]
    fn multiple_locals_report_new_and_changed_in_local_order() {
        let mut tracker = ChangeTracker::default();
        let first = tracker.observe("main", &locals(&[("a", "1"), ("b", "2")]));
        assert_eq!(
            ChangeTracker::render(&first),
            vec!["new a = 1", "new b = 2"]
        );
        let second = tracker.observe("main", &locals(&[("a", "1"), ("b", "9")]));
        assert_eq!(ChangeTracker::render(&second), vec!["b: 2 -> 9"]);
    }

    #[test]
    fn a_binding_may_return_to_nothing_and_become_new_again() {
        let mut tracker = ChangeTracker::default();
        tracker.observe("main", &locals(&[("maybe", "4")]));
        let gone = tracker.observe("main", &locals(&[("maybe", "nothing")]));
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].kind(), "changed");
        // The nothing state was forgotten, so assigning again is a fresh binding.
        let back = tracker.observe("main", &locals(&[("maybe", "7")]));
        assert_eq!(
            back,
            vec![Change { name: "maybe".into(), before: None, after: "7".into() }]
        );
        assert_eq!(ChangeTracker::render(&back), vec!["new maybe = 7"]);
    }

    #[test]
    fn an_unseen_nothing_is_silent_even_after_other_values() {
        let mut tracker = ChangeTracker::default();
        tracker.observe("main", &locals(&[("a", "1")]));
        let changes = tracker.observe("main", &locals(&[("a", "1"), ("fresh", "nothing")]));
        assert!(changes.is_empty(), "an unassigned local is not a change: {changes:?}");
        // And `a` is still remembered after the nothing-only update.
        let changed = tracker.observe("main", &locals(&[("a", "2")]));
        assert_eq!(ChangeTracker::render(&changed), vec!["a: 1 -> 2"]);
    }

    #[test]
    fn frames_do_not_leak_changes_even_when_values_match() {
        let mut tracker = ChangeTracker::default();
        let one = tracker.observe("outer", &locals(&[("x", "1")]));
        let two = tracker.observe("inner", &locals(&[("x", "1")]));
        assert_eq!(ChangeTracker::render(&one), vec!["new x = 1"]);
        assert_eq!(ChangeTracker::render(&two), vec!["new x = 1"]);
        let three = tracker.observe("outer", &locals(&[("x", "2")]));
        assert_eq!(ChangeTracker::render(&three), vec!["x: 1 -> 2"]);
    }
}
