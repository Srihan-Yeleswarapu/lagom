// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The canonical formatter (00 §26.3): 4-space indentation, zero-config, lossless in meaning (the AST round-trips through parse → format → parse to the same AST modulo spans).
//! Idempotent by construction: the output is produced by one deterministic walk.

use lagom_ast::*;

const INDENT: &str = "    ";

/// Re-escape text for a string literal (7.7's escape set): `"`, `\\`, and the interpolation braces are escapable, so any of them in the value must print escaped or the formatted file would not reparse to the same AST (the formatter's lossless contract).
/// `\n` is string content (G-5's verbatim form), so it prints as itself.
/// A CR prints as the `\r` escape: a raw CR is invisible line-glue next to the verbatim newline it precedes (M2's HTTP headers are written `\r\n`, and the formatted form must show where the header ends).
fn escape_text(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' | '\\' | '{' | '}' => {
                out.push('\\');
                out.push(ch);
            }
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
}

/// Format a whole program.
pub fn format(program: &Program) -> String {
    let mut out = String::new();
    let mut first = true;
    for item in &program.items {
        if !first {
            out.push('\n');
        }
        first = false;
        format_item(&mut out, item);
    }
    out
}

fn format_item(out: &mut String, item: &Item) {
    match item {
        Item::Function(f) => format_function(out, f),
        Item::Structure(s) => {
            out.push_str(&format!("structure {}\n", s.name.display()));
            for field in &s.fields {
                out.push_str(&format!(
                    "{INDENT}has {} of type {}\n",
                    field.name.display(),
                    field.ty.display()
                ));
            }
        }
        Item::Kind(k) => {
            // `kind name ⏎ INDENT { is a variant [with f of type T …] }`
            out.push_str(&format!("kind {}\n", k.name.display()));
            for v in &k.variants {
                out.push_str(&format!("{INDENT}is a {}", v.name.display()));
                for (fname, fty, _) in &v.fields {
                    out.push_str(&format!(" with {} of type {}", fname.display(), fty.display()));
                }
                out.push('\n');
            }
        }
        Item::Class(c) => {
            // `class name ⏎ INDENT { has … | can <name> … block }` (10.2).
            // Methods re-render from their receiver-first function form; the receiver parameter (`myself`) is synthesis machinery, not source, so the clause lines re-emit from the body's leading clauses while the receiver param itself is skipped.
            out.push_str(&format!("class {}", c.name.display()));
            if let Some(base) = &c.extends {
                out.push_str(&format!(" extends {}", base.display()));
            }
            if !c.does.is_empty() {
                let names: Vec<String> = c.does.iter().map(|n| n.display()).collect();
                out.push_str(&format!(" does {}", names.join(", ")));
            }
            out.push('\n');
            for field in &c.fields {
                if field.shared {
                    // 14.4: the guard clause is mandatory on a shared field, so the formatter always restores both halves.
                    out.push_str(&format!(
                        "{INDENT}has shared {} of type {} guarded by a lock\n",
                        field.name.display(),
                        field.ty.display()
                    ));
                } else {
                    out.push_str(&format!(
                        "{INDENT}has {} of type {}\n",
                        field.name.display(),
                        field.ty.display()
                    ));
                }
            }
            for (mname, m) in &c.methods {
                out.push_str(&format!("{INDENT}can {}\n", mname.display()));
                format_body_without_receiver(out, m);
            }
            if let Some(d) = &c.deinit {
                // 10.4: the finalizer re-renders from its receiver-first form; the body has no clauses of its own (no takes /returns / can fail on a finalizer).
                out.push_str(&format!(
                    "{INDENT}before last reference disappears\n"
                ));
                format_block(out, &d.body, 2);
            }
        }
        Item::Interface(i) => {
            // `interface name ⏎ INDENT { can <name> [body] }` (10.6).
            // A requirement line has no body; a default re-renders its body.
            out.push_str(&format!("interface {}\n", i.name.display()));
            for (mname, body) in &i.methods {
                out.push_str(&format!("{INDENT}can {}\n", mname.display()));
                if let Some(m) = body {
                    format_body_without_receiver(out, m);
                }
            }
        }
        Item::TypeAlias(a) => {
            // One canonical line: the article spelling is uniform, the target type renders in its 7.10 word style.
            out.push_str(&format!(
                "a type called {} is a {}\n",
                a.name.display(),
                a.ty.display()
            ));
        }
        Item::Test(t) => {
            out.push_str(&format!("test \"{}\"\n", t.name));
            format_block(out, &t.body, 1);
        }
        Item::CLibrary(c) => {
            // 17.2: the fixed header, then each function's signature clauses.
            out.push_str(&format!("from the C library \"{}\"\n", c.library));
            for f in &c.functions {
                out.push_str(&format!("{INDENT}function {}\n", f.name.display()));
                if let Some(symbol) = &f.symbol {
                    out.push_str(&format!(
                        "{INDENT}{INDENT}is called \"{symbol}\"\n"
                    ));
                }
                for p in &f.params {
                    out.push_str(&format!(
                        "{INDENT}{INDENT}takes {}{} called {}\n",
                        param_mode_prefix(p.mode),
                        p.ty.display(),
                        p.name.display()
                    ));
                }
                out.push_str(&format!(
                    "{INDENT}{INDENT}returns {}\n",
                    f.returns.display()
                ));
            }
        }
        Item::Comptime(c) => {
            // 16.2: header, then the region's functions and statements one indent deeper.
            // Rendering to a buffer keeps their own nested indentation relative.
            out.push_str("at compile time\n");
            let mut inner = String::new();
            for f in &c.functions {
                format_function(&mut inner, f);
            }
            for s in &c.body {
                format_stmt_indented(&mut inner, s, 0);
            }
            for line in inner.lines() {
                out.push_str(INDENT);
                out.push_str(line);
                out.push('\n');
            }
        }
        Item::Use(u) => match &u.imports {
            Some(names) => {
                let list = names
                    .iter()
                    .map(|n| n.display())
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("use {} for {list}\n", u.module.display()));
            }
            None => out.push_str(&format!("use {}\n", u.module.display())),
        },
        Item::Stmt(s) => format_stmt(out, s, 0),
    }
}

