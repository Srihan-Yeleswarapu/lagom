// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The starter source `lagom new` writes.

pub const NEW_TEMPLATE: &str = r#"# A brand-new Lagom program.

function greet
    takes text called name
    gives back "Hello, {name}!"

make who equal to ask "Who is it? "
say greet who
"#;

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn new_template_is_a_complete_runnable_program() {
        assert!(NEW_TEMPLATE.contains("function greet"));
        assert!(NEW_TEMPLATE.contains("takes text called name"));
        assert!(NEW_TEMPLATE.contains("gives back \"Hello, {name}!\""), "{NEW_TEMPLATE}");
        assert!(NEW_TEMPLATE.contains("ask \"Who is it? \""));
        assert!(NEW_TEMPLATE.ends_with("say greet who\n"));
        let (program, diags) = lagom_parser::parse(NEW_TEMPLATE);
        assert!(diags.is_empty(), "starter template must parse: {diags:?}");
        assert!(!program.items.is_empty());
        let frontend = lagom_driver::frontend(NEW_TEMPLATE);
        assert!(frontend.is_ok(), "starter template must check");
        assert!(frontend.ok().unwrap().has_entry);
    }
}
