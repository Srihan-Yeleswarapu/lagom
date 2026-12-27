// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The reserved words (7.0.3: "user names may not collide with them"), printed by `lagom words`.
//! Kept in step with the lexer's keyword table (docs/13's M0 grammar plus the frozen phrase-tokens of 7.15).

use super::args::CliResult;

/// `lagom words` prints the reserved words.
/// `--types` prints the type surface (the built-ins plus the 8.4 alias form) instead.
pub fn cmd_words(rest: &[String]) -> CliResult {
    if rest.iter().any(|a| a == "--types") {
        println!("{}", TYPE_ALIAS_LISTING);
    } else {
        println!("{}", RESERVED_LISTING);
    }
    Ok(())
}

pub const RESERVED_LISTING: &str = "\
reserved words (user names may not use these):

declarations & statements
  make  changing  equal to  of type  set  to  increase  decrease  by
  if  otherwise if  otherwise  repeat  times  using  while  for each  in
  stop  next  function  takes  called  returns  gives back  fail with
  can fail  attempt  and pass the problem on  if it fails  then  as
  test  check that  use  for  structure  has  export
  class  can  construction  a new  myself
  unsafe  because  shared  guarded  within  owning  owned  borrowed
  extends  interface  does
  before last reference disappears
  start a task  keep going  wait for all tasks

C boundary (17.2)
  from the C library  C library  C number  C decimal  C string

compile time (16.2)
  at compile time

expressions
  and  or  not  is
  is equal to  is not equal to  is greater than  is less than
  is at least  is at most
  + - * /  plus  minus  divided by  divided evenly by  remainder of  modulo

literals & collections
  true  false  nothing
  a list of  a map from  a pair of  a channel of

types & conversions
  number  decimal  text  boolean  random

options
  is nothing  is something

tasks & channels
  send  receive

network (M2's sockets & HTTP built-ins — numbers name listeners and
connections; every op but `port` and `close` can fail)
  open listener  open connection  expect connection  put  take  close  port
";

/// `lagom words --types`: the type surface.
/// It lists the built-ins every program sees and the alias form that names new ones (8.4).
/// The alias line is included because it is the one piece of type syntax a student writes by hand.
pub const TYPE_ALIAS_LISTING: &str = "\
types (use with `of type` and `takes … of type`):

built-in
  number  decimal  text  boolean
  a list of T  a map from K to V  a pair of A and B  a T or nothing
  a new C with … (10.2: makes an object of class C)

new names (8.4 type aliases)
  a type called <name> is a <type>
  — transparent: everywhere the old type is accepted, so is <name>.
  — order-free: an alias may be declared after the line that uses it.
";

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn reserved_listing_contains_the_core_vocabulary() {
        let flat = RESERVED_LISTING.split_whitespace().collect::<Vec<_>>().join(" ");
        for phrase in [
            "make", "changing", "equal to", "of type", "set", "increase", "decrease",
            "otherwise if", "otherwise", "repeat", "times", "using", "while", "for each",
            "stop", "next", "gives back", "fail with", "can fail", "attempt",
            "and pass the problem on", "if it fails", "check that", "structure", "class",
            "construction", "a new", "extends", "interface", "does", "unsafe because",
            "shared", "guarded", "within owning", "owned", "borrowed", "start a task",
            "keep going", "wait for all tasks", "from the C library", "C number",
            "C decimal", "C string", "at compile time", "and", "or", "not",
            "is equal to", "is not equal to", "is greater than", "is less than",
            "is at least", "is at most", "divided by", "divided evenly by", "remainder of",
            "modulo", "a list of", "a map from", "a pair of", "a channel of", "is nothing",
            "is something", "send", "receive", "open listener", "open connection",
            "expect connection", "close", "port",
        ] {
            assert!(
                flat.contains(phrase),
                "reserved listing lost `{phrase}`"
            );
        }
    }

    #[test]
    fn type_listing_names_builtins_and_the_alias_form() {
        let flat = TYPE_ALIAS_LISTING.split_whitespace().collect::<Vec<_>>().join(" ");
        for phrase in [
            "number", "decimal", "text", "boolean", "a list of T", "a map from K to V",
            "a pair of A and B", "a T or nothing", "a new C", "a type called <name> is a <type>",
            "transparent", "order-free",
        ] {
            assert!(
                flat.contains(phrase),
                "type listing lost `{phrase}`"
            );
        }
    }

    #[test]
    fn word_commands_succeed_with_or_without_the_types_flag() {
        assert!(cmd_words(&[]).is_ok());
        assert!(cmd_words(&["--types".to_string()]).is_ok());
        assert!(cmd_words(&["--other".to_string()]).is_ok());
    }
}