/// 9.6's transfer-mode prefix.
/// The article agrees with the mode word (`an owned …`, `a borrowed …`), not with the type, which is why it is part of the mode rather than left to the type printer.
fn param_mode_prefix(mode: lagom_ast::ParamMode) -> &'static str {
    match mode {
        lagom_ast::ParamMode::Owned => "an owned ",
        lagom_ast::ParamMode::Borrowed => "a borrowed ",
        lagom_ast::ParamMode::None => "",
    }
}

fn format_body_without_receiver(out: &mut String, m: &FunctionDecl) {
    // Method bodies re-render from the receiver-first lowering (R-2): skip the leading receiver param (`myself`), print any further clauses.
    for p in m.params.iter().skip(1) {
        if matches!(p.ty, TypeExpr::Inferred) {
            out.push_str(&format!("{INDENT}{INDENT}takes {}\n", p.name.display()));
        } else {
            out.push_str(&format!(
                "{INDENT}{INDENT}takes {}{} called {}\n",
                param_mode_prefix(p.mode),
                p.ty.display(),
                p.name.display()
            ));
        }
    }
    if let Some(ty) = &m.returns {
        out.push_str(&format!("{INDENT}{INDENT}returns {}\n", ty.display()));
    }
    if m.can_fail {
        out.push_str(&format!("{INDENT}{INDENT}can fail\n"));
    }
    format_block(out, &m.body, 2);
}

fn format_function(out: &mut String, f: &FunctionDecl) {
    // 17.3: `export` is part of the declaration, not a build flag.
    if f.exported {
        out.push_str("export ");
    }
    out.push_str(&format!("function {}\n", f.name.display()));
    for p in &f.params {
        if matches!(p.ty, TypeExpr::Inferred) {
            out.push_str(&format!("{INDENT}takes {}\n", p.name.display()));
        } else {
            out.push_str(&format!(
                "{INDENT}takes {}{} called {}\n",
                param_mode_prefix(p.mode),
                p.ty.display(),
                p.name.display()
            ));
        }
    }
    if let Some(ty) = &f.returns {
        out.push_str(&format!("{INDENT}returns {}\n", ty.display()));
    }
    if f.can_fail {
        out.push_str(&format!("{INDENT}can fail\n"));
    }
    format_block(out, &f.body, 1);
}

fn format_block(out: &mut String, block: &Block, depth: usize) {
    let pad = INDENT.repeat(depth);
    for s in &block.stmts {
        out.push_str(&pad);
        format_stmt_indented(out, s, depth);
    }
}

/// Statements print with a trailing newline; nested blocks indent deeper.
fn format_stmt(out: &mut String, s: &Stmt, depth: usize) {
    format_stmt_indented(out, s, depth)
}

fn format_stmt_indented(out: &mut String, s: &Stmt, depth: usize) {
    match s {
        Stmt::Make { mutable, name, value, annotation, .. } => {
            out.push_str("make ");
            if *mutable {
                out.push_str("changing ");
            }
            out.push_str(&name.display());
            out.push_str(" equal to ");
            format_expr(out, value, 0, depth);
            if let Some(ty) = annotation {
                out.push_str(&format!(" of type {}", ty.display()));
            }
            out.push('\n');
        }
        Stmt::Set { target, value, .. } => {
            out.push_str("set ");
            format_target(out, target);
            out.push_str(" to ");
            format_expr(out, value, 0, depth);
            out.push('\n');
        }
        Stmt::Change { decrease, target, value, .. } => {
            out.push_str(if *decrease { "decrease " } else { "increase " });
            format_target(out, target);
            out.push_str(" by ");
            format_expr(out, value, 0, depth);
            out.push('\n');
        }
        Stmt::If { branches, otherwise, .. } => {
            for (i, (cond, block)) in branches.iter().enumerate() {
                if i == 0 {
                    out.push_str("if ");
                } else {
                    // A continuation header line carries its own pad: the caller only indents the statement's first line.
                    out.push_str(&format!("{}otherwise if ", INDENT.repeat(depth)));
                }
                format_expr(out, cond, 0, depth);
                out.push('\n');
                format_block(out, block, depth + 1);
            }
            if let Some(block) = otherwise {
                out.push_str(&format!("{}otherwise\n", INDENT.repeat(depth)));
                format_block(out, block, depth + 1);
            }
        }
        Stmt::Repeat(r) => match r {
            Repeat::Count { times, binding, body, .. } => {
                out.push_str(&format!("repeat {} times", times.0));
                if let Some(b) = binding {
                    out.push_str(&format!(" using {}", b.display()));
                }
                out.push('\n');
                format_block(out, body, depth + 1);
            }
            Repeat::While { cond, body, .. } => {
                out.push_str("repeat while ");
                format_expr(out, cond, 0, depth);
                out.push('\n');
                format_block(out, body, depth + 1);
            }
            Repeat::ForEach { item, index, iter, body, .. } => {
                out.push_str("repeat for each ");
                out.push_str(&item.display());
                if let Some(ix) = index {
                    out.push_str(&format!(", {}", ix.display()));
                }
                out.push_str(" in ");
                format_expr(out, iter, 0, depth);
                out.push('\n');
                format_block(out, body, depth + 1);
            }
        },
        Stmt::Stop { .. } => out.push_str("stop\n"),
        Stmt::Next { .. } => out.push_str("next\n"),
        Stmt::GiveBack { value, .. } => {
            out.push_str("gives back ");
            format_expr(out, value, 0, depth);
            out.push('\n');
        }
        Stmt::FailWith { value, .. } => {
            out.push_str("fail with ");
            format_expr(out, value, 0, depth);
            out.push('\n');
        }
        Stmt::Attempt { expr, tail, .. } => {
            out.push_str("attempt ");
            format_expr(out, expr, 0, depth);
            match tail {
                None => out.push('\n'),
                Some(AttemptTail::Propagate) => out.push_str(" and pass the problem on\n"),
                Some(AttemptTail::IfItFails { then_block, otherwise }) => {
                    out.push_str(" if it fails then\n");
                    format_block(out, then_block, depth + 1);
                    if let Some(block) = otherwise {
                        out.push_str(&format!("{}otherwise\n", INDENT.repeat(depth)));
                        format_block(out, block, depth + 1);
                    }
                }
                Some(AttemptTail::As { name, block, otherwise }) => {
                    out.push_str(&format!(" as {}\n", name.display()));
                    format_block(out, block, depth + 1);
                    if let Some(block) = otherwise {
                        out.push_str(&format!("{}otherwise\n", INDENT.repeat(depth)));
                        format_block(out, block, depth + 1);
                    }
                }
            }
        }
        Stmt::CheckThat { expr, .. } => {
            out.push_str("check that ");
            format_expr(out, expr, 0, depth);
            out.push('\n');
        }
        Stmt::TryMany { times, bindings, body, .. } => {
            out.push_str(&format!("try {times} random "));
            for (i, b) in bindings.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&b.name.display());
                out.push_str(" from ");
                format_expr(out, &b.from, 0, depth);
                out.push_str(" to ");
                format_expr(out, &b.to, 0, depth);
            }
            out.push('\n');
            format_block(out, body, depth + 1);
        }
        Stmt::Match { scrutinee, arms, otherwise, .. } => {
            out.push_str("match ");
            format_expr(out, scrutinee, 0, depth);
            out.push('\n');
            for (pattern, block) in arms {
                out.push_str(&format!("{}when ", INDENT.repeat(depth + 1)));
                format_pattern(out, pattern);
                out.push('\n');
                format_block(out, block, depth + 2);
            }
            if let Some(block) = otherwise {
                out.push_str(&format!("{}otherwise\n", INDENT.repeat(depth + 1)));
                format_block(out, block, depth + 2);
            }
        }
        // 18.1: the justification is part of the region's contract, so the formatter re-emits it in its quoted form (the `because` line is what the checker reads, and a lossy formatter would eat it).
        Stmt::Unsafe { because, body, .. } => {
            match because {
                Some(reason) => {
                    // The documented style is words, not a quoted literal (18.1's example and every demo section): the reason is a one-line justification, re-emitted verbatim.
                    out.push_str("unsafe because ");
                    out.push_str(reason);
                    out.push('\n');
                }
                None => out.push_str("unsafe\n"),
            }
            format_block(out, body, depth + 1);
        }
        // 9.6: the region head and its nested block.
        Stmt::Within { body, .. } => {
            out.push_str("within owning\n");
            format_block(out, body, depth + 1);
        }
        Stmt::ExprStmt { expr, .. } => {
            format_expr(out, expr, 0, depth);
            out.push('\n');
        }
        // 14.2: the spawn's body prints as an indented block; the `keep going` suffix prints on its own line at the spawn's depth.
        Stmt::StartTask { body, keep_going, .. } => {
            out.push_str("start a task\n");
            format_block(out, body, depth + 1);
            if *keep_going {
                out.push_str(&INDENT.repeat(depth));
                out.push_str("keep going\n");
            }
        }
        Stmt::WaitForAllTasks { .. } => out.push_str("wait for all tasks\n"),
    }
}

/// One `when` arm's pattern in canonical spelling (7.12/7.15).
fn format_pattern(out: &mut String, p: &Pattern) {
    match p {
        Pattern::Literal { value, .. } => match value {
            PatternLiteral::Int(v) => out.push_str(&v.to_string()),
            PatternLiteral::Float(v) => out.push_str(&v.to_string()),
            PatternLiteral::Text(s) => {
                out.push('"');
                escape_text(out, s);
                out.push('"');
            }
            PatternLiteral::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            PatternLiteral::Nothing => out.push_str("nothing"),
        },
        Pattern::Name { name } => out.push_str(&name.display()),
        Pattern::Variant { name, fields, .. } => {
            out.push_str(&format!("a {}", name.display()));
            for (fname, sub) in fields {
                out.push_str(" with ");
                out.push_str(&fname.display());
                // `with radius r` (field + binding) vs `with radius` (the binding is the field).
                // Print the pair only when they differ.
                match sub {
                    Pattern::Name { name: binding } if binding.words == fname.words => {}
                    other => {
                        out.push(' ');
                        format_pattern(out, other);
                    }
                }
            }
        }
        Pattern::Something { inner, .. } => {
            out.push_str("something with value ");
            format_pattern(out, inner);
        }
        Pattern::Pair { first, second, .. } => {
            out.push_str("a pair of ");
            format_pattern(out, first);
            out.push_str(" and ");
            format_pattern(out, second);
        }
        // The parser never produces a wildcard pattern (`otherwise` carries the catch-all arm); print the word that would mean the same thing.
        Pattern::Wildcard => out.push_str("otherwise"),
    }
}

fn format_target(out: &mut String, t: &Target) {
    out.push_str(&t.base.display());
    for a in &t.accessors {
        match a {
            Accessor::At { index, .. } => {
                out.push_str(" at ");
                format_expr(out, index, 0, 0);
            }
            Accessor::Of { field, .. } => {
                out.push_str(&format!(" of {}", field.display()));
            }
        }
    }
}

/// Expression printing with minimal parentheses (the precedence ladder of 7.3).
/// `depth` is the enclosing block's depth: multi-line expressions (block lambdas) indent their bodies one level under their header line.
pub fn format_expr(out: &mut String, e: &Expr, parent_prec: u8, depth: usize) {
    let prec = expr_prec(e);
    let needs_parens = prec < parent_prec;
    if needs_parens {
        out.push('(');
    }
    format_expr_inner(out, e, depth);
    if needs_parens {
        out.push(')');
    }
}

/// Precedence: higher binds tighter (7.3's ladder).
fn expr_prec(e: &Expr) -> u8 {
    match e {
        Expr::Binary { op, .. } => match op {
            BinOp::Or => 1,
            BinOp::And => 2,
            BinOp::Equal | BinOp::NotEqual | BinOp::Greater | BinOp::Less | BinOp::AtLeast | BinOp::AtMost => 4,
            BinOp::Add | BinOp::Sub => 5,
            BinOp::Mul | BinOp::Div | BinOp::DivEvenly | BinOp::Rem => 6,
        },
        Expr::Not { .. } => 3,
        Expr::Neg { .. } => 7,
        Expr::Call(_) => 7,
        Expr::AttemptExpr { .. } => 0,
        _ => 8,
    }
}

fn format_expr_inner(out: &mut String, e: &Expr, depth: usize) {
    match e {
        Expr::Int { value, .. } => out.push_str(&value.to_string()),
        Expr::Float { value, .. } => out.push_str(&value.to_string()),
        Expr::Text { value, .. } => {
            out.push('"');
            escape_text(out, value);
            out.push('"');
        }
        Expr::Bool { value, .. } => out.push_str(if *value { "true" } else { "false" }),
        Expr::Nothing { .. } => out.push_str("nothing"),
        Expr::Name { name, .. } => out.push_str(&name.display()),
        Expr::Interp { parts, .. } => {
            out.push('"');
            for p in parts {
                match p {
                    InterpPart::Lit(text) => escape_text(out, text),
                    InterpPart::Expr(inner) => {
                        out.push('{');
                        format_expr_inner(out, inner, depth);
                        out.push('}');
                    }
                }
            }
            out.push('"');
        }
        Expr::Group { inner, .. } => {
            out.push('(');
            format_expr_inner(out, inner, depth);
            out.push(')');
        }
        Expr::Neg { inner, .. } => {
            out.push('-');
            format_expr(out, inner, 7, depth);
        }
        Expr::Not { inner, .. } => {
            out.push_str("not ");
            format_expr(out, inner, 3, depth);
        }
        Expr::Binary { op, left, right, .. } => {
            let p = expr_prec(e);
            format_expr(out, left, p, depth);
            out.push(' ');
            out.push_str(binop_text(*op));
            out.push(' ');
            format_expr(out, right, p + 1, depth);
        }
        Expr::Call(c) => format_call(out, c, depth),
        // 14.3: the channel construction is the type phrase itself.
        Expr::ChannelLit { elem, .. } => {
            out.push_str("a channel of ");
            out.push_str(&elem.display());
        }
        Expr::ListLit { elements, .. } => {
            out.push_str("a list of ");
            let parts: Vec<String> = elements
                .iter()
                .map(|el| {
                    let mut s = String::new();
                    format_expr(&mut s, el, 0, depth);
                    s
                })
                .collect();
            out.push_str(&parts.join(", "));
        }
        Expr::MapLit { entries, .. } => {
            out.push_str("a map from ");
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                format_expr(out, k, 0, depth);
                out.push_str(" to ");
                format_expr(out, v, 0, depth);
            }
        }
        Expr::PairLit { first, second, .. } => {
            out.push_str("a pair of ");
            format_expr(out, first, 0, depth);
            out.push_str(" and ");
            format_expr(out, second, 0, depth);
        }
        Expr::StructLit { name, fields, .. } => {
            out.push_str(&format!("a {}", name.display()));
            for (i, (fname, val)) in fields.iter().enumerate() {
                out.push_str(if i == 0 { " with " } else { " and " });
                out.push_str(&fname.display());
                out.push(' ');
                format_expr(out, val, 0, depth);
            }
        }
        Expr::NewObject { name, fields, .. } => {
            // Class construction (10.2) prints its canonical form.
            out.push_str(&format!("a new {}", name.display()));
            for (i, (fname, val)) in fields.iter().enumerate() {
                out.push_str(if i == 0 { " with " } else { " and " });
                out.push_str(&fname.display());
                out.push(' ');
                format_expr(out, val, 0, depth);
            }
        }
        Expr::VariantLit { name, fields, .. } => {
            // Variant construction (7.12) prints exactly like construction (`a circle with radius 5`); sema resolved the name.
            out.push_str(&format!("a {}", name.display()));
            for (i, (fname, val)) in fields.iter().enumerate() {
                out.push_str(if i == 0 { " with " } else { " and " });
                out.push_str(&fname.display());
                out.push(' ');
                format_expr(out, val, 0, depth);
            }
        }
        Expr::AttemptExpr { expr, .. } => {
            out.push_str("attempt ");
            format_expr_inner(out, expr, depth);
        }
        Expr::SomeValue { value, .. } => {
            // The option construction (8.5/G-21) prints its canonical form.
            out.push_str("something with value ");
            format_expr(out, value, 0, depth);
        }
        Expr::Lambda { params, body, .. } => {
            out.push_str("a function");
            if !params.is_empty() {
                out.push_str(" taking ");
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        out.push_str(" and ");
                    }
                    out.push_str(&p.display());
                }
            }
            match body {
                LambdaBody::Inline(inner) => {
                    out.push_str(" giving back ");
                    format_expr(out, inner, 0, depth);
                }
                LambdaBody::Block(b) => {
                    out.push('\n');
                    format_block(out, b, depth + 1);
                }
            }
        }
    }
}

fn format_call(out: &mut String, c: &CallExpr, depth: usize) {
    out.push_str(&c.callee.display());
    if let Some(first) = &c.first {
        out.push(' ');
        format_expr(out, &first.expr, 0, depth);
    }
    for (prep, arg) in &c.preps {
        out.push(' ');
        out.push_str(match prep {
            Prep::Of => "of",
            Prep::At => "at",
            Prep::From => "from",
            Prep::To => "to",
        });
        out.push(' ');
        format_expr(out, &arg.expr, 0, depth);
    }
    for arg in &c.and_args {
        out.push_str(" and ");
        format_expr(out, &arg.expr, 0, depth);
    }
    for (name, arg) in &c.with_args {
        out.push_str(&format!(" with {} ", name.display()));
        format_expr(out, &arg.expr, 0, depth);
    }
    // The M1 call suffixes round-trip (R-3's fixed suffix order).
    if let Some(lam) = &c.using_arg {
        out.push_str(" using ");
        format_expr(out, lam, 0, depth);
    }
    if let Some(w) = &c.where_expr {
        out.push_str(" where ");
        format_expr(out, w, 0, depth);
    }
}

fn binop_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        // The canonical spelling is the word (D-7: the two division concepts are taught through the words; `/` is the alias).
        BinOp::Div => "divided by",
        BinOp::DivEvenly => "divided evenly by",
        BinOp::Rem => "remainder of",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::Equal => "is equal to",
        BinOp::NotEqual => "is not equal to",
        BinOp::Greater => "is greater than",
        BinOp::Less => "is less than",
        BinOp::AtLeast => "is at least",
        BinOp::AtMost => "is at most",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// fmt's own contract (module doc): parse → format → parse is the same AST modulo spans, and the output reparses without diagnostics.
    fn assert_roundtrips(src: &str) {
        let (p1, diags) = lagom_parser::parse(src);
        assert!(diags.is_empty(), "source must parse: {diags:?}");
        let formatted = format(&p1);
        let (p2, diags2) = lagom_parser::parse(&formatted);
        assert!(diags2.is_empty(), "formatted output must reparse: {diags2:?}\n{formatted}");
        let again = format(&p2);
        assert_eq!(formatted, again, "fmt must be idempotent");
    }

    /// A `"` inside a string must print escaped, or the formatted file does not reparse (audit 2026-09-13: csv_parser's `split part and "\""` formatted to `"""` and died at parse).
    #[test]
    fn text_literals_reparse_after_format() {
        assert_roundtrips("make s equal to \"say \\\"hi\\\" now\"\n");
        assert_roundtrips("make t equal to \"back\\\\slash {not interp}\"\n");
        assert_roundtrips("make u equal to \"tab\tinside\"\n");
    }

    /// Nested `otherwise` headers carry their own indentation (the caller pads only the statement's first line).
    /// Audit note, 2026-09-13.
    #[test]
    fn nested_otherwise_stays_indented() {
        assert_roundtrips("if true\n    say \"a\"\notherwise\n    if false\n        say \"b\"\n    otherwise\n        say \"c\"\n");
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use lagom_diagnostics::Span;

    fn roundtrip(src: &str) -> String {
        let (p1, diags) = lagom_parser::parse(src);
        assert!(diags.is_empty(), "source must parse: {diags:?}\n{src}");
        let formatted = format(&p1);
        let (p2, diags2) = lagom_parser::parse(&formatted);
        assert!(
            diags2.is_empty(),
            "formatted output must reparse: {diags2:?}\n{formatted}"
        );
        assert_eq!(formatted, format(&p2), "fmt must be idempotent\n{formatted}");
        formatted
    }

    fn exact(src: &str, want: &str) {
        let (p, diags) = lagom_parser::parse(src);
        assert!(diags.is_empty(), "source must parse: {diags:?}\n{src}");
        assert_eq!(format(&p), want);
    }

    #[test]
    fn roundtrips_use_and_alias_declarations() {
        roundtrip("use files\nuse math for square root, floor\na type called score is a number\n");
        roundtrip("a type called scores is a list of score\na type called lookup is a map from text to number\n");
        roundtrip("a type called pair score is a pair of text and number\na type called maybe score is a score or nothing\n");
    }

    #[test]
    fn roundtrips_structures_and_kinds() {
        roundtrip("structure player\n    has name of type text\n    has score of type number\n");
        roundtrip("kind shape\n    is a blank\n    is a circle with radius of type number\n");
        roundtrip("kind box\n    is a blank\n    is a square with side of type number\n");
    }

    #[test]
    fn roundtrips_functions_and_capabilities() {
        roundtrip("function greet\n    takes text called name\n    returns text\n    gives back \"Hello, {name}\"\n");
        roundtrip("function maybe\n    takes number called n\n    returns text?\n    gives back nothing\n");
        roundtrip("function risky\n    takes number called n\n    can fail\n    gives back n\n");
        roundtrip("export function lagom add\n    takes a C number called a\n    takes a C number called b\n    returns a C number\n    gives back a + b\n");
        roundtrip("function consume input\n    takes an owned buffer called input\n    takes a borrowed text called label\n    gives back label\n");
    }

    #[test]
    fn roundtrips_class_surface() {
        let src = "class base\n    has id of type number\n\nclass counter extends base does printable and serializable\n    has count of type number\n    has shared total of type number guarded by a lock\n    can bump\n        increase count of myself by 1\n    can compare to\n        takes number called other\n        returns boolean\n        gives back (count of myself) is equal to other\n    can give next\n        returns a number or nothing\n        gives back nothing\n    before last reference disappears\n        say \"gone\"\n";
        let formatted = roundtrip(src);
        assert!(formatted.contains("class counter extends base does printable, serializable"), "{formatted}");
        assert!(formatted.contains("has shared total of type number guarded by a lock"), "{formatted}");
        assert!(formatted.contains("    can compare to\n"), "{formatted}");
        assert!(formatted.contains("    before last reference disappears\n"), "{formatted}");
    }

    #[test]
    fn roundtrips_interfaces_with_requirements_and_defaults() {
        let src = "interface drawable\n    can draw\n    can label\n        returns text\n        gives back \"shape\"\n";
        let formatted = roundtrip(src);
        assert!(formatted.contains("    can draw\n"), "{formatted}");
        assert!(formatted.contains("        returns text\n"), "{formatted}");
    }

    #[test]
    fn roundtrips_test_blocks_and_checks() {
        roundtrip("test \"addition adds\"\n    check that 1 + 1 is equal to 2\n");
        roundtrip("test \"property\"\n    try many random n from 1 to 10, m from 2 to 5\n        check that n is at most 10\n");
        roundtrip("test \"sampled\"\n    try 20 random n from 1 to 3\n        check that n is at least 1\n");
    }

    #[test]
    fn roundtrips_c_library_and_comptime_regions() {
        let c_lib = "from the C library \"libc\"\n    function c absolute\n        is called \"labs\"\n        takes a C number called n\n        returns a C number\n";
        let formatted = roundtrip(c_lib);
        assert!(formatted.contains("is called \"labs\""), "{formatted}");
        let comptime = "at compile time\n    function triple\n        takes number called n\n        returns number\n        gives back n * 3\n\n    make limit equal to triple 14\n";
        let formatted = roundtrip(comptime);
        assert!(formatted.starts_with("at compile time\n    function triple\n"), "{formatted}");
    }

    #[test]
    fn roundtrips_every_make_variant() {
        roundtrip("make score equal to 10\nmake changing total equal to 0\n");
        roundtrip("make best equal to 0 of type number\n");
        roundtrip("make names equal to a list of \"a\", \"b\" of type a list of text\n");
        roundtrip("make lookup equal to a map from \"a\" to 1, \"b\" to 2\n");
    }

    #[test]
    fn roundtrips_set_and_change_targets() {
        roundtrip("make changing things equal to a list of 1, 2\nset things at 1 to 5\n");
        roundtrip("make changing p equal to a point with x 1 and y 2\nset x of p to 9\nincrease x of p by 1\ndecrease y of p by 2\n");
        roundtrip("make changing grid equal to a map from \"a\" to 1\nset grid at \"a\" to 2\n");
    }

    #[test]
    fn roundtrips_if_chains_and_otherwise() {
        let src = "if a is equal to 1\n    say \"one\"\notherwise if a is equal to 2\n    say \"two\"\notherwise\n    say \"many\"\n";
        let formatted = roundtrip(src);
        assert!(formatted.contains("otherwise if a is equal to 2\n"), "{formatted}");
        assert!(formatted.ends_with("otherwise\n    say \"many\"\n"), "{formatted}");
    }

    #[test]
    fn roundtrips_all_repeat_forms() {
        roundtrip("repeat 3 times\n    say 1\n");
        roundtrip("repeat 3 times using i\n    say i\n");
        roundtrip("make changing n equal to 2\nrepeat while n is greater than 0\n    decrease n by 1\n");
        roundtrip("repeat for each item in a list of 1, 2\n    say item\n");
        roundtrip("repeat for each item, position in a list of 1, 2\n    say position\n");
        roundtrip("repeat 5 times\n    if true\n        next\n    stop\n");
    }

    #[test]
    fn roundtrips_returns_failures_and_checks() {
        roundtrip("function f\n    gives back 1\n");
        roundtrip("function f\n    can fail\n    fail with \"boom\"\n    gives back 1\n");
        roundtrip("check that 2 + 2 is equal to 4\n");
    }

    #[test]
    fn roundtrips_every_attempt_tail() {
        roundtrip("attempt risky\n");
        roundtrip("attempt risky and pass the problem on\n");
        let formatted = roundtrip("attempt risky if it fails then\n    say problem\notherwise\n    say result\n");
        assert!(formatted.contains(" if it fails then\n    say problem\n"), "{formatted}");
        let formatted = roundtrip("attempt risky as caught\n    say caught\notherwise\n    say \"ok\"\n");
        assert!(formatted.contains(" as caught\n"), "{formatted}");
    }

    #[test]
    fn roundtrips_match_with_all_pattern_forms() {
        let src = "match s\n    when blank\n        say \"empty\"\n    when a circle with radius r\n        say r\n    when something with value v\n        say v\n    when a pair of left and right\n        say left\n    when 0\n        say \"zero\"\n    when 1.5\n        say \"half\"\n    when \"quit\"\n        say \"bye\"\n    when true\n        say \"yes\"\n    when nothing\n        say \"none\"\n    otherwise\n        say \"other\"\n";
        let formatted = roundtrip(src);
        assert!(formatted.contains("when a circle with radius r\n"), "{formatted}");
        assert!(formatted.contains("when something with value v\n"), "{formatted}");
        assert!(formatted.contains("when a pair of left and right\n"), "{formatted}");
        assert!(formatted.contains("when nothing\n"), "{formatted}");
    }

    #[test]
    fn roundtrips_tasks_unsafe_and_within_regions() {
        let src = "make c equal to a channel of number\nstart a task\n    send 1 to c\nstart a task\n    say \"work\"\nwait for all tasks\nunsafe because calling libc\n    say \"inside\"\nwithin owning\n    say \"region\"\n";
        let formatted = roundtrip(src);
        assert!(formatted.contains("start a task\n"), "{formatted}");
        assert!(formatted.contains("unsafe because calling libc\n    say \"inside\"\n"), "{formatted}");
        assert!(formatted.contains("wait for all tasks\n"), "{formatted}");
        assert!(formatted.contains("within owning\n    say \"region\"\n"), "{formatted}");
    }

    #[test]
    fn roundtrips_literals_and_collections() {
        roundtrip("say 1\nsay 1.5\nsay true\nsay false\nsay nothing\nsay \"text\"\n");
        roundtrip("make xs equal to a list of 1, 2, 3\n");
        roundtrip("make m equal to a map from \"a\" to 1, \"b\" to 2\n");
        roundtrip("make p equal to a pair of 1 and \"two\"\n");
        roundtrip("make ch equal to a channel of number\n");
    }

    #[test]
    fn roundtrips_structures_variants_objects_and_options() {
        roundtrip("structure point\n    has x of type number\n    has y of type number\nmake p equal to a point with x 1 and y 2\n");
        roundtrip("kind shape\n    is a circle with radius of type number\nmake c equal to a circle with radius 3\n");
        roundtrip("class counter\n    has count of type number\nmake c equal to a new counter with count 0\n");
        roundtrip("make opt equal to something with value 5\n");
    }

    #[test]
    fn roundtrips_interpolation_and_escaping() {
        let src = r#"make name equal to "bo"
make note equal to "hi {name}, {1 + 2} \"q\" \\ {brace}"
"#;
        let formatted = roundtrip(src);
        assert!(formatted.contains(r#""hi {name}, {1 + 2} \"q\" \\ {brace}""#), "{formatted}");
    }

    #[test]
    fn roundtrips_calls_with_every_suffix() {
        roundtrip("say hello\n");
        roundtrip("say divide 10 and 2\n");
        roundtrip("say square root of 16\n");
        roundtrip("make x equal to map a list of 1, 2 using double\n");
        roundtrip("make kept equal to keep a list of 1, 2 where it is greater than 1\n");
        roundtrip("make built equal to build with name \"bo\" and age 3\n");
        roundtrip("make picked equal to pick from 1 to 10\n");
        roundtrip("make leading equal to first of a list of 1, 2\n");
    }

    #[test]
    fn roundtrips_lambdas_block_and_inline() {
        let block = roundtrip("make twice equal to a function taking f\n    gives back f of f of 3\n");
        assert!(block.contains("    gives back f of f of 3\n"), "{block}");
    }

    #[test]
    fn exact_precedence_keeps_only_required_parentheses() {
        exact("say 1 plus 2 times 3\n", "say 1 + 2 * 3\n");
        exact("say (1 plus 2) times 3\n", "say (1 + 2) * 3\n");
        exact("say 10 minus 3 minus 2\n", "say 10 - 3 - 2\n");
        exact("say 10 minus (3 minus 2)\n", "say 10 - (3 - 2)\n");
        exact("make b equal to true or false and false\n", "make b equal to true or false and false\n");
        exact("make b equal to (true or false) and false\n", "make b equal to (true or false) and false\n");
        exact("make b equal to not (true and false)\n", "make b equal to not (true and false)\n");
        exact("make b equal to not true and false\n", "make b equal to not true and false\n");
        exact("make x equal to (attempt risky) plus 1\n", "make x equal to (attempt risky) + 1\n");
    }

    #[test]
    fn exact_bitwise_precedence_across_ladders() {
        exact("make x equal to 1 plus 2 plus 3\n", "make x equal to 1 + 2 + 3\n");
        exact("make x equal to 1 times 2 plus 3 times 4\n", "make x equal to 1 * 2 + 3 * 4\n");
        exact("make x equal to (1 times 2) plus 3\n", "make x equal to (1 * 2) + 3\n");
        exact("make x equal to 17 divided by 4\n", "make x equal to 17 divided by 4\n");
        exact("make x equal to 17 divided evenly by 4\n", "make x equal to 17 divided evenly by 4\n");
        exact("make x equal to 17 remainder of 5\n", "make x equal to 17 remainder of 5\n");
        exact("make b equal to (3 is greater than 2) and (4 is less than 5)\n", "make b equal to (3 is greater than 2) and (4 is less than 5)\n");
    }

    #[test]
    fn exact_unary_and_call_formatting() {
        exact("make x equal to -5\n", "make x equal to -5\n");
        exact("make x equal to -(1 plus 2)\n", "make x equal to -(1 + 2)\n");
        exact("make x equal to -1 times 2\n", "make x equal to -1 * 2\n");
        exact("say compact a list of 1, 2\n", "say compact a list of 1, 2\n");
        exact("make raised equal to map xs using double\n", "make raised equal to map xs using double\n");
    }

    #[test]
    fn format_expr_parenthesizes_by_parent_precedence() {
        let inner = Expr::Binary {
            op: BinOp::Add,
            left: Box::new(Expr::Int { value: 1, span: Span::default() }),
            right: Box::new(Expr::Int { value: 2, span: Span::default() }),
            span: Span::default(),
        };
        let mut out = String::new();
        format_expr(&mut out, &inner, 0, 0);
        assert_eq!(out, "1 + 2");
        let mut out = String::new();
        format_expr(&mut out, &inner, 5, 0);
        assert_eq!(out, "1 + 2");
        let mut out = String::new();
        format_expr(&mut out, &inner, 6, 0);
        assert_eq!(out, "(1 + 2)");
    }

    #[test]
    fn format_expr_covers_leaf_and_compound_forms() {
        let leaves = [
            (Expr::Int { value: 7, span: Span::default() }, "7"),
            (Expr::Float { value: 2.5, span: Span::default() }, "2.5"),
            (Expr::Bool { value: true, span: Span::default() }, "true"),
            (Expr::Nothing { span: Span::default() }, "nothing"),
            (Expr::Name {
                name: Name { words: vec!["top".into(), "score".into()], span: Span::default() },
                span: Span::default(),
            }, "top score"),
            (Expr::Text { value: "a\"b".into(), span: Span::default() }, "\"a\\\"b\""),
        ];
        for (expr, want) in leaves {
            let mut out = String::new();
            format_expr(&mut out, &expr, 0, 0);
            assert_eq!(out, want);
        }
    }

    #[test]
    fn fmt_preserves_parameter_modes_and_capabilities() {
        let formatted = roundtrip("function f\n    takes an owned buffer called input\n    takes a borrowed text called label\n    returns boolean\n    can fail\n    gives back true\n");
        assert!(formatted.contains("takes an owned buffer called input"), "{formatted}");
        assert!(formatted.contains("takes a borrowed text called label"), "{formatted}");
        assert!(formatted.contains("can fail\n"), "{formatted}");
    }

    #[test]
    fn format_output_uses_four_space_indentation_throughout() {
        let src = "function f\n  takes number called n\n  if n is greater than 0\n    repeat 2 times\n      say n\n";
        let formatted = roundtrip(src);
        assert!(formatted.contains("    takes number called n\n"), "{formatted}");
        assert!(formatted.contains("    if n is greater than 0\n"), "{formatted}");
        assert!(formatted.contains("        repeat 2 times\n"), "{formatted}");
        assert!(formatted.contains("            say n\n"), "{formatted}");
    }

    #[test]
    fn empty_program_formats_to_empty() {
        let (p, diags) = lagom_parser::parse("");
        assert!(diags.is_empty());
        assert_eq!(format(&p), "");
    }

    #[test]
    fn multiple_items_are_separated_by_blank_lines() {
        let formatted = roundtrip("make a equal to 1\nmake b equal to 2\n");
        assert_eq!(formatted, "make a equal to 1\n\nmake b equal to 2\n");
    }
}
